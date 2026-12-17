//! The session commands whose logic is small: `/help` `/mode` `/output-style*` `/stats`
//! `/compact` `/handoff` `/clear` `/new` `/quit`.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::menu::{close_menu, complain, menu_key, menu_row, open_menu, say, say_lines};
use super::primaries::{self, Child, Primary};
use super::registry::{Command, CommandSpec, Registry};
use crate::engine::CommandCx;
use crate::protocol::{Menu, MenuAct, OutputStyle, PermissionMode};

/// The key of the per-project output style in `project_settings`.
pub const OUTPUT_STYLE_KEY: &str = "output_style";

/// Writes the handoff document. `09-context` puts a [`HandoffSlot`].
pub trait Handoff: Send + Sync {
    fn write<'a>(&'a self, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, Result<PathBuf, String>>;

    /// True: the engine runs the handoff as a task that needs no command context.
    fn beside_the_loop(&self) -> bool {
        false
    }
}

pub struct HandoffSlot(pub Arc<dyn Handoff>);

/// A command with no state of its own.
macro_rules! simple {
    ($ty:ident, $name:literal, $summary:literal, $usage:literal, |$args:ident, $cx:ident| $body:expr) => {
        simple!($ty, $name, $summary, $usage, [], |$args, $cx| $body);
    };
    ($ty:ident, $name:literal, $summary:literal, $usage:literal, [$($arg:literal),*], |$args:ident, $cx:ident| $body:expr) => {
        pub struct $ty {
            spec: CommandSpec,
        }

        impl Default for $ty {
            fn default() -> Self {
                $ty {
                    spec: CommandSpec::new($name, $summary, $usage).with_args(&[$($arg),*]),
                }
            }
        }

        impl Command for $ty {
            fn spec(&self) -> &CommandSpec {
                &self.spec
            }

            fn run<'a>(&'a self, $args: &'a str, $cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
                Box::pin(async move { $body })
            }
        }
    };
}

/// The keys `/help keys` lists: the key, then what it does.
const KEYS: [(&str, &str); 20] = [
    ("Enter", "send the message, or run the command picked in the / list"),
    ("Tab", "complete the command picked in the / list"),
    ("Up and Down", "move through the / list and the lines of the input"),
    ("Esc", "clear the input, or leave the focused agent"),
    ("shift+tab", "switch the permission mode"),
    ("!", "run a shell command as you, like !ls"),
    ("ctrl+c", "interrupt the turn; press twice to quit"),
    ("ctrl+d", "quit when the input is empty"),
    ("alt+enter", "start a new line in the input"),
    ("ctrl+t", "open the panel of agents, shell commands and sessions"),
    ("ctrl+p", "open the command palette"),
    ("ctrl+f", "find in the conversation"),
    ("ctrl+y", "copy from the conversation"),
    ("ctrl+o", "read the whole text of a row"),
    ("PageUp and PageDown", "scroll the conversation by a page"),
    ("Home and End", "jump to the start or the end of the conversation"),
    ("mouse wheel", "scroll the conversation"),
    ("shift + mouse", "select text with the terminal's own selection"),
    ("/", "list the commands; keep typing to narrow the list"),
    ("! ... &", "run a shell command in the background, like ! npm run dev &"),
];

/// What `/help NAME` prints for a primary: its children and its aliases.
fn primary_usage(p: &Primary, children: &[&Child]) -> String {
    let names: Vec<&str> = children.iter().map(|c| c.name).filter(|n| !primaries::is_user_only(n)).collect();
    let mut text = format!("/{}", p.name);
    if !names.is_empty() {
        text.push_str(&format!(" [{}]", names.join(" | ")));
    }
    text.push_str(&format!("  {}", p.summary));
    if !p.aliases.is_empty() {
        let aliases: Vec<String> = p.aliases.iter().map(|a| format!("/{a}")).collect();
        text.push_str(&format!("  (also {})", aliases.join(", ")));
    }
    text
}

