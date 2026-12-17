//! Provider errors, HTTP status classification and rate-limit reset parsing.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::header::HeaderMap;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProviderError {
    #[error("authentication failed")]
    Auth,
    #[error("rate limited")]
    RateLimited { reset: Option<SystemTime> },
    #[error("quota exhausted")]
    QuotaExhausted { reset: Option<SystemTime> },
    #[error("context too long for the model")]
    ContextTooLong,
    #[error("bad request: {message}")]
    BadRequest { message: String },
    #[error("server error (status {status})")]
    Server { status: u16 },
    #[error("network error: {detail}")]
    Network { detail: String },
    #[error("could not decode the response: {detail}")]
    Decode { detail: String },
}

impl ProviderError {
    /// Worth retrying when it happens before the first stream byte.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            ProviderError::Server { .. } | ProviderError::Network { .. }
        )
    }
}

/// Classifies a non-success response. `body` is the response text, already redacted.
pub fn classify(
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
    now: SystemTime,
) -> ProviderError {
    let lower = body.to_ascii_lowercase();
    let quota = lower.contains("quota") || lower.contains("usage limit");
    match status.as_u16() {
        401 | 403 => ProviderError::Auth,
        _ if lower.contains("overloaded_error") => ProviderError::Server { status: 529 },
        402 => ProviderError::QuotaExhausted {
            reset: parse_reset(headers, now),
        },
        429 if quota => ProviderError::QuotaExhausted {
            reset: parse_reset(headers, now),
        },
        429 => ProviderError::RateLimited {
            reset: parse_reset(headers, now),
        },
        413 => ProviderError::ContextTooLong,
        400 | 422 if is_context_error(&lower) => ProviderError::ContextTooLong,
        s if s >= 500 => ProviderError::Server { status: s },
        _ => ProviderError::BadRequest {
            message: error_message(body),
        },
    }
}

/// Whether a lower-cased error text says the prompt does not fit the model. One list for
/// every wire format; `classify_gemini` adds the phrasing only Gemini uses.
pub fn is_context_error(lower: &str) -> bool {
    [
        "context_length_exceeded",
        "context length",
        "context window",
        "too many tokens",
        "prompt is too long",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Gemini phrases its token-limit errors differently from the other formats.
fn is_gemini_context_error(lower: &str) -> bool {
    is_context_error(lower)
        || [
            "token limit",
            "maximum context length",
            "exceeds the maximum allowed",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Classifies a non-success Gemini response. Gemini names the failure in the body's
/// `status` as well as the HTTP status, and puts the retry delay in the error details.
pub fn classify_gemini(
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
    now: SystemTime,
) -> ProviderError {
    let lower = body.to_ascii_lowercase();
    if status == StatusCode::UNAUTHORIZED
        || status == StatusCode::FORBIDDEN
        || lower.contains("unauthenticated")
        || lower.contains("permission_denied")
        || lower.contains("api key not valid")
    {
        return ProviderError::Auth;
    }
    if status == StatusCode::TOO_MANY_REQUESTS || lower.contains("resource_exhausted") {
        let reset = parse_body_retry_delay(body, now).or_else(|| parse_reset(headers, now));
        return ProviderError::RateLimited { reset };
    }
    if (status == StatusCode::BAD_REQUEST || lower.contains("invalid_argument"))
        && is_gemini_context_error(&lower)
    {
        return ProviderError::ContextTooLong;
    }
    if status.as_u16() >= 500 {
        return ProviderError::Server {
            status: status.as_u16(),
        };
    }
    ProviderError::BadRequest {
        message: error_message(body),
    }
}

/// Maps the string `code` of an error object sent inside a stream.
pub fn from_code_name(code: &str) -> Option<ProviderError> {
    match code {
        "rate_limit_exceeded" | "rate_limit_error" => {
            Some(ProviderError::RateLimited { reset: None })
        }
        "insufficient_quota" => Some(ProviderError::QuotaExhausted { reset: None }),
        "overloaded_error" => Some(ProviderError::Server { status: 529 }),
        "authentication_error" => Some(ProviderError::Auth),
        _ => None,
    }
}

/// The server's own sentence: one line, no control characters, a page gives its title, at most 200 characters.
pub fn error_message(body: &str) -> String {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/message").or_else(|| v.get("message")))
        .and_then(|m| m.as_str())
        .unwrap_or(body)
        .trim();
    one_line(message)
}

/// `text` as one clean line of at most 200 characters; a page of HTML gives its title or nothing, any other text stays.
fn one_line(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let page = ["<!doctype", "<html", "<head", "<body"].iter().any(|p| lower.starts_with(p)) || (lower.starts_with('<') && lower.contains("<title"));
    let text = if page {
        match (lower.find("<title"), lower.find("</title>")) {
            (Some(open), Some(close)) if open < close => lower[open..close].find('>').map(|at| &text[open + at + 1..close]).unwrap_or(""),
            _ => "",
        }
    } else {
        text
    };
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                while chars.next_if(|n| !('@'..='~').contains(n)).is_some() {}
                chars.next();
            }
        } else if c.is_control() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out.trim().chars().take(200).collect()
}

/// The latest reset time named by `retry-after`, any `x-ratelimit-reset*` header or any
/// `anthropic-ratelimit-*-reset` header (RFC 3339).
pub fn parse_reset(headers: &HeaderMap, now: SystemTime) -> Option<SystemTime> {
    let mut latest: Option<SystemTime> = None;
    for (name, value) in headers {
        let name = name.as_str();
        let Ok(value) = value.to_str() else { continue };
        let at = if name == "retry-after" {
            parse_retry_after(value, now)
        } else if name.starts_with("x-ratelimit-reset") {
            parse_ratelimit_reset(value, now)
        } else if name.starts_with("anthropic-ratelimit-") && name.ends_with("-reset") {
            parse_rfc3339(value)
        } else {
            None
        };
        if let Some(at) = at {
            latest = Some(latest.map_or(at, |l| l.max(at)));
        }
    }
    latest
}

/// `retry-after`: delay in seconds, or an HTTP date.
fn parse_retry_after(value: &str, now: SystemTime) -> Option<SystemTime> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<f64>() {
        return delay(now, secs);
    }
    httpdate::parse_http_date(value).ok()
}

/// `x-ratelimit-reset-*`: a duration such as `6m0s`, `1.5s` or `20ms`; a delay in seconds;
/// or a Unix timestamp in seconds or milliseconds.
fn parse_ratelimit_reset(value: &str, now: SystemTime) -> Option<SystemTime> {
    let value = value.trim();
    if let Ok(n) = value.parse::<f64>() {
        if n >= 1e12 {
            return UNIX_EPOCH.checked_add(Duration::from_millis(n as u64));
        }
        if n >= 1e9 {
            return UNIX_EPOCH.checked_add(Duration::from_secs(n as u64));
        }
        return delay(now, n);
    }
    if let Some(d) = parse_duration(value) {
        return now.checked_add(d);
    }
    httpdate::parse_http_date(value).ok()
}

fn delay(now: SystemTime, secs: f64) -> Option<SystemTime> {
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    now.checked_add(Duration::from_secs_f64(secs))
}

/// Go-style durations: `1h2m3.5s`, `250ms`.
fn parse_duration(value: &str) -> Option<Duration> {
    let mut total = 0f64;
    let mut rest = value;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
        if digits == 0 {
            return None;
        }
        let number: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let factor = match &rest[..unit_len] {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 0.001,
            _ => return None,
        };
        total += number * factor;
        rest = &rest[unit_len..];
    }
    Some(Duration::from_secs_f64(total))
}

