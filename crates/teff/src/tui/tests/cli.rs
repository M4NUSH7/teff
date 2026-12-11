//! The command line arms of the front ends.

use clap::Parser;

use crate::{Cli, Command, ProjectsCmd};

fn parse(args: &[&str]) -> Cli {
    Cli::try_parse_from(std::iter::once("teff").chain(args.iter().copied()))
        .unwrap_or_else(|e| panic!("{args:?}: {e}"))
}

#[test]
fn bare_teff_opens_the_tui() {
    let cli = parse(&[]);
    assert!(cli.command.is_none() && cli.prompt.is_none() && !cli.yolo);
}

#[test]
fn a_bare_positional_is_the_first_prompt() {
    let cli = parse(&["fix the build"]);
    assert!(cli.command.is_none());
    assert_eq!(cli.prompt.as_deref(), Some("fix the build"));
}

#[test]
fn yolo_is_a_global_flag() {
    assert!(parse(&["--yolo"]).yolo);
    assert!(parse(&["--yolo", "a prompt"]).yolo);
    assert!(parse(&["run", "--yolo", "x"]).yolo);
    assert!(parse(&["--yolo", "run", "x"]).yolo);
    assert!(parse(&["projects", "open", "shop", "--yolo"]).yolo);
}

#[test]
fn run_takes_a_prompt() {
    match parse(&["run", "list the files"]).command {
        Some(Command::Run { prompt, .. }) => assert_eq!(prompt.as_deref(), Some("list the files")),
        _ => panic!("not a run command"),
    }
}

#[test]
fn run_takes_repeated_images_and_no_other_command_does() {
    match parse(&["run", "--image", "a.png", "--image", "b.png", "look"]).command {
        Some(Command::Run { images, prompt, .. }) => {
            assert_eq!((images.len(), prompt.as_deref()), (2, Some("look")));
        }
        _ => panic!("not a run command"),
    }
    assert!(Cli::try_parse_from(["teff", "--image", "a.png", "doctor"]).is_err());
    assert!(Cli::try_parse_from(["teff", "doctor", "--image", "a.png"]).is_err());
}

#[test]
fn projects_open_is_ours_and_the_rest_are_unchanged() {
    assert!(matches!(
        parse(&["projects", "open", "shop"]).command,
        Some(Command::Projects(ProjectsCmd::Open { name })) if name == "shop"
    ));
    assert!(matches!(
        parse(&["projects", "list"]).command,
        Some(Command::Projects(ProjectsCmd::Other(_)))
    ));
    assert!(matches!(parse(&["doctor"]).command, Some(Command::Doctor { deep: false })));
}
