use std::path::Path;
use std::sync::{Arc, Mutex};

use teff_core::engine::EngineBuilder;
use teff_core::judge_context::JudgeContextSource;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory};
use teff_core::protocol::SessionId;
use teff_core::session::{Prepared, prepare_in};
use teff_gate::ask::{AnswerSink, Asker, Use};
use teff_gate::judge::{
    AnswerMeta, ContextSource, Judge, JudgeError, JudgeMode, JudgeReply, JudgeRequest, Limits, Tier,
};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_store::{Db, TeffHome};

fn prepared(root: &Path, home: &Path) -> Prepared {
    std::fs::create_dir_all(root).unwrap();
    prepare_in(TeffHome::at(home.to_path_buf()), root).unwrap()
}

fn seed(db: &Db) {
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id,role,title,mode,output_style,created_at,updated_at) VALUES ('context-session','orchestrator','phase: 12 wave: W2','auto','efficient',0,0)", [])?;
        tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('unrelated','orchestrator','auto','efficient',0,0)", [])?;
        for (id, tool, status, approval, exit, time, session) in [
            ("1", "shell", "ok", None, Some(0), 1, "context-session"),
            ("2", "edit", "denied", Some("deny"), None, 2, "context-session"),
            ("3", "unrelated-tool", "ok", None, Some(0), 3, "unrelated"),
            ("4", "unfinished-tool", "running", None, None, 4, "context-session"),
        ] {
            tx.execute("INSERT INTO tool_calls (id,session_id,turn,tool,input,status,approval,exit_code,created_at) VALUES (?1,?2,1,?3,'{}',?4,?5,?6,?7)", rusqlite::params![id, session, tool, status, approval, exit, time])?;
        }
        tx.execute("INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,behaviour,hard,soft,missing,conflicts,evidence_refs,evidence,created_at) VALUES ('gate1','context-session',1,'t3','plan',1,'yes',0.82,'proceed','[]','[]','[]','[]','[]',?1,3)",
            [serde_json::json!({"plan":{"understanding":"private understanding", "tasks":[{"id":"t3","title":"fixture task","steps":[],"write_set":["src/a.rs"],"verification":[],"requirements":[],"files":[],"symbols":[],"new_dependencies":[],"est_lines":1}]}}).to_string()])?;
        Ok(())
    }).unwrap();
}

fn source(p: &Prepared, db: Arc<Db>) -> Arc<JudgeContextSource> {
    let source = Arc::new(JudgeContextSource::new(&mut EngineBuilder::new(), p, db));
    source.bind_session(SessionId("context-session".into()), 1);
    source
}

fn card() -> Card {
    Card {
        text: "fixture task".into(),
    }
}

#[test]
fn gathers_branch_dirty_actions_accepted_decisions_and_memory_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "--initial-branch=fixture"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    std::fs::write(root.join(".git/info/exclude"), "docs/\n.teff/.gitignore\n").unwrap();
    std::fs::write(root.join("a.txt"), "a").unwrap();
    std::fs::write(root.join("b.txt"), "b").unwrap();
    let adrs = root.join("docs/adr");
    std::fs::create_dir_all(&adrs).unwrap();
    for name in ["0011-old.md", "0012-judge.md", "0013-proposed.md"] {
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/judge_context")
                .join(name),
            adrs.join(name),
        )
        .unwrap();
    }
    let mut p = prepared(&root, &tmp.path().join("home"));
    p.settings.config.permissions.mode = teff_core::config::PermissionMode::Auto;
    let db = Arc::new(Db::open(&tmp.path().join("context.db")).unwrap());
    seed(&db);
    let memory = MemoryStore::new(db.clone())
        .insert(&NewMemory::new(
            "fixture task convention body",
            MemoryType::Convention,
        ))
        .unwrap();
    let source = source(&p, db.clone());
    let text = source.context(Use::Scope, &card()).unwrap().text;
    assert!(text.contains("branch: fixture  worktree: main  dirty: 2"));
    assert!(text.contains("phase: 12  wave: W2"));
    assert!(text.contains("permission: auto  plan.enforce: true"));
    assert!(text.contains("write_set: src/a.rs"));
    assert!(text.contains("tool shell ok exit=0 | tool edit denied | approval deny edit | gate task t3 yes 0.82 proceed"));
    assert!(text.contains("0012 Typed judge\n0011 Scope checks"));
    assert!(text.contains(&format!("m-{} convention", memory.short_id())));
    for private in [
        "Proposed title",
        "private body",
        "convention body",
        "private understanding",
        "unrelated-tool",
        "unfinished-tool",
    ] {
        assert!(!text.contains(private));
    }
    assert_eq!(source.context(Use::Scope, &card()).unwrap().text, text);
    std::fs::write(root.join(".git/HEAD"), [255]).unwrap();
    let degraded = source.context(Use::Scope, &card()).unwrap().text;
    assert!(!degraded.contains("branch:"));
    assert!(degraded.contains("[settings]"));
}

fn adr_context(tmp: &tempfile::TempDir) -> (std::path::PathBuf, Arc<JudgeContextSource>) {
    let root = tmp.path().join("project");
    let adrs = root.join("docs/adr");
    std::fs::create_dir_all(&adrs).unwrap();
    let p = prepared(&root, &tmp.path().join("home"));
    let db = Arc::new(Db::open(&tmp.path().join("context.db")).unwrap());
    seed(&db);
    (adrs, source(&p, db))
}

