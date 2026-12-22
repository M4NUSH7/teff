//! The `teff` binary: argument parsing, TUI and headless runner.

mod cmd;
mod commands_bin;
mod commands_creds;
mod commands_decision;
#[path = "cmd/provider.rs"]
mod provider_cmd;
#[path = "cmd/mcp.rs"]
mod mcp_cmd;
mod diff;
pub mod fetch;
mod headless;
mod launch;
pub mod release;
mod rtk_update;
mod transcript;
mod tui;
#[cfg(test)]
mod tests44;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use teff_core::config::TeffHome;
use teff_store::Library;

#[derive(Parser)]
#[command(
    name = "teff",
    version,
    about = "Token-efficiency-first agent CLI",
    subcommand_precedence_over_arg = true
)]
struct Cli {
    /// Start in yolo mode (nothing inside the project asks; the first time in each project asks to confirm, so confirm in a session before a headless run)
    #[arg(long, global = true)]
    yolo: bool,
    /// Override one setting for this run only (`key=value`, repeatable; never written)
    #[arg(long = "set", global = true, value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// Open the TUI and send this prompt
    prompt: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Show settings with their source, or set one
    #[command(args_conflicts_with_subcommands = true)]
    Config {
        /// Dotted key; `workflow.<path>` addresses the workflow file
        key: Option<String>,
        /// New value, validated before it is written
        value: Option<String>,
        /// Write to the project's .teff/ instead of the global file
        #[arg(long)]
        project: bool,
        /// Show the layer and file each value came from
        #[arg(long)]
        origin: bool,
        #[command(subcommand)]
        sub: Option<cmd::config::Sub>,
    },
    /// First-run setup of RTK and configuration
    Setup {
        /// Install from an offline folder of pre-downloaded files
        #[arg(long)]
        offline: Option<PathBuf>,
    },
    /// Check binary, layout, config, trust, RTK, and git
    Doctor {
        /// Accepted, no effect (kept so existing scripts still run)
        #[arg(long)]
        deep: bool,
    },
    /// Self-update against GitHub releases
    Update {
        /// Check for new versions without modifying the binary
        #[arg(long)]
        check: bool,
    },
    /// Remove teff installation and RTK
    Uninstall,
    /// Manage project library registry and exports
    #[command(subcommand)]
    Projects(ProjectsCmd),
    /// Add, check, list and remove model providers
    #[command(subcommand)]
    Provider(provider_cmd::ProviderCommand),
    /// List, add and remove MCP servers
    #[command(subcommand)]
    Mcp(mcp_cmd::McpCommand),
    /// Export or import the project's memories
    #[command(subcommand)]
    Memory(cmd::memory::MemoryCommand),
    /// Manage unit worktrees of wave plans
    #[command(subcommand)]
    Worktrees(cmd::worktrees::WorktreesCommand),
    /// Trust the project's skills
    #[command(subcommand)]
    Skills(cmd::skills::SkillsCommand),
    /// Approve the project's agent files
    #[command(subcommand)]
    Agents(cmd::agents::AgentsCommand),
    /// Create, check and show workflow files, and print the key reference
    #[command(subcommand)]
    Workflow(cmd::workflow::WorkflowCommand),
    /// Rebuild the project's code index
    Index,
    /// Teach the model this codebase: index, summary, vocabulary
    Init,
    /// Set up this project: .teff config, git policy, permissions, vocabulary, trust
    InitTeff {
        /// Pin the project's .teff/ as approved
        #[arg(long)]
        yes: bool,
    },
    /// Replay the recorded compression fixtures
    Bench {
        /// Fixture folder (default: benchmarks/replay, found upward from here)
        #[arg(long)]
        fixtures: Option<PathBuf>,
        /// Run the live task set using configured models
        #[arg(long)]
        live: bool,
        /// List benchmark arms and the component checklist
        #[arg(long, conflicts_with = "live")]
        list_arms: bool,
        /// Accept the live benchmark's price estimate
        #[arg(long, requires = "live")]
        yes: bool,
        /// Repetitions per task and arm
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        runs: Option<u32>,
        /// Permit models without a catalogue price
        #[arg(long, requires = "live")]
        allow_unpriced: bool,
        /// Comma-separated live arms
        #[arg(long, value_delimiter = ',', value_parser = clap::builder::PossibleValuesParser::new(teff_core::bench_arms::Arm::EVERY.into_iter().map(|arm| arm.id()).chain(std::iter::once("output"))))]
        arms: Vec<String>,
        /// Print the live run plan without starting sessions or writing results
        #[arg(long, requires = "live")]
        dry_run: bool,
        /// Keep the first N tasks in file name order
        #[arg(long, requires = "live", value_parser = clap::value_parser!(u32).range(1..))]
        max_tasks: Option<u32>,
        /// Resume a report or its JSON record
        #[arg(long, requires = "live", conflicts_with = "max_tasks")]
        resume: Option<PathBuf>,
        /// After the arms, run the same tasks through the other harness this file describes
        #[arg(long, value_name = "FILE", requires = "live", conflicts_with_all = ["resume", "dry_run"])]
        harness: Option<PathBuf>,
    },
    /// Run a prompt to completion and print the transcript
    Run {
        /// Attach an image file (png, jpeg, gif or webp); repeatable
        #[arg(long = "image", value_name = "PATH")]
        images: Vec<PathBuf>,
        /// Continue the project's latest unfinished kernel run; takes no prompt
        #[arg(long)]
        resume: bool,
        /// What to do
        #[arg(required_unless_present = "resume")]
        prompt: Option<String>,
    },
    /// Reopen the project's latest session, or the one with this id
    Resume {
        /// Session id, or a prefix that names one
        id: Option<String>,
    },
    /// Export the gate's answers as fine-tuning data
    #[command(subcommand)]
    Gate(cmd::gate::GateCommand),
    /// Timeline and summary of a session and its children
    Trace {
        session: Option<String>,
        #[arg(long, conflicts_with = "json")]
        md: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        out: Option<PathBuf>,
        /// Who made a commit: run, agent, orchestrator session and decision
        #[arg(long, value_name = "SHA")]
        commit: Option<String>,
        /// Only this agent's rows (display id such as `W-A12F`)
        #[arg(long)]
        agent: Option<String>,
    },
    /// Spend, cache, calls and speed of a session, a project or all projects
    Stats {
        /// Whose numbers (default: project)
        #[arg(long, value_parser = ["session", "project", "all"])]
        scope: Option<String>,
        /// Which time span, not for a session (default: all)
        #[arg(long, value_parser = ["today", "7d", "30d", "all"])]
        window: Option<String>,
        /// A registered project's name or id; the current project when left out
        #[arg(long)]
        project: Option<String>,
        /// With `--scope session`: a session id; the project's latest when left out
        #[arg(long)]
        session: Option<String>,
        /// The numbers and every call as JSON, as the TUI's export
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ProjectsCmd {
    /// Open the TUI in a registered project's directory
    Open {
        /// Project name or id
        name: String,
    },
    #[command(flatten)]
    Other(cmd::projects::ProjectsCommand),
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start the async runtime")
        .block_on(future)
}

fn open_tui(dir: &std::path::Path, prompt: Option<String>, yolo: bool) -> ExitCode {
    open_tui_resuming(dir, prompt, yolo, None)
}

/// Loads the tokenizer table on its own thread, so a session does not wait for it before the first frame.
fn warm_tokenizer() {
    std::thread::spawn(|| teff_core::tokens::count("a"));
}

fn open_tui_resuming(
    dir: &std::path::Path,
    prompt: Option<String>,
    yolo: bool,
    resume: Option<cmd::resume::Which>,
) -> ExitCode {
    warm_tokenizer();
    // without a terminal nothing is asked: `interactive` refuses
    if launch::on_terminal() {
        cmd::skills::prompt_untrusted(dir);
    }
    match block_on(launch::interactive(dir, prompt, yolo, resume)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error  {e}");
            ExitCode::FAILURE
        }
    }
}

fn open_project(name: &str, yolo: bool) -> ExitCode {
    let found = TeffHome::resolve()
        .map_err(|e| e.to_string())
        .and_then(|home| Library::open(&home).map_err(|e| e.to_string()))
        .and_then(|library| library.get(name).map_err(|e| e.to_string()));
    match found {
        Ok(Some(row)) => open_tui(&row.path, None, yolo),
        Ok(None) => {
            eprintln!("error  no project named {name}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("error  {e}");
            ExitCode::FAILURE
        }
    }
}

fn launch_dir() -> Result<PathBuf, ExitCode> {
    std::env::current_dir().map_err(|e| {
        eprintln!("error  cannot read the current directory: {e}");
        ExitCode::FAILURE
    })
}

fn parse_set(raw: &[String]) -> Result<Vec<(String, String)>, String> {
    raw.iter()
        .map(|s| match s.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_string(), v.to_string())),
            _ => Err(s.clone()),
        })
        .collect()
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let yolo = cli.yolo;
    // W18 seam: `--set` pairs become the session layer (20/01 reads them).
    match parse_set(&cli.set) {
        Ok(pairs) => {
            // [SOT:config:set-check] Every --set pair is checked before any subcommand runs.
            for (key, value) in &pairs {
                if let Err(message) = teff_core::config::check_value(key, value) {
                    eprintln!("error  {message}");
                    return ExitCode::from(2);
                }
            }
            teff_core::config::layers::set_session_overrides(pairs);
        }
        Err(bad) => {
            eprintln!("error  --set needs key=value, got `{bad}`");
            return ExitCode::from(2);
        }
    }
    match cli.command {
        Some(Command::Config {
            key,
            value,
            project,
            origin,
            sub,
        }) => cmd::config::run(key.as_deref(), value.as_deref(), project, origin, sub),
        Some(Command::Setup { offline }) => cmd::setup::run(offline.as_deref()),
        Some(Command::Doctor { deep }) => cmd::doctor::run(deep),
        Some(Command::Update { check }) => cmd::update::run(check),
        Some(Command::Uninstall) => cmd::uninstall::run(),
        Some(Command::Projects(ProjectsCmd::Open { name })) => open_project(&name, yolo),
        Some(Command::Projects(ProjectsCmd::Other(cmd))) => cmd::projects::run(cmd),
        Some(Command::Provider(cmd)) => provider_cmd::run(cmd),
        Some(Command::Mcp(cmd)) => mcp_cmd::run(cmd),
        Some(Command::Memory(cmd)) => cmd::memory::run(cmd),
        Some(Command::Worktrees(cmd)) => cmd::worktrees::run(cmd),
        Some(Command::Skills(cmd)) => cmd::skills::run(cmd),
        Some(Command::Agents(cmd)) => cmd::agents::run(cmd),
        Some(Command::Workflow(cmd)) => cmd::workflow::run(cmd),
        Some(Command::Index) => cmd::index::run(),
        Some(Command::Init) => cmd::init::run(),
        Some(Command::InitTeff { yes }) => cmd::init_teff::run(yes),
        Some(Command::Bench { fixtures, live, list_arms, yes, runs, allow_unpriced, arms, dry_run, max_tasks, resume, harness }) =>
            cmd::bench::run(cmd::bench::LiveArgs { fixtures, live, list_arms, yes, runs, allow_unpriced, arms, dry_run, max_tasks, resume, harness }),
        Some(Command::Run { resume: true, prompt: Some(_), .. }) => {
            eprintln!("error  --resume takes no prompt");
            ExitCode::from(2)
        }
        Some(Command::Run { images, resume, prompt }) => match launch_dir() {
            // Only `--resume` gets here without a prompt.
            Ok(dir) => match headless::prepare(&images, prompt.as_deref().unwrap_or(teff_core::kernel::resume::RESUME_PROMPT)) {
                Ok((prompt, images)) => ExitCode::from({
                    warm_tokenizer();
                    cmd::skills::warn_untrusted(&dir);
                    u8::try_from(block_on(launch::headless(&dir, prompt, images, yolo, resume))).unwrap_or(1)
                }),
                Err(e) => {
                    eprintln!("error  {e}");
                    ExitCode::from(2)
                }
            },
            Err(code) => code,
        },
        Some(Command::Resume { id }) => match launch_dir() {
            Ok(dir) => open_tui_resuming(
                &dir,
                None,
                yolo,
                Some(cmd::resume::Which::from_arg(id.as_deref())),
            ),
            Err(code) => code,
        },
        Some(Command::Gate(cmd)) => cmd::gate::run(cmd),
        Some(Command::Stats { scope, window, project, session, json }) => {
            cmd::stats::run(&cmd::stats::Args { scope, window, project, session, json })
        }
        Some(Command::Trace { session, md, json, out, commit, agent }) => {
            cmd::trace::run(&cmd::trace::Args { session, md, json, out, commit, agent })
        }
        None => match launch_dir() {
            Ok(dir) => open_tui(&dir, cli.prompt, yolo),
            Err(code) => code,
        },
    }
}
