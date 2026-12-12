//! The ask pipeline: route, lookup or candidates, sieve, passage check, packet (47-10).

use std::path::PathBuf;
use std::sync::Arc;

use teff_gate::ask::Asker;
use teff_store::Db;

use super::ask::{AskAnswer, AskPipeline, AskRequest, Coverage, PacketItem, Trace};
use super::cards::{MemCard, all_cards, count_cards, load_cards};
use super::packet::build;
use super::passage::{passage_check, quote_lines};
use super::recall::RecallIndex;
use super::route::{AskKind, Routed, route};
use super::sieve::{SieveCfg, asks_to_be_sure, exhaustive_wanted, sieve};
use super::verify::Verifier;
use super::{Memory, MemoryStore, candidates, lookup, short_id};
use crate::sot::SotState;

/// The most lines quoted from one record.
const QUOTED_LINES: usize = 3;

/// The records a `latest` question returns.
const LATEST: usize = 1;

/// One recall row with the memory it was built from, when it is one.
struct Record {
    id: String,
    at: i64,
    kind: String,
    line: String,
    body: String,
    memory: Option<Memory>,
}

impl Record {
    /// The text lines are quoted from: the memory and why it holds, else the row body, else its line.
    fn text(&self) -> String {
        match &self.memory {
            Some(m) => format!("{}\n{}", m.content, m.why.as_deref().unwrap_or_default()),
            None if self.body.trim().is_empty() => self.line.clone(),
            None => self.body.clone(),
        }
    }
}

// [SOT:mem:pipeline] The default ask pipeline over one project's records.
pub struct DefaultPipeline {
    pub db: Arc<Db>,
    pub root: PathBuf,
    pub index: Arc<RecallIndex>,
    pub sot: Arc<SotState>,
    pub asker: Option<Arc<Asker>>,
    pub verifier: Arc<Verifier>,
    pub sieve: SieveCfg,
    /// A store of at most this many cards is sieved whole.
    pub exhaustive_max_cards: usize,
}

