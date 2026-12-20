//! One schema file per store line. A file carries its line's `user_version`; a file at another version is refused, never upgraded.

use std::path::Path;

use rusqlite::{Connection, TransactionBehavior};

use crate::error::{Result, StoreError};

/// The schema of one store line and the `user_version` its files carry.
pub(crate) struct Schema {
    sql: &'static str,
    pub(crate) version: i64,
}

/// A project's `memory.teffdb`.
pub(crate) const PROJECT: Schema = Schema { sql: include_str!("0001_schema.sql"), version: 34 };

/// A project's `code.teffdb`; deleting the file loses nothing.
pub(crate) const CODE: Schema = Schema { sql: include_str!("code/0001_schema.sql"), version: 4 };

/// `library/index.db`.
pub(crate) const LIBRARY: Schema = Schema { sql: include_str!("library/0001_schema.sql"), version: 1 };

impl Schema {
    /// Writes the schema into a file that has none; `path` names the file in the refusal of another version.
    pub(crate) fn apply(&self, conn: &mut Connection, path: &Path) -> Result<()> {
        if self.is_current(conn, path)? {
            return Ok(());
        }
        // Asked again under the write lock: another process may have written the schema since.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !self.is_current(&tx, path)? {
            tx.execute_batch(self.sql)?;
            tx.pragma_update(None, "user_version", self.version)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// `true` at this schema, `false` in a file with none; any other version is refused.
    fn is_current(&self, conn: &Connection, path: &Path) -> Result<bool> {
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version != 0 && version != self.version {
            return Err(StoreError::Invalid(format!(
                "{} holds schema {version} and this teff reads schema {}; a store of another teff is not upgraded: move the file aside and teff makes a new one",
                path.display(),
                self.version
            )));
        }
        Ok(version == self.version)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rusqlite::Connection;

    #[test]
    fn each_schema_applies_once_and_refuses_another_version() {
        for schema in [&super::PROJECT, &super::LIBRARY, &super::CODE] {
            let mut conn = Connection::open_in_memory().unwrap();
            schema.apply(&mut conn, Path::new("a store")).unwrap();
            schema.apply(&mut conn, Path::new("a store")).unwrap();
            conn.pragma_update(None, "user_version", schema.version + 1).unwrap();
            let refused = schema.apply(&mut conn, Path::new("a store")).unwrap_err().to_string();
            assert!(refused.starts_with("a store holds schema"), "{refused}");
        }
    }
}
