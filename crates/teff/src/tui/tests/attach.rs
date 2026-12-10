//! Images in the prompt: normalising, paths, tokens, removal, sending, and `teff run --image`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use ratatui::backend::TestBackend;
use teff_core::protocol::{Event, ImageInput, Op, OutputStyle, PermissionMode, channel};

use super::*;
use crate::headless::{prepare, run_images};
use crate::tui::app::App;
use crate::tui::attach::{self, AttachError, MAX_EDGE};
use crate::tui::{Screen, ShellInfo};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/images")
        .join(name)
}

/// Pixels that PNG cannot squeeze: a cheap xorshift.
fn noise(w: u32, h: u32, alpha: bool) -> DynamicImage {
    let mut s = 0x9e37_79b9_u32;
    let mut img = RgbaImage::from_fn(w, h, |_, _| {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        Rgba([s as u8, (s >> 8) as u8, (s >> 16) as u8, 255])
    });
    if alpha {
        img.put_pixel(0, 0, Rgba([0, 0, 0, 0]));
    }
    DynamicImage::ImageRgba8(img)
}

fn decode(input: &ImageInput) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let data = input.data.trim_end_matches('=').as_bytes();
    let mut out = Vec::new();
    for chunk in data.chunks(4) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, c)| n | (u32::from(value(*c)) << (18 - 6 * i)));
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    out
}

#[test]
fn a_4000_by_3000_png_becomes_1568_by_1176() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.png");
    let gradient = RgbaImage::from_fn(4000, 3000, |x, y| {
        Rgba([(x / 16) as u8, (y / 12) as u8, 90, 255])
    });
    gradient.save_with_format(&path, ImageFormat::Png).unwrap();
    let input = attach::from_path(&path).unwrap();
    assert_eq!((input.width, input.height), (1568, 1176));
    assert_eq!(input.width, MAX_EDGE);
    assert_eq!(input.mime, "image/png");
    assert_eq!(input.name.as_deref(), Some("big.png"));
    let decoded = image::load_from_memory(&decode(&input)).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (1568, 1176));
}

#[test]
fn an_image_with_alpha_stays_png_even_when_large() {
    let input = attach::normalise(noise(900, 900, true), None).unwrap();
    assert_eq!(input.mime, "image/png");
    assert!(decode(&input).len() > 1024 * 1024);
}

#[test]
fn a_large_photo_without_alpha_becomes_jpeg() {
    let input = attach::normalise(noise(900, 900, false), Some("p".into())).unwrap();
    assert_eq!(input.mime, "image/jpeg");
    assert_eq!((input.width, input.height), (900, 900));
    let bytes = decode(&input);
    assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::Jpeg);
}

#[test]
fn a_small_image_without_alpha_stays_png() {
    let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(20, 10, Rgba([5, 6, 7, 255])));
    let input = attach::normalise(img, None).unwrap();
    assert_eq!(input.mime, "image/png");
    assert_eq!((input.width, input.height), (20, 10));
}

#[test]
fn gif_webp_and_jpeg_files_become_png() {
    for name in ["anim.gif", "pic.webp", "photo.jpg", "alpha.png"] {
        let input = attach::from_path(&fixture(name)).unwrap();
        assert_eq!(input.mime, "image/png", "{name}");
        assert_eq!((input.width, input.height), (32, 24), "{name}");
        assert_eq!(
            image::guess_format(&decode(&input)).unwrap(),
            ImageFormat::Png,
            "{name}"
        );
    }
}

#[test]
fn over_5_mb_after_encoding_is_too_large() {
    match attach::normalise(noise(1500, 1100, true), None) {
        Err(AttachError::TooLarge { bytes }) => assert!(bytes > 5 * 1024 * 1024),
        other => panic!("{other:?}"),
    }
}

