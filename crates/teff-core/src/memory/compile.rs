//! `/compile-memory` extracts durable memories and merges them with judged or deterministic rules.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde::Deserialize;
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_provider::ProviderError;
use teff_provider::fallback::ModelKey;
use teff_provider::Usage;
use teff_store::now_ms;

use super::keywords::{jaccard, keywords};
use super::snapshot::{export_jsonl, snapshot_path};
use super::store::{LinkKind, Memory, MemoryStore, MemoryType, NewMemory, RunMark, RunRecord, Staleness};
use super::verify::{Verifier, parse};
use super::{MAX_CONTENT, MemoryError};
use crate::models::{Models, PickError, Picked};
use crate::protocol::{Role, SessionId};
use crate::sot::SotState;
use crate::utility::{self, Recorder, UtilityError};

/// Items one extraction call sees.
const MAX_CLUSTER: usize = 12;
const CLUSTER_SIMILARITY: f64 = 0.3;
/// Candidates the judge compares each new memory with.
const CANDIDATES: usize = 5;
const MAX_OUTPUT: u32 = 1024;
/// Characters of one request in an extraction prompt.
const ITEM_CHARS: usize = 400;

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error("/compile-memory needs a model for the utility role: {0}")]
    NoModel(String),
    #[error("the utility model failed: {0}")]
    Model(String),
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

