use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use futures_util::future::BoxFuture;
use regex::Regex;
use teff_gate::ask::Use;
use teff_gate::judge::{ContextSource, JudgeContext};
use teff_gate::plan::TaskPlan;
use teff_gate::protocol::Card;
use teff_store::{Db, ProjectRef};

use crate::config::Settings;
use crate::engine::EngineBuilder;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::memory::{HitKind, MemoryStore, keywords, short_id};
use crate::plan_gate::PlanGate;
use crate::protocol::SessionId;
use crate::session::Prepared;

use super::{ActionKind, ContextInputs, RecentAction, build};

#[derive(Clone, Default)]
struct Binding {
    session: Option<SessionId>,
    turn: u32,
    task: Option<String>,
}

struct Tracker(Arc<Mutex<Binding>>);

impl Hook for Tracker {
    fn name(&self) -> &str {
        "judge-context"
    }
    fn wants(&self, _kind: HookKind, _tool: Option<&str>) -> bool {
        true
    }
    fn run<'a>(&'a self, event: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            let mut binding = self.0.lock().unwrap_or_else(|p| p.into_inner());
            if binding.session.as_ref() != Some(event.session()) {
                *binding = Binding {
                    session: Some(event.session().clone()),
                    ..Default::default()
                };
            }
            match event {
                HookEvent::UserPrompt { turn, .. } => {
                    binding.turn = *turn;
                    binding.task = None;
                }
                HookEvent::PreTool { turn, .. }
                | HookEvent::PostTool { turn, .. }
                | HookEvent::GateResult { turn, .. } => binding.turn = *turn,
                HookEvent::SubagentStart { brief, .. } => {
                    binding.task = brief
                        .strip_prefix("task ")
                        .or_else(|| brief.strip_prefix("Task "))
                        .and_then(|s| s.split_once(':'))
                        .map(|(id, _)| id.to_string());
                }
                HookEvent::SubagentStop { .. } | HookEvent::TurnEnd { .. } => binding.task = None,
                _ => {}
            }
            HookReply::default()
        })
    }
}

type Decision = (String, String);
// Path, modified time and length of each decisions folder and ADR file.
type Stamps = Vec<(PathBuf, Option<SystemTime>, u64)>;

#[derive(Default)]
struct Cache {
    dirty: Option<(Instant, Option<usize>)>,
    decisions: Option<(Stamps, Vec<Decision>)>,
}

pub struct JudgeContextSource {
    project: ProjectRef,
    settings: Settings,
    db: Arc<Db>,
    // [SOT:judge:plan-weak] The session owns the plan gate; context must not retain its asker.
    plan: Weak<PlanGate>,
    binding: Arc<Mutex<Binding>>,
    cache: Mutex<Cache>,
}

impl JudgeContextSource {
    pub fn new(builder: &mut EngineBuilder, prepared: &Prepared, db: Arc<Db>) -> Self {
        let binding = Arc::new(Mutex::new(Binding::default()));
        builder.hook(Arc::new(Tracker(binding.clone())));
        Self {
            project: prepared.project.clone(),
            settings: prepared.settings.clone(),
            db,
            plan: builder
                .get::<PlanGate>()
                .map(|p| Arc::downgrade(&p))
                .unwrap_or_default(),
            binding,
            cache: Mutex::new(Cache::default()),
        }
    }

    pub fn bind_session(&self, session: SessionId, turn: u32) {
        *self.binding.lock().unwrap_or_else(|p| p.into_inner()) = Binding {
            session: Some(session),
            turn,
            task: None,
        };
    }

