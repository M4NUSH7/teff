//! A failed replay load is one note block, never a line on stderr.

use crate::launch::replay_or_note;
use crate::tui::block::Block;
use crate::tui::replay::note;

fn texts(blocks: &[Block]) -> Vec<String> {
    blocks
        .iter()
        .map(|block| match block {
            Block::Lines(lines) => lines.iter().map(|line| line.text()).collect::<Vec<_>>().join("\n"),
            other => panic!("not a lines block: {other:?}"),
        })
        .collect()
}

#[test]
fn a_failed_load_is_one_note_block() {
    let blocks = replay_or_note::<&str>(Err("bad row"));
    assert_eq!(blocks.len(), 1);
    assert!(texts(&blocks)[0].contains("could not read the earlier transcript: bad row"), "{blocks:?}");
}

#[test]
fn a_good_load_is_returned_unchanged() {
    let loaded = vec![note("first"), note("second")];
    let blocks = replay_or_note::<&str>(Ok(loaded));
    assert_eq!(texts(&blocks), ["first", "second"]);
}
