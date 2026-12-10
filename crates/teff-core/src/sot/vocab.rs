//! The keyword list: validation, path globs, and the edits `/sot` and `sot_propose` make.

use std::path::Path;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use toml_edit::DocumentMut;

use super::SotError;
use super::file;

/// Longest description, in characters.
pub const MAX_DESCRIPTION: usize = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyword {
    pub name: String,
    pub description: String,
    pub active: bool,
    /// Project-relative globs.
    pub paths: Vec<String>,
}

/// `[settings]` of `sot.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SotSettings {
    /// A new code or documentation file must carry a tag in its first 20 lines.
    pub new_file_tag: bool,
}

impl Default for SotSettings {
    fn default() -> Self {
        SotSettings { new_file_tag: true }
    }
}

/// `.teff/sot.toml` as loaded: keywords in file order, their compiled globs, the settings,
/// and the document the edits go back into (comments and order kept).
#[derive(Clone, Debug)]
pub struct Vocabulary {
    keywords: Vec<Keyword>,
    globs: Vec<GlobSet>,
    settings: SotSettings,
    doc: DocumentMut,
    /// Stands in for a file that failed to load: empty, and never saved over it.
    broken: bool,
}

impl Default for Vocabulary {
    fn default() -> Self {
        Vocabulary {
            keywords: Vec::new(),
            globs: Vec::new(),
            settings: SotSettings::default(),
            doc: DocumentMut::new(),
            broken: false,
        }
    }
}

