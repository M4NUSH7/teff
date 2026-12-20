//! `/gate` on a seeded database: bands, last decisions, calibration, routing, the menu.

use crate::commands_common;

use commands_common::*;
use teff_core::protocol::{Event, RowMark};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_store::Db;

const Q2: &str = "Does the plan cover the task?";
const Q3: &str = "Is the change inside the scope?";

fn decision(
    tx: &rusqlite::Transaction,
    id: &str,
    task: &str,
    phase: &str,
    outcome: Option<&str>,
    created: i64,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,
        behaviour,hard,soft,missing,conflicts,evidence_refs,evidence,latency_ms,outcome,
        outcome_notes,created_at,outcome_at)
        VALUES (?1,'seed',1,?2,?3,1,?4,?5,?6,'[]','[]','[]','[]','[]',NULL,NULL,?7,?8,?9,?10)",
        rusqlite::params![
            id,
            task,
            phase,
            if phase == "review" { "no" } else { "yes" },
            if phase == "review" { 0.6 } else { 0.88 },
            if phase == "review" {
                "replan"
            } else {
                "proceed"
            },
            outcome,
            outcome.map(|_| "done"),
            created,
            outcome.map(|_| created + 5),
        ],
    )?;
    Ok(())
}

fn answer(
    tx: &rusqlite::Transaction,
    n: usize,
    use_no: i64,
    question: &str,
    p: Option<f64>,
    decision: Option<&str>,
) -> teff_store::Result<()> {
    let (probabilities, decoded) = match p {
        Some(p) => (format!("[{p}]"), format!("{{\"noul\":{}}}", p >= 0.5)),
        None => ("[0.5]".into(), "\"unknown\"".into()),
    };
    tx.execute(
        "INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,
        probabilities,decoded,checkpoint,cached,gate_decision_id,created_at)
        VALUES (?1,'seed',?2,'sha',?3,?4,'noul','[]',?5,?6,'ck',0,?7,?8)",
        rusqlite::params![
            format!("a{n}"),
            use_no,
            format!("card {n}"),
            question,
            probabilities,
            decoded,
            decision,
            n as i64
        ],
    )?;
    Ok(())
}

/// Twelve decisions (the two oldest fall off the list) and the answers behind the calibration:
/// use 2 -> bucket 0.0-0.1 1 of 1, 0.2-0.3 1 of 1, 0.3-0.4 0 of 1, 0.9-1.0 2 of 3, 1 unknown,
/// 4 without outcome; use 3 -> 0.8-0.9 1 of 1; use 4 is not counted.
fn seed(db: &Db) {
    db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at)
            VALUES ('seed','orchestrator','auto','efficient',0,0)",
            [],
        )?;
        for i in 1..=7 {
            decision(tx, &format!("f{i}"), "F", "plan", None, i * 100)?;
        }
        decision(tx, "d1", "T1", "plan", Some("success"), 1000)?;
        tx.execute(
            "UPDATE gate_decisions SET hard=?1, soft=?2, missing=?3, conflicts=?4,
            evidence_refs=?5, evidence=?6, latency_ms=12, outcome_notes='typecheck failed'
            WHERE id='d1'",
            [
                r#"[{"name":"typecheck","task":"T1","score":null,"passed":false,"detail":"typecheck failed"}]"#,
                r#"[{"name":"coverage","task":null,"score":0.6,"passed":false,"detail":"two files untouched"}]"#,
                r#"[{"check":"lint","detail":"lint not run"},{"check":"fmt","detail":"fmt not run"}]"#,
                r#"[{"memory_id":"m1","severity":"high","summary":"contradicts a decision"}]"#,
                r#"["a.rs","b.rs"]"#,
                r#"{"plan":1}"#,
            ],
        )?;
        decision(tx, "d2", "T2", "review", Some("failure"), 2000)?;
        decision(tx, "d3", "T3", "plan", Some("partial"), 3000)?;
        decision(tx, "d4", "T4", "plan", Some("aborted"), 4000)?;
        decision(tx, "d5", "T5", "plan", None, 5000)?;
        let rows: [(i64, &str, Option<f64>, Option<&str>); 18] = [
            (2, Q2, Some(0.95), Some("d1")),
            (2, Q2, Some(0.92), Some("d1")),
            (2, Q2, Some(0.30), Some("d1")),
            (2, Q2, Some(0.95), Some("d2")),
            (2, Q2, Some(0.05), Some("d2")),
            (2, Q2, Some(0.20), Some("d2")),
            (2, Q2, None, Some("d1")),
            (2, Q2, Some(0.9), Some("d3")),
            (2, Q2, Some(0.9), Some("d4")),
            (2, Q2, Some(0.9), Some("d5")),
            (2, Q2, Some(0.9), None),
            (3, Q3, Some(0.85), Some("d1")),
            (4, "Do the plans conflict?", Some(0.9), Some("d1")),
            (3, Q3, Some(0.1), Some("d3")),
            (9, "Is the requirement met?", None, Some("d2")),
            (9, "Is the requirement met?", Some(0.7), Some("d2")),
            (9, "Is the requirement met?", Some(1.0), Some("d1")),
            (9, "Is the requirement met?", Some(0.0), Some("d3")),
        ];
        for (n, (use_no, q, p, d)) in rows.into_iter().enumerate() {
            answer(tx, n + 1, use_no, q, p, d)?;
        }
        Ok(())
    })
    .unwrap();
}