/// The one line `/help NAME` prints, if NAME names something the help may show.
fn help_line(registry: &Registry, wanted: &str) -> Option<String> {
    let shown = registry.primaries();
    if let Some((first, rest)) = wanted.split_once(char::is_whitespace) {
        let (p, children) = shown.iter().find(|(p, _)| p.is_named(first))?;
        let c = children.iter().find(|c| c.name == rest.trim() && !primaries::is_user_only(c.name))?;
        return Some(format!("/{} {}  {}", p.name, c.name, registry.child_summary(c)));
    }
    if let Some((p, children)) = shown.iter().find(|(p, _)| p.is_named(wanted)) {
        return Some(primary_usage(p, children));
    }
    if primaries::is_user_only(wanted) {
        return None;
    }
    let spec = registry.find(wanted)?.spec().clone();
    let mut text = format!("{}  {}", spec.usage, spec.summary);
    if !spec.aliases.is_empty() {
        let aliases: Vec<String> = spec.aliases.iter().map(|a| format!("/{a}")).collect();
        text.push_str(&format!("  (also {})", aliases.join(", ")));
    }
    Some(text)
}

simple!(Help, "help", "List the commands, or show one's usage", "/help [command]", |args, cx| {
    let Some(registry) = cx.get::<Registry>() else {
        return;
    };
    let wanted = args.trim().trim_start_matches('/');
    if wanted == "keys" {
        let lines: Vec<String> = KEYS.iter().map(|(key, what)| format!("{key}  {what}")).collect();
        say_lines(cx, &lines).await;
        return;
    }
    if wanted.is_empty() || wanted == "commands" {
        let mut lines = Vec::new();
        for (p, children) in registry.primaries().into_iter().filter(|(p, _)| p.listed) {
            lines.push(format!("/{}  {}", p.name, p.summary));
            for c in children.iter().filter(|c| c.listed && !primaries::is_user_only(c.name)) {
                lines.push(format!("  /{} {}  {}", p.name, c.name, registry.child_summary(c)));
            }
        }
        lines.push("Every old command name still works; /help NAME shows one".into());
        say_lines(cx, &lines).await;
        return;
    }
    match help_line(&registry, wanted) {
        Some(text) => say(cx, &text),
        None => {
            let near: Vec<String> =
                registry.nearest(wanted).into_iter().filter(|n| !primaries::is_user_only(n)).collect();
            let hint = if near.is_empty() {
                String::new()
            } else {
                format!("; did you mean {}?", near.iter().map(|n| format!("/{n}")).collect::<Vec<_>>().join(", "))
            };
            complain(cx, &format!("unknown command /{wanted}{hint}"));
        }
    }
});

/// The mode's row of plan 27.1 in one line.
fn mode_row(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => "asks before anything that changes something",
        PermissionMode::Auto => "runs edits and routine commands inside the project; asks for deletion, anything outside the project and anything with an external effect",
        PermissionMode::Yolo => {
            "asks nothing inside the project; never deletes outside it or deletes a git branch"
        }
    }
}

simple!(Mode, "mode", "Show or set the permission mode", "/mode [manual|auto|yolo]", ["manual", "auto", "yolo"], |args, cx| {
    let arg = args.trim();
    if arg.is_empty() {
        let mode = cx.mode();
        say(cx, &format!("mode  {}  {}", mode.as_str(), mode_row(mode)));
        return;
    }
    let mode = match arg {
        "manual" => PermissionMode::Manual,
        "auto" => PermissionMode::Auto,
        "yolo" => PermissionMode::Yolo,
        other => {
            complain(cx, &format!("unknown mode `{other}`; usage: /mode [manual|auto|yolo]"));
            return;
        }
    };
    cx.set_mode(mode);
});

pub fn style_name(style: OutputStyle) -> &'static str {
    match style {
        OutputStyle::Efficient => "efficient",
        OutputStyle::Descriptive => "descriptive",
    }
}

