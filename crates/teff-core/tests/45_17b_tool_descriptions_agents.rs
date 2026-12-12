//! The descriptions of `plan`, both `message` tools and `sot_propose`: one sentence, one example, a token cap; a dropped rule is taught by its error.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::config::AgentsCfg;
use teff_core::mailbox::{Addr, Mailbox, NewMessage};
use teff_core::message_tool::MessageTools;
use teff_core::protocol::{AgentId, MessageKind, Role, SessionId, ToolStatus};
use teff_core::session::Approvals;
use teff_core::sot::{ProposeTool, SotState};
use teff_core::subagents::Manager;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_core::tokens;
use teff_core::tool::{AgentInfo, Tool, ToolCx, ToolProvider};

/// One tool as the model sees it.
struct Def {
    name: &'static str,
    description: String,
    schema: Value,
}

/// The message and sot tools over a store, and a context for calling them.
struct Rig {
    env: tools_common::Env,
    mailbox: Mailbox,
    orch: Arc<dyn Tool>,
    agent: Arc<dyn Tool>,
    sot: Arc<dyn Tool>,
}

fn info(role: Role, depth: u8) -> AgentInfo {
    AgentInfo { role, depth, writes: true, mcp: Vec::new(), skills: None }
}

impl Rig {
    fn new() -> Self {
        let env = tools_common::Env::new();
        env.db
            .write(|tx| {
                tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'manual', 'efficient', 1, 1)", [])?;
                Ok(())
            })
            .unwrap();
        let mailbox = Mailbox::new(env.db.clone(), AgentsCfg::default());
        mailbox.set_interactive(true);
        let tools = MessageTools::new(mailbox.clone(), Manager::new(1));
        let orch = tools.tools(&info(Role::Orchestrator, 0)).pop().expect("the orchestrator side");
        let agent = tools.tools(&info(Role::Worker, 1)).pop().expect("the agent side");
        let sot: Arc<dyn Tool> = Arc::new(ProposeTool::new(Arc::new(SotState::load(env.root.clone(), None))));
        Rig { env, mailbox, orch, agent, sot }
    }

    fn cx(&self) -> ToolCx {
        let mut cx = self.env.cx("call-1");
        cx.session = SessionId("s1".into());
        cx
    }

    fn post(&self, kind: MessageKind) -> i64 {
        self.mailbox
            .post(NewMessage {
                session: SessionId("s1".into()),
                from: AgentId("worker-1".into()),
                to: Addr::Orchestrator,
                kind,
                task: None,
                subject: "subject".into(),
                body: "body".into(),
                detail: None,
                blocking: true,
            })
            .unwrap()
    }

    /// The four definitions, in the order of the spec; `plan` comes from a real session's request.
    fn four(&self, plan: Def) -> Vec<Def> {
        let of = |name: &'static str, tool: &Arc<dyn Tool>| Def { name, description: tool.def().description.clone(), schema: tool.def().schema.clone() };
        vec![plan, of("message (agent)", &self.agent), of("message (orchestrator)", &self.orch), of("sot_propose", &self.sot)]
    }
}

