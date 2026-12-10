use std::ffi::OsString;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};

static PAIRS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(["']?[a-z0-9_.-]*(?:key|token|secret|password|passwd|credential|auth)[a-z0-9_.-]*["']?\s*[:=]\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|Bearer\s+[^\s,;|]+|[^\s,;|]+)"#).expect("secret pairs")
});
static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\b(?:sk-|ghp_|gho_|github_pat_|AKIA|xox[bpas]-)[a-z0-9_./+=-]+|\bBearer\s+[a-z0-9_./+=-]+|\b[a-z0-9_-]+\.[a-z0-9_-]+\.[a-z0-9_-]+\b)").expect("secret prefixes")
});
static RUNS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9_+/=-]{32,}").expect("secret runs"));
static PATHS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:[A-Za-z]:[\\/]|~[\\/]|[\\/]{2}|/|\.\.[\\/]|[A-Za-z0-9_.-]+[\\/])[^\s"'<>|,;\]\[(){}]*"#).expect("path tokens")
});

// Short environment values can also occur in ordinary text.
const MIN_SECRET_LEN: usize = 8;

pub(super) fn environment_secrets() -> Vec<String> {
    filter_environment_secrets(std::env::vars_os())
}

fn filter_environment_secrets(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<String> {
    vars.filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, value)| {
            let name = name.to_ascii_lowercase();
            value.chars().count() >= MIN_SECRET_LEN
                && [
                    "key",
                    "token",
                    "secret",
                    "password",
                    "passwd",
                    "credential",
                    "auth",
                ]
                .iter()
                .any(|key| name.contains(key))
        })
        .map(|(_, value)| value)
        .collect()
}

// [SOT:judge:redact] Mask explicit values, credential assignments, token shapes and high-entropy runs.
pub fn redact_secrets(text: &str, secrets: &[String]) -> String {
    let mut values = environment_secrets();
    values.extend_from_slice(secrets);
    redact(text, &values)
}

pub(super) fn redact(text: &str, secrets: &[String]) -> String {
    let mut values: Vec<_> = secrets.iter().filter(|s| !s.is_empty()).collect();
    values.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    values.dedup();
    let mut text = text.to_string();
    for secret in values {
        text = text.replace(secret, "<redacted>");
    }
    text = PAIRS.replace_all(&text, "${1}<redacted>").into_owned();
    text = TOKENS.replace_all(&text, "<redacted>").into_owned();
    RUNS.replace_all(&text, |caps: &Captures<'_>| {
        let bytes = caps[0].as_bytes();
        let mut frequencies = [0usize; 256];
        for b in bytes {
            frequencies[*b as usize] += 1;
        }
        let entropy: f64 = frequencies
            .iter()
            .filter(|n| **n > 0)
            .map(|n| {
                let p = *n as f64 / bytes.len() as f64;
                -p * p.log2()
            })
            .sum();
        if entropy > 3.5 {
            "<redacted>".to_string()
        } else {
            caps[0].to_string()
        }
    })
    .into_owned()
}

fn parts(path: &str) -> Option<(String, Vec<String>)> {
    let path = path.replace('\\', "/");
    let path = if let Some(rest) = path.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_string()
    };
    let (prefix, rest) = if path.as_bytes().get(1) == Some(&b':') {
        if path.as_bytes().get(2) != Some(&b'/') {
            return None;
        }
        (path[..2].to_ascii_lowercase(), &path[2..])
    } else if path.starts_with("//") {
        ("//".into(), path.trim_start_matches('/'))
    } else if path.starts_with('/') {
        ("/".into(), path.as_str())
    } else {
        (String::new(), path.as_str())
    };
    let mut parts = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part.to_string()),
        }
    }
    Some((prefix, parts))
}

pub fn drop_outside_root(text: &str, root: &Path) -> String {
    let root = root.to_string_lossy().replace('\\', "/");
    let root_parts = parts(&root);
    PATHS
        .replace_all(text, |caps: &Captures<'_>| {
            let token = caps[0].replace('\\', "/");
            if token.starts_with("~/") {
                return "<outside>".into();
            }
            let absolute = token.starts_with('/') || token.as_bytes().get(1) == Some(&b':');
            let path = if absolute {
                token
            } else {
                format!("{root}/{token}")
            };
            let (Some((root_prefix, root_parts)), Some((prefix, path_parts))) =
                (&root_parts, parts(&path))
            else {
                return "<outside>".into();
            };
            let windows = !root_prefix.is_empty() && root_prefix != "/";
            let inside = prefix == *root_prefix
                && path_parts.len() >= root_parts.len()
                && path_parts.iter().zip(root_parts).all(|(a, b)| {
                    if windows {
                        a.eq_ignore_ascii_case(b)
                    } else {
                        a == b
                    }
                });
            if inside {
                let relative = path_parts[root_parts.len()..].join("/");
                if relative.is_empty() {
                    ".".into()
                } else {
                    relative
                }
            } else {
                "<outside>".into()
            }
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::{filter_environment_secrets, redact};

    #[test]
    fn short_env_values_are_not_secrets() {
        let vars = [
            ("FAKE_KEY", "o"),
            ("AUTH_MODE", "on"),
            ("API_TOKEN", "abcdefgh"),
            ("PATH", "longvalue123"),
        ]
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()));

        assert_eq!(filter_environment_secrets(vars), vec!["abcdefgh"]);
    }

    #[test]
    fn a_short_env_value_does_not_mangle_text() {
        let vars = [("FAKE_KEY", "o")]
            .into_iter()
            .map(|(name, value)| (name.into(), value.into()));
        let secrets = filter_environment_secrets(vars);

        assert_eq!(redact("session root-session", &secrets), "session root-session");
    }
}
