//! Tier 1 recall scorer, Wilson interval and set loader, on a 6-question fixture.

use std::cell::RefCell;

use teff_core::memory::ask::{AskAnswer, AskPipeline, AskRequest, Packet};
use teff_core::memory::eval::{Category, EvalSet, Phrasing, queries, queries_with, score_tier1, score_tier1_with, wilson};

/// A pipeline answering a question that holds a needle with that text, else nothing.
struct Answers(Vec<(&'static str, String)>);

impl AskPipeline for Answers {
    fn ask(&self, req: &AskRequest, _budget: usize) -> std::result::Result<AskAnswer, String> {
        let text = self
            .0
            .iter()
            .find(|(needle, _)| req.question.contains(*needle))
            .map(|(_, text)| text.to_string())
            .unwrap_or_default();
        Ok(AskAnswer { packet: Packet::default(), text })
    }
}

const FIXTURE: &str = r#"
[[question]]
id = "q1"
category = "who"
text = "Which learning covers compile retries"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["learn:57"]
phrased_by = "author"

[[question]]
id = "q2"
category = "when"
text = "When did Jev become the default judge"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["adr:0019"]
phrased_by = "second"

[[question]]
id = "q3"
category = "why"
text = "Why does Judge ship float16 weights"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["adr:0005"]
phrased_by = "second"

[[question]]
id = "q4"
category = "decision"
text = "What did ADR 0021 decide about declared commands"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["adr:0021", "learn:68"]
phrased_by = "author"

[[question]]
id = "q5"
category = "multi-hop"
text = "Which ADR replaced the rule behind learning 57"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["adr:0032"]
phrased_by = "second"

[[question]]
id = "q6"
category = "abstention"
text = "Who deployed teff to Mars"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = []
phrased_by = "second"
"#;

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// A scripted backend: what each fixture question's queries find.
fn scripted(query: &str, _limit: usize) -> Vec<String> {
    if query.contains("retries") {
        ids(&["mem:a", "mem:b", "learn:57"])
    } else if query.contains("float16") {
        // Only the narrow (three word) query finds it; q3 also says "judge", so this branch comes first.
        if query.split_whitespace().count() == 3 { ids(&["adr:0005"]) } else { ids(&["mem:x"]) }
    } else if query.contains("judge") {
        // The gold id is the sixth result: outside the top 5.
        ids(&["mem:1", "mem:2", "mem:3", "mem:4", "mem:5", "adr:0019", "mem:7"])
    } else if query.contains("declared") {
        ids(&["learn:68", "dec:1"])
    } else if query.contains("mars") {
        Vec::new()
    } else {
        ids(&["mem:z"])
    }
}

fn fixture() -> EvalSet {
    EvalSet::parse(FIXTURE).expect("the fixture parses")
}

fn agentic_setup() -> (tempfile::TempDir, teff_core::memory::tools::MemoryTools, teff_core::tool::ToolCx) {
    use std::sync::Arc;
    use teff_core::protocol::{CallId, Role, SessionId};
    use teff_store::{Db, TeffHome};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir_all(root.join(".teff")).unwrap();
    let prepared = teff_core::session::prepare_in(TeffHome::at(tmp.path().join("home")), &root).unwrap();
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
    let settings = Arc::new(prepared.settings);
    let tools = teff_core::memory::tools::MemoryTools::new(db.clone(), root.clone(), settings.clone());
    let (_, cancel) = tokio::sync::watch::channel(false);
    let cx = teff_core::tool::ToolCx {
        session: SessionId("eval-test".into()), turn: 1, call: CallId("eval-call".into()),
        role: Role::Orchestrator, agent: None, root, folder: prepared.folder, db,
        harness: teff_core::config::HarnessCell::new(settings.config.harness), settings,
        index: None, write_set: None, cancel, access: None, jobs: None,
    };
    (tmp, tools, cx)
}

#[tokio::test]
async fn agentic_mode_uses_real_tools_and_counts_turns_to_first_gold() {
    use serde_json::json;
    use std::sync::Arc;
    use teff_core::memory::eval::score_agentic;
    use teff_core::memory::{MemoryStore, MemoryType, NewMemory};
    use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
    use teff_core::tool::{AgentInfo, ToolProvider};
    let (_tmp, memory, cx) = agentic_setup();
    let mut gold = NewMemory::new("Gold evidence", MemoryType::Fact);
    gold.id = Some("gold".into());
    MemoryStore::new(memory.db.clone()).insert(&gold).unwrap();
    let mut set = fixture();
    set.questions = vec![set.questions[0].clone(), set.questions[1].clone(), set.questions[5].clone()];
    set.questions[0].gold = vec!["mem:gold".into()];
    let provider = ScriptedProvider::new(vec![
        tool_reply("", &[("c1", "memory", json!({"op": "ask", "question": "absentword"}))]),
        tool_reply("", &[("c2", "memory", json!({"op": "ask", "question": "gold evidence"}))]),
        text_reply("adr:0019 is the answer"),
        tool_reply("", &[("c3", "memory", json!({"op": "ask", "question": "mars"}))]),
        text_reply("not found"),
    ]);
    let answers = Arc::new(Answers(vec![("gold", "mem:gold 2026-11-07 memory\nGold evidence".to_string())]));
    let tools = memory.with_pipeline(answers).tools(&AgentInfo { role: cx.role, depth: 0, writes: false, mcp: Vec::new(), skills: None });
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), score_agentic(&set, 40, &provider, "scripted-1", &tools, &cx)).await.unwrap().unwrap();
    assert_eq!((report.tier, report.overall.hits, report.overall.n), (2, 2, 3));
    assert_eq!(report.questions[0].turns_to_first_gold, Some(2));
    assert_eq!(report.questions[0].turns, 2);
    assert_eq!(report.questions[1].turns_to_first_gold, None);
    assert!(!report.questions[1].hit);
    assert!(report.questions[2].hit);
    assert_eq!(report.questions[2].turns_to_first_gold, None);
    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0].tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["memory"]);
    assert!(requests[0].messages[0].parts.iter().all(|p| !matches!(p, teff_provider::Part::Text(t) if t.contains("mem:gold"))));
    assert!(matches!(&requests[1].messages[2].parts[0], teff_provider::Part::ToolResult { id, is_error: false, .. } if id == "c1"));
    assert!(report.render().contains("q1 2 2 true"));
    assert_eq!(serde_json::to_value(&report).unwrap()["questions"][0]["turns_to_first_gold"], 2);
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn agentic_sample_is_bounded_and_a_gold_find_counts_on_the_first_turn() {
    use serde_json::json;
    use std::sync::Arc;
    use teff_core::memory::eval::score_agentic;
    use teff_core::memory::{MemoryStore, MemoryType, NewMemory};
    use teff_core::testing::{ScriptedProvider, tool_reply};
    use teff_core::tool::{AgentInfo, ToolProvider};
    let (_tmp, memory, cx) = agentic_setup();
    let gold = MemoryStore::new(memory.db.clone()).insert(&NewMemory::new("Compile retries evidence", MemoryType::Fact)).unwrap();
    let mut set = fixture();
    set.questions[0].gold = vec![format!("mem:{}", gold.id)];
    let answers = Arc::new(Answers(vec![("compile", format!("mem:{} compile retries\nCompile retries evidence", gold.id))]));
    let tools = memory.with_pipeline(answers).tools(&AgentInfo { role: cx.role, depth: 0, writes: false, mcp: Vec::new(), skills: None });
    let provider = ScriptedProvider::new(vec![tool_reply("", &[("find", "memory", json!({"op": "ask", "question": "compile"}))])]);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), score_agentic(&set, 1, &provider, "scripted-1", &tools, &cx)).await.unwrap().unwrap();
    assert_eq!(report.overall.n, 1);
    assert_eq!(report.questions[0].id, "q1");
    assert_eq!(report.questions[0].turns_to_first_gold, Some(1));
    assert_eq!(provider.requests().len(), 1);
    assert!(score_agentic(&set, 0, &provider, "scripted-1", &tools, &cx).await.is_err());
}

