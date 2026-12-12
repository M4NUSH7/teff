//! `teff workflow new|check|show|keys`: glue over the `teff-core` functions.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Subcommand;
use teff_core::config;
use teff_core::workflow::files_cmd;
use teff_core::workflow::show_cmd::{self, Format};

#[derive(Subcommand)]
pub enum WorkflowCommand {
    /// Write a workflow file that extends another one
    New {
        /// The new workflow's name
        name: String,
        /// The workflow it extends
        #[arg(long, default_value = "classic")]
        from: String,
        /// Write to the global folder instead of the project's
        #[arg(long)]
        global: bool,
    },
    /// Check workflow files and name every problem
    Check {
        /// One file; none checks every workflow file
        file: Option<PathBuf>,
    },
    /// Print the resolved workflow and the layer of each value
    Show,
    /// Print the key reference of the workflow and hooks keys
    Keys {
        /// Markdown (the default)
        #[arg(long, conflicts_with = "json")]
        md: bool,
        /// A JSON Schema for editor completion
        #[arg(long)]
        json: bool,
    },
}

fn exit(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

fn print_lines(lines: &[String]) {
    for line in lines {
        println!("{line}");
    }
}

pub fn run(cmd: WorkflowCommand) -> ExitCode {
    let launch = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("teff workflow: cannot read the current folder: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let WorkflowCommand::Keys { md, json } = &cmd {
        let text = show_cmd::keys(if *json && !*md { Format::Json } else { Format::Md });
        return match std::io::stdout().lock().write_all(text.as_bytes()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("teff workflow: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let (home, project, library) = match config::locate(&launch) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("teff workflow: {e}");
            return ExitCode::FAILURE;
        }
    };
    match cmd {
        WorkflowCommand::New { name, from, global } => {
            let report = files_cmd::new(&name, &from, global, home.root(), &project.root);
            print_lines(&report.lines);
            exit(report.code)
        }
        WorkflowCommand::Check { file } => {
            let report = files_cmd::check(file.as_deref(), home.root(), &project.root);
            print_lines(&report.lines);
            exit(report.code)
        }
        WorkflowCommand::Show => match config::load_with_sources(&home, &project, &library, &launch) {
            Ok((settings, sources)) => {
                for warning in &settings.warnings {
                    eprintln!("warning: {warning}");
                }
                let report = show_cmd::show(&settings, &sources);
                print_lines(&report.lines);
                exit(report.code)
            }
            Err(e) => {
                eprintln!("teff workflow: {e}");
                ExitCode::FAILURE
            }
        },
        WorkflowCommand::Keys { .. } => ExitCode::SUCCESS,
    }
}
