use crate::card::Counter;
use crate::judge::{
    AnswerMeta, CascadeMeta, ContextSource, Judge, JudgeContext, JudgeError, JudgeMode, JudgeReply, JudgeRequest,
    Limits, Redactor, ReviewReply, ReviewRequest, Reviewer, Tier,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use crate::protocol::{Answer, Card, Decoded, Kind, Question};

// [SOT:judge:counts] Totals and per-use counts share a reset epoch.
static COUNTS: Mutex<Counts> = Mutex::new(Counts {
    epoch: 0, questions: 0, unknown: 0, by_use: BTreeMap::new(), tiers: BTreeMap::new(), cascade: BTreeMap::new(),
});

struct Counts {
    epoch: u64,
    questions: u64,
    unknown: u64,
    by_use: BTreeMap<Use, LayaUseCount>,
    tiers: BTreeMap<Use, TierCount>,
    cascade: BTreeMap<Use, CascadeCount>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LayaUseCount {
    pub questions: u64,
    pub unknown: u64,
    pub skipped: u64,
}

// W0 shell: 44-13a replaces LayaUseCount with this type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ScriptedUseCount {
    pub questions: u64,
    pub unknown: u64,
    pub skipped: u64,
}

impl std::ops::AddAssign for LayaUseCount {
    fn add_assign(&mut self, other: Self) {
        self.questions += other.questions;
        self.unknown += other.unknown;
        self.skipped += other.skipped;
    }
}

/// Questions per answering tier; `*_unknown` counts the unknown answers of that tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TierCount {
    pub remote: u64,
    pub laya: u64,
    pub fallback: u64,
    pub remote_unknown: u64,
    pub laya_unknown: u64,
    // W0 shell: 44-13a renames `laya` and `laya_unknown` to these two.
    pub scripted: u64,
    pub scripted_unknown: u64,
}

impl std::ops::AddAssign for TierCount {
    fn add_assign(&mut self, other: Self) {
        self.remote += other.remote;
        self.laya += other.laya;
        self.fallback += other.fallback;
        self.remote_unknown += other.remote_unknown;
        self.laya_unknown += other.laya_unknown;
    }
}

/// Reviewer cascade per use: unsure remote answers sent, resolved by the reviewer, left unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CascadeCount {
    pub unsure: u64,
    pub resolved: u64,
    pub unresolved: u64,
}

impl std::ops::AddAssign for CascadeCount {
    fn add_assign(&mut self, other: Self) {
        self.unsure += other.unsure;
        self.resolved += other.resolved;
        self.unresolved += other.unresolved;
    }
}

/// What the asker would do for the next call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgeStatus {
    pub mode: JudgeMode,
    pub tiers: Vec<Tier>,
    pub remote: Option<(String, String)>,
    pub leaves_machine: bool,
}

fn counts() -> std::sync::MutexGuard<'static, Counts> {
    COUNTS.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn laya_counts() -> (u64, u64) {
    let c = counts();
    (c.questions, c.unknown)
}

pub fn laya_use_counts() -> Vec<(Use, LayaUseCount)> {
    counts().by_use.iter().map(|(&use_, &count)| (use_, count)).collect()
}

// W0 shells: 44-13a renames the laya_* functions to these names.
pub fn scripted_counts() -> (u64, u64) {
    unimplemented!("44-13a: scripted_counts")
}

pub fn scripted_use_counts() -> Vec<(Use, ScriptedUseCount)> {
    unimplemented!("44-13a: scripted_use_counts")
}

pub fn reset_scripted_counts() {
    unimplemented!("44-13a: reset_scripted_counts")
}

pub fn judge_tier_counts() -> Vec<(Use, TierCount)> {
    counts().tiers.iter().map(|(&use_, &count)| (use_, count)).collect()
}

pub fn judge_cascade_counts() -> Vec<(Use, CascadeCount)> {
    counts().cascade.iter().map(|(&use_, &count)| (use_, count)).collect()
}

