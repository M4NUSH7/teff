//! Corpus C2: a seeded synthetic project store with planted facts of known ids.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use teff_store::Db;
use teff_store::rows;

use super::eval::Category;
use super::recall::RecallIndex;
use super::{MemoryStore, MemoryType, NewMemory};
use crate::config::RecallWeights;

/// The kind of planted event; each maps to one eval category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Who,
    When,
    Why,
    Where,
    Decision,
    Tried,
    Failed,
    Superseded,
    MultiHop,
}

impl EventKind {
    pub fn category(self) -> Category {
        match self {
            EventKind::Who => Category::Who,
            EventKind::When => Category::When,
            EventKind::Why => Category::Why,
            EventKind::Where => Category::Where,
            EventKind::Decision => Category::Decision,
            EventKind::Tried => Category::Tried,
            EventKind::Failed => Category::Failed,
            EventKind::Superseded => Category::Superseded,
            EventKind::MultiHop => Category::MultiHop,
        }
    }

    pub fn as_str(self) -> &'static str {
        self.category().as_str()
    }
}

/// One planted event and the ids that answer it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlantedEvent {
    pub index: usize,
    pub kind: EventKind,
    pub code: String,
    pub code2: Option<String>,
    pub gold: Vec<String>,
    pub module: String,
    pub person: String,
    pub date: String,
}

/// Every event the generator planted, in plan order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct C2Plan {
    pub events: Vec<PlantedEvent>,
}

/// A generated store and the plan that built it.
#[derive(Clone)]
pub struct C2Store {
    pub db: Arc<Db>,
    pub dir: PathBuf,
    pub seed: u64,
    pub size: usize,
    pub plan: C2Plan,
}

/// The sixteen syllables a code word is built from.
const SYLLABLES: [&str; 16] =
    ["kel", "vor", "mun", "tis", "qua", "zep", "rho", "lub", "nex", "fyr", "dov", "sym", "jax", "wub", "ypo", "cru"];

/// The twelve module names a planted text may carry.
const MODULES: [&str; 12] =
    ["core", "gate", "store", "index", "sync", "parse", "render", "queue", "auth", "trace", "cli", "serve"];

/// The twelve person names a planted text may carry.
const PERSONS: [&str; 12] = ["ana", "bo", "cy", "dee", "eli", "fay", "gus", "hana", "iris", "jun", "kai", "lena"];

/// The ordinary words noise rows are drawn from; no code, module or person word.
const NOISE_WORDS: [&str; 64] = [
    "build", "cache", "call", "chart", "check", "clean", "column", "commit", "config", "count", "data", "debug",
    "deploy", "derive", "detail", "draft", "drain", "entry", "event", "field", "file", "flag", "folder", "frame",
    "group", "guard", "handle", "input", "issue", "label", "layer", "level", "limit", "line", "list", "load",
    "lock", "log", "loop", "map", "merge", "name", "node", "note", "order", "output", "page", "path", "plan",
    "point", "print", "query", "rate", "read", "record", "report", "result", "retry", "row", "rule", "scope",
    "slice", "split", "stream",
];

/// Events per kind, in plan order.
const COUNTS: [(EventKind, usize); 9] = [
    (EventKind::Who, 80),
    (EventKind::When, 80),
    (EventKind::Why, 100),
    (EventKind::Where, 80),
    (EventKind::Decision, 100),
    (EventKind::Tried, 80),
    (EventKind::Failed, 100),
    (EventKind::Superseded, 60),
    (EventKind::MultiHop, 60),
];

/// The rows the planted events write, one recall row each.
const PLANTED_ROWS: usize = planted_rows();

/// Superseded and multi-hop events write two rows each, every other kind one.
const fn planted_rows() -> usize {
    let (mut at, mut rows) = (0, 0);
    while at < COUNTS.len() {
        let (kind, count) = COUNTS[at];
        rows += match kind {
            EventKind::Superseded | EventKind::MultiHop => 2 * count,
            _ => count,
        };
        at += 1;
    }
    rows
}
/// Turns per generated session.
const TURNS_PER_SESSION: usize = 50;
/// The timestamp of the first row; each later row is one minute after it.
const BASE_MS: i64 = 1_767_225_600_000;
const STEP_MS: i64 = 60_000;

/// The seed's low digits move its code words off another seed's counter.
fn code_digits(seed: u64, n: usize) -> u64 {
    (n as u64).wrapping_add(seed % 1000) % 1000
}

