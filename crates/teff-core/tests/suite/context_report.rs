use crate::commands_common;

use serde_json::json;
use std::sync::Arc;
use teff_core::context::{Context, DynamicSection, Prefix, PrefixPart, PrefixSlot, SessionInfo};
use teff_core::protocol::{ContextCategory as C, Event, Op, OutputStyle, Role};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};
use teff_core::{
    models::{ModelChoice, Models, PickError, Picked},
    session::Approvals,
    tokens,
};
use teff_provider::fallback::ModelKey;
use teff_provider::{
    Message, Part, ProviderError, Role as MessageRole, StopReason, StreamEvent, ToolSpec, Usage,
};

struct Piece(PrefixSlot, u16, &'static str);

impl PrefixPart for Piece {
    fn slot(&self) -> PrefixSlot {
        self.0
    }
    fn order(&self) -> u16 {
        self.1
    }
    fn render(&self, _: &SessionInfo) -> Option<String> {
        Some(self.2.into())
    }
}

#[test]
fn prefix_categories_and_breakdown_count_every_source_and_stub() {
    let env = commands_common::Env::new();
    let prepared = teff_core::session::prepare_in(env.teff_home(), &env.root).unwrap();
    let info = SessionInfo {
        session: "fixture".into(),
        role: Role::Orchestrator,
        root: env.root.clone(),
        settings: Arc::new(prepared.settings),
        style: OutputStyle::Efficient,
    };
    let parts: Vec<Arc<dyn PrefixPart>> = vec![
        Arc::new(Piece(PrefixSlot::Project, 20, "vocabulary text")),
        Arc::new(Piece(PrefixSlot::Session, 20, "deferred tools")),
        Arc::new(Piece(PrefixSlot::Project, 10, "project instruction")),
        Arc::new(Piece(PrefixSlot::Session, 10, "skill instruction")),
    ];
    for (part, category) in
        parts
            .iter()
            .zip([C::Vocabulary, C::Tools, C::Instructions, C::Instructions])
    {
        assert_eq!(part.category(), category);
    }
    let tool = ToolSpec {
        name: "read".into(),
        description: "Read a source file".into(),
        schema: json!({"type":"object"}),
    };
    let mut prefix = Prefix::build(&parts, &info, vec![tool.clone()]);
    assert_eq!(prefix.pieces.len(), 4);
    assert_eq!(prefix.session, "skill instruction\n\ndeferred tools");
    assert_eq!(prefix.project, "project instruction\n\nvocabulary text");
    prefix.system = "system instruction".into();
    let mut context = Context::new(prefix.clone());
    context.push(Message::user("user question"));
    let args = json!({"path":"a.rs"});
    context.push(Message {
        role: MessageRole::Assistant,
        parts: vec![
            Part::ToolCall {
                id: "a".into(),
                name: "read".into(),
                args: args.clone(),
            },
            Part::Thinking {
                text: Some("reasoning text".into()),
                opaque: None,
            },
            Part::Text("assistant answer".into()),
        ],
    });
    context.push(Message {
        role: MessageRole::Tool,
        parts: vec![
            Part::ToolResult {
                id: "a".into(),
                content: "[stub:a] saved result".into(),
                is_error: false,
            },
            Part::ToolResult {
                id: "b".into(),
                content: "full result".into(),
                is_error: false,
            },
        ],
    });
    context.set_dynamic(vec![
        (DynamicSection::Memories, "remember this".into()),
        (DynamicSection::Clock, "today".into()),
    ]);
    let report = context.breakdown();
    let n = |s: &str| tokens::count(s) as u64;
    let get = |category| report.rows.iter().find(|(c, _)| *c == category).unwrap().1;
    assert_eq!(get(C::System), n("system instruction"));
    assert_eq!(
        get(C::Tools),
        n(&tool.name) + n(&tool.description) + n(&tool.schema.to_string()) + n("deferred tools")
    );
    assert_eq!(
        get(C::Instructions),
        n("project instruction") + n("skill instruction")
    );
    assert_eq!(get(C::Vocabulary), n("vocabulary text"));
    assert_eq!(get(C::Memory), n("remember this"));
    assert_eq!(
        get(C::Messages),
        n("user question")
            + n("read")
            + n(&args.to_string())
            + n("reasoning text")
            + n("assistant answer")
            + n("today")
    );
    assert_eq!(
        get(C::ToolResults),
        n("[stub:a] saved result") + n("full result")
    );
    assert_eq!(report.stubs, 1);
    assert_eq!(
        report.prefix,
        get(C::System) + get(C::Tools) + get(C::Instructions) + get(C::Vocabulary)
    );
    assert_eq!(
        report.rows.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
        C::ALL
    );
}

struct Known(StaticModels);
impl Models for Known {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.0.pick(role)
    }
    fn report(&self, key: &ModelKey, error: &ProviderError) {
        self.0.report(key, error);
    }
    fn price(&self, _: &ModelKey, _: &Usage) -> Option<f64> {
        None
    }
    fn current(&self, _: Role) -> Option<ModelKey> {
        Some(StaticModels::key())
    }
    fn choices(&self) -> Vec<ModelChoice> {
        vec![ModelChoice {
            image_input: false,
            key: StaticModels::key(),
            variant: None,
            context: 100_000,
            tools: true,
            reasoning: false,
            price: None,
            has_key: true,
        }]
    }
}

