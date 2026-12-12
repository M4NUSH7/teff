//! Extra stages: a command or an agent that runs after a built-in point of the run.

use crate::config::Settings;
use crate::engine::Turn;
use crate::kernel::types::Size;

/// The built-in points a stage can follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    Plan,
    Work,
    Check,
    Verify,
}

impl Point {
    /// The point named by `text`, if it is one of the four.
    pub fn parse(text: &str) -> Option<Point> {
        let _ = text;
        unimplemented!("45-10: Point::parse")
    }

    pub fn as_str(self) -> &'static str {
        unimplemented!("45-10: Point::as_str")
    }
}

/// A checked `[[stage]]` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage {
    pub id: String,
    pub after: Point,
    pub run: Option<String>,
    pub agent: Option<String>,
    pub sizes: Vec<Size>,
    /// `gate = "block"`.
    pub block: bool,
    pub max_rounds: u32,
    pub timeout_ms: u64,
}

/// What the stages of one point amounted to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageOutcome {
    Passed,
    Advised(Vec<String>),
    Blocked { id: String, tail: String },
}

/// One refused field of one entry; `Display` is the message the loader prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageProblem {
    pub index: usize,
    pub key: String,
    pub found: String,
    pub accepted: String,
}

impl std::fmt::Display for StageProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let _ = f;
        unimplemented!("45-10: StageProblem::fmt")
    }
}

/// The field checks of every entry, in file order.
pub fn validate_entries(entries: &[toml::Table]) -> Vec<StageProblem> {
    let _ = entries;
    unimplemented!("45-10: stages::validate_entries")
}

/// The settings' stages, checked, or one message per problem.
pub fn declared(settings: &Settings) -> Result<Vec<Stage>, Vec<String>> {
    let _ = settings;
    unimplemented!("45-10: stages::declared")
}

/// Runs, in file order, the stages that follow `point` and apply to `size`.
pub async fn run_at(t: &Turn<'_>, point: Point, size: Size) -> StageOutcome {
    let _ = (t, point, size);
    unimplemented!("45-10: stages::run_at")
}
