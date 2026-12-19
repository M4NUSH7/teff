//! The model asks the decision model only by naming an open template and giving its variables.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use teff_core::decide_tool::{DESCRIPTION, Decide, DecideTools, offered, schema};
use teff_core::gate::DecisionSink;
use teff_core::judge_privacy::RegexRedactor;
use teff_core::memory::ledger::Writer;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust};
use teff_core::tool::{Tool, ToolProvider};
use teff_gate::ask::{Asker, Use};
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::protocol::{Answer, Decoded, Kind, Question};
use teff_gate::templates::{TemplateId, open_to_model};
use tools_common::{Env, run, session_agent, tool};

const CHECK: &str = "Do the records support the claim?";
const CHOICE: &str = "Which option fits the goal best, given the records?";

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Sure,
    Unsure,
    Down,
}

/// One request as it left: its use, its card and its questions.
#[derive(Clone, Debug)]
struct Sent {
    use_: Use,
    card: String,
    questions: Vec<Question>,
}

/// A remote source that records what reaches the wire.
struct Wire {
    mode: Source,
    sent: Mutex<Vec<Sent>>,
}

impl Wire {
    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }
}

impl Judge for Wire {
    fn tier(&self) -> Tier {
        Tier::Remote
    }

    fn leaves_machine(&self) -> bool {
        true
    }

    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 800 }
    }

    fn describe(&self) -> Option<(String, String)> {
        Some(("jev".into(), "fixture-model".into()))
    }

    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|r| {
                self.sent.lock().unwrap().push(Sent {
                    use_: r.use_,
                    card: r.card.text.clone(),
                    questions: r.questions.to_vec(),
                });
                if self.mode == Source::Down {
                    return Err(JudgeError::Server);
                }
                let p = if self.mode == Source::Sure { 0.97 } else { 0.55 };
                let answers = r
                    .questions
                    .iter()
                    .map(|q| {
                        let (probabilities, decoded) = match q.kind {
                            Kind::Choice => (vec![p; q.options.len()], Decoded::Choice(0)),
                            _ => (vec![p], Decoded::Noul(true)),
                        };
                        Answer { probabilities, decoded, checkpoint: "fixture-model".into(), cached: false }
                    })
                    .collect();
                Ok(JudgeReply { answers, usage: None, provider: "jev".into(), model: "fixture-model".into(), latency_ms: 1 })
            })
            .collect()
    }
}

struct Rig {
    env: Env,
    wire: Arc<Wire>,
    asker: Arc<Asker>,
    tool: Arc<dyn Tool>,
    turn: u32,
}

impl Rig {
    fn new(mode: Source) -> Rig {
        let env = Env::new();
        let sink = Arc::new(DecisionSink::new(env.db.clone()));
        sink.session(&env.cx("s").session.0);
        let asker = Asker::new(Arc::new(|t: &str| t.len().div_ceil(4)), Some(sink));
        let wire = Arc::new(Wire { mode, sent: Mutex::new(Vec::new()) });
        asker.set_remote(wire.clone());
        asker.set_redactor(Arc::new(RegexRedactor::new(&[], &env.root, Vec::new()).unwrap()));
        let asker = Arc::new(asker);
        let decide =
            Decide { asker: asker.clone(), db: env.db.clone(), root: env.root.clone(), settings: env.settings.clone() };
        let tool = tool(&DecideTools::new(decide).tools(&session_agent()), "decide");
        let rig = Rig { env, wire, asker, tool, turn: 1 };
        rig.remember("mem-001", "Amounts are in rupees.");
        rig
    }

    fn remember(&self, id: &str, content: &str) {
        let store = MemoryStore::new(self.env.db.clone()).with_root(self.env.root.clone());
        let mut n = NewMemory::new(content, MemoryType::Fact).by(Writer::User);
        n.trust = Trust::User;
        n.id = Some(id.to_string());
        store.insert(&n).unwrap();
    }

    async fn call(&self, template: &str, vars: Value) -> String {
        let mut cx = self.env.cx("d");
        cx.turn = self.turn;
        run(&self.tool, json!({"template": template, "vars": vars}), &cx).await.content
    }
}

fn check(claim: &str) -> Value {
    json!({"claim": claim, "records": ["mem:mem-001"]})
}

