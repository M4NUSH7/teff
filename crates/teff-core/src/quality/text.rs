//! Text rules of the quality scan: comment lookup above a definition and the TypeScript type counts.

use crate::index::Lang;

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn is_comment_line(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("//") || t.starts_with("/*") || t.starts_with('*')
}

fn is_attribute_line(line: &str, lang: Lang) -> bool {
    let t = line.trim_start();
    match lang {
        Lang::Rust => t.starts_with("#[") || t.starts_with("#!["),
        _ => t.starts_with('@'),
    }
}

/// Whether the definition starting on 1-based `start` has a comment (or Python docstring) saying why it exists.
pub(super) fn has_why(lines: &[&str], start: u32, lang: Lang) -> bool {
    let at = (start as usize).saturating_sub(1);
    if lang == Lang::Python && docstring_first(lines, at) {
        return true;
    }
    for line in lines[..at.min(lines.len())].iter().rev() {
        if line.trim().is_empty() || is_attribute_line(line, lang) {
            continue;
        }
        return match lang {
            Lang::Python => line.trim_start().starts_with('#'),
            _ => is_comment_line(line),
        };
    }
    false
}

// The first body line of a Python definition is a string literal.
fn docstring_first(lines: &[&str], at: usize) -> bool {
    let Some(head) = (at..lines.len()).find(|&i| code_part(lines[i]).trim_end().ends_with(':')) else {
        return false;
    };
    lines[head + 1..]
        .iter()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .is_some_and(|l| {
            let l = l.trim_start_matches(['r', 'R', 'u', 'U', 'b', 'B', 'f', 'F']);
            l.starts_with('"') || l.starts_with('\'')
        })
}

fn code_part(line: &str) -> &str {
    line.split_once(" #").map_or(line, |(code, _)| code)
}

/// Line numbers (1-based) of each use of the type `any` outside comment lines.
pub(super) fn any_uses(source: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for (i, line) in source.lines().enumerate() {
        if is_comment_line(line) {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        for (at, len) in words(&chars, "any") {
            let before = prev_significant(&chars, at);
            let after = next_significant(&chars, at + len);
            let typed = before == Some(':')
                || (before == Some('<') && after == Some('>'))
                || ends_with_word(&chars, at, "as")
                || chars.get(at + len) == Some(&'[') && chars.get(at + len + 1) == Some(&']');
            if typed {
                out.push(i as u32 + 1);
            }
        }
    }
    out
}

/// Line numbers of each `id`, `xId` or `xID` declared with the plain type `string`.
pub(super) fn string_id_uses(source: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for (i, line) in source.lines().enumerate() {
        if is_comment_line(line) {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        for (at, len) in words(&chars, "string") {
            if chars.get(at + len) == Some(&'[') {
                continue;
            }
            if id_name_before(&chars, at) {
                out.push(i as u32 + 1);
            }
        }
    }
    out
}

// `name` or `name?` then `:` directly before position `at`.
fn id_name_before(chars: &[char], at: usize) -> bool {
    let mut j = at;
    while j > 0 && chars[j - 1].is_whitespace() {
        j -= 1;
    }
    if j == 0 || chars[j - 1] != ':' {
        return false;
    }
    j -= 1;
    while j > 0 && chars[j - 1].is_whitespace() {
        j -= 1;
    }
    if j > 0 && chars[j - 1] == '?' {
        j -= 1;
    }
    let end = j;
    while j > 0 && is_ident(chars[j - 1]) {
        j -= 1;
    }
    let name: String = chars[j..end].iter().collect();
    name == "id" || (name.len() > 2 && (name.ends_with("Id") || name.ends_with("ID")))
}

/// Start and length of each whole-word occurrence of `word`.
fn words(chars: &[char], word: &str) -> Vec<(usize, usize)> {
    let w: Vec<char> = word.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + w.len() <= chars.len() {
        if chars[i..i + w.len()] == w[..]
            && (i == 0 || !is_ident(chars[i - 1]))
            && chars.get(i + w.len()).is_none_or(|c| !is_ident(*c))
        {
            out.push((i, w.len()));
            i += w.len();
        } else {
            i += 1;
        }
    }
    out
}

fn prev_significant(chars: &[char], at: usize) -> Option<char> {
    chars[..at].iter().rev().find(|c| !c.is_whitespace()).copied()
}

fn next_significant(chars: &[char], from: usize) -> Option<char> {
    chars.get(from..)?.iter().find(|c| !c.is_whitespace()).copied()
}

fn ends_with_word(chars: &[char], at: usize, word: &str) -> bool {
    let mut j = at;
    while j > 0 && chars[j - 1].is_whitespace() {
        j -= 1;
    }
    if j == at {
        return false;
    }
    words(&chars[..j], word).last().is_some_and(|(s, l)| s + l == j)
}
