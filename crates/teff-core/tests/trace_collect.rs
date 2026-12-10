#[path = "fixtures/trace/support.rs"]
mod support;

use std::path::Path;
use teff_core::protocol::SessionId;
use teff_core::trace::{collect::*, render};
use teff_store::Db;
use support::{ROOT, fixture, trace};

#[test]
fn resolution_latest_exact_prefix_ambiguity_unknown_empty_and_literal_prefix() {
    let (_tmp, db) = fixture();
    for arg in [None, Some("latest"), Some("root-session"), Some("root")] {
        assert_eq!(resolve_session(&db, arg).unwrap().0, "root-session");
    }
    assert_eq!(resolve_session(&db, Some("child")).unwrap().0, "child-session");
    for arg in ["bad-id", "roo", "%___", "root' OR 1=1 --"] { assert!(resolve_session(&db, Some(arg)).is_err()); }
    db.write(|tx| {
        for i in 0..6 {
            tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES (?1,'worker','manual','efficient',0,0)", [format!("root-other-{i}")])?;
        }
        Ok(())
    }).unwrap();
    let error = resolve_session(&db, Some("root")).unwrap_err().to_string();
    assert!(error.contains("ambiguous") && error.contains("root-other-0"));
    assert!(!error.contains("root-other-5"));
    let tmp = tempfile::tempdir().unwrap();
    let empty = Db::open(&tmp.path().join("empty.db")).unwrap();
    assert!(resolve_session(&empty, None).unwrap_err().to_string().contains("no recorded sessions"));
}

#[test]
fn every_summary_part_matches_the_rows() {
    let (_tmp, db) = fixture();
    let t = trace(&db);
    assert_eq!(t.session.turns, 2);
    assert_eq!(t.session.children, 1);
    assert_eq!(t.summary.tokens, vec![
        PhaseTokens { phase: "unknown".into(), calls: 1, input: 50, output: 10, cache_read: 10, cache_write: 0, reasoning: 2, cost_usd: 0.125 },
        PhaseTokens { phase: "worker".into(), calls: 1, input: 100, output: 20, cache_read: 30, cache_write: 5, reasoning: 7, cost_usd: 0.25 },
    ]);
    assert_eq!(t.summary.tools, vec![ToolOutcome { tool: "read".into(), ok: 2, failed: 1, denied: 1, cancelled: 1 }]);
    assert_eq!(t.summary.permissions, PermissionCounts { asked: 3, allowed_once: 1, allowed_always: 1, denied: 1, by_rule: 1, by_mode: 1 });
    assert_eq!(t.summary.gate, vec![GateCount { phase: "plan".into(), behaviour: "fill_gaps".into(), count: 1 }]);
    assert_eq!(t.summary.judge, JudgeSummary {
        total: 3, unknown: 2,
        by_use: vec![JudgeUse { name: "Deviation".into(), total: 1, unknown: 0 }, JudgeUse { name: "NeedsPlan".into(), total: 1, unknown: 1 }, JudgeUse { name: "StepDone".into(), total: 1, unknown: 1 }],
        by_tier: vec![JudgeTier { tier: "fallback".into(), total: 1, unknown: 1 }, JudgeTier { tier: "laya".into(), total: 1, unknown: 0 }, JudgeTier { tier: "remote".into(), total: 1, unknown: 1 }],
    });
    assert_eq!(use_name(17), "OverrideIntent"); assert_eq!(use_name(99), "use 99");
    assert_eq!(t.summary.deviations, DeviationCounts { total: 1, allowed: 1, denied: 0, escalated: 1, defaulted: 1 });
    assert_eq!(t.summary.overrides, vec![OverrideCount { outcome: "granted".into(), count: 1 }]);
    assert_eq!(t.summary.prefix_changes, 1); assert_eq!(t.summary.cost_usd, 0.375);
    assert!(t.notes.is_empty());
    db.write(|tx| {
        tx.execute("INSERT INTO agent_messages (session_id,from_agent,to_agent,kind,subject,decision,decided_by,created_ms) VALUES ('root-session','child','root','deviation','Denied','deny','orchestrator',2400)", [])?;
        tx.execute("INSERT INTO agent_messages (session_id,from_agent,to_agent,kind,subject,answer,decided_by,created_ms) VALUES ('root-session','child','root','deviation','Allowed','allow','judge',2401)", [])?;
        Ok(())
    }).unwrap();
    assert_eq!(trace(&db).summary.deviations, DeviationCounts { total: 3, allowed: 2, denied: 1, escalated: 2, defaulted: 1 });
}

