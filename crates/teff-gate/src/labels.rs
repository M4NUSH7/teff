use std::collections::BTreeMap;
use crate::protocol::{Answer, Decoded, Kind, Question, decode_with_band};

const SLUG_MAX: usize = 32;
const SUM_TOLERANCE: f64 = 0.05;

/// [SOT:judge:labels] `(label, description)` per option, in option order; a noul question has none.
pub fn labels_for(q: &Question) -> Vec<(String, String)> {
    if q.kind == Kind::Noul {
        return vec![];
    }
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    q.options
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let base: String = text
                .to_lowercase()
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '_' })
                .collect();
            let n = seen.entry(base.clone()).or_default();
            *n += 1;
            let slug = if *n > 1 { format!("{base}_{n}") } else { base };
            let slug: String = slug.chars().take(SLUG_MAX).collect();
            (format!("{i}_{slug}"), text.clone())
        })
        .collect()
}

/// One probability per option in option order, renormalised to sum 1; `Err` on any mismatch.
pub fn probabilities_from_labels(q: &Question, got: &BTreeMap<String, f32>) -> Result<Vec<f32>, String> {
    let labels = labels_for(q);
    if labels.is_empty() {
        return Err("question has no labels".into());
    }
    if let Some(extra) = got.keys().find(|k| !labels.iter().any(|(l, _)| l == *k)) {
        return Err(format!("unknown label {extra}"));
    }
    let mut p = Vec::with_capacity(labels.len());
    for (label, _) in &labels {
        let v = *got.get(label).ok_or_else(|| format!("missing label {label}"))?;
        if !v.is_finite() || v < 0.0 {
            return Err(format!("bad value for {label}"));
        }
        p.push(v);
    }
    let sum: f64 = p.iter().map(|&v| f64::from(v)).sum();
    if (sum - 1.0).abs() > SUM_TOLERANCE {
        return Err(format!("probabilities sum to {sum}"));
    }
    Ok(p.into_iter().map(|v| (f64::from(v) / sum) as f32).collect())
}

/// Decodes probabilities with the shared decoder; a wrong count gives an unknown answer.
pub fn answer_from_probabilities(q: &Question, p: Vec<f32>, band: (f32, f32), checkpoint: &str) -> Answer {
    let expected = if q.kind == Kind::Noul { 1 } else { q.options.len() };
    let decoded = if p.len() == expected && expected > 0 {
        decode_with_band(q.kind, &p, band)
    } else {
        Decoded::Unknown
    };
    Answer { probabilities: p, decoded, checkpoint: checkpoint.into(), cached: false }
}
