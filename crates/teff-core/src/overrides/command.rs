//! `/override`: the user's own decision about a recent refusal.

use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::gate::OverrideGate;
use crate::commands::{Command, CommandSpec, complain, say, say_sections};
use crate::engine::CommandCx;

const USAGE: &str = "say what to allow: /override [n] <decision>, n is 1 to 3";

pub struct OverrideCommand {
    spec: CommandSpec,
    gate: Arc<OverrideGate>,
}

impl OverrideCommand {
    pub fn new(gate: Arc<OverrideGate>) -> Self {
        Self {
            spec: CommandSpec::new("override", "allow one refused action you asked for", "/override [n] <decision>"),
            gate,
        }
    }
}

/// `n` (1 to 3, default 1) and the decision text.
fn parse(args: &str) -> Result<(usize, &str), &'static str> {
    let args = args.trim();
    let (first, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let (n, text) = if !first.is_empty() && first.chars().all(|c| c.is_ascii_digit()) {
        match first.parse::<usize>() {
            Ok(n @ 1..=3) => (n, rest.trim()),
            _ => return Err("n must be 1 to 3"),
        }
    } else {
        (1, args)
    };
    if text.is_empty() {
        return Err(USAGE);
    }
    Ok((n, text))
}

impl Command for OverrideCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if args.trim().is_empty() {
                return list(&self.gate, cx).await;
            }
            let (n, text) = match parse(args) {
                Ok(parsed) => parsed,
                Err(e) => return complain(cx, e),
            };
            self.gate.log().record_override_text(&cx.session().0, text);
            match self.gate.grant_from_command(n, text).await {
                Ok(ready) => say(cx, &ready),
                Err(cause) => complain(cx, &cause),
            }
        })
    }
}

async fn list(gate: &OverrideGate, cx: &mut CommandCx<'_>) {
    let pending = gate.pending().iter().map(|p| format!("{}  {}  [{}]", p.n, p.action, p.rule)).collect();
    let active = gate.active().iter().map(|t| format!("{}  [{}]  until {} ms", t.action, t.rule, t.expires_at_ms)).collect();
    let recent = gate
        .recent(5)
        .iter()
        .map(|r| format!("{}  {}  {}  [{}]  {}", r.outcome, r.path, r.action, r.rule, r.judge_answer.as_deref().unwrap_or("-")))
        .collect();
    let groups = [
        ("refused recently".to_string(), pending),
        ("active overrides".to_string(), active),
        ("last overrides".to_string(), recent),
    ];
    if groups.iter().all(|(_, lines): &(String, Vec<String>)| lines.is_empty()) {
        return say(cx, "nothing was refused recently; next: retry the refused action, then /override");
    }
    say_sections(cx, &groups).await;
}