#[tokio::test]
async fn agentic_mode_stops_after_eight_turns_and_does_not_count_tool_errors_as_evidence() {
    use serde_json::json;
    use teff_core::memory::eval::score_agentic;
    use teff_core::testing::{ScriptedProvider, tool_reply};
    use teff_core::tool::{AgentInfo, ToolProvider};
    let (_tmp, memory, cx) = agentic_setup();
    let mut set = fixture();
    set.questions.truncate(1);
    set.questions[0].gold = vec!["mem:missing".into()];
    let tools = memory.tools(&AgentInfo { role: cx.role, depth: 0, writes: false, mcp: Vec::new(), skills: None });
    let provider = ScriptedProvider::new((0..8).map(|_| tool_reply("mem:missing", &[("bad", "memory", json!({"op": "open", "id": "mem:missing"}))])).collect());
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), score_agentic(&set, 1, &provider, "scripted-1", &tools, &cx)).await.unwrap().unwrap();
    assert_eq!(report.questions[0].turns, 8);
    assert_eq!(report.questions[0].turns_to_first_gold, None);
    assert_eq!(report.overall.hits, 0);
    assert_eq!(provider.remaining(), 0);
}

#[test]
fn wilson_196_of_200_has_a_lower_bound_of_about_949() {
    let (lower, upper) = wilson(196, 200);
    assert!((lower - 0.949).abs() < 0.001, "lower {lower}");
    assert!((upper - 0.992).abs() < 0.001, "upper {upper}");
}

