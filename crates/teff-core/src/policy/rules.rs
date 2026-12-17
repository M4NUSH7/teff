//! `tool(pattern)` rules of plan 14.

use super::parse::Segment;
use super::seen::Seen;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub tool: String,
    pub pattern: String,
    pub raw: String,
}

/// Parse `tool(pattern)`. `None` if the string is not a rule.
pub fn parse_rule(raw: &str) -> Option<Rule> {
    let raw_trim = raw.trim();
    let open = raw_trim.find('(')?;
    let close = raw_trim.rfind(')')?;
    if close != raw_trim.len() - 1 || open == 0 {
        return None;
    }
    let tool = raw_trim[..open].trim();
    if tool.is_empty() || tool.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    Some(Rule {
        tool: tool.to_string(),
        pattern: raw_trim[open + 1..close].to_string(),
        raw: raw_trim.to_string(),
    })
}

pub fn glob_match(pat: &str, text: &str, case_insensitive: bool) -> bool {
    let (p, t) = if case_insensitive {
        (
            pat.to_ascii_lowercase().chars().collect::<Vec<_>>(),
            text.to_ascii_lowercase().chars().collect::<Vec<_>>(),
        )
    } else {
        (pat.chars().collect(), text.chars().collect())
    };
    glob(&p, &t)
}

/// One command of an action: the line, its segments as written and the segments that really run.
pub struct Line {
    pub whole: String,
    pub written: Vec<Segment>,
    pub seen: Vec<Seen>,
}

/// Deny: the line, a segment as written or a segment that runs (or a wrapper around it) of either command matches.
pub fn shell_deny(pat: &str, lines: &[Line]) -> bool {
    lines.iter().any(|l| {
        glob_match(pat, &l.whole, false)
            || l.written.iter().any(|s| glob_match(pat, &s.raw, false))
            || l.seen.iter().any(|e| e.names().any(|n| glob_match(pat, n, false)))
    })
}

/// Allow: every segment that runs, of both commands, is named by the pattern, itself or through a wrapper the pattern spells out.
pub fn shell_allow(pat: &str, lines: &[Line]) -> bool {
    lines.iter().all(|l| {
        if l.seen.is_empty() {
            return glob_match(pat, &l.whole, false);
        }
        l.seen.iter().all(|e| e.names().any(|n| glob_match(pat, n, false)))
    })
}

fn glob(pat: &[char], text: &[char]) -> bool {
    let mut pi = 0;
    let mut ti = 0;
    let mut star_p = None;
    let mut star_t = 0;
    while ti < text.len() {
        if pi < pat.len() && pat[pi] == '*' {
            pi += 1;
            star_p = Some(pi);
            star_t = ti;
        } else if pi < pat.len() && pat[pi] == text[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            pi = sp;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}