#[test]
fn from_path_decides_by_content_not_extension() {
    let dir = tempfile::tempdir().unwrap();
    let png = std::fs::read(fixture("alpha.png")).unwrap();
    let odd = dir.path().join("shot.txt");
    std::fs::write(&odd, &png).unwrap();
    assert!(attach::from_path(&odd).is_ok());
    let liar = dir.path().join("fake.png");
    std::fs::write(&liar, "just words").unwrap();
    assert!(matches!(
        attach::from_path(&liar),
        Err(AttachError::NotAnImage(_))
    ));
    assert!(matches!(
        attach::from_path(&dir.path().join("none.png")),
        Err(AttachError::Io(_))
    ));
    assert!(matches!(
        attach::from_path(dir.path()),
        Err(AttachError::NotAnImage(_))
    ));
}

fn spaced() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("my pictures");
    std::fs::create_dir(&sub).unwrap();
    let path = sub.join("a shot.png");
    std::fs::copy(fixture("alpha.png"), &path).unwrap();
    (dir, path)
}

#[test]
fn a_path_with_spaces_is_found_bare_and_quoted() {
    let (_dir, path) = spaced();
    let shown = path.display().to_string();
    assert_eq!(attach::looks_like_image_path(&shown), Some(path.clone()));
    assert_eq!(
        attach::looks_like_image_path(&format!("\"{shown}\"")),
        Some(path.clone())
    );
    assert_eq!(
        attach::looks_like_image_path(&format!("'{shown}'\r\n")),
        Some(path)
    );
}

#[test]
fn a_file_uri_with_percent_escapes_is_found() {
    let (_dir, path) = spaced();
    let slashed = path
        .display()
        .to_string()
        .replace('\\', "/")
        .replace(' ', "%20");
    let uri = if slashed.starts_with('/') {
        format!("file://{slashed}")
    } else {
        format!("file:///{slashed}")
    };
    assert_eq!(attach::looks_like_image_path(&uri), Some(path));
}

#[test]
fn text_that_is_not_one_existing_image_path_is_none() {
    let (dir, path) = spaced();
    let missing = dir.path().join("gone.png");
    assert_eq!(
        attach::looks_like_image_path(&missing.display().to_string()),
        None
    );
    let two = format!("{}\n{}", path.display(), path.display());
    assert_eq!(attach::looks_like_image_path(&two), None);
    assert_eq!(attach::looks_like_image_path("hello world"), None);
    assert_eq!(attach::looks_like_image_path(""), None);
    let notes = dir.path().join("notes.txt");
    std::fs::write(&notes, "x").unwrap();
    assert_eq!(
        attach::looks_like_image_path(&notes.display().to_string()),
        None
    );
}

fn info() -> ShellInfo {
    ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    }
}

fn shot() -> Result<ImageInput, AttachError> {
    Ok(ImageInput {
        mime: "image/png".into(),
        data: "A".repeat(2732) + "A=",
        width: 640,
        height: 480,
        name: Some("clipboard".into()),
    })
}

fn second() -> Result<ImageInput, AttachError> {
    shot().map(|mut image| {
        image.name = Some("second".into());
        image
    })
}

fn empty() -> Result<ImageInput, AttachError> {
    Err(AttachError::NoImage)
}

fn app() -> App {
    let mut app = App::new(&info());
    app.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    app.clipboard = shot;
    app
}

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    app.on_key(KeyEvent::new(code, mods), Instant::now());
}

fn alt_v(app: &mut App) {
    press(app, KeyCode::Char('v'), KeyModifiers::ALT);
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c), KeyModifiers::NONE);
    }
}

fn enter(app: &mut App) -> Vec<Op> {
    app.on_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        Instant::now(),
    )
    .ops
}

