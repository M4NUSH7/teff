pub mod budget;
mod compact;
mod handoff;
pub mod stubs;

pub use compact::{Cut, Lifecycle, check_roles, rebuild_history};
pub use handoff::{HandoffWriter, append_fresh, render, write_handoff};

use crate::engine::EngineBuilder;
use crate::facts::{Fact, FactKind, Facts};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::session::Prepared;
use futures_util::future::BoxFuture;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    #[error(transparent)]
    Store(#[from] teff_store::StoreError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Utility(#[from] crate::utility::UtilityError),
    #[error("{0}")]
    Invalid(String),
}

pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let harness = b.harness(p.settings.config.harness);
    b.compactor(Arc::new(Lifecycle::new(
        p.settings.config.context.compact_at as f32,
    ).with_harness(harness).with_kernel(p.settings.workflow.kernel.enabled)));
    b.put(Arc::new(crate::commands::HandoffSlot(Arc::new(
        HandoffWriter,
    ))));
    if let Some(db) = b.db().cloned() {
        b.call_guard(Arc::new(budget::BudgetGuard::new(
            db.clone(),
            p.settings.workflow.budget.session_usd,
        )));
        b.hook(Arc::new(crate::provenance::hook::ChangeRecord::new(
            db,
            p.project.root.clone(),
        )));
    }
    if let Some(facts) = b.facts().cloned() {
        b.hook(Arc::new(TouchedFacts(facts)));
    }
}

struct TouchedFacts(Arc<Facts>);
impl Hook for TouchedFacts {
    fn name(&self) -> &str {
        "lifecycle-touched"
    }
    fn wants(&self, kind: HookKind, _: Option<&str>) -> bool {
        kind == HookKind::PostTool
    }
    fn run<'a>(&'a self, event: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if let HookEvent::PostTool {
                session,
                turn,
                call,
                tool,
                touched,
                summary,
                ..
            } = event
                && !touched.is_empty()
            {
                let mut fact = Fact::new(FactKind::Tool);
                fact.tool = Some(tool.clone());
                fact.call = Some(call.clone());
                fact.paths = touched.clone();
                fact.detail = Some(json!({"touched": touched, "summary": summary}));
                self.0.record(session, *turn, fact);
            }
            HookReply::default()
        })
    }
}

#[cfg(test)]
mod tests;
