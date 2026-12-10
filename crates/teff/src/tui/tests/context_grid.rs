use crate::transcript::Style;
use crate::tui::{
    context_grid::{self, Square},
    palette,
    theme::{DEPTHS, Depth},
};
use ratatui::style::{Color, Modifier};
use teff_core::protocol::{ContextCategory as C, ContextReport, ContextRow};

pub fn report() -> ContextReport {
    ContextReport {
        model: "fixture/model".into(),
        window: 100_000,
        used: 37_000,
        rows: C::ALL
            .into_iter()
            .enumerate()
            .map(|(i, category)| ContextRow {
                category,
                tokens: if i == 5 { 31_000 } else { 1_000 },
                note: match category {
                    C::Instructions => Some("TEFF.md, AGENTS.md".into()),
                    C::ToolResults => Some("8 stubbed".into()),
                    _ => None,
                },
            })
            .collect(),
        cached_prefix: 4_000,
        prefix: 8_000,
        compact_at: 0.8,
    }
}

#[test]
fn allocation_uses_largest_remainder_minimum_one_and_reserve() {
    let r = report();
    let cells = context_grid::squares(&r);
    for category in C::ALL {
        assert!(cells.contains(&Square::Used(category)));
    }
    assert_eq!(
        cells
            .iter()
            .filter(|s| matches!(s, Square::Used(_)))
            .count(),
        37
    );
    assert_eq!(cells.iter().filter(|s| **s == Square::Reserve).count(), 20);
    assert_eq!(cells.iter().filter(|s| **s == Square::Free).count(), 43);
    let mut r = r;
    r.used = 10_000;
    r.rows = vec![
        ContextRow {
            category: C::System,
            tokens: 1,
            note: None,
        },
        ContextRow {
            category: C::Tools,
            tokens: 2,
            note: None,
        },
        ContextRow {
            category: C::Messages,
            tokens: 3,
            note: None,
        },
    ];
    let cells = context_grid::squares(&r);
    assert_eq!(
        cells
            .iter()
            .filter(|s| **s == Square::Used(C::System))
            .count(),
        2
    );
    assert_eq!(
        cells
            .iter()
            .filter(|s| **s == Square::Used(C::Tools))
            .count(),
        3
    );
    assert_eq!(
        cells
            .iter()
            .filter(|s| **s == Square::Used(C::Messages))
            .count(),
        5
    );
    r.rows[0].tokens = 1;
    r.rows[1].tokens = 1;
    r.rows[2].tokens = 998;
    let cells = context_grid::squares(&r);
    assert_eq!(
        cells
            .iter()
            .filter(|s| **s == Square::Used(C::System))
            .count(),
        1
    );
    assert_eq!(
        cells
            .iter()
            .filter(|s| **s == Square::Used(C::Tools))
            .count(),
        1
    );
    assert_eq!(
        cells
            .iter()
            .filter(|s| **s == Square::Used(C::Messages))
            .count(),
        8
    );
}

#[test]
fn full_unknown_and_sub_percent_windows_keep_one_hundred_cells() {
    let mut r = report();
    r.used = 90_000;
    let cells = context_grid::squares(&r);
    assert_eq!(cells.iter().filter(|s| **s == Square::Reserve).count(), 10);
    assert!(!cells.contains(&Square::Free));
    r.used = 200_000;
    assert!(
        context_grid::squares(&r)
            .iter()
            .all(|s| matches!(s, Square::Used(_)))
    );
    r.window = 0;
    assert_eq!(context_grid::squares(&r), [Square::Free; 100]);
    let text: Vec<_> = context_grid::lines(&r, 80)
        .iter()
        .map(|l| l.text())
        .collect();
    assert!(text.last().unwrap().contains("context window unknown"));
    assert!(
        !text
            .iter()
            .any(|l| l.contains('□') && l.matches('□').count() > 1)
    );
    r.window = 100_000;
    r.used = 1;
    assert_eq!(
        context_grid::squares(&r)
            .iter()
            .filter(|s| matches!(s, Square::Used(_)))
            .count(),
        0
    );
}

#[test]
fn wide_and_narrow_legends_and_compaction_footer_follow_the_report() {
    let r = report();
    let wide = context_grid::lines(&r, 80);
    assert!(wide[1].text().contains("system prompt"));
    let narrow = context_grid::lines(&r, 59);
    assert!(!narrow[1].text().contains("system prompt"));
    assert!(narrow[11].text().contains("system prompt"));
    assert!(wide.iter().any(|l| l.text().contains("TEFF.md, AGENTS.md")));
    assert!(
        wide.last()
            .unwrap()
            .text()
            .contains("compaction in about 43.0k tokens")
    );
    let mut r = r;
    r.used = 90_000;
    assert!(
        context_grid::lines(&r, 80)
            .last()
            .unwrap()
            .text()
            .contains("compaction due")
    );
    for (n, text) in [
        (0, "0"),
        (999, "999"),
        (1000, "1.0k"),
        (3100, "3.1k"),
        (48500, "48.5k"),
        (99949, "99.9k"),
        (99950, "100k"),
        (99999, "100k"),
        (124000, "124k"),
        (999499, "999k"),
        (999500, "1.0M"),
        (999999, "1.0M"),
        (1000000, "1.0M"),
    ] {
        assert_eq!(context_grid::number(n), text);
    }
}

#[test]
fn categories_keep_their_colours_at_all_depths_and_letters_without_colour() {
    let r = report();
    let mono = context_grid::lines_at(&r, 80, Depth::None);
    let first_rows: String = mono.iter().skip(1).take(10).map(|l| l.text()).collect();
    for letter in ['S', 'T', 'I', 'V', 'M', 'G', 'R'] {
        assert!(first_rows.contains(letter));
    }
    for category in C::ALL {
        for depth in DEPTHS {
            let (fg, bg, modifier) = palette::resolve(Style::Ctx(category), depth);
            assert!(bg.is_none());
            if depth == Depth::None {
                assert!(fg.is_none());
                assert!(modifier.contains(Modifier::BOLD));
            } else {
                assert!(fg.is_some());
            }
        }
    }
    assert_eq!(
        palette::resolve(Style::Ctx(C::Tools), Depth::TrueColor).0,
        Some(Color::Rgb(0x3d, 0x7c, 0xff))
    );
}
