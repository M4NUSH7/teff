//! The text of `teff config schema`: one row per key, plain or as a Markdown table.

use super::{Key, Registry};

const HEADER: [&str; 8] = ["key", "type", "default", "range", "file", "lockable", "template", "doc"];

impl Registry {
    /// Every key with type, default, range, file, lockable, template and doc.
    pub fn render(&self, md: bool) -> String {
        let rows: Vec<[String; 8]> = self.all().iter().map(row).collect();
        if md { markdown(&rows) } else { plain(&rows) }
    }
}

fn row(k: &Key) -> [String; 8] {
    let lockable = if k.lockable { format!("yes ({})", k.strict.label()) } else { "no".to_string() };
    // a text key with a shape note (`glob[]`, `table`) shows the note as its type
    let (ty, range) = match (k.kind.0.type_name(), k.range) {
        ("string", Some(note)) => (note.to_string(), String::new()),
        (ty, _) => (ty.to_string(), k.range_text().unwrap_or_default()),
    };
    [
        k.path.to_string(),
        ty,
        k.default_text(),
        range,
        k.file.name().to_string(),
        lockable,
        if k.template { "yes" } else { "no" }.to_string(),
        k.doc.to_string(),
    ]
}

fn plain(rows: &[[String; 8]]) -> String {
    let mut widths = HEADER.map(str::len);
    for r in rows {
        for (w, cell) in widths.iter_mut().zip(r) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: &[String; 8]| {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i + 1 == cells.len() {
                out.push_str(cell);
            } else {
                out.push_str(&format!("{cell:<w$}  ", w = widths[i]));
            }
        }
        out.push('\n');
        out
    };
    let mut out = line(&HEADER.map(String::from));
    for r in rows {
        out.push_str(&line(r));
    }
    out
}

fn markdown(rows: &[[String; 8]]) -> String {
    let cell = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    let line = |cells: &[String; 8]| format!("| {} |\n", cells.iter().map(|c| cell(c)).collect::<Vec<_>>().join(" | "));
    let mut out = line(&HEADER.map(String::from));
    out.push_str(&format!("|{}\n", "---|".repeat(HEADER.len())));
    for r in rows {
        out.push_str(&line(r));
    }
    out
}
