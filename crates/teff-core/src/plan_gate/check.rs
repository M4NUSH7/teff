use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::{Depth, DepthSource, PlanGate};
use crate::engine::WriteCheck;
use crate::facts::{Fact, FactKind};
use crate::tool::{Action, ToolCx, ToolDef};

impl WriteCheck for PlanGate {
    fn check<'a>(
        &'a self,
        tool: &'a str,
        input: &'a Value,
        actions: &'a [Action],
        cx: &'a ToolCx,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let def = ToolDef {
                name: tool.into(),
                description: String::new(),
                schema: Value::Null,
                read_only: false,
            };
            if !self.is_mutating(&def, actions) {
                return Ok(());
            }
            if !self.enforced(cx.role) || cx.write_set.is_some() {
                return Ok(());
            }
            if cx.agent.is_none() && self.in_gate_round(&cx.session, cx.turn) {
                return Err(crate::workflow::PLAN_PENDING.into());
            }
            let decision = match self.decision(&cx.session, cx.turn) {
                Some(d) => d,
                None => {
                    let _ = cx.db.flush();
                    let prompt = cx.db.read(|c| Ok(c.query_row(
                        "SELECT COALESCE(content, '') FROM messages WHERE session_id = ?1 AND turn = ?2 AND role = 'user' ORDER BY seq DESC LIMIT 1",
                        (&cx.session.0, cx.turn), |r| r.get::<_, String>(0)).unwrap_or_default())).unwrap_or_default();
                    self.decide(&cx.session, cx.turn, &prompt).await
                }
            };
            let plan = self.current(&cx.session, cx.turn, cx.agent.as_ref());
            let reason = match &plan {
                Some(p) if p.depth() >= decision.depth => return Ok(()),
                Some(_) => "plan too short: this turn needs 2 to 12 steps. Call plan again with steps, then retry.".into(),
                None => {
                    let target = actions.first().map(|a| {
                        if let Some((server, name)) = a.server.as_deref().zip(a.tool.as_deref()) {
                            return format!("{server}/{name}");
                        }
                        a.display.strip_prefix(&format!("{tool} ")).unwrap_or(&a.display).to_owned()
                    }).unwrap_or_else(|| input.to_string()).chars().take(80).collect::<String>();
                    let form = match decision.depth {
                        Depth::Line => r#"{"summary": "<what changes and where>"}"#,
                        Depth::Steps => r#"{"summary": "<what changes and where>", "steps": ["<step>", "<step>"]} (2 to 12 steps)"#,
                    };
                    let rule = match decision.source {
                        DepthSource::Rule => format!(" (rule: needs a plan ({:.2}))", decision.rule.score),
                        DepthSource::Judge => String::new(),
                    };
                    format!("plan first: this turn needs a plan before {tool} {target}. Call plan with {form}{rule}, then retry.")
                }
            };
            let mut fact = Fact::new(FactKind::Hook);
            fact.tool = Some("plan_gate".into());
            fact.paths = actions
                .iter()
                .flat_map(|a| &a.paths)
                .map(|p| {
                    cx.rel(p)
                        .unwrap_or_else(|| p.to_string_lossy().replace('\\', "/"))
                })
                .collect();
            fact.detail = Some(
                json!({"plan_refused": tool, "required": decision.depth, "had": if plan.is_some() { "line" } else { "none" }}),
            );
            self.facts.record(&cx.session, cx.turn, fact);
            Err(reason)
        })
    }
}
