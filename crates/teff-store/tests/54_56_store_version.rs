//! 54-56: the refusal of a store at another schema version says what to do.

use rusqlite::Connection;
use teff_store::{Db, StoreKind};

#[test]
fn a_store_of_another_schema_says_to_move_the_file_aside() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("memory.teffdb");
    {
        let conn = Connection::open(&path).expect("create the file");
        conn.pragma_update(None, "application_id", StoreKind::Memory.application_id()).expect("application_id");
        conn.pragma_update(None, "user_version", 33).expect("user_version");
        conn.execute_batch("CREATE TABLE t(x);").expect("a table");
    }
    let refused = Db::open(&path).map(|_| ()).unwrap_err().to_string();
    assert!(refused.contains("move the file aside and teff makes a new one"), "{refused}");
}
