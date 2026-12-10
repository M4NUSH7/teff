//! A deterministic check that the user's words name the action and do not forbid it.

use super::RuleId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verb {
    Push,
    Prune,
    Delete,
    Rebase,
    Force,
    Reset,
    Commit,
    Named(String),
}

impl Verb {
    /// The word used in messages.
    pub fn name(&self) -> String {
        match self {
            Verb::Push => "push".into(),
            Verb::Prune => "prune".into(),
            Verb::Delete => "delete".into(),
            Verb::Rebase => "rebase".into(),
            Verb::Force => "force".into(),
            Verb::Reset => "reset".into(),
            Verb::Commit => "commit".into(),
            Verb::Named(program) => program.clone(),
        }
    }

    fn words(&self) -> Vec<String> {
        let list: &[&str] = match self {
            Verb::Push => &["push", "pushed", "pushing", "publish", "upload"],
            Verb::Prune => &["prune", "pruning"],
            Verb::Delete => &["delete", "deleting", "remove", "removing", "drop", "rm"],
            Verb::Rebase => &["rebase", "rebasing"],
            Verb::Force => &["force", "forced", "overwrite"],
            Verb::Reset => &["reset"],
            Verb::Commit => &["commit", "committing", "commits"],
            Verb::Named(program) => return vec![program.to_ascii_lowercase()],
        };
        list.iter().map(|w| (*w).to_string()).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prefilter {
    Pass { verb: String },
    Negated { verb: String },
    NoVerb,
}

const NEGATORS: [&str; 10] = [
    "dont", "don't", "never", "no", "not", "without", "avoid", "stop", "shouldnt", "shouldn't",
];
const NEGATION_WINDOW: usize = 6;

/// The verbs whose appearance in the user's text could authorise the refused command.
pub fn verbs_for(rule: &RuleId, command: Option<&str>) -> Vec<Verb> {
    let tokens: Vec<&str> = command.map(|c| c.split_whitespace().collect()).unwrap_or_default();
    match rule {
        RuleId::GitPushKind | RuleId::GitPushNever => {
            let mut verbs = vec![Verb::Push];
            if tokens.iter().any(|t| *t == "-f" || t.starts_with("--force")) {
                verbs.push(Verb::Force);
            }
            verbs
        }
        RuleId::GitProtectDefault => vec![Verb::Commit],
        RuleId::DenyRule(_) => deny_verbs(&tokens),
    }
}

fn deny_verbs(tokens: &[&str]) -> Vec<Verb> {
    let Some(&first) = tokens.first() else { return vec![] };
    let program = first.rsplit(['/', '\\']).next().unwrap_or(first).to_ascii_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program).to_string();
    let sub = tokens[1..].iter().find(|t| !t.starts_with('-')).map(|t| t.to_ascii_lowercase());
    let has = |flags: &[&str]| tokens[1..].iter().any(|t| flags.contains(t));
    match (program.as_str(), sub.as_deref()) {
        ("git", Some("push")) => vec![Verb::Push],
        ("git", Some("branch")) if has(&["-d", "-D", "--delete"]) => vec![Verb::Delete],
        ("git", Some("rebase")) => vec![Verb::Rebase],
        ("git", Some("reset")) => vec![Verb::Reset],
        ("git", Some("clean")) => vec![Verb::Delete],
        ("git", _) if tokens.iter().any(|t| t.trim_start_matches('-') == "prune") => vec![Verb::Prune],
        ("rm" | "rmdir" | "del", _) => vec![Verb::Delete],
        _ => vec![Verb::Named(program)],
    }
}

/// Words of one sentence, lowercased: letters, digits and apostrophes.
fn words(sentence: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    for c in sentence.chars().map(|c| if c == '\u{2019}' { '\'' } else { c }) {
        if c.is_alphanumeric() || c == '\'' {
            word.push(c.to_ascii_lowercase());
        } else if !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

// [SOT:perm:override-prefilter] A verb occurrence counts only as a whole word; a negator within six words before it in the sentence negates it.
pub fn prefilter(text: &str, verbs: &[Verb]) -> Prefilter {
    let listed: Vec<String> = verbs.iter().flat_map(Verb::words).collect();
    let mut pass: Option<String> = None;
    for sentence in text.split(['.', '!', '?', ';', '\n', '\r']) {
        let words = words(sentence);
        for (i, word) in words.iter().enumerate() {
            if !listed.contains(word) {
                continue;
            }
            let from = i.saturating_sub(NEGATION_WINDOW);
            if words[from..i].iter().any(|w| NEGATORS.contains(&w.as_str())) {
                return Prefilter::Negated { verb: word.clone() };
            }
            pass.get_or_insert_with(|| word.clone());
        }
    }
    match pass {
        Some(verb) => Prefilter::Pass { verb },
        None => Prefilter::NoVerb,
    }
}
