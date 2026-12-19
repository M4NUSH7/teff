//! Records the answers of a decision source and replays them with no key.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Question};

/// `origin` of a verdict the main model asked for, stored with its template and record ids.
pub const ASKED_BY_MODEL: &str = "asked-by-model";

/// The hash of a question's kind, text and options.
pub fn question_hash(q: &Question) -> String {
    let mut text = String::from(q.kind.type_name());
    text.push('\n');
    text.push_str(&q.text);
    for option in &q.options {
        text.push('\n');
        text.push_str(option);
    }
    crate::sha::sha256_hex(text.as_bytes())
}

/// The hash of a card's text.
pub fn card_hash(c: &Card) -> String {
    crate::sha::sha256_hex(c.text.as_bytes())
}

/// The key one recorded answer is identified by.
fn answer_key(source: &str, model: &str, question: &str, card: &str) -> String {
    serde_json::to_string(&[source, model, question, card]).expect("strings always serialize")
}

/// One recorded answer, on disk and in memory.
#[derive(Deserialize, Serialize)]
struct Line {
    source: String,
    model: String,
    question: String,
    card: String,
    probabilities: Vec<f32>,
    decoded: Recorded,
    checkpoint: String,
}

#[derive(Deserialize, Serialize)]
struct Recorded {
    kind: String,
    value: Value,
}

fn recorded(decoded: Decoded) -> Recorded {
    let (kind, value) = match decoded {
        Decoded::Choice(i) => ("choice", Value::from(i)),
        Decoded::Score(i) => ("score", Value::from(i)),
        Decoded::Noul(b) => ("noul", Value::from(b)),
        Decoded::Unknown => ("unknown", Value::Null),
    };
    Recorded { kind: kind.to_string(), value }
}

fn decode(recorded: &Recorded) -> Option<Decoded> {
    match (recorded.kind.as_str(), &recorded.value) {
        ("choice", Value::Number(n)) => n.as_u64().map(|v| Decoded::Choice(v as usize)),
        ("score", Value::Number(n)) => n.as_u64().map(|v| Decoded::Score(v as usize)),
        ("noul", Value::Bool(b)) => Some(Decoded::Noul(*b)),
        ("unknown", Value::Null) => Some(Decoded::Unknown),
        _ => None,
    }
}

/// Appends one JSON line, creating the file and its parent folders.
fn append(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(text.as_bytes())?;
    f.write_all(b"\n")
}

/// The keys already in the file; a line that cannot be read is left out.
fn recorded_keys(path: &Path) -> HashSet<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashSet::new();
    };
    text.lines()
        .filter_map(|raw| serde_json::from_str::<Line>(raw.trim()).ok())
        .map(|line| answer_key(&line.source, &line.model, &line.question, &line.card))
        .collect()
}

// [SOT:judge:record] Writes every answer of the wrapped judge to a JSONL file.
pub struct RecordingJudge {
    inner: Arc<dyn Judge>,
    path: PathBuf,
}

impl RecordingJudge {
    pub fn new(inner: Arc<dyn Judge>, path: PathBuf) -> RecordingJudge {
        RecordingJudge { inner, path }
    }
}

impl Judge for RecordingJudge {
    fn tier(&self) -> Tier {
        self.inner.tier()
    }
    fn leaves_machine(&self) -> bool {
        self.inner.leaves_machine()
    }
    fn limits(&self) -> Limits {
        self.inner.limits()
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        let replies = self.inner.ask_batch(reqs);
        let (source, model) = self.inner.describe().unwrap_or_default();
        reqs.iter()
            .zip(replies)
            .map(|(req, reply)| {
                let reply = reply?;
                let mut keys = recorded_keys(&self.path);
                let card = card_hash(req.card);
                for (q, answer) in req.questions.iter().zip(&reply.answers) {
                    let question = question_hash(q);
                    if !keys.insert(answer_key(&source, &model, &question, &card)) {
                        continue;
                    }
                    let line = Line {
                        source: source.clone(),
                        model: model.clone(),
                        question,
                        card: card.clone(),
                        probabilities: answer.probabilities.clone(),
                        decoded: recorded(answer.decoded),
                        checkpoint: answer.checkpoint.clone(),
                    };
                    let text = serde_json::to_string(&line)
                        .map_err(|_| JudgeError::Unavailable("recording failed"))?;
                    append(&self.path, &text)
                        .map_err(|_| JudgeError::Unavailable("recording failed"))?;
                }
                Ok(reply)
            })
            .collect()
    }
    fn usable(&self) -> bool {
        self.inner.usable()
    }
    fn describe(&self) -> Option<(String, String)> {
        self.inner.describe()
    }
}

