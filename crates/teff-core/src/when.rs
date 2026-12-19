//! Times as the user reads them, in the user's own zone.

use chrono::{DateTime, Datelike, FixedOffset, Local, Offset, SecondsFormat, Utc};

/// The offset of this machine at `ms`; UTC when the machine has none.
pub fn offset_at(ms: i64) -> FixedOffset {
    DateTime::<Utc>::from_timestamp_millis(ms).map_or_else(|| Utc.fix(), |at| *at.with_timezone(&Local).offset())
}

/// The current time in unix milliseconds.
pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// `ms` as a date-time in the zone of `offset`; the epoch when `ms` is out of range.
fn zoned(ms: i64, offset: FixedOffset) -> DateTime<FixedOffset> {
    DateTime::<Utc>::from_timestamp_millis(ms).unwrap_or_default().with_timezone(&offset)
}

/// The day of `ms` as a person says it: `today`, `yesterday`, `12 Dec`, `12 Dec 2025`.
pub fn day(ms: i64, now: i64, offset: FixedOffset) -> String {
    let (at, today) = (zoned(ms, offset), zoned(now, offset));
    let (date, current) = (at.date_naive(), today.date_naive());
    if date == current {
        "today".to_string()
    } else if current.pred_opt() == Some(date) {
        "yesterday".to_string()
    } else if date.year() == current.year() {
        format!("{} {}", date.day(), at.format("%b"))
    } else {
        format!("{} {} {}", date.day(), at.format("%b"), date.year())
    }
}

// [SOT:time:local] `ms` as a person reads it at `now` in the zone of `offset`.
pub fn local(ms: i64, now: i64, offset: FixedOffset) -> String {
    let label = day(ms, now, offset);
    if label == "today" { format!("today {}", clock(ms, offset)) } else { label }
}

/// The time of day of `ms` in the zone of `offset`.
pub fn clock(ms: i64, offset: FixedOffset) -> String {
    zoned(ms, offset).format("%H:%M").to_string()
}

/// `ms` as `local` reads it on this machine, now.
pub fn local_now(ms: i64) -> String {
    local(ms, now_ms(), offset_at(ms))
}

/// Whole seconds from `now` (unix ms) until the RFC 3339 time `text`; `None` when it is not one.
pub fn seconds_until(text: &str, now: i64) -> Option<i64> {
    DateTime::parse_from_rfc3339(text).ok().map(|at| (at.timestamp_millis() - now).div_euclid(1000))
}

/// An RFC 3339 time with the offset of this machine; a text that is not one stays as it is.
pub fn rfc3339_local(text: &str) -> String {
    match DateTime::parse_from_rfc3339(text) {
        Ok(at) => at.with_timezone(&offset_at(at.timestamp_millis())).to_rfc3339_opts(SecondsFormat::Secs, false),
        Err(_) => text.to_string(),
    }
}