impl From<teff_store::StoreError> for CompileError {
    fn from(e: teff_store::StoreError) -> Self {
        CompileError::Memory(e.into())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompileReport {
    pub decisions: usize,
    pub failed_turns: usize,
    pub successful_turns: usize,
    pub created: usize,
    pub merged: usize,
    pub merged_judge: usize,
    pub merged_exact: usize,
    pub merged_near: usize,
    pub superseded: usize,
    /// Extracted lines dropped for want of a resolvable citation.
    pub uncited: usize,
    /// Failed turns of subagent sessions stored as agent memory.
    pub agent: usize,
    /// Clusters whose extraction never validated.
    pub skipped: usize,
    pub snapshot: Option<std::path::PathBuf>,
    pub warnings: Vec<String>,
}

impl CompileReport {
    pub fn line(&self) -> String {
        let mut line = format!(
            "compiled {} decisions, {} failed turns: {} new, {} merged, {} superseded",
            self.decisions, self.failed_turns, self.created, self.merged, self.superseded
        );
        if self.merged_exact != 0 || self.merged_near != 0 {
            line.push_str(&format!(" (judge: {}, exact: {}, near: {})", self.merged_judge, self.merged_exact, self.merged_near));
        }
        if self.uncited != 0 {
            line.push_str(&format!(", {} dropped without a citation", self.uncited));
        }
        if self.successful_turns != 0 {
            line.push_str(&format!(", {} successful turns", self.successful_turns));
        }
        line
    }
}

struct Item {
    source: String,
    text: String,
    tags: Vec<String>,
    words: BTreeSet<String>,
    /// `created_at` of a failed turn's summary; none for a decision.
    at: Option<i64>,
}

impl Item {
    fn new(source: String, text: String, tags: Vec<String>) -> Self {
        let words = keywords(&text).into_iter().collect();
        Item {
            source,
            text,
            tags,
            words,
            at: None,
        }
    }
}

struct FailedTurn {
    session: String,
    turn: u32,
    status: String,
    summary: String,
    tags: Vec<String>,
    created_at: i64,
    subagent: bool,
    role: String,
}

#[derive(Deserialize)]
struct Extracted {
    content: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    sot_tags: Vec<String>,
    #[serde(default = "full")]
    confidence: f32,
    /// Request numbers of the cluster or `commit:`, path, `sym:` and `adr:` citations; absent or empty means the whole cluster.
    #[serde(default)]
    cites: Option<Vec<String>>,
}

fn full() -> f32 {
    1.0
}

/// Moves the skip marks back to `item`, so a mark stops before the earliest skipped source.
fn skip(item: &Item, decision: &mut Option<String>, at: &mut Option<i64>) {
    match item.at {
        Some(t) => *at = Some(at.map_or(t, |m| m.min(t))),
        None => {
            let id = &item.source;
            *decision = Some(decision.take().filter(|m| m < id).unwrap_or_else(|| id.clone()));
        }
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalized(text: &str) -> String {
    let text: String = text.to_lowercase().chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect();
    one_line(&text)
}

#[derive(Clone)]
pub struct Compiler {
    store: Arc<MemoryStore>,
    asker: Option<Arc<Asker>>,
    sot: Option<Arc<SotState>>,
    budget: Duration,
}

impl Compiler {
    pub fn new(store: Arc<MemoryStore>, asker: Option<Arc<Asker>>, sot: Option<Arc<SotState>>) -> Self {
        Compiler { store, asker, sot, budget: Duration::from_secs(30) }
    }

    /// Maximum time spent waiting for extraction, including provider pacing.
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// One compile run. `session` receives the usage rows; the snapshot goes to
    /// `<folder>/.compile-memory-<project>`.
    pub async fn run(
        &self,
        models: &dyn Models,
        session: Option<&SessionId>,
        project: &str,
        folder: &Path,
    ) -> Result<CompileReport, CompileError> {
        match models.pick(Role::Utility) {
            Ok(_) => {}
            Err(PickError::NoModel { hint, .. }) => return Err(CompileError::NoModel(hint)),
            Err(PickError::Exhausted { .. }) => {
                return Err(CompileError::NoModel("every utility model is out of quota".into()));
            }
        }
        let started = now_ms();
        let deadline = tokio::time::Instant::now() + self.budget;
        let mark = self.store.last_run()?;
        let (decisions, failed) = {
            let (store, mark) = (self.store.clone(), mark.clone());
            tokio::task::spawn_blocking(move || gather(&store, &mark))
                .await
                .map_err(|e| CompileError::Model(e.to_string()))??
        };
        let mut report = CompileReport {
            decisions: decisions.len(),
            ..Default::default()
        };
        let mut items = Vec::new();
        for (id, input, understanding, tags) in &decisions {
            let mut text = format!("request: {}", one_line(input).chars().take(ITEM_CHARS).collect::<String>());
            if let Some(u) = understanding {
                text.push_str(&format!(" (understood as: {})", one_line(u)));
            }
            items.push(Item::new(id.clone(), text, tags.clone()));
        }
        for f in failed.iter().filter(|f| !f.subagent) {
            let label = match f.status.as_str() {
                "SUCCESS" => {
                    report.successful_turns += 1;
                    "done"
                }
                "FAILURE" => {
                    report.failed_turns += 1;
                    "failed turn"
                }
                _ => {
                    report.failed_turns += 1;
                    "partial turn"
                }
            };
            let mut item = Item::new(
                format!("{}:{}", f.session, f.turn),
                format!("{label}: {}", one_line(&f.summary)),
                f.tags.clone(),
            );
            item.at = Some(f.created_at);
            items.push(item);
        }

        // Extraction first, so a model failure leaves the database untouched.
        let mut extracted: Vec<(Extracted, Vec<String>)> = Vec::new();
        let (mut skipped_decision, mut skipped_at) = (None::<String>, None::<i64>);
        let mut pending = clusters(items).into_iter();
        while let Some(cluster) = pending.next() {
            let sources: Vec<String> = cluster.iter().map(|i| i.source.clone()).collect();
            let result =
                tokio::time::timeout_at(deadline, self.extract(models, session, &cluster)).await;
            let result = match result {
                Ok(result) => result,
                Err(_) => {
                    // The budget is spent: what was extracted is settled and the mark stops
                    // before the first unprocessed cluster, as for a skipped cluster.
                    let rest: Vec<Vec<Item>> = pending.by_ref().collect();
                    report.skipped += 1 + rest.len();
                    report
                        .warnings
                        .push("compile budget exhausted; retry at the next trigger".into());
                    for item in cluster.iter().chain(rest.iter().flatten()) {
                        skip(item, &mut skipped_decision, &mut skipped_at);
                    }
                    break;
                }
            };
            match result {
                Ok(list) => {
                    for e in list {
                        // [SOT:mem:verify] Compile step 3: a line with no resolvable citation is dropped and counted.
                        let cited = self.cited(&e, &cluster, &sources);
                        if cited.is_empty() {
                            report.uncited += 1;
                        } else {
                            extracted.push((e, cited));
                        }
                    }
                }
                Err(UtilityError::Invalid { .. }) => {
                    report.skipped += 1;
                    for item in &cluster {
                        skip(item, &mut skipped_decision, &mut skipped_at);
                    }
                }
                Err(UtilityError::FailedOver { notices, .. }) => {
                    // The key switched: this cluster waits for the next trigger and the notices show as warnings.
                    report.warnings.extend(notices);
                    report.skipped += 1;
                    for item in &cluster {
                        skip(item, &mut skipped_decision, &mut skipped_at);
                    }
                }
                Err(UtilityError::NoModel { hint, .. }) => return Err(CompileError::NoModel(hint)),
                Err(e) => return Err(CompileError::Model(e.to_string())),
            }
        }

        // The memories and the run row are one unit: a caller that gives up halfway cannot split it.
        let this = self.clone();
        let (project, folder) = (project.to_string(), folder.to_path_buf());
        let write = tokio::spawn(async move {
            for f in failed.iter().filter(|f| f.subagent) {
                let content = if f.status == "SUCCESS" {
                    report.successful_turns += 1;
                    format!("done: {}", one_line(&f.summary))
                        .chars()
                        .take(MAX_CONTENT)
                        .collect::<String>()
                } else {
                    report.failed_turns += 1;
                    f.summary.clone()
                };
                let role = serde_json::from_value::<Role>(serde_json::Value::String(f.role.clone())).ok();
                if let Some(role) = role
                    && this.store.add_agent(role, &content, MemoryType::Fact, &[format!("{}:{}", f.session, f.turn)])?
                {
                    report.agent += 1;
                }
            }
            for (e, sources) in extracted {
                this.settle(e, sources, &mut report).await?;
            }

            // A mark stops before the earliest source of a skipped cluster, so the next run retries it.
            let mark = RunMark {
                through_decision: decisions
                    .iter()
                    .map(|d| &d.0)
                    .filter(|id| skipped_decision.as_ref().is_none_or(|s| *id < s))
                    .max()
                    .cloned()
                    .or(mark.through_decision),
                through_summary_at: failed
                    .iter()
                    .map(|f| f.created_at)
                    .filter(|at| skipped_at.is_none_or(|s| *at < s))
                    .max()
                    .or(mark.through_summary_at),
            };
            this.store.record_run(&RunRecord {
                started_at: started,
                mark,
                created: report.created,
                merged: report.merged,
                superseded: report.superseded,
                report: report.line(),
            })?;
            let path = snapshot_path(&folder, &project);
            match export_jsonl(&this.store, &project)
                .map_err(|e| e.to_string())
                .and_then(|text| std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display())))
            {
                Ok(()) => report.snapshot = Some(path),
                Err(e) => report.warnings.push(format!("snapshot not written: {e}")),
            }
            Ok::<CompileReport, CompileError>(report)
        });
        write.await.map_err(|e| CompileError::Model(e.to_string()))?
    }

    /// The sources of `e`: its cited rows and resolving commits, paths, symbols and ADRs; the cluster when `cites` is absent or empty.
    fn cited(&self, e: &Extracted, cluster: &[Item], sources: &[String]) -> Vec<String> {
        let Some(cites) = e.cites.as_ref().filter(|c| !c.is_empty()) else {
            return sources.to_vec();
        };
        let verifier = Verifier::new(self.store.db().clone(), self.store.root());
        let mut out: Vec<String> = Vec::new();
        for cite in cites.iter().map(|c| c.trim()) {
            let source = match cite.parse::<usize>() {
                Ok(n) => n.checked_sub(1).and_then(|i| cluster.get(i)).map(|i| i.source.clone()),
                Err(_) => (verifier.check(&parse(cite)) == Some(true)).then(|| cite.to_string()),
            };
            if let Some(source) = source
                && !out.contains(&source)
            {
                out.push(source);
            }
        }
        out
    }

    /// One cluster through the utility model: the memories it wrote, tags checked against the
    /// vocabulary (an inactive tag is rejected once and regenerated, then dropped).
    async fn extract(
        &self,
        models: &dyn Models,
        session: Option<&SessionId>,
        cluster: &[Item],
    ) -> Result<Vec<Extracted>, UtilityError> {
        let (active, listing) = match &self.sot {
            Some(sot) => {
                let vocab = sot.snapshot();
                let active: BTreeSet<String> = vocab.active().map(|k| k.name.clone()).collect();
                let listing = vocab
                    .active()
                    .map(|k| format!("{}: {}", k.name, k.description))
                    .collect::<Vec<_>>()
                    .join("\n");
                (active, listing)
            }
            None => (BTreeSet::new(), String::new()),
        };
        let types: Vec<&str> = MemoryType::ALL.iter().map(|t| t.as_str()).collect();
        let system = format!(
            "You write durable project memories from a log of the user's requests, failed turns and completed file changes. \
Answer with only a JSON array of {{\"content\": \"<=200 chars\", \"type\": \"{}\", \"sot_tags\": [], \"confidence\": 0.0-1.0, \"cites\": [\"1\"]}}. \
cites: the numbers of the requests the memory comes from, plus any `commit:<sha>`, repo path (`path` or `path:line`), \
`sym:<name>` or `adr:<number>` it rests on; a memory with no citation that resolves is dropped. \
Write each content in the shape `fact -> what to do`; completed file changes use `done: <fact>` with type `fact`. \
Write a memory only for something that will matter in later \
work: a convention, a preference, a decision, a lasting fact or a pitfall. Answer [] when nothing qualifies. \
sot_tags: only these keywords, or [] when none fits:\n{}",
            types.join("|"),
            if listing.is_empty() { "(none)".to_string() } else { listing }
        );
        let prompt = cluster
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let tags = if item.tags.is_empty() { String::new() } else { format!(" [{}]", item.tags.join(", ")) };
                format!("{}. {}{tags}", i + 1, item.text)
            })
            .collect::<Vec<_>>()
            .join("\n");
        // Only the first attempt is checked against the vocabulary, whatever the attempt before a
        // retry was; inactive tags in a later answer are dropped below.
        let attempts = Arc::new(AtomicU32::new(0));
        let counted = Counted { inner: models, attempts: attempts.clone() };
        let models = &counted;
        let allowed = active.clone();
        let check = move |list: &Vec<Extracted>| -> Result<(), String> {
            for e in list {
                let n = e.content.chars().count();
                if e.content.trim().is_empty() || n > MAX_CONTENT {
                    return Err(format!("a content must be 1 to {MAX_CONTENT} characters; one has {n}"));
                }
                if MemoryType::parse(&e.kind).is_none() {
                    return Err(format!("type `{}` is not one of {}", e.kind, MemoryType::ALL.map(|t| t.as_str()).join(", ")));
                }
                if !(0.0..=1.0).contains(&e.confidence) {
                    return Err("confidence is between 0 and 1".into());
                }
                if attempts.load(Ordering::SeqCst) == 1
                    && let Some(t) = e.sot_tags.iter().find(|t| !allowed.contains(*t))
                {
                    return Err(format!(
                        "sot tag `{t}` is not an active keyword; use only: {}",
                        allowed.iter().cloned().collect::<Vec<_>>().join(", ")
                    ));
                }
            }
            Ok(())
        };
        let rec = session.map(|s| Recorder {
            db: self.store.db(),
            session: s,
            turn: 0,
        });
        let mut list = utility::complete_json::<Vec<Extracted>>(models, Role::Utility, &system, &prompt, MAX_OUTPUT, check, rec).await?;
        for e in &mut list {
            e.content = one_line(&e.content);
            if cluster.iter().all(|item| item.text.starts_with("done: ")) {
                if !e.content.starts_with("done: ") {
                    e.content = format!("done: {}", e.content);
                }
                e.content = e.content.chars().take(MAX_CONTENT).collect();
                e.kind = "fact".into();
            }
            if e.sot_tags.iter().any(|t| !active.contains(t)) {
                e.sot_tags.clear();
            }
        }
        Ok(list)
    }

