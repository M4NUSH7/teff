//! `read`: ranges, the whole-file cap, pointers, shapers, blobs and binary files.

use crate::tools_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Method, ToolCx, ToolProvider};
use teff_core::tools::ReadShaper;
use tools_common::*;

#[tokio::test]
async fn tools_read_range_is_exact_and_numbered() {
    let env = Env::new();
    env.write("f.txt", &lines(10));
    let read = tool(&session_tools(&env), "read");
    let cx = env.cx("c1");

    let out = run(&read, json!({"path": "f.txt", "start_line": 3, "end_line": 5}), &cx).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content, "3\tline 3\n4\tline 4\n5\tline 5");
    // From a line to the end; an end past the file is clamped.
    let out = run(&read, json!({"path": "f.txt", "start_line": 9}), &cx).await;
    assert_eq!(out.content, "9\tline 9\n10\tline 10");
    let out = run(&read, json!({"path": "f.txt", "start_line": 10, "end_line": 99}), &cx).await;
    assert_eq!(out.content, "10\tline 10");
    // Past the end, or backwards: failed.
    assert_eq!(
        run(&read, json!({"path": "f.txt", "start_line": 11}), &cx).await.status,
        ToolStatus::Failed
    );
    assert_eq!(
        run(&read, json!({"path": "f.txt", "start_line": 5, "end_line": 4}), &cx).await.status,
        ToolStatus::Failed
    );
}

#[tokio::test]
async fn tools_read_ranges_are_never_pointed_or_counted() {
    let env = Env::new();
    env.write("f.txt", &lines(10));
    let read = tool(&session_tools(&env), "read");
    let r = json!({"path": "f.txt", "start_line": 1, "end_line": 2});
    for i in 0..3 {
        let out = run(&read, r.clone(), &env.cx(&format!("r{i}"))).await;
        assert_eq!(out.content, "1\tline 1\n2\tline 2");
        assert!(out.compression.is_none());
    }
    // Ranged reads did not use up the first whole read.
    let first = run(&read, json!({"path": "f.txt"}), &env.cx("w1")).await;
    assert!(first.content.starts_with("1\tline 1\n"));
}

#[tokio::test]
async fn tools_read_whole_file_is_capped_at_2000_lines_with_a_footer() {
    let env = Env::new();
    env.write("big.txt", &lines(2500));
    let read = tool(&session_tools(&env), "read");
    let out = run(&read, json!({"path": "big.txt"}), &env.cx("c1")).await;
    let body: Vec<&str> = out.content.lines().collect();
    assert_eq!(body.len(), 2001);
    assert_eq!(body[0], "1\tline 1");
    assert_eq!(body[1999], "2000\tline 2000");
    assert_eq!(body[2000], "[lines 1-2000 of 2500; read a range for more]");
    let rest = run(&read, json!({"path": "big.txt", "start_line": 2001, "end_line": 2002}), &env.cx("c2")).await;
    assert_eq!(rest.content, "2001\tline 2001\n2002\tline 2002");
}

#[tokio::test]
async fn tools_read_whole_file_is_capped_at_256_kib() {
    let env = Env::new();
    let wide = format!("{}\n", "x".repeat(1000));
    env.write("wide.txt", &wide.repeat(1000));
    let read = tool(&session_tools(&env), "read");
    let out = run(&read, json!({"path": "wide.txt"}), &env.cx("c1")).await;
    assert!(out.content.len() < 270 * 1024, "{}", out.content.len());
    assert!(out.content.contains("of 1000; read a range for more]"));
}

