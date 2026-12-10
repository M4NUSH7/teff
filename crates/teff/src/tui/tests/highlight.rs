//! Every grammar, fallback language and incremental parse contract.
use crate::transcript::{Lang, Span, Style, Tok};
use crate::tui::highlight::{self, Stream, grammars, lexer};

pub const FIXTURES: &[(&str, &str, &[Tok])] = &[
    (
        "rust",
        include_str!("../../../tests/fixtures/code/rust.rs"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "typescript",
        include_str!("../../../tests/fixtures/code/typescript.ts"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "tsx",
        include_str!("../../../tests/fixtures/code/tsx.tsx"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "javascript",
        include_str!("../../../tests/fixtures/code/javascript.js"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "python",
        include_str!("../../../tests/fixtures/code/python.py"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "go",
        include_str!("../../../tests/fixtures/code/go.go"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "json",
        include_str!("../../../tests/fixtures/code/json.json"),
        &[Tok::String, Tok::Property, Tok::Number],
    ),
    (
        "toml",
        include_str!("../../../tests/fixtures/code/toml.toml"),
        &[Tok::String, Tok::Comment, Tok::Number],
    ),
    (
        "yaml",
        include_str!("../../../tests/fixtures/code/yaml.yaml"),
        &[Tok::String, Tok::Comment, Tok::Number],
    ),
    (
        "bash",
        include_str!("../../../tests/fixtures/code/bash.sh"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "powershell",
        include_str!("../../../tests/fixtures/code/powershell.ps1"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "c",
        include_str!("../../../tests/fixtures/code/c.c"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "cpp",
        include_str!("../../../tests/fixtures/code/cpp.cpp"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "csharp",
        include_str!("../../../tests/fixtures/code/csharp.cs"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "java",
        include_str!("../../../tests/fixtures/code/java.java"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "html",
        include_str!("../../../tests/fixtures/code/html.html"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "css",
        include_str!("../../../tests/fixtures/code/css.css"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "sql",
        include_str!("../../../tests/fixtures/code/sql.sql"),
        &[Tok::Keyword, Tok::String, Tok::Comment],
    ),
    (
        "markdown",
        include_str!("../../../tests/fixtures/code/markdown.md"),
        &[Tok::Keyword, Tok::String],
    ),
    (
        "ruby",
        include_str!("../../../tests/fixtures/code/ruby.rb"),
        &[Tok::Keyword, Tok::String, Tok::Comment, Tok::Number],
    ),
    (
        "lua",
        include_str!("../../../tests/fixtures/code/lua.lua"),
        &[Tok::Keyword, Tok::String, Tok::Comment, Tok::Number],
    ),
    (
        "unknown",
        include_str!("../../../tests/fixtures/code/unknown.unknown"),
        &[Tok::String, Tok::Comment, Tok::Number],
    ),
];

#[test]
fn every_info_word_and_fence_path_selects_the_language() {
    let rows = [
        (Lang::Rust, "rust rs"),
        (Lang::TypeScript, "typescript ts"),
        (Lang::Tsx, "tsx"),
        (Lang::JavaScript, "javascript js jsx"),
        (Lang::Python, "python py"),
        (Lang::Go, "go golang"),
        (Lang::Json, "json jsonc json5"),
        (Lang::Toml, "toml"),
        (Lang::Yaml, "yaml yml"),
        (Lang::Bash, "bash sh shell zsh console"),
        (Lang::PowerShell, "powershell pwsh ps1 ps"),
        (Lang::C, "c h"),
        (Lang::Cpp, "cpp c++ cc cxx hpp hh"),
        (Lang::CSharp, "cs csharp c#"),
        (Lang::Java, "java"),
        (Lang::Html, "html htm xml svg"),
        (Lang::Css, "css"),
        (Lang::Sql, "sql sqlite postgres postgresql mysql"),
        (Lang::Markdown, "md markdown"),
    ];
    for (lang, names) in rows {
        for name in names.split_whitespace() {
            for info in [
                name.to_owned(),
                name.to_uppercase(),
                format!("{name} src/a.rs"),
                format!("{name}:src/a.rs"),
            ] {
                assert_eq!(Lang::from_info(&info), Some(lang), "{info}");
            }
        }
    }
    assert_eq!(Lang::from_info(""), None);
    assert_eq!(Lang::from_info("   "), None);
    for (i, def) in lexer::TABLE.iter().enumerate() {
        for name in def.names {
            assert_eq!(Lang::from_info(name), Some(Lang::Lexed(i as u8)));
        }
    }
    assert_eq!(
        Lang::from_info("unregistered"),
        Some(Lang::Lexed(lexer::GENERIC))
    );
}

#[test]
fn each_language_colours_its_fixture_and_preserves_text() {
    for &(info, source, expected) in FIXTURES {
        let lang = Lang::from_info(info).unwrap();
        if !matches!(lang, Lang::Lexed(_)) {
            assert!(grammars::get(lang).is_some(), "{lang:?} query failed");
        }
        let lines = highlight::highlight(lang, source);
        for tok in expected {
            assert!(
                lines.iter().flatten().any(|s| s.style == Style::Tok(*tok)),
                "{info} lacks {tok:?}: {lines:?}"
            );
        }
        assert_eq!(
            plain(&lines),
            source.trim_end_matches('\n').replace("\r\n", "\n"),
            "{info}"
        );
    }
}

fn plain(lines: &[Vec<Span>]) -> String {
    lines
        .iter()
        .map(|line| line.iter().map(|s| s.text.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn captures_use_longest_dotted_prefix_and_uncoloured_families() {
    for (name, tok) in [
        ("string.special.key", Tok::Property),
        ("string.special.key.quoted", Tok::Property),
        ("function.macro", Tok::Attribute),
        ("function.macro.builtin", Tok::Attribute),
        ("tag.attribute", Tok::Attribute),
        ("tag", Tok::Keyword),
        ("label", Tok::Property),
        ("function.method.call", Tok::Function),
        ("text.title.1", Tok::Keyword),
    ] {
        assert_eq!(grammars::token(name), Some(tok), "{name}");
    }
    for name in [
        "variable",
        "variable.builtin",
        "operator",
        "punctuation.bracket",
        "embedded",
        "none",
        "spell",
        "local.definition",
        "stringly",
        "unknown",
    ] {
        assert_eq!(grammars::token(name), None, "{name}");
    }
}

#[test]
fn captures_overlap_and_predicates_follow_the_query_contract() {
    let language = tree_sitter_rust::LANGUAGE.into();
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).unwrap();
    let source = "fn chosen() { let other = 42; }";
    let tree = parser.parse(source, None).unwrap();
    for (query, expected) in [
        ("(function_item) @string\n(identifier) @type", Tok::Type),
        ("(identifier) @function\n(identifier) @type", Tok::Function),
        (
            "((identifier) @property (#eq? @property \"chosen\"))",
            Tok::Property,
        ),
    ] {
        let query = tree_sitter::Query::new(&language, query).unwrap();
        let tokens = query
            .capture_names()
            .iter()
            .map(|name| grammars::token(name))
            .collect();
        let grammar = grammars::Grammar {
            language: language.clone(),
            query,
            tokens,
        };
        let spans = highlight::stream::colour(&grammar, &tree, source, 0, source.len(), Lang::Rust);
        assert!(
            spans
                .iter()
                .any(|span| span.text.contains("chosen") && span.style == Style::Tok(expected)),
            "{spans:?}"
        );
        if expected == Tok::Property {
            assert!(
                spans.iter().all(|span| !span.text.contains("other")
                    || span.style == Style::Code(Some(Lang::Rust)))
            );
        }
    }
}

#[test]
fn lexer_handles_escapes_numbers_and_comments_across_lines() {
    for (name, open, close, comment) in [
        ("ruby", "=begin", "=end", "#"),
        ("lua", "--[[", "]]", "--"),
        ("unknown", "/*", "*/", "//"),
    ] {
        let def = &lexer::TABLE[usize::from(lexer::lookup(name))];
        let mut state = lexer::LexState::default();
        let text = "return \"a\\\"b\" 42 3.14 1e-2 0xff 0b10 7._ 1_2.3_4e+5";
        let spans = lexer::line(def, &mut state, text);
        assert!(
            spans
                .iter()
                .any(|span| span.text == "\"a\\\"b\"" && span.style == Style::Tok(Tok::String)),
            "{spans:?}"
        );
        assert_eq!(
            spans
                .iter()
                .filter(|s| s.style == Style::Tok(Tok::Number))
                .count(),
            7
        );
        assert!(spans.iter().any(|span| span.text == "7._" && span.style == Style::Tok(Tok::Number)));
        assert_eq!(
            spans.iter().any(|s| s.style == Style::Tok(Tok::Keyword)),
            name != "unknown"
        );
        let start = lexer::line(def, &mut state, &format!("{open} open"));
        assert!(
            start
                .iter()
                .all(|span| span.style == Style::Tok(Tok::Comment))
        );
        let middle = lexer::line(def, &mut state, "still in the comment");
        assert!(
            middle
                .iter()
                .all(|span| span.style == Style::Tok(Tok::Comment))
        );
        let end = lexer::line(def, &mut state, &format!("{close} 99 {comment} end"));
        assert!(end.iter().any(|s| s.style == Style::Tok(Tok::Number)));
        assert!(
            end.last().unwrap().text.contains("end")
                && end.last().unwrap().style == Style::Tok(Tok::Comment)
        );
    }
    for def in lexer::TABLE {
        assert!(def.keywords.windows(2).all(|pair| pair[0] < pair[1]));
    }
}

#[test]
fn ordinary_quotes_end_at_the_line_and_multiline_delimiters_carry() {
    let generic = &lexer::TABLE[usize::from(lexer::GENERIC)];
    let mut state = lexer::LexState::default();
    lexer::line(generic, &mut state, "it's");
    let next = lexer::line(generic, &mut state, "x = 1");
    assert!(
        next.iter()
            .any(|span| span.style == Style::Tok(Tok::Number))
    );
    assert!(
        next.iter()
            .all(|span| span.style != Style::Tok(Tok::String))
    );
    let ruby = &lexer::TABLE[usize::from(lexer::lookup("ruby"))];
    lexer::line(ruby, &mut state, "\"open");
    let next = lexer::line(ruby, &mut state, "next");
    assert!(
        next.iter()
            .all(|span| span.style != Style::Tok(Tok::String))
    );
    let triple = &lexer::TABLE[usize::from(lexer::lookup("kotlin"))];
    lexer::line(triple, &mut state, "\"\"\"open");
    let next = lexer::line(triple, &mut state, "still a string");
    assert!(
        next.iter()
            .all(|span| span.style == Style::Tok(Tok::String))
    );
    let closed = lexer::line(triple, &mut state, "end\"\"\" 7");
    assert!(
        closed
            .iter()
            .any(|span| span.style == Style::Tok(Tok::Number))
    );
}

#[test]
fn file_extensions_need_a_named_grammar_or_lexer_entry() {
    assert_eq!(Lang::from_path("a.txt"), None);
    assert_eq!(Lang::from_path("a.lock"), None);
    assert_eq!(Lang::from_path("a.log"), None);
    assert_eq!(
        Lang::from_path("a.rb"),
        Some(Lang::Lexed(lexer::lookup("ruby")))
    );
    assert_eq!(
        Lang::from_path("Dockerfile"),
        Some(Lang::Lexed(lexer::lookup("dockerfile")))
    );
}

#[test]
fn failed_query_build_uses_the_generic_lexer() {
    let mut stream = Stream::with_failed_query_for_test();
    assert!(stream.using_fallback());
    let lines = stream.push("let value = \"text\"; // note\n42\n");
    for token in [Tok::String, Tok::Comment, Tok::Number] {
        assert!(
            lines
                .iter()
                .flatten()
                .any(|span| span.style == Style::Tok(token))
        );
    }
    assert!(
        lines
            .iter()
            .flatten()
            .all(|span| span.style != Style::Tok(Tok::Keyword))
    );
    assert_eq!(plain(&lines), "let value = \"text\"; // note\n42");
}

#[test]
fn failed_parse_switches_remaining_lines_to_generic() {
    let mut stream = Stream::new(Lang::Rust);
    let first = stream.push("let before = 1;\n");
    assert!(
        first
            .iter()
            .flatten()
            .any(|span| span.style == Style::Tok(Tok::Keyword))
    );
    stream.fail_next_parse();
    let after = stream.push("let after = \"text\"; // note\n");
    assert!(stream.using_fallback());
    assert!(
        after
            .iter()
            .flatten()
            .all(|span| span.style != Style::Tok(Tok::Keyword))
    );
    assert!(
        after
            .iter()
            .flatten()
            .any(|span| span.style == Style::Tok(Tok::String))
    );
    let remaining = stream.push("let later = 42;\n");
    assert!(
        remaining
            .iter()
            .flatten()
            .all(|span| span.style != Style::Tok(Tok::Keyword))
    );
    assert!(
        remaining
            .iter()
            .flatten()
            .any(|span| span.style == Style::Tok(Tok::Number))
    );
    assert_eq!(plain(&after), "let after = \"text\"; // note");
    assert_eq!(plain(&remaining), "let later = 42;");
}

#[test]
fn fixtures_stream_identically_in_one_seven_and_sixty_four_byte_deltas() {
    for &(name, source, _) in FIXTURES {
        let lang = Lang::from_info(name).unwrap();
        let expected = highlight::highlight(lang, source);
        for size in [1, 7, 64] {
            let mut stream = Stream::new(lang);
            let mut actual = Vec::new();
            for piece in source.as_bytes().chunks(size) {
                actual.extend(stream.push(std::str::from_utf8(piece).unwrap()));
            }
            if let Some(last) = stream.finish() {
                actual.push(last);
            }
            assert_eq!(actual, expected, "{name} chunks of {size}");
        }
    }
}

#[test]
fn completed_lines_are_final_and_queries_skip_them() {
    let mut stream = Stream::new(Lang::Rust);
    let first = stream.push("// note\nfn first() {}\n");
    let saved = first.clone();
    assert!(stream.push("fn next").is_empty());
    assert!(stream.reused >= 2);
    assert_eq!(stream.queried_from, "// note\nfn first() {}\n".len());
    assert!(!stream.open().is_empty());
    assert_eq!(first, saved);
    assert_eq!(stream.push("() {}\r\n").len(), 1);
    assert!(stream.finish().is_none());
}
