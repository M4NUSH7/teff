//! `parse_tasks`: the task file format of `/batch run`.

use teff_core::batch::input::{MAX_FILE_BYTES, MAX_TASKS, MAX_TASK_CHARS, TITLE_CHARS, parse_tasks, title};

fn tasks(text: &str) -> Vec<String> {
    parse_tasks(text).unwrap().tasks
}

#[test]
fn tasks_are_the_blocks_between_separator_lines() {
    let file = parse_tasks("first\nsecond line\n---\nsecond task\n---\nthird\n").unwrap();
    assert_eq!(file.shared, None);
    assert_eq!(file.tasks, vec!["first\nsecond line", "second task", "third"]);
}

#[test]
fn a_shared_block_is_the_prefix_and_not_a_task() {
    let file = parse_tasks("@shared\nYou review Rust.\nBe brief.\n---\nA\n---\nB").unwrap();
    assert_eq!(file.shared.as_deref(), Some("You review Rust.\nBe brief."));
    assert_eq!(file.tasks, vec!["A", "B"]);
    // `@shared` anywhere but the first line of the first block is task text
    let file = parse_tasks("A\n---\n@shared\nnot a prefix").unwrap();
    assert_eq!(file.shared, None);
    assert_eq!(file.tasks, vec!["A", "@shared\nnot a prefix"]);
    // an empty prefix is no prefix
    let file = parse_tasks("@shared\n---\nA").unwrap();
    assert_eq!(file.shared, None);
    assert_eq!(file.tasks, vec!["A"]);
}

#[test]
fn trailing_spaces_on_a_separator_are_allowed_but_other_text_is_not() {
    assert_eq!(tasks("A\n---   \nB\r\n---\r\nC"), vec!["A", "B", "C"]);
    assert_eq!(tasks("A\n----\nB"), vec!["A\n----\nB"]);
    assert_eq!(tasks("A\n--- x\nB"), vec!["A\n--- x\nB"]);
    assert_eq!(tasks("A\n ---\nB"), vec!["A\n ---\nB"]);
}

#[test]
fn empty_blocks_are_skipped() {
    assert_eq!(tasks("---\n\nA\n---\n   \n---\n---\nB\n---\n"), vec!["A", "B"]);
}

#[test]
fn a_file_with_no_task_is_an_error() {
    for text in ["", "   \n\n", "---\n---\n", "@shared\nonly a prefix", "@shared\nprefix\n---\n"] {
        let err = parse_tasks(text).unwrap_err();
        assert!(err.contains("no tasks"), "{text:?}: {err}");
    }
}

#[test]
fn more_than_a_hundred_tasks_is_an_error() {
    let at_limit: Vec<String> = (0..MAX_TASKS).map(|i| format!("task {i}")).collect();
    assert_eq!(tasks(&at_limit.join("\n---\n")).len(), MAX_TASKS);
    let over: Vec<String> = (0..=MAX_TASKS).map(|i| format!("task {i}")).collect();
    let err = parse_tasks(&over.join("\n---\n")).unwrap_err();
    assert!(err.contains("101"), "{err}");
}

#[test]
fn a_task_over_fifty_thousand_characters_is_an_error() {
    let ok = "é".repeat(MAX_TASK_CHARS);
    assert_eq!(tasks(&ok).len(), 1, "characters count, not bytes");
    let err = parse_tasks(&format!("short\n---\n{}", "x".repeat(MAX_TASK_CHARS + 1))).unwrap_err();
    assert!(err.contains("task 2"), "{err}");
}

#[test]
fn a_file_over_one_mebibyte_is_an_error() {
    let filler = "x".repeat(1000);
    let mut text = String::new();
    while text.len() <= MAX_FILE_BYTES {
        text.push_str(&filler);
        text.push_str("\n---\n");
    }
    let err = parse_tasks(&text).unwrap_err();
    assert!(err.contains("1 MiB"), "{err}");
}

#[test]
fn titles_are_the_first_non_empty_line_cut_to_eighty_characters() {
    assert_eq!(title("\n\n  Summarise the file  \nmore"), "Summarise the file");
    let long = "ä".repeat(200);
    assert_eq!(title(&long).chars().count(), TITLE_CHARS);
    assert_eq!(title(&format!("{long}\nnext")), "ä".repeat(TITLE_CHARS));
}