pub fn reset_laya_counts() {
    let mut c = counts();
    c.epoch += 1;
    c.questions = 0;
    c.unknown = 0;
    c.by_use.clear();
    c.tiers.clear();
    c.cascade.clear();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Use {
    NeedsPlan = 1,
    Coverage = 2,
    Scope = 3,
    Contradiction = 4,
    Difficulty = 5,
    Skill = 7,
    MemoryRelevant = 8,
    Requirement = 9,
    GitKind = 10,
    ShellRisk = 11,
    ReturnValid = 12,
    MemoryCompile = 13,
    Narration = 14,
    StaleResult = 15,
    SotKeyword = 16,
    OverrideIntent = 17,
    Deviation = 20,
    StepDone = 21,
}
pub trait AnswerSink: Send + Sync {
    fn record(&self, use_: Use, card: &Card, q: &Question, a: &Answer);
    fn record_judged(&self, use_: Use, card: &Card, q: &Question, a: &Answer, _meta: &AnswerMeta) {
        self.record(use_, card, q, a);
    }
    fn usage(&self, _use_: Use, _reply: &JudgeReply) {}
    /// The session answers are recorded under, when the sink knows it.
    fn session_id(&self) -> Option<String> {
        None
    }
    fn warning(&self, _cause: &str) {}
}
type Script = Arc<dyn Fn(Use, &Card, &[Question]) -> Vec<Answer> + Send + Sync>;

// A scripted asker answers as the scripted tier, one call per item.
struct ScriptJudge(Script);

impl Judge for ScriptJudge {
    fn tier(&self) -> Tier {
        Tier::Scripted
    }
    fn leaves_machine(&self) -> bool {
        false
    }
    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 800 }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|r| {
                Ok(JudgeReply {
                    answers: (self.0)(r.use_, r.card, r.questions),
                    usage: None,
                    provider: "script".into(),
                    model: "script".into(),
                    latency_ms: 0,
                })
            })
            .collect()
    }
}

/// How one item was answered: the tier, how many leading questions it filled, and what to record.
struct Served {
    filled: usize,
    meta: AnswerMeta,
}

fn read<T: Clone>(lock: &RwLock<T>) -> T {
    lock.read().unwrap_or_else(|p| p.into_inner()).clone()
}

fn write<T>(lock: &RwLock<T>, value: T) {
    *lock.write().unwrap_or_else(|p| p.into_inner()) = value;
}

pub struct Asker {
    local: Option<Arc<dyn Judge>>,
    scripted: bool,
    remote: RwLock<Option<Arc<dyn Judge>>>,
    context: RwLock<Option<Arc<dyn ContextSource>>>,
    redactor: RwLock<Option<Arc<dyn Redactor>>>,
    mode: RwLock<JudgeMode>,
    reviewer: RwLock<Option<Arc<dyn Reviewer>>>,
    cascade: AtomicBool,
    count: Counter,
    sink: Option<Arc<dyn AnswerSink>>,
    warned: Mutex<HashSet<&'static str>>,
}
impl Asker {
    pub fn new(count: Counter, sink: Option<Arc<dyn AnswerSink>>) -> Self {
        Self {
            local: None,
            scripted: false,
            remote: RwLock::new(None),
            context: RwLock::new(None),
            redactor: RwLock::new(None),
            mode: RwLock::new(JudgeMode::Auto),
            reviewer: RwLock::new(None),
            cascade: AtomicBool::new(true),
            count,
            sink,
            warned: Mutex::new(HashSet::new()),
        }
    }
    pub fn scripted(f: Script) -> Self {
        Self {
            local: Some(Arc::new(ScriptJudge(f))),
            scripted: true,
            ..Self::new(Arc::new(|s| s.split_whitespace().count()), None)
        }
    }
    pub fn with_sink(mut self, sink: Arc<dyn AnswerSink>) -> Self {
        self.sink = Some(sink);
        self
    }
    pub fn with_counter(mut self, count: Counter) -> Self {
        self.count = count;
        self
    }
    pub fn set_remote(&self, judge: Arc<dyn Judge>) {
        write(&self.remote, Some(judge));
    }
    pub fn clear_remote(&self) {
        write(&self.remote, None);
    }
    pub fn set_context_source(&self, source: Arc<dyn ContextSource>) {
        write(&self.context, Some(source));
    }
    pub fn set_redactor(&self, redactor: Arc<dyn Redactor>) {
        write(&self.redactor, Some(redactor));
    }
    pub fn set_mode(&self, mode: JudgeMode) {
        write(&self.mode, mode);
    }
    pub fn set_reviewer(&self, reviewer: Arc<dyn Reviewer>) {
        write(&self.reviewer, Some(reviewer));
    }
    /// `local.judge_cascade`: whether unsure remote answers go to the reviewer.
    pub fn set_cascade(&self, on: bool) {
        self.cascade.store(on, Ordering::Relaxed);
    }

