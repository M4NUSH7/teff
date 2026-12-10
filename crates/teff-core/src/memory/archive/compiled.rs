//! The compiled files `decisions.md`, `failures.md`, `timeline.md`, `index.md`: one cited line per item (24/10).

use std::collections::BTreeMap;
use std::path::Path;

use crate::memory::{MemoryError, Result};

/// Longest a compiled line is, citation included.
pub const LINE_MAX: usize = 200;

/// The four files and their titles.
const FILES: [(&str, &str); 4] = [
    ("decisions.md", "# Decisions"),
    ("failures.md", "# Failures"),
    ("timeline.md", "# Timeline"),
    ("index.md", "# Index"),
];

/// One item: a day, a short text and its citation (`archive:<zip>!<entry>`, `dec:<id>` or `turn:<session>:<turn>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub date: String,
    pub text: String,
    pub cite: String,
}

/// New lines for each file; existing lines stay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compiled {
    pub decisions: Vec<Line>,
    pub failures: Vec<Line>,
    pub timeline: Vec<Line>,
    pub index: Vec<Line>,
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Line {
    /// `- <date> <text> [<cite>]` within [`LINE_MAX`] characters: the text gives way, the citation never does.
    pub fn render(&self) -> String {
        let head = if self.date.is_empty() { "- ".to_string() } else { format!("- {} ", self.date) };
        let cite = flat(&self.cite);
        let fixed = head.chars().count() + cite.chars().count() + 3;
        let room = LINE_MAX.saturating_sub(fixed);
        let text: String = flat(&self.text).chars().take(room).collect();
        format!("{head}{} [{cite}]", text.trim_end())
    }
}

/// The citation of a rendered line: the last bracket group, found by depth from the final `]`; `None` when it does not balance.
fn cite_of(line: &str) -> Option<&str> {
    let body = line.strip_suffix(']')?;
    let mut depth = 1usize;
    for (at, ch) in body.char_indices().rev() {
        match ch {
            ']' => depth += 1,
            '[' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&body[at + 1..]);
                }
            }
            _ => {}
        }
    }
    None
}

fn merge(old: &str, title: &str, new: &[Line]) -> String {
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    for line in old.lines().filter(|l| l.starts_with("- ")) {
        // a line whose citation cannot be parsed stays, keyed by the whole line
        lines.insert(cite_of(line).unwrap_or(line).to_string(), line.to_string());
    }
    for line in new {
        lines.entry(flat(&line.cite)).or_insert_with(|| line.render());
    }
    let mut sorted: Vec<&String> = lines.values().collect();
    sorted.sort();
    let mut out = format!("{title}\n\n");
    for line in sorted {
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn store(path: &Path, text: &str) -> Result<()> {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = std::path::PathBuf::from(part);
    std::fs::write(&part, text).map_err(|e| MemoryError::Invalid(format!("compiled {}: {e}", part.display())))?;
    std::fs::rename(&part, path).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        MemoryError::Invalid(format!("compiled {}: {e}", path.display()))
    })
}

/// Merges `new` into the four files under `dir` by citation; all four texts are built before the first is written.
pub fn update(dir: &Path, new: &Compiled) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| MemoryError::Invalid(format!("compiled {}: {e}", dir.display())))?;
    let groups = [&new.decisions, &new.failures, &new.timeline, &new.index];
    let mut texts = Vec::new();
    for ((name, title), lines) in FILES.iter().zip(groups) {
        let path = dir.join(name);
        let old = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(MemoryError::Invalid(format!("compiled {}: {e}", path.display()))),
        };
        let merged = merge(&old, title, lines);
        if merged != old {
            texts.push((path, merged));
        }
    }
    for (path, text) in texts {
        store(&path, &text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(cite: &str, text: &str) -> Line {
        Line { date: "2026-10-01".into(), text: text.into(), cite: cite.into() }
    }

    #[test]
    fn a_line_with_any_citation_form_survives_a_merge() {
        let old = "# Timeline

- 2026-10-01 note [manual:x]
- 2026-10-01 broken [open
- 2026-10-01 odd x]
";
        let out = merge(old, "# Timeline", &[line("dec:1", "new")]);
        for kept in ["- 2026-10-01 note [manual:x]", "- 2026-10-01 broken [open", "- 2026-10-01 odd x]"] {
            assert!(out.lines().any(|l| l == kept), "{kept} dropped: {out}");
        }
        assert!(out.contains("[dec:1]"));
    }

    #[test]
    fn brackets_inside_an_entry_name_stay_in_the_citation() {
        let new = [line("archive:z.zip!a/notes [turn:1].md", "a"), line("archive:z.zip!b/notes [turn:1].md", "b")];
        let out = merge("# Timeline

", "# Timeline", &new);
        let kept: Vec<&str> = out.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(kept.len(), 2, "{out}");
        assert_eq!(cite_of(kept[0]), Some("archive:z.zip!a/notes [turn:1].md"));
        assert_eq!(cite_of(kept[1]), Some("archive:z.zip!b/notes [turn:1].md"));
        let again = merge(&out, "# Timeline", &new);
        assert_eq!(again, out);
    }
}
