//! Why a commit was made: candidates from the project's records, and a decision model that picks among them.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::Decoded;
use teff_gate::templates::{self, TemplateId, Vars};
use teff_store::Db;

use crate::config::ReasonsConfig;
use crate::links::{self, Link, Origin, Rec, Relation, header};
use crate::memory::ids::mem_display;

// A commit the decision model stays unsure about is asked at most this many times.
const UNSURE_LIMIT: u32 = 3;

/// A recorded memory that may explain one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    /// The one line shown to the model and to the user.
    pub header: String,
    pub symbols: Vec<String>,
    pub paths: Vec<String>,
    pub keywords: Vec<String>,
    pub at: i64,
}

/// What asking about one commit did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub links: usize,
    /// Answers naming something that was not a candidate.
    pub dropped: usize,
    pub tokens: u64,
}

/// What one pass over the commits without a reason did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// Commits that got their subject as the reason, with nothing sent.
    pub recorded: usize,
    pub asked: usize,
    pub dropped: usize,
    pub tokens: u64,
}

struct CommitRow {
    sha: String,
    at: i64,
    subject: String,
}

struct CommitFacts {
    subject: String,
    paths: Vec<String>,
    symbols: Vec<String>,
}

struct MemoryRow {
    id: String,
    content: String,
    at: i64,
    symbols: String,
    sources: String,
    stale: bool,
}

struct PromptRow {
    id: String,
    input: String,
    understanding: Option<String>,
    at: i64,
}

struct TurnRow {
    session: String,
    turn: i64,
    summary: String,
    at: i64,
}

struct FactPaths {
    session: String,
    turn: i64,
    paths: String,
}

struct Scored {
    cand: Candidate,
    sym: usize,
    path: usize,
    kw: usize,
}

fn json_list(text: &str) -> Vec<String> {
    serde_json::from_str(text).unwrap_or_default()
}

fn keywords_of(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect()
}

fn source_path(text: &str) -> Option<String> {
    let base = match text.rsplit_once(':') {
        Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => text,
    };
    (base.contains('/') || base.contains('\\')).then(|| base.replace('\\', "/"))
}

