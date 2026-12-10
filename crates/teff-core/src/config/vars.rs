//! `${...}` variables in workflow.toml v2 values, with shell quoting and display redaction.

use std::path::PathBuf;

use super::layers::Span;

/// The shell a rendered value is quoted for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Posix,
    PowerShell,
}

/// A variable's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VarValue {
    Str(String),
    List(Vec<String>),
}

/// Resolves variable names to values.
pub trait VarSource {
    fn get(&self, name: &str) -> Option<VarValue>;
}

/// A variable or template error with its position.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VarError {
    #[error("{}:{}: {msg}", at.line, at.col)]
    Syntax { at: Span, msg: String },
    #[error("{}:{}: unknown variable `{name}`", at.line, at.col)]
    Unknown { at: Span, name: String },
    #[error("{}:{}: {msg}", at.line, at.col)]
    Format { at: Span, msg: String },
    #[error("{}:{}: variable cycle: {}", at.line, at.col, names.join(" -> "))]
    Cycle { at: Span, names: Vec<String> },
    #[error("{}:{}: variable expansion limit exceeded", at.line, at.col)]
    Limit { at: Span },
    #[error("{}:{error}", file.display())]
    Located { file: PathBuf, error: Box<VarError> },
}

/// A formatter applied to a variable (`${name|fmt}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Formatter {
    Raw,
    Named(String),
}

/// A parsed template.
// [SOT:cfg:vars] Variable syntax, sources, formatters and quoting (S2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub source: String,
    pub at: Span,
    pub file: Option<PathBuf>,
}

impl Template {
    pub fn parse(text: &str, at: Span) -> Result<Template, VarError> {
        parts(text, at)?;
        Ok(Self {
            source: text.to_owned(),
            at,
            file: None,
        })
    }

    /// Parses with the containing TOML file attached to every error.
    pub fn parse_in(text: &str, at: Span, file: impl Into<PathBuf>) -> Result<Self, VarError> {
        let file = file.into();
        let mut template = Self::parse(text, at).map_err(|error| VarError::Located {
            file: file.clone(),
            error: Box::new(error),
        })?;
        template.file = Some(file);
        Ok(template)
    }

    pub fn render(&self, src: &dyn VarSource, shell: Shell) -> Result<String, VarError> {
        self.render_with(src, Some(shell), false)
    }

    /// Like `render`, with secret values replaced for display.
    pub fn render_redacted(&self, src: &dyn VarSource, shell: Shell) -> Result<String, VarError> {
        self.render_with(src, Some(shell), true)
    }

    /// Substitutes one argv argument without shell quoting.
    pub fn render_argv(&self, src: &dyn VarSource) -> Result<String, VarError> {
        self.render_with(src, None, false)
    }

    /// Substitutes one displayed argv argument with environment values redacted.
    pub fn render_argv_redacted(&self, src: &dyn VarSource) -> Result<String, VarError> {
        self.render_with(src, None, true)
    }

    fn locate(&self, error: VarError) -> VarError {
        match &self.file {
            Some(file) => VarError::Located {
                file: file.clone(),
                error: Box::new(error),
            },
            None => error,
        }
    }

    fn render_with(
        &self,
        src: &dyn VarSource,
        shell: Option<Shell>,
        redacted: bool,
    ) -> Result<String, VarError> {
        let mut state = RenderState {
            src,
            redacted,
            stack: Vec::new(),
            remaining: 4096,
        };
        state
            .text(&self.source, self.at, shell)
            .map_err(|error| self.locate(error))
    }
}

/// Checks every variable name in `t` against `known`.
pub fn check_names(t: &Template, known: &dyn Fn(&str) -> bool) -> Result<(), VarError> {
    let check = || {
        for part in parts(&t.source, t.at)? {
            if let Part::Variable(reference) = part
                && !builtin(&reference.name)
                && !reference.name.starts_with("env.")
                && !(custom(&reference.name) && known(&reference.name))
            {
                return Err(VarError::Unknown {
                    at: reference.at,
                    name: reference.name,
                });
            }
        }
        Ok(())
    };
    check().map_err(|error| t.locate(error))
}

