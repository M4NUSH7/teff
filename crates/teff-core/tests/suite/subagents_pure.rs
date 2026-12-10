//! Leases, the brief and the return schemas, without an engine.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use teff_core::gate::LeaseCheck;
use teff_core::protocol::AgentId;
use teff_core::subagents::brief::{BRIEF_TOKENS, BriefParts, render, trim_words};
use teff_core::subagents::leases::{Leases, overlaps};
use teff_core::subagents::returns::{self, RETURN_TOKENS};
use teff_core::subagents::{SubRole, label_of};
use teff_core::tokens::count;
use teff_core::tool::WriteSet;

fn ws(entries: &[&str]) -> WriteSet {
    WriteSet { entries: entries.iter().map(|s| s.to_string()).collect() }
}

fn id(s: &str) -> AgentId {
    AgentId(s.to_string())
}

// ---- leases ----

#[test]
fn overlap_is_equal_files_or_a_folder_prefix() {
    assert!(overlaps(&ws(&["a.rs"]), &ws(&["a.rs"])));
    assert!(overlaps(&ws(&["src/"]), &ws(&["src/a.rs"])));
    assert!(overlaps(&ws(&["src/a.rs"]), &ws(&["src/"])));
    assert!(overlaps(&ws(&["src/"]), &ws(&["src/deep/"])));
    assert!(overlaps(&ws(&["./src/"]), &ws(&["src\\a.rs"])));
    assert!(!overlaps(&ws(&["a.rs"]), &ws(&["b.rs"])));
    assert!(!overlaps(&ws(&["src/"]), &ws(&["srcs/a.rs"])), "a prefix of a name is not a folder");
    assert!(!overlaps(&ws(&["src/a.rs"]), &ws(&["src/a.rs.bak"])));
    assert!(!overlaps(&ws(&[]), &ws(&["a.rs"])));
}

