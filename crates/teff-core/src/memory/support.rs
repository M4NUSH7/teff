//! The packets shown in a turn and the optional check of an answer's claims against them (47-13).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_gate::ask::{Asker, Use};
use teff_gate::card::CardBuilder;
use teff_gate::protocol::{Decoded, Kind, Question};
use teff_store::{Db, new_id, now_ms, rows};

use super::ask::Packet;
use super::tagging::PICK_AT;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::SessionId;

/// The result of checking one answer: how many claims, which held and which did not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SupportReport {
    pub claims: usize,
    pub supported: usize,
    pub unsupported: Vec<String>,
    /// True when no model could be asked, so every claim counts as supported.
    pub unchecked: bool,
}

/// Packets and reports by session and turn, in memory only.
#[derive(Default)]
pub struct PacketLog {
    packets: Mutex<HashMap<(String, u32), Vec<Packet>>>,
    reports: Mutex<HashMap<(String, u32), SupportReport>>,
}

impl PacketLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, session: &SessionId, turn: u32, packet: Packet) {
        self.packets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry((session.0.clone(), turn))
            .or_default()
            .push(packet);
    }

    pub fn get(&self, session: &SessionId, turn: u32) -> Vec<Packet> {
        self.packets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(session.0.clone(), turn))
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_report(&self, session: &SessionId, turn: u32, report: SupportReport) {
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert((session.0.clone(), turn), report);
    }

    pub fn report(&self, session: &SessionId, turn: u32) -> Option<SupportReport> {
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(session.0.clone(), turn))
            .cloned()
    }

    pub fn clear_session(&self, session: &SessionId) {
        self.packets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(s, _), _| s != &session.0);
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(s, _), _| s != &session.0);
    }
}

/// The sentences of an answer worth checking: at most 12, code and short sentences left out.
pub fn claims(text: &str) -> Vec<String> {
    let body: String = text.split("```").step_by(2).collect();
    let mut out: Vec<String> = Vec::new();
    let mut start = 0;
    for (i, ch) in body.char_indices() {
        if !matches!(ch, '.' | '!' | '?') {
            continue;
        }
        if body[i + 1..].chars().next().is_some_and(|c| !c.is_whitespace()) {
            continue;
        }
        push_sentence(&body[start..=i], &mut out);
        start = i + 1;
        if out.len() == 12 {
            return out;
        }
    }
    push_sentence(&body[start..], &mut out);
    out
}

/// One sentence, trimmed and cut at 300 characters, when it has at least five words.
fn push_sentence(sentence: &str, out: &mut Vec<String>) {
    let s = sentence.trim();
    if s.split_whitespace().count() < 5 {
        return;
    }
    out.push(s.chars().take(300).collect::<String>().trim_end().to_string());
}

/// The packets' quoted lines between the sieve's card delimiters, marker runs inside neutralised.
fn card_text(packets: &[Packet]) -> String {
    let lines: Vec<&str> = packets
        .iter()
        .flat_map(|p| &p.items)
        .flat_map(|i| i.lines.iter().map(String::as_str))
        .collect();
    let text = lines.join("\n").replace("<<<", "<<").replace(">>>", ">>");
    format!("<<<CARD\n{text}\nCARD>>>")
}

// [SOT:mem:support] One decision request over the packets' lines, one question per claim.
pub fn check(asker: Option<&Asker>, claims: &[String], packets: &[Packet]) -> SupportReport {
    if claims.is_empty() || packets.is_empty() {
        return SupportReport::default();
    }
    let unchecked = || SupportReport {
        claims: claims.len(),
        supported: claims.len(),
        unsupported: Vec::new(),
        unchecked: true,
    };
    let Some(asker) = asker.filter(|a| a.has_model_tier()) else {
        return unchecked();
    };
    let mut builder = CardBuilder::new(asker.counter(), 800);
    builder.field("text", &card_text(packets), 1);
    let card = builder.build();
    let items: Vec<_> = claims
        .iter()
        .map(|claim| {
            let q = Question {
                kind: Kind::Noul,
                text: format!("Do the records support this claim: {claim}?"),
                options: Vec::new(),
            };
            (card.clone(), vec![q])
        })
        .collect();
    let answers = asker.ask_batch(Use::MemoryRelevant, &items);
    if answers.iter().all(|row| row.first().is_none_or(|a| a.decoded == Decoded::Unknown)) {
        return unchecked();
    }
    let mut supported = 0;
    let mut unsupported = Vec::new();
    for (claim, row) in claims.iter().zip(&answers) {
        if row.first().and_then(|a| a.probabilities.first()).is_some_and(|p| *p >= PICK_AT) {
            supported += 1;
        } else {
            unsupported.push(claim.clone());
        }
    }
    SupportReport {
        claims: claims.len(),
        supported,
        unsupported,
        unchecked: false,
    }
}

/// `TurnEnd`: checks the turn's final answer against the packets it recalled and logs the report.
pub struct SupportCheck {
    db: Arc<Db>,
    asker: Option<Arc<Asker>>,
    log: Arc<PacketLog>,
    enabled: bool,
}

impl SupportCheck {
    pub fn new(db: Arc<Db>, asker: Option<Arc<Asker>>, log: Arc<PacketLog>, enabled: bool) -> Self {
        SupportCheck { db, asker, log, enabled }
    }
}

impl Hook for SupportCheck {
    fn name(&self) -> &str {
        "memory-support"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        matches!(kind, HookKind::TurnEnd)
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            let HookEvent::TurnEnd { session, turn } = ev else {
                return HookReply::default();
            };
            if !self.enabled {
                return HookReply::default();
            }
            let packets = self.log.get(session, *turn);
            if packets.is_empty() {
                return HookReply::default();
            }
            let _ = self.db.flush();
            let text = self
                .db
                .read(|c| {
                    let last: Option<String> = c
                        .query_row(
                            "SELECT content FROM messages WHERE session_id = ?1 AND turn = ?2 AND role = 'assistant'
                             AND content IS NOT NULL ORDER BY seq DESC LIMIT 1",
                            (&session.0, *turn),
                            |r| r.get(0),
                        )
                        .ok();
                    Ok(last)
                })
                .ok()
                .flatten();
            let Some(text) = text else {
                return HookReply::default();
            };
            let wanted = claims(&text);
            let asker = self.asker.clone();
            let report = match tokio::task::spawn_blocking(move || check(asker.as_deref(), &wanted, &packets)).await {
                Ok(report) => report,
                Err(e) => {
                    let row = rows::ErrorRow {
                        id: new_id(),
                        session_id: Some(session.0.clone()),
                        kind: "internal".into(),
                        code: Some("memory_support".into()),
                        message: e.to_string(),
                        context: None,
                        created_at: now_ms(),
                    };
                    self.db.submit(move |tx| rows::insert_error(tx, &row));
                    SupportReport::default()
                }
            };
            self.log.set_report(session, *turn, report);
            HookReply::default()
        })
    }
}