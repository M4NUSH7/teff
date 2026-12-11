//! Inventory of the full-frame content scenarios, and the pinned inline test files.

use teff_core::sha::sha256_hex;

const SOURCE: &str = include_str!("full_content.rs");

const SCENARIOS: [&str; 20] = [
    "markdown_message_reflows_on_resize",
    "code_fence_header_follows_the_width",
    "stacked_diff_restacks_on_resize",
    "shell_run_rule_spans_the_width_after_resize",
    "masked_shell_keeps_the_hidden_label",
    "welcome_is_one_frame_at_every_width",
    "context_grid_keeps_one_hundred_cells",
    "slash_list_fits_at_four_widths",
    "skills_show_only_after_three_characters",
    "menu_table_fits_at_four_widths",
    "palette_opens_with_ctrl_p_and_closes_with_esc",
    "palette_lists_the_primaries",
    "palette_enter_sends_the_command",
    "scroll_pin_survives_a_resize",
    "find_reaches_a_match_across_a_resize",
    "copy_mode_copies_the_rows_on_screen",
    "agent_rows_and_strip_fit_the_width",
    "synchronized_output_wraps_every_frame",
    "resume_replay_shows_the_earlier_conversation",
    "exit_prints_the_transcript_to_the_normal_screen",
];

/// The text of `fn name(` up to the next closing brace at column 0.
fn body<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let rest = &source[source.find(&format!("fn {name}("))?..];
    Some(rest.find("\n}").map_or(rest, |end| &rest[..end]))
}

fn scenario(name: &str) -> &'static str {
    body(SOURCE, name).unwrap_or_else(|| panic!("full_content.rs has no fn {name}"))
}

#[test]
fn inventory_names_every_scenario() {
    let missing: Vec<&str> = SCENARIOS.into_iter().filter(|name| body(SOURCE, name).is_none()).collect();
    assert!(missing.is_empty(), "full_content.rs lacks {missing:?}");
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
        let resizes = name.contains("resize") || name.contains("reflows");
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
        ("markdown.rs", sha256_hex(include_bytes!("markdown.rs")), "396c17578183dfcdcc295b27e6336f4055038c2d61efef353530fa87b0278d9a"),
        ("transcript.rs", sha256_hex(include_bytes!("transcript.rs")), "b9ea1964481826898d65baf74be88cd42fac3754754103a62c519d7b416f2d0a"),
        ("welcome.rs", sha256_hex(include_bytes!("welcome.rs")), "32a97f0d8c7465be47a0be0fb4874baa224a3d66d54e0a9bebcb3bc83cdbdf2c"),
        ("context_grid.rs", sha256_hex(include_bytes!("context_grid.rs")), "774db5947979e0db941c5b3d033992982c58708b46f12dc2a28ad96a9d84340a"),
        ("shell_mode.rs", sha256_hex(include_bytes!("shell_mode.rs")), "da1b27aba2d91ed607c60056e0bb92699ed5e5b07d6aca173e1201b63d9842fa"),
        ("menu.rs", sha256_hex(include_bytes!("menu.rs")), "68227fd8ba85ccbd409043aec700a3e68cb854ddbb686b182d0cd196e79c99b9"),
        ("popup.rs", sha256_hex(include_bytes!("popup.rs")), "fbdd1e517d49cf01c3bde48bc662cb1a3eff588dc378c7596286b7c28c06d983"),
        ("ux.rs", sha256_hex(include_bytes!("ux.rs")), "94f9b70ececa591c63571d0731293bbe0b3f5fee9d66c1777b967ac4b87be3d9"),
        ("strip.rs", sha256_hex(include_bytes!("strip.rs")), "d4b47345dd35444c9b5e1708e8d49864c2b38bf31a64f99f450259d97fbe325a"),
        ("streaming.rs", sha256_hex(include_bytes!("streaming.rs")), "66cdc2ece7fd6ebe0c5a548475a44f610cae30e3f66e88449e2239a8c8b4cc9d"),
        ("messages.rs", sha256_hex(include_bytes!("messages.rs")), "03292706c5032991dd92e3629504a14babe24f101b3f1b6a800e2a0a604d7fda"),
        ("agents.rs", sha256_hex(include_bytes!("agents.rs")), "695c60cf51ab0d82bfe71c3997320dee9e16a0403e9d9fa677eca9978066a85b"),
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
        assert!(!SOURCE.contains(token), "full_content.rs contains {token}");
    }
}