fn prompt_of(ops: &[Op]) -> (String, Vec<ImageInput>) {
    match ops {
        [Op::UserPrompt { text, images }] => (text.clone(), images.clone()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn alt_v_inserts_a_token_at_the_cursor() {
    let mut app = app();
    typed(&mut app, "what is in ");
    alt_v(&mut app);
    typed(&mut app, "?");
    assert_eq!(app.input.text(), "what is in [image 1]?");
    assert_eq!(app.input.attachments().len(), 1);
}

#[test]
fn the_attachment_line_shows_size_kb_and_name_inside_the_frame() {
    let mut app = app();
    alt_v(&mut app);
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let backend = screen.backend();
    let rows = screen_rows(&backend);
    let top = rows.iter().position(|r| r.starts_with('\u{256d}')).unwrap();
    assert!(
        rows[top + 1].starts_with("\u{2502}   image 1 \u{b7} 640x480 \u{b7} 2 KB \u{b7} clipboard"),
        "{rows:?}"
    );
    assert!(
        rows[top + 2].starts_with("\u{2502} \u{203a} [image 1]"),
        "{rows:?}"
    );
    assert!(rows[top + 3].starts_with('\u{2570}'), "{rows:?}");
    let (r, g, b) = crate::tui::theme::rgb(crate::tui::theme::Token::Dim);
    assert_eq!(
        backend.buffer()[(4, top as u16 + 1)].fg,
        ratatui::style::Color::Rgb(r, g, b),
        "the line is dim"
    );
}

#[test]
fn backspace_through_a_token_removes_it_whole_and_drops_the_attachment() {
    let mut app = app();
    typed(&mut app, "see ");
    alt_v(&mut app);
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(app.input.text(), "see ");
    assert!(app.input.attachments().is_empty());
    let mut screen = Screen::new(TestBackend::new(60, 10)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend());
    assert!(rows.iter().all(|r| !r.contains("image 1")), "{rows:?}");
    let (_, images) = prompt_of(&enter(&mut app));
    assert!(images.is_empty());
}

#[test]
fn the_remaining_attachments_keep_their_numbers() {
    let mut app = app();
    alt_v(&mut app);
    typed(&mut app, " ");
    alt_v(&mut app);
    typed(&mut app, " ");
    alt_v(&mut app);
    assert_eq!(app.input.text(), "[image 1] [image 2] [image 3]");
    // the cursor goes behind the middle token, which Backspace takes out whole
    for _ in 0..10 {
        press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    }
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(app.input.text(), "[image 1]  [image 3]");
    let numbers: Vec<u32> = app.input.attachments().iter().map(|a| a.n).collect();
    assert_eq!(numbers, [1, 3]);
    let (text, images) = prompt_of(&enter(&mut app));
    assert_eq!(text, "[image 1]  [image 3]");
    assert_eq!(images.len(), 2);
    assert!(app.input.attachments().is_empty());
}

#[test]
fn images_are_sent_in_the_order_their_tokens_stand_in_the_text() {
    let mut app = app();
    alt_v(&mut app);
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    app.clipboard = second;
    alt_v(&mut app);
    assert_eq!(app.input.text(), "[image 2][image 1]");
    let (_, images) = prompt_of(&enter(&mut app));
    assert_eq!(images[0].name.as_deref(), Some("second"));
    assert_eq!(images[1].name.as_deref(), Some("clipboard"));
}

#[test]
fn esc_clears_every_attachment() {
    let mut app = app();
    alt_v(&mut app);
    alt_v(&mut app);
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.input.is_empty());
    assert!(app.input.attachments().is_empty());
    alt_v(&mut app);
    assert_eq!(app.input.text(), "[image 1]", "numbering starts again");
}

#[test]
fn alt_v_without_a_clipboard_image_shows_the_notice() {
    let mut app = app();
    app.clipboard = empty;
    let now = Instant::now();
    app.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT), now);
    assert!(app.input.is_empty());
    assert_eq!(app.attach_notice(now), Some("clipboard has no image"));
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen.draw(&app, now).unwrap();
    let rows = screen_rows(&screen.backend());
    assert!(rows.iter().any(|r| r == "clipboard has no image"), "{rows:?}");
    app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), now);
    assert_eq!(app.attach_notice(now), None, "the next key clears it");
}