    fn dirty(&self) -> Option<usize> {
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, value)) = cache.dirty
            && at.elapsed() < Duration::from_secs(5)
        {
            return value;
        }
        let project = &self.project;
        let dirty = status_with(crate::git::runner::allowed, || {
            if !project.is_git {
                return None;
            }
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .ok()?;
                        let git = crate::git::Git::open(&project.root, project)?;
                        rt.block_on(async {
                            tokio::time::timeout(
                                Duration::from_millis(500),
                                git.run(&["status", "--porcelain=v1", "-z"]),
                            )
                            .await
                            .ok()?
                            .ok()
                        })
                    })
                    .join()
                    .ok()
                    .flatten()
            })
        });
        cache.dirty = Some((Instant::now(), dirty));
        dirty
    }

    fn decisions(&self) -> Vec<Decision> {
        let mut stamps = Stamps::new();
        let mut files = Vec::new();
        for folder in [".memory/decisions", "docs/adr", "docs/decisions"] {
            let folder = self.project.root.join(folder);
            stamps.push(stamp(&folder));
            let Ok(entries) = fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !entry.file_type().is_ok_and(|t| t.is_file())
                    || path.extension().is_none_or(|e| e != "md")
                {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let id: String = name.chars().take_while(char::is_ascii_digit).collect();
                if id.is_empty() {
                    continue;
                }
                stamps.push(stamp(&path));
                files.push((id, path));
            }
        }
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((old, decisions)) = &cache.decisions
            && old == &stamps
        {
            return decisions.clone();
        }
        // An unreadable or non-UTF-8 file drops that decision only.
        let mut decisions: Vec<Decision> = files
            .into_iter()
            .filter_map(|(id, path)| Some((id.clone(), decision_title(&path, &id)?)))
            .collect();
        decisions.sort_by(|a, b| {
            b.0.len()
                .cmp(&a.0.len())
                .then_with(|| b.0.cmp(&a.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        decisions.dedup_by(|a, b| a.0 == b.0);
        decisions.truncate(5);
        cache.decisions = Some((stamps, decisions.clone()));
        decisions
    }

    fn gather(&self, card: &Card) -> Option<ContextInputs> {
        let binding = self
            .binding
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let session = binding.session.as_ref()?;
        self.db.flush().ok()?;
        let hits = MemoryStore::new(self.db.clone())
            .search(&keywords(&card.text).join(" "), 3)
            .ok()?;
        let ids: Vec<_> = hits
            .iter()
            .filter(|h| h.kind == HitKind::Memory)
            .map(|h| &h.id)
            .collect();
        let (label, mut actions, kinds) = self.db.read(|c| {
            let mut stmt = c.prepare("SELECT coalesce(s.title,'') || ' ' || coalesce(s.agent_name,''),t.tool,t.status,t.exit_code,t.approval,(SELECT json_group_object(id,type) FROM memories WHERE id IN (SELECT value FROM json_each(?2))),coalesce(t.created_at,0),coalesce(t.rowid,0) FROM sessions s LEFT JOIN tool_calls t ON t.session_id=s.id AND t.status NOT IN ('running','pending') WHERE s.id=?1 ORDER BY t.created_at DESC,t.rowid DESC LIMIT 8")?;
            let rows = stmt.query_map(rusqlite::params![session.0, serde_json::to_string(&ids).unwrap_or_default()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<i32>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?, r.get::<_, i64>(6)?, r.get::<_, i64>(7)?)))?.collect::<Result<Vec<_>, _>>()?;
            let label = rows.first().map(|r| r.0.clone()).unwrap_or_default();
            let kinds = rows.first().and_then(|r| serde_json::from_str::<std::collections::BTreeMap<String, String>>(&r.5).ok()).unwrap_or_default();
            let mut actions = Vec::new();
            for (_, tool, status, exit, approval, _, time, row) in rows.into_iter().rev() {
                let (Some(tool), Some(status)) = (tool, status) else { continue; };
                let mut text = format!("{tool} {status}");
                if let Some(exit) = exit { text.push_str(&format!(" exit={exit}")); }
                actions.push(((time, row, 0u8), RecentAction { kind: ActionKind::Tool, text }));
                if let Some(approval) = approval.filter(|a| matches!(a.as_str(), "deny" | "allow_once" | "allow_always")) {
                    actions.push(((time, row, 1u8), RecentAction { kind: ActionKind::Approval, text: format!("{approval} {tool}") }));
                }
            }
            Ok((label, actions, kinds))
        }).ok()?;
        let gates = self.db.read(|c| {
            let mut stmt = c.prepare("SELECT task_id,verdict,weight,behaviour,evidence,created_at,rowid FROM gate_decisions WHERE session_id=?1 ORDER BY created_at DESC,rowid DESC LIMIT 2")?;
            let rows = stmt.query_map([&session.0], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, i64>(5)?, r.get::<_, i64>(6)?)))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }).ok()?;
        let mut tasks = self
            .plan
            .upgrade()
            .and_then(|p| p.current(session, binding.turn, None))
            .and_then(|p| p.tasks)
            .and_then(|v| crate::workflow::parse_tasks(&v).ok())
            .unwrap_or_default();
        if tasks.is_empty() {
            for row in &gates {
                let Some(evidence) = row
                    .4
                    .as_ref()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                else {
                    continue;
                };
                if let Some(plan) = evidence
                    .get("plan")
                    .and_then(|v| serde_json::from_value::<teff_gate::plan::Plan>(v.clone()).ok())
                {
                    tasks = plan.tasks;
                    break;
                }
                if let Some(task) = evidence
                    .get("task")
                    .and_then(|v| serde_json::from_value::<TaskPlan>(v.clone()).ok())
                {
                    tasks.push(task);
                    break;
                }
            }
        }
        let active = tasks
            .iter()
            .find(|task| binding.task.as_deref() == Some(&task.id))
            .or_else(|| {
                tasks.iter().find(|task| {
                    card.text
                        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                        .any(|word| word == task.id)
                })
            })
            .or_else(|| (tasks.len() == 1).then(|| &tasks[0]));
        let task_label = active
            .map(|task| format!("{} {}", task.id, task.title))
            .unwrap_or_default();
        for (task, verdict, weight, behaviour, _, time, row) in gates.into_iter().rev() {
            actions.push((
                (time, row, 2u8),
                RecentAction {
                    kind: ActionKind::Gate,
                    text: format!(
                        "task {} {verdict} {weight:.2} {behaviour}",
                        task.as_deref().unwrap_or("-")
                    ),
                },
            ));
        }
        actions.sort_by_key(|(position, _)| *position);
        // A hit that is stale or has no kind drops that hit only.
        let memory = hits
            .into_iter()
            .filter_map(|hit| {
                hit.id.get(hit.id.len().saturating_sub(8)..)?;
                let kind = match hit.kind {
                    HitKind::Decision => "decision",
                    HitKind::Memory => kinds.get(&hit.id)?.as_str(),
                };
                Some((format!("m-{}", short_id(&hit.id)), kind.to_string()))
            })
            .collect();
        let git = &self.settings.workflow.git;
        let (branch, linked_worktree) = branch(&self.project.root);
        let label = format!("{label} {task_label}");
        Some(ContextInputs {
            root: self.project.root.clone(),
            branch,
            linked_worktree,
            dirty_files: self.dirty(),
            phase: label_value(&label, "phase"),
            wave: label_value(&label, "wave"),
            permission_mode: crate::engine::enum_str(&self.settings.config.permissions.mode),
            plan_enforce: self.settings.config.plan.enforce,
            git_policy: format!(
                "{} base={} push={}",
                if git.enabled { "enabled" } else { "disabled" },
                git.base,
                git.push
            ),
            write_set: active.map(|t| t.write_set.clone()).unwrap_or_default(),
            recent: actions.into_iter().map(|(_, action)| action).collect(),
            decisions: self.decisions(),
            memory,
        })
    }
}