/// The `retryDelay` of a Google error body (`"15s"`, a number of seconds, or
/// `{seconds, nanos}`), as a point in time.
pub fn parse_body_retry_delay(body: &str, now: SystemTime) -> Option<SystemTime> {
    let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
    let details = parsed.pointer("/error/details")?.as_array()?;
    for item in details {
        let Some(value) = item.get("retryDelay") else {
            continue;
        };
        if let Some(s) = value.as_str() {
            let s = s.trim();
            if let Some(d) = parse_duration(s) {
                return now.checked_add(d);
            }
            if let Ok(secs) = s.parse::<f64>() {
                return delay(now, secs);
            }
        } else if let Some(secs) = value.as_f64() {
            return delay(now, secs);
        } else if let Some(obj) = value.as_object() {
            let secs = obj
                .get("seconds")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let nanos = obj
                .get("nanos")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            return now.checked_add(Duration::new(secs, nanos as u32));
        }
    }
    None
}

/// Parses an RFC 3339 / ISO 8601 date string into a [`SystemTime`].
pub fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    if s.len() < 19 || !s.is_char_boundary(19) {
        return None;
    }
    let bytes = s.as_bytes();
    let year: i64 = s[0..4].parse().ok()?;
    if bytes[4] != b'-' {
        return None;
    }
    let month: u64 = s[5..7].parse().ok()?;
    if bytes[7] != b'-' {
        return None;
    }
    let day: u64 = s[8..10].parse().ok()?;
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let hour: u64 = s[11..13].parse().ok()?;
    if bytes[13] != b':' {
        return None;
    }
    let minute: u64 = s[14..16].parse().ok()?;
    if bytes[16] != b':' {
        return None;
    }
    let second: u64 = s[17..19].parse().ok()?;

    let mut rest = &s[19..];
    let mut nanos: u64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digit_end = after_dot
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after_dot.len());
        let frac = &after_dot[..digit_end];
        rest = &after_dot[digit_end..];
        let mut value: u64 = frac.parse().ok()?;
        if frac.len() < 9 {
            value *= 10u64.pow((9 - frac.len()) as u32);
        } else if frac.len() > 9 {
            value /= 10u64.pow((frac.len() - 9) as u32);
        }
        nanos = value;
    }

    let offset_seconds: i64 = if rest.is_empty() || rest.eq_ignore_ascii_case("Z") {
        0
    } else if (rest.starts_with('+') || rest.starts_with('-')) && rest.len() >= 3 {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let tz = &rest[1..];
        let (h, m) = if let Some((h, m)) = tz.split_once(':') {
            (h, m)
        } else if tz.len() == 4 {
            (&tz[..2], &tz[2..])
        } else if tz.len() == 2 {
            (tz, "0")
        } else {
            return None;
        };
        sign * (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let total = days * 86400 + (hour * 3600 + minute * 60 + second) as i64 - offset_seconds;
    if total < 0 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::from_secs(total as u64) + Duration::from_nanos(nanos))
}