    /// Whether unsure remote answers go to the reviewer now.
    pub fn cascade_on(&self) -> bool {
        self.cascade.load(Ordering::Relaxed)
    }

    /// Raises a warning once through the sink, as a tier's own failures do.
    pub fn warn_once(&self, cause: &'static str) {
        self.warn(cause);
    }
    /// Passes a notice's own text to the sink each time, with no once-per-cause set.
    pub fn warn_text(&self, text: &str) {
        if let Some(sink) = &self.sink {
            sink.warning(text);
        }
    }
    pub fn has_remote(&self) -> bool {
        read(&self.remote).is_some()
    }
    pub fn available(&self) -> bool {
        self.has_model_tier()
    }
    /// True only when a remote tier will be asked or the asker is scripted; Off is never (S1).
    pub fn has_model_tier(&self) -> bool {
        read(&self.mode) != JudgeMode::Off && (self.scripted || self.has_remote())
    }
    pub fn judge_status(&self) -> JudgeStatus {
        let mode = read(&self.mode);
        let tiers = self.tiers(mode);
        JudgeStatus {
            mode,
            tiers: tiers.iter().map(|t| t.tier()).collect(),
            remote: read(&self.remote).and_then(|r| r.describe()),
            leaves_machine: tiers.iter().any(|t| t.leaves_machine()),
        }
    }
    pub fn counter(&self) -> Counter {
        self.count.clone()
    }
    pub fn reset_warnings(&self) {
        self.warned
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }
    pub fn ask(&self, use_: Use, card: &Card, qs: &[Question]) -> Vec<Answer> {
        self.ask_batch(use_, &[(card.clone(), qs.to_vec())])
            .remove(0)
    }
    // [SOT:judge:chain] The tiers a call may use, in order: remote, then the scripted slot; Off has none.
    fn tiers(&self, mode: JudgeMode) -> Vec<Arc<dyn Judge>> {
        let remote = read(&self.remote);
        let local = self.local.clone();
        match mode {
            JudgeMode::Auto => remote.into_iter().chain(local).collect(),
            JudgeMode::Remote => remote.into_iter().collect(),
            JudgeMode::Off => vec![],
        }
    }
    pub fn ask_batch(&self, use_: Use, items: &[(Card, Vec<Question>)]) -> Vec<Vec<Answer>> {
        self.ask_batch_as(None, use_, items)
    }
    // Each tier takes the items still pending; a failed or oversize item moves on.
    pub fn ask_batch_as(&self, first: Option<Use>, use_: Use, items: &[(Card, Vec<Question>)]) -> Vec<Vec<Answer>> {
        let epoch = counts().epoch;
        let questions = items.iter().map(|(_, qs)| qs.len() as u64).sum::<u64>();
        let mut answers: Vec<Vec<Answer>> = items
            .iter()
            .map(|(_, qs)| qs.iter().map(|q| unknown(q.options.len())).collect())
            .collect();
        let mut served: Vec<Option<Served>> = items.iter().map(|_| None).collect();
        let mut shown: Vec<Option<Card>> = items.iter().map(|_| None).collect();
        let mut pending: Vec<usize> = (0..items.len()).collect();
        let mode = read(&self.mode);
        for judge in self.tiers(mode) {
            if pending.is_empty() {
                break;
            }
            self.run_tier(use_, judge.as_ref(), items, &pending, &mut answers, &mut served, &mut shown);
            pending.retain(|&i| served[i].is_none());
        }
        let mut cascade: Vec<Vec<Option<CascadeMeta>>> = items.iter().map(|(_, qs)| vec![None; qs.len()]).collect();
        for (i, s) in served.iter().enumerate() {
            if let Some(s) = s.as_ref().filter(|s| s.meta.tier == Tier::Remote) {
                for (a, slot) in answers[i].iter().zip(cascade[i].iter_mut()).take(s.filled) {
                    let first_probabilities = a.probabilities.clone();
                    *slot = Some(CascadeMeta { first_probabilities, reviewer_model: None, resolved: false });
                }
            }
        }
        let cascade_count = self.review(mode, items, &served, &shown, &mut answers, &mut cascade);
        let mut tier_count = TierCount::default();
        for (i, (_, qs)) in items.iter().enumerate() {
            let filled = served[i].as_ref().map_or(0, |s| s.filled);
            if let Some(s) = &served[i] {
                for a in &answers[i][..filled] {
                    let unknown = u64::from(a.decoded == Decoded::Unknown);
                    match s.meta.tier {
                        Tier::Remote => {
                            tier_count.remote += 1;
                            tier_count.remote_unknown += unknown;
                        }
                        _ => {
                            tier_count.laya += 1;
                            tier_count.laya_unknown += unknown;
                        }
                    }
                }
            }
            tier_count.fallback += (qs.len() - filled) as u64;
        }
        // A question that started before a reset is not counted after it.
        let mut c = counts();
        if c.epoch == epoch {
            let unknown = answers.iter().flatten().filter(|a| a.decoded == Decoded::Unknown).count() as u64;
            c.questions += questions;
            c.unknown += unknown;
            if questions != 0 {
                let skipped = tier_count.fallback;
                *c.by_use.entry(use_).or_default() += LayaUseCount { questions, unknown, skipped };
                *c.tiers.entry(use_).or_default() += tier_count;
            }
            if cascade_count != CascadeCount::default() {
                *c.cascade.entry(use_).or_default() += cascade_count;
            }
        }
        drop(c);
        if let Some(sink) = &self.sink {
            let fallback = AnswerMeta::new(Tier::Fallback);
            for (i, ((card, qs), row)) in items.iter().zip(&answers).enumerate() {
                let card = shown[i].as_ref().unwrap_or(card);
                for (j, (q, a)) in qs.iter().zip(row).enumerate() {
                    let mut meta = match &served[i] {
                        Some(s) if j < s.filled => s.meta.clone(),
                        _ => fallback.clone(),
                    };
                    meta.cascade = cascade[i][j].clone();
                    let own = if j == 0 { first.unwrap_or(use_) } else { use_ };
                    sink.record_judged(own, card, q, a, &meta);
                }
            }
        }
        answers
    }
    // [SOT:judge:cascade] Each unsure answer of a remote-served item goes to the reviewer alone, with the card the remote tier saw.
    fn review(
        &self,
        mode: JudgeMode,
        items: &[(Card, Vec<Question>)],
        served: &[Option<Served>],
        shown: &[Option<Card>],
        answers: &mut [Vec<Answer>],
        cascade: &mut [Vec<Option<CascadeMeta>>],
    ) -> CascadeCount {
        let mut count = CascadeCount::default();
        let Some(reviewer) = read(&self.reviewer) else { return count };
        if mode == JudgeMode::Off || !self.cascade.load(Ordering::Relaxed) {
            return count;
        }
        let redactor = read(&self.redactor);
        let mut at: Vec<(usize, usize)> = Vec::new();
        let mut cards: Vec<Option<Card>> = items.iter().map(|_| None).collect();
        for (i, s) in served.iter().enumerate() {
            let Some(s) = s.as_ref().filter(|s| s.meta.tier == Tier::Remote) else { continue };
            for (j, (question, answer)) in items[i].1.iter().zip(answers[i].iter()).enumerate().take(s.filled) {
                if !is_unsure(question, answer) {
                    continue;
                }
                if cards[i].is_none() {
                    cards[i] = Some(match (&shown[i], &redactor) {
                        (Some(card), _) => card.clone(),
                        (None, Some(r)) => Card { text: r.redact(&items[i].0.text) },
                        (None, None) => items[i].0.clone(),
                    });
                }
                at.push((i, j));
            }
        }
        if at.is_empty() {
            return count;
        }
        let session = self.sink.as_ref().and_then(|s| s.session_id());
        let reqs: Vec<ReviewRequest<'_>> = at
            .iter()
            .filter_map(|&(i, j)| {
                Some(ReviewRequest { card: cards[i].as_ref()?, question: &items[i].1[j], session: session.as_deref() })
            })
            .collect();
        let mut results = reviewer.review_batch(&reqs).into_iter();
        drop(reqs);
        for (i, j) in at {
            count.unsure += 1;
            let result = results.next().unwrap_or(Err(JudgeError::Unavailable("")));
            let Some(meta) = cascade[i][j].as_mut() else { continue };
            match result {
                Ok(ReviewReply { decoded, model }) => {
                    meta.reviewer_model = Some(model.clone());
                    match one_hot(&items[i].1[j], decoded) {
                        Some(probabilities) => {
                            answers[i][j] = Answer { probabilities, decoded, checkpoint: model, cached: false };
                            meta.resolved = true;
                            count.resolved += 1;
                        }
                        None => count.unresolved += 1,
                    }
                }
                Err(e) => {
                    meta.reviewer_model = Some(String::new());
                    count.unresolved += 1;
                    self.warn(review_cause(e));
                }
            }
        }
        count
    }
    #[allow(clippy::too_many_arguments)]
    fn run_tier(
        &self,
        use_: Use,
        judge: &dyn Judge,
        items: &[(Card, Vec<Question>)],
        pending: &[usize],
        answers: &mut [Vec<Answer>],
        served: &mut [Option<Served>],
        shown: &mut [Option<Card>],
    ) {
        let (tier, limits, leaves) = (judge.tier(), judge.limits(), judge.leaves_machine());
        // Only a tier that leaves the machine gets context, and everything it gets is redacted.
        let redactor = if leaves { read(&self.redactor) } else { None };
        let source = if leaves && judge.usable() { read(&self.context) } else { None };
        let mut sent: Vec<(usize, Card, Option<JudgeContext>)> = Vec::new();
        // One context per distinct card in this call; use_ is fixed for the call.
        let mut built: BTreeMap<String, Option<JudgeContext>> = BTreeMap::new();
        for &i in pending {
            let (card, qs) = &items[i];
            if qs.len() > limits.max_questions {
                self.warn(size_cause(tier, true));
                continue;
            }
            let card = match &redactor {
                Some(r) => Card { text: r.redact(&card.text) },
                None => card.clone(),
            };
            let context = match &source {
                Some(s) => built
                    .entry(card.text.clone())
                    .or_insert_with(|| {
                        s.context(use_, &card).map(|mut c| {
                            if let Some(r) = &redactor {
                                c.text = r.redact(&c.text);
                            }
                            c
                        })
                    })
                    .clone(),
                None => None,
            };
            let tokens = (self.count)(&card.text) + context.as_ref().map_or(0, |c| (self.count)(&c.text));
            if tokens > limits.max_card_tokens {
                self.warn(size_cause(tier, false));
                continue;
            }
            sent.push((i, card, context));
        }
        if sent.is_empty() {
            return;
        }
        let reqs: Vec<JudgeRequest<'_>> = sent
            .iter()
            .map(|(i, card, context)| JudgeRequest {
                use_,
                card,
                questions: &items[*i].1,
                context: context.as_ref(),
            })
            .collect();
        let mut results = judge.ask_batch(&reqs).into_iter();
        drop(reqs);
        for (i, card, context) in sent {
            match results.next().unwrap_or(Err(JudgeError::Unavailable(""))) {
                Ok(reply) => {
                    if let Some(sink) = &self.sink
                        && reply.usage.is_some()
                    {
                        sink.usage(use_, &reply);
                    }
                    let filled = reply.answers.len().min(items[i].1.len());
                    // A remote reply that is short or has unusable probabilities (the malformed-reply marker) leaves the item pending.
                    let unusable = |a: &Answer| a.probabilities.is_empty() || a.probabilities.iter().any(|p| !p.is_finite() || *p < 0.0);
                    if tier == Tier::Remote && (filled < items[i].1.len() || reply.answers.iter().take(filled).any(unusable)) {
                        self.warn("judge remote: malformed reply");
                        continue;
                    }
                    let mut meta = AnswerMeta::new(tier);
                    meta.latency_ms = Some(reply.latency_ms);
                    meta.context_sha = context.map(|c| c.sha);
                    if leaves {
                        meta.provider = Some(reply.provider);
                        meta.model = Some(reply.model);
                        shown[i] = Some(card);
                    }
                    for (slot, answer) in answers[i].iter_mut().zip(reply.answers) {
                        *slot = answer;
                    }
                    served[i] = Some(Served { filled, meta });
                }
                Err(e) => self.warn(error_cause(tier, e)),
            }
        }
    }
    fn warn(&self, cause: &'static str) {
        if self
            .warned
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(cause)
            && let Some(sink) = &self.sink
        {
            sink.warning(cause);
        }
    }
}

