//! The packets shown in a turn and the optional check of an answer's claims against them (47-13).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_gate::ask::Asker;
use teff_store::Db;

use super::ask::Packet;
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
    #[allow(dead_code)] // stub: 47-13 reads the packets
    packets: Mutex<HashMap<(String, u32), Vec<Packet>>>,
    #[allow(dead_code)] // stub: 47-13 reads the reports
    reports: Mutex<HashMap<(String, u32), SupportReport>>,
}

impl PacketLog {
    pub fn new() -> Self {
        unimplemented!("47-13: PacketLog::new")
    }

    pub fn record(&self, session: &SessionId, turn: u32, packet: Packet) {
        let _ = (session, turn, packet);
        unimplemented!("47-13: PacketLog::record")
    }

    pub fn get(&self, session: &SessionId, turn: u32) -> Vec<Packet> {
        let _ = (session, turn);
        unimplemented!("47-13: PacketLog::get")
    }

    pub fn set_report(&self, session: &SessionId, turn: u32, report: SupportReport) {
        let _ = (session, turn, report);
        unimplemented!("47-13: PacketLog::set_report")
    }

    pub fn report(&self, session: &SessionId, turn: u32) -> Option<SupportReport> {
        let _ = (session, turn);
        unimplemented!("47-13: PacketLog::report")
    }

    pub fn clear_session(&self, session: &SessionId) {
        let _ = session;
        unimplemented!("47-13: PacketLog::clear_session")
    }
}

/// The sentences of an answer worth checking: at most 12, code and short sentences left out.
pub fn claims(text: &str) -> Vec<String> {
    let _ = text;
    unimplemented!("47-13: claims")
}

// [SOT:mem:support] One decision request over the packets' lines, one question per claim.
pub fn check(asker: Option<&Asker>, claims: &[String], packets: &[Packet]) -> SupportReport {
    let _ = (asker, claims, packets);
    unimplemented!("47-13: check")
}

/// `TurnEnd`: checks the turn's final answer against the packets it recalled and logs the report.
pub struct SupportCheck {
    #[allow(dead_code)] // stub: 47-13 reads the final text
    db: Arc<Db>,
    #[allow(dead_code)] // stub: 47-13 asks
    asker: Option<Arc<Asker>>,
    #[allow(dead_code)] // stub: 47-13 records
    log: Arc<PacketLog>,
    #[allow(dead_code)] // stub: 47-13 reads the switch
    enabled: bool,
}

impl SupportCheck {
    pub fn new(db: Arc<Db>, asker: Option<Arc<Asker>>, log: Arc<PacketLog>, enabled: bool) -> Self {
        SupportCheck { db, asker, log, enabled }
    }
}

impl Hook for SupportCheck {
    fn name(&self) -> &str {
        unimplemented!("47-13: SupportCheck::name")
    }

    fn wants(&self, kind: HookKind, tool: Option<&str>) -> bool {
        let _ = (kind, tool);
        unimplemented!("47-13: SupportCheck::wants")
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        let _ = ev;
        unimplemented!("47-13: SupportCheck::run")
    }
}