fn row(label: &str, n: u32, accuracy: &str) -> String {
    format!("  {label:<9}{n:>9}  {accuracy:>8}")
}

async fn open() -> (
    Env,
    teff_core::protocol::FrontEnd,
    teff_core::session::SessionHandle,
) {
    let env = Env::new();
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        |_| {},
    );
    start(&mut front).await;
    seed(&env.db());
    (env, front, handle)
}

#[tokio::test]
async fn gate_prints_bands_last_decisions_calibration_and_the_menu() {
    let (_env, mut front, handle) = open().await;
    let events = command(&mut front, "gate", "").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let lines = said_lines(&events);
    assert!(!lines.iter().any(|l| l.starts_with("last ")), "the decisions are menu rows, not text: {lines:?}");

    let menu = menu_event(&events, "gate").expect("a menu");
    let rows = menu_rows(menu);
    assert_eq!(rows.len(), 10);
    assert_eq!(rows[0].0, "d5");
    assert!(
        rows.iter().all(|(id, _)| id != "f1" && id != "f2"),
        "{rows:?}"
    );
    let Event::Menu { rows: shown, .. } = menu else { unreachable!() };
    let said = |id: &str| shown.iter().find(|r| r.key == id).unwrap_or_else(|| panic!("no row {id}"));
    let (d2, d1) = (said("d2"), said("d1"));
    let words = d2.cells.join(" ");
    assert!(words.contains("T2") && words.contains("review"), "the name of the check: {d2:?}");
    assert!(d2.cells.len() <= 4 && !d2.cells.iter().any(|c| c == "0.60"), "no raw weight column: {d2:?}");
    assert_eq!((d2.mark, d1.mark), (RowMark::Fail, RowMark::On), "{d2:?} {d1:?}");
    // the printed blocks stay behind `/gate stats`
    let lines = said_lines(&command(&mut front, "gate", "stats").await);
    assert_eq!(
        lines[0],
        "bands     proceed >= 0.85   fill 0.75-0.85 (max 2 rounds)   replan below or no (max 2)   missing plan: direct"
    );
    let last: Vec<_> = lines
        .iter()
        .filter(|l| l.starts_with("last ") || l.starts_with("          "))
        .collect();
    assert_eq!(last.len(), 10, "ten decisions: {lines:?}");
    assert!(last[0].starts_with("last      T5"), "{last:?}");
    assert!(last[0].contains("plan    yes 0.88  proceed"), "{last:?}");
    assert!(last[0].contains("0 missing  0 conflicts"), "{last:?}");
    assert!(
        last[4].contains("T1") && last[4].contains("2 missing  1 conflicts"),
        "{last:?}"
    );
    assert!(lines.contains(&"calibration (answers with a known outcome)".to_string()));
    for (label, n, accuracy) in [
        ("0.0-0.1", 1, "100%"),
        ("0.1-0.2", 0, "-"),
        ("0.2-0.3", 1, "100%"),
        ("0.3-0.4", 1, "0%"),
        ("0.8-0.9", 1, "100%"),
        ("0.9-1.0", 4, "75%"),
    ] {
        assert!(
            lines.contains(&row(label, n, accuracy)),
            "{label} {n} {accuracy}: {lines:?}"
        );
    }
    assert!(
        lines.contains(&"unknown   2 answers in the abstain band (not counted)".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"routing   no data yet".to_string()),
        "{lines:?}"
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn gate_per_use_table_counts_all_answers_without_inventing_outcomes() {
    let (env, mut front, handle) = open().await;
    env.db().write(|tx| {
        for use_no in 1..=16 {
            answer(tx, 100 + use_no as usize, use_no, "outside gate", Some(0.9), None)?;
            answer(tx, 200 + use_no as usize, use_no, "unknown outside gate", None, None)?;
        }
        tx.execute("UPDATE judge_answers SET kind='choice', probabilities='[0.1,0.9]', decoded='{\"choice\":1}' WHERE id='a101'", [])?;
        tx.execute("UPDATE judge_answers SET kind='score', probabilities='[0.2,0.8]', decoded='{\"score\":1}' WHERE id='a105'", [])?;
        Ok(())
    }).unwrap();
    {
        let events = command(&mut front, "gate", "stats").await;
        assert!(errors(&events).is_empty(), "{events:?}");
        let lines = said_lines(&events);
        let start = lines
            .iter()
            .position(|l| l.starts_with("per-use answers"))
            .expect("per-use table");
        assert!(lines[start + 1].contains("0.9-1.0"));
        for (i, line) in lines[start + 2..start + 18].iter().enumerate() {
            let cells: Vec<_> = line.split_whitespace().collect();
            let use_no = i + 1;
            assert_eq!(cells[0], use_no.to_string());
            let (asked, unknown) = match use_no {
                2 => ("13", "15%"),
                3 => ("4", "25%"),
                4 => ("3", "33%"),
                9 => ("6", "33%"),
                _ => ("2", "50%"),
            };
            assert_eq!(&cells[1..3], &[asked, unknown], "{line}");
            assert_eq!(cells.len(), 13, "ten accuracy buckets: {line}");
            match use_no {
                2 => assert_eq!(cells[12], "67%"),
                3 => assert_eq!(cells[11], "100%"),
                9 => {
                    assert_eq!(cells[10], "0%");
                    assert_eq!(cells[12], "100%");
                }
                _ => assert!(cells[3..].iter().all(|c| *c == "-"), "{line}"),
            }
        }
    }
    let export = teff_core::gate::view::answers(&env.db(), None).unwrap();
    assert_eq!(export.settled.len(), 11);
    assert_eq!(export.no_outcome, 12);
    assert!(export.settled.iter().all(|s| [2, 3, 9].contains(&s.use_no)));
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_opens_one_decision_with_every_stored_field() {
    let (_env, mut front, handle) = open().await;
    command(&mut front, "gate", "").await;
    let events = menu_action(&mut front, "gate", Some("d1"), "enter", None).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::MenuClosed { .. })),
        "{events:?}"
    );
    let lines = said_lines(&events);
    for want in [
        "decision  d1",
        "task      T1   plan   attempt 1   turn 1   session seed",
        "verdict   yes 0.88  proceed",
        "hard      typecheck [T1]  fail  typecheck failed",
        "soft      coverage  fail 0.60  two files untouched",
        "missing   lint: lint not run",
        "missing   fmt: fmt not run",
        "conflict  m1 High: contradicts a decision",
        "refs      [\"a.rs\",\"b.rs\"]",
        "evidence  {\"plan\":1}",
    ] {
        assert!(lines.iter().any(|l| l == want), "{want}: {lines:?}");
    }
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("when      ") && l.ends_with("latency 12 ms")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("outcome   success (typecheck failed)")),
        "{lines:?}"
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn subcommands_stats_calibration_and_id() {
    let (_env, mut front, handle) = open().await;
    let stats = command(&mut front, "gate", "stats").await;
    assert!(menu_event(&stats, "gate").is_none(), "stats opens no menu");
    assert!(
        said_lines(&stats)
            .iter()
            .any(|l| l.starts_with("calibration"))
    );

    let scope = said_lines(&command(&mut front, "gate", "calibration scope").await);
    assert!(scope.contains(&row("0.8-0.9", 1, "100%")), "{scope:?}");
    assert!(scope.contains(&row("0.9-1.0", 0, "-")), "{scope:?}");
    let req = said_lines(&command(&mut front, "gate", "calibration 9").await);
    assert!(req.contains(&row("0.7-0.8", 1, "0%")), "{req:?}");
    assert!(
        req.iter().any(|l| l.starts_with("unknown   1 answers")),
        "{req:?}"
    );
    let bad = errors(&command(&mut front, "gate", "calibration 4").await);
    assert!(bad[0].contains("unknown use `4`"), "{bad:?}");

    let one = command(&mut front, "gate", "d2").await;
    assert!(menu_event(&one, "gate").is_none());
    assert!(said_lines(&one).iter().any(|l| l == "decision  d2"));
    let none = errors(&command(&mut front, "gate", "zzz").await);
    assert!(none[0].contains("no gate decision `zzz`"), "{none:?}");
    let prefix = errors(&command(&mut front, "gate", "d").await);
    assert!(prefix[0].contains("more than one"), "{prefix:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn routing_block_reads_routing_outcomes_when_the_table_exists() {
    let (env, mut front, handle) = open().await;
    let absent = said_lines(&command(&mut front, "gate", "stats").await);
    assert!(
        absent.contains(&"routing   no data yet".to_string()),
        "{absent:?}"
    );

    env.db()
        .write(|tx| {
            tx.execute_batch(
                "WITH v(task, role, d, c, o) AS (VALUES
                   ('a','worker',0.10,0.9,'success'), ('b','worker',0.20,0.9,'success'),
                   ('c','worker',0.00,0.9,'failure'), ('d','worker',0.30,0.5,'failure'),
                   ('e','impl',0.60,0.5,'success'), ('f','impl',0.75,0.5,'success'),
                   ('g','impl',0.90,0.5,'failure'), ('h','impl',0.90,0.5,NULL))
                 INSERT INTO routing_outcomes (id, session_id, turn, task_id, role, attempt, difficulty,
                   static_difficulty, confidence, outcome, created_at)
                 SELECT 'r-' || task, (SELECT id FROM sessions LIMIT 1), 1, task, role, 0, d, d, c, o, 0 FROM v;",
            )?;
            Ok(())
        })
        .unwrap();
    let lines = said_lines(&command(&mut front, "gate", "stats").await);
    assert!(
        lines.contains(
            &"routing   impl    difficulty 0.5-0.75: 1 tasks 100% ok   >=0.75: 2 tasks 50% ok"
                .to_string()
        ),
        "{lines:?}"
    );
    assert!(
        lines.contains(
            &"          worker  difficulty <0.25: 3 tasks 67% ok   0.25-0.5: 1 tasks 0% ok"
                .to_string()
        ),
        "{lines:?}"
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn an_empty_project_prints_zeros() {
    let env = Env::new();
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        |_| {},
    );
    start(&mut front).await;
    let events = command(&mut front, "gate", "").await;
    let lines = said_lines(&events);
    assert!(
        lines.contains(&"last      no decisions yet".to_string()),
        "{lines:?}"
    );
    assert!(lines.contains(&"unknown   0 answers in the abstain band (not counted)".to_string()));
    assert!(menu_event(&events, "gate").is_none(), "nothing to open");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_per_use_failure_shows_one_line_and_keeps_the_other_blocks() {
    let (env, mut front, handle) = open().await;
    env.db().write(|tx| {
        tx.execute(
            "INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,
            probabilities,decoded,checkpoint,cached,gate_decision_id,created_at)
            VALUES ('bad','seed','not a number','sha','card','q','noul','[]','[0.5]','\"unknown\"','ck',0,NULL,99)",
            [],
        )?;
        Ok(())
    }).unwrap();
    let events = command(&mut front, "gate", "").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(menu_rows(menu_event(&events, "gate").expect("a menu")).iter().any(|r| r.0 == "d5"), "{events:?}");
    let events = command(&mut front, "gate", "stats").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let lines = said_lines(&events);
    assert!(lines[0].starts_with("bands     proceed"), "{lines:?}");
    assert!(lines.contains(&row("0.9-1.0", 4, "75%")), "{lines:?}");
    let unavailable: Vec<_> = lines.iter().filter(|l| l.starts_with("per-use   unavailable")).collect();
    assert_eq!(unavailable.len(), 1, "{lines:?}");
    assert!(!lines.iter().any(|l| l.starts_with("per-use answers")), "{lines:?}");
    assert!(lines.contains(&"routing   no data yet".to_string()), "{lines:?}");
    finish(front, handle).await;
}

// ---- unit 05: the unsure band, first_p and the suggested band ----

#[tokio::test]
async fn calibration_header_names_the_band_in_force_and_gate_keeps_its_header() {
    let (_env, mut front, handle) = open().await;
    let lines = said_lines(&command(&mut front, "gate", "calibration").await);
    assert!(
        lines.contains(&"calibration (answers with a known outcome; unsure band 0.30-0.90)".to_string()),
        "{lines:?}"
    );
    let overview = said_lines(&command(&mut front, "gate", "stats").await);
    assert!(overview.contains(&"calibration (answers with a known outcome)".to_string()), "{overview:?}");
    finish(front, handle).await;
}

fn settled(p: Option<f64>, first_p: Option<f64>, truth: bool) -> teff_core::gate::view::Settled {
    teff_core::gate::view::Settled { use_no: 2, question: "q".into(), card: "c".into(), p, first_p, truth }
}

fn rows_of(p: f64, n: usize, truths: impl Fn(usize) -> bool) -> Vec<teff_core::gate::view::Settled> {
    (0..n).map(|i| settled(Some(p), Some(p), truths(i))).collect()
}

// 20 sure yeses at 0.95, 10 mixed at 0.7, 10 mixed at 0.3, 20 sure noes at 0.05.
fn separated() -> Vec<teff_core::gate::view::Settled> {
    let mut rows = rows_of(0.95, 20, |_| true);
    rows.extend(rows_of(0.7, 10, |i| i % 2 == 0));
    rows.extend(rows_of(0.3, 10, |i| i % 2 == 0));
    rows.extend(rows_of(0.05, 20, |_| false));
    rows
}

#[test]
fn separated_answers_give_the_expected_band_and_the_target_moves_it() {
    use teff_core::gate::view::{Suggested, suggest};
    assert_eq!(suggest(&separated(), 0.95), Ok(Suggested { low: Some(0.29), high: Some(0.71) }));
    assert_eq!(suggest(&separated(), 0.80), Ok(Suggested { low: Some(0.50), high: Some(0.50) }));
}

#[test]
fn overlapping_answers_keep_the_current_bounds() {
    use teff_core::gate::view::{Suggested, suggest};
    let rows = rows_of(0.5, 40, |i| i % 2 == 0);
    assert_eq!(suggest(&rows, 0.95), Ok(Suggested { low: None, high: None }));
}

#[test]
fn fewer_than_thirty_answers_with_a_probability_report_how_many_there_are() {
    use teff_core::gate::view::suggest;
    assert_eq!(suggest(&rows_of(0.95, 29, |_| true), 0.95), Err(29));
    let mut rows = rows_of(0.95, 25, |_| true);
    rows.extend((0..5).map(|_| settled(None, None, true)));
    assert_eq!(suggest(&rows, 0.95), Err(25));
}

#[test]
fn unsure_rows_count_through_first_p_while_p_stays_null() {
    use teff_core::gate::view::{Suggested, suggest};
    let mut rows: Vec<_> = (0..20).map(|_| settled(None, Some(0.95), true)).collect();
    rows.extend((0..10).map(|_| settled(None, Some(0.05), false)));
    assert!(rows.iter().all(|s| s.p.is_none()));
    assert_eq!(suggest(&rows, 0.95), Ok(Suggested { low: Some(0.50), high: Some(0.50) }));
}

#[test]
fn the_share_sent_to_the_reviewer_is_the_answers_inside_the_band() {
    use teff_core::gate::view::unsure_share;
    let rows = separated();
    assert_eq!(unsure_share(&rows, 0.30, 0.90), Some(20.0 / 60.0));
    assert_eq!(unsure_share(&rows, 0.31, 0.69), Some(0.0));
    assert_eq!(unsure_share(&[], 0.30, 0.90), None);
}

#[test]
fn answers_carry_first_p_from_first_probabilities_and_p_keeps_its_meaning() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at)
            VALUES ('s','orchestrator','auto','efficient',0,0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,
            behaviour,hard,soft,missing,conflicts,evidence_refs,outcome,created_at)
            VALUES ('d','s',1,'T','plan',1,'yes',0.9,'proceed','[]','[]','[]','[]','[]','success',1)",
            [],
        )?;
        // id, probabilities, decoded, first_probabilities
        for (id, probabilities, decoded, first) in [
            ("unsure", "[0.5]", "\"unknown\"", Some("[0.5]")),
            ("resolved", "[1.0]", "{\"noul\":true}", Some("[0.55]")),
            ("plain", "[0.2]", "{\"noul\":false}", None),
            ("fallback", "[]", "\"unknown\"", None),
        ] {
            tx.execute(
                "INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,
                probabilities,decoded,checkpoint,cached,gate_decision_id,created_at,first_probabilities,judge)
                VALUES (?1,'s',2,'sha',?1,'q','noul','[]',?2,?3,'ck',0,'d',1,?4,'remote')",
                rusqlite::params![id, probabilities, decoded, first],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let found = teff_core::gate::view::answers(&db, None).unwrap();
    let by = |card: &str| found.settled.iter().find(|s| s.card == card).map(|s| (s.p, s.first_p)).unwrap();
    assert_eq!(by("unsure"), (None, Some(0.5)));
    assert_eq!(by("resolved"), (Some(1.0), Some(0.55)));
    // a remote row without first probabilities (written before migration 0024) is not calibration data
    assert_eq!(by("plain"), (Some(0.2), None));
    assert_eq!(by("fallback"), (None, None));
}