// Valid probabilities that the band or the confidence rules left undecided; a malformed answer is never cascaded.
fn is_unsure(q: &Question, a: &Answer) -> bool {
    let expected = if q.kind == Kind::Noul { 1 } else { q.options.len() };
    a.decoded == Decoded::Unknown && a.probabilities.len() == expected && crate::protocol::check(q.kind, &a.probabilities).is_ok()
}

// The reviewer's value as probabilities, or None when it does not fit the question.
fn one_hot(q: &Question, decoded: Decoded) -> Option<Vec<f32>> {
    match (q.kind, decoded) {
        (Kind::Noul, Decoded::Noul(b)) => Some(vec![if b { 1.0 } else { 0.0 }]),
        (Kind::Choice, Decoded::Choice(i)) | (Kind::Score, Decoded::Score(i)) if i < q.options.len() => {
            let mut p = vec![0.0; q.options.len()];
            p[i] = 1.0;
            Some(p)
        }
        _ => None,
    }
}

fn review_cause(e: JudgeError) -> &'static str {
    match e {
        JudgeError::Auth => "judge cascade: auth",
        JudgeError::RateLimited => "judge cascade: rate limited",
        JudgeError::Server => "judge cascade: server",
        JudgeError::Timeout => "judge cascade: timeout",
        JudgeError::Unavailable("no reviewer model") => "judge cascade: no reviewer model",
        JudgeError::Unavailable(_) => "judge cascade: unavailable",
    }
}

