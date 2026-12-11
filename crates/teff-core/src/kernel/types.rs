//! The shared types of the run kernel.

// [SOT:kernel:types] Shared enums and structs of the kernel (seam S1).

/// How much machinery a request gets; promoted, never demoted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Size {
    Small,
    Medium,
    Large,
}

impl Size {
    pub fn as_str(self) -> &'static str {
        match self {
            Size::Small => "small",
            Size::Medium => "medium",
            Size::Large => "large",
        }
    }

    pub fn parse(text: &str) -> Option<Size> {
        match text {
            "small" => Some(Size::Small),
            "medium" => Some(Size::Medium),
            "large" => Some(Size::Large),
            _ => None,
        }
    }
}

/// The step of a run the kernel is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    Plan,
    Work,
    Check,
    Verify,
    Checkpoint,
    Done,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Plan => "plan",
            Stage::Work => "work",
            Stage::Check => "check",
            Stage::Verify => "verify",
            Stage::Checkpoint => "checkpoint",
            Stage::Done => "done",
        }
    }

    pub fn parse(text: &str) -> Option<Stage> {
        match text {
            "plan" => Some(Stage::Plan),
            "work" => Some(Stage::Work),
            "check" => Some(Stage::Check),
            "verify" => Some(Stage::Verify),
            "checkpoint" => Some(Stage::Checkpoint),
            "done" => Some(Stage::Done),
            _ => None,
        }
    }
}

/// Why a run stopped to wait for a person.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PauseReason {
    Budget,
    CheckFailed,
    VerifyRounds,
    ContextTooLong,
    Failure,
}

impl PauseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            PauseReason::Budget => "budget",
            PauseReason::CheckFailed => "check_failed",
            PauseReason::VerifyRounds => "verify_rounds",
            PauseReason::ContextTooLong => "context_too_long",
            PauseReason::Failure => "failure",
        }
    }

    pub fn parse(text: &str) -> Option<PauseReason> {
        match text {
            "budget" => Some(PauseReason::Budget),
            "check_failed" => Some(PauseReason::CheckFailed),
            "verify_rounds" => Some(PauseReason::VerifyRounds),
            "context_too_long" => Some(PauseReason::ContextTooLong),
            "failure" => Some(PauseReason::Failure),
            _ => None,
        }
    }
}

/// How serious a verifier finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    Blocker,
    Major,
    Minor,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Blocker => "blocker",
            Severity::Major => "major",
            Severity::Minor => "minor",
        }
    }

    pub fn parse(text: &str) -> Option<Severity> {
        match text {
            "blocker" => Some(Severity::Blocker),
            "major" => Some(Severity::Major),
            "minor" => Some(Severity::Minor),
            _ => None,
        }
    }
}

/// One claim of a verifier about a line of the diff, with its proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub file: String,
    pub line: u32,
    pub claim: String,
    pub evidence: String,
}

/// One unit of a plan: a goal, the files it may write and the commands that accept it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Milestone {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub write_set: Vec<String>,
    pub commands: Vec<String>,
    pub done: bool,
}

/// The saved state of one run; the table is `kernel_state`.
#[derive(Clone, Debug, PartialEq)]
pub struct KernelState {
    pub session: String,
    pub size: Size,
    pub stage: Stage,
    pub milestone: u32,
    pub milestones: u32,
    pub check_round: u32,
    pub verify_round: u32,
    pub budget_spent_usd: f64,
    pub lease: Option<String>,
    pub paused: Option<PauseReason>,
    pub plan_path: Option<String>,
    pub last_checkpoint: Option<String>,
    pub seq: i64,
}

/// What the check stage found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    Passed,
    Failed { tail: String },
    Pause { reason: PauseReason, text: String },
}

/// What the verify stage found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyOutcome {
    Approved { minor: Vec<Finding> },
    Findings(Vec<Finding>),
    Pause { reason: PauseReason, open: Vec<Finding> },
}

/// Whether a new test fails without the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertOutcome {
    Failing,
    NotFailing { files: Vec<String> },
    Skipped(String),
}

/// What the work stage did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkDone {
    pub files_written: usize,
}

/// What a checkpoint keeps of one milestone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRecord {
    pub milestone: u32,
    pub commit: Option<String>,
    pub evidence_ids: Vec<String>,
    pub minor: Vec<Finding>,
    pub rejected: Vec<String>,
    pub note: String,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Finished,
    Paused(PauseReason),
    Cancelled,
}