enum Part {
    Literal(String),
    Variable(Reference),
}

struct Reference {
    name: String,
    formatter: Formatter,
    at: Span,
}

fn custom(name: &str) -> bool {
    name.starts_with("vars.") || name.starts_with("cfg.")
}

fn builtin(name: &str) -> bool {
    matches!(
        name,
        "project.root"
            | "project.name"
            | "git.branch"
            | "git.default_branch"
            | "git.base_sha"
            | "git.head_sha"
            | "wave.id"
            | "unit.id"
            | "unit.attempt"
            | "plan.id"
            | "task.id"
            | "phase.id"
            | "run.id"
            | "agent.id"
            | "agent.role"
            | "agent.display_id"
            | "orchestrator.id"
            | "repo.provider"
            | "repo.slug"
            | "repo.url"
            | "pr.number"
            | "ci.provider"
            | "ci.run_id"
            | "os"
            | "shell"
            | "home"
            | "library"
            | "date"
            | "datetime"
            | "changed.files"
            | "affected.packages"
            | "model"
            | "budget.remaining"
    )
}

fn parts(text: &str, at: Span) -> Result<Vec<Part>, VarError> {
    let mut result = Vec::new();
    let mut literal = String::new();
    let mut offset = 0;
    let mut position = at;
    while offset < text.len() {
        let rest = &text[offset..];
        let consumed = if rest.starts_with("$${") {
            literal.push_str("${");
            3
        } else if let Some(body) = rest.strip_prefix("${") {
            let end = body.find('}').ok_or_else(|| VarError::Syntax {
                at: position,
                msg: "unterminated variable".into(),
            })?;
            let (name, formatter) = match body[..end].split_once('|') {
                Some((name, fmt)) => (name, Formatter::Named(fmt.to_owned())),
                None => (&body[..end], Formatter::Raw),
            };
            if !name.split('.').all(|segment| {
                let mut chars = segment.chars();
                chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            }) {
                return Err(VarError::Syntax {
                    at: position,
                    msg: "invalid variable name".into(),
                });
            }
            if let Formatter::Named(fmt) = &formatter
                && !matches!(fmt.as_str(), "cargo-p" | "csv" | "lines" | "first")
                && !(name.starts_with("env.") && fmt.starts_with("or:"))
            {
                return Err(VarError::Format {
                    at: position,
                    msg: "unknown formatter or invalid fallback".into(),
                });
            }
            if !literal.is_empty() {
                result.push(Part::Literal(std::mem::take(&mut literal)));
            }
            result.push(Part::Variable(Reference {
                name: name.to_owned(),
                formatter,
                at: position,
            }));
            end + 3
        } else {
            let c = rest.chars().next().expect("nonempty remainder");
            literal.push(c);
            c.len_utf8()
        };
        for c in text[offset..offset + consumed].chars() {
            if c == '\n' {
                position.line = position.line.saturating_add(1);
                position.col = 1;
            } else {
                position.col = position.col.saturating_add(1);
            }
        }
        offset += consumed;
    }
    if !literal.is_empty() {
        result.push(Part::Literal(literal));
    }
    Ok(result)
}

struct RenderState<'a> {
    src: &'a dyn VarSource,
    redacted: bool,
    stack: Vec<String>,
    remaining: usize,
}

