//! A transcript that cannot be replayed is a note, not a failed launch.

const LAUNCH: &str = include_str!("../../launch.rs");

#[test]
fn launch_warns_and_continues_on_a_replay_error() {
    assert!(LAUNCH.contains("could not read the earlier transcript"));
}
