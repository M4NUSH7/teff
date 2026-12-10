//! Eval tiers T0 and T1: whether a gold id resolves and is a candidate, and where a miss was lost.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::Value;
use teff_store::Db;

use super::Result;
use super::eval::{Category, CategoryScore, EvalSet, Report, Score, score_on_index, wilson};
use super::recall::RecallIndex;

/// How much of the pipeline a run exercises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    T0,
    T1,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::T0 => "t0",
            Tier::T1 => "t1",
        }
    }

    pub fn parse(word: &str) -> Option<Tier> {
        match word {
            "t0" => Some(Tier::T0),
            "t1" => Some(Tier::T1),
            _ => None,
        }
    }
}

/// The stage at which a gold id was lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LostAt {
    NotWritten,
    NotACandidate,
    Sieve,
    Passage,
    PacketCut,
    Answer,
}

impl LostAt {
    pub const ALL: [LostAt; 6] =
        [LostAt::NotWritten, LostAt::NotACandidate, LostAt::Sieve, LostAt::Passage, LostAt::PacketCut, LostAt::Answer];

    pub fn as_str(self) -> &'static str {
        match self {
            LostAt::NotWritten => "not written",
            LostAt::NotACandidate => "not a candidate",
            LostAt::Sieve => "sieve",
            LostAt::Passage => "passage",
            LostAt::PacketCut => "packet cut",
            LostAt::Answer => "answer",
        }
    }

    pub fn parse(word: &str) -> Option<LostAt> {
        LostAt::ALL.into_iter().find(|stage| stage.as_str() == word)
    }
}

/// One missed question and the stage that lost it.
#[derive(Clone, Debug, PartialEq)]
pub struct Miss {
    pub question: String,
    pub category: Category,
    pub lost_at: LostAt,
    pub unresolved: Vec<String>,
}

/// A scored tier run with its loss stages and the id of the store it ran on.
#[derive(Clone, Debug, PartialEq)]
pub struct TierReport {
    pub tier: Tier,
    pub store_id: String,
    pub report: Report,
    pub lost: Vec<Miss>,
    pub false_memory: Vec<String>,
    pub gold_total: u32,
    pub gold_resolved: u32,
}

impl TierReport {
    pub fn render(&self) -> String {
        let mut out = self.report.render();
        let _ = writeln!(out, "gold ids: {} of {} resolve", self.gold_resolved, self.gold_total);
        let _ = write!(out, "{:<12}", "lost at");
        for category in Category::ALL {
            let _ = write!(out, " {:>10}", category.as_str());
        }
        let _ = writeln!(out);
        for stage in LostAt::ALL {
            if !self.lost.iter().any(|m| m.lost_at == stage) {
                continue;
            }
            let _ = write!(out, "{:<12}", stage.as_str());
            for category in Category::ALL {
                let count = self.lost.iter().filter(|m| m.lost_at == stage && m.category == category).count();
                let _ = write!(out, " {count:>10}");
            }
            let _ = writeln!(out);
        }
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        for id in self.lost.iter().flat_map(|m| m.unresolved.iter()).take(20) {
            groups.entry(id.split(':').next().unwrap_or_default().to_string()).or_default().push(id.clone());
        }
        for (form, ids) in &groups {
            let _ = writeln!(out, "{form}: {}", ids.join(" "));
        }
        let _ = writeln!(out, "store {}", self.store_id);
        out
    }

    pub fn to_json(&self) -> Value {
        let lost: Vec<Value> = self
            .lost
            .iter()
            .map(|m| {
                serde_json::json!({
                    "question": m.question,
                    "category": m.category.as_str(),
                    "lost_at": m.lost_at.as_str(),
                    "unresolved": m.unresolved,
                })
            })
            .collect();
        serde_json::json!({
            "tier": self.tier.as_str(),
            "store_id": self.store_id,
            "overall": serde_json::to_value(&self.report.overall).unwrap_or_default(),
            "categories": serde_json::to_value(&self.report.categories).unwrap_or_default(),
            "misses": self.report.misses,
            "lost": lost,
            "false_memory": self.false_memory,
            "gold_total": self.gold_total,
            "gold_resolved": self.gold_resolved,
        })
    }
}