/// Answers from a recording alone and keeps the questions it could not answer.
#[derive(Debug)]
pub struct ReplayJudge {
    source: String,
    model: String,
    answers: HashMap<String, Answer>,
    misses: Mutex<Vec<String>>,
}

impl ReplayJudge {
    pub fn load(path: &Path, source: &str, model: &str) -> Result<ReplayJudge, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut answers = HashMap::new();
        for (index, raw) in text.lines().enumerate() {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let line: Line = serde_json::from_str(raw)
                .map_err(|e| format!("line {}: {e}", index + 1))?;
            if line.source != source || line.model != model {
                continue;
            }
            let decoded = decode(&line.decoded)
                .ok_or_else(|| format!("line {}: unknown kind {}", index + 1, line.decoded.kind))?;
            let key = answer_key(&line.source, &line.model, &line.question, &line.card);
            answers.entry(key).or_insert(Answer {
                probabilities: line.probabilities,
                decoded,
                checkpoint: line.checkpoint,
                cached: false,
            });
        }
        Ok(ReplayJudge {
            source: source.into(),
            model: model.into(),
            answers,
            misses: Mutex::new(Vec::new()),
        })
    }

    /// One `<question_hash>/<card_hash>` per miss, in order, without duplicates.
    pub fn misses(&self) -> Vec<String> {
        self.misses.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn note_misses(&self, missing: Vec<String>) {
        let mut misses = self.misses.lock().unwrap_or_else(|p| p.into_inner());
        for key in missing {
            if !misses.contains(&key) {
                misses.push(key);
            }
        }
    }

    /// The number of recorded answers.
    pub fn len(&self) -> usize {
        self.answers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.answers.is_empty()
    }

    /// The same judge, but a miss panics.
    pub fn strict(self) -> StrictReplay {
        StrictReplay { inner: self }
    }
}

impl Judge for ReplayJudge {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        false
    }
    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 800 }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|req| {
                let card = card_hash(req.card);
                let mut answers = Vec::with_capacity(req.questions.len());
                let mut missing = Vec::new();
                for q in req.questions {
                    let question = question_hash(q);
                    let key = answer_key(&self.source, &self.model, &question, &card);
                    match self.answers.get(&key) {
                        Some(answer) => answers.push(answer.clone()),
                        None => missing.push(format!("{question}/{card}")),
                    }
                }
                if !missing.is_empty() {
                    self.note_misses(missing);
                    return Err(JudgeError::Unavailable("no recording"));
                }
                Ok(JudgeReply {
                    answers,
                    usage: None,
                    provider: self.source.clone(),
                    model: self.model.clone(),
                    latency_ms: 0,
                })
            })
            .collect()
    }
    fn usable(&self) -> bool {
        true
    }
    fn describe(&self) -> Option<(String, String)> {
        Some((self.source.clone(), self.model.clone()))
    }
}

/// A replay whose `ask_batch` panics on a miss.
#[derive(Debug)]
pub struct StrictReplay {
    inner: ReplayJudge,
}

impl Judge for StrictReplay {
    fn tier(&self) -> Tier {
        self.inner.tier()
    }
    fn leaves_machine(&self) -> bool {
        self.inner.leaves_machine()
    }
    fn limits(&self) -> Limits {
        self.inner.limits()
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        for req in reqs {
            let card = card_hash(req.card);
            for q in req.questions {
                let question = question_hash(q);
                let key = answer_key(&self.inner.source, &self.inner.model, &question, &card);
                if !self.inner.answers.contains_key(&key) {
                    panic!("no recording for {question}/{card}");
                }
            }
        }
        self.inner.ask_batch(reqs)
    }
    fn usable(&self) -> bool {
        self.inner.usable()
    }
    fn describe(&self) -> Option<(String, String)> {
        self.inner.describe()
    }
}
