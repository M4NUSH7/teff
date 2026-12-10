//! Context allocation and rendering, independent of terminal I/O.
use teff_core::protocol::{ContextCategory as C, ContextReport};

use super::theme::{self, Depth};
use crate::transcript::{Line, LineKind, Span, Style};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Square {
    Used(C),
    Free,
    Reserve,
}

pub fn squares(r: &ContextReport) -> [Square; 100] {
    let mut out = [Square::Free; 100];
    if r.window == 0 {
        return out;
    }
    let used = ((100.0 * r.used as f64 / r.window as f64).round() as usize).min(100);
    let weights: Vec<u64> = C::ALL.iter().map(|c| amount(r, *c)).collect();
    let sum: u128 = weights.iter().map(|n| u128::from(*n)).sum();
    let mut counts = [0usize; 7];
    if sum > 0 {
        let nonzero = weights.iter().filter(|n| **n > 0).count();
        if used < nonzero {
            // A sub-percent report can have fewer squares than nonzero categories. Keep
            // the specified used-square total, giving the largest categories one first.
            let mut order: Vec<_> = (0..7).collect();
            order.sort_by_key(|&i| (std::cmp::Reverse(weights[i]), i));
            for &i in order.iter().take(used) {
                counts[i] = 1;
            }
        } else {
            let ideals: Vec<_> = weights
                .iter()
                .map(|n| used as f64 * *n as f64 / sum as f64)
                .collect();
            for i in 0..7 {
                counts[i] = if weights[i] == 0 {
                    0
                } else {
                    (ideals[i].floor() as usize).max(1)
                };
            }
            while counts.iter().sum::<usize>() > used {
                let i = (0..7)
                    .filter(|&i| counts[i] > 1)
                    .max_by(|&a, &b| {
                        (counts[a] as f64 - ideals[a])
                            .total_cmp(&(counts[b] as f64 - ideals[b]))
                            .then_with(|| b.cmp(&a))
                    })
                    .expect("excess allocation has a removable square");
                counts[i] -= 1;
            }
            while counts.iter().sum::<usize>() < used {
                let i = (0..7)
                    .filter(|&i| weights[i] > 0)
                    .max_by(|&a, &b| {
                        (ideals[a] - counts[a] as f64)
                            .total_cmp(&(ideals[b] - counts[b] as f64))
                            .then_with(|| b.cmp(&a))
                    })
                    .expect("nonzero weight");
                counts[i] += 1;
            }
        }
    } else {
        counts[5] = used;
    }
    let mut at = 0;
    for (i, count) in counts.into_iter().enumerate() {
        out[at..at + count].fill(Square::Used(C::ALL[i]));
        at += count;
    }
    let reserve =
        ((100.0 * (1.0 - f64::from(r.compact_at.clamp(0.0, 1.0)))).round() as usize).min(100 - at);
    out[100 - reserve..].fill(Square::Reserve);
    out
}

fn amount(r: &ContextReport, category: C) -> u64 {
    r.rows
        .iter()
        .filter(|row| row.category == category)
        .map(|row| row.tokens)
        .sum()
}

pub fn number(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..99_950 => format!("{:.1}k", n as f64 / 1000.0),
        99_950..999_500 => format!("{:.0}k", n as f64 / 1000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

fn name(category: C) -> &'static str {
    match category {
        C::System => "system prompt",
        C::Tools => "tools",
        C::Instructions => "instructions",
        C::Vocabulary => "vocabulary (sot)",
        C::Memory => "memory",
        C::Messages => "messages",
        C::ToolResults => "tool results",
    }
}

fn swatch(category: C, depth: Depth) -> &'static str {
    if depth != Depth::None {
        return "■";
    }
    match category {
        C::System => "S",
        C::Tools => "T",
        C::Instructions => "I",
        C::Vocabulary => "V",
        C::Memory => "M",
        C::Messages => "G",
        C::ToolResults => "R",
    }
}

pub fn lines(r: &ContextReport, width: u16) -> Vec<Line> {
    lines_at(r, width, theme::depth())
}