impl DefaultPipeline {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<Db>,
        root: PathBuf,
        index: Arc<RecallIndex>,
        sot: Arc<SotState>,
        asker: Option<Arc<Asker>>,
        verifier: Arc<Verifier>,
        sieve: SieveCfg,
        exhaustive_max_cards: usize,
    ) -> Self {
        DefaultPipeline { db, root, index, sot, asker, verifier, sieve, exhaustive_max_cards }
    }

    /// `ask`, and the ids each stage left.
    pub fn ask_traced(&self, req: &AskRequest, budget_tokens: usize) -> Result<(AskAnswer, Trace), String> {
        self.run(req, budget_tokens).map_err(|e| e.to_string())
    }

    fn run(&self, req: &AskRequest, budget_tokens: usize) -> super::Result<(AskAnswer, Trace)> {
        let routed = route(self.asker.as_deref(), &self.sot.snapshot(), req);
        if !routed.in_scope {
            return Ok((answer(Vec::new(), Coverage::default(), budget_tokens, false), Trace::default()));
        }
        if matches!(routed.kind, AskKind::Latest | AskKind::Timeline) && routed.scope.is_resolved() {
            return self.looked_up(&routed, budget_tokens);
        }
        self.sieved(req, &routed, budget_tokens)
    }

    /// A `latest` or `timeline` answer: the typed lookup alone, each record quoted by its card line.
    fn looked_up(&self, routed: &Routed, budget_tokens: usize) -> super::Result<(AskAnswer, Trace)> {
        self.db.flush()?;
        let cards: Vec<MemCard> = if routed.kind == AskKind::Latest {
            lookup::latest(&self.db, &routed.scope, LATEST)?
        } else {
            lookup::timeline(&self.db, &routed.scope)?.groups.into_iter().flatten().collect()
        };
        let ids: Vec<String> = cards.into_iter().map(|c| c.id).collect();
        let mut records = self.records(&ids)?;
        records.sort_by_key(|r| std::cmp::Reverse(r.at));
        let items: Vec<PacketItem> =
            records.iter().map(|r| self.item(r, vec![r.line.replace(['\r', '\n'], " ")])).collect();
        let coverage = Coverage { searched: ids.len(), candidates: 0, passed: items.len() };
        let answer = answer(items, coverage, budget_tokens, false);
        let trace = Trace {
            searched: ids.clone(),
            candidates: Vec::new(),
            sieved: ids.clone(),
            kept: ids,
            in_packet: ids_of(&answer),
        };
        Ok((answer, trace))
    }

    /// Candidates (or the whole store), the sieve, then the passage check over the quoted lines.
    fn sieved(&self, req: &AskRequest, routed: &Routed, budget_tokens: usize) -> super::Result<(AskAnswer, Trace)> {
        let question = req.question.as_str();
        let asker = self.asker.as_deref();
        let found = candidates::gather(&self.index, &self.db, routed, question)?;
        let requested = req.exhaustive || asks_to_be_sure(question);
        let exhaustive =
            exhaustive_wanted(requested, found.ids.len(), count_cards(&self.db)?, self.exhaustive_max_cards);
        let cards = if exhaustive { all_cards(&self.db)? } else { load_cards(&self.db, &found.ids)? };
        let passed = sieve(asker, question, &routed.scope.tags, &cards, &self.sieve).passed;

        let mut records = self.records(&passed)?;
        records.retain(|r| routed.scope.since.is_none_or(|since| r.at >= since));
        records.sort_by_key(|r| std::cmp::Reverse(r.at));
        let rows: Vec<(String, Vec<String>)> =
            records.iter().map(|r| (r.id.clone(), quote_lines(&r.text(), question, QUOTED_LINES))).collect();
        let flags = passage_check(asker, question, &rows, self.sieve.pass_at);

        let mut items: Vec<PacketItem> = Vec::new();
        let mut kept: Vec<String> = Vec::new();
        for ((record, (id, lines)), keep) in records.iter().zip(rows).zip(flags) {
            if keep {
                items.push(self.item(record, lines));
                kept.push(id);
            }
        }
        let coverage = Coverage { searched: cards.len(), candidates: found.ids.len(), passed: items.len() };
        let answer = answer(items, coverage, budget_tokens, exhaustive);
        let trace = Trace {
            searched: cards.into_iter().map(|c| c.id).collect(),
            candidates: found.ids,
            sieved: passed,
            kept,
            in_packet: ids_of(&answer),
        };
        Ok((answer, trace))
    }

    /// The recall rows of the ids that exist, in the order of `ids`.
    fn records(&self, ids: &[String]) -> super::Result<Vec<Record>> {
        self.db.flush()?;
        let mut records = self.db.read(|c| {
            let mut stmt = c.prepare("SELECT at, kind, line, body FROM recall_rows WHERE id = ?1")?;
            let mut out: Vec<Record> = Vec::new();
            for id in ids {
                let mut rows = stmt.query([id.as_str()])?;
                while let Some(r) = rows.next()? {
                    out.push(Record {
                        id: id.clone(),
                        at: r.get(0)?,
                        kind: r.get(1)?,
                        line: r.get(2)?,
                        body: r.get(3)?,
                        memory: None,
                    });
                }
            }
            Ok(out)
        })?;
        let store = MemoryStore::new(self.db.clone());
        for record in &mut records {
            if let Some(key) = record.id.strip_prefix("mem:") {
                record.memory = store.get(key)?;
            }
        }
        Ok(records)
    }

    /// One packet item: the record's date and kind, its citation state and commit, and `lines`.
    fn item(&self, record: &Record, lines: Vec<String>) -> PacketItem {
        let cite = record.memory.as_ref().map_or("current", |m| self.verifier.cite_state_of(m).as_str());
        let commit: Option<String> = match &record.memory {
            Some(m) => m.sources.iter().find_map(|s| s.strip_prefix("commit:")).map(|sha| sha.chars().take(8).collect()),
            None => record.id.strip_prefix("commit:").map(|sha| short_id(sha).to_string()),
        };
        let date = chrono::DateTime::from_timestamp_millis(record.at)
            .map(|date| date.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        PacketItem { id: record.id.clone(), date, kind: record.kind.clone(), cite: cite.to_string(), commit, lines }
    }
}

fn answer(items: Vec<PacketItem>, coverage: Coverage, budget_tokens: usize, exhaustive: bool) -> AskAnswer {
    let packet = build(items, coverage);
    let text = packet.render_marked(budget_tokens, exhaustive);
    AskAnswer { packet, text }
}

fn ids_of(answer: &AskAnswer) -> Vec<String> {
    answer.packet.items.iter().map(|i| i.id.clone()).collect()
}

impl AskPipeline for DefaultPipeline {
    fn ask(&self, req: &AskRequest, budget_tokens: usize) -> Result<AskAnswer, String> {
        self.ask_traced(req, budget_tokens).map(|(answer, _)| answer)
    }
}