fn strings(conn: &Connection, sql: &str, arg: &str) -> teff_store::Result<Vec<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([arg], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn commit_facts(code: &Db, sha: &str) -> teff_store::Result<CommitFacts> {
    let sha = sha.to_string();
    code.read(move |c| {
        let subject: Option<String> = c
            .query_row("SELECT subject FROM h_commits WHERE sha = ?1", [&sha], |r| r.get(0))
            .optional()?;
        Ok(CommitFacts {
            subject: subject.unwrap_or_default(),
            paths: strings(c, "SELECT path FROM h_files WHERE sha = ?1 ORDER BY path", &sha)?,
            symbols: strings(c, "SELECT DISTINCT qualified FROM h_symbols WHERE sha = ?1 ORDER BY qualified", &sha)?,
        })
    })
}

// [SOT:history:reason-candidates] At most six records that may explain `commit`, found without a model.
pub fn candidates(memory: &Db, code: &Db, commit: &str) -> teff_store::Result<Vec<Candidate>> {
    let commit_id = commit.to_string();
    let facts = code.read(move |c| {
        let subject: Option<String> = c
            .query_row("SELECT subject FROM h_commits WHERE sha = ?1", [&commit_id], |r| r.get(0))
            .optional()?;
        Ok(CommitFacts {
            subject: subject.unwrap_or_default(),
            paths: strings(c, "SELECT path FROM h_files WHERE sha = ?1 ORDER BY path", &commit_id)?,
            symbols: strings(c, "SELECT DISTINCT qualified FROM h_symbols WHERE sha = ?1 ORDER BY qualified", &commit_id)?,
        })
    })?;
    let commit_syms: HashSet<String> = facts.symbols.into_iter().collect();
    let commit_paths: HashSet<String> = facts.paths.into_iter().map(|p| p.replace('\\', "/")).collect();
    let commit_kw = keywords_of(&facts.subject);

    let memories: Vec<MemoryRow> = memory.read(|c| {
        let mut stmt = c.prepare(
            "SELECT id, content, created_at, symbols, sources, stale_since FROM memories WHERE deleted_at IS NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(MemoryRow {
                id: r.get(0)?,
                content: r.get(1)?,
                at: r.get(2)?,
                symbols: r.get(3)?,
                sources: r.get(4)?,
                stale: r.get::<_, Option<i64>>(5)?.is_some(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let prompts: Vec<PromptRow> = memory.read(|c| {
        let mut stmt = c.prepare("SELECT id, input, understanding, created_at FROM prompts")?;
        let rows = stmt.query_map([], |r| {
            Ok(PromptRow { id: r.get(0)?, input: r.get(1)?, understanding: r.get(2)?, at: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let turns: Vec<TurnRow> = memory.read(|c| {
        let mut stmt = c.prepare("SELECT session_id, turn, summary, created_at FROM turn_summaries")?;
        let rows = stmt.query_map([], |r| {
            Ok(TurnRow { session: r.get(0)?, turn: r.get(1)?, summary: r.get(2)?, at: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let facts: Vec<FactPaths> = memory.read(|c| {
        let mut stmt = c.prepare("SELECT session_id, turn, paths FROM turn_facts WHERE paths <> '[]'")?;
        let rows = stmt.query_map([], |r| {
            Ok(FactPaths { session: r.get(0)?, turn: r.get(1)?, paths: r.get(2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let cited: HashMap<String, (String, String, String)> = memory.read(|c| {
        let mut stmt = c.prepare("SELECT symbol_id, file, name, qualified FROM cited_symbols")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (id, file, name, qualified) = row?;
            map.insert(id, (file, name, qualified));
        }
        Ok(map)
    })?;
    let mut turn_paths: HashMap<(String, i64), Vec<String>> = HashMap::new();
    for f in facts {
        let paths = json_list(&f.paths);
        turn_paths.entry((f.session, f.turn)).or_default().extend(paths);
    }

    let mut scored: Vec<Scored> = Vec::new();
    let mut consider = |mut cand: Candidate| {
        cand.symbols.sort();
        cand.symbols.dedup();
        cand.paths.sort();
        cand.paths.dedup();
        cand.keywords.sort();
        cand.keywords.dedup();
        let sym = cand.symbols.iter().filter(|s| commit_syms.contains(*s)).count();
        let path = cand.paths.iter().filter(|p| commit_paths.contains(*p)).count();
        let kw = cand.keywords.iter().filter(|k| commit_kw.contains(*k)).count();
        if sym > 0 || path > 0 || kw >= 3 {
            scored.push(Scored { cand, sym, path, kw });
        }
    };

    for m in memories {
        let id = mem_display(&m.id, m.at);
        let raw_syms = json_list(&m.symbols);
        let mut symbols = raw_syms.clone();
        let mut paths = Vec::new();
        for raw in &raw_syms {
            if let Some((file, name, qualified)) = cited.get(raw) {
                symbols.push(name.clone());
                symbols.push(qualified.clone());
                paths.extend((!file.is_empty()).then(|| file.replace('\\', "/")));
            }
        }
        for source in json_list(&m.sources) {
            if let Some(path) = source_path(&source) {
                paths.push(path);
            }
        }
        consider(Candidate {
            header: header(&Rec {
                id: id.clone(),
                kind: "memory".into(),
                at: Some(m.at),
                summary: m.content.clone(),
                links: Vec::new(),
                stale: m.stale,
            }),
            id,
            symbols,
            paths,
            keywords: keywords_of(&m.content).into_iter().collect(),
            at: m.at,
        });
    }
    for p in prompts {
        let summary = p
            .understanding
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| p.input.clone(), str::to_string);
        let id = format!("dec:{}", p.id);
        let mut text = p.input;
        if let Some(u) = &p.understanding {
            text.push(' ');
            text.push_str(u);
        }
        consider(Candidate {
            header: header(&Rec {
                id: id.clone(),
                kind: "decision".into(),
                at: Some(p.at),
                summary,
                links: Vec::new(),
                stale: false,
            }),
            id,
            symbols: Vec::new(),
            paths: Vec::new(),
            keywords: keywords_of(&text).into_iter().collect(),
            at: p.at,
        });
    }
    for t in turns {
        let id = format!("turn:{}:{}", t.session, t.turn);
        let paths = turn_paths.get(&(t.session, t.turn)).cloned().unwrap_or_default();
        consider(Candidate {
            header: header(&Rec {
                id: id.clone(),
                kind: "turn".into(),
                at: Some(t.at),
                summary: t.summary.clone(),
                links: Vec::new(),
                stale: false,
            }),
            id,
            symbols: Vec::new(),
            paths,
            keywords: keywords_of(&t.summary).into_iter().collect(),
            at: t.at,
        });
    }

    scored.sort_by(|a, b| {
        b.sym
            .cmp(&a.sym)
            .then(b.path.cmp(&a.path))
            .then(b.kw.cmp(&a.kw))
            .then(b.cand.at.cmp(&a.cand.at))
            .then(a.cand.id.cmp(&b.cand.id))
    });
    Ok(scored.into_iter().take(6).map(|s| s.cand).collect())
}

fn reason_line(subject: &str, ids: &[String]) -> String {
    if ids.is_empty() {
        return subject.chars().take(200).collect();
    }
    let suffix = format!(" ({})", ids.join(", "));
    let room = 200usize.saturating_sub(suffix.chars().count());
    let head: String = subject.chars().take(room).collect();
    format!("{head}{suffix}").chars().take(200).collect()
}

fn store_recorded(memory: &Db, sha: &str, subject: &str) -> teff_store::Result<()> {
    let sha = sha.to_string();
    let reason = reason_line(subject, &[]);
    let at = teff_store::now_ms();
    memory.write(move |tx| {
        tx.execute(
            "INSERT INTO reasons (commit_sha, reason, cites, origin, created_at) VALUES (?1, ?2, '[]', 'recorded', ?3)
             ON CONFLICT(commit_sha) DO UPDATE SET reason = excluded.reason, cites = excluded.cites,
               origin = excluded.origin, created_at = excluded.created_at
             WHERE reasons.origin <> 'recorded'",
            rusqlite::params![sha, reason, at],
        )?;
        Ok(())
    })
}

// [SOT:history:reason-ask] Asks which candidates explain `commit` and keeps the answers as inferred links.
pub fn ask(
    memory: &Db,
    code: &Db,
    asker: &Asker,
    commit: &str,
    candidates: &[Candidate],
) -> teff_store::Result<Asked> {
    ask_between(memory, code, asker, commit, candidates, 0.5).map(|(asked, _, _)| asked)
}

fn ask_between(
    memory: &Db,
    code: &Db,
    asker: &Asker,
    commit: &str,
    candidates: &[Candidate],
    yes_above: f64,
) -> teff_store::Result<(Asked, bool, bool)> {
    let facts = commit_facts(code, commit)?;
    let counter = asker.counter();
    let mut vars = Vars::new(counter.clone()).set("subject", facts.subject.clone());
    vars = vars.list("paths", facts.paths.iter().take(8).cloned());
    vars = vars.list("symbols", facts.symbols.iter().take(8).cloned());
    for cand in candidates {
        let header = cand.header.as_str();
        vars = vars.item("candidates", &[("header", header)]);
    }
    let rendered = templates::render(TemplateId::ChangeReason, &vars);
    let tokens = (counter)(&rendered.card.text)
        + rendered.questions.iter().map(|q| (counter)(&q.text)).sum::<usize>();
    let answers = asker.ask(Use::MemoryRelevant, &rendered.card, &rendered.questions);
    let mut cited: Vec<String> = Vec::new();
    let mut dropped = 0usize;
    let mut model = String::new();
    // False once a candidate has no answer: a failed or offline call.
    let mut answered = true;
    let mut unsure = false;
    for (i, cand) in candidates.iter().enumerate() {
        let Some(answer) = answers.get(i) else {
            answered = false;
            continue;
        };
        match answer.decoded {
            Decoded::Noul(true) => {
                let above = answer
                    .probabilities
                    .first()
                    .is_some_and(|&p| f64::from(p) >= yes_above);
                if above {
                    cited.push(cand.id.clone());
                    if model.is_empty() {
                        model = answer.checkpoint.clone();
                    }
                }
            }
            Decoded::Noul(false) => {}
            Decoded::Unknown => {
                answered = false;
                unsure |= !answer.probabilities.is_empty();
            }
            _ => dropped += 1,
        }
    }
    if !cited.is_empty() {
        let sha = commit.to_string();
        let subject = facts.subject;
        let cites_json = serde_json::to_string(&cited).unwrap_or_else(|_| "[]".to_string());
        let reason = reason_line(&subject, &cited);
        let origin_text = format!("inferred:{model}");
        let origin = Origin::Inferred(model);
        let to = format!("commit:{sha}");
        let links_to_add: Vec<Link> = cited
            .iter()
            .map(|id| Link {
                from: id.clone(),
                rel: Relation::Explains,
                to: to.clone(),
                origin: origin.clone(),
                evidence: vec![id.clone()],
                at: teff_store::now_ms(),
            })
            .collect();
        let at = teff_store::now_ms();
        memory.write(move |tx| {
            for link in &links_to_add {
                links::add(tx, link)?;
            }
            tx.execute(
                "INSERT INTO reasons (commit_sha, reason, cites, origin, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(commit_sha) DO UPDATE SET reason = excluded.reason, cites = excluded.cites,
                   origin = excluded.origin, created_at = excluded.created_at
                 WHERE reasons.origin <> 'recorded'",
                rusqlite::params![sha, reason, cites_json, origin_text, at],
            )?;
            Ok(())
        })?;
    }
    Ok((Asked { links: cited.len(), dropped, tokens: tokens as u64 }, answered, unsure))
}

fn load_reasons(memory: &Db) -> teff_store::Result<HashMap<String, String>> {
    memory.read(|c| {
        let mut stmt = c.prepare("SELECT commit_sha, origin FROM reasons")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut map = HashMap::new();
        for row in rows {
            let (sha, origin) = row?;
            map.insert(sha, origin);
        }
        Ok(map)
    })
}

fn recorded_changes(memory: &Db) -> teff_store::Result<HashSet<String>> {
    memory.read(|c| {
        let mut stmt = c.prepare(
            "SELECT DISTINCT c.to_id FROM links c
             JOIN links m ON m.from_id = c.from_id AND m.rel = 'made-by' AND m.origin = 'recorded'
             WHERE c.rel = 'committed-in' AND c.origin = 'recorded'",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut set = HashSet::new();
        for row in rows {
            set.insert(row?);
        }
        Ok(set)
    })
}

fn state_value(memory: &Db, key: &str) -> teff_store::Result<Option<String>> {
    let key = key.to_string();
    memory.read(move |c| {
        Ok(c.query_row("SELECT value FROM reason_state WHERE key = ?1", [&key], |r| r.get(0))
            .optional()?)
    })
}

fn set_state(memory: &Db, key: &str, value: String) -> teff_store::Result<()> {
    let key = key.to_string();
    memory.write(move |tx| {
        tx.execute("INSERT OR REPLACE INTO reason_state (key, value) VALUES (?1, ?2)", [&key, &value])?;
        Ok(())
    })
}

/// Every commit still without a reason, within the limits of `[history.reasons]`.
pub fn pass(
    memory: &Db,
    code: &Db,
    asker: Option<&Asker>,
    cfg: &ReasonsConfig,
    yes_above: f64,
) -> teff_store::Result<Pass> {
    let since = match state_value(memory, "since")?.and_then(|text| text.parse::<i64>().ok()) {
        Some(value) => value,
        None => {
            let now = teff_store::now_ms();
            set_state(memory, "since", now.to_string())?;
            now
        }
    };
    let mut backfill_spent = state_value(memory, "backfill_tokens")?
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(0);
    let reasons = load_reasons(memory)?;
    let recorded_links = recorded_changes(memory)?;
    // With no decision source nothing is sent and subjects are the reasons.
    let asker = if cfg.model == "off" { None } else { asker.filter(|a| a.has_model_tier()) };
    let commits: Vec<CommitRow> = code.read(|c| {
        let mut stmt = c.prepare("SELECT sha, at, subject FROM h_commits ORDER BY at DESC, sha")?;
        let rows = stmt.query_map([], |r| {
            Ok(CommitRow { sha: r.get(0)?, at: r.get(1)?, subject: r.get(2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut done = Pass::default();
    for commit in commits {
        if reasons.get(&commit.sha).is_some_and(|origin| origin == "recorded") {
            continue;
        }
        if recorded_links.contains(&format!("commit:{}", commit.sha)) {
            store_recorded(memory, &commit.sha, &commit.subject)?;
            done.recorded += 1;
            continue;
        }
        if reasons.contains_key(&commit.sha) {
            continue;
        }
        if commit.at >= since {
            let cands = candidates(memory, code, &commit.sha)?;
            if cands.is_empty() {
                store_recorded(memory, &commit.sha, &commit.subject)?;
                done.recorded += 1;
                continue;
            }
            let Some(asker) = asker else {
                store_recorded(memory, &commit.sha, &commit.subject)?;
                done.recorded += 1;
                continue;
            };
            let (asked, answered, unsure) = ask_between(memory, code, asker, &commit.sha, &cands, yes_above)?;
            done.asked += 1;
            done.dropped += asked.dropped;
            done.tokens += asked.tokens;
            let key = format!("unsure:{}", commit.sha);
            if answered {
                if state_value(memory, &key)?.is_some() {
                    set_state(memory, &key, "0".to_string())?;
                }
                if asked.links == 0 && asked.dropped == 0 {
                    store_recorded(memory, &commit.sha, &commit.subject)?;
                }
            } else if unsure {
                let tries = state_value(memory, &key)?.and_then(|text| text.parse::<u32>().ok()).unwrap_or(0) + 1;
                set_state(memory, &key, tries.to_string())?;
                if tries >= UNSURE_LIMIT && asked.links == 0 {
                    store_recorded(memory, &commit.sha, &commit.subject)?;
                }
            }
            continue;
        }
        if !cfg.backfill || backfill_spent >= cfg.backfill_tokens {
            continue;
        }
        let Some(asker) = asker else { continue };
        let cands = candidates(memory, code, &commit.sha)?;
        if cands.is_empty() {
            store_recorded(memory, &commit.sha, &commit.subject)?;
            done.recorded += 1;
            continue;
        }
        let (asked, answered, unsure) = ask_between(memory, code, asker, &commit.sha, &cands, yes_above)?;
        done.asked += 1;
        done.dropped += asked.dropped;
        done.tokens += asked.tokens;
        backfill_spent = backfill_spent.saturating_add(asked.tokens);
        set_state(memory, "backfill_tokens", backfill_spent.to_string())?;
        let key = format!("unsure:{}", commit.sha);
        if answered {
            if state_value(memory, &key)?.is_some() {
                set_state(memory, &key, "0".to_string())?;
            }
            if asked.links == 0 && asked.dropped == 0 {
                store_recorded(memory, &commit.sha, &commit.subject)?;
            }
        } else if unsure {
            let tries = state_value(memory, &key)?.and_then(|text| text.parse::<u32>().ok()).unwrap_or(0) + 1;
            set_state(memory, &key, tries.to_string())?;
            if tries >= UNSURE_LIMIT && asked.links == 0 {
                store_recorded(memory, &commit.sha, &commit.subject)?;
            }
        }
    }
    Ok(done)
}
