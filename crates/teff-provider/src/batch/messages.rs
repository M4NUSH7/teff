use reqwest::Method;
use serde_json::{Value, json};

use super::{
    BatchClient, BatchError, BatchHandle, BatchReply, BatchRequest, BatchResult, BatchState,
};
use super::{count, decode, lines, message, progress, string};
use crate::Usage;

pub(super) async fn submit(c: &BatchClient, reqs: &[BatchRequest]) -> Result<String, BatchError> {
    let requests: Result<Vec<_>, BatchError> = reqs
        .iter()
        .map(|r| Ok(json!({"custom_id": r.custom_id, "params": c.body(&r.request)?})))
        .collect();
    let body = json!({"requests": requests?});
    let batch = c
        .json(Method::POST, &c.url(&["messages", "batches"]), Some(&body))
        .await?;
    Ok(string(&batch, "id")?.to_owned())
}

pub(super) fn state(v: &Value) -> Result<BatchState, BatchError> {
    match string(v, "processing_status")? {
        "ended" => Ok(BatchState::Ended),
        "in_progress" | "canceling" => {
            let counts = &v["request_counts"];
            let mut done = 0u64;
            for key in ["succeeded", "errored", "canceled", "expired"] {
                done = done
                    .checked_add(count(counts, key))
                    .ok_or_else(|| decode("batch count overflow"))?;
            }
            let total = done
                .checked_add(count(counts, "processing"))
                .ok_or_else(|| decode("batch count overflow"))?;
            progress(done, total)
        }
        _ => Err(decode("unknown batch processing status")),
    }
}

pub(super) async fn fetch(
    c: &BatchClient,
    h: &BatchHandle,
) -> Result<Vec<BatchResult>, BatchError> {
    let text = c
        .text(Method::GET, &c.batch_url(h, &["results"]), None)
        .await?;
    lines(&text).map(|line| result(&line?)).collect()
}

fn result(v: &Value) -> Result<BatchResult, BatchError> {
    let custom_id = string(v, "custom_id")?.to_owned();
    let result = &v["result"];
    let kind = string(result, "type")?;
    let outcome = match kind {
        "succeeded" => {
            let msg = &result["message"];
            let content = msg
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| decode("missing result content"))?;
            let mut text = String::new();
            for block in content {
                if block.get("type").and_then(Value::as_str) == Some("text") {
                    text.push_str(
                        block
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| decode("invalid result text block"))?,
                    );
                }
            }
            let usage = &msg["usage"];
            Ok(BatchReply {
                text,
                usage: Usage {
                    input: count(usage, "input_tokens"),
                    output: count(usage, "output_tokens"),
                    cache_read: count(usage, "cache_read_input_tokens"),
                    cache_write: count(usage, "cache_creation_input_tokens"),
                    ..Usage::default()
                },
                model_served: msg.get("model").and_then(Value::as_str).map(str::to_owned),
            })
        }
        "errored" | "canceled" | "expired" => {
            let error = result.get("error").filter(|e| !e.is_null());
            Err(error.map_or_else(|| kind.to_owned(), |e| format!("{kind}: {}", message(e))))
        }
        _ => return Err(decode("unknown batch result type")),
    };
    Ok(BatchResult { custom_id, outcome })
}
