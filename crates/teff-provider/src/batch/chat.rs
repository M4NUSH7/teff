use reqwest::Method;
use serde_json::{Value, json};

use super::{
    BatchClient, BatchError, BatchHandle, BatchReply, BatchRequest, BatchResult, BatchState,
};
use super::{count, decode, lines, message, progress, string};
use crate::Usage;

pub(super) async fn submit(c: &BatchClient, reqs: &[BatchRequest]) -> Result<String, BatchError> {
    let endpoint = c.url(&["chat", "completions"]).path().to_owned();
    let mut jsonl = String::new();
    for r in reqs {
        let line = json!({
            "custom_id": r.custom_id, "method": "POST", "url": endpoint,
            "body": c.body(&r.request)?,
        });
        jsonl.push_str(&line.to_string());
        jsonl.push('\n');
    }
    let mut boundary = String::from("teff-batch");
    for _ in 0..=jsonl.len() {
        if !jsonl.contains(&boundary) {
            break;
        }
        boundary.push('x');
    }
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"batch.jsonl\"\r\n\
         Content-Type: application/jsonl\r\n\r\n{jsonl}\r\n--{boundary}--\r\n"
    );
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let uploaded = c
        .text(
            Method::POST,
            &c.url(&["files"]),
            Some((&multipart, &content_type)),
        )
        .await?;
    let uploaded: Value = serde_json::from_str(&uploaded).map_err(decode)?;
    let create = json!({
        "input_file_id": string(&uploaded, "id")?, "endpoint": endpoint,
        "completion_window": format!("{}h", c.support.window_hours),
    });
    let batch = c
        .json(Method::POST, &c.url(&["batches"]), Some(&create))
        .await?;
    Ok(string(&batch, "id")?.to_owned())
}

pub(super) fn state(v: &Value) -> Result<BatchState, BatchError> {
    match string(v, "status")? {
        "validating" | "in_progress" | "finalizing" | "cancelling" => {
            let counts = &v["request_counts"];
            let done = count(counts, "completed")
                .checked_add(count(counts, "failed"))
                .ok_or_else(|| decode("batch count overflow"))?;
            progress(done, count(counts, "total"))
        }
        "completed" => Ok(BatchState::Ended),
        "failed" => Ok(BatchState::Failed(message(&v["errors"]["data"][0]))),
        "expired" => Ok(BatchState::Expired),
        "cancelled" => Ok(BatchState::Cancelled),
        _ => Err(decode("unknown batch status")),
    }
}

pub(super) async fn fetch(
    c: &BatchClient,
    h: &BatchHandle,
) -> Result<Vec<BatchResult>, BatchError> {
    let batch = c.json(Method::GET, &c.batch_url(h, &[]), None).await?;
    let mut results = Vec::new();
    for (field, errors) in [("output_file_id", false), ("error_file_id", true)] {
        match batch.get(field) {
            None | Some(Value::Null) => continue,
            Some(_) => {}
        }
        let id = string(&batch, field)?;
        let text = c
            .text(Method::GET, &c.url(&["files", id, "content"]), None)
            .await?;
        for line in lines(&text) {
            results.push(result(&line?, errors)?);
        }
    }
    Ok(results)
}

fn result(v: &Value, errors: bool) -> Result<BatchResult, BatchError> {
    let custom_id = string(v, "custom_id")?.to_owned();
    let response = &v["response"];
    let outcome = if let Some(error) = v.get("error").filter(|e| !e.is_null()) {
        Err(message(error))
    } else if errors || response.get("status_code").and_then(Value::as_u64) != Some(200) {
        Err(message(&response["body"]))
    } else {
        let body = &response["body"];
        let msg = body
            .pointer("/choices/0/message")
            .and_then(Value::as_object)
            .ok_or_else(|| decode("missing result message"))?;
        let content = msg
            .get("content")
            .ok_or_else(|| decode("missing result content"))?;
        let text = if content.is_null() {
            String::new()
        } else {
            content
                .as_str()
                .ok_or_else(|| decode("invalid result content"))?
                .to_owned()
        };
        let usage = &body["usage"];
        let cache_read = count(&usage["prompt_tokens_details"], "cached_tokens");
        Ok(BatchReply {
            text,
            usage: Usage {
                input: count(usage, "prompt_tokens").saturating_sub(cache_read),
                output: count(usage, "completion_tokens"),
                cache_read,
                reasoning: count(&usage["completion_tokens_details"], "reasoning_tokens"),
                ..Usage::default()
            },
            model_served: body.get("model").and_then(Value::as_str).map(str::to_owned),
        })
    };
    Ok(BatchResult { custom_id, outcome })
}