#[test]
fn a_non_utf8_adr_file_drops_only_that_decision() {
    let tmp = tempfile::tempdir().unwrap();
    let (adrs, source) = adr_context(&tmp);
    std::fs::write(
        adrs.join("0012-judge.md"),
        "# ADR 0012 - Typed judge\n\nStatus: Accepted\n",
    )
    .unwrap();
    std::fs::write(
        adrs.join("0014-latin.md"),
        b"# ADR 0014 - caf\xe9\n\nStatus: Accepted\n",
    )
    .unwrap();
    let text = source.context(Use::Scope, &card()).unwrap().text;
    assert!(text.contains("0012 Typed judge"), "{text}");
    assert!(!text.contains("0014"), "{text}");
}

#[test]
fn editing_an_adr_in_place_changes_the_next_context() {
    let tmp = tempfile::tempdir().unwrap();
    let (adrs, source) = adr_context(&tmp);
    let adr = adrs.join("0013-late.md");
    std::fs::write(&adr, "# ADR 0013 - Late rule\n\nStatus: draft\n").unwrap();
    let before = source.context(Use::Scope, &card()).unwrap().text;
    assert!(!before.contains("0013 Late rule"), "{before}");
    std::fs::write(&adr, "# ADR 0013 - Late rule\n\nStatus: accepted\n").unwrap();
    let after = source.context(Use::Scope, &card()).unwrap().text;
    assert!(after.contains("0013 Late rule"), "{after}");
}

#[test]
fn gather_failures_return_none_without_panicking() {
    for missing in ["tool_calls", "gate_decisions", "memories_fts"] {
        let tmp = tempfile::tempdir().unwrap();
        let p = prepared(&tmp.path().join("project"), &tmp.path().join("home"));
        let db = Arc::new(Db::open(&tmp.path().join("context.db")).unwrap());
        seed(&db);
        let source = source(&p, db.clone());
        db.write(move |tx| {
            tx.execute_batch(&format!("DROP TABLE {missing}"))?;
            Ok(())
        })
        .unwrap();
        assert!(
            source.context(Use::Scope, &card()).is_none(),
            "missing {missing}"
        );
    }
    let tmp = tempfile::tempdir().unwrap();
    let p = prepared(&tmp.path().join("project"), &tmp.path().join("home"));
    let db = Arc::new(Db::open(&tmp.path().join("context.db")).unwrap());
    assert!(
        JudgeContextSource::new(&mut EngineBuilder::new(), &p, db)
            .context(Use::Scope, &card())
            .is_none()
    );
}

#[test]
fn linked_head_is_read_without_a_git_command() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let metadata = tmp.path().join("metadata");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&metadata).unwrap();
    std::fs::write(root.join(".git"), "gitdir: ../metadata\n").unwrap();
    std::fs::write(metadata.join("HEAD"), "ref: refs/heads/linked-fixture\n").unwrap();
    let p = prepared(&root, &tmp.path().join("home"));
    let db = Arc::new(Db::open(&tmp.path().join("context.db")).unwrap());
    seed(&db);
    let text = source(&p, db).context(Use::Scope, &card()).unwrap().text;
    assert!(text.contains("branch: linked-fixture  worktree: linked"));
    assert!(!text.contains("dirty:"));
}

#[derive(Default)]
struct Sink(Mutex<Vec<AnswerMeta>>);

impl AnswerSink for Sink {
    fn record(&self, _: Use, _: &Card, _: &Question, _: &Answer) {}
    fn record_judged(&self, _: Use, _: &Card, _: &Question, _: &Answer, meta: &AnswerMeta) {
        self.0.lock().unwrap().push(meta.clone());
    }
}

struct Remote;

impl Judge for Remote {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        Limits {
            max_questions: 12,
            max_card_tokens: 6000,
        }
    }
    fn ask_batch(&self, requests: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        requests
            .iter()
            .map(|request| {
                assert!(request.context.is_some());
                Ok(JudgeReply {
                    answers: request.questions.iter().map(|_| answer()).collect(),
                    usage: None,
                    provider: "fixture".into(),
                    model: "remote-fixture".into(),
                    latency_ms: 0,
                })
            })
            .collect()
    }
}

fn answer() -> Answer {
    Answer {
        probabilities: vec![0.9],
        decoded: Decoded::Noul(true),
        checkpoint: "fixture".into(),
        cached: false,
    }
}

#[test]
fn remote_sink_stores_the_hash_and_local_sink_stores_none() {
    let tmp = tempfile::tempdir().unwrap();
    let p = prepared(&tmp.path().join("project"), &tmp.path().join("home"));
    let db = Arc::new(Db::open(&tmp.path().join("context.db")).unwrap());
    seed(&db);
    let source = source(&p, db);
    let expected = source.context(Use::Scope, &card()).unwrap().sha;
    let sink = Arc::new(Sink::default());
    let remote = Asker::new(Arc::new(teff_core::tokens::count), Some(sink.clone()));
    remote.set_mode(JudgeMode::Remote);
    remote.set_remote(Arc::new(Remote));
    remote.set_context_source(source.clone());
    let question = Question {
        kind: Kind::Noul,
        text: "valid?".into(),
        options: vec![],
    };
    remote.ask(Use::Scope, &card(), std::slice::from_ref(&question));
    let local = Asker::scripted(Arc::new(|_, _, qs| qs.iter().map(|_| answer()).collect()))
        .with_sink(sink.clone());
    local.set_context_source(source);
    local.ask(Use::Scope, &card(), &[question]);
    let rows = sink.0.lock().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].tier, Tier::Remote);
    assert_eq!(rows[0].context_sha.as_deref(), Some(expected.as_str()));
    assert_eq!(rows[1].tier, Tier::Scripted);
    assert_eq!(rows[1].context_sha, None);
}