#[tokio::test]
async fn tools_read_second_unchanged_whole_read_is_a_pointer() {
    let env = Env::new();
    env.write("f.txt", &lines(50));
    let read = tool(&session_tools(&env), "read");
    let input = json!({"path": "f.txt"});

    let first = run(&read, input.clone(), &env.cx("c1")).await;
    assert!(first.compression.is_none());
    let size = first.content.len();

    let mut cx = env.cx("c2");
    cx.turn = 3;
    let second = run(&read, input.clone(), &cx).await;
    assert_eq!(second.content, "[unchanged since call c1 in turn 1; read a range to see lines]");
    let c = second.compression.expect("a pointer records its saving");
    assert_eq!(c.method, Method::Pointer);
    assert_eq!(c.bytes_before, std::fs::metadata(env.root.join("f.txt")).unwrap().len());
    assert_eq!(c.bytes_after as usize, second.content.len());
    assert!(c.bytes_after < c.bytes_before && size > second.content.len());

    // Still a pointer to the call that delivered the content.
    let third = run(&read, input, &env.cx("c3")).await;
    assert!(third.content.starts_with("[unchanged since call c1 in turn 1"));
}

#[tokio::test]
async fn tools_read_changed_content_resets_the_count() {
    let env = Env::new();
    env.write("f.txt", "a\nb\n");
    let read = tool(&session_tools(&env), "read");
    let input = json!({"path": "f.txt"});
    run(&read, input.clone(), &env.cx("c1")).await;
    assert!(run(&read, input.clone(), &env.cx("c2")).await.content.starts_with("[unchanged"));

    env.write("f.txt", "a\nb\nc\n");
    let after = run(&read, input.clone(), &env.cx("c3")).await;
    assert_eq!(after.content, "1\ta\n2\tb\n3\tc");
    let again = run(&read, input, &env.cx("c4")).await;
    assert!(again.content.starts_with("[unchanged since call c3"), "{}", again.content);
}

struct Outline(&'static str);

impl ReadShaper for Outline {
    fn shape(&self, _rel: &str, _content: &str, _cx: &ToolCx) -> Option<String> {
        Some(self.0.to_string())
    }
}

struct Panics;

impl ReadShaper for Panics {
    fn shape(&self, _rel: &str, _content: &str, _cx: &ToolCx) -> Option<String> {
        panic!("shaper bug");
    }
}

struct Counting(AtomicUsize);

impl ReadShaper for Counting {
    fn shape(&self, rel: &str, _content: &str, _cx: &ToolCx) -> Option<String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(format!("outline of {rel}"))
    }
}

#[tokio::test]
async fn tools_read_with_a_shaper_is_shaped_then_full_then_pointer() {
    let env = Env::new();
    env.write("src/big.rs", &lines(400));
    let provider = env.provider(env.no_rtk(), &[]);
    let counting = Arc::new(Counting(AtomicUsize::new(0)));
    provider.read_shaper(counting.clone());
    let read = tool(&provider.tools(&session_agent()), "read");
    let input = json!({"path": "src/big.rs"});
    let file_len = std::fs::metadata(env.root.join("src/big.rs")).unwrap().len();

    let first = run(&read, input.clone(), &env.cx("c1")).await;
    assert_eq!(first.content, "outline of src/big.rs");
    let c = first.compression.unwrap();
    assert_eq!((c.method, c.bytes_before, c.blob), (Method::Outline, file_len, None));
    assert_eq!(c.bytes_after as usize, first.content.len());

    let second = run(&read, input.clone(), &env.cx("c2")).await;
    assert!(second.content.starts_with("1\tline 1\n"), "k = 2 is the full file");
    assert!(second.compression.is_none());

    let third = run(&read, input, &env.cx("c3")).await;
    assert!(third.content.starts_with("[unchanged since call c2"), "{}", third.content);
    assert_eq!(counting.0.load(Ordering::SeqCst), 1, "only the first read is shaped");

    // A range is never shaped.
    let ranged = run(&read, json!({"path": "src/big.rs", "start_line": 1, "end_line": 1}), &env.cx("c4")).await;
    assert_eq!(ranged.content, "1\tline 1");
}

