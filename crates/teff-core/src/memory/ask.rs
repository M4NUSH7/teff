//! The types of the memory ask path: a request, the packet that answers it and the trace of how (47-W2).

/// One question put to the memory pipeline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AskRequest {
    pub question: String,
    /// A tag, alias, path or phrase that narrows the question.
    pub scope: Option<String>,
    /// Only records at or after this time (ms).
    pub since: Option<i64>,
    /// Read every record instead of the keyword and tag candidates.
    pub exhaustive: bool,
}

/// How much the pipeline looked at and how much it kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    pub searched: usize,
    pub candidates: usize,
    pub passed: usize,
}

/// One record of a packet: its id, date and kind, how to cite it and the lines quoted from it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PacketItem {
    pub id: String,
    pub date: String,
    pub kind: String,
    pub cite: String,
    pub commit: Option<String>,
    pub lines: Vec<String>,
}

/// The records an answer is built from; `no_record` is set when none was found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Packet {
    pub items: Vec<PacketItem>,
    pub coverage: Coverage,
    pub no_record: bool,
}

/// The packet and its rendered text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AskAnswer {
    pub packet: Packet,
    pub text: String,
}

/// The ids each stage of the pipeline left: examined, gathered, passed by the sieve, kept by the passage check, in the packet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trace {
    pub searched: Vec<String>,
    pub candidates: Vec<String>,
    pub sieved: Vec<String>,
    pub kept: Vec<String>,
    pub in_packet: Vec<String>,
}

/// Answers a question from the project's records within a token budget.
pub trait AskPipeline: Send + Sync {
    fn ask(&self, req: &AskRequest, budget_tokens: usize) -> Result<AskAnswer, String>;
}
