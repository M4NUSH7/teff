//! Scribe write quality: capture, support and tag accuracy over generated sessions (47-19).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::future::BoxFuture;
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use teff_provider::fallback::ModelKey;
use teff_provider::{
    Capabilities, ChatRequest, EventStream, ModelEntry, Provider, ProviderError, StopReason, StreamEvent, Usage,
    WireFormat,
};
use teff_store::Db;

use super::eval_tiers::EvalCtx;
use super::scribe::{ScribeError, ScribeSpan, SpanPrompt, run_scribe};
use super::tagging::tags_by_path;
use super::{Filter, Memory, MemoryStore, keywords};
use crate::models::{Models, PickError, Picked};
use crate::protocol::{Role, SessionId};
use crate::sot::Vocabulary;

/// Sessions `run` generates.
const CASES: usize = 50;
/// Uncaptured labels `render` lists.
const LISTED: usize = 10;

/// The topics the generated paths fall under.
const VOCAB: &str = r#"
[[keyword]]
name = "AUTH"
description = "sign-in and access"
paths = ["src/auth/**"]

[[keyword]]
name = "STORAGE"
description = "stored data"
paths = ["src/storage/**"]

[[keyword]]
name = "API"
description = "the public interface"
paths = ["src/api/**"]

[[keyword]]
name = "BUILD"
description = "build and release"
paths = ["src/build/**"]
"#;

/// A topic folder, its tag and four decisions that share almost no words, each with its reason.
struct Area {
    dir: &'static str,
    tag: &'static str,
    decisions: [(&'static str, &'static str); 4],
}

const AREAS: [Area; 4] = [
    Area {
        dir: "auth",
        tag: "AUTH",
        decisions: [
            ("hash login credentials with argon2id", "older digests truncate long input"),
            ("expire refresh tokens after thirty days", "stolen devices must lose access"),
            ("lock accounts following five failures", "guessing attacks were seen in staging"),
            ("rotate signing keys every quarter", "auditors require periodic renewal"),
        ],
    },
    Area {
        dir: "storage",
        tag: "STORAGE",
        decisions: [
            ("open the sqlite journal in wal mode", "concurrent readers cannot be blocked"),
            ("keep money amounts as integer cents", "floating point totals drifted"),
            ("batch imports into single transactions", "row by row commits were slow"),
            ("index orders on customer identifier", "the dashboard query scanned everything"),
        ],
    },
    Area {
        dir: "api",
        tag: "API",
        decisions: [
            ("version public routes under a prefix", "mobile clients upgrade late"),
            ("return problem details for errors", "integrators parsed free text badly"),
            ("limit page size to hundred items", "large responses exhausted memory"),
            ("retry webhook deliveries with backoff", "receivers drop requests during deploys"),
        ],
    },
    Area {
        dir: "build",
        tag: "BUILD",
        decisions: [
            ("pin the compiler toolchain in the repository", "unpinned upgrades broke warnings"),
            ("cache dependency artifacts between pipeline runs", "cold builds took twenty minutes"),
            ("run migrations before the service starts", "partial schemas crashed startup"),
            ("sign release archives in the pipeline", "downloads must be verifiable"),
        ],
    },
];

/// Prompts that decide nothing.
const CHATTER: [&str; 6] = [
    "show me the current layout of the module",
    "run the checks again",
    "rename that variable for clarity",
    "what does this function return",
    "add a short comment there",
    "looks good, continue",
];

/// One decision planted in a case: the words its stored row must carry, the words of its reason and its tags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub keywords: Vec<String>,
    pub why_keywords: Vec<String>,
    pub tags: Vec<String>,
}

/// One generated session, the reply the scribe is replayed with and the decisions planted in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScribeCase {
    pub span: ScribeSpan,
    pub reply: String,
    pub labels: Vec<Label>,
}

/// The counts behind capture, support and tag accuracy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScribeEvalReport {
    pub cases: usize,
    pub labels: usize,
    pub captured: usize,
    pub rows: usize,
    pub supported: usize,
    pub tag_ok: usize,
    /// The 1-based case number and keywords of every label no row captured.
    pub uncaptured: Vec<(usize, String)>,
}

/// `part` of `whole`; nothing to measure counts as whole.
fn share(part: usize, whole: usize) -> f64 {
    if whole == 0 { 1.0 } else { part as f64 / whole as f64 }
}

impl ScribeEvalReport {
    /// Captured labels over labels.
    pub fn capture(&self) -> f64 {
        share(self.captured, self.labels)
    }

    /// Supported rows over rows.
    pub fn support(&self) -> f64 {
        share(self.supported, self.rows)
    }

    /// Rows with the label's tags over rows.
    pub fn tags(&self) -> f64 {
        share(self.tag_ok, self.rows)
    }

    /// True when capture is at least 95% and support at least 98%.
    pub fn gates_passed(&self) -> bool {
        self.capture() >= 0.95 && self.support() >= 0.98
    }