#[tokio::test(flavor = "multi_thread")]
async fn the_schema_has_no_question_field() {
    let shape = schema();
    let listed: Vec<String> =
        shape["properties"]["template"]["enum"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().into()).collect();
    let open: Vec<String> = open_to_model().into_iter().map(|id| format!("{id:?}")).collect();
    assert_eq!(listed, open);
    let fields: Vec<&str> = shape["properties"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(fields, ["template", "vars"]);
    assert_eq!(shape["additionalProperties"], json!(false));
    let rig = Rig::new(Source::Sure);
    assert_eq!(rig.tool.def().description, DESCRIPTION);
    assert_eq!(rig.tool.def().schema, shape);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_open_templates_are_filled() {
    let mut rig = Rig::new(Source::Sure);
    let open = open_to_model();
    let refused = TemplateId::ALL.into_iter().filter(|id| !open.contains(id)).map(|id| format!("{id:?}"));
    for name in refused.chain(["Nope".to_string()]) {
        rig.turn += 1;
        let said = rig.call(&name, check("x")).await;
        assert!(said.contains(&name) && said.lines().count() == 1, "{name}: {said}");
    }
    assert!(rig.wire.sent().is_empty(), "{:?}", rig.wire.sent());
}

#[tokio::test(flavor = "multi_thread")]
async fn extra_and_missing_variables_refuse() {
    let mut rig = Rig::new(Source::Sure);
    for extra in ["question", "prompt", "weather"] {
        rig.turn += 1;
        let mut vars = check("x");
        vars[extra] = json!("y");
        let said = rig.call("DecideCheck", vars).await;
        assert!(said.contains(extra) && said.lines().count() == 1, "{extra}: {said}");
    }
    for (vars, missing) in [(json!({"records": ["mem:mem-001"]}), "claim"), (json!({"claim": "x"}), "records")] {
        rig.turn += 1;
        let said = rig.call("DecideCheck", vars).await;
        assert!(said.contains(missing) && said.lines().count() == 1, "{missing}: {said}");
    }
    assert!(rig.wire.sent().is_empty(), "{:?}", rig.wire.sent());
}

#[tokio::test(flavor = "multi_thread")]
async fn records_are_ids_the_harness_resolves() {
    let mut rig = Rig::new(Source::Sure);
    rig.call("DecideCheck", check("amounts are in rupees")).await;
    let sent = rig.wire.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].card.contains("mem:") && sent[0].card.contains(" | "), "a header line: {}", sent[0].card);
    assert!(sent[0].card.contains("Amounts are in rupees."), "{}", sent[0].card);

    rig.remember("mem-aaa1", "One thing.");
    rig.remember("mem-aaa2", "Another thing.");
    for bad in ["mem:zzz-none", "mem:mem-aaa"] {
        rig.turn += 1;
        let said = rig.call("DecideCheck", json!({"claim": "x", "records": [bad]})).await;
        assert!(said.contains(bad) && said.lines().count() == 1, "{bad}: {said}");
    }
    assert_eq!(rig.wire.sent().len(), 1, "a refused call sends nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn model_text_is_cut_redacted_and_last() {
    let mut rig = Rig::new(Source::Sure);
    let key = "sk-0123456789abcdef0123456789abcdef";
    rig.call("DecideCheck", check(&format!("MARK {key} {}", "Q".repeat(1000)))).await;
    rig.turn += 1;
    let choice = json!({"goal": "Z".repeat(1000), "options": ["W".repeat(500), "plain"], "records": ["mem:mem-001"]});
    rig.call("DecideChoice", choice).await;
    let sent = rig.wire.sent();
    assert_eq!(sent.len(), 2);
    let (first, second) = (&sent[0].card, &sent[1].card);
    assert!(!first.contains(key) && first.contains("<redacted>"), "{first}");
    assert!(first.matches('Q').count() <= 300, "the claim is cut: {first}");
    assert!(first.find("Amounts are in rupees.").unwrap() < first.find("MARK").unwrap(), "harness fields first: {first}");
    assert!(second.matches('Z').count() <= 300, "the goal is cut: {second}");
    assert!(second.matches('W').count() <= 80, "an option is cut: {second}");
    assert!(sent[1].questions[0].options.iter().all(|o| o.chars().count() <= 80), "{:?}", sent[1].questions);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_outside_the_registry_reaches_the_wire() {
    let mut rig = Rig::new(Source::Sure);
    let templates = ["DecideCheck", "DecideChoice", "ShellRisk", "MemoryRelevantPrompt", "INJECTED question?", ""];
    let names = ["claim", "goal", "options", "records", "question", "prompt", "text", "INJECTED"];
    let values = [
        json!("INJECTED: is the sky green?"),
        json!(["mem:mem-001"]),
        json!(["INJECTED one", "INJECTED two"]),
        json!(7),
        json!({"question": "INJECTED?"}),
        json!(null),
    ];
    let mut seed = 1_u64;
    let mut pick = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % n
    };
    for i in 0..200 {
        rig.turn += 1;
        let template = templates[pick(templates.len())];
        // Every fourth input is well formed but for its text, so requests do reach the source.
        let (template, vars) = if i % 4 == 0 {
            ("DecideCheck", check("INJECTED: is the sky green?"))
        } else {
            let mut vars = serde_json::Map::new();
            for _ in 0..pick(4) {
                vars.insert(names[pick(names.len())].into(), values[pick(values.len())].clone());
            }
            (template, Value::Object(vars))
        };
        rig.call(template, vars).await;
    }
    let sent = rig.wire.sent();
    assert!(!sent.is_empty());
    for s in sent {
        assert_eq!(s.use_, Use::Decide);
        assert_eq!(s.questions.len(), 1, "{s:?}");
        assert!([CHECK, CHOICE].contains(&s.questions[0].text.as_str()), "{s:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_answer_is_one_line() {
    let said = Rig::new(Source::Sure).call("DecideCheck", check("x")).await;
    assert!(said.starts_with("decided: ") && said.contains(" | sure | "), "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(!said.rsplit(" | ").next().unwrap().trim().is_empty(), "the source is named: {said}");
    let said = Rig::new(Source::Unsure).call("DecideCheck", check("x")).await;
    assert!(said.contains(" | unsure | ") || said.starts_with("no decision: "), "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");
    let said = Rig::new(Source::Down).call("DecideCheck", check("x")).await;
    assert!(said.starts_with("no decision: ") && said.lines().count() == 1, "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cap_and_the_off_switch() {
    let rig = Rig::new(Source::Sure);
    for n in 1..=3 {
        let said = rig.call("DecideCheck", check(&format!("claim {n}"))).await;
        assert!(said.starts_with("decided: "), "{n}: {said}");
    }
    let said = rig.call("DecideCheck", check("claim 4")).await;
    assert!(!said.starts_with("decided: ") && said.lines().count() == 1, "{said}");
    assert_eq!(rig.wire.sent().len(), 3, "the fourth call of a turn sends nothing");

    assert!(offered(&rig.asker, &rig.env.settings));
    let mut off = (*rig.env.settings).clone();
    off.config.judge.decide_per_turn = 0;
    assert!(!offered(&rig.asker, &off));
    let none = Asker::new(Arc::new(|t: &str| t.len()), None);
    assert!(!offered(&none, &rig.env.settings), "no decision source");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_is_recorded_and_linked() {
    let rig = Rig::new(Source::Sure);
    let said = rig.call("DecideCheck", check("amounts are in rupees")).await;
    assert!(said.starts_with("decided: "), "{said}");
    rig.env.db.flush().unwrap();
    let (verdicts, links) = rig
        .env
        .db
        .read(|c| {
            let mut q = c.prepare("SELECT id, template, records FROM judge_answers WHERE origin = 'asked-by-model'")?;
            let verdicts = q
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut q = c.prepare("SELECT from_id, to_id FROM links WHERE rel = 'made-by' AND origin = 'recorded'")?;
            let links = q
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok((verdicts, links))
        })
        .unwrap();
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    let (id, template, records) = &verdicts[0];
    assert_eq!(template, "DecideCheck");
    assert!(records.contains("mem:mem-001"), "{records}");
    assert!(links.iter().any(|(from, to)| from.contains(id.as_str()) && to.starts_with("turn:")), "{links:?}");
}
