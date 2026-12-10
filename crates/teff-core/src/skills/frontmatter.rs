//! The YAML subset a skill or role file's frontmatter may use: scalars, quoted scalars, `>`
//! and `|` blocks, and inline lists. Anything else is an error naming the line. Keys the caller
//! does not know are checked for shape only; their values are never parsed or returned.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(String),
    List(Vec<String>),
}

pub type Front = BTreeMap<String, Value>;

/// Splits `text` into its frontmatter and body. The body is trimmed. `known` are the keys the
/// caller reads; only those are parsed and returned.
pub fn split(text: &str, known: &[&str]) -> Result<(Front, String), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err("no frontmatter: the file must start with a --- line".into());
    }
    let mut front_lines = Vec::new();
    let mut closed = false;
    let mut body = Vec::new();
    for line in lines {
        if closed {
            body.push(line);
        } else if line.trim_end() == "---" {
            closed = true;
        } else {
            front_lines.push(line);
        }
    }
    if !closed {
        return Err("frontmatter is not closed by a --- line".into());
    }
    Ok((parse(&front_lines, known)?, body.join("\n").trim().to_string()))
}

fn parse(lines: &[&str], known: &[&str]) -> Result<Front, String> {
    let mut out = Front::new();
    let mut unknown = BTreeSet::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let at = i + 2;
        i += 1;
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            return Err(format!("line {at}: unexpected indentation"));
        }
        let (key, rest) = line
            .split_once(':')
            .ok_or_else(|| format!("line {at}: expected `key: value`"))?;
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
            return Err(format!("line {at}: `{key}` is not a plain key"));
        }
        let rest = rest.trim();
        if !known.contains(&key) {
            if !unknown.insert(key.to_string()) {
                return Err(format!("line {at}: `{key}` appears twice"));
            }
            let indented = |l: &str| l.starts_with([' ', '\t']);
            let item = |l: &str| indented(l) || l == "-" || l.starts_with("- ");
            let first = lines[i..].iter().find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'));
            if block_style(rest).is_some() {
                while i < lines.len() && (lines[i].trim().is_empty() || indented(lines[i])) {
                    i += 1;
                }
            } else if rest.is_empty() && first.is_some_and(|l| item(l)) {
                while i < lines.len() && (lines[i].trim().is_empty() || lines[i].trim_start().starts_with('#') || item(lines[i])) {
                    i += 1;
                }
            } else if lines.get(i).is_some_and(|next| indented(next) && !next.trim().is_empty()) {
                return Err(format!("line {}: unexpected indentation", i + 2));
            }
            continue;
        }
        let value = if let Some(style) = block_style(rest) {
            let start = i;
            while i < lines.len() && (lines[i].trim().is_empty() || lines[i].starts_with([' ', '\t'])) {
                i += 1;
            }
            Value::Text(block(&lines[start..i], style))
        } else {
            let value = scalar(rest).map_err(|e| format!("line {at}: {e}"))?;
            if lines.get(i).is_some_and(|next| next.starts_with([' ', '\t']) && !next.trim().is_empty()) {
                return Err(format!("line {}: unexpected indentation", i + 2));
            }
            value
        };
        if out.insert(key.to_string(), value).is_some() {
            return Err(format!("line {at}: `{key}` appears twice"));
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum Style {
    Folded,
    Literal,
}

fn block_style(rest: &str) -> Option<Style> {
    match rest {
        ">" | ">-" | ">+" => Some(Style::Folded),
        "|" | "|-" | "|+" => Some(Style::Literal),
        _ => None,
    }
}

/// The lines of a block scalar: the common indent comes off; `>` joins lines with spaces and
/// a blank line starts a new paragraph, `|` keeps the line breaks.
fn block(lines: &[&str], style: Style) -> String {
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let cut: Vec<&str> = lines.iter().map(|l| l.get(indent..).unwrap_or("").trim_end()).collect();
    let text = match style {
        Style::Literal => cut.join("\n"),
        Style::Folded => cut
            .split(|l| l.is_empty())
            .map(|para| para.join(" "))
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    text.trim().to_string()
}

fn scalar(rest: &str) -> Result<Value, String> {
    if let Some(inner) = rest.strip_prefix('[') {
        let inner = inner.strip_suffix(']').ok_or("a list must close with `]`")?;
        return list(inner).map(Value::List);
    }
    match rest.chars().next() {
        Some('"') => quoted(rest, '"').map(Value::Text),
        Some('\'') => quoted(rest, '\'').map(Value::Text),
        Some('{' | '&' | '*' | '!' | '|' | '>' | '%' | '@' | '`') => {
            Err(format!("`{}` is not supported here", rest.chars().next().unwrap_or(' ')))
        }
        Some('-') if rest.starts_with("- ") || rest == "-" => Err("block lists are not supported; use [a, b]".into()),
        _ => Ok(Value::Text(rest.to_string())),
    }
}

/// A quoted scalar that ends the line. `"` takes `\"`, `\\`, `\n` and `\t`; `'` takes `''`.
fn quoted(rest: &str, quote: char) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = rest.chars();
    chars.next();
    while let Some(c) = chars.next() {
        if c == quote {
            if quote == '\'' && chars.clone().next() == Some('\'') {
                chars.next();
                out.push('\'');
                continue;
            }
            return match chars.as_str().trim() {
                "" => Ok(out),
                _ => Err("text after the closing quote".into()),
            };
        }
        if c == '\\' && quote == '"' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(e @ ('"' | '\\')) => out.push(e),
                _ => return Err("only \\\", \\\\, \\n and \\t may follow a backslash".into()),
            }
        } else {
            out.push(c);
        }
    }
    Err("the quote is never closed".into())
}

