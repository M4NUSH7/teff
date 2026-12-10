//! Markdown and code colour.

use crate::transcript::{Lang, Span, Style, Tok};
use crate::tui::{highlight, markdown};

fn lines(src: &str) -> Vec<Vec<Span>> {
    markdown::render(src)
}

fn flat(src: &str) -> Vec<String> {
    lines(src)
        .iter()
        .map(|l| l.iter().map(|s| s.text.as_str()).collect())
        .collect()
}

fn styles_of(line: &[Span], text: &str) -> Vec<Style> {
    line.iter()
        .filter(|s| s.text.contains(text))
        .map(|s| s.style)
        .collect()
}

#[test]
fn headings_and_emphasis_are_bold() {
    let out = lines("# Title\n\nsome **strong** and *slanted* words");
    assert_eq!(
        flat("# Title\n\nsome **strong** and *slanted* words"),
        ["Title", "", "some strong and slanted words"]
    );
    assert_eq!(styles_of(&out[0], "Title"), [Style::Bold]);
    assert_eq!(styles_of(&out[2], "strong"), [Style::Bold]);
    assert_eq!(styles_of(&out[2], "slanted"), [Style::Bold]);
    assert_eq!(styles_of(&out[2], "some"), [Style::Plain]);
}

#[test]
fn inline_code_uses_the_code_style() {
    let out = lines("call `parse()` now");
    assert_eq!(styles_of(&out[0], "parse()"), [Style::Code(None)]);
}

#[test]
fn lists_use_dashes_and_indent_when_nested() {
    let src = "- one\n- two\n  - inner\n- three\n";
    assert_eq!(flat(src), ["- one", "- two", "  - inner", "- three"]);
    let ordered = "1. first\n2. second\n";
    assert_eq!(flat(ordered), ["1. first", "2. second"]);
}

#[test]
fn block_quotes_are_dim() {
    let out = lines("> careful here\n");
    assert_eq!(flat("> careful here\n"), ["> careful here"]);
    assert_eq!(styles_of(&out[0], "careful"), [Style::Dim]);
}

#[test]
fn links_are_text_followed_by_a_dim_url() {
    let out = lines("see [the docs](https://example.com/docs) please");
    assert_eq!(
        flat("see [the docs](https://example.com/docs) please"),
        ["see the docs (https://example.com/docs) please"]
    );
    assert_eq!(styles_of(&out[0], "https://example.com/docs"), [Style::Dim]);
    assert_eq!(styles_of(&out[0], "the docs"), [Style::Plain]);
}

#[test]
fn paths_in_plain_text_get_the_path_style() {
    let out = lines("fix src/auth/refresh.ts:42 first");
    assert_eq!(styles_of(&out[0], "src/auth/refresh.ts:42"), [Style::Path]);
}

#[test]
fn paragraphs_are_separated_by_one_blank_line() {
    assert_eq!(
        flat("one\n\ntwo\n\n\nthree"),
        ["one", "", "two", "", "three"]
    );
}

#[test]
fn a_rust_block_is_highlighted() {
    let src = "```rust\nfn main() {\n    let s = \"hi\"; // note\n}\n```\n";
    let out = lines(src);
    assert_eq!(out.len(), 4, "the header, then three lines");
    assert!(
        out[1]
            .iter()
            .any(|s| s.text == "fn" && s.style == Style::Tok(Tok::Keyword))
    );
    assert!(
        out[1]
            .iter()
            .any(|s| s.text == "main" && s.style == Style::Tok(Tok::Function))
    );
    assert!(
        out[2]
            .iter()
            .any(|s| s.text == "\"hi\"" && s.style == Style::Tok(Tok::String))
    );
    assert!(
        out[2]
            .iter()
            .any(|s| s.text.starts_with("//") && s.style == Style::Tok(Tok::Comment))
    );
    // the variable and the punctuation stay uncoloured
    assert!(
        out[2]
            .iter()
            .filter(|s| s.text.contains('=') || s.text.contains(';'))
            .all(|s| s.style == Style::Code(Some(Lang::Rust))),
        "{:?}",
        out[2]
    );
}

#[test]
fn attributes_macros_and_fields_have_their_tokens() {
    let src = "```rust\n#[derive(Debug)]\nstruct P { n: u8 }\nfn f(p: P) { println!(\"{}\", p.n); }\n```\n";
    let out = lines(src);
    let all: Vec<&Span> = out.iter().flatten().collect();
    for tok in [Tok::Attribute, Tok::Property, Tok::Type] {
        assert!(
            all.iter().any(|s| s.style == Style::Tok(tok)),
            "no {tok:?} in {all:?}"
        );
    }
    assert!(
        all.iter()
            .any(|s| s.text.contains("println") && s.style == Style::Tok(Tok::Attribute)),
        "a macro is an attribute token: {all:?}"
    );
}

