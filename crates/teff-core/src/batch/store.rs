//! `batch_jobs` and `batch_items`: every value is a bound parameter; texts live in blobs.

use rusqlite::{Connection, OptionalExtension, Row, params};
use teff_store::rows::{self, Usage};
use teff_store::{Db, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: String,
    pub session_id: Option<String>,
    pub created_ms: i64,
    pub finished_ms: Option<i64>,
    pub mode: String,
    pub provider: String,
    pub model: String,
    pub remote_id: Option<String>,
    pub shape: Option<String>,
    pub state: String,
    pub total: i64,
    pub done: i64,
    pub failed: i64,
    pub discount: f64,
    pub cost_usd: Option<f64>,
    pub saved_usd: Option<f64>,
    pub source: String,
    pub report_path: Option<String>,
    pub error: Option<String>,
}

impl Job {
    /// The first eight characters of the id, as every line shows it.
    pub fn short(&self) -> &str {
        short(&self.id)
    }

    /// Submitted or running: the job has not ended.
    pub fn is_open(&self) -> bool {
        matches!(self.state.as_str(), "submitted" | "running")
    }
}

pub fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub job_id: String,
    pub idx: i64,
    pub custom_id: String,
    pub title: String,
    pub prompt_sha: String,
    pub status: String,
    pub result_sha: Option<String>,
    pub error: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
    pub reasoning: Option<i64>,
}

impl Item {
    pub fn pending(job_id: &str, idx: usize, custom_id: String, title: String, prompt_sha: String) -> Self {
        Item {
            job_id: job_id.to_string(),
            idx: idx as i64,
            custom_id,
            title,
            prompt_sha,
            status: "pending".into(),
            result_sha: None,
            error: None,
            input_tokens: None,
            output_tokens: None,
            cache_read: None,
            cache_write: None,
            reasoning: None,
        }
    }
}

/// What one finished item stores; `usage` is the `usage_log` row written in the same transaction.
pub struct Outcome {
    pub status: &'static str,
    pub result_sha: Option<String>,
    pub error: Option<String>,
    pub tokens: Option<teff_provider::Usage>,
    pub usage: Option<Usage>,
}

const JOB_COLS: &str = "id, session_id, created_ms, finished_ms, mode, provider, model, remote_id, shape, state, total, done, failed, discount, cost_usd, saved_usd, source, report_path, error";
const ITEM_COLS: &str = "job_id, idx, custom_id, title, prompt_sha, status, result_sha, error, input_tokens, output_tokens, cache_read, cache_write, reasoning";

fn job_from(r: &Row<'_>) -> rusqlite::Result<Job> {
    Ok(Job {
        id: r.get(0)?,
        session_id: r.get(1)?,
        created_ms: r.get(2)?,
        finished_ms: r.get(3)?,
        mode: r.get(4)?,
        provider: r.get(5)?,
        model: r.get(6)?,
        remote_id: r.get(7)?,
        shape: r.get(8)?,
        state: r.get(9)?,
        total: r.get(10)?,
        done: r.get(11)?,
        failed: r.get(12)?,
        discount: r.get(13)?,
        cost_usd: r.get(14)?,
        saved_usd: r.get(15)?,
        source: r.get(16)?,
        report_path: r.get(17)?,
        error: r.get(18)?,
    })
}

fn item_from(r: &Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        job_id: r.get(0)?,
        idx: r.get(1)?,
        custom_id: r.get(2)?,
        title: r.get(3)?,
        prompt_sha: r.get(4)?,
        status: r.get(5)?,
        result_sha: r.get(6)?,
        error: r.get(7)?,
        input_tokens: r.get(8)?,
        output_tokens: r.get(9)?,
        cache_read: r.get(10)?,
        cache_write: r.get(11)?,
        reasoning: r.get(12)?,
    })
}

// [SOT:batch:job] Job and item rows of /batch; one transaction per write.
pub fn insert_job(db: &Db, job: &Job, items: &[Item]) -> Result<()> {
    let (job, items) = (job.clone(), items.to_vec());
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO batch_jobs (id, session_id, created_ms, finished_ms, mode, provider, model, remote_id, shape, state, total, done, failed, discount, cost_usd, saved_usd, source, report_path, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            params![
                job.id, job.session_id, job.created_ms, job.finished_ms, job.mode, job.provider, job.model,
                job.remote_id, job.shape, job.state, job.total, job.done, job.failed, job.discount,
                job.cost_usd, job.saved_usd, job.source, job.report_path, job.error
            ],
        )?;
        for i in &items {
            tx.execute(
                "INSERT INTO batch_items (job_id, idx, custom_id, title, prompt_sha, status, result_sha, error, input_tokens, output_tokens, cache_read, cache_write, reasoning)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    i.job_id, i.idx, i.custom_id, i.title, i.prompt_sha, i.status, i.result_sha, i.error,
                    i.input_tokens, i.output_tokens, i.cache_read, i.cache_write, i.reasoning
                ],
            )?;
        }
        Ok(())
    })
}

pub fn job(db: &Db, id: &str) -> Result<Option<Job>> {
    let id = id.to_string();
    db.read(move |c| {
        Ok(c.query_row(&format!("SELECT {JOB_COLS} FROM batch_jobs WHERE id = ?1"), [id], job_from).optional()?)
    })
}

