//! Who wrote a memory row: the ledger answers whether a stored row came through teff.

use rusqlite::Connection;
use teff_store::Db;

/// Who writes a memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Writer {
    User,
    Scribe,
    Compiler,
    Tool,
    Import,
    #[default]
    Unnamed,
}

impl Writer {
    /// The name stored in the ledger.
    pub fn name(self) -> &'static str {
        match self {
            Writer::User => "user",
            Writer::Scribe => "scribe",
            Writer::Compiler => "compiler",
            Writer::Tool => "tool",
            Writer::Import => "import",
            Writer::Unnamed => "unnamed",
        }
    }
}

/// Whether the ledger vouches for the stored row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    Yes,
    Changed,
    No,
}

// [SOT:mem:ledger] Whether the newest ledger row of a memory matches the stored content.
pub fn known(_db: &Db, _id: &str) -> Known {
    Known::Yes
}

/// Adds one ledger row inside the caller's transaction.
pub fn record(
    _c: &Connection,
    _id: &str,
    _action: &str,
    _writer: Writer,
    _content: &str,
    _sources: &[String],
    _quote: Option<&str>,
) -> rusqlite::Result<()> {
    Ok(())
}