#[test]
fn wilson_edges_stay_inside_zero_and_one() {
    assert_eq!(wilson(0, 0), (0.0, 1.0));
    let (lower, upper) = wilson(0, 15);
    assert!(lower < 1e-9 && upper > 0.1 && upper < 0.3, "{lower} {upper}");
    let (lower, upper) = wilson(15, 15);
    assert!(upper > 1.0 - 1e-9 && lower > 0.7 && lower < 0.9, "{lower} {upper}");
}

#[test]
fn the_fixture_parses_with_its_categories_and_phrasing() {
    let set = fixture();
    assert_eq!(set.questions.len(), 6);
    assert_eq!(set.questions[4].category, Category::MultiHop);
    assert_eq!(set.questions[5].category, Category::Abstention);
    assert_eq!(set.questions.iter().filter(|q| q.phrased_by == Phrasing::Second).count(), 4);
    assert_eq!(set.questions[3].gold, ["adr:0021", "learn:68"]);
}

#[test]
fn a_gold_id_in_the_top_five_of_either_query_is_a_hit() {
    let report = score_tier1(&fixture(), &scripted);
    // Hits: q1 (rank 3), q3 (narrow query), q4 (second gold id), q6 (abstained); misses: q2 (sixth), q5.
    assert_eq!(report.misses, ["q2", "q5"]);
    assert_eq!((report.overall.hits, report.overall.n), (4, 6));
    let of = |c: Category| {
        let s = &report.categories.iter().find(|x| x.category == c).unwrap().score;
        (s.hits, s.n)
    };
    assert_eq!(of(Category::Who), (1, 1));
    assert_eq!(of(Category::When), (0, 1));
    assert_eq!(of(Category::Why), (1, 1));
    assert_eq!(of(Category::Decision), (1, 1));
    assert_eq!(of(Category::MultiHop), (0, 1));
    assert_eq!(of(Category::Abstention), (1, 1));
    assert_eq!(of(Category::Tried), (0, 0));
}

