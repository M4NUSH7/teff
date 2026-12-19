//! Language detection and symbol kinds.

use serde::{Deserialize, Serialize};

/// A supported source language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lang {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
}

impl Lang {
    /// Detect from the path's extension. `.jsx` is JavaScript; `.d.ts` is TypeScript.
    pub fn from_path(path: &str) -> Option<Lang> {
        let lower = path.to_ascii_lowercase();
        let ext = match lower.rsplit_once('.') {
            Some((_, e)) => e,
            None => return None,
        };
        // Longer suffixes first so `.d.ts` is not read as `.ts` only.
        if lower.ends_with(".d.ts") {
            return Some(Lang::TypeScript);
        }
        match ext {
            "rs" => Some(Lang::Rust),
            "ts" | "mts" | "cts" => Some(Lang::TypeScript),
            "tsx" => Some(Lang::Tsx),
            "js" | "mjs" | "cjs" | "jsx" => Some(Lang::JavaScript),
            "py" | "pyi" => Some(Lang::Python),
            "go" => Some(Lang::Go),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Rust => "rust",
            Lang::TypeScript => "typescript",
            Lang::Tsx => "tsx",
            Lang::JavaScript => "javascript",
            Lang::Python => "python",
            Lang::Go => "go",
        }
    }

    pub(crate) fn from_str(s: &str) -> Option<Lang> {
        match s {
            "rust" => Some(Lang::Rust),
            "typescript" => Some(Lang::TypeScript),
            "tsx" => Some(Lang::Tsx),
            "javascript" => Some(Lang::JavaScript),
            "python" => Some(Lang::Python),
            "go" => Some(Lang::Go),
            _ => None,
        }
    }

    /// Qualifier between enclosing definitions.
    pub(crate) fn qualifier(self) -> &'static str {
        match self {
            Lang::Rust => "::",
            _ => ".",
        }
    }
}

/// Capture names the extractor reads beside the definition contract.
pub(crate) const CAPTURE_TYPE_USE: &str = "type.use";
pub(crate) const CAPTURE_IMPL: &str = "impl";
pub(crate) const CAPTURE_TEST: &str = "test";

/// What a definition is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Enum,
    Trait,
    Interface,
    Class,
    TypeAlias,
    Const,
    Module,
}

impl SymbolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Trait => "trait",
            SymbolKind::Interface => "interface",
            SymbolKind::Class => "class",
            SymbolKind::TypeAlias => "type_alias",
            SymbolKind::Const => "const",
            SymbolKind::Module => "module",
        }
    }

    pub(crate) fn from_capture(kind: &str) -> Option<SymbolKind> {
        match kind {
            "function" => Some(SymbolKind::Function),
            "method" => Some(SymbolKind::Method),
            "struct" => Some(SymbolKind::Struct),
            "enum" => Some(SymbolKind::Enum),
            "trait" => Some(SymbolKind::Trait),
            "interface" => Some(SymbolKind::Interface),
            "class" => Some(SymbolKind::Class),
            "type_alias" | "type" => Some(SymbolKind::TypeAlias),
            "const" | "constant" => Some(SymbolKind::Const),
            "module" => Some(SymbolKind::Module),
            _ => None,
        }
    }

    pub(crate) fn from_str(s: &str) -> Option<SymbolKind> {
        Self::from_capture(s)
    }

    /// Named type-like kinds. Used when a scoped call `T::f` / `T.f` or
    /// constructor `T(...)` also counts as an edge to `T`.
    pub(crate) fn is_named_type(self) -> bool {
        matches!(
            self,
            SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Trait
                | SymbolKind::Interface
                | SymbolKind::Class
                | SymbolKind::TypeAlias
        )
    }

    /// Higher wins when two patterns match the same declaration.
    pub(crate) fn priority(self) -> u8 {
        match self {
            SymbolKind::Function => 9,
            SymbolKind::Method => 8,
            SymbolKind::Class => 7,
            SymbolKind::Struct => 6,
            SymbolKind::Trait => 5,
            SymbolKind::Interface => 4,
            SymbolKind::Enum => 3,
            SymbolKind::Module => 2,
            SymbolKind::TypeAlias => 1,
            SymbolKind::Const => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Lang;

    #[test]
    fn dts_is_typescript() {
        assert_eq!(Lang::from_path("types/index.d.ts"), Some(Lang::TypeScript));
        assert_eq!(Lang::from_path("a.ts"), Some(Lang::TypeScript));
        assert_eq!(Lang::from_path("a.tsx"), Some(Lang::Tsx));
        assert_eq!(Lang::from_path("a.jsx"), Some(Lang::JavaScript));
    }
}
