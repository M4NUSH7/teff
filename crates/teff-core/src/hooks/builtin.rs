//! Built-in hooks of the agent loop: the fact writer and the index marker.

use std::sync::Arc;

use futures_util::future::BoxFuture;

use teff_store::{Db, new_id, now_ms, rows};

use super::{Hook, HookEvent, HookKind, HookReply};
use crate::facts::{Fact, FactKind, Facts};
use crate::index::CodeIndex;
use crate::protocol::{SessionId, ToolStatus};

/// `PostTool`: one `tool` fact per call.
pub struct FactWriter {
    facts: Arc<Facts>,
}

impl FactWriter {
    pub fn new(facts: Arc<Facts>) -> Self {
        FactWriter { facts }
    }
}

impl Hook for FactWriter {
    fn name(&self) -> &str {
        "fact-writer"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        kind == HookKind::PostTool
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if let HookEvent::PostTool {
                session,
                turn,
                call,
                tool,
                status,
                exit_code,
                error,
                paths,
                bytes_before,
                bytes_after,
                compression,
                ..
            } = ev
            {
                let mut fact = Fact::new(FactKind::Tool);
                fact.tool = Some(tool.clone());
                fact.call = Some(call.clone());
                fact.paths = paths.clone();
                if *status == ToolStatus::Denied {
                    let reason: String = error.as_deref().unwrap_or_default().chars().take(200).collect();
                    fact.detail = Some(serde_json::json!({"denied": true, "reason": reason}));
                } else {
                    fact.exit_code = *exit_code;
                    fact.error = error.clone();
                }
                fact.bytes_before = *bytes_before;
                fact.bytes_after = *bytes_after;
                fact.compression = compression.clone();
                self.facts.record(session, *turn, fact);
            }
            HookReply::default()
        })
    }
}

/// `PostTool`: marks the paths a call changed dirty. `TurnEnd`: re-indexes them in
/// `spawn_blocking`. A failure is logged to `errors` and never fails the turn.
pub struct IndexMarker {
    index: Arc<CodeIndex>,
    db: Arc<Db>,
}

impl IndexMarker {
    pub fn new(index: Arc<CodeIndex>, db: Arc<Db>) -> Self {
        IndexMarker { index, db }
    }

    fn log(&self, session: &SessionId, message: String) {
        let row = rows::ErrorRow {
            id: new_id(),
            session_id: Some(session.0.clone()),
            kind: "internal".into(),
            code: Some("index".into()),
            message,
            context: None,
            created_at: now_ms(),
        };
        self.db.submit(move |tx| rows::insert_error(tx, &row));
    }
}

impl Hook for IndexMarker {
    fn name(&self) -> &str {
        "index-marker"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        matches!(kind, HookKind::PostTool | HookKind::TurnEnd)
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            match ev {
                HookEvent::PostTool {
                    session, touched, ..
                } => {
                    let paths: Vec<String> = touched
                        .iter()
                        .filter(|p| self.index.included(p))
                        .cloned()
                        .collect();
                    if !paths.is_empty() {
                        let index = self.index.clone();
                        let done = tokio::task::spawn_blocking(move || {
                            paths.iter().try_for_each(|p| index.mark_dirty(p))
                        })
                        .await;
                        match done {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => self.log(session, format!("index mark failed: {e}")),
                            Err(e) => self.log(session, format!("index mark failed: {e}")),
                        }
                    }
                }
                HookEvent::TurnEnd { session, .. } => {
                    let index = self.index.clone();
                    match tokio::task::spawn_blocking(move || index.reconcile()).await {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => self.log(session, format!("index reconcile failed: {e}")),
                        Err(e) => self.log(session, format!("index reconcile failed: {e}")),
                    }
                }
                _ => {}
            }
            HookReply::default()
        })
    }
}
