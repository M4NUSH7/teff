//! The welcome box (ADR 0006 A.9, ADR 0007) and the git state it shows.

use std::path::Path;
use std::process::Command;

use crossterm::event::Event as CtEvent;
use ratatui::backend::TestBackend;
use teff_core::protocol::{PermissionMode, channel};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::transcript::Style;
use crate::tui::git::{self, GitState};
use crate::tui::welcome::{self, LOGO, Welcome};
use crate::tui::{Screen, ShellInfo, drive_with};

fn info() -> Welcome {
    Welcome {
        version: "0.3.1".into(),
        model: Some("anthropic/sonnet-5-5:thinking".into()),
        effort: Some("high".into()),
        cwd: r"E:\Builds\shop-api".into(),
        git: Some(GitState {
            branch: "feat/refresh-tokens".into(),
            ahead_behind: Some((2, 0)),
            changed: 3,
        }),
    }
}

fn rows(w: &Welcome, width: u16) -> Vec<String> {
    texts(&welcome::lines(w, width))
}

#[test]
fn the_logo_rows_are_the_text_rows() {
    let out = rows(&info(), 100);
    for r in &out {
        println!("{r}");
    }
    assert_eq!(
        out.len(),
        9,
        "top, blank, four rows, blank, bottom, blank line"
    );
    assert!(out[0].starts_with('╭') && out[0].ends_with('╮'));
    assert!(out[7].starts_with('╰') && out[7].ends_with('╯'));
    assert_eq!(out[8], "");
    // the wordmark: 3 rows, 19 columns, beside the first three text rows
    let logo: Vec<String> = out[2..5]
        .iter()
        .map(|r| r.chars().skip(3).take(19).collect())
        .collect();
    assert_eq!(logo, LOGO);
    assert!(LOGO.iter().all(|r| r.width() == 19));
    // the fourth text row has 19 spaces where a logo row would be
    assert_eq!(out[5].chars().skip(3).take(19).collect::<String>(), " ".repeat(19));
    // each text line sits on a logo line
    assert!(out[2].contains("Teff v0.3.1"));
    assert!(out[3].contains("sonnet-5-5 · thinking · effort high"));
    assert!(out[4].contains(r"E:\Builds\shop-api on feat/refresh-tokens ↑2 ↓0 · 3 changed"));
    assert!(out[5].contains("/help for commands · shift+tab to change mode"));
    let w = out[0].width();
    assert!(out[..8].iter().all(|r| r.width() == w), "{out:?}");
    assert!(w <= 100);
}

#[test]
fn the_box_is_primary_teff_bold_and_the_details_in_their_tokens() {
    let lines = welcome::lines(&info(), 100);
    let style_of = |text: &str| {
        lines
            .iter()
            .flat_map(|l| &l.spans)
            .find(|s| s.text.contains(text))
            .unwrap_or_else(|| panic!("no span {text:?}"))
            .style
    };
    assert_eq!(style_of("╭"), Style::Primary);
    assert_eq!(style_of(LOGO[0]), Style::LogoA);
    assert_eq!(style_of(LOGO[1]), Style::LogoB);
    assert_eq!(style_of(LOGO[2]), Style::LogoC);
    assert_eq!(style_of("Teff"), Style::Bold);
    assert_eq!(style_of("v0.3.1"), Style::Dim);
    assert_eq!(style_of("sonnet-5-5"), Style::Plain);
    assert_eq!(style_of(r"E:\Builds\shop-api"), Style::Path);
    assert_eq!(style_of("feat/refresh-tokens"), Style::Agent);
    assert_eq!(style_of("3 changed"), Style::Dim);
    assert_eq!(style_of("/help"), Style::Dim);
}

