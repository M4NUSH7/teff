use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::judge_privacy::{self, ConsentGate, RegexRedactor};
use teff_gate::ask::{Asker, Use};
use teff_gate::judge::{
    ContextSource, Judge, JudgeContext, JudgeError, JudgeMode, JudgeReply, JudgeRequest, Limits,
    Redactor, Tier,
};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_store::{Db, TeffHome};

fn question() -> Question {
    Question {
        kind: Kind::Noul,
        text: "in scope?".into(),
        options: vec![],
    }
}
fn answer() -> Answer {
    Answer {
        probabilities: vec![0.9],
        decoded: Decoded::Noul(true),
        checkpoint: "judge-model".into(),
        cached: false,
    }
}

#[test]
fn user_patterns_keep_builtin_passes_and_count_every_replacement() {
    let redactor = RegexRedactor::new(
        &["internal-[a-z]+".into()],
        Path::new("/project"),
        vec!["explicit-value".into()],
    )
    .unwrap();
    assert_eq!(redactor.redact("ordinary text"), "ordinary text");
    assert_eq!(redactor.redactions(), 0);
    assert_eq!(
        redactor.redact("token=abc123 internal-team internal-plan explicit-value /outside/private"),
        "token=<redacted> <redacted> <redacted> <redacted> <outside>"
    );
    assert_eq!(redactor.redactions(), 5);
    assert_eq!(
        redactor.redact("<redacted> <outside> ordinary text"),
        "<redacted> <outside> ordinary text"
    );
    assert_eq!(redactor.redactions(), 5);
}

#[test]
fn invalid_patterns_report_zero_based_indexes_and_compile_limits() {
    for (patterns, expected) in [
        (vec!["(".into()], 0),
        (vec!["".into()], 0),
        (vec!["a".repeat(300)], 0),
        ((0..51).map(|_| "safe".into()).collect(), 50),
        (vec!["a{200000}".into()], 0),
        (vec!["safe".into(), "(".into()], 1),
    ] {
        let errors = RegexRedactor::new(&patterns, Path::new("/project"), vec![])
            .err()
            .unwrap();
        assert_eq!(errors[0].index, expected);
        assert_eq!(errors[0].pattern, patterns[expected]);
        assert!(!errors[0].message.is_empty());
    }
}

