//! Terminal output rules of ADR 0036: framed writes, the size source, the exit restore and the field trace.

use std::cell::Cell;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::layout::Size;
use teff_store::TeffHome;

/// Begin synchronized update (DEC mode 2026).
pub const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
/// End synchronized update.
pub const SYNC_END: &[u8] = b"\x1b[?2026l";
/// Auto-wrap off: a frame row wider than the terminal clips, it never wraps.
pub const WRAP_OFF: &[u8] = b"\x1b[?7l";
/// Auto-wrap on.
pub const WRAP_ON: &[u8] = b"\x1b[?7h";
/// Save the cursor position (DECSC).
pub const SAVE_CURSOR: &[u8] = b"\x1b7";
/// Restore the saved cursor position (DECRC).
pub const RESTORE_CURSOR: &[u8] = b"\x1b8";
/// Reset the scroll margins.
pub const RESET_MARGINS: &[u8] = b"\x1b[r";
/// Show the cursor.
pub const SHOW_CURSOR: &[u8] = b"\x1b[?25h";
/// Bracketed paste off.
pub const PASTE_OFF: &[u8] = b"\x1b[?2004l";

/// The size used before the first good read.
const FALLBACK: Size = Size { width: 80, height: 24 };

/// Whether the terminal takes escape sequences (always on Unix).
#[cfg(windows)]
pub fn ansi() -> bool {
    crossterm::ansi_support::supports_ansi()
}

/// Whether the terminal takes escape sequences (always on Unix).
#[cfg(not(windows))]
pub fn ansi() -> bool {
    true
}

thread_local! {
    static HELD: Cell<bool> = const { Cell::new(false) };
    static WRAP: Cell<bool> = const { Cell::new(false) };
}

/// While alive, `Output::flush` keeps its bytes, so one frame is one write.
pub struct Held;

/// Holds the flushes of every `Output` on this thread; `wrap` keeps auto-wrap on for scrollback text.
pub fn hold(wrap: bool) -> Held {
    HELD.set(true);
    WRAP.set(wrap);
    Held
}

impl Held {
    /// Lets the next flush write; the auto-wrap choice stays until the guard drops.
    pub fn release(&mut self) {
        HELD.set(false);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.set(false);
        WRAP.set(false);
    }
}

/// Runs `f` with the hold lifted, so the bytes held so far reach the terminal now (before a cursor query).
pub fn flush_now<R>(f: impl FnOnce() -> R) -> R {
    let held = HELD.replace(false);
    let out = f();
    HELD.set(held);
    out
}

// [SOT:tui:output] frame writer: one write per frame, no erase-all, auto-wrap off for frame rows
/// The writer the crossterm backend draws to: `flush` writes one block with sync and auto-wrap brackets, or passes writes through.
pub struct Output<W: Write> {
    inner: W,
    buf: Vec<u8>,
    sync: bool,
    pass: bool,
}

impl<W: Write> Output<W> {
    pub fn new(inner: W) -> Self {
        Self::with_ansi(inner, ansi())
    }

    /// A console without escape sequences gets every write at once and no brackets, so its own cursor moves stay in order.
    pub fn with_ansi(inner: W, ansi: bool) -> Self {
        Output { inner, buf: Vec::new(), sync: ansi, pass: !ansi }
    }

    /// Escape sequences on, with the sync pair chosen: how the tests build an `Output` on any platform.
    #[cfg(test)]
    pub fn with_sync(inner: W, sync: bool) -> Self {
        Output { inner, buf: Vec::new(), sync, pass: false }
    }
}

impl<W: Write> Write for Output<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.pass {
            self.inner.write_all(bytes)?;
        } else {
            self.buf.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.pass {
            return self.inner.flush();
        }
        if HELD.get() {
            return Ok(());
        }
        if self.buf.is_empty() {
            return self.inner.flush();
        }
        let wrap = WRAP.get();
        let mut block = Vec::with_capacity(self.buf.len() + 32);
        if self.sync {
            block.extend_from_slice(SYNC_BEGIN);
        }
        if !wrap {
            block.extend_from_slice(WRAP_OFF);
        }
        block.extend_from_slice(&self.buf);
        if !wrap {
            block.extend_from_slice(WRAP_ON);
        }
        if self.sync {
            block.extend_from_slice(SYNC_END);
        }
        self.buf.clear();
        self.inner.write_all(&block)?;
        self.inner.flush()
    }
}

// [SOT:tui:size] authoritative size: queried per frame and per tick, startup re-query
/// Where the terminal size comes from: the backend (`crossterm::terminal::size()`), or a script for tests.
// the script is built by tests (seam S2)
#[allow(dead_code)]
#[derive(Default)]
pub enum SizeSource {
    #[default]
    Backend,
    Scripted(Box<dyn FnMut() -> io::Result<Size>>),
}

impl SizeSource {
    #[allow(dead_code)]
    pub fn scripted(read: impl FnMut() -> io::Result<Size> + 'static) -> Self {
        SizeSource::Scripted(Box::new(read))
    }
}

/// The size source plus the last good read: a failed read keeps the last good size.
pub struct SizeState {
    source: SizeSource,
    last: Option<Size>,
    failing: bool,
}

impl SizeState {
    pub fn new(source: SizeSource) -> Self {
        SizeState { source, last: None, failing: false }
    }