    /// Dedupes one extracted memory using the judge or normalized text, then stores or merges it.
    async fn settle(&self, e: Extracted, sources: Vec<String>, report: &mut CompileReport) -> Result<(), CompileError> {
        let kind = MemoryType::parse(&e.kind).unwrap_or(MemoryType::Fact);
        let candidates = self.store.candidates(&e.content, CANDIDATES)?;
        let has_model_tier = self.asker.as_ref().is_some_and(|a| a.has_model_tier());
        if !has_model_tier {
            let content = normalized(&e.content);
            let words: BTreeSet<String> = content.split_whitespace().map(str::to_string).collect();
            for old in &candidates {
                if old.kind != kind {
                    continue;
                }
                let previous = normalized(&old.content);
                let exact = content == previous;
                let old_words = previous.split_whitespace().map(str::to_string).collect();
                if exact || jaccard(&words, &old_words) >= 0.8 {
                    self.store.absorb(&old.id, &sources, e.confidence)?;
                    report.merged += 1;
                    if exact {
                        report.merged_exact += 1;
                    } else {
                        report.merged_near += 1;
                    }
                    return Ok(());
                }
            }
        }
        let answers = if has_model_tier { self.ask(&e.content, &candidates).await } else { Vec::new() };
        let (mut same, mut contradicts, mut related) = (None::<&Memory>, Vec::<&Memory>::new(), Vec::<&Memory>::new());
        let mut asked_kind = None;
        for (n, old) in candidates.iter().enumerate() {
            let a = answers.get(n).map_or(&[][..], Vec::as_slice);
            let at = |i: usize| a.get(i).map_or(Decoded::Unknown, |x| x.decoded);
            if asked_kind.is_none()
                && let Decoded::Choice(i) = at(2)
            {
                asked_kind = MemoryType::ALL.get(i).copied();
            }
            match (at(0), at(1)) {
                (Decoded::Noul(true), _) => {
                    same.get_or_insert(old);
                }
                (_, Decoded::Noul(true)) => contradicts.push(old),
                (Decoded::Unknown, _) | (_, Decoded::Unknown) => related.push(old),
                _ => {}
            }
        }
        if let Some(old) = same {
            self.store.absorb(&old.id, &sources, e.confidence)?;
            report.merged += 1;
            report.merged_judge += 1;
            return Ok(());
        }
        let mut new = NewMemory::new(&e.content, asked_kind.unwrap_or(kind)).by(super::ledger::Writer::Compiler);
        new.confidence = e.confidence;
        new.sources = sources;
        new.sot_tags = e.sot_tags;
        new.supersedes = contradicts.first().map(|m| m.id.clone());
        new.compiled = true;
        let made = self.store.insert(&new)?;
        for old in &contradicts {
            self.store.set_staleness(&old.id, Staleness::Stale)?;
            self.store.link(&made.id, &old.id, LinkKind::Supersedes)?;
            self.store.link(&made.id, &old.id, LinkKind::Contradicts)?;
        }
        for old in &related {
            self.store.link(&made.id, &old.id, LinkKind::Related)?;
        }
        report.created += 1;
        report.superseded += contradicts.len();
        Ok(())
    }