#[test]
fn a_narrow_terminal_stacks_the_text_under_the_logo_then_cuts_it() {
    // side by side needs the frame (6), the logo and its gap (22) and the longest text line
    let need = 6 + 22 + r"E:\Builds\shop-api on feat/refresh-tokens ↑2 ↓0 · 3 changed".width();
    assert!(
        rows(&info(), need as u16)[2].contains("Teff"),
        "side by side at {need}"
    );
    let stacked = rows(&info(), (need - 1) as u16);
    for r in &stacked {
        println!("{r}");
    }
    assert!(stacked.iter().all(|r| r.width() < need), "{stacked:?}");
    let logo_at = stacked.iter().position(|r| r.contains(LOGO[0])).unwrap();
    let title_at = stacked.iter().position(|r| r.contains("Teff")).unwrap();
    assert!(title_at > logo_at + 3, "the text is under the logo");
    assert!(!stacked[logo_at + 1].contains("sonnet"));

    let cut = rows(&info(), 30);
    assert!(cut.iter().all(|r| r.width() <= 30), "{cut:?}");
    assert_eq!(cut[0].width(), 30);
    assert!(cut.iter().any(|r| r.contains('…')), "{cut:?}");

    let tiny = rows(&info(), 12);
    assert!(tiny.iter().all(|r| r.width() <= 12), "{tiny:?}");
    assert!(
        !tiny[0].contains('╭'),
        "no frame below the minimum: {tiny:?}"
    );
    assert!(rows(&info(), 0).iter().all(String::is_empty));
}

#[test]
fn the_frame_spans_the_whole_terminal_width_with_no_upper_bound() {
    for width in [90u16, 100, 120, 160, 240] {
        let want = usize::from(width);
        let out = rows(&info(), width);
        assert_eq!(out[0].width(), want, "at {width}");
        assert!(out[..8].iter().all(|r| r.width() == want), "{out:?}");
        assert!(out[2].contains("Teff v0.3.1"), "content as before");
        // the inner width is the terminal less the two border columns and the padding on each side
        let inner = want - 2 - 2 * 2;
        let blank: String = std::iter::once('\u{2502}').chain(std::iter::repeat_n(' ', inner + 4)).chain(['\u{2502}']).collect();
        assert_eq!(out[1], blank, "at {width}");
    }
    // stacked, it spans the terminal too
    let out = rows(&info(), 60);
    assert!(
        out[..out.len() - 1].iter().all(|r| r.width() == 60),
        "{out:?}"
    );
}

#[test]
fn without_git_there_is_no_git_part() {
    let w = Welcome {
        git: None,
        ..info()
    };
    let out = rows(&w, 100);
    let place = out.iter().find(|r| r.contains("shop-api")).unwrap();
    assert!(!place.contains(" on "), "{place}");
    assert!(!out.iter().any(|r| r.contains('↑') || r.contains("changed")));
}

#[test]
fn a_clean_tree_with_no_base_shows_the_branch_alone() {
    let w = Welcome {
        git: Some(GitState {
            branch: "main".into(),
            ahead_behind: None,
            changed: 0,
        }),
        ..info()
    };
    let out = rows(&w, 100);
    assert!(out[4].contains(r"E:\Builds\shop-api on main "), "{out:?}");
    assert!(!out[4].contains('·'));
}

#[test]
fn without_a_model_the_box_says_how_to_set_one() {
    let w = Welcome {
        model: None,
        effort: None,
        ..info()
    };
    assert!(rows(&w, 100)[3].contains("no model - /model"));
    let plain = Welcome {
        model: Some("openrouter/qwen/qwen3-coder".into()),
        effort: None,
        ..info()
    };
    let out = rows(&plain, 100);
    assert!(out[3].contains("qwen3-coder"));
    assert!(!out[3].contains('·'), "no variant and no effort: {out:?}");
}

#[test]
fn the_home_folder_is_shortened_to_a_tilde() {
    let home = Path::new("/home/me");
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(welcome::tilde(Path::new("/home/me"), Some(home)), "~");
    assert_eq!(
        welcome::tilde(&home.join("code").join("p"), Some(home)),
        format!("~{sep}code{sep}p")
    );
    assert_eq!(
        welcome::tilde(Path::new("/srv/p"), Some(home)),
        Path::new("/srv/p").display().to_string()
    );
    assert_eq!(
        welcome::tilde(Path::new("/srv/p"), None),
        Path::new("/srv/p").display().to_string()
    );
}