#[tokio::test]
async fn context_command_uses_provider_usage_and_keeps_rows_scaled() {
    let env = commands_common::Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(
        env.root.join(".teff/config.toml"),
        "[context]\ncompact_at = 0.75\n",
    )
    .unwrap();
    std::fs::write(env.root.join("AGENTS.md"), "Fixture instructions").unwrap();
    let usage = Usage {
        input: 200,
        output: 10,
        cache_read: 50,
        cache_write: 25,
        reasoning: 0,
        cost_usd: None,
        response_id: None,
        cache_write_known: true,
    };
    let provider = ScriptedProvider::new(vec![vec![
        StreamEvent::TextDelta("answer".into()),
        StreamEvent::Usage(usage.clone()),
        StreamEvent::Done {
            stop: StopReason::EndTurn,
            model_served: None,
        },
    ]]);
    let known = Arc::new(Known(StaticModels::new(Arc::new(provider.clone()))));
    let (mut front, handle) = engine_with(
        &env.root,
        provider.clone(),
        Approvals::Interactive,
        move |builder| {
            builder.models(known);
        },
    );
    commands_common::start(&mut front).await;
    let before = commands_common::command(&mut front, "context", "").await;
    let before = before
        .iter()
        .find_map(|e| {
            if let Event::ContextReport { report } = e {
                Some(report)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(before.model, "scripted/scripted-1");
    assert_eq!(before.window, 100_000);
    assert_eq!(
        before.used,
        before.rows.iter().map(|row| row.tokens).sum::<u64>()
    );
    assert_eq!(before.cached_prefix, 0);
    assert_eq!(provider.requests().len(), 0);
    front
        .ops
        .send(Op::UserPrompt {
            images: Vec::new(),
            text: "question".into(),
        })
        .await
        .unwrap();
    commands_common::until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    let events = commands_common::command(&mut front, "context", "").await;
    let reports: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let Event::ContextReport { report } = e {
                Some(report)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(reports.len(), 1);
    let r = reports[0];
    assert_eq!(r.used, usage.input + usage.cache_read + usage.cache_write);
    assert_eq!(r.rows.iter().map(|row| row.tokens).sum::<u64>(), r.used);
    assert_eq!(r.cached_prefix, usage.cache_read);
    assert_eq!(r.compact_at, 0.75);
    assert_eq!(r.rows.len(), 7);
    assert_eq!(
        r.rows
            .iter()
            .find(|row| row.category == C::Instructions)
            .unwrap()
            .note
            .as_deref(),
        Some("AGENTS.md")
    );
    assert_eq!(provider.requests().len(), 1);
    front.ops.send(Op::Shutdown).await.unwrap();
    handle.wait().await.unwrap();
}