#[test]
fn a_code_block_has_a_faint_edge_and_a_header_with_its_file_and_language() {
    let out = markdown::render_at("```rust src/auth/refresh.rs\nfn f() {}\n```\n", 40);
    let header: String = out[0].iter().map(|s| s.text.as_str()).collect();
    assert_eq!(
        header.chars().count(),
        40,
        "the language sits at the right edge: {header:?}"
    );
    assert!(header.starts_with("\u{2502} src/auth/refresh.rs"));
    assert!(header.ends_with("rust"));
    assert_eq!(out[0][0].style, Style::Faint);
    assert_eq!(styles_of(&out[0], "src/auth/refresh.rs"), [Style::Path]);
    assert_eq!(styles_of(&out[0], "rust"), [Style::Dim]);
    assert_eq!(out[1][0].text, "\u{2502} ");
    assert_eq!(out[1][0].style, Style::Faint);
    // `lang:file` works too, and a bare fence has no header
    let colon = flat("```py:jobs/cleanup.py\nx = 1\n```\n");
    assert!(colon[0].starts_with("\u{2502} jobs/cleanup.py") && colon[0].ends_with("py"));
    assert_eq!(flat("```\nno info\n```\n"), ["\u{2502} no info"]);
    // inside a list the edge follows the item's indent
    let listed = flat("- item\n\n  ```\n  x\n  ```\n");
    assert!(listed.iter().any(|l| l == "  \u{2502} x"), "{listed:?}");
}

#[test]
fn inline_code_is_a_function_token_and_prose_is_plain() {
    let out = lines("call `rotate` now");
    assert_eq!(styles_of(&out[0], "rotate"), [Style::Code(None)]);
    assert_eq!(styles_of(&out[0], "call"), [Style::Plain]);
}

#[test]
fn every_grammar_colours_a_keyword_and_a_string() {
    let cases = [
        (Lang::Rust, "fn f() { let s = \"x\"; }"),
        (Lang::TypeScript, "function f(): string { return \"x\"; }"),
        (Lang::Tsx, "function f() { return <div>{\"x\"}</div>; }"),
        (Lang::JavaScript, "function f() { return \"x\"; }"),
        (Lang::Python, "def f():\n    return \"x\"\n"),
        (Lang::Go, "func f() string { return \"x\" }"),
    ];
    for (lang, src) in cases {
        let out =
            highlight::highlight(lang, src);
        let all: Vec<&Span> = out.iter().flatten().collect();
        assert!(
            all.iter().any(|s| s.style == Style::Tok(Tok::Keyword)),
            "{lang:?} has no keyword: {all:?}"
        );
        assert!(
            all.iter().any(|s| s.style == Style::Tok(Tok::String)),
            "{lang:?} has no string: {all:?}"
        );
        let rejoined: String = out
            .iter()
            .map(|l| l.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(rejoined.trim_end(), src.trim_end(), "{lang:?} lost text");
    }
}

#[test]
fn fence_info_strings_pick_the_grammar() {
    for (info, lang) in [
        ("rust", Some(Lang::Rust)),
        ("rs", Some(Lang::Rust)),
        ("ts", Some(Lang::TypeScript)),
        ("typescript", Some(Lang::TypeScript)),
        ("tsx", Some(Lang::Tsx)),
        ("js", Some(Lang::JavaScript)),
        ("javascript", Some(Lang::JavaScript)),
        ("jsx", Some(Lang::JavaScript)),
        ("py", Some(Lang::Python)),
        ("python", Some(Lang::Python)),
        ("go", Some(Lang::Go)),
        ("rust,ignore", Some(Lang::Rust)),
        ("bash", Some(Lang::Bash)),
        ("", None),
    ] {
        assert_eq!(Lang::from_info(info), lang, "{info:?}");
    }
}

#[test]
fn bash_has_a_grammar_and_a_bare_fence_keeps_uncoloured_text_on_the_edge() {
    let out = lines("```bash\nls -la\necho hi\n```\n");
    assert_eq!(out.len(), 3, "the header, then two lines");
    for line in &out[1..] {
        assert_eq!(line[0].style, Style::Faint);
        assert!(
            line[1..]
                .iter()
                .all(|s| matches!(s.style, Style::Code(Some(Lang::Bash)) | Style::Tok(_))),
            "{line:?}"
        );
    }
    let plain = lines("```\nno info\n```\n");
    assert_eq!(plain[0].last().unwrap().style, Style::CodeText);
}

#[test]
fn code_text_is_not_lost_or_reindented() {
    let src = "```python\nif x:\n    y = 1\n```\n";
    assert_eq!(flat(src)[1..], ["\u{2502} if x:", "\u{2502}     y = 1"]);
}

const WIN_PATH: &str = r"E:\Builds\teff-e2e\.teff\workflow.json";

#[test]
fn a_windows_path_keeps_every_backslash() {
    let src = format!(r"wrote {WIN_PATH}");
    let out = lines(&src);
    assert_eq!(flat(&src), [src.as_str()]);
    assert_eq!(styles_of(&out[0], WIN_PATH), [Style::Path]);
    // also inside emphasis, a list and with a line suffix
    assert_eq!(
        flat(&format!("- **saved** {WIN_PATH}:12 now")),
        [format!("- saved {WIN_PATH}:12 now")]
    );
}

#[test]
fn a_backslash_outside_a_path_still_escapes_punctuation() {
    assert_eq!(
        flat(r"a \*star\* and C:\dir\a\.b"),
        [r"a *star* and C:\dir\a.b"]
    );
    assert_eq!(
        flat(r"keep \*this\* not bold, see C:\x\.teff\a.toml"),
        [r"keep *this* not bold, see C:\x\.teff\a.toml"]
    );
    // code keeps its text as written
    assert_eq!(flat(r"run `C:\x\.y\z.rs` ok"), [r"run C:\x\.y\z.rs ok"]);
}