impl Vocabulary {
    /// `<root>/.teff/sot.toml`; a missing file is an empty vocabulary.
    pub fn load(root: &Path) -> Result<Self, SotError> {
        let path = file::path(root);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(SotError::Io(format!("{}: {e}", path.display()))),
        };
        Self::parse(&text)
    }

    /// The vocabulary of a `sot.toml` text.
    pub fn parse(text: &str) -> Result<Self, SotError> {
        let (keywords, settings, doc) = file::parse(text)?;
        let globs = keywords
            .iter()
            .map(|k| compile(&k.paths).map_err(SotError::Invalid))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Vocabulary {
            keywords,
            globs,
            settings,
            doc,
            broken: false,
        })
    }

    /// The empty stand-in for a file that did not load; `save` refuses it.
    pub fn broken() -> Self {
        Vocabulary {
            broken: true,
            ..Self::default()
        }
    }

    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Writes `<root>/.teff/sot.toml` through `toml_edit`, atomically.
    pub fn save(&self, root: &Path) -> Result<(), SotError> {
        if self.broken {
            return Err(SotError::Broken);
        }
        let path = file::path(root);
        crate::tools::write_atomically(&path, self.doc.to_string().as_bytes())
            .map_err(|e| SotError::Io(format!("{}: {e}", path.display())))
    }

    /// In file order.
    pub fn all(&self) -> &[Keyword] {
        &self.keywords
    }

    /// In file order.
    pub fn active(&self) -> impl Iterator<Item = &Keyword> {
        self.keywords.iter().filter(|k| k.active)
    }

    pub fn is_empty(&self) -> bool {
        self.keywords.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&Keyword> {
        self.keywords.iter().find(|k| k.name == name)
    }

    pub fn is_active(&self, name: &str) -> bool {
        self.get(name).is_some_and(|k| k.active)
    }

    pub fn settings(&self) -> SotSettings {
        self.settings
    }

    /// Active keywords whose paths match `rel`, sorted.
    pub fn tags_for_path(&self, rel: &str) -> Vec<String> {
        let rel = normalize(rel);
        let mut out: Vec<String> = self
            .keywords
            .iter()
            .zip(&self.globs)
            .filter(|(k, g)| k.active && g.is_match(&rel))
            .map(|(k, _)| k.name.clone())
            .collect();
        out.sort();
        out
    }

    /// Whether `rel` matches `name`'s globs, active or not.
    pub fn path_matches(&self, name: &str, rel: &str) -> bool {
        let rel = normalize(rel);
        self.keywords
            .iter()
            .zip(&self.globs)
            .any(|(k, g)| k.name == name && g.is_match(&rel))
    }

    pub fn add(&mut self, k: Keyword) -> Result<(), SotError> {
        self.writable()?;
        check_name(&k.name).map_err(SotError::Invalid)?;
        let description = check_description(&k.description).map_err(SotError::Invalid)?;
        if self.get(&k.name).is_some() {
            return Err(SotError::Invalid(format!("{} is already a keyword", k.name)));
        }
        let glob = compile(&k.paths).map_err(SotError::Invalid)?;
        let k = Keyword { description, ..k };
        file::push(&mut self.doc, &k);
        self.keywords.push(k);
        self.globs.push(glob);
        Ok(())
    }

    pub fn set_state(&mut self, name: &str, active: bool) -> Result<(), SotError> {
        let i = self.index(name)?;
        file::set_str(&mut self.doc, name, "state", if active { "active" } else { "inactive" });
        self.keywords[i].active = active;
        Ok(())
    }

    pub fn set_description(&mut self, name: &str, d: &str) -> Result<(), SotError> {
        let i = self.index(name)?;
        let d = check_description(d).map_err(SotError::Invalid)?;
        file::set_str(&mut self.doc, name, "description", &d);
        self.keywords[i].description = d;
        Ok(())
    }

    pub fn set_paths(&mut self, name: &str, p: Vec<String>) -> Result<(), SotError> {
        let i = self.index(name)?;
        let p: Vec<String> = p
            .into_iter()
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty())
            .collect();
        self.globs[i] = compile(&p).map_err(SotError::Invalid)?;
        file::set_paths(&mut self.doc, name, &p);
        self.keywords[i].paths = p;
        Ok(())
    }

    /// Renames the keyword in the list only; `/sot r` rewrites the tags around it.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), SotError> {
        let i = self.index(from)?;
        check_name(to).map_err(SotError::Invalid)?;
        if from != to && self.get(to).is_some() {
            return Err(SotError::Invalid(format!("{to} is already a keyword")));
        }
        file::set_str(&mut self.doc, from, "name", to);
        self.keywords[i].name = to.to_string();
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> Result<(), SotError> {
        let i = self.index(name)?;
        file::remove(&mut self.doc, name);
        self.keywords.remove(i);
        self.globs.remove(i);
        Ok(())
    }

    fn writable(&self) -> Result<(), SotError> {
        if self.broken {
            Err(SotError::Broken)
        } else {
            Ok(())
        }
    }

    fn index(&self, name: &str) -> Result<usize, SotError> {
        self.writable()?;
        self.keywords
            .iter()
            .position(|k| k.name == name)
            .ok_or_else(|| SotError::Invalid(format!("no keyword {name}")))
    }
}

/// `[A-Z][A-Z0-9_]{0,31}`.
pub fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 32;
    if ok {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a keyword name: capital letters, digits and `_`, starting with a letter, at most 32"
        ))
    }
}

/// Trimmed, 1 to 120 characters on one line.
pub fn check_description(d: &str) -> Result<String, String> {
    let d = d.trim();
    let n = d.chars().count();
    if n == 0 || n > MAX_DESCRIPTION || d.contains('\n') {
        return Err(format!(
            "a description is one line of 1 to {MAX_DESCRIPTION} characters (this one has {n})"
        ));
    }
    Ok(d.to_string())
}

/// One set over all of `paths`; `/` only matches `/` literally, so `src/*` stays one level.
pub fn compile(paths: &[String]) -> Result<GlobSet, String> {
    let mut b = GlobSetBuilder::new();
    for p in paths {
        let glob = GlobBuilder::new(&normalize(p))
            .literal_separator(true)
            .build()
            .map_err(|e| format!("bad glob `{p}`: {e}"))?;
        b.add(glob);
    }
    b.build().map_err(|e| format!("bad globs: {e}"))
}

/// `/` separators, no leading `./`.
pub(crate) fn normalize(rel: &str) -> String {
    let rel = rel.replace('\\', "/");
    rel.trim_start_matches("./").to_string()
}