    /// Per candidate the answers: same fact, contradicts, type. All unknown without the judge.
    async fn ask(&self, content: &str, candidates: &[Memory]) -> Vec<Vec<Answer>> {
        let Some(asker) = self.asker.clone().filter(|_| !candidates.is_empty()) else {
            return Vec::new();
        };
        let items: Vec<(Card, Vec<Question>)> = candidates
            .iter()
            .map(|old| {
                (
                    Card {
                        text: format!("A: {content}\nB: {}", old.content),
                    },
                    questions(),
                )
            })
            .collect();
        tokio::task::spawn_blocking(move || asker.ask_batch(Use::MemoryCompile, &items))
            .await
            .unwrap_or_default()
    }
}

/// Counts the model picks, one per attempt of a `complete_json` call.
struct Counted<'a> {
    inner: &'a dyn Models,
    attempts: Arc<AtomicU32>,
}

impl Models for Counted<'_> {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn key_in_use(&self, key: &ModelKey) -> Option<String> {
        self.inner.key_in_use(key)
    }

    fn report_used(&self, key: &ModelKey, used: Option<&str>, err: &ProviderError) {
        self.inner.report_used(key, used, err);
    }

    fn take_notices(&self) -> Vec<String> {
        self.inner.take_notices()
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }
}