#[test]
fn ctrl_v_without_a_clipboard_image_falls_through_and_with_one_attaches() {
    let mut app = app();
    app.clipboard = empty;
    press(&mut app, KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert!(app.input.attachments().is_empty());
    assert_eq!(app.attach_notice(Instant::now()), None);
    assert!(!app.input.text().contains("[image"));
    app.clipboard = shot;
    press(&mut app, KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert_eq!(app.input.text(), "[image 1]");
}

#[test]
fn pasting_an_image_path_attaches_it_and_other_text_is_text() {
    let (_dir, path) = spaced();
    let mut app = app();
    app.on_paste(&format!("\"{}\"", path.display()));
    assert_eq!(app.input.text(), "[image 1]");
    let line = app.input.attachments()[0].line();
    assert!(line.starts_with("image 1 \u{b7} 32x24 \u{b7} "), "{line}");
    assert!(line.ends_with("\u{b7} a shot.png"), "{line}");
    app.on_paste(" and some words");
    assert_eq!(app.input.text(), "[image 1] and some words");
    assert_eq!(app.input.attachments().len(), 1);
}

#[test]
fn pasting_a_path_to_a_fake_image_attaches_nothing_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let liar = dir.path().join("fake.png");
    std::fs::write(&liar, "words").unwrap();
    let mut app = app();
    app.on_paste(&liar.display().to_string());
    assert!(app.input.is_empty());
    let notice = app.attach_notice(Instant::now()).expect("a notice");
    assert!(
        notice.contains("is not a png, jpeg, gif or webp image"),
        "{notice}"
    );
}

#[test]
fn history_restores_the_text_only() {
    let mut app = app();
    typed(&mut app, "look at ");
    alt_v(&mut app);
    let (_, images) = prompt_of(&enter(&mut app));
    assert_eq!(images.len(), 1);
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.input.text(), "look at [image 1]");
    assert!(app.input.attachments().is_empty());
    let (text, images) = prompt_of(&enter(&mut app));
    assert_eq!(text, "look at [image 1]");
    assert!(images.is_empty());
}

#[test]
fn a_prompt_without_images_sends_none() {
    let mut app = app();
    typed(&mut app, "hello");
    let (text, images) = prompt_of(&enter(&mut app));
    assert_eq!((text.as_str(), images.len()), ("hello", 0));
}

#[tokio::test(flavor = "current_thread")]
async fn run_image_sends_the_images_and_the_tokens_before_the_prompt() {
    let paths = [fixture("alpha.png"), fixture("photo.jpg")];
    let (prompt, images) = prepare(&paths, "describe").unwrap();
    assert_eq!(prompt, "[image 1] [image 2] describe");
    let (front, mut eng) = channel(64);
    let play = async {
        let first = eng.ops.recv().await.expect("a prompt");
        for ev in [
            started("p", None, PermissionMode::Manual),
            turn_started(),
            turn_ended(),
        ] {
            eng.events.send(ev).await.unwrap();
        }
        while let Some(op) = eng.ops.recv().await {
            if op == Op::Shutdown {
                eng.events.send(Event::SessionEnded).await.unwrap();
                break;
            }
        }
        first
    };
    let mut out = Vec::new();
    let (code, first) = tokio::join!(
        run_images(
            front,
            prompt,
            images,
            &mut out,
            OutputStyle::Efficient,
            false,
            None
        ),
        play
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&out));
    match first {
        Op::UserPrompt { text, images } => {
            assert_eq!(text, "[image 1] [image 2] describe");
            assert_eq!(images.len(), 2);
            assert_eq!(images[0].name.as_deref(), Some("alpha.png"));
            assert_eq!(images[1].name.as_deref(), Some("photo.jpg"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn run_image_with_a_bad_path_fails_before_anything_is_sent() {
    let bad = [fixture("alpha.png"), fixture("missing.png")];
    assert!(matches!(prepare(&bad, "x"), Err(AttachError::Io(_))));
}