#[test]
fn loop_runs_are_reported_once_and_do_not_cross_sessions() {
    let (_tmp, db) = fixture();
    let findings = trace(&db).summary.loops;
    assert_eq!(findings, vec![
        LoopFinding { kind: "repeated_failure".into(), tool: "read".into(), count: 3, first_turn: 2 },
        LoopFinding { kind: "repeated_call".into(), tool: "read".into(), count: 3, first_turn: 1 },
    ]);
    db.write(|tx| {
        for i in 4..6 {
            tx.execute("INSERT INTO tool_calls (id,session_id,turn,tool,input,status,created_at) VALUES (?1,'root-session',1,'read',?2,'ok',?3)", rusqlite::params![format!("extra{i}"), r#"{"path":"src/lib.rs"}"#, 1300+i])?;
        }
        Ok(())
    }).unwrap();
    let t = trace(&db);
    assert_eq!(t.summary.loops.iter().filter(|l| l.kind == "repeated_call").map(|l| l.count).collect::<Vec<_>>(), vec![5]);
    assert_eq!(t.timeline.iter().filter(|e| e.kind == EntryKind::Loop && e.text.starts_with("repeated_call")).count(), 1);
}

#[test]
fn timeline_is_stable_on_ties_and_contains_child_shell_and_state_changes() {
    let (_tmp, db) = fixture();
    let t = trace(&db);
    assert!(t.timeline.windows(2).all(|p| p[0].at_ms <= p[1].at_ms));
    assert_eq!(t.timeline.iter().filter(|e| e.at_ms == 1000).map(|e| e.kind).collect::<Vec<_>>(), vec![EntryKind::Prompt, EntryKind::Prompt, EntryKind::State]);
    assert!(t.timeline.iter().any(|e| e.session == "child-session" && e.kind == EntryKind::Error));
    assert!(t.timeline.iter().any(|e| e.kind == EntryKind::UserShell));
    assert!(t.timeline.iter().any(|e| e.kind == EntryKind::State && e.text.contains("prefix changed")));
    assert_eq!(t, trace(&db));
}

#[test]
fn all_renderers_redact_secrets_and_outside_paths_before_truncation() {
    let (_tmp, db) = fixture();
    let secret = "sk-example-secret-value";
    db.write(move |tx| {
        let text = format!("{secret} /private/hidden.txt ../outside/file.txt C:\\private\\hidden.txt");
        tx.execute("UPDATE messages SET content = ?1", [&text])?;
        tx.execute("UPDATE tool_calls SET input = ?1, output = ?2", rusqlite::params![serde_json::json!({"path": text}).to_string(), "hidden tool output"])?;
        tx.execute("UPDATE overrides SET action = ?1, user_text = ?1", [&text])?;
        tx.execute("UPDATE errors SET message = ?1", [&text])?;
        tx.execute("UPDATE agent_messages SET subject = ?1, body = ?1", [&text])?;
        Ok(())
    }).unwrap();
    let t = trace(&db);
    for output in [render::text(&t), render::markdown(&t), render::json(&t)] {
        for hidden in [secret, "/private/", "../outside/", "C:\\private", "hidden tool output"] { assert!(!output.contains(hidden), "leaked {hidden}"); }
        assert!(output.contains("redacted") && output.contains("outside project"));
    }
    assert_eq!(sanitize("/trace/project/src/a.rs", Path::new(ROOT)), "src/a.rs");
}

#[test]
fn absent_later_tables_are_empty_with_notes_and_cycles_terminate() {
    let (_tmp, db) = fixture();
    db.write(|tx| {
        tx.execute("DROP TABLE overrides", [])?;
        tx.execute("DROP TABLE agent_messages", [])?;
        tx.execute("UPDATE sessions SET parent_id = ?1 WHERE id = ?2", ["child-session", "root-session"])?;
        Ok(())
    }).unwrap();
    let t = collect(&db, &SessionId("root-session".into()), Path::new(ROOT)).unwrap();
    assert_eq!(t.summary.deviations, DeviationCounts::default());
    assert!(t.summary.overrides.is_empty());
    assert_eq!(t.notes, vec!["no agent_messages in this database", "no overrides in this database"]);
    assert_eq!(t.session.children, 1);
}

// Both fixture sessions end in `ession`, so the four-digit ids collide and both use six.
#[test]
fn entries_name_their_agent_with_the_internal_label_and_the_display_id() {
    let (_tmp, db) = fixture();
    let t = trace(&db);
    let agent_of = |session: &str| t.timeline.iter().find(|e| e.session == session).unwrap().agent.clone();
    assert_eq!(agent_of("root-session").as_deref(), Some("orchestrator O-ESSION"));
    assert_eq!(agent_of("child-session").as_deref(), Some("child C-ESSION"));
    assert!(t.timeline.iter().all(|e| e.agent.is_some()), "every session of the fixture is an agent's");
    let text = render::text(&t);
    assert!(text.contains("[root-ses orchestrator O-ESSION]") && text.contains("[child-se child C-ESSION]"), "{text}");
    let md = render::markdown(&t);
    assert!(md.contains("[root-session orchestrator O-ESSION]") && md.contains("[child-session child C-ESSION]"), "{md}");
    let json: serde_json::Value = serde_json::from_str(&render::json(&t)).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["timeline"][0]["agent"], "orchestrator O-ESSION");
    assert!(json["timeline"].as_array().unwrap().iter().any(|e| e["agent"] == "child C-ESSION"));
}

#[test]
fn only_agent_keeps_the_timeline_of_the_named_agent_and_notes_it() {
    for input in ["child", "C-ESSION", "c-ession", "c-sion"] {
        let (_tmp, db) = fixture();
        let mut t = trace(&db);
        let all = t.timeline.len();
        only_agent(&mut t, input).unwrap();
        assert!(!t.timeline.is_empty() && t.timeline.len() < all, "{input}");
        assert!(t.timeline.iter().all(|e| e.session == "child-session"), "{input}");
        assert_eq!(t.notes.last().map(String::as_str), Some("timeline limited to child C-ESSION"), "{input}");
    }
}

#[test]
fn only_agent_names_both_six_digit_ids_when_the_digits_match_two_agents() {
    let (_tmp, db) = fixture();
    let mut t = trace(&db);
    let all = t.timeline.len();
    for input in ["sion", "ESSION"] {
        let error = only_agent(&mut t, input).unwrap_err().to_string();
        assert!(error.contains("O-ESSION") && error.contains("C-ESSION"), "{input}: {error}");
    }
    assert_eq!(t.timeline.len(), all, "an error leaves the timeline whole");
    for input in ["ffff", "ession-c", ""] {
        let error = only_agent(&mut t, input).unwrap_err().to_string();
        assert!(error.contains("no agent"), "{input}: {error}");
    }
    only_agent(&mut t, "o-sion").unwrap();
    assert!(t.timeline.iter().all(|e| e.session == "root-session"));
}