fn questions() -> Vec<Question> {
    let kinds = [
        "fact: something true of the project",
        "convention: a rule of how the code is written",
        "preference: how the user likes things done",
        "decision: a choice made, with its reason",
        "user: something about the user",
        "reference: where to find something",
    ];
    vec![
        Question {
            kind: Kind::Noul,
            text: "Do A and B state the same fact?".into(),
            options: vec![],
        },
        Question {
            kind: Kind::Noul,
            text: "Does A contradict B?".into(),
            options: vec![],
        },
        Question {
            kind: Kind::Choice,
            text: "What kind of memory is A?".into(),
            options: kinds.iter().map(|k| (*k).to_string()).collect(),
        },
    ]
}

type DecisionRow = (String, String, Option<String>, Vec<String>);

/// Decisions after the last run and failed or partial turn summaries after it.
fn gather(store: &MemoryStore, mark: &RunMark) -> Result<(Vec<DecisionRow>, Vec<FailedTurn>), CompileError> {
    store.db().flush()?;
    let tags = |s: Option<String>| -> Vec<String> { s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default() };
    Ok(store.db().read(|c| {
        // A summary can be written in the same millisecond as the mark after the last run read
        // it, but only when the mark is not before that run's start.
        let shared_ms = match (mark.through_summary_at, last_started(c)?) {
            (Some(at), Some(started)) => at >= started,
            _ => false,
        };
        let mut stmt = c.prepare(
            "SELECT d.id, d.input, d.understanding, d.sot_tags, s.sot_tags FROM prompts d
             LEFT JOIN turn_summaries s ON s.session_id = d.session_id AND s.turn = d.turn
             WHERE (?1 IS NULL OR d.id > ?1) ORDER BY d.id",
        )?;
        let decisions = stmt
            .query_map([&mark.through_decision], |r| {
                let own = tags(r.get(3)?);
                let own = if own.is_empty() { tags(r.get(4)?) } else { own };
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, own))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt = c.prepare(
            "SELECT s.session_id, s.turn, s.status, s.summary, s.sot_tags, s.created_at, ss.agent_name, ss.role
             FROM turn_summaries s JOIN sessions ss ON ss.id = s.session_id
             WHERE (s.status IN ('FAILURE', 'PARTIAL') OR (s.status = 'SUCCESS' AND EXISTS (
                 SELECT 1 FROM turn_facts f WHERE f.session_id = s.session_id AND f.turn = s.turn
                 AND json_array_length(f.paths) > 0
                 AND ((f.kind = 'hook' AND f.tool = 'memory-changes')
                      OR (f.kind = 'tool' AND f.tool IN ('edit', 'write')
                          AND f.error IS NULL AND (f.exit_code IS NULL OR f.exit_code = 0))))))
               AND (?1 IS NULL OR s.created_at > ?1
                    OR (s.created_at = ?1 AND ?2
                        AND NOT EXISTS (SELECT 1 FROM memories m, json_each(m.sources) j
                                        WHERE j.value = s.session_id || ':' || s.turn)
                        AND NOT EXISTS (SELECT 1 FROM agent_memory a, json_each(a.sources) j
                                        WHERE j.value = s.session_id || ':' || s.turn)))
             ORDER BY s.created_at, s.session_id, s.turn",
        )?;
        let failed = stmt
            .query_map(rusqlite::params![mark.through_summary_at, shared_ms], |r| {
                Ok(FailedTurn {
                    session: r.get(0)?,
                    turn: r.get(1)?,
                    status: r.get(2)?,
                    summary: r.get(3)?,
                    tags: tags(r.get(4)?),
                    created_at: r.get(5)?,
                    subagent: r.get::<_, Option<String>>(6)?.is_some(),
                    role: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((decisions, failed))
    })?)
}

/// Start time of the last finished run, ordered as `MemoryStore::last_run` is.
fn last_started(c: &rusqlite::Connection) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT started_at FROM compile_runs WHERE finished_at IS NOT NULL ORDER BY started_at DESC, id DESC LIMIT 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

/// By first tag (untagged together), then greedy clusters by keyword Jaccard, at most
/// [`MAX_CLUSTER`] items each.
fn clusters(items: Vec<Item>) -> Vec<Vec<Item>> {
    let mut groups: BTreeMap<String, Vec<Item>> = BTreeMap::new();
    for item in items {
        groups.entry(item.tags.first().cloned().unwrap_or_default()).or_default().push(item);
    }
    let mut out = Vec::new();
    for (_, group) in groups {
        let mut built: Vec<(BTreeSet<String>, Vec<Item>)> = Vec::new();
        for item in group {
            let fit = built
                .iter()
                .position(|(words, members)| {
                    members.len() < MAX_CLUSTER
                        && item.text.starts_with("done: ") == members[0].text.starts_with("done: ")
                        && jaccard(&item.words, words) >= CLUSTER_SIMILARITY
                });
            match fit {
                Some(i) => {
                    built[i].0.extend(item.words.iter().cloned());
                    built[i].1.push(item);
                }
                None => built.push((item.words.clone(), vec![item])),
            }
        }
        out.extend(built.into_iter().map(|(_, members)| members));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, text: &str, tag: Option<&str>) -> Item {
        Item::new(id.into(), text.into(), tag.map(str::to_string).into_iter().collect())
    }

    #[test]
    fn clusters_group_by_first_tag_then_similarity() {
        let got = clusters(vec![
            item("1", "use tabs for indentation in go files", Some("GO")),
            item("2", "use tabs for indentation in rust files", Some("RUST")),
            item("3", "tabs for indentation go files please", Some("GO")),
            item("4", "database migrations need a rollback", Some("GO")),
        ]);
        let ids: Vec<Vec<&str>> = got.iter().map(|c| c.iter().map(|i| i.source.as_str()).collect()).collect();
        assert_eq!(ids, [vec!["1", "3"], vec!["4"], vec!["2"]]);
    }

    #[test]
    fn a_cluster_holds_at_most_twelve_items() {
        let items: Vec<Item> = (0..30).map(|i| item(&i.to_string(), "same words every time here", None)).collect();
        let sizes: Vec<usize> = clusters(items).iter().map(Vec::len).collect();
        assert_eq!(sizes, [12, 12, 6]);
    }
}