/// The items of an inline list body: plain or quoted, separated by commas.
fn list(inner: &str) -> Result<Vec<String>, String> {
    let mut items = Vec::new();
    let mut chars = inner.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let Some(&first) = chars.peek() else { break };
        let mut item = String::new();
        if first == '"' || first == '\'' {
            chars.next();
            loop {
                match chars.next() {
                    None => return Err("a quote in the list is never closed".into()),
                    Some(c) if c == first => break,
                    Some(c) => item.push(c),
                }
            }
            while chars.next_if(|c| c.is_whitespace()).is_some() {}
            match chars.next() {
                None | Some(',') => {}
                Some(_) => return Err("text after a quoted list item".into()),
            }
        } else {
            for c in chars.by_ref() {
                if c == ',' {
                    break;
                }
                if matches!(c, '[' | ']' | '{' | '}') {
                    return Err("nested lists and maps are not supported".into());
                }
                item.push(c);
            }
            let item = item.trim().to_string();
            if item.is_empty() {
                return Err("an empty list item".into());
            }
            items.push(item);
            continue;
        }
        items.push(item);
    }
    Ok(items)
}

impl Value {
    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Text(t) => Some(t),
            Value::List(_) => None,
        }
    }

    pub fn items(&self) -> Option<&[String]> {
        match self {
            Value::List(l) => Some(l),
            Value::Text(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN: &[&str] = &["name", "description", "hook", "alt", "lit", "list", "none", "a"];

    fn front(src: &str) -> Result<Front, String> {
        split(&format!("---\n{src}\n---\nbody"), KNOWN).map(|(f, _)| f)
    }

    #[test]
    fn scalars_quotes_blocks_and_lists() {
        let f = front(
            "name: demo\ndescription: >\n  first line\n  second line\n\n  next paragraph\nhook: \"say \\\"hi\\\"\"\nalt: 'it''s'\nlit: |\n  a\n   b\nlist: [x, \"y z\", 'w']\nnone: []",
        )
        .unwrap();
        assert_eq!(f["name"].text(), Some("demo"));
        assert_eq!(f["description"].text(), Some("first line second line\nnext paragraph"));
        assert_eq!(f["hook"].text(), Some("say \"hi\""));
        assert_eq!(f["alt"].text(), Some("it's"));
        assert_eq!(f["lit"].text(), Some("a\n b"));
        assert_eq!(f["list"].items(), Some(&["x".to_string(), "y z".into(), "w".into()][..]));
        assert_eq!(f["none"].items(), Some(&[][..]));
    }

    #[test]
    fn anything_else_is_an_error() {
        for bad in ["a: {b: 1}", "a: &x 1", "a:\n  - b", "a: [b", "a: \"open", "a: 'x' y", "a: 1\n b: 2", "a: 1\na: 2", "no colon"] {
            assert!(front(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unknown_keys_are_not_parsed() {
        let f = front("name: x\narg: [pr] [prio]\nq: @x\nm:\n  k: {\n- y\nz: |\n  raw").unwrap();
        assert_eq!(f.keys().collect::<Vec<_>>(), ["name"]);
        assert!(front("x: 1\n y: 2").is_err());
        assert!(front("x: 1\nx:\n  y: 2").is_err());
    }

    #[test]
    fn the_body_follows_the_second_rule() {
        let (_, body) = split("\u{feff}---\r\nname: x\r\n---\r\n\r\n# Title\r\ntext\r\n", KNOWN).unwrap();
        assert_eq!(body, "# Title\ntext");
        assert!(split("name: x", KNOWN).is_err());
        assert!(split("---\nname: x\n", KNOWN).is_err());
    }
}
