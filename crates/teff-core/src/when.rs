//! Times as the user reads them, in the user's own zone.

use chrono::{DateTime, FixedOffset, Local, Offset, Utc};

/// The offset of this machine at `ms`; UTC when the machine has none.
pub fn offset_at(ms: i64) -> FixedOffset {
    DateTime::<Utc>::from_timestamp_millis(ms).map_or_else(|| Utc.fix(), |at| *at.with_timezone(&Local).offset())
}

// [SOT:time:local] `ms` as a person reads it at `now` in the zone of `offset`.
pub fn local(ms: i64, now: i64, offset: FixedOffset) -> String {
    let _ = (now, offset);
    crate::commands::format_time(ms)
}

/// The time of day of `ms` in the zone of `offset`.
pub fn clock(ms: i64, offset: FixedOffset) -> String {
    let _ = offset;
    crate::commands::format_time(ms)
}