#[test]
fn an_abstention_question_misses_when_any_query_returns_something() {
    let text = FIXTURE.replace("Who deployed teff to Mars", "Who deployed teff to the moon");
    let set = EvalSet::parse(&text).unwrap();
    let report = score_tier1(&set, &scripted);
    assert!(report.misses.contains(&"q6".to_string()), "{:?}", report.misses);
    assert_eq!(report.overall.hits, 3);
}

#[test]
fn at_most_two_searches_per_question_each_for_five_ids() {
    let calls = RefCell::new(Vec::<(String, usize)>::new());
    let record = |query: &str, limit: usize| {
        calls.borrow_mut().push((query.to_string(), limit));
        scripted(query, limit)
    };
    score_tier1(&fixture(), &record);
    let calls = calls.into_inner();
    assert!(calls.len() <= 12, "{calls:?}");
    assert!(calls.iter().all(|(_, limit)| *limit == 5), "{calls:?}");
    // Five questions have two distinct queries; the sixth has three keywords, so one.
    assert_eq!(calls.len(), 11);
}

#[test]
fn queries_come_from_the_keywords_alone() {
    assert_eq!(queries("Why does Judge ship float16 weights"), ["judge ship float16 weights", "judge float16 weights"]);
    assert_eq!(queries("the and for"), Vec::<String>::new());
    // Three keywords or fewer: the second query would repeat the first, so there is one.
    assert_eq!(queries("Jev default judge"), ["jev default judge"]);
}

#[test]
fn the_report_prints_a_table_and_one_json_object() {
    let report = score_tier1(&fixture(), &scripted);
    let table = report.render();
    assert!(table.starts_with("category"), "{table}");
    assert!(table.contains("overall"), "{table}");
    assert!(table.lines().any(|l| l.starts_with("who") && l.contains("100.0%")), "{table}");
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["overall"]["hits"], 4);
    assert_eq!(json["overall"]["n"], 6);
    assert!(json["overall"]["lower"].as_f64().unwrap() < json["overall"]["point"].as_f64().unwrap());
    assert_eq!(json["categories"][0]["category"], "who");
    assert_eq!(json["categories"][8]["category"], "multi-hop");
    assert_eq!(json["misses"], serde_json::json!(["q2", "q5"]));
}

#[test]
fn a_set_that_does_not_parse_names_the_line_and_column() {
    let bad = FIXTURE.replace("category = \"who\"", "category = who");
    let err = EvalSet::parse(&bad).unwrap_err();
    assert_eq!(err.line, Some(4), "{err:?}");
    assert!(err.column.is_some(), "{err:?}");
    assert!(err.at("set.toml").starts_with("set.toml:4:"), "{}", err.at("set.toml"));
}

#[test]
fn a_set_that_breaks_a_rule_is_refused() {
    let dup = FIXTURE.replace("id = \"q2\"", "id = \"q1\"");
    assert!(EvalSet::parse(&dup).unwrap_err().message.contains("duplicate id"));
    let no_gold = FIXTURE.replace("gold = [\"learn:57\"]", "gold = []");
    assert!(EvalSet::parse(&no_gold).unwrap_err().message.contains("at least one"));
    let abstain_gold = FIXTURE.replace("gold = []", "gold = [\"adr:0001\"]");
    assert!(EvalSet::parse(&abstain_gold).unwrap_err().message.contains("abstention"));
    let form = FIXTURE.replace("learn:57", "note:57");
    assert!(EvalSet::parse(&form).unwrap_err().message.contains("no known form"));
}

#[test]
fn the_shipped_set_has_199_questions_in_the_pinned_counts() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/memory/questions.toml");
    let set = EvalSet::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(set.questions.len(), 199);
    let count = |c: Category| set.questions.iter().filter(|q| q.category == c).count();
    let want = [
        (Category::Who, 20),
        (Category::When, 20),
        (Category::Why, 25),
        (Category::Where, 20),
        (Category::Decision, 25),
        (Category::Tried, 20),
        (Category::Failed, 25),
        (Category::Superseded, 15),
        (Category::MultiHop, 14),
        (Category::Abstention, 15),
    ];
    for (category, n) in want {
        assert_eq!(count(category), n, "{category:?}");
    }
    let second = set.questions.iter().filter(|q| q.phrased_by == Phrasing::Second).count();
    assert!(second >= 100, "{second} second-phrased questions");
}