/// Switches the session's style and stores it for the project.
fn apply_style(cx: &mut CommandCx<'_>, style: OutputStyle) {
    cx.set_style(style);
    let project = cx.project().id.clone();
    if let Err(e) = cx.library().set_setting(&project, OUTPUT_STYLE_KEY, style_name(style)) {
        complain(cx, &format!("the style is set for this session but not stored: {e}"));
        return;
    }
    say(cx, &format!("output style  {}", style_name(style)));
}

simple!(
    OutputStyleEfficient,
    "output-style-efficient",
    "Status lines and findings only",
    "/output-style-efficient",
    |_args, cx| apply_style(cx, OutputStyle::Efficient)
);

simple!(
    OutputStyleDescriptive,
    "output-style-descriptive",
    "Adds reasoning and gate evidence",
    "/output-style-descriptive",
    |_args, cx| apply_style(cx, OutputStyle::Descriptive)
);

const STYLE_MENU: &str = "output-style";

pub struct OutputStyleMenu {
    spec: CommandSpec,
}

impl Default for OutputStyleMenu {
    fn default() -> Self {
        OutputStyleMenu {
            spec: CommandSpec::new(
                "output-style",
                "Choose the output style",
                "/output-style [efficient|descriptive]",
            )
            .with_args(&["efficient", "descriptive"]),
        }
    }
}

impl Command for OutputStyleMenu {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match args.trim() {
                "" => {}
                "efficient" => return apply_style(cx, OutputStyle::Efficient),
                "descriptive" => return apply_style(cx, OutputStyle::Descriptive),
                other => {
                    return complain(
                        cx,
                        &format!("unknown style `{other}`; usage: {}", self.spec.usage),
                    );
                }
            }
            let current = cx.style();
            let rows = [
                (OutputStyle::Efficient, "status lines and findings only"),
                (OutputStyle::Descriptive, "adds reasoning and gate evidence"),
            ]
            .into_iter()
            .map(|(style, what)| {
                let mark = if style == current { "*" } else { "" };
                menu_row(
                    style_name(style),
                    vec![style_name(style).into(), what.into(), mark.into()],
                )
            })
            .collect();
            open_menu(
                cx,
                "output-style",
                Menu {
                    menu: STYLE_MENU.into(),
                    title: "Output style".into(),
                    columns: vec!["style".into(), "shows".into(), "current".into()],
                    rows,
                    keys: vec![menu_key("enter", "choose"), menu_key("esc", "close")],
                    footer: Some("stored for this project".into()),
                    selected: Some(style_name(current).into()),
                    ..Menu::default()
                },
            );
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.key != "enter" {
                return;
            }
            let style = match act.row.as_deref() {
                Some("efficient") => OutputStyle::Efficient,
                Some("descriptive") => OutputStyle::Descriptive,
                _ => return,
            };
            apply_style(cx, style);
            close_menu(cx, &act.menu);
        })
    }
}

simple!(Compact, "compact", "Compact the context now", "/compact", |_args, cx| {
    cx.request_compact();
});

simple!(HandoffCommand, "handoff", "Write a handoff document", "/handoff", |_args, cx| {
    let Some(slot) = cx.get::<HandoffSlot>() else {
        say(cx, "handoff needs the context lifecycle (09-context)");
        return;
    };
    let writer = slot.0.clone();
    match writer.write(cx).await {
        Ok(path) => say(cx, &crate::lifecycle::HandoffWriter::written(&path, cx.root(), None)),
        Err(e) => complain(cx, &crate::lifecycle::HandoffWriter::failed(&e)),
    }
});

simple!(Clear, "clear", "Start a fresh context", "/clear", |_args, cx| {
    cx.switch_session(None);
});

simple!(New, "new", "Start a fresh session", "/new", |_args, cx| {
    cx.switch_session(None);
});

simple!(Quit, "quit", "End the session", "/quit", |_args, cx| {
    cx.end();
});

/// The style stored for the project, when there is one.
pub fn stored_style(library: &teff_store::Library, project_id: &str) -> Option<OutputStyle> {
    let text = library.setting(project_id, OUTPUT_STYLE_KEY).ok().flatten()?;
    serde_json::from_value(serde_json::Value::String(text)).ok()
}