#[tokio::test]
async fn overlapping_sets_wait_and_disjoint_ones_do_not() {
    let leases = Leases::new();
    let (a, b, c) = (id("worker-1"), id("worker-2"), id("worker-3"));
    leases.acquire(&a, &ws(&["src/"])).await;
    // Disjoint: at once.
    tokio::time::timeout(Duration::from_millis(500), leases.acquire(&c, &ws(&["docs/readme.md"]))).await.unwrap();
    // Overlapping: waits.
    assert!(!leases.try_acquire(&b, &ws(&["src/a.rs"])));
    let waited = tokio::time::timeout(Duration::from_millis(60), leases.acquire(&b, &ws(&["src/a.rs"]))).await;
    assert!(waited.is_err(), "the lease is held");
    let (leases, b2) = (std::sync::Arc::new(leases), b.clone());
    let l = leases.clone();
    let second = tokio::spawn(async move { l.acquire(&b2, &ws(&["src/a.rs"])).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!second.is_finished());
    leases.release(&a);
    tokio::time::timeout(Duration::from_secs(5), second).await.unwrap().unwrap();
    assert!(leases.holds(Some(&b), "src/a.rs"));
}

#[test]
fn the_lease_check_answers_for_subagents_and_the_session_agent() {
    let leases = Leases::new();
    let a = id("worker-1");
    assert!(leases.try_acquire(&a, &ws(&["src/", "Cargo.toml"])));
    assert!(leases.holds(Some(&a), "src/lib.rs"));
    assert!(leases.holds(Some(&a), "Cargo.toml"));
    assert!(!leases.holds(Some(&a), "README.md"));
    assert!(!leases.holds(Some(&id("worker-2")), "src/lib.rs"), "another agent holds nothing of it");
    assert!(!leases.holds(None, "src/lib.rs"), "the session agent does not hold what a subagent leased");
    assert!(leases.holds(None, "README.md"), "the session agent holds the rest");
    leases.release(&a);
    assert!(leases.holds(None, "src/lib.rs"));
    assert!(!leases.holds(Some(&a), "src/lib.rs"));
}

// ---- brief ----

fn parts<'a>(goal: &'a str, write_set: &'a [String], context: &'a [PathBuf], checks: &'a [String]) -> BriefParts<'a> {
    BriefParts { goal, write_set, context, checks, agent_memory: &[], commands: &[], schema: returns::schema_text(SubRole::Worker) }
}

#[test]
fn the_run_line_survives_a_long_goal() {
    let goal = (0..3000).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    let commands = vec!["python gen.py --out build/".to_string(), "make docs".to_string()];
    let text = render(&BriefParts { commands: &commands, ..parts(&goal, &[], &[], &[]) });
    let lines: Vec<&str> = text.lines().collect();
    let run = lines.iter().position(|l| *l == "after you finish, the harness runs: python gen.py --out build/, make docs; do not run them").expect("the run line is whole");
    assert!(lines[run + 1].starts_with("return: "), "{text}");
    assert!(count(&text) < BRIEF_TOKENS, "{} tokens", count(&text));
}

#[test]
fn the_brief_has_the_fixed_order() {
    let write_set = vec!["src/a.rs".to_string(), "src/b/".to_string()];
    let context = vec![PathBuf::from("/p/src/a.rs")];
    let checks = vec!["cargo test".to_string()];
    let text = render(&parts("add the flag", &write_set, &context, &checks));
    let heads: Vec<&str> = text.lines().map(|l| l.split(':').next().unwrap()).collect();
    assert_eq!(heads[0], "scope");
    assert_eq!(heads[1], "touch only");
    assert_eq!(&text, "scope: add the flag\ntouch only: src/a.rs, src/b/\ncontext: /p/src/a.rs\nchecks: cargo test\nreturn: one JSON object with exactly these fields, nothing else, under 1000 tokens: files_changed (array of strings), check_output (string: the check output, or why you could not run it), summary (string, at most 100 words)\ndone: when the JSON is your whole reply");

    let read_only = render(&parts("look", &[], &[], &[]));
    assert!(read_only.contains("touch only: nothing - read-only") && read_only.contains("checks: none"), "{read_only}");
    assert!(read_only.contains("context: none"));
    let prefixes: Vec<&str> = read_only.lines().map(|l| l.split(':').next().unwrap()).collect();
    assert_eq!(prefixes, ["scope", "touch only", "context", "checks", "return", "done"]);
}

#[test]
fn a_long_goal_and_many_paths_stay_under_500_tokens() {
    let goal = (0..3000).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    let context: Vec<PathBuf> = (0..200).map(|i| PathBuf::from(format!("/project/src/module{i}/file{i}.rs"))).collect();
    let write_set: Vec<String> = (0..80).map(|i| format!("src/module{i}/")).collect();
    let checks: Vec<String> = (0..40).map(|i| format!("cargo test --package crate{i}")).collect();
    let text = render(&parts(&goal, &write_set, &context, &checks));
    assert!(count(&text) < BRIEF_TOKENS, "{} tokens", count(&text));

    // The goal is cut at a word boundary and says so.
    let scope = text.lines().next().unwrap().strip_prefix("scope: ").unwrap();
    let body = scope.strip_suffix('…').expect("the goal was cut");
    assert!(body.starts_with("word0 word1 "), "{body}");
    let last = body.split(' ').next_back().unwrap();
    assert!(goal.split(' ').any(|w| w == last), "{last} is a whole word");

    // The paths beyond the budget are counted.
    let marker = text.lines().find(|l| l.starts_with("… ") && l.ends_with(" more paths")).expect("a path marker");
    let hidden: usize = marker.split(' ').nth(1).unwrap().parse().unwrap();
    let shown = text.lines().filter(|l| l.starts_with("/project/")).count();
    assert!(shown > 0 && hidden > 0 && shown + hidden == 200, "{shown} + {hidden}");
    assert!(text.contains("… ") && text.lines().last().unwrap().starts_with("done: "));
}

#[test]
fn a_short_brief_is_left_alone_and_trimming_respects_words() {
    let text = render(&parts("fix the bug in the parser", &[], &[], &[]));
    assert!(text.starts_with("scope: fix the bug in the parser\n"));
    assert_eq!(trim_words("one two three", 100), "one two three");
    let cut = trim_words(&"alpha ".repeat(500), 20);
    assert!(cut.ends_with('…') && count(&cut) <= 20, "{cut}");
    assert!(cut.trim_end_matches('…').split(' ').all(|w| w == "alpha"));
    assert_eq!(trim_words("word", 0), "");
}

// ---- returns ----

fn words(n: usize) -> String {
    vec!["w"; n].join(" ")
}

#[test]
fn each_role_has_a_schema() {
    let explore = json!({"files": ["a.rs"], "snippets": [{"location": "a.rs:12", "text": "fn a()"}], "summary": "found"});
    let worker = json!({"files_changed": ["a.rs"], "check_output": "ok", "summary": "changed"});
    let reviewer = json!({"approved": false, "issues": [{"severity": "major", "location": "a.rs:3", "text": "bug"}]});
    assert!(returns::validate(SubRole::Explore, &explore.to_string()).is_ok());
    for role in [SubRole::Worker, SubRole::Implementor] {
        assert!(returns::validate(role, &worker.to_string()).is_ok());
    }
    assert!(returns::validate(SubRole::Reviewer, &reviewer.to_string()).is_ok());
    // A role takes only its own shape.
    assert!(returns::validate(SubRole::Worker, &explore.to_string()).is_err());
    assert!(returns::validate(SubRole::Explore, &reviewer.to_string()).is_err());
    assert!(returns::validate(SubRole::Reviewer, &worker.to_string()).is_err());
    assert!(returns::schema_text(SubRole::Explore).starts_with("files (array of strings), snippets"));
    assert!(returns::schema_text(SubRole::Implementor).starts_with("files_changed (array of strings), check_output"));
    assert!(returns::schema_text(SubRole::Reviewer).starts_with("approved (true or false), issues"));
}

#[test]
fn a_fenced_block_is_unwrapped_and_prose_is_not() {
    let body = json!({"files_changed": [], "check_output": "", "summary": "nothing"}).to_string();
    for reply in [format!("```json\n{body}\n```"), format!("```\n{body}\n```"), format!("  {body}\n")] {
        assert!(returns::validate(SubRole::Worker, &reply).is_ok(), "{reply}");
    }
    let err = returns::validate(SubRole::Worker, &format!("Here you go: {body}")).unwrap_err();
    assert!(err.starts_with("not a JSON object"), "{err}");
    assert!(returns::validate(SubRole::Worker, "[1, 2]").unwrap_err().contains("not a JSON object"));
}

#[test]
fn invalid_returns_name_the_problem() {
    let worker = |v: Value| returns::validate(SubRole::Worker, &v.to_string()).unwrap_err();
    assert_eq!(worker(json!({"check_output": "", "summary": ""})), "missing `files_changed`");
    assert_eq!(worker(json!({"files_changed": "a.rs", "check_output": "", "summary": ""})), "`files_changed` must be an array of strings");
    assert_eq!(worker(json!({"files_changed": [], "check_output": 1, "summary": ""})), "`check_output` must be a string");
    assert_eq!(worker(json!({"files_changed": [], "check_output": "", "summary": "", "extra": 1})), "unknown field `extra`");

    let explore = |v: Value| returns::validate(SubRole::Explore, &v.to_string()).unwrap_err();
    let bad_at = json!({"files": [], "snippets": [{"location": "a.rs", "text": "x"}], "summary": ""});
    assert_eq!(explore(bad_at), "snippets[0].location `a.rs` is not file:line");
    assert_eq!(explore(json!({"files": [], "summary": ""})), "missing `snippets`");

    let reviewer = |v: Value| returns::validate(SubRole::Reviewer, &v.to_string()).unwrap_err();
    assert_eq!(reviewer(json!({"approved": "yes", "issues": []})), "`approved` must be true or false");
    let sev = json!({"approved": true, "issues": [{"severity": "huge", "location": "a:1", "text": "x"}]});
    assert!(reviewer(sev).contains("is not blocker, major or minor"));
}

#[test]
fn word_and_token_limits() {
    let explore = |n: usize| json!({"files": [], "snippets": [], "summary": words(n)});
    assert!(returns::validate(SubRole::Explore, &explore(150).to_string()).is_ok());
    assert_eq!(returns::validate(SubRole::Explore, &explore(151).to_string()).unwrap_err(), "`summary` is 151 words; the limit is 150");
    let worker = |n: usize| json!({"files_changed": [], "check_output": "", "summary": words(n)});
    assert!(returns::validate(SubRole::Implementor, &worker(100).to_string()).is_ok());
    assert_eq!(returns::validate(SubRole::Worker, &worker(101).to_string()).unwrap_err(), "`summary` is 101 words; the limit is 100");

    let big = json!({"files_changed": [], "check_output": "lorem ipsum dolor sit amet ".repeat(400), "summary": "ok"});
    let err = returns::validate(SubRole::Worker, &big.to_string()).unwrap_err();
    assert!(err.contains("tokens; the limit is 1000"), "{err}");
    assert_eq!(RETURN_TOKENS, 1000);
    let edge = json!({"files_changed": [], "check_output": "lorem ipsum dolor sit amet ".repeat(150), "summary": "ok"});
    assert!(count(&edge.to_string()) < RETURN_TOKENS);
    assert!(returns::validate(SubRole::Worker, &edge.to_string()).is_ok());
}

#[test]
fn summaries_and_names() {
    assert_eq!(returns::summary(&json!({"summary": "did it", "files_changed": []})), "did it");
    assert_eq!(returns::summary(&json!({"approved": true, "issues": []})), "approved");
    let issue = json!({"severity": "minor", "location": "a:1", "text": "x"});
    assert_eq!(returns::summary(&json!({"approved": false, "issues": [issue.clone(), issue]})), "not approved: 2 issues");
    assert_eq!(returns::files_changed(&json!({"files_changed": ["a", "b"]})), ["a", "b"]);
    assert_eq!(SubRole::parse("implementor"), Some(SubRole::Implementor));
    assert_eq!(SubRole::parse("orchestrator"), None);
    assert_eq!(label_of(&id("explore-12")), "explore");
}
