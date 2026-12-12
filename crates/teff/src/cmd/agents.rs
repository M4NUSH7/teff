//! `teff agents trust [--status]` and `teff agents migrate [--dry-run]`: glue over the `teff-core` functions.

use std::io::{self, BufRead, IsTerminal, Write};
use std::process::ExitCode;

use clap::Subcommand;
use teff_core::agents::migrate;
use teff_core::agents::trust_cmd::{self, TrustIo};
use teff_core::config;

#[derive(Subcommand)]
pub enum AgentsCommand {
    /// Show what the project's agent files would widen and approve them
    Trust {
        /// Print the state and exit; never ask and never write
        #[arg(long)]
        status: bool,
    },
    /// Move the `[agents.name]` tables into agent files
    Migrate {
        /// Print what would move without writing
        #[arg(long)]
        dry_run: bool,
    },
}

/// Prompts and prints over the process's standard streams.
struct StdIo;

impl TrustIo for StdIo {
    fn is_terminal(&self) -> bool {
        io::stdin().is_terminal()
    }

    fn ask(&mut self, question: &str) -> Option<String> {
        print!("{question} ");
        io::stdout().flush().ok()?;
        let mut answer = String::new();
        match io::stdin().lock().read_line(&mut answer) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(answer.trim().to_string()),
        }
    }

    fn say(&mut self, line: &str) {
        println!("{line}");
    }
}

pub fn run(cmd: AgentsCommand) -> ExitCode {
    let launch = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("teff agents: cannot read the current folder: {e}");
            return ExitCode::FAILURE;
        }
    };
    let (home, project, library) = match config::locate(&launch) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("teff agents: {e}");
            return ExitCode::FAILURE;
        }
    };
    let code = match cmd {
        AgentsCommand::Trust { status } => trust_cmd::run(&mut StdIo, &library, &project, status),
        AgentsCommand::Migrate { dry_run } => {
            let report = migrate::run(home.root(), &project.root, dry_run);
            for line in &report.lines {
                println!("{line}");
            }
            report.code
        }
    };
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
