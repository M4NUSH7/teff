//! Bounded project names, folder counts and selected file heads for the summary call.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use crate::index::{IndexReport, Lang};

const MAX_CHARS: usize = 6000;
const VISIT_BUDGET: usize = 20_000;
const HEAD_FILES: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "TEFF.md",
    "AGENTS.md",
];

// [SOT:init:memories] Summarise names and listed file heads within the shared 6,000-character budget.
pub fn summary_prompt(root: &Path, report: &IndexReport) -> String {
    let mut folders = BTreeMap::<String, usize>::new();
    let mut languages = BTreeMap::<&str, usize>::new();
    let mut top_files = 0;
    let mut walker = crate::index::walker(root);
    walker.filter_entry(|e| e.file_name() != ".git");
    walker.sort_by_file_path(|a, b| a.cmp(b));
    for entry in walker.build().take(VISIT_BUDGET).flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if let Some(lang) = Lang::from_path(&rel) {
            *languages.entry(lang.as_str()).or_default() += 1;
        }
        let parts: Vec<_> = rel.split('/').collect();
        if parts.len() == 1 {
            top_files += 1;
        } else {
            *folders.entry(format!("{}/", parts[0])).or_default() += 1;
            if parts.len() > 2 {
                *folders
                    .entry(format!("{}/{}/", parts[0], parts[1]))
                    .or_default() += 1;
            }
        }
    }
    let mut out = format!(
        "Index: {} files, {} symbols, {} edges.\nLanguages (file counts):\n",
        report.files_indexed, report.symbols, report.edges,
    );
    for (lang, n) in languages {
        out.push_str(&format!("{lang} {n}\n"));
    }
    out.push_str(&format!(
        "Folders (files under each), {top_files} files at the top level:\n"
    ));
    for (folder, n) in folders.iter().take(400) {
        out.push_str(&format!("{folder} {n}\n"));
    }
    let mut heads: Vec<_> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .take(VISIT_BUDGET)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            (HEAD_FILES.contains(&name.as_str()) || name.starts_with("README")).then_some(name)
        })
        .collect();
    heads.sort();
    for name in heads {
        if out.chars().count() >= MAX_CHARS {
            break;
        }
        let Ok(file) = std::fs::File::open(root.join(&name)) else {
            continue;
        };
        out.push_str(&format!("\n{name} (first 40 lines):\n"));
        for line in BufReader::new(file.take(24_000)).lines().take(40) {
            let Ok(line) = line else { break };
            out.push_str(&line);
            out.push('\n');
            if out.chars().count() >= MAX_CHARS {
                break;
            }
        }
    }
    out.chars().take(MAX_CHARS).collect()
}