/// The `plan` tool as the orchestrator of a default session is offered it.
async fn plan_def() -> Def {
    let env = loop_common::Env::new();
    let script = ScriptedProvider::new(vec![text_reply("done")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    loop_common::started(&mut front).await;
    loop_common::run_turn(&mut front, "go").await;
    loop_common::finish(front, handle).await;
    let request = script.requests().into_iter().next().expect("one request");
    let spec = request.tools.iter().find(|t| t.name == "plan").expect("the orchestrator is offered plan");
    Def { name: "plan", description: spec.description.clone(), schema: spec.schema.clone() }
}

/// The sentence and the example object of `{sentence} Example: {object}.`
fn parts(def: &Def) -> (String, Value) {
    let (sentence, rest) = def
        .description
        .split_once(" Example: ")
        .unwrap_or_else(|| panic!("{}: the description has no ` Example: `: {}", def.name, def.description));
    let object = rest.strip_suffix('.').unwrap_or(rest);
    let example = serde_json::from_str(object).unwrap_or_else(|e| panic!("{}: the example is not JSON ({e}): {rest}", def.name));
    (sentence.to_string(), example)
}

#[tokio::test]
async fn each_description_is_one_sentence_and_one_example() {
    let rig = Rig::new();
    for def in rig.four(plan_def().await) {
        let (sentence, example) = parts(&def);
        assert!(sentence.ends_with('.') && sentence.matches('.').count() == 1, "{}: one full stop, at the end: {sentence}", def.name);
        assert!(example.as_object().is_some_and(|o| !o.is_empty()), "{}: the example is one JSON object: {example}", def.name);
    }
}

#[tokio::test]
async fn the_example_uses_only_schema_arguments() {
    let rig = Rig::new();
    for def in rig.four(plan_def().await) {
        let (_, example) = parts(&def);
        let properties = def.schema["properties"].as_object().unwrap_or_else(|| panic!("{}: no properties", def.name));
        let given = example.as_object().expect("an object");
        for key in given.keys() {
            assert!(properties.contains_key(key), "{}: `{key}` is not a property of the schema", def.name);
        }
        for required in def.schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            assert!(given.contains_key(required), "{}: the example leaves out the required `{required}`", def.name);
        }
    }
}

#[tokio::test]
async fn each_description_is_within_45_tokens() {
    let rig = Rig::new();
    for def in rig.four(plan_def().await) {
        parts(&def);
        let used = tokens::count(&def.description);
        assert!(used <= 45, "{}: {used} tokens: {}", def.name, def.description);
    }
}

#[tokio::test]
async fn the_first_sentences_are_as_specified() {
    let rig = Rig::new();
    let expected = [
        "State your plan before changing anything; call again to revise it.",
        "Tell the orchestrator something: a question, a deviation, a progress note or a blocked rule.",
        "Talk to your sub-agents: list, answer, redirect, stop or wait.",
        "Propose a source-of-truth keyword; the user confirms it.",
    ];
    for (def, want) in rig.four(plan_def().await).iter().zip(expected) {
        assert_eq!(parts(def).0, want, "{}", def.name);
    }
}

#[tokio::test]
async fn the_examples_are_accepted_by_the_tools() {
    let rig = Rig::new();
    let defs = rig.four(plan_def().await);
    let cx = rig.cx();

    let agent = parts(&defs[1]).1;
    assert_eq!(agent, json!({"kind": "question", "subject": "which config file?"}));
    assert!(rig.agent.actions(&agent, &cx).is_ok(), "{agent}");

    let orch = parts(&defs[2]).1;
    assert_eq!(orch, json!({"id": 3, "decision": "approve", "text": "go ahead"}));
    assert!(rig.orch.actions(&orch, &cx).is_ok(), "{orch}");

    let sot = parts(&defs[3]).1;
    assert_eq!(sot, json!({"name": "CACHE_KEY", "description": "where the cache key is built"}));
    assert!(rig.sot.actions(&sot, &cx).is_ok(), "{sot}");
}

#[tokio::test]
async fn a_decision_that_does_not_fit_names_the_allowed_ones() {
    let rig = Rig::new();
    let cx = rig.cx();

    let question = rig.post(MessageKind::Question);
    let out = rig.orch.call(json!({"id": question, "decision": "approve", "text": "go"}), &cx).await;
    assert_eq!(out.status, ToolStatus::Failed, "{out:?}");
    assert_eq!(out.content, "a question takes answer; next: answer with one of them");

    let deviation = rig.post(MessageKind::Deviation);
    let out = rig.orch.call(json!({"id": deviation, "decision": "answer", "text": "go"}), &cx).await;
    assert_eq!(out.status, ToolStatus::Failed, "{out:?}");
    assert!(out.content.starts_with("a deviation takes "), "{}", out.content);
    for allowed in ["approve", "deny", "adjust"] {
        assert!(out.content.contains(allowed), "{allowed} missing: {}", out.content);
    }
    assert!(out.content.ends_with("; next: answer with one of them"), "{}", out.content);

    let request = rig.post(MessageKind::NeedsOverride);
    let out = rig.orch.call(json!({"id": request, "decision": "deny", "text": "no"}), &cx).await;
    assert_eq!(out.status, ToolStatus::Ok, "deny fits an override request: {out:?}");
}

#[tokio::test]
async fn the_schemas_are_unchanged() {
    let rig = Rig::new();
    let defs = rig.four(plan_def().await);
    let plan = &defs[0].schema;
    assert_eq!(plan["required"], json!(["summary"]));
    assert_eq!(plan["properties"]["summary"], json!({"type": "string", "description": "One line: what changes and where (at most 200 characters)."}));
    assert_eq!(
        plan["properties"]["steps"],
        json!({"type": "array", "items": {"type": "string"}, "description": "Numbered steps in order, 2 to 12, one line each. Required when the turn asks for steps."})
    );
    assert_eq!(
        defs[1].schema,
        json!({"type": "object", "properties": {
            "kind": {"type": "string", "enum": ["question", "deviation", "progress", "needs_override"]},
            "subject": {"type": "string", "maxLength": 120},
            "body": {"type": "string"},
            "paths": {"type": "array", "items": {"type": "string"}}
        }, "required": ["kind", "subject"]})
    );
    assert_eq!(
        defs[2].schema,
        json!({"type": "object", "properties": {
            "list": {"type": "boolean"},
            "id": {"type": "integer"},
            "decision": {"type": "string", "enum": ["answer", "approve", "deny", "adjust"]},
            "agent": {"type": "string"},
            "kind": {"type": "string", "enum": ["redirect", "stop"]},
            "text": {"type": "string"},
            "wait": {"type": "boolean"}
        }})
    );
    assert_eq!(
        defs[3].schema,
        json!({"type": "object", "properties": {
            "name": {"type": "string", "description": "[A-Z][A-Z0-9_]{0,31}"},
            "description": {"type": "string", "description": "1 to 120 characters"},
            "paths": {"type": "array", "items": {"type": "string"}, "description": "project-relative globs"}
        }, "required": ["name", "description"]})
    );
}
