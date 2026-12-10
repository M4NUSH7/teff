//! `teff mcp list | add | rm` (plan section 4): MCP server definitions in `config.toml`.

use std::io::Write;
use std::process::ExitCode;

use clap::Subcommand;
use teff_core::config;
use teff_core::mcp::{AddRequest, add_server, load_defs, remove_server, server_file};

#[derive(Subcommand)]
pub enum McpCommand {
    /// Every server with its source, state, transport and target
    List,
    /// Add a server to the global (default) or project config.toml
    Add {
        /// Server name (letters, digits, `-`, `_`)
        name: String,
        /// Start a stdio server with this command
        #[arg(long, conflicts_with = "url")]
        command: Option<String>,
        /// An argument for --command (repeatable)
        #[arg(long = "arg", allow_hyphen_values = true)]
        args: Vec<String>,
        /// Connect to a streamable HTTP server
        #[arg(long)]
        url: Option<String>,
        /// A static header, `K=V`; secrets as `${VAR}` (repeatable)
        #[arg(long = "header")]
        headers: Vec<String>,
        /// An environment variable for --command, `K=V`; secrets as `${VAR}` (repeatable)
        #[arg(long = "env")]
        env: Vec<String>,
        /// Write to the project's .teff/config.toml
        #[arg(long)]
        project: bool,
        /// Turn the server on (servers are off until enabled)
        #[arg(long)]
        enable: bool,
    },
    /// Remove a server after asking
    Rm {
        name: String,
        /// Remove it from the project's .teff/config.toml
        #[arg(long)]
        project: bool,
    },
}

fn pairs(what: &str, items: &[String]) -> Result<Vec<(String, String)>, String> {
    items
        .iter()
        .map(|i| {
            i.split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.to_string()))
                .filter(|(k, _)| !k.is_empty())
                .ok_or_else(|| format!("--{what} `{i}` is not K=V"))
        })
        .collect()
}

pub fn run(cmd: McpCommand) -> ExitCode {
    match run_inner(cmd) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("teff mcp: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_inner(cmd: McpCommand) -> Result<(), String> {
    let launch = std::env::current_dir().map_err(|e| format!("cannot read the current directory: {e}"))?;
    let (home, project, library) = config::locate(&launch).map_err(|e| e.to_string())?;
    match cmd {
        McpCommand::List => {
            let (settings, _) =
                config::load_with_sources(&home, &project, &library, &launch).map_err(|e| e.to_string())?;
            let (defs, warnings) = load_defs(&settings, &home, &project.root);
            for w in &warnings {
                eprintln!("warning: {w}");
            }
            if let config::TrustState::NeedsApproval { .. } = settings.trust {
                eprintln!("note: the project's .teff/ is not trusted; its servers are not listed");
            }
            if defs.is_empty() {
                println!("no mcp servers; add one with `teff mcp add <name> --command <cmd>`");
                return Ok(());
            }
            let rows: Vec<[String; 5]> = defs
                .iter()
                .map(|d| {
                    [
                        d.name.clone(),
                        d.kind.label().to_string(),
                        if d.enabled { "yes" } else { "no" }.to_string(),
                        d.transport().to_string(),
                        d.target(),
                    ]
                })
                .collect();
            let head = ["NAME", "SOURCE", "ENABLED", "TRANSPORT", "TARGET"];
            let width = |i: usize| rows.iter().map(|r| r[i].len()).chain([head[i].len()]).max().unwrap_or(0);
            let widths: Vec<usize> = (0..4).map(width).collect();
            let line = |cells: [&str; 5]| {
                let mut out = String::new();
                for (i, c) in cells.iter().enumerate() {
                    if i < 4 {
                        out.push_str(&format!("{c:<w$}  ", w = widths[i]));
                    } else {
                        out.push_str(c);
                    }
                }
                out
            };
            println!("{}", line(head));
            for r in &rows {
                println!("{}", line([&r[0], &r[1], &r[2], &r[3], &r[4]]));
            }
            Ok(())
        }
        McpCommand::Add {
            name,
            command,
            args,
            url,
            headers,
            env,
            project: in_project,
            enable,
        } => {
            let req = AddRequest {
                name: name.clone(),
                command,
                args,
                url,
                headers: pairs("header", &headers)?,
                env: pairs("env", &env)?,
                project: in_project,
                enable,
            };
            let path = add_server(&home, &project.root, &req)?;
            let state = if enable { "on" } else { "off until enabled (/mcp or --enable)" };
            println!("added mcp server {name} to {} ({state})", path.display());
            if in_project {
                println!("teff asks to trust the project's .teff/ again at the next start");
            }
            Ok(())
        }
        McpCommand::Rm { name, project: in_project } => {
            let Some(path) = server_file(&home, &project.root, &name, in_project) else {
                let file = if in_project { "the project's .teff/config.toml" } else { "the global config.toml" };
                return Err(format!("{file} defines no mcp server {name}"));
            };
            print!("remove mcp server '{name}' from {}? [y/N] ", path.display());
            let _ = std::io::stdout().flush();
            let mut answer = String::new();
            let yes = std::io::stdin().read_line(&mut answer).is_ok()
                && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
            if !yes {
                println!("cancelled");
                return Ok(());
            }
            let path = remove_server(&home, &project.root, &name, in_project)?;
            println!("removed mcp server {name} from {}", path.display());
            Ok(())
        }
    }
}
