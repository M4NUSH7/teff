//! `teff resume [id]`: reopen the project's latest session, or the one named.

use teff_core::commands::{recent_sessions, resolve_session};
use teff_core::when;
use teff_core::protocol::SessionId;
use teff_core::session::Prepared;
use teff_store::Db;

/// Which earlier session to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Which {
    /// The project's most recent session.
    Latest,
    /// A session id, or a prefix that names one.
    Id(String),
}

impl Which {
    pub fn from_arg(id: Option<&str>) -> Self {
        match id {
            Some(id) => Which::Id(id.to_string()),
            None => Which::Latest,
        }
    }
}

/// The session `which` names in the project `prepared` describes. An unknown id is an error
/// that lists the five most recent sessions.
pub fn pick(prepared: &Prepared, which: &Which) -> Result<SessionId, String> {
    let path = prepared.paths.memory_db();
    if !path.is_file() {
        return Err("no earlier session in this project".into());
    }
    let db = Db::open(&path).map_err(|e| e.to_string())?;
    pick_in(&db, which)
}

pub fn pick_in(db: &Db, which: &Which) -> Result<SessionId, String> {
    match which {
        Which::Latest => recent_sessions(db, 1, None)
            .map_err(|e| e.to_string())?
            .pop()
            .map(|s| SessionId(s.id))
            .ok_or_else(|| "no earlier session in this project".to_string()),
        Which::Id(text) => resolve_session(db, text).map(SessionId).map_err(|e| {
            let recent = recent_sessions(db, 5, None).unwrap_or_default();
            if recent.is_empty() {
                return format!("{e}; this project has no earlier session");
            }
            let mut message = format!("{e}; the most recent sessions:");
            for s in recent {
                let mut line = format!("  {}  {}  {}", s.id, when::local_now(s.started), s.title);
                if let Some(branch) = s.branch.as_deref().filter(|b| !b.is_empty()) {
                    line.push_str(&format!("  {branch}"));
                }
                message.push('\n');
                message.push_str(&line);
            }
            message
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded() -> (tempfile::TempDir, Db) {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("teff.db")).unwrap();
        db.write(|tx| {
            for (id, created, prompt) in [
                ("aaaa1111", 1_000, Some("first prompt")),
                ("bbbb2222", 2_000, Some("second prompt\nwith a second line")),
                ("cccc3333", 3_000, None),
            ] {
                tx.execute(
                    "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at)
                     VALUES (?1, 'orchestrator', 'manual', 'efficient', ?2, ?2)",
                    rusqlite::params![id, created],
                )?;
                if let Some(prompt) = prompt {
                    tx.execute(
                        "INSERT INTO messages (id, session_id, turn, seq, role, content, created_at)
                         VALUES (?1, ?2, 1, 0, 'user', ?3, ?4)",
                        rusqlite::params![format!("m-{id}"), id, prompt, created],
                    )?;
                }
            }
            Ok(())
        })
        .unwrap();
        (tmp, db)
    }

    #[test]
    fn latest_is_the_newest_session_that_holds_messages() {
        let (_tmp, db) = seeded();
        assert_eq!(pick_in(&db, &Which::Latest).unwrap(), SessionId("bbbb2222".into()));
    }

    #[test]
    fn an_id_or_a_unique_prefix_names_a_session() {
        let (_tmp, db) = seeded();
        assert_eq!(pick_in(&db, &Which::Id("aaaa1111".into())).unwrap().0, "aaaa1111");
        assert_eq!(pick_in(&db, &Which::Id("aaaa".into())).unwrap().0, "aaaa1111");
    }

    #[test]
    fn an_unknown_id_lists_the_most_recent_sessions() {
        let (_tmp, db) = seeded();
        let e = pick_in(&db, &Which::Id("zzzz".into())).unwrap_err();
        assert!(e.starts_with("no session `zzzz`; the most recent sessions:"), "{e}");
        let listed: Vec<&str> = e.lines().skip(1).collect();
        assert_eq!(listed.len(), 2, "{e}");
        assert!(listed[0].contains("bbbb2222") && listed[0].ends_with("second prompt"), "{e}");
        assert!(listed[1].contains("aaaa1111") && listed[1].ends_with("first prompt"), "{e}");
    }

    #[test]
    fn a_project_without_sessions_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("teff.db")).unwrap();
        assert_eq!(pick_in(&db, &Which::Latest).unwrap_err(), "no earlier session in this project");
        let e = pick_in(&db, &Which::Id("x".into())).unwrap_err();
        assert!(e.contains("no earlier session"), "{e}");
    }
}