#[test]
fn queries_keep_a_two_letter_word_the_caller_knows() {
    assert_eq!(queries("Why is CI red on Windows"), ["red windows"]);
    let known = |w: &str| w == "ci";
    assert_eq!(queries_with("Why is CI red on Windows", &known), ["ci red windows"]);
}

#[test]
fn score_with_a_known_word_searches_the_longer_query() {
    let text = FIXTURE.replace("Who deployed teff to Mars", "Is CI green");
    let set = EvalSet::parse(&text).unwrap();
    let seen = RefCell::new(Vec::<String>::new());
    let search = |query: &str, limit: usize| {
        seen.borrow_mut().push(query.to_string());
        scripted(query, limit)
    };
    score_tier1_with(&set, &|w| w == "ci", &search);
    assert!(seen.borrow().iter().any(|q| q == "ci green"), "{:?}", seen.borrow());
    seen.borrow_mut().clear();
    score_tier1(&set, &search);
    assert!(seen.borrow().iter().any(|q| q == "green"), "{:?}", seen.borrow());
}

use crate::memory_support as support;

const TUNE_SET: &str = r#"
[[question]]
id = "t1"
category = "who"
text = "Where lives the zebrafish aquarium"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["mem:zebra"]
phrased_by = "author"

[[question]]
id = "t2"
category = "why"
text = "Where lives the quokka sanctuary"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["mem:quokka"]
phrased_by = "author"

[[question]]
id = "t3"
category = "where"
text = "Where lives the pangolin habitat"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["mem:pangolin"]
phrased_by = "second"

[[question]]
id = "t4"
category = "abstention"
text = "Who deployed teff to Mars"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = []
phrased_by = "second"
"#;

#[test]
fn the_weight_search_picks_on_one_half_and_checks_on_the_other() {
    use teff_core::config::RecallWeights;
    use teff_core::memory::eval::tune_weights;
    use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
    use teff_core::memory::{Trust, VerifyState};

    let (_tmp, db) = support::open_db();
    let index = RecallIndex::new(db, RecallWeights::default());
    for (id, line) in [("mem:zebra", "zebrafish aquarium"), ("mem:quokka", "quokka sanctuary"), ("mem:pangolin", "pangolin habitat")] {
        let row = RecallRow {
            id: id.into(),
            kind: RecallKind::Memory,
            at: 1_762_500_000_000,
            line: line.into(),
            body: String::new(),
            keys: Keys::default(),
            trust: Trust::Harness,
            verify: VerifyState::Verified,
            source_ref: id.into(),
            valid_from: None,
            valid_to: None,
        };
        index.upsert(&row).unwrap();
    }
    let set = EvalSet::parse(TUNE_SET).unwrap();
    let report = tune_weights(&set, &index, RecallWeights::default()).unwrap();
    assert_eq!(report.configs, 729);
    assert_eq!((report.search_questions, report.validate_questions), (2, 2));
    assert_eq!(report.default.weights, RecallWeights::default());
    assert_eq!(report.default.full.overall.n, 4);
    assert_eq!(report.default.full.overall.hits, 4);
    // every question has one possible row, so no weights beat the defaults and they stay
    assert_eq!(report.chosen.weights, RecallWeights::default());
    assert_eq!(report.dropped, report.chosen.validate.overall.hits < report.default.validate.overall.hits);
    assert!(!report.dropped);
    // one abstention made, and it was the abstention question
    assert_eq!((report.default.abstention.made, report.default.abstention.correct), (1, 1));
    assert!(report.render().contains("validation dropped: no"));
}