    pub fn render(&self) -> String {
        let mut out = format!(
            "capture {:.1}% ({} of {} labels)\nsupport {:.1}% ({} of {} rows)\ntags {:.1}% ({} of {} rows)\nsessions: {}",
            self.capture() * 100.0,
            self.captured,
            self.labels,
            self.support() * 100.0,
            self.supported,
            self.rows,
            self.tags() * 100.0,
            self.tag_ok,
            self.rows,
            self.cases,
        );
        if !self.uncaptured.is_empty() {
            out.push_str("\nuncaptured:");
            for (case, words) in self.uncaptured.iter().take(LISTED) {
                out.push_str(&format!("\n  case {case}: {words}"));
            }
        }
        out
    }
}

/// The next value of a splitmix64 stream.
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn pick(state: &mut u64, n: usize) -> usize {
    (next(state) % n as u64) as usize
}

/// Session `i` of the stream; every tenth one leaves its last decision out of the reply.
fn generate_case(state: &mut u64, seed: u64, i: usize) -> ScribeCase {
    let area = &AREAS[pick(state, AREAS.len())];
    let count = 1 + (seed.wrapping_add(i as u64) % 4) as usize;
    let low = count.max(3);
    let total = low + pick(state, 9 - low);
    let first = pick(state, area.decisions.len());
    let start = pick(state, total);
    let paths = vec![format!("src/{}/handler.rs", area.dir), format!("src/{}/mod.rs", area.dir)];
    let mut texts: Vec<String> = (0..total).map(|_| CHATTER[pick(state, CHATTER.len())].to_string()).collect();
    let mut facts: Vec<String> = (0..total).map(|t| format!("{} edit {}", t + 1, paths[t % 2])).collect();
    let mut labels = Vec::new();
    let mut rows = Vec::new();
    for d in 0..count {
        let (what, why) = area.decisions[(first + d) % area.decisions.len()];
        let at = (start + d) % total;
        if pick(state, 2) == 0 {
            texts[at] = format!("we decided to {what} because {why}");
        } else {
            texts[at] = format!("we decided to {what}");
            facts.push(format!("{} run_tests {} exit 1 error {why}", at + 1, paths[0]));
        }
        labels.push(Label { keywords: keywords(what), why_keywords: keywords(why), tags: vec![area.tag.to_string()] });
        rows.push(json!({"type": "decision", "content": what, "why": why, "supersedes": null}));
    }
    if i % 10 == 9 {
        rows.pop();
    }
    let prompts: Vec<SpanPrompt> = texts
        .into_iter()
        .zip(1u32..)
        .map(|(text, turn)| SpanPrompt { decision_id: format!("d{}-{turn}", i + 1), turn, text })
        .collect();
    let id = format!("eval-{:08x}", next(state) >> 32);
    let diff = vec![format!("{:08x} update {} module (2 files)", next(state) >> 32, area.dir)];
    ScribeCase {
        span: ScribeSpan {
            session: SessionId::from(id.as_str()),
            turns: prompts.iter().map(|p| p.turn).collect(),
            last_decision: prompts.last().map(|p| p.decision_id.clone()),
            prompts,
            facts,
            diff,
            paths,
        },
        reply: json!({ "rows": rows }).to_string(),
        labels,
    }
}

/// `n` sessions with 1 to 4 planted decisions each, the same for the same seed.
pub fn generate_cases(seed: u64, n: usize) -> Vec<ScribeCase> {
    let mut state = seed;
    (0..n).map(|i| generate_case(&mut state, seed, i)).collect()
}

/// A provider that answers every request with one recorded reply.
struct Replay(String);

impl Provider for Replay {
    fn id(&self) -> &str {
        "replay"
    }

    fn stream<'a>(&'a self, _req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        let events = vec![
            StreamEvent::TextDelta(self.0.clone()),
            StreamEvent::Done { stop: StopReason::EndTurn, model_served: None },
        ];
        Box::pin(async move { Ok(Box::pin(stream::iter(events.into_iter().map(Ok))) as EventStream) })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct ReplayModels(Arc<Replay>);

impl Models for ReplayModels {
    fn pick(&self, _role: Role) -> Result<Picked, PickError> {
        Ok(Picked {
            provider: self.0.clone(),
            key: ModelKey { provider: "replay".into(), model: "replay".into() },
            entry: ModelEntry {
                id: "replay".into(),
                format: WireFormat::ChatCompletions,
                base_url: None,
                context: 128_000,
                max_output: 4096,
                price: None,
                caps: Capabilities::default(),
            },
            effort: None,
        })
    }

    fn report(&self, _key: &ModelKey, _err: &ProviderError) {}

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }
}

/// A scratch store's folder, removed on drop.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Scratch folders made by this process.
static SCRATCH_COUNT: AtomicU64 = AtomicU64::new(0);

