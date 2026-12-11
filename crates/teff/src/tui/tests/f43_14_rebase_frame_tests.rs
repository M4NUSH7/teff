//! Inventory of the full-frame frame and resize scenarios, and the pinned inline test files.

use teff_core::sha::sha256_hex;

const SOURCE: &str = include_str!("full_frame.rs");

const SCENARIOS: [&str; 18] = [
    "header_is_row_one_at_four_widths",
    "footer_is_the_last_row_at_four_widths",
    "prompt_box_sits_above_the_footer_at_four_widths",
    "transcript_fills_from_row_two_down",
    "plan_17_sample_renders_line_for_line",
    "resize_between_frames_relays_out",
    "resize_keeps_every_block_once",
    "resize_never_grows_the_scrollback",
    "below_the_floor_and_back_keeps_the_transcript",
    "typing_and_enter_send_the_prompt",
    "ctrl_c_twice_shuts_down",
    "long_line_wraps_at_the_terminal_width_and_rewraps",
    "windows_path_renders_byte_for_byte",
    "input_rows_follow_the_height",
    "approval_prompt_shows_the_question_and_keys",
    "running_tool_shows_above_the_prompt",
    "sidebar_shows_from_120_and_not_below",
    "status_rows_never_pass_the_right_edge",
];

/// The text of `fn name(` up to the next closing brace at column 0.
fn body<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let rest = &source[source.find(&format!("fn {name}("))?..];
    Some(rest.find("\n}").map_or(rest, |end| &rest[..end]))
}

fn scenario(name: &str) -> &'static str {
    body(SOURCE, name).unwrap_or_else(|| panic!("full_frame.rs has no fn {name}"))
}

#[test]
fn inventory_names_every_scenario() {
    let missing: Vec<&str> = SCENARIOS.into_iter().filter(|name| body(SOURCE, name).is_none()).collect();
    assert!(missing.is_empty(), "full_frame.rs lacks {missing:?}");
}

#[test]
fn every_scenario_uses_the_four_sizes() {
    for name in SCENARIOS {
        assert!(scenario(name).contains("WIDTHS"), "{name} does not use WIDTHS");
    }
}

#[test]
fn resize_scenarios_resize_between_frames() {
    for name in SCENARIOS {
        let resizes = name.contains("resize") || name.ends_with("relays_out");
        let text = scenario(name);
        if resizes {
            assert!(text.contains(".resize("), "{name} never resizes");
            assert!(text.matches(".draw()").count() >= 2, "{name} draws fewer than twice");
        }
    }
}

#[test]
fn inline_test_files_are_unchanged() {
    let pinned = [
        ("layout.rs", sha256_hex(include_bytes!("layout.rs")), "24945d1429290448a72d7eacd6b633a2a408032b4ec9505efc75e9a44563d553"),
        ("pinned.rs", sha256_hex(include_bytes!("pinned.rs")), "3ae95cd9f4802d1f88e483df94f525e6b2a90a9b3f3bef823d629eaefe446e4c"),
        ("resize.rs", sha256_hex(include_bytes!("resize.rs")), "f8c3a06d5b30a81d31e3e63d3c32521afcfdc925fb9b0598e1f84839826a4990"),
        ("screen.rs", sha256_hex(include_bytes!("screen.rs")), "210914a55f32091bd723668cbc2269d085f9c890c088e325e721a1955c95751d"),
        ("vt.rs", sha256_hex(include_bytes!("vt.rs")), "7116ab99d5d3aa79806a8b25308c5a3a4863039dd1d9d0ee7ed8653f3473bcf3"),
        ("term.rs", sha256_hex(include_bytes!("term.rs")), "ab00c9e34a459e02cebbf5f4bdba58de027a55e51685e4a55f482604d443037c"),
    ];
    for (file, found, want) in pinned {
        assert_eq!(found, want, "{file} changed");
    }
}

#[test]
fn no_scenario_is_ignored_or_sleeps() {
    for name in SCENARIOS {
        scenario(name);
    }
    for token in ["#[ignore", "sleep(", "Instant::now()"] {
        assert!(!SOURCE.contains(token), "full_frame.rs contains {token}");
    }
}
