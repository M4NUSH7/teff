//! The cache-stable context layout (proposal 5.2). The request is built so that `tools` and
//! `system` never change mid-session, the history is append-only, and everything dynamic is
//! one trailing message that is never part of the history.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use teff_provider::{CacheBoundary, ChatRequest, Effort, Message, Part, Role as MsgRole, ToolSpec};

use crate::config;
use crate::protocol::{ContextCategory, OutputStyle, Role, SessionId};
use crate::tokens;

pub mod status;

// [SOT:prompt:harness-rules] The five harness lines, shared by both prompt files.
pub const EFFICIENT_PROMPT: &str = include_str!("prompts/efficient.md");
pub const DESCRIPTIVE_PROMPT: &str = include_str!("prompts/descriptive.md");

/// Block 1 for an output style.
pub fn system_prompt(style: OutputStyle) -> &'static str {
    match style {
        OutputStyle::Efficient => EFFICIENT_PROMPT,
        OutputStyle::Descriptive => DESCRIPTIVE_PROMPT,
    }
}

fn controlled_prompt(style: OutputStyle, output_rules: bool) -> String {
    let prompt = system_prompt(style);
    if output_rules {
        return prompt.trim_end().to_string();
    }
    let (intro, rest) = prompt.split_once("\n\nOutput rules:\n").expect("output rules block");
    let (rules, safety) = rest.split_once("\n\nTrust rules:\n").expect("trust rules block");
    let required = rules.lines().find(|line| line.starts_with("- Never cut errors")).unwrap_or("");
    format!("{intro}\n\n{required}\n\nTrust rules:\n{}", safety.trim_end())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PrefixSlot {
    /// Block 3.
    Session,
    /// Block 4.
    Project,
}

/// A contribution to block 3 or 4. Rendered at session open and on a prefix rebuild only.
pub trait PrefixPart: Send + Sync {
    fn slot(&self) -> PrefixSlot;
    /// Fixed table: block 3 has skills (10) and deferred tool names (20); block 4 has
    /// instructions (10) and source-of-truth keywords (20).
    fn order(&self) -> u16;
    fn render(&self, s: &SessionInfo) -> Option<String>;
    fn category(&self) -> ContextCategory {
        match (self.slot(), self.order()) {
            (_, 0..20) => ContextCategory::Instructions,
            (PrefixSlot::Project, _) => ContextCategory::Vocabulary,
            (PrefixSlot::Session, _) => ContextCategory::Tools,
        }
    }
}

/// The sections of block 6, in the order they are rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DynamicSection {
    Hooks,
    UserShell,
    Memories,
    Skills,
    Gate,
    Agents,
    Plan,
    Candidates,
    Reminder,
    Clock,
}

/// A contribution to block 6. Rendered once per turn, before the first call.
pub trait TurnPart: Send + Sync {
    fn section(&self) -> DynamicSection;
    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>>;
}

#[derive(Clone)]
pub struct SessionInfo {
    pub session: SessionId,
    pub role: Role,
    pub root: PathBuf,
    pub settings: Arc<config::Settings>,
    pub style: OutputStyle,
}