/// The rows the scribe stores for `case` in a fresh store in the system temp folder; an unusable reply stores none.
async fn replay(case: &ScribeCase, tags: &[String]) -> Result<Vec<Memory>, String> {
    let name = format!("teff-scribe-eval-{}-{}", std::process::id(), SCRATCH_COUNT.fetch_add(1, Ordering::Relaxed));
    // Declared before the store so the database closes before its folder is removed.
    let scratch = Scratch(std::env::temp_dir().join(name));
    let db = Arc::new(Db::open(&teff_store::memory_db(&scratch.0)).map_err(|e| e.to_string())?);
    let store = MemoryStore::new(db).with_root(scratch.0.clone());
    let models = ReplayModels(Arc::new(Replay(case.reply.clone())));
    match run_scribe(&models, &store, &case.span, tags, None).await {
        Ok(_) | Err(ScribeError::Invalid(_)) => store.list(&Filter::default()).map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// A word without its plural or verb ending.
fn stem(word: &str) -> String {
    let ends: &[&str] = if word.ends_with("ss") { &[] } else { &["ing", "ed", "es", "s"] };
    let cut = ends.iter().find_map(|end| word.strip_suffix(end).filter(|head| head.len() >= 3)).unwrap_or(word);
    cut.strip_suffix('e').filter(|head| head.len() >= 3).unwrap_or(cut).to_string()
}

/// The stemmed keywords of `text`, read word by word so a long text is not cut at the keyword limit.
fn terms(text: &str) -> BTreeSet<String> {
    text.split_whitespace().flat_map(keywords).map(|w| stem(&w)).collect()
}

/// How many of the label's words `row` holds, when that is at least 60% of them, rounded up.
fn hits(row: &BTreeSet<String>, label: &Label) -> Option<usize> {
    let want: BTreeSet<String> = label.keywords.iter().map(|w| stem(&w.to_lowercase())).collect();
    let found = want.iter().filter(|w| row.contains(*w)).count();
    (!want.is_empty() && found >= (want.len() * 3).div_ceil(5)).then_some(found)
}

fn sorted(tags: &[String]) -> Vec<&String> {
    let mut out: Vec<&String> = tags.iter().collect();
    out.sort();
    out
}

/// Adds the measures of case number `n` and its stored rows to `report`.
fn measure(report: &mut ScribeEvalReport, n: usize, case: &ScribeCase, rows: &[Memory]) {
    let span = &case.span;
    let said: BTreeSet<String> = span
        .prompts
        .iter()
        .map(|p| p.text.as_str())
        .chain(span.facts.iter().map(String::as_str))
        .chain(span.diff.iter().map(String::as_str))
        .flat_map(terms)
        .collect();
    let held: Vec<BTreeSet<String>> = rows.iter().map(|r| terms(&r.content)).collect();
    report.cases += 1;
    report.labels += case.labels.len();
    report.rows += rows.len();
    for label in &case.labels {
        if held.iter().any(|row| hits(row, label).is_some()) {
            report.captured += 1;
        } else {
            report.uncaptured.push((n, label.keywords.join(" ")));
        }
    }
    for (row, words) in rows.iter().zip(&held) {
        if row.why.as_deref().is_none_or(|why| terms(why).is_subset(&said)) {
            report.supported += 1;
        }
        let best = case.labels.iter().filter_map(|l| hits(words, l).map(|h| (h, l))).max_by_key(|(h, _)| *h);
        if best.is_some_and(|(_, l)| sorted(&l.tags) == sorted(&row.sot_tags)) {
            report.tag_ok += 1;
        }
    }
}

// [SOT:mem:eval-scribe] Each case is replayed through the scribe into a scratch store in the system temp folder, removed after.
pub fn run(ctx: &EvalCtx) -> Result<ScribeEvalReport, String> {
    let mut cases = generate_cases(ctx.seed, CASES);
    if let Some(path) = &ctx.set {
        // A recorded reply file holds one JSON reply per line, in case order.
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let replies: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        if replies.len() != cases.len() {
            return Err(format!("{}: {} replies for {} cases", path.display(), replies.len(), cases.len()));
        }
        for (case, reply) in cases.iter_mut().zip(replies) {
            case.reply = reply.to_string();
        }
    }
    score(ctx, &cases)
}

/// The measures of the given cases; `run` is this over 50 generated cases of the seed in `ctx`.
pub fn score(_ctx: &EvalCtx, cases: &[ScribeCase]) -> Result<ScribeEvalReport, String> {
    let vocab = Vocabulary::parse(VOCAB).map_err(|e| e.to_string())?;
    let measured = || -> Result<ScribeEvalReport, String> {
        let runtime = tokio::runtime::Builder::new_current_thread().build().map_err(|e| e.to_string())?;
        let mut report = ScribeEvalReport::default();
        for (i, case) in cases.iter().enumerate() {
            let tags = tags_by_path(&vocab, &case.span.paths);
            let rows = runtime.block_on(replay(case, &tags))?;
            measure(&mut report, i + 1, case, &rows);
        }
        Ok(report)
    };
    // block_on panics on a thread inside a runtime, so it runs on its own thread.
    std::thread::scope(|s| s.spawn(measured).join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
}