/// The first 16 hex characters of the SHA-256 of the sorted recall row ids.
pub fn store_id(db: &Db) -> Result<String> {
    db.flush()?;
    let ids = db.read(|c| {
        let mut stmt = c.prepare("SELECT id FROM recall_rows ORDER BY id")?;
        let ids = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<String>, _>>()?;
        Ok(ids)
    })?;
    let joined = ids.join("\n");
    Ok(crate::sha::sha256_hex(joined.as_bytes()).chars().take(16).collect())
}

/// `Ok` when both ids are equal, else a mismatch message naming both.
pub fn check_same_store(a: &str, b: &str) -> Result<(), String> {
    if a == b { Ok(()) } else { Err(format!("store mismatch: {a} vs {b}")) }
}

/// True when `recall_rows` has a row with exactly this id.
pub fn resolves(db: &Db, id: &str) -> Result<bool> {
    let id = id.to_string();
    db.flush()?;
    Ok(db.read(move |c| Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM recall_rows WHERE id = ?1)", [&id], |r| r.get::<_, bool>(0))?))?)
}

/// The gold ids of `q` that have no row, in gold order.
fn unresolved(db: &Db, gold: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for id in gold {
        if !resolves(db, id)? {
            out.push(id.clone());
        }
    }
    Ok(out)
}

// [SOT:mem:tiers] T0: does every gold id resolve to a row.
pub fn run_t0(set: &EvalSet, db: &Db) -> Result<TierReport> {
    let score = |hits: u32, n: u32| {
        let (lower, upper) = wilson(hits, n);
        let point = if n == 0 { 0.0 } else { f64::from(hits) / f64::from(n) };
        Score { hits, n, point, lower, upper }
    };
    let mut tally = BTreeMap::<Category, (u32, u32)>::new();
    let mut misses = Vec::new();
    let mut lost = Vec::new();
    let (mut gold_total, mut gold_resolved) = (0, 0);
    for q in &set.questions {
        if q.category == Category::Abstention {
            continue;
        }
        let unresolved = unresolved(db, &q.gold)?;
        gold_total += q.gold.len() as u32;
        gold_resolved += (q.gold.len() - unresolved.len()) as u32;
        let entry = tally.entry(q.category).or_default();
        entry.1 += 1;
        if unresolved.is_empty() {
            entry.0 += 1;
        } else {
            misses.push(q.id.clone());
            lost.push(Miss { question: q.id.clone(), category: q.category, lost_at: LostAt::NotWritten, unresolved });
        }
    }
    let categories: Vec<CategoryScore> = Category::ALL
        .iter()
        .map(|&category| {
            let (hits, n) = tally.get(&category).copied().unwrap_or_default();
            CategoryScore { category, score: score(hits, n) }
        })
        .collect();
    let (hits, n) = categories.iter().fold((0, 0), |(h, n), c| (h + c.score.hits, n + c.score.n));
    Ok(TierReport {
        tier: Tier::T0,
        store_id: store_id(db)?,
        report: Report { tier: 0, categories, overall: score(hits, n), misses },
        lost,
        false_memory: Vec::new(),
        gold_total,
        gold_resolved,
    })
}

/// T1: is a gold id among the candidates the index returns.
pub fn run_t1(set: &EvalSet, index: &RecallIndex, db: &Db) -> Result<TierReport> {
    let report = score_on_index(set, index)?;
    let mut lost = Vec::new();
    let mut false_memory = Vec::new();
    let (mut gold_total, mut gold_resolved) = (0, 0);
    for q in &set.questions {
        if q.category == Category::Abstention {
            if report.misses.contains(&q.id) {
                false_memory.push(q.id.clone());
            }
            continue;
        }
        let unresolved = unresolved(db, &q.gold)?;
        gold_total += q.gold.len() as u32;
        gold_resolved += (q.gold.len() - unresolved.len()) as u32;
        if report.misses.contains(&q.id) {
            let lost_at = if unresolved.is_empty() { LostAt::NotACandidate } else { LostAt::NotWritten };
            lost.push(Miss { question: q.id.clone(), category: q.category, lost_at, unresolved });
        }
    }
    Ok(TierReport { tier: Tier::T1, store_id: store_id(db)?, report, lost, false_memory, gold_total, gold_resolved })
}
