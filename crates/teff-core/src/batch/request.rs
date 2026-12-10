//! One self-contained request per task, every one with the same system text.

use teff_provider::batch::BatchRequest;
use teff_provider::{CacheBoundary, ChatRequest, Effort, Message, ModelEntry, Part};

use crate::cache;
use crate::config::cache::CachePolicy;

pub const BATCH_SYSTEM: &str = "You answer one self-contained request. You have no tools and cannot ask questions. Answer completely and briefly; no preamble.";

/// Reply cap in tokens when the catalogue allows more or does not say.
pub const REPLY_CAP: u64 = 4096;

pub fn custom_id(idx: usize) -> String {
    format!("t{idx}")
}

/// The system text shared by every request of a job.
pub fn system_text(shared: Option<&str>) -> String {
    match shared {
        Some(s) => format!("{BATCH_SYSTEM}\n\n{s}"),
        None => BATCH_SYSTEM.to_string(),
    }
}

/// `min(4096, catalogue max_output)`; an unknown maximum (0) gives 4096.
pub fn reply_cap(entry: &ModelEntry) -> u32 {
    let cap = if entry.max_output == 0 { REPLY_CAP } else { entry.max_output.min(REPLY_CAP) };
    cap as u32
}

pub fn build_requests(
    model: &str,
    entry: &ModelEntry,
    effort: Option<Effort>,
    policy: &CachePolicy,
    shared: Option<&str>,
    tasks: &[String],
) -> Vec<BatchRequest> {
    let system = system_text(shared);
    tasks
        .iter()
        .enumerate()
        .map(|(idx, task)| {
            let mut request = ChatRequest {
                model: model.to_string(),
                system: vec![Part::Text(system.clone())],
                messages: vec![Message::user(task.clone())],
                max_output: Some(reply_cap(entry)),
                effort,
                cache: vec![CacheBoundary::AfterSystem],
                ..Default::default()
            };
            cache::shape(&mut request, policy, entry);
            BatchRequest { custom_id: custom_id(idx), request }
        })
        .collect()
}