#[tokio::test]
async fn tools_read_shaper_result_must_be_at_most_half() {
    let env = Env::new();
    env.write("small.txt", "a\nb\nc\nd\n");
    let provider = env.provider(env.no_rtk(), &[]);
    // 6 bytes of a 8-byte file is not at most half.
    provider.read_shaper(Arc::new(Outline("outlin")));
    let read = tool(&provider.tools(&session_agent()), "read");
    let out = run(&read, json!({"path": "small.txt"}), &env.cx("c1")).await;
    assert_eq!(out.content, "1\ta\n2\tb\n3\tc\n4\td");
    assert!(out.compression.is_none());
    // The shaper's result was refused, so this is read 1 of an unshaped file: read 2 is a pointer.
    let again = run(&read, json!({"path": "small.txt"}), &env.cx("c2")).await;
    assert!(again.content.starts_with("[unchanged since call c1"));
}

#[tokio::test]
async fn tools_read_panicking_shaper_leaves_the_content() {
    let env = Env::new();
    env.write("f.txt", &lines(20));
    let provider = env.provider(env.no_rtk(), &[]);
    provider.read_shaper(Arc::new(Panics));
    let read = tool(&provider.tools(&session_agent()), "read");
    let out = run(&read, json!({"path": "f.txt"}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert!(out.content.starts_with("1\tline 1\n"));
    assert!(out.compression.is_none());
}

#[tokio::test]
async fn tools_read_reads_a_blob_by_its_hash() {
    let env = Env::new();
    let cx = env.cx("c1");
    let sha = cx.put_blob(lines(30).as_bytes()).unwrap();
    let read = tool(&session_tools(&env), "read");

    let whole = run(&read, json!({"blob": sha}), &cx).await;
    assert!(whole.content.starts_with("1\tline 1\n"));
    assert!(whole.content.ends_with("30\tline 30"));
    let ranged = run(&read, json!({"blob": sha, "start_line": 10, "end_line": 11}), &cx).await;
    assert_eq!(ranged.content, "10\tline 10\n11\tline 11");
    // Blob reads are not pointed.
    let again = run(&read, json!({"blob": sha}), &env.cx("c2")).await;
    assert!(again.content.starts_with("1\tline 1\n"));

    let unknown = run(&read, json!({"blob": "0".repeat(64)}), &cx).await;
    assert_eq!(unknown.status, ToolStatus::Failed);
    let bad = run(&read, json!({"blob": "nope"}), &cx).await;
    assert_eq!(bad.status, ToolStatus::Failed);
}

#[tokio::test]
async fn tools_read_binary_file_gets_a_notice() {
    let env = Env::new();
    let p = env.root.join("b.bin");
    std::fs::write(&p, [1u8, 2, 0, 3, 4]).unwrap();
    let read = tool(&session_tools(&env), "read");
    let out = run(&read, json!({"path": "b.bin"}), &env.cx("c1")).await;
    assert_eq!(out.content, "[binary file, 5 bytes]");
}

#[tokio::test]
async fn tools_read_non_utf8_is_lossy_and_missing_files_fail() {
    let env = Env::new();
    std::fs::write(env.root.join("l.txt"), [b'a', 0xff, b'b', b'\n']).unwrap();
    let read = tool(&session_tools(&env), "read");
    let out = run(&read, json!({"path": "l.txt"}), &env.cx("c1")).await;
    assert_eq!(out.content, "1\ta\u{fffd}b");
    assert_eq!(run(&read, json!({"path": "nope.txt"}), &env.cx("c2")).await.status, ToolStatus::Failed);
    assert!(read.actions(&json!({"path": "a", "blob": "b"}), &env.cx("c3")).is_err());
    assert!(read.actions(&json!({}), &env.cx("c3")).is_err());
}

#[test]
fn tools_read_action_is_one_read_of_the_absolute_path() {
    let env = Env::new();
    let read = tool(&session_tools(&env), "read");
    let actions = read.actions(&json!({"path": "src/a.rs"}), &env.cx("c1")).unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].kind, teff_core::tool::ActionKind::Read);
    assert_eq!(actions[0].paths, [env.root.join("src/a.rs")]);
}
