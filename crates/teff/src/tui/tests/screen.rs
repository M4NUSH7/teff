//! The echo of a sent prompt.

use teff_core::protocol::OutputStyle;

use super::*;
use crate::transcript::Style;
use crate::tui::app::App;
use crate::tui::ShellInfo;

fn info(prompt: Option<&str>) -> ShellInfo {
    ShellInfo {
        style: OutputStyle::Efficient,
        initial_prompt: prompt.map(str::to_owned),
        clear_on_start: false,
    }
}

#[test]
fn the_prompt_echo_has_the_primary_marker() {
    let mut app = App::new(&info(None));
    let out = app.submit("make it rotate".into());
    assert_eq!(texts(&out.lines), ["› make it rotate", ""]);
    assert_eq!(out.lines[0].spans[0].style, Style::Primary);
    assert_eq!(out.lines[0].spans[1].style, Style::Plain);
}