// [SOT:mem:c2] Builds the same store for the same seed and size, padded to `size` rows.
pub fn generate_c2(dir: &Path, seed: u64, size: usize) -> Result<C2Store, String> {
    if size < 1000 {
        return Err("C2 needs at least 1000 rows".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let db = Arc::new(Db::open(&teff_store::memory_db(&dir)).map_err(|e| e.to_string())?);
    let (plan, specs) = build(seed, size);
    write_specs(&db, &specs)?;
    RecallIndex::new(db.clone(), RecallWeights::default())
        .reindex(true)
        .map_err(|e| e.to_string())?;
    let count: i64 = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM recall_rows", [], |r| r.get(0))?))
        .map_err(|e| e.to_string())?;
    if count as usize != size {
        return Err(format!("C2 asked for {size} recall rows and the store holds {count}"));
    }
    Ok(C2Store { db, dir: dir.to_path_buf(), seed, size, plan })
}

/// The unique code word of the n-th planted event.
pub fn codeword(seed: u64, n: usize) -> String {
    let mut rng = SplitMix64::new(seed ^ (n as u64).wrapping_mul(GOLDEN));
    let (a, b) = (rng.next_u64(), rng.next_u64());
    let syllable = |v: u64, shift: u32| SYLLABLES[((v >> shift) & 0xF) as usize];
    format!(
        "{}{}{}{:03}",
        syllable(a, 0),
        syllable(a, 8),
        syllable(b, 0),
        code_digits(seed, n)
    )
}

/// One row the generator writes; each spec is exactly one recall row.
enum Spec {
    Turn {
        session: String,
        turn: i64,
        status: &'static str,
        summary: String,
        at: i64,
    },
    Decision {
        id: String,
        session: String,
        turn: i64,
        input: String,
        understanding: String,
        at: i64,
    },
    Memory {
        id: String,
        content: String,
        supersedes: Option<String>,
        at: i64,
    },
}

/// The session and turn a row index lands on.
fn slot(row: usize) -> (String, i64) {
    (format!("c2s{:04}", row / TURNS_PER_SESSION + 1), (row % TURNS_PER_SESSION + 1) as i64)
}

/// The row's timestamp: the first row, then one minute each.
fn stamp(row: usize) -> i64 {
    BASE_MS + row as i64 * STEP_MS
}

/// A `2026-MM-DD` date that advances one day per event index.
fn date_for(index: usize) -> String {
    const DAYS: [usize; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut day = index % 365 + 1;
    let mut month = 1;
    for length in DAYS {
        if day > length {
            day -= length;
            month += 1;
        } else {
            break;
        }
    }
    format!("2026-{month:02}-{day:02}")
}

/// The plan of events and the rows that plant it, padded with noise to `size` rows.
fn build(seed: u64, size: usize) -> (C2Plan, Vec<Spec>) {
    let mut events = Vec::with_capacity(740);
    let mut specs: Vec<Spec> = Vec::with_capacity(size);
    let mut row = 0usize;
    let mut memories = 0usize;
    let mut decisions = 0usize;
    let mut code = 0usize;
    for (kind, count) in COUNTS {
        for _ in 0..count {
            let index = events.len();
            let module = MODULES[index % MODULES.len()];
            let person = PERSONS[index % PERSONS.len()];
            let date = date_for(index);
            let c = codeword(seed, code);
            code += 1;
            let mut code2 = None;
            let mut gold = Vec::new();
            match kind {
                EventKind::Who => {
                    let (session, turn) = slot(row);
                    gold.push(format!("turn:{session}:{turn}"));
                    specs.push(Spec::Turn {
                        session,
                        turn,
                        status: "SUCCESS",
                        summary: format!("{person} fixed the {c} guard in {module}"),
                        at: stamp(row),
                    });
                    row += 1;
                }
                EventKind::When => {
                    memories += 1;
                    let id = format!("c2m{memories:06}");
                    gold.push(format!("mem:{id}"));
                    specs.push(Spec::Memory {
                        id,
                        content: format!("On {date} the {c} migration ran in {module}"),
                        supersedes: None,
                        at: stamp(row),
                    });
                    row += 1;
                }
                EventKind::Why => {
                    decisions += 1;
                    let id = format!("c2d{decisions:06}");
                    gold.push(format!("dec:{id}"));
                    let (session, turn) = slot(row);
                    specs.push(Spec::Decision {
                        id,
                        session,
                        turn,
                        input: format!("Why does {module} use {c}?"),
                        understanding: format!("chose {c} over the plain loop because writes must stay ordered"),
                        at: stamp(row),
                    });
                    row += 1;
                }
                EventKind::Where => {
                    memories += 1;
                    let id = format!("c2m{memories:06}");
                    gold.push(format!("mem:{id}"));
                    specs.push(Spec::Memory {
                        id,
                        content: format!("{c} lives in crates/{module}/src/{c}.rs"),
                        supersedes: None,
                        at: stamp(row),
                    });
                    row += 1;
                }
                EventKind::Decision => {
                    decisions += 1;
                    let id = format!("c2d{decisions:06}");
                    gold.push(format!("dec:{id}"));
                    let (session, turn) = slot(row);
                    specs.push(Spec::Decision {
                        id,
                        session,
                        turn,
                        input: format!("Decide how {module} stores {c}"),
                        understanding: format!("decided {c} stores records in one table"),
                        at: stamp(row),
                    });
                    row += 1;
                }
                EventKind::Tried => {
                    let (session, turn) = slot(row);
                    gold.push(format!("turn:{session}:{turn}"));
                    specs.push(Spec::Turn {
                        session,
                        turn,
                        status: "PARTIAL",
                        summary: format!("tried {c} caching in {module}, dropped it: too slow"),
                        at: stamp(row),
                    });
                    row += 1;
                }
                EventKind::Failed => {
                    let (session, turn) = slot(row);
                    gold.push(format!("turn:{session}:{turn}"));
                    specs.push(Spec::Turn {
                        session,
                        turn,
                        status: "FAILURE",
                        summary: format!("{c} test failed in {module}: timeout after 30s"),
                        at: stamp(row),
                    });
                    row += 1;
                }
                EventKind::Superseded => {
                    memories += 1;
                    let older = format!("c2m{memories:06}");
                    specs.push(Spec::Memory {
                        id: older.clone(),
                        content: format!("{module} used {c} for retries"),
                        supersedes: None,
                        at: stamp(row),
                    });
                    row += 1;
                    memories += 1;
                    let newer = format!("c2m{memories:06}");
                    gold.push(format!("mem:{newer}"));
                    specs.push(Spec::Memory {
                        id: newer,
                        content: format!("{module} now retries without {c}"),
                        supersedes: Some(older),
                        at: stamp(row),
                    });
                    row += 1;
                }
                EventKind::MultiHop => {
                    let second = codeword(seed, code);
                    code += 1;
                    memories += 1;
                    let memory = format!("c2m{memories:06}");
                    gold.push(format!("mem:{memory}"));
                    specs.push(Spec::Memory {
                        id: memory,
                        content: format!("{module} {c} feeds {second}"),
                        supersedes: None,
                        at: stamp(row),
                    });
                    row += 1;
                    decisions += 1;
                    let decision = format!("c2d{decisions:06}");
                    gold.push(format!("dec:{decision}"));
                    let (session, turn) = slot(row);
                    specs.push(Spec::Decision {
                        id: decision,
                        session,
                        turn,
                        input: format!("Decide how {module} routes {second}"),
                        understanding: format!("decided {second} owns the queue"),
                        at: stamp(row),
                    });
                    row += 1;
                    code2 = Some(second);
                }
            }
            events.push(PlantedEvent {
                index,
                kind,
                code: c,
                code2,
                gold,
                module: module.to_string(),
                person: person.to_string(),
                date,
            });
        }
    }
    let mut rng = SplitMix64::new(seed ^ 0x5EED_C2C2_C2C2_C2C2);
    while specs.len() < size {
        let mut words = Vec::with_capacity(8);
        for _ in 0..8 {
            let pick = rng.next_u64() % NOISE_WORDS.len() as u64;
            words.push(NOISE_WORDS[pick as usize]);
        }
        memories += 1;
        specs.push(Spec::Memory {
            id: format!("c2m{memories:06}"),
            content: words.join(" "),
            supersedes: None,
            at: stamp(row),
        });
        row += 1;
    }
    (C2Plan { events }, specs)
}

/// Writes the sessions, then every row spec, into the store.
fn write_specs(db: &Arc<Db>, specs: &[Spec]) -> Result<(), String> {
    let memories = MemoryStore::new(db.clone());
    let sessions = PLANTED_ROWS.div_ceil(TURNS_PER_SESSION);
    for n in 0..sessions {
        let first = n * TURNS_PER_SESSION;
        let session = rows::Session {
            id: format!("c2s{:04}", n + 1),
            parent_id: None,
            role: "orchestrator".into(),
            agent_name: None,
            provider: None,
            model: None,
            title: None,
            mode: "manual".into(),
            output_style: "efficient".into(),
            created_at: stamp(first),
            updated_at: stamp(first),
            ended_at: None,
            handoff_from: None,
            handoff_doc: None,
        };
        db.write(move |tx| rows::insert_session(tx, &session)).map_err(|e| e.to_string())?;
    }
    for spec in specs {
        match spec {
            Spec::Turn { session, turn, status, summary, at } => {
                let (session, turn, status, summary, at) = (session.clone(), *turn, *status, summary.clone(), *at);
                db.write(move |tx| {
                    tx.execute(
                        "INSERT OR REPLACE INTO turn_summaries
                           (session_id, turn, status, summary, sot_tags, model, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        (session, turn, status, summary, "[]", Option::<String>::None, at),
                    )?;
                    Ok(())
                })
                .map_err(|e| e.to_string())?;
            }
            Spec::Decision { id, session, turn, input, understanding, at } => {
                let decision = rows::Decision {
                    id: id.clone(),
                    session_id: session.clone(),
                    turn: *turn,
                    input: input.clone(),
                    understanding: Some(understanding.clone()),
                    created_at: *at,
                    updated_at: *at,
                };
                db.write(move |tx| rows::insert_decision(tx, &decision))
                    .map_err(|e| e.to_string())?;
            }
            Spec::Memory { id, content, supersedes, at } => {
                let mut new = NewMemory::new(content, MemoryType::Fact).by(super::ledger::Writer::Tool);
                new.id = Some(id.clone());
                new.created_at = Some(*at);
                new.supersedes = supersedes.clone();
                memories.insert(&new).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;

/// The splitmix64 stream the generator draws from.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        SplitMix64 { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(GOLDEN);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}