impl ContextSource for JudgeContextSource {
    fn context(&self, _use_: Use, card: &Card) -> Option<JudgeContext> {
        let inputs = self.gather(card)?;
        let mut secrets = super::redact::environment_secrets();
        secrets.extend(
            self.settings
                .config
                .providers
                .values()
                .filter_map(|p| p.key_env.as_ref())
                .filter_map(|name| std::env::var(name).ok()),
        );
        let context = build(
            &inputs,
            self.settings.config.local.judge_context_tokens as usize,
            &crate::tokens::count,
            &secrets,
        );
        (!context.text.trim().is_empty()).then_some(context)
    }
}

fn branch(root: &Path) -> (Option<String>, bool) {
    let git = root.join(".git");
    let linked = git.is_file();
    let head = if linked {
        fs::read_to_string(&git).ok().and_then(|s| {
            s.trim()
                .strip_prefix("gitdir: ")
                .map(|p| root.join(p).join("HEAD"))
        })
    } else {
        Some(git.join("HEAD"))
    };
    let branch = head.and_then(|p| fs::read_to_string(p).ok()).and_then(|s| {
        s.trim()
            .strip_prefix("ref: refs/heads/")
            .map(str::to_string)
    });
    (branch, linked)
}

fn stamp(path: &Path) -> (PathBuf, Option<SystemTime>, u64) {
    let meta = fs::metadata(path).ok();
    let modified = meta.as_ref().and_then(|m| m.modified().ok());
    (path.to_path_buf(), modified, meta.map_or(0, |m| m.len()))
}

fn label_value(label: &str, name: &str) -> Option<String> {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(phase|wave)\s*[:= ]\s*([a-z0-9_-]+)").expect("phase/wave label")
    });
    LABEL
        .captures_iter(label)
        .find(|c| c[1].eq_ignore_ascii_case(name))
        .map(|c| c[2].to_string())
}

fn decision_title(path: &Path, id: &str) -> Option<String> {
    static ADR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bADR\b").expect("ADR word"));
    let file = fs::File::open(path).ok()?;
    let mut title = None;
    let mut accepted = false;
    for line in BufReader::new(file).lines() {
        let line = line.ok()?;
        if title.is_none() && line.starts_with('#') {
            let heading = line.trim_start_matches('#').trim();
            let heading = ADR.replace_all(heading, "");
            let heading = heading
                .trim()
                .trim_start_matches([' ', ':', '-', '.'])
                .trim_start_matches(id)
                .trim_start_matches([' ', ':', '-', '.']);
            title = Some(super::build::line(heading, usize::MAX));
        }
        let status = line.trim().trim_start_matches(['*', '-', ' ']);
        if let Some((name, value)) = status.split_once(':')
            && name.trim_matches('*').eq_ignore_ascii_case("status")
        {
            accepted = value
                .trim_matches([' ', '*'])
                .eq_ignore_ascii_case("accepted");
        }
    }
    if accepted { title } else { None }
}

fn status_with(
    check: impl Fn(&[&str]) -> bool,
    run: impl FnOnce() -> Option<String>,
) -> Option<usize> {
    if !check(&["status", "--porcelain=v1", "-z"]) {
        return None;
    }
    let output = run()?;
    let mut rows = output.split('\0').filter(|s| !s.is_empty());
    for count in 0..=output.len() {
        let Some(row) = rows.next() else {
            return Some(count);
        };
        if row.len() < 4 || row.as_bytes()[2] != b' ' {
            return None;
        }
        if row.as_bytes()[..2].iter().any(|b| matches!(b, b'R' | b'C')) && rows.next().is_none() {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_status_never_runs() {
        assert_eq!(
            status_with(|_| false, || panic!("refused status spawned a process")),
            None
        );
        assert_eq!(
            status_with(|_| true, || Some(" M a\0R  new\0old\0".into())),
            Some(2)
        );
    }
}