fn size_cause(tier: Tier, too_many: bool) -> &'static str {
    match (tier, too_many) {
        (Tier::Scripted, true) => "too many questions",
        (Tier::Scripted, false) => "card over 800 tokens",
        (_, true) => "judge remote: too many questions",
        (_, false) => "judge remote: card over limit",
    }
}

fn error_cause(tier: Tier, e: JudgeError) -> &'static str {
    match (tier, e) {
        (Tier::Remote, JudgeError::Auth) => "judge remote: auth",
        (Tier::Remote, JudgeError::RateLimited) => "judge remote: rate limited",
        (Tier::Remote, JudgeError::Server) => "judge remote: server",
        (Tier::Remote, JudgeError::Timeout) => "judge remote: timeout",
        (Tier::Remote, JudgeError::Unavailable(_)) => "judge remote: unavailable",
        (_, JudgeError::Unavailable(cause)) if !cause.is_empty() => cause,
        _ => "judge error",
    }
}

pub fn unknown(_n_options: usize) -> Answer {
    Answer {
        probabilities: vec![],
        decoded: Decoded::Unknown,
        checkpoint: "none".into(),
        cached: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recording(Mutex<Vec<String>>);

    impl AnswerSink for Recording {
        fn record(&self, _use_: Use, _card: &Card, _q: &Question, _a: &Answer) {}
        fn warning(&self, cause: &str) {
            self.0.lock().unwrap().push(cause.to_string());
        }
    }

    #[test]
    fn warn_text_reaches_the_sink_each_time() {
        let sink = Arc::new(Recording::default());
        let ask = Asker::new(Arc::new(|s| s.split_whitespace().count()), Some(sink.clone()));
        ask.warn_text("a");
        ask.warn_text("a");
        ask.warn_text("b");
        assert_eq!(*sink.0.lock().unwrap(), vec!["a", "a", "b"]);
    }
}
