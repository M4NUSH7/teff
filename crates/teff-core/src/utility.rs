//! One-shot model calls outside the agent loop (`/sot init`, and later deliverables): no
//! tools, one streamed request collected into text, optionally parsed and validated as JSON.

use serde::de::DeserializeOwned;
use teff_provider::{ChatRequest, Message, Part, ProviderError, Role as MsgRole};
use teff_store::{Db, new_id, now_ms, rows};

use crate::models::{Models, PickError};
use crate::protocol::{Role, SessionId};

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum UtilityError {
    #[error("{hint}")]
    NoModel { role: Role, hint: String },
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("the model's answer was not usable: {detail}")]
    Invalid { detail: String },
    #[error("{error}; {}", .notices.join("; "))]
    FailedOver { error: ProviderError, notices: Vec<String> },
}

/// Where a call's usage is written: the caller's session and turn in `usage_log`.
#[derive(Clone, Copy)]
pub struct Recorder<'a> {
    pub db: &'a Db,
    pub session: &'a SessionId,
    pub turn: u32,
}

/// One request on `role`'s model with `system` and `prompt`; the reply's text.
pub async fn complete(
    models: &dyn Models,
    role: Role,
    system: &str,
    prompt: &str,
    max_output: u32,
    rec: Option<Recorder<'_>>,
) -> Result<String, UtilityError> {
    let picked = match models.pick(role) {
        Ok(p) => p,
        Err(PickError::NoModel { role, hint }) => return Err(UtilityError::NoModel { role, hint }),
        Err(PickError::Exhausted { until }) => {
            return Err(ProviderError::QuotaExhausted { reset: Some(until) }.into());
        }
    };
    let used = models.key_in_use(&picked.key);
    let req = ChatRequest {
        model: picked.key.model.clone(),
        system: vec![Part::Text(system.to_string())],
        messages: vec![Message {
            role: MsgRole::User,
            parts: vec![Part::Text(prompt.to_string())],
        }],
        max_output: Some(max_output),
        effort: picked.effort,
        session: rec.map(|r| r.session.0.clone()),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let turn = match picked.provider.stream(&req).await {
        Ok(stream) => teff_provider::provider::collect(stream).await,
        Err(e) => Err(e),
    };
    let turn = match turn {
        Ok(t) => t,
        Err(e) => {
            models.report_used(&picked.key, used.as_deref(), &e);
            let notices = models.take_notices();
            if !notices.is_empty() {
                return Err(UtilityError::FailedOver { error: e, notices });
            }
            return Err(e.into());
        }
    };
    if let (Some(rec), Some(u)) = (rec, &turn.usage) {
        let row = rows::Usage {
            id: new_id(),
            session_id: rec.session.0.clone(),
            turn: i64::from(rec.turn),
            provider: picked.key.provider.clone(),
            model_requested: picked.key.model.clone(),
            model_served: turn.model_served.clone(),
            input: u.input as i64,
            output: u.output as i64,
            cache_read: u.cache_read as i64,
            cache_write: u.cache_write as i64,
            reasoning: u.reasoning as i64,
            response_id: u.response_id.clone(),
            cache_write_known: u.cache_write_known,
            cost_usd: u.cost_usd.or_else(|| models.price(&picked.key, u)),
            latency_ms: Some(started.elapsed().as_millis() as i64),
            // Utility calls do not run the cache-miss tracker.
            cache_miss: None,
            created_at: now_ms(),
            agent_type: Some("utility".into()),
            fallback: models.is_fallback(role, &picked.key),
            cost_uncached_usd: models.price(
                &picked.key,
                &teff_provider::Usage { input: u.input + u.cache_read + u.cache_write, cache_read: 0, cache_write: 0, cost_usd: None, ..u.clone() },
            ),
            ..rows::Usage::default()
        };
        rec.db.submit(move |tx| rows::insert_usage(tx, &row));
    }
    Ok(turn
        .message
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(""))
}

/// [`complete`], then the reply parsed as `T` (a fenced ```json block is unwrapped) and
/// checked by `validate`. A failure is retried once with the error appended to the prompt;
/// a second one is `Invalid`.
pub async fn complete_json<T: DeserializeOwned>(
    models: &dyn Models,
    role: Role,
    system: &str,
    prompt: &str,
    max_output: u32,
    validate: impl Fn(&T) -> Result<(), String>,
    rec: Option<Recorder<'_>>,
) -> Result<T, UtilityError> {
    let mut asked = prompt.to_string();
    let mut last = String::new();
    for _ in 0..2 {
        let text = complete(models, role, system, &asked, max_output, rec).await?;
        match serde_json::from_str::<T>(unfence(&text)) {
            Ok(v) => match validate(&v) {
                Ok(()) => return Ok(v),
                Err(e) => last = e,
            },
            Err(e) => last = format!("not valid JSON of the asked shape: {e}"),
        }
        asked = format!(
            "{prompt}\n\nYour previous answer was rejected: {last}\nAnswer again with only the JSON."
        );
    }
    Err(UtilityError::Invalid { detail: last })
}

/// The inside of the first fenced block (```json or ```), else the trimmed text.
pub fn unfence(text: &str) -> &str {
    let t = text.trim();
    let Some(start) = t.find("```") else { return t };
    let after = &t[start + 3..];
    let body = match after.find('\n') {
        Some(nl) => &after[nl + 1..],
        None => return t,
    };
    match body.find("```") {
        Some(end) => body[..end].trim(),
        None => body.trim(),
    }
}
