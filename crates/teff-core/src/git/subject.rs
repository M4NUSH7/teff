use crate::models::Models;
use crate::protocol::Role;
use crate::utility::{self, Recorder};

pub fn prefix(kind: &str) -> &str {
    match kind {
        "feature" => "feat",
        "fix" | "refactor" | "docs" | "chore" => kind,
        _ => "feat",
    }
}

pub fn valid(subject: &str, ids: &[String]) -> bool {
    if subject.chars().count() > 72
        || subject.contains(['\r', '\n'])
        || subject.chars().any(char::is_control)
    {
        return false;
    }
    let Some((kind, body)) = subject.split_once(": ") else {
        return false;
    };
    if body.trim().is_empty() {
        return false;
    }
    let kind = if let Some((kind, scope)) = kind.split_once('(') {
        if !scope.ends_with(')') || scope.len() < 2 {
            return false;
        }
        kind
    } else {
        kind
    };
    if !matches!(kind, "feat" | "fix" | "refactor" | "docs" | "chore") {
        return false;
    }
    let lower = subject.to_lowercase();
    !["co-authored", "signed-off", "generated", "teff"]
        .iter()
        .any(|w| lower.contains(w))
        && !ids
            .iter()
            .filter(|s| !s.is_empty())
            .any(|s| lower.contains(&s.to_lowercase()))
}

pub fn fallback(kind: &str, title: &str, ids: &[String]) -> String {
    let clean = title
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let subject: String = format!("{}: {}", prefix(kind), clean.trim())
        .chars()
        .take(72)
        .collect();
    if valid(&subject, ids) {
        return subject;
    }
    let mut body = clean;
    for word in ["co-authored", "signed-off", "generated", "teff"]
        .iter()
        .copied()
        .chain(ids.iter().map(String::as_str))
        .filter(|w| !w.is_empty())
    {
        while let Some(at) = body.to_ascii_lowercase().find(&word.to_ascii_lowercase()) {
            body.replace_range(at..at + word.len(), "");
        }
    }
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{}: {}",
        prefix(kind),
        if body.is_empty() {
            "update files"
        } else {
            &body
        }
    )
    .chars()
    .take(72)
    .collect()
}

#[allow(clippy::too_many_arguments)]
pub async fn generate(
    models: &dyn Models,
    kind: &str,
    understanding: &str,
    title: &str,
    paths: &[String],
    ids: &[String],
    rec: Option<Recorder<'_>>,
) -> String {
    let system = "Write only one commit subject: kind: subject, at most 72 characters. Kinds: feat, fix, refactor, docs, chore. No attribution, co-authored, signed-off, generated, tool names, model names or provider names.";
    let prompt = format!(
        "kind: {}\nunderstanding: {understanding}\ntask: {title}\nchanged paths: {}",
        prefix(kind),
        paths.join(", ")
    );
    let mut asked = prompt.clone();
    for _ in 0..2 {
        match utility::complete(models, Role::Utility, system, &asked, 96, rec).await {
            Ok(reply) => {
                let line = reply.lines().next().unwrap_or("").trim();
                if valid(line, ids) {
                    return line.into();
                }
            }
            Err(_) => break,
        }
        asked = format!(
            "{prompt}\nPrevious subject was invalid. Return one valid subject without attribution."
        );
    }
    fallback(kind, title, ids)
}