#[derive(Clone, Debug)]
pub struct TurnInfo {
    pub write_set: bool,
    pub session: SessionId,
    pub turn: u32,
    pub role: Role,
    pub prompt: String,
    pub context_used: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefixPiece {
    pub category: ContextCategory,
    pub tokens: u64,
}

/// Blocks 1 to 4. Never changes mid-session except by `Agent::rebuild_prefix`.
#[derive(Clone, Debug, PartialEq)]
pub struct Prefix {
    /// Block 1.
    pub system: String,
    /// Block 2, in definition order.
    pub tools: Vec<ToolSpec>,
    /// Block 3.
    pub session: String,
    /// Block 4.
    pub project: String,
    pub pieces: Vec<PrefixPiece>,
}

impl Prefix {
    /// Renders blocks 1, 3 and 4; the caller supplies block 2.
    pub fn build(
        parts: &[Arc<dyn PrefixPart>],
        s: &SessionInfo,
        tools: Vec<ToolSpec>,
    ) -> Prefix {
        let mut pieces = Vec::new();
        let mut render_slot = |slot: PrefixSlot| {
            let mut mine: Vec<&Arc<dyn PrefixPart>> =
                parts.iter().filter(|p| p.slot() == slot).collect();
            mine.sort_by_key(|p| p.order());
            mine.iter()
                .filter_map(|p| {
                    p.render(s).inspect(|text| {
                        if !text.is_empty() {
                            pieces.push(PrefixPiece {
                                category: p.category(),
                                tokens: tokens::count(text) as u64,
                            });
                        }
                    })
                })
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        Prefix {
            system: controlled_prompt(s.style, s.settings.config.harness.prompt.output_rules),
            tools,
            session: render_slot(PrefixSlot::Session),
            project: render_slot(PrefixSlot::Project),
            pieces,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RequestParams {
    pub model: String,
    pub max_output: Option<u32>,
    pub effort: Option<Effort>,
    pub parallel_tools: Option<bool>,
    pub session: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakdown {
    pub rows: Vec<(ContextCategory, u64)>,
    pub prefix: u64,
    pub stubs: u32,
}

#[derive(Clone, Debug)]
pub struct Context {
    prefix: Arc<Prefix>,
    history: Vec<Message>,
    dynamic: Vec<(DynamicSection, String)>,
    epoch: u32,
    harness: config::HarnessCell,
}

impl Context {
    pub fn new(prefix: Prefix) -> Self {
        Context {
            prefix: Arc::new(prefix),
            history: Vec::new(),
            dynamic: Vec::new(),
            epoch: 0,
            harness: config::HarnessCell::default(),
        }
    }

    pub fn prefix(&self) -> &Prefix {
        &self.prefix
    }

    pub fn set_harness(&mut self, harness: config::HarnessCell) {
        self.harness = harness;
    }

    fn section_enabled(&self, section: DynamicSection) -> bool {
        let harness = self.harness.get();
        match section {
            DynamicSection::Agents | DynamicSection::Clock => harness.prompt.turn_state,
            DynamicSection::Memories => harness.memory_inject && harness.prompt.memory,
            _ => true,
        }
    }

    /// Append-only history (block 5).
    pub fn push(&mut self, m: Message) {
        self.history.push(m);
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    /// Counts the same rendered text that enters the provider request, by source.
    pub fn breakdown(&self) -> Breakdown {
        use ContextCategory as C;
        let count = |text: &str| tokens::count(text) as u64;
        let mut rows: Vec<_> = C::ALL.into_iter().map(|category| (category, 0)).collect();
        let mut add = |category: C, value: u64| {
            rows.iter_mut()
                .find(|(c, _)| *c == category)
                .expect("known category")
                .1 += value;
        };
        let system_tokens = count(&self.prefix.system);
        let tool_tokens = self
            .prefix
            .tools
            .iter()
            .map(|tool| {
                count(&tool.name) + count(&tool.description) + count(&tool.schema.to_string())
            })
            .sum::<u64>();
        add(C::System, system_tokens);
        add(C::Tools, tool_tokens);
        for piece in &self.prefix.pieces {
            add(piece.category, piece.tokens);
        }
        let prefix = system_tokens + tool_tokens
            + self.prefix.pieces.iter().map(|p| p.tokens).sum::<u64>();
        let mut stubs = 0;
        for message in &self.history {
            for part in &message.parts {
                match part {
                    Part::ToolResult { content, .. } => {
                        add(C::ToolResults, count(content));
                        stubs += u32::from(content.starts_with("[stub:"));
                    }
                    Part::Text(text) => add(C::Messages, count(text)),
                    Part::Image(image) => add(C::Messages, teff_provider::image_tokens(image.width, image.height)),
                    Part::ToolCall { name, args, .. } => {
                        add(C::Messages, count(name) + count(&args.to_string()))
                    }
                    Part::Thinking { text, .. } => {
                        add(C::Messages, count(text.as_deref().unwrap_or("")))
                    }
                }
            }
        }
        for (section, text) in &self.dynamic {
            if !self.section_enabled(*section) {
                continue;
            }
            add(
                if *section == DynamicSection::Memories {
                    C::Memory
                } else {
                    C::Messages
                },
                count(text),
            );
        }
        Breakdown {
            rows,
            prefix,
            stubs,
        }
    }

    /// Block 6, replaced per call; sections render in their declared order.
    pub fn set_dynamic(&mut self, mut d: Vec<(DynamicSection, String)>) {
        d.sort_by_key(|(s, _)| *s);
        self.dynamic = d;
    }

    /// Swaps the prefix: one accepted cache miss. Used by `Agent::rebuild_prefix` only.
    pub fn replace_prefix(&mut self, prefix: Prefix) {
        self.prefix = Arc::new(prefix);
    }

    /// Compaction only; the epoch counts the rewrites.
    pub fn replace_history(&mut self, h: Vec<Message>) {
        self.history = h;
        self.epoch += 1;
    }

    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// `tools` = block 2; `system` = block 1, 3, 4 (empty ones omitted); `messages` = the
    /// history plus, when block 6 is non-empty, one trailing user message that is never
    /// pushed to the history.
    pub fn request(&self, p: &RequestParams) -> ChatRequest {
        let mut system = vec![Part::Text(self.prefix.system.clone())];
        for block in [&self.prefix.session, &self.prefix.project] {
            if !block.is_empty() {
                system.push(Part::Text(block.clone()));
            }
        }
        let mut messages = self.history.clone();
        let mut cache = vec![CacheBoundary::AfterTools, CacheBoundary::AfterSystem];
        if !messages.is_empty() {
            cache.push(CacheBoundary::AfterMessage(messages.len() - 1));
        }
        let dynamic: Vec<&str> = self
            .dynamic
            .iter()
            .filter(|(section, _)| self.section_enabled(*section))
            .map(|(_, t)| t.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        if !dynamic.is_empty() {
            messages.push(Message {
                role: MsgRole::User,
                parts: vec![Part::Text(dynamic.join("\n\n"))],
            });
        }
        ChatRequest {
            model: p.model.clone(),
            system,
            messages,
            tools: self.prefix.tools.clone(),
            cache,
            max_output: p.max_output,
            effort: p.effort,
            parallel_tools: p.parallel_tools,
            session: p.session.clone(),
            ..Default::default()
        }
    }
}

/// Block 4, order 10: the global `TEFF.md`, then the project file, each headed by its path.
pub struct InstructionsPart;

impl PrefixPart for InstructionsPart {
    fn slot(&self) -> PrefixSlot {
        PrefixSlot::Project
    }

    fn order(&self) -> u16 {
        10
    }

    fn render(&self, s: &SessionInfo) -> Option<String> {
        if !s.settings.config.harness.prompt.instructions {
            return None;
        }
        let i = &s.settings.instructions;
        let sections: Vec<String> = [&i.global, &i.project]
            .into_iter()
            .flatten()
            .map(|l| format!("# {}\n{}", l.path.display(), l.text.trim_end()))
            .collect();
        (!sections.is_empty()).then(|| sections.join("\n\n"))
    }
}

/// `YYYY-MM-DD` in UTC.
pub fn date_utc(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
    let (y, m, d) = civil(secs / 86_400);
    format!("{y:04}-{m:02}-{d:02}")
}

/// RFC 3339 in UTC, second precision.
pub fn rfc3339(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
    let (y, m, d) = civil(secs / 86_400);
    let rem = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date.
fn civil(days: u64) -> (i64, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date_utc(UNIX_EPOCH), "1970-01-01");
        let t = UNIX_EPOCH + Duration::from_secs(1_792_000_000);
        assert_eq!(rfc3339(t), "2026-10-14T17:46:40Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(date_utc(leap), "2000-02-29");
    }
}