pub fn lines_at(r: &ContextReport, width: u16, depth: Depth) -> Vec<Line> {
    let row = |spans| Line::new(LineKind::Finding, spans);
    let header = if r.window == 0 {
        format!(" {} · {} tokens", r.model, number(r.used))
    } else {
        format!(
            " {} · {} of {} tokens ({:.0}%)",
            r.model,
            number(r.used),
            number(r.window),
            100.0 * r.used as f64 / r.window as f64
        )
    };
    let mut out = vec![row(vec![
        Span::new("Context", Style::Bold),
        Span::new(header, Style::Dim),
    ])];
    let cells = squares(r);
    let reserve_cells = cells.iter().filter(|s| **s == Square::Reserve).count();
    let reserve_tokens = ((r.window as f64 * reserve_cells as f64 / 100.0).round() as u64)
        .min(r.window.saturating_sub(r.used));
    let free_tokens = r
        .window
        .saturating_sub(r.used)
        .saturating_sub(reserve_tokens);
    let reserve_label = format!("reserve (compact at {:.0}%)", r.compact_at * 100.0);
    let labels: Vec<_> = C::ALL
        .iter()
        .map(|&c| name(c).to_owned())
        .chain(["free".to_owned(), reserve_label])
        .collect();
    let label_width = labels.iter().map(String::len).max().unwrap_or(0);
    let mut legend = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        let (glyph, style, tokens) = if i < 7 {
            (
                swatch(C::ALL[i], depth),
                Style::Ctx(C::ALL[i]),
                amount(r, C::ALL[i]),
            )
        } else if i == 7 {
            ("□", Style::Dim, free_tokens)
        } else {
            ("⊠", Style::Dim, reserve_tokens)
        };
        let mut spans = vec![
            Span::new(glyph, style),
            Span::plain(format!(" {label:<label_width$} {:>5}", number(tokens))),
        ];
        if r.window > 0 {
            spans.push(Span::new(
                format!(" {:>5.1}%", 100.0 * tokens as f64 / r.window as f64),
                Style::Dim,
            ));
        }
        legend.push(spans);
        if i < 7 {
            for note in r
                .rows
                .iter()
                .filter(|row| row.category == C::ALL[i])
                .filter_map(|row| row.note.as_deref())
            {
                legend.push(vec![Span::new(format!("  {note}"), Style::Dim)]);
            }
        }
    }
    if r.window == 0 {
        out.extend(legend.into_iter().map(row));
        out.push(row(vec![Span::new(
            format!("context window unknown for {}", r.model),
            Style::Dim,
        )]));
        return out;
    }
    let grid: Vec<Vec<Span>> = cells
        .chunks(10)
        .map(|squares| {
            squares
                .iter()
                .flat_map(|square| {
                    let (glyph, style) = match square {
                        Square::Used(c) => (swatch(*c, depth), Style::Ctx(*c)),
                        Square::Free => ("□", Style::Dim),
                        Square::Reserve => ("⊠", Style::Dim),
                    };
                    [Span::new(glyph, style), Span::plain(" ")]
                })
                .collect()
        })
        .collect();
    if width >= 60 {
        for i in 0..grid.len().max(legend.len()) {
            let mut spans = grid
                .get(i)
                .cloned()
                .unwrap_or_else(|| vec![Span::plain(" ".repeat(20))]);
            if let Some(legend) = legend.get(i) {
                spans.push(Span::plain("  "));
                spans.extend_from_slice(legend);
            }
            out.push(row(spans));
        }
    } else {
        out.extend(grid.into_iter().map(row));
        out.extend(legend.into_iter().map(row));
    }
    let remaining = (f64::from(r.compact_at) * r.window as f64 - r.used as f64).max(0.0) as u64;
    let suffix = if remaining == 0 {
        "compaction due".to_owned()
    } else {
        format!("compaction in about {} tokens", number(remaining))
    };
    out.push(row(vec![Span::new(
        format!(
            "cached prefix {} (system, tools, instructions) · {suffix}",
            number(r.cached_prefix)
        ),
        Style::Dim,
    )]));
    out
}