    /// One size read; `backend` answers for `SizeSource::Backend`.
    pub fn read(&mut self, backend: impl FnOnce() -> io::Result<Size>) -> Size {
        let got = match &mut self.source {
            SizeSource::Backend => backend(),
            SizeSource::Scripted(read) => read(),
        };
        match got {
            Ok(size) => {
                self.failing = false;
                if self.last != Some(size) {
                    let from = self.last;
                    trace(|| match from {
                        Some(f) => format!("size {}x{} -> {}x{}", f.width, f.height, size.width, size.height),
                        None => format!("size {}x{}", size.width, size.height),
                    });
                    self.last = Some(size);
                }
                size
            }
            Err(e) => {
                if !self.failing {
                    self.failing = true;
                    trace(|| format!("size read failed: {e}"));
                }
                self.last.unwrap_or(FALLBACK)
            }
        }
    }
}

/// Writes the restore sequence once however many paths ask, then calls `leave_raw`.
pub fn restore_to<W: Write>(done: &AtomicBool, out: &mut W, ansi: bool, leave_raw: impl FnOnce()) {
    if done.swap(true, Ordering::SeqCst) {
        return;
    }
    if ansi {
        // the margin reset sends the cursor home: it is saved and put back around it
        let seq = [SYNC_END, WRAP_ON, SAVE_CURSOR, RESET_MARGINS, RESTORE_CURSOR, SHOW_CURSOR, PASTE_OFF].concat();
        let _ = out.write_all(&seq);
    } else {
        let _ = crossterm::execute!(out, crossterm::cursor::Show, crossterm::event::DisableBracketedPaste);
    }
    let _ = out.flush();
    leave_raw();
}

/// Erase the scrollback (ED3), home the cursor, erase the screen below it.
pub const LAUNCH_ERASE: &[u8] = b"\x1b[3J\x1b[H\x1b[J";

// [SOT:layout:launch-clear] the one scrollback erase of a run: at launch, before raw mode and the viewport
/// Erases the scrollback and the screen once at launch, in one write, when `clear_on_start` and
/// `clear_scrollback` both ask for it and the terminal takes escape sequences; true when it wrote.
/// Never an erase-all (ED2); no other path writes ED3 (ADR 0036 rule 1).
pub fn erase_for_launch<W: Write>(out: &mut W, clear_on_start: bool, clear_scrollback: bool, ansi: bool) -> io::Result<bool> {
    if !(clear_on_start && clear_scrollback && ansi) {
        return Ok(false);
    }
    trace(|| "launch erase: scrollback (general.clear_scrollback) and screen".to_owned());
    out.write_all(LAUNCH_ERASE)?;
    out.flush()?;
    Ok(true)
}

static RESTORED: AtomicBool = AtomicBool::new(true);

/// Arms the restore for this run; call once before raw mode is entered.
pub fn arm() {
    RESTORED.store(false, Ordering::SeqCst);
}

/// Restores the terminal on stdout, once per `arm`.
pub fn restore() {
    restore_to(&RESTORED, &mut io::stdout(), ansi(), || {
        let _ = crossterm::terminal::disable_raw_mode();
    });
}

// [SOT:tui:trace] `TEFF_TUI_TRACE=1` log of sizes, resizes, rebuilds, erases
/// The env switch for the trace; env only, never a config key.
pub const TRACE_ENV: &str = "TEFF_TUI_TRACE";

/// The trace file path and its handle, opened on the first line and kept.
struct Trace {
    path: PathBuf,
    file: OnceLock<Option<Mutex<File>>>,
}

static TRACE: OnceLock<Option<Trace>> = OnceLock::new();

/// The trace file for an env value, or None when the trace is off or no folder resolves.
pub fn trace_target(env: Option<&OsStr>, logs: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    let on = env.is_some_and(|v| !v.is_empty() && v != "0");
    if !on {
        return None;
    }
    logs().map(|dir| dir.join("tui-trace.log"))
}

/// Reads the env once; call at the start of a run.
pub fn trace_init() {
    TRACE.get_or_init(|| {
        let env = std::env::var_os(TRACE_ENV);
        let path = trace_target(env.as_deref(), || TeffHome::resolve().ok().map(|h| h.logs()));
        path.map(|path| Trace { path, file: OnceLock::new() })
    });
}

/// One trace line, built only when the trace is on.
pub fn trace(line: impl FnOnce() -> String) {
    if let Some(Some(trace)) = TRACE.get() {
        let file = trace.file.get_or_init(|| open_log(&trace.path).ok().map(Mutex::new));
        if let Some(file) = file {
            let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
            let _ = write_line(&mut *file.lock().unwrap_or_else(PoisonError::into_inner), ms, &line());
        }
    }
}

/// Opens the log for appending, creating the folder.
pub fn open_log(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

/// Writes `HH:MM:SS.mmmZ line` (UTC) to the open log.
pub fn write_line(file: &mut impl Write, epoch_ms: u128, line: &str) -> io::Result<()> {
    let secs = epoch_ms / 1000;
    let stamp = format!("{:02}:{:02}:{:02}.{:03}Z", secs / 3600 % 24, secs / 60 % 60, secs % 60, epoch_ms % 1000);
    writeln!(file, "{stamp} {line}")
}