#[tokio::test]
async fn bad_pattern_install_warns_once_skips_remote_and_asks_no_judge() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[judge]\nmode='remote'\nconsent.google=true\nconsent.jev=true\nredact=['(']\n[providers.mock]\nbase_url='https://mock.invalid/v1'\nformat='chat_completions'\n").unwrap();
    std::fs::write(
        home.join("workflow.json"),
        r#"{"roles":{"judge":["mock/judge-model"]}}"#,
    )
    .unwrap();
    let prepared = teff_core::session::prepare_in(TeffHome::at(&home), &root).unwrap();
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','orchestrator','auto','efficient',0,0)", [])?;
        Ok(())
    }).unwrap();
    let sink = Arc::new(DecisionSink::new(db.clone()));
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let ask = Arc::new(Asker::scripted(Arc::new(move |_, _, qs| {
        count.fetch_add(1, Ordering::Relaxed);
        qs.iter().map(|_| answer()).collect()
    })));
    let mut builder = EngineBuilder::new();
    judge_privacy::install(&mut builder, &prepared, &ask, &sink);
    sink.session("s1");
    sink.session("s1");
    assert!(!ask.has_remote());
    assert_eq!(ask.judge_status().mode, JudgeMode::Off);
    assert_eq!(
        ask.ask(
            Use::Scope,
            &Card {
                text: "safe".into()
            },
            &[question()]
        )[0]
        .decoded,
        Decoded::Unknown
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    db.flush().unwrap();
    let warnings: Vec<String> = db
        .read(|c| {
            let mut statement =
                c.prepare("SELECT message FROM errors WHERE code='gate_warning'")?;
            Ok(statement
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    assert_eq!(
        warnings,
        [
            "judge: invalid judge.redact pattern 1: invalid Rust regex syntax; remote judge off"
        ]
    );
}

#[tokio::test]
async fn bad_pattern_install_keeps_a_judge_that_is_off_off() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[judge]\nmode='off'\nredact=['(']\n").unwrap();
    let prepared = teff_core::session::prepare_in(TeffHome::at(&home), &root).unwrap();
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','orchestrator','auto','efficient',0,0)", [])?;
        Ok(())
    }).unwrap();
    let sink = Arc::new(DecisionSink::new(db.clone()));
    let ask = Arc::new(Asker::scripted(Arc::new(|_, _, qs| qs.iter().map(|_| answer()).collect())));
    let mut builder = EngineBuilder::new();
    judge_privacy::install(&mut builder, &prepared, &ask, &sink);
    sink.session("s1");
    assert_eq!(ask.judge_status().mode, JudgeMode::Off);
    db.flush().unwrap();
    let warnings: Vec<String> = db
        .read(|c| {
            let mut statement = c.prepare("SELECT message FROM errors WHERE code='gate_warning'")?;
            Ok(statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    assert_eq!(
        warnings,
        ["judge: invalid judge.redact pattern 1: invalid Rust regex syntax; remote judge off"]
    );
}

#[derive(Default)]
struct StubRemote(Mutex<Vec<(String, String)>>);
impl Judge for StubRemote {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        Limits {
            max_questions: 12,
            max_card_tokens: 3000,
        }
    }
    fn describe(&self) -> Option<(String, String)> {
        Some(("mock".into(), "judge-model".into()))
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|request| {
                self.0.lock().unwrap().push((
                    request.card.text.clone(),
                    request.context.unwrap().text.clone(),
                ));
                Ok(JudgeReply {
                    answers: request.questions.iter().map(|_| answer()).collect(),
                    usage: None,
                    provider: "mock".into(),
                    model: "judge-model".into(),
                    latency_ms: 1,
                })
            })
            .collect()
    }
}
struct Context;
impl ContextSource for Context {
    fn context(&self, _: Use, _: &Card) -> Option<JudgeContext> {
        Some(JudgeContext {
            text: "token=ctx123 internal-context /outside/context".into(),
            sha: "sha".into(),
        })
    }
}

#[test]
fn remote_receives_redacted_card_and_context_and_store_keeps_the_sent_card() {
    let temp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&temp.path().join("teff.db")).unwrap());
    let sink = Arc::new(DecisionSink::new(db.clone()));
    let ask = Asker::new(
        Arc::new(|text| text.split_whitespace().count()),
        Some(sink),
    );
    let remote = Arc::new(StubRemote::default());
    let redactor = Arc::new(
        RegexRedactor::new(&["internal-[a-z]+".into()], Path::new("/project"), vec![]).unwrap(),
    );
    ask.set_redactor(redactor.clone());
    ask.set_remote(remote.clone());
    ask.set_context_source(Arc::new(Context));
    ask.set_mode(JudgeMode::Remote);
    let answers = ask.ask(
        Use::Scope,
        &Card {
            text: "token=abc123 internal-team /outside/private".into(),
        },
        &[question()],
    );
    assert_eq!(answers[0].decoded, Decoded::Noul(true));
    let expected = "token=<redacted> <redacted> <outside>";
    assert_eq!(
        *remote.0.lock().unwrap(),
        [(expected.into(), expected.into())]
    );
    assert_eq!(redactor.redactions(), 6);
    db.flush().unwrap();
    let stored: (String, String) = db
        .read(|c| {
            Ok(c.query_row("SELECT card,judge FROM judge_answers", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?)
        })
        .unwrap();
    assert_eq!(stored, (expected.into(), "remote".into()));
}

#[tokio::test]
async fn consent_revocation_changes_new_calls_and_preserves_history() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let home = TeffHome::at(temp.path().join("home"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    // An explicit judge list keeps `judge_source::install` from starting a probe of its own.
    let mock = "[providers.mock]\nbase_url='https://mock.invalid/v1'\nformat='chat_completions'\n";
    std::fs::write(home.config_toml(), format!("[judge]\nconsent.google=true\nconsent.jev=true\n{mock}")).unwrap();
    std::fs::write(
        home.root().join("workflow.json"),
        r#"{"roles":{"judge":["mock/judge-model"]}}"#,
    )
    .unwrap();
    let prepared = teff_core::session::prepare_in(home.clone(), &root).unwrap();
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
    let sink = Arc::new(DecisionSink::new(db.clone()));
    let ask = Arc::new(
        Asker::scripted(Arc::new(|_, _, qs| qs.iter().map(|_| answer()).collect()))
            .with_sink(sink.clone()),
    );
    let mut builder = EngineBuilder::new();
    judge_privacy::install(&mut builder, &prepared, &ask, &sink);
    let gate = builder.get::<ConsentGate>().unwrap();
    let remote = Arc::new(StubRemote::default());
    ask.set_remote(remote.clone());
    ask.set_context_source(Arc::new(Context));
    ask.ask(
        Use::Scope,
        &Card {
            text: "safe".into(),
        },
        &[question()],
    );
    for setting in [
        "consent.google=false\nconsent.jev=false",
        "consent.google=false\nconsent.jev=false\nmode='remote'",
        "consent.google=true\nconsent.jev=true\nmode='off'",
    ] {
        std::fs::write(home.config_toml(), format!("[judge]\n{setting}\n{mock}")).unwrap();
        gate.refresh();
        assert!(!ask.judge_status().leaves_machine);
        ask.ask(
            Use::Scope,
            &Card {
                text: "safe".into(),
            },
            &[question()],
        );
    }
    assert_eq!(remote.0.lock().unwrap().len(), 1);
    db.flush().unwrap();
    let count: i64 = db
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM judge_answers", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(count, 4);
}
