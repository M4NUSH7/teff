//! The status phrases of the working indicator (ADR 0008 A.1): short gerund phrases that rotate
//! every [`EVERY`] while a turn runs, starting at a random one each turn. No model call.

use std::time::Duration;

/// How long one phrase shows.
pub const EVERY: Duration = Duration::from_secs(3);

pub const PHRASES: [&str; 48] = [
    "Untangling threads",
    "Connecting dots",
    "Herding bytes",
    "Sharpening pencils",
    "Weighing options",
    "Tidying loose ends",
    "Chasing edge cases",
    "Reading between the lines",
    "Stacking bricks",
    "Folding paper planes",
    "Counting semicolons",
    "Polishing brackets",
    "Mapping the maze",
    "Brewing ideas",
    "Sorting the pieces",
    "Tracing the wires",
    "Lining things up",
    "Turning it over",
    "Following the breadcrumbs",
    "Measuring twice",
    "Sweeping the corners",
    "Testing the waters",
    "Warming up the engine",
    "Rounding up the facts",
    "Knitting it together",
    "Dusting off the shelves",
    "Checking the map",
    "Shuffling the cards",
    "Tuning the strings",
    "Planting the seeds",
    "Weaving the pattern",
    "Sifting the sand",
    "Balancing the books",
    "Drawing the blueprint",
    "Oiling the gears",
    "Gathering the threads",
    "Steering the ship",
    "Kneading the dough",
    "Lighting the lamps",
    "Raking the leaves",
    "Charting the course",
    "Fitting the puzzle",
    "Smoothing the edges",
    "Watering the plants",
    "Setting the table",
    "Climbing the ladder",
    "Fetching the tools",
    "Squaring the corners",
];

/// Steps between consecutive phrases; shares no factor with the list's length, so a turn walks
/// every phrase before one repeats.
const STRIDE: usize = 7;

/// The phrase `elapsed` into a turn whose random start is `seed`.
pub fn at(seed: u64, elapsed: Duration) -> &'static str {
    let step = (elapsed.as_millis() / EVERY.as_millis()) as usize;
    let start = (seed % PHRASES.len() as u64) as usize;
    PHRASES[(start + step * STRIDE) % PHRASES.len()]
}

/// A random start for a turn, from the clock (no dependency for randomness).
pub fn seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    // spread the low bits of the clock over the list
    u64::from(nanos).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32
}
