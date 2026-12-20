use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::json;

use super::{
    DepthDecision, DepthSource, PlanGate, RuleCx, named_paths, needs_plan_card, rule_depth,
    rule_score,
};
use crate::context::{DynamicSection, TurnInfo, TurnPart};
use crate::facts::{Fact, FactKind};
use crate::protocol::SessionId;

impl PlanGate {
    // [SOT:plan:unknown-rule] NeedsPlan unknown uses the recorded plan gate depth.
    pub async fn depth_for(&self, session: &SessionId, turn: u32, prompt: &str) -> super::Depth {
        // A turn whose plan gate is off still gets its depth (the workflow plans by it) but leaves no fact.
        let record = self.enforced(crate::protocol::Role::Orchestrator);
        self.decide_with(session, turn, prompt, record).await.depth
    }

    pub(super) async fn decide(
        &self,
        session: &SessionId,
        turn: u32,
        prompt: &str,
    ) -> DepthDecision {
        self.decide_with(session, turn, prompt, true).await
    }

    async fn decide_with(
        &self,
        session: &SessionId,
        turn: u32,
        prompt: &str,
        record: bool,
    ) -> DepthDecision {
        let _deciding = self.deciding.lock().await;
        if let Some(d) = self.decision(session, turn) {
            return d;
        }
        let named = named_paths(prompt, &self.root);
        let failed: HashSet<String> = self
            .db
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT DISTINCT p.value FROM turn_summaries s
                 JOIN turn_facts f ON f.session_id = s.session_id AND f.turn = s.turn
                 JOIN json_each(f.paths) p
                 WHERE s.status = 'FAILURE' AND p.value IN (SELECT value FROM json_each(?1))",
                )?;
                let rows = stmt.query_map([json!(named).to_string()], |r| r.get(0))?;
                Ok(rows.collect::<Result<HashSet<String>, _>>()?)
            })
            .unwrap_or_default();
        let importers = |path: &str| {
            if Path::new(path).is_absolute() || path.starts_with("../") {
                return 0;
            }
            self.index
                .as_ref()
                .and_then(|idx| {
                    idx.top_symbols(path, 5).ok().map(|symbols| {
                        symbols
                            .iter()
                            .filter_map(|s| idx.caller_count(&s.id).ok())
                            .max()
                            .unwrap_or(0)
                    })
                })
                .unwrap_or(0)
        };
        let prior_failure = |path: &str| failed.contains(path);
        let cfg = &self.settings.config;
        let rule = {
            let cx = RuleCx {
                weights: &cfg.routing.difficulty,
                steps_at: cfg.plan.steps_at as f32,
                importers: &importers,
                prior_failure: &prior_failure,
            };
            rule_score(prompt, &named, &cx)
        };
        let mut depth = rule_depth(&rule, cfg.plan.steps_at as f32);
        let mut source = DepthSource::Rule;
        let oracle = self
            .oracle
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let started = Instant::now();
        // [SOT:plan:depth-judge] Installed model-tier advice has its own bounded wait; otherwise rules decide.
        let judge = if cfg.plan.judge_wait_ms > 0 {
            if let Some(oracle) = oracle.filter(|o| o.ready()) {
                let card = needs_plan_card(prompt, &named);
                tokio::time::timeout(
                    Duration::from_millis(cfg.plan.judge_wait_ms),
                    tokio::task::spawn_blocking(move || oracle.classify(&card)),
                )
                .await
                .ok()
                .and_then(Result::ok)
            } else {
                None
            }
        } else {
            None
        };
        let waited_ms = started.elapsed().as_millis() as u64;
        // [SOT:plan:request-type-depth] A confident request-type answer picks the depth either way; the oracle already dropped answers below REQUEST_TYPE_MIN_P.
        if let Some(advice) = judge.as_ref().and_then(|a| a.need).map(|n| n.depth()) {
            depth = advice;
            source = DepthSource::Judge;
        }
        let decision = DepthDecision {
            depth,
            source,
            rule,
            judge,
            waited_ms,
        };
        let mut fact = Fact::new(FactKind::Hook);
        fact.tool = Some("plan_gate".into());
        fact.paths = named;
        fact.detail = Some(json!({"plan_depth": depth,
            "source": match source { DepthSource::Judge => "judge", DepthSource::Rule => "rule" },
            "need": decision.judge.as_ref().and_then(|a| a.need).map(|n| n.label()),
            "p": decision.judge.as_ref().and_then(|a| a.p), "score": decision.rule.score,
            "waited_ms": waited_ms}));
        if record {
            self.facts.record(session, turn, fact);
        }
        let mut state = self.state();
        state
            .decisions
            .retain(|(s, t), _| s != session || *t >= turn);
        state
            .plans
            .retain(|(s, t, _), _| s != session || *t >= turn);
        state
            .plan_calls
            .retain(|(s, t, _), _| s != session || *t >= turn);
        state.changed.retain(|(s, t, _)| s != session || *t >= turn);
        state
            .decisions
            .insert((session.clone(), turn), decision.clone());
        decision
    }
}

impl TurnPart for PlanGate {
    fn section(&self) -> DynamicSection {
        DynamicSection::Plan
    }
    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if !self.enforced(t.role) || t.write_set {
                return None;
            }
            let decision = self.decide(&t.session, t.turn, &t.prompt).await;
            let form = match decision.depth {
                super::Depth::Line => "a one-line summary: what changes and where.",
                super::Depth::Steps => "a one-line summary and 2 to 12 numbered steps.",
            };
            Some(format!(
                "plan: before your first change in this turn (write, edit, a shell command that is not read-only, spawn), call plan with {form}"
            ))
        })
    }
}
