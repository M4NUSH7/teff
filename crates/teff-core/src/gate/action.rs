use super::{GateBridge, store};
use crate::engine::WriteCheck;
use crate::protocol::CallId;
use crate::tool::{Action, ToolCx};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_gate::evidence::ActionEvidence;
use teff_gate::{Attempt, GateVerdict};

pub(super) struct Pending {
    pub session: String,
    pub task: Option<String>,
    pub added: usize,
    pub removed: usize,
}
impl WriteCheck for GateBridge {
    fn check<'a>(
        &'a self,
        tool: &'a str,
        input: &'a Value,
        _actions: &'a [Action],
        cx: &'a ToolCx,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if !matches!(tool, "write" | "edit") {
                return Ok(());
            }
            self.bind(&cx.session);
            let path = input
                .get("path")
                .and_then(Value::as_str)
                .ok_or("missing path")?;
            let abs = cx.resolve(path);
            let rel = crate::policy::paths::rel_path(&abs, &cx.root).and_then(|_| cx.rel(&abs));
            let shown = rel.as_deref().unwrap_or(path);
            let mut read_error = None;
            let (old, valid_utf8) = match tokio::fs::read(&abs).await {
                Ok(bytes) => match String::from_utf8(bytes) {
                    Ok(text) => (Some(text), true),
                    Err(e) => (
                        Some(String::from_utf8_lossy(e.as_bytes()).into_owned()),
                        false,
                    ),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, true),
                Err(e) => {
                    read_error = Some(format!("cannot read {shown}: {e}"));
                    (None, false)
                }
            };
            let (new, added, removed) = match tool {
                "edit" => {
                    let needle = input.get("old").and_then(Value::as_str).unwrap_or("");
                    let replacement = input.get("new").and_then(Value::as_str).unwrap_or("");
                    let all = input
                        .get("replace_all")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let new = old
                        .as_deref()
                        .filter(|_| valid_utf8)
                        .and_then(|old| crate::sot::apply_edit(old, needle, replacement, all));
                    let count = if all {
                        old.as_deref()
                            .map(|s| {
                                s.replace("\r\n", "\n")
                                    .matches(&needle.replace("\r\n", "\n"))
                                    .count()
                            })
                            .unwrap_or(0)
                    } else {
                        1
                    };
                    (
                        new,
                        replacement.lines().count() * count,
                        needle.lines().count() * count,
                    )
                }
                _ => {
                    let new = input
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let added = new.as_deref().map(|s| s.lines().count()).unwrap_or(0);
                    let removed = old.as_deref().map(|s| s.lines().count()).unwrap_or(0);
                    (new, added, removed)
                }
            };
            let task = self
                .plans
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&cx.session.0)
                .and_then(|tasks| {
                    tasks
                        .iter()
                        .find(|task| teff_gate::plan::inside(shown, &task.write_set))
                })
                .cloned();
            let sot = match (&self.sot, &new) {
                (Some(sot), Some(new)) => {
                    crate::sot::check_write(&sot.snapshot(), shown, old.as_deref(), new)
                        .iter()
                        .map(|v| crate::sot::deny_reason(std::slice::from_ref(v)))
                        .collect()
                }
                _ => vec![],
            };
            let lease = self.lease.read().unwrap_or_else(|p| p.into_inner()).clone();
            let ev = ActionEvidence {
                task: task.as_ref().map(|t| t.id.clone()),
                path: shown.into(),
                applies: read_error.is_none() && new.is_some() && !abs.is_dir(),
                inside_write_set: cx
                    .write_set
                    .as_ref()
                    .is_none_or(|set| rel.as_deref().is_some_and(|rel| set.allows(rel))),
                lease_held: lease.holds(cx.agent.as_ref(), shown),
                sot,
                lines_changed: (added + removed).min(u32::MAX as usize) as u32,
                planned_lines: task.as_ref().map(|t| t.est_lines),
            };
            let mut r = teff_gate::action_gate(&ev);
            if let Some(error) = read_error {
                r.hard[0].detail = error;
            }
            self.remember(r.clone());
            if r.verdict == GateVerdict::No {
                store::record(
                    &self.db,
                    store::Decision {
                        session: &cx.session.0,
                        turn: cx.turn,
                        task: ev.task.as_deref(),
                        at: Attempt::default(),
                        result: &r,
                        evidence: json!(ev),
                        latency: 0,
                    },
                    vec![],
                );
                return Err(r
                    .hard
                    .iter()
                    .find(|c| !c.passed)
                    .map(|c| c.detail.clone())
                    .unwrap_or_else(|| "action refused".into()));
            }
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(
                    CallId(cx.call.0.clone()),
                    Pending {
                        session: cx.session.0.clone(),
                        task: ev.task,
                        added,
                        removed,
                    },
                );
            Ok(())
        })
    }
}