/// The jobs whose id starts with `prefix`, newest first, at most `limit`.
pub fn with_prefix(db: &Db, prefix: &str, limit: usize) -> Result<Vec<Job>> {
    let (prefix, len, limit) = (prefix.to_string(), prefix.len() as i64, limit as i64);
    db.read(move |c| {
        let sql = format!(
            "SELECT {JOB_COLS} FROM batch_jobs WHERE substr(id, 1, ?1) = ?2 ORDER BY created_ms DESC, rowid DESC LIMIT ?3"
        );
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt.query_map(params![len, prefix, limit], job_from)?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

/// The newest jobs, newest first.
pub fn newest(db: &Db, limit: usize) -> Result<Vec<Job>> {
    let limit = limit as i64;
    db.read(move |c| {
        let sql = format!("SELECT {JOB_COLS} FROM batch_jobs ORDER BY created_ms DESC, rowid DESC LIMIT ?1");
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt.query_map([limit], job_from)?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

pub fn items(db: &Db, job_id: &str) -> Result<Vec<Item>> {
    let id = job_id.to_string();
    db.read(move |c| {
        let mut stmt = c.prepare(&format!("SELECT {ITEM_COLS} FROM batch_items WHERE job_id = ?1 ORDER BY idx"))?;
        let rows = stmt.query_map([id], item_from)?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

pub fn set_remote(db: &Db, id: &str, remote_id: &str, shape: &str) -> Result<()> {
    let (id, remote_id, shape) = (id.to_string(), remote_id.to_string(), shape.to_string());
    db.write(move |tx| {
        tx.execute("UPDATE batch_jobs SET remote_id = ?2, shape = ?3 WHERE id = ?1", params![id, remote_id, shape])?;
        Ok(())
    })
}

/// The remote count of finished requests, while the job is open.
pub fn set_progress(db: &Db, id: &str, done: i64) -> Result<()> {
    let id = id.to_string();
    db.write(move |tx| {
        tx.execute(
            "UPDATE batch_jobs SET done = ?2 WHERE id = ?1 AND state IN ('submitted', 'running')",
            params![id, done],
        )?;
        Ok(())
    })
}

/// Stores a still-pending item's outcome and its usage row, then recounts; false when the item was already settled.
pub fn record(db: &Db, job_id: &str, idx: i64, out: Outcome) -> Result<bool> {
    let job_id = job_id.to_string();
    db.write(move |tx| {
        let t = out.tokens.as_ref();
        let n = |v: Option<u64>| v.map(|v| v as i64);
        let changed = tx.execute(
            "UPDATE batch_items SET status = ?3, result_sha = ?4, error = ?5, input_tokens = ?6, output_tokens = ?7,
               cache_read = ?8, cache_write = ?9, reasoning = ?10 WHERE job_id = ?1 AND idx = ?2 AND status = 'pending'",
            params![
                job_id, idx, out.status, out.result_sha, out.error,
                n(t.map(|u| u.input)), n(t.map(|u| u.output)), n(t.map(|u| u.cache_read)),
                n(t.map(|u| u.cache_write)), n(t.map(|u| u.reasoning))
            ],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        if let Some(usage) = &out.usage {
            rows::insert_usage(tx, usage)?;
        }
        recount(tx, &job_id)?;
        Ok(true)
    })
}

fn recount(c: &Connection, job_id: &str) -> Result<()> {
    c.execute(
        "UPDATE batch_jobs SET
           done = (SELECT count(*) FROM batch_items WHERE job_id = ?1 AND status = 'ok'),
           failed = (SELECT count(*) FROM batch_items WHERE job_id = ?1 AND status = 'error')
         WHERE id = ?1",
        [job_id],
    )?;
    Ok(())
}

/// Moves every pending item of the job to `status` (`cancelled`, or `error` with `message`).
pub fn settle_pending(db: &Db, job_id: &str, status: &'static str, message: Option<&str>) -> Result<()> {
    let (job_id, message) = (job_id.to_string(), message.map(str::to_string));
    db.write(move |tx| {
        tx.execute(
            "UPDATE batch_items SET status = ?2, error = ?3 WHERE job_id = ?1 AND status = 'pending'",
            params![job_id, status, message],
        )?;
        recount(tx, &job_id)
    })
}

/// The end of a job: state, time, error, totals and the report path in one write.
pub struct Finish<'a> {
    pub state: &'a str,
    pub error: Option<&'a str>,
    pub cost_usd: Option<f64>,
    pub saved_usd: Option<f64>,
    pub report_path: Option<&'a str>,
}

/// Ends a job still open; false when another runner already did.
pub fn finish(db: &Db, id: &str, f: Finish<'_>) -> Result<bool> {
    let (id, state, error) = (id.to_string(), f.state.to_string(), f.error.map(str::to_string));
    let report = f.report_path.map(str::to_string);
    let (cost, saved, now) = (f.cost_usd, f.saved_usd, teff_store::now_ms());
    db.write(move |tx| {
        let changed = tx.execute(
            "UPDATE batch_jobs SET state = ?2, finished_ms = ?3, error = ?4, cost_usd = COALESCE(?5, cost_usd),
               saved_usd = COALESCE(?6, saved_usd), report_path = COALESCE(?7, report_path)
             WHERE id = ?1 AND state IN ('submitted', 'running')",
            params![id, state, now, error, cost, saved, report],
        )?;
        Ok(changed > 0)
    })
}

/// Sets the report path alone (a repeated collect of a finished job).
pub fn set_report(db: &Db, id: &str, path: &str) -> Result<()> {
    let (id, path) = (id.to_string(), path.to_string());
    db.write(move |tx| {
        tx.execute("UPDATE batch_jobs SET report_path = ?2 WHERE id = ?1", params![id, path])?;
        Ok(())
    })
}
