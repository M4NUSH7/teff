//! The shell output cut (plan sections 19 and 25): head and tail lines, error lines from the
//! middle, `… n lines omitted …` markers. Public so the replay benchmark runs this code.

use std::sync::OnceLock;

use regex::Regex;

use crate::tool::half_size_ok;

fn interesting() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(error|failed|failure|panic|exception|fatal|traceback|denied|warning)\b")
            .expect("error-line pattern")
    })
}

/// True for a line the cut keeps from the middle, and the pattern `error` is taken from.
pub fn is_error_line(line: &str) -> bool {
    interesting().is_match(line)
}

fn marker(n: usize) -> String {
    format!("… {n} lines omitted …")
}

/// A candidate of at most `max_chars` characters: the first 40% and last 40% of the budget as
/// whole lines, plus lines from the middle that match the error pattern until the budget is
/// used. `None` when the output already fits, or when the candidate is not at most half the
/// original (the half-size rule). The caller adds the blob and the marker line.
pub fn cut(output: &str, max_chars: usize) -> Option<String> {
    if output.chars().count() <= max_chars {
        return None;
    }
    let lines: Vec<&str> = output.lines().collect();
    let head_budget = max_chars * 40 / 100;
    let tail_budget = max_chars * 40 / 100;

    // Whole lines from the start, then from the end, without overlap.
    let mut head: Vec<String> = Vec::new();
    let mut used = 0;
    let mut head_end = 0;
    for line in &lines {
        let cost = line.chars().count() + 1;
        if used + cost > head_budget {
            break;
        }
        used += cost;
        head.push((*line).to_string());
        head_end += 1;
    }
    if head.is_empty()
        && let Some(first) = lines.first()
    {
        // One enormous first line: keep its start rather than nothing.
        head.push(first.chars().take(head_budget.saturating_sub(1)).collect());
        head_end = 1;
    }

    let mut tail: Vec<String> = Vec::new();
    let mut used = 0;
    let mut tail_start = lines.len();
    for line in lines[head_end..].iter().rev() {
        let cost = line.chars().count() + 1;
        if used + cost > tail_budget {
            break;
        }
        used += cost;
        tail.push((*line).to_string());
        tail_start -= 1;
    }
    if tail.is_empty() && tail_start > head_end {
        let last = lines[tail_start - 1];
        let chars: Vec<char> = last.chars().collect();
        let keep = tail_budget.saturating_sub(1).min(chars.len());
        tail.push(chars[chars.len() - keep..].iter().collect());
        tail_start -= 1;
    }
    tail.reverse();

    // Middle: matching lines, in order, while the rest of the budget lasts.
    let mut middle: Vec<usize> = Vec::new();
    let mut used = head.iter().chain(&tail).map(|l| l.chars().count() + 1).sum::<usize>();
    for (i, line) in lines.iter().enumerate().take(tail_start).skip(head_end) {
        if !is_error_line(line) {
            continue;
        }
        let cost = line.chars().count() + 1 + 24;
        if used + cost > max_chars {
            break;
        }
        used += cost;
        middle.push(i);
    }

    loop {
        let candidate = render(&lines, &head, head_end, &middle, tail_start, &tail);
        if candidate.chars().count() <= max_chars {
            return half_size_ok(output.len(), candidate.len()).then_some(candidate);
        }
        // Over budget (the markers cost characters): give up one line at a time, the last
        // middle line first.
        if middle.pop().is_some() {
            continue;
        }
        if !tail.is_empty() && tail.len() >= head.len() {
            tail.remove(0);
            tail_start += 1;
        } else if head.pop().is_some() {
            head_end = head.len();
        } else {
            return None;
        }
    }
}

fn render(
    lines: &[&str],
    head: &[String],
    head_end: usize,
    middle: &[usize],
    tail_start: usize,
    tail: &[String],
) -> String {
    let mut out: Vec<String> = head.to_vec();
    let mut at = head_end;
    for &i in middle {
        if i > at {
            out.push(marker(i - at));
        }
        out.push(lines[i].to_string());
        at = i + 1;
    }
    if tail_start > at {
        out.push(marker(tail_start - at));
    }
    out.extend(tail.iter().cloned());
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_means_untouched() {
        assert_eq!(cut("short", 100), None);
    }

    #[test]
    fn keeps_head_tail_and_error_lines() {
        let mut lines: Vec<String> = (0..2000).map(|i| format!("line {i}")).collect();
        lines[1000] = "boom: fatal error here".into();
        let text = lines.join("\n");
        let c = cut(&text, 400).expect("a cut");
        assert!(c.starts_with("line 0\n"));
        assert!(c.ends_with("line 1999"));
        assert!(c.contains("boom: fatal error here"));
        assert!(c.contains("lines omitted"));
        assert!(c.chars().count() <= 400);
    }

    #[test]
    fn a_cut_that_is_not_half_is_refused() {
        // Barely over the limit: the candidate cannot be at most half the original.
        let text = "x\n".repeat(60);
        assert_eq!(cut(&text, 100), None);
    }
}
