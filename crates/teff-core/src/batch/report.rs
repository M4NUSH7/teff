//! The one markdown report of a job; the transcript never shows its text.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::store::{Item, Job, short};

/// `<project folder>/batches/<id8>/report.md`.
pub fn report_path(folder: &Path, job_id: &str) -> PathBuf {
    folder.join("batches").join(short(job_id)).join("report.md")
}

pub fn usd(v: Option<f64>) -> String {
    v.map_or_else(|| "unknown".to_string(), |v| format!("${v:.4}"))
}

// [SOT:batch:report] The report is a pure function of the job, its items and the stored texts.
pub fn render_report(job: &Job, items: &[Item], texts: &dyn Fn(&str) -> Option<String>) -> String {
    let count = |status: &str| items.iter().filter(|i| i.status == status).count();
    let mut out = format!(
        "# Batch {}\n\n- id: {}\n- mode: {}\n- model: {}/{}\n- state: {}\n- tasks: {} ({} ok, {} failed, {} pending, {} cancelled)\n- cost: {}\n- saved: {}\n- source: {}\n",
        job.short(),
        job.id,
        job.mode,
        job.provider,
        job.model,
        job.state,
        job.total,
        count("ok"),
        count("error"),
        count("pending"),
        count("cancelled"),
        usd(job.cost_usd),
        usd(job.saved_usd),
        job.source,
    );
    for item in items {
        out.push_str(&format!("\n## {}. {}\n\n", item.idx + 1, item.title));
        let body = match item.status.as_str() {
            "ok" => item
                .result_sha
                .as_deref()
                .and_then(texts)
                .unwrap_or_else(|| "error: the stored result could not be read".to_string()),
            "error" => format!("error: {}", item.error.as_deref().unwrap_or("request failed")),
            other => format!("not run ({other})"),
        };
        out.push_str(body.trim_end());
        out.push('\n');
    }
    out
}

/// Writes `text` to a temporary file beside `path` and renames it into place.
pub fn write_report(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".report.{}.tmp", std::process::id()));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}