fn days_from_civil(mut y: i64, m: u64, d: u64) -> i64 {
    y -= if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe as i64 - 719468
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderName, HeaderValue};

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.append(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        map
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("6m0s"), Some(Duration::from_secs(360)));
        assert_eq!(parse_duration("20ms"), Some(Duration::from_millis(20)));
        assert_eq!(parse_duration("1.5s"), Some(Duration::from_millis(1500)));
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_duration("soon"), None);
        assert_eq!(parse_duration(""), None);
    }

    #[test]
    fn latest_header_wins() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let h = headers(&[("retry-after", "5"), ("x-ratelimit-reset-tokens", "1m0s")]);
        assert_eq!(parse_reset(&h, now), Some(now + Duration::from_secs(60)));
    }

    #[test]
    fn rfc3339_and_anthropic_reset_headers() {
        let t = parse_rfc3339("2026-10-22T10:05:00Z").unwrap();
        assert_eq!(t.duration_since(UNIX_EPOCH).unwrap().as_secs(), 1792663500);
        let frac = parse_rfc3339("2026-10-22T10:05:00.500Z").unwrap();
        assert_eq!(
            frac.duration_since(UNIX_EPOCH).unwrap().as_millis(),
            1792663500500
        );
        let tz = parse_rfc3339("2026-10-22T12:05:00+02:00").unwrap();
        assert_eq!(tz, t);
        assert_eq!(parse_rfc3339("not a date at all!!"), None);
        let h = headers(&[
            ("anthropic-ratelimit-tokens-reset", "2026-10-22T10:05:00Z"),
            ("anthropic-ratelimit-requests-reset", "2026-10-22T10:01:00Z"),
        ]);
        assert_eq!(parse_reset(&h, SystemTime::now()), Some(t));
    }

    #[test]
    fn gemini_retry_delay_forms() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let body = |d: &str| format!(r#"{{"error":{{"details":[{{"retryDelay":{d}}}]}}}}"#);
        assert_eq!(
            parse_body_retry_delay(&body(r#""15s""#), now),
            Some(now + Duration::from_secs(15))
        );
        assert_eq!(
            parse_body_retry_delay(&body(r#""1.5s""#), now),
            Some(now + Duration::from_millis(1500))
        );
        assert_eq!(
            parse_body_retry_delay(&body(r#"{"seconds":3,"nanos":0}"#), now),
            Some(now + Duration::from_secs(3))
        );
        assert_eq!(parse_body_retry_delay("{}", now), None);
    }

    #[test]
    fn stream_error_code_names() {
        assert_eq!(
            from_code_name("rate_limit_exceeded"),
            Some(ProviderError::RateLimited { reset: None })
        );
        assert_eq!(
            from_code_name("insufficient_quota"),
            Some(ProviderError::QuotaExhausted { reset: None })
        );
        assert_eq!(from_code_name("something_else"), None);
    }

    #[test]
    fn a_page_gives_its_title_or_nothing() {
        assert_eq!(one_line("<html><head><title>Bad gateway</title></head><body>x</body></html>"), "Bad gateway");
        assert_eq!(one_line("<!DOCTYPE html><html><body>down</body></html>"), "");
        assert_eq!(one_line("<body>down</body>"), "");
    }

    #[test]
    fn other_text_that_starts_with_an_angle_stays() {
        assert_eq!(one_line("<tool_use> block is invalid"), "<tool_use> block is invalid");
    }

    #[test]
    fn classification() {
        let now = SystemTime::now();
        let none = HeaderMap::new();
        assert_eq!(
            classify(StatusCode::UNAUTHORIZED, &none, "", now),
            ProviderError::Auth
        );
        assert_eq!(
            classify(StatusCode::BAD_GATEWAY, &none, "", now),
            ProviderError::Server { status: 502 }
        );
        assert_eq!(
            classify(
                StatusCode::BAD_REQUEST,
                &none,
                r#"{"error":{"code":"context_length_exceeded"}}"#,
                now
            ),
            ProviderError::ContextTooLong
        );
        assert_eq!(
            classify(
                StatusCode::TOO_MANY_REQUESTS,
                &none,
                r#"{"error":{"code":"insufficient_quota"}}"#,
                now
            ),
            ProviderError::QuotaExhausted { reset: None }
        );
        assert_eq!(
            classify(
                StatusCode::BAD_REQUEST,
                &none,
                r#"{"error":{"message":"bad tool"}}"#,
                now
            ),
            ProviderError::BadRequest {
                message: "bad tool".into()
            }
        );
    }
}
