//! Results are data (plan section 15): text content joined, structured content minified, other
//! content replaced by a size line, all inside one `<mcp-result>` wrapper.

use serde_json::Value;

/// `[{kind} content omitted, {bytes} bytes]`.
pub fn omitted(kind: &str, bytes: usize) -> String {
    format!("[{kind} content omitted, {bytes} bytes]")
}

/// Decoded size of base64 text.
fn base64_bytes(data: &str) -> usize {
    let len = data.trim_end_matches('=').len();
    len * 3 / 4
}

fn block_bytes(block: &Value) -> usize {
    let s = |k: &str| block.get(k).and_then(Value::as_str);
    if let Some(d) = s("data") {
        return base64_bytes(d);
    }
    if let Some(r) = block.get("resource") {
        if let Some(t) = r.get("text").and_then(Value::as_str) {
            return t.len();
        }
        if let Some(b) = r.get("blob").and_then(Value::as_str) {
            return base64_bytes(b);
        }
    }
    block.get("size").and_then(Value::as_u64).map_or(0, |n| n as usize)
}

/// The inner text of a result (without the wrapper) and whether it is an error.
pub(crate) fn body(raw: &Value) -> (String, bool) {
    let structured = raw.get("structuredContent").filter(|v| !v.is_null());
    let mut parts = Vec::new();
    for block in raw.get("content").and_then(Value::as_array).into_iter().flatten() {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("unknown");
        if kind == "text" {
            let text = block.get("text").and_then(Value::as_str).unwrap_or("");
            // A server often repeats its structured content as text; keep one copy.
            let repeats = structured
                .is_some_and(|s| serde_json::from_str::<Value>(text).is_ok_and(|t| t == *s));
            if !repeats {
                parts.push(text.to_string());
            }
        } else {
            parts.push(omitted(kind, block_bytes(block)));
        }
    }
    if let Some(s) = structured {
        parts.push(s.to_string());
    }
    let is_error = raw.get("isError").and_then(Value::as_bool).unwrap_or(false);
    (parts.join("\n"), is_error)
}

/// The wrapped result and whether it is an error.
pub fn render_result(server: &str, tool: &str, raw: &Value) -> (String, bool) {
    let (text, is_error) = body(raw);
    (wrap(server, tool, &text), is_error)
}

pub(crate) fn wrap(server: &str, tool: &str, text: &str) -> String {
    format!("<mcp-result server=\"{server}\" tool=\"{tool}\">\n{text}\n</mcp-result>")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn text_is_joined_and_wrapped() {
        let raw = json!({"content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]});
        assert_eq!(
            render_result("docs", "search", &raw),
            ("<mcp-result server=\"docs\" tool=\"search\">\na\nb\n</mcp-result>".to_string(), false)
        );
    }

    #[test]
    fn structured_is_minified_and_not_repeated() {
        let raw = json!({
            "content": [{"type": "text", "text": "{\n  \"n\": 1\n}"}],
            "structuredContent": {"n": 1}
        });
        assert_eq!(body(&raw).0, "{\"n\":1}");
    }

    #[test]
    fn other_content_is_a_size_line() {
        let raw = json!({"content": [
            {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"},
            {"type": "resource", "resource": {"uri": "x", "text": "abcd"}}
        ], "isError": true});
        let (text, err) = body(&raw);
        assert_eq!(text, "[image content omitted, 5 bytes]\n[resource content omitted, 4 bytes]");
        assert!(err);
    }
}
