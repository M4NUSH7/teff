//! `cache::shape` on requests `Context::request` built: which boundaries each policy keeps or
//! adds, the ttl, and the minimum-prefix clear.

use serde_json::json;
use teff_core::cache::shape;
use teff_core::config::cache::{Breakpoints, CachePolicy};
use teff_core::config::Role;
use teff_core::context::{Context, DynamicSection, Prefix, RequestParams};
use teff_provider::{
    CacheBoundary::{self, AfterMessage, AfterSystem, AfterTools},
    CacheTtl, Capabilities, ChatRequest, Message, ModelEntry, Part, Role as MsgRole, ToolSpec,
    WireFormat,
};

fn entry(format: WireFormat) -> ModelEntry {
    ModelEntry {
        id: "m".into(),
        format,
        base_url: None,
        context: 100_000,
        max_output: 4096,
        price: None,
        caps: Capabilities::default(),
    }
}

/// Chat Completions without marks or a cache price: the provider minimum is 0.
fn plain() -> ModelEntry {
    entry(WireFormat::ChatCompletions)
}

fn assistant(text: &str) -> Message {
    Message {
        role: MsgRole::Assistant,
        parts: vec![Part::Text(text.into())],
    }
}

fn call(id: &str) -> Message {
    Message {
        role: MsgRole::Assistant,
        parts: vec![Part::ToolCall {
            id: id.into(),
            name: "read".into(),
            args: json!({"path": "a.rs"}),
        }],
    }
}

fn result(id: &str) -> Message {
    Message {
        role: MsgRole::Tool,
        parts: vec![Part::ToolResult {
            id: id.into(),
            content: "fn main() {}".into(),
            is_error: false,
        }],
    }
}

/// A request as the agent builds it: the history, then the dynamic block as a trailing message.
fn built(system: &str, history: Vec<Message>) -> ChatRequest {
    let mut cx = Context::new(Prefix {
        system: system.into(),
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Reads a file.".into(),
            schema: json!({"type": "object"}),
        }],
        session: String::new(),
        project: String::new(),
        pieces: Vec::new(),
    });
    for m in history {
        cx.push(m);
    }
    cx.set_dynamic(vec![(DynamicSection::Clock, "date 2026-10-23".into())]);
    cx.request(&RequestParams {
        model: "m".into(),
        ..Default::default()
    })
}

fn policy(breakpoints: Breakpoints) -> CachePolicy {
    CachePolicy {
        breakpoints,
        ..CachePolicy::DEFAULT
    }
}

fn shaped(mut req: ChatRequest, p: CachePolicy, e: &ModelEntry) -> ChatRequest {
    shape(&mut req, &p, e);
    req
}

fn one_turn() -> Vec<Message> {
    vec![Message::user("fix it"), call("c1"), result("c1")]
}

/// Three turns; the last is in a tool loop.
fn three_turns() -> Vec<Message> {
    vec![
        Message::user("one"),
        assistant("done one"),
        Message::user("two"),
        assistant("done two"),
        Message::user("three"),
        call("c1"),
        result("c1"),
        call("c2"),
        result("c2"),
    ]
}

#[test]
fn off_and_disabled_send_no_boundaries_and_keep_the_layout() {
    let req = built("sys", one_turn());
    assert!(!req.cache.is_empty(), "the context proposes boundaries");
    let off = shaped(req.clone(), policy(Breakpoints::Off), &plain());
    assert!(off.cache.is_empty());
    let disabled = shaped(
        req.clone(),
        CachePolicy {
            enabled: false,
            ..policy(Breakpoints::Auto)
        },
        &plain(),
    );
    assert!(disabled.cache.is_empty());
    for r in [&off, &disabled] {
        assert_eq!((&r.system, &r.tools, &r.messages), (&req.system, &req.tools, &req.messages), "same prefix");
    }
}

#[test]
fn tools_and_tools_system() {
    let req = built("sys", three_turns());
    assert_eq!(shaped(req.clone(), policy(Breakpoints::Tools), &plain()).cache, [AfterTools]);
    assert_eq!(shaped(req, policy(Breakpoints::ToolsSystem), &plain()).cache, [AfterTools, AfterSystem]);
}

#[test]
fn auto_with_one_turn_marks_the_end_of_the_history() {
    let req = built("sys", one_turn());
    assert_eq!(req.messages.len(), 4, "history plus the dynamic message");
    let s = shaped(req, policy(Breakpoints::Auto), &plain());
    assert_eq!(s.cache, [AfterTools, AfterSystem, AfterMessage(2)]);
    // No history yet: tools and system only.
    let empty = shaped(built("sys", Vec::new()), policy(Breakpoints::Auto), &plain());
    assert_eq!(empty.cache, [AfterTools, AfterSystem]);
}

#[test]
fn auto_with_several_turns_marks_the_previous_turn_end_too() {
    let s = shaped(built("sys", three_turns()), policy(Breakpoints::Auto), &plain());
    // `three` (index 4) opens the current turn; tool results do not.
    assert_eq!(s.cache, [AfterTools, AfterSystem, AfterMessage(3), AfterMessage(8)]);
    // At the first call of a turn the previous turn ends right before the user message.
    let mut history = three_turns();
    history.push(assistant("done three"));
    history.push(Message::user("four"));
    let s = shaped(built("sys", history), policy(Breakpoints::Auto), &plain());
    assert_eq!(s.cache, [AfterTools, AfterSystem, AfterMessage(9), AfterMessage(10)]);
}

#[test]
fn auto_never_sends_more_than_four() {
    let mut history = Vec::new();
    for i in 0..12 {
        history.push(Message::user(format!("turn {i}")));
        history.push(call(&format!("c{i}")));
        history.push(result(&format!("c{i}")));
    }
    let s = shaped(built("sys", history), policy(Breakpoints::Auto), &plain());
    assert_eq!(s.cache.len(), 4);
    assert_eq!(s.cache, [AfterTools, AfterSystem, AfterMessage(32), AfterMessage(35)]);
    let later: Vec<CacheBoundary> = s.cache[2..].to_vec();
    assert!(later.windows(2).all(|w| matches!((w[0], w[1]), (AfterMessage(a), AfterMessage(b)) if a < b)));
}

#[test]
fn a_prefix_below_the_minimum_clears_the_boundaries() {
    let req = built("sys", one_turn());
    let with_min = |min| CachePolicy {
        min_prefix_tokens: Some(min),
        ..CachePolicy::DEFAULT
    };
    assert!(shaped(req.clone(), with_min(1_000_000), &plain()).cache.is_empty());
    assert_eq!(shaped(req.clone(), with_min(1), &plain()).cache.len(), 3);
    // Unset: the provider's minimum (1024 for Messages).
    let messages = entry(WireFormat::Messages);
    assert!(shaped(req, CachePolicy::DEFAULT, &messages).cache.is_empty());
    let long = built(&"cache me ".repeat(1500), one_turn());
    assert_eq!(shaped(long, CachePolicy::DEFAULT, &messages).cache.len(), 3);
}

#[test]
fn the_ttl_follows_the_policy() {
    let req = built("sys", one_turn());
    assert_eq!(req.cache_ttl, CacheTtl::FiveMinutes);
    let orchestrator = shaped(req.clone(), CachePolicy::builtin(Role::Orchestrator), &plain());
    assert_eq!(orchestrator.cache_ttl, CacheTtl::OneHour);
    assert_eq!(shaped(req, CachePolicy::builtin(Role::Worker), &plain()).cache_ttl, CacheTtl::FiveMinutes);
}