#[test]
fn git_status_is_parsed_for_branch_upstream_and_changes() {
    let clean =
        "# branch.oid 0123\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +3 -0\n";
    assert_eq!(
        git::parse_status(clean),
        Some(GitState {
            branch: "main".into(),
            ahead_behind: Some((3, 0)),
            changed: 0
        })
    );
    let dirty = "# branch.oid 0123\n# branch.head (detached)\n1 .M N... 100644 100644 100644 a b src/a.rs\n? new.txt\n";
    assert_eq!(
        git::parse_status(dirty),
        Some(GitState {
            branch: "HEAD".into(),
            ahead_behind: None,
            changed: 2
        })
    );
    assert_eq!(git::parse_status(""), None);
    assert_eq!(git::parse_counts("4\t7\n"), Some((4, 7)));
    assert_eq!(git::parse_counts("x"), None);
}

fn git_in(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn git_is_read_from_a_real_repository_and_is_absent_outside_one() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("plain");
    std::fs::create_dir(&outside).unwrap();
    // a folder outside any repository (the temp dir is not inside this checkout)
    if git::read(&outside).is_some() {
        // the temp dir sits inside some repository on this machine; nothing to check
        return;
    }
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    if !git_in(&repo, &["init", "-q", "-b", "main"]) {
        // no git on PATH: `read` gives nothing, which is the no-git case
        assert_eq!(git::read(&repo), None);
        return;
    }
    std::fs::write(repo.join("a.txt"), "a").unwrap();
    assert!(git_in(&repo, &["add", "."]));
    assert!(git_in(&repo, &["commit", "-q", "-m", "one"]));
    assert!(git_in(&repo, &["checkout", "-q", "-b", "feat"]));
    std::fs::write(repo.join("b.txt"), "b").unwrap();
    assert!(git_in(&repo, &["add", "."]));
    assert!(git_in(&repo, &["commit", "-q", "-m", "two"]));
    assert_eq!(
        git::read(&repo),
        Some(GitState {
            branch: "feat".into(),
            ahead_behind: Some((1, 0)),
            changed: 0
        })
    );
    std::fs::write(repo.join("a.txt"), "changed").unwrap();
    std::fs::write(repo.join("c.txt"), "new").unwrap();
    assert_eq!(git::read(&repo).unwrap().changed, 2);
}

#[tokio::test(flavor = "current_thread")]
async fn the_box_is_printed_once_at_session_start() {
    let (front, engine) = channel(64);
    let (_keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(80, 24)).unwrap();
    for ev in [
        started_with(Some("anthropic/sonnet-5-5:thinking"), Some("medium")),
        started("shop-api", Some("feat/x"), PermissionMode::Manual),
    ] {
        engine.events.send(ev).await.unwrap();
    }
    drop(engine.events);
    let shell = ShellInfo {
        subagents_max: 3,
        style: teff_core::protocol::OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    };
    let template = Welcome {
        model: None,
        effort: None,
        ..info()
    };
    drive_with(&mut screen, front, shell, keys, Some(template))
        .await
        .unwrap();
    let rows = screen_rows(&screen.backend());
    assert_eq!(
        rows.iter().filter(|r| r.contains("Teff v0.3.1")).count(),
        1,
        "{rows:?}"
    );
    let last = rows.len();
    assert!(rows[last - 4].starts_with('╭'), "the input box is on the last rows: {rows:?}");
    let top = rows.iter().position(|r| r.starts_with('╭')).unwrap();
    assert_eq!(top, 0, "the welcome box is the first block of the stream, on row 1: {rows:?}");
    assert!(
        // at 80 columns the box is stacked: 12 rows and the blank line, rows 0 to 12
        rows[12..last - 4].iter().all(String::is_empty),
        "the gap sits between the box and the input: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("sonnet-5-5 · thinking · effort medium")),
        "{rows:?}"
    );
}
