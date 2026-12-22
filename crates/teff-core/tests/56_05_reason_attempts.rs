//! A commit the decision model stays unsure about is not asked about without end.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use teff_core::config::ReasonsConfig;
use teff_core::history::reasons;
use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Decoded};
use teff_store::{Db, StoreKind, StorePaths};

#[test]
fn an_unsure_commit_is_asked_at_most_three_times() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = StorePaths::at(tmp.path().join("state"));
    let memory = Db::open(&paths.memory_db()).unwrap();
    let code = Db::open_as(&paths.code_db(), StoreKind::Code).unwrap();
    memory
        .write(|tx| {
            Ok(tx.execute_batch(
                "INSERT OR REPLACE INTO reason_state (key, value) VALUES ('since', '0');
                 INSERT INTO memories (id, content, type, created_at, updated_at, symbols, sources)
                 VALUES ('0191abcdef0123456789000000000001', 'uploads retry', 'fact', 1, 1, '[\"upload_retry\"]', '[]')",
            )?)
        })
        .unwrap();
    code.write(|tx| {
        Ok(tx.execute_batch(
            "INSERT INTO h_commits (sha, at, subject, files) VALUES ('abababababababababababababababababababab', 5, 'retry the upload', 1);
             INSERT INTO h_symbols (sha, path, qualified, kind, change)
             VALUES ('abababababababababababababababababababab', 'src/upload.rs', 'upload_retry', 'function', 'changed')",
        )?)
    })
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let unsure = Asker::scripted(Arc::new(move |_, _, questions| {
        seen.fetch_add(1, Ordering::SeqCst);
        let unknown = Answer { probabilities: vec![0.5], decoded: Decoded::Unknown, checkpoint: String::new(), cached: false };
        questions.iter().map(|_| unknown.clone()).collect()
    }));
    let cfg = ReasonsConfig::default();
    for _ in 0..4 {
        reasons::pass(&memory, &code, Some(&unsure), &cfg, 0.9).unwrap();
    }
    let made = calls.load(Ordering::SeqCst);
    assert!(made >= 2, "setup: an unsure commit is asked again: {made}");
    assert!(made <= 3, "at most three calls per commit, made {made}");
}