impl RenderState<'_> {
    fn enter(&mut self, name: &str, at: Span) -> Result<(), VarError> {
        if self.stack.iter().any(|active| active == name) {
            let mut names = self.stack.clone();
            names.push(name.to_owned());
            return Err(VarError::Cycle { at, names });
        }
        if self.remaining == 0 || self.stack.len() >= 64 {
            return Err(VarError::Limit { at });
        }
        self.remaining -= 1;
        self.stack.push(name.to_owned());
        Ok(())
    }

    fn text(&mut self, text: &str, at: Span, shell: Option<Shell>) -> Result<String, VarError> {
        let mut output = String::new();
        for part in parts(text, at)? {
            match part {
                Part::Literal(text) => output.push_str(&text),
                Part::Variable(reference) => {
                    let value = self.value(&reference)?;
                    output.push_str(&format_value(value, &reference, shell)?);
                }
            }
        }
        Ok(output)
    }

    fn value(&mut self, reference: &Reference) -> Result<VarValue, VarError> {
        let name = &reference.name;
        self.enter(name, reference.at)?;
        let value = if let Some(env_name) = name.strip_prefix("env.") {
            let fallback = match &reference.formatter {
                Formatter::Named(fmt) => fmt.strip_prefix("or:"),
                Formatter::Raw => None,
            };
            let value = std::env::var(env_name)
                .ok()
                .or_else(|| fallback.map(str::to_owned));
            let value = value.ok_or_else(|| VarError::Unknown {
                at: reference.at,
                name: name.clone(),
            })?;
            VarValue::Str(if self.redacted {
                format!("${{{name}}}")
            } else {
                value
            })
        } else if builtin(name) || custom(name) {
            let value = self.src.get(name).ok_or_else(|| VarError::Unknown {
                at: reference.at,
                name: name.clone(),
            })?;
            if name.starts_with("vars.") {
                match value {
                    VarValue::Str(text) => VarValue::Str(self.text(&text, reference.at, None)?),
                    VarValue::List(items) => VarValue::List(
                        items
                            .iter()
                            .map(|text| self.text(text, reference.at, None))
                            .collect::<Result<_, _>>()?,
                    ),
                }
            } else {
                if name.starts_with("cfg.") {
                    self.check_dependencies(&value, reference.at)?;
                }
                value
            }
        } else {
            return Err(VarError::Unknown {
                at: reference.at,
                name: name.clone(),
            });
        };
        self.stack.pop();
        Ok(value)
    }

    fn check_dependencies(&mut self, value: &VarValue, at: Span) -> Result<(), VarError> {
        let values: &[String] = match value {
            VarValue::Str(text) => std::slice::from_ref(text),
            VarValue::List(items) => items,
        };
        for text in values {
            for part in parts(text, at)? {
                if let Part::Variable(reference) = part
                    && custom(&reference.name)
                {
                    self.enter(&reference.name, reference.at)?;
                    if let Some(value) = self.src.get(&reference.name) {
                        self.check_dependencies(&value, reference.at)?;
                    }
                    self.stack.pop();
                }
            }
        }
        Ok(())
    }
}

fn quote(value: &str, shell: Option<Shell>) -> String {
    match shell {
        Some(Shell::Posix) => format!("'{}'", value.replace('\'', "'\"'\"'")),
        Some(Shell::PowerShell) => format!("'{}'", value.replace('\'', "''")),
        None => value.to_owned(),
    }
}

fn format_value(
    value: VarValue,
    reference: &Reference,
    shell: Option<Shell>,
) -> Result<String, VarError> {
    let fmt = match &reference.formatter {
        Formatter::Raw => "",
        Formatter::Named(fmt) => fmt.as_str(),
    };
    match value {
        VarValue::Str(value) => {
            if fmt == "cargo-p" {
                return Err(VarError::Format {
                    at: reference.at,
                    msg: "cargo-p requires a list value".into(),
                });
            }
            Ok(quote(&value, shell))
        }
        VarValue::List(values) => Ok(match fmt {
            "cargo-p" => values
                .iter()
                .map(|value| format!("-p {}", quote(value, shell)))
                .collect::<Vec<_>>()
                .join(" "),
            "csv" => quote(&values.join(","), shell),
            "lines" => quote(&values.join("\n"), shell),
            "first" => quote(values.first().map(String::as_str).unwrap_or(""), shell),
            _ => values
                .iter()
                .map(|value| quote(value, shell))
                .collect::<Vec<_>>()
                .join(" "),
        }),
    }
}
