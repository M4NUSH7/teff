//! Tags for a span of work or a question: the path rule first, then one decision request (47-05).

use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Decoded, MAX_QUESTIONS};
use teff_gate::templates::{self, TemplateId, Vars};

use crate::sot::Vocabulary;

/// The probability of yes at which a keyword is kept (the sieve rule, MEM-14).
pub const PICK_AT: f32 = 0.30;

/// The sorted, deduplicated tags of the active keywords whose globs match `paths`.
pub fn tags_by_path(vocab: &Vocabulary, paths: &[String]) -> Vec<String> {
    let mut tags: Vec<String> = paths
        .iter()
        .flat_map(|p| vocab.tags_for_path(p))
        .collect();
    tags.sort();
    tags.dedup();
    tags
}

/// Lower-cased words with `-` folded into a space.
fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .replace('-', " ")
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// Whether `needle` occurs in `hay` as a run of whole words.
fn words_contain(hay: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && needle.len() <= hay.len()
        && hay.windows(needle.len()).any(|w| w == needle)
}

/// The active keywords whose name or alias occurs in `phrase`; no model.
pub fn resolve_phrase(vocab: &Vocabulary, phrase: &str) -> Vec<String> {
    let hay = words(phrase);
    let mut out: Vec<String> = vocab
        .active()
        .filter(|k| {
            words_contain(&hay, &words(&k.name))
                || vocab
                    .aliases(&k.name)
                    .iter()
                    .any(|a| words_contain(&hay, &words(a)))
        })
        .map(|k| k.name.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The path globs of the named active keywords, in file order, deduplicated.
pub fn globs_for(vocab: &Vocabulary, tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in vocab.active() {
        if !tags.contains(&k.name) {
            continue;
        }
        for p in &k.paths {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
    }
    out
}

// [SOT:mem:tags] One decision request over the vocabulary; keeps the keywords at 0.30 or more.
pub fn pick_tags(asker: &Asker, vocab: &Vocabulary, text: &str) -> Vec<String> {
    if !asker.has_model_tier() {
        return resolve_phrase(vocab, text);
    }
    let active: Vec<_> = vocab.active().collect();
    if active.is_empty() {
        return Vec::new();
    }
    let items: Vec<_> = active
        .chunks(MAX_QUESTIONS)
        .map(|chunk| {
            let mut vars = Vars::new(asker.counter()).set("text", text);
            for k in chunk {
                let mut parts: Vec<(&str, &str)> = vec![
                    ("name", k.name.as_str()),
                    ("description", k.description.as_str()),
                ];
                for alias in vocab.aliases(&k.name) {
                    parts.push(("alias", alias.as_str()));
                }
                vars = vars.item("keywords", &parts);
            }
            let rendered = templates::render(TemplateId::SotKeywordMemory, &vars);
            (rendered.card, rendered.questions)
        })
        .collect();
    let mut picked: Vec<String> = Vec::new();
    let mut known = false;
    for (chunk, answers) in active.chunks(MAX_QUESTIONS).zip(asker.ask_batch(Use::SotKeyword, &items)) {
        for (k, a) in chunk.iter().zip(answers) {
            if !matches!(a.decoded, Decoded::Unknown) {
                known = true;
            }
            if a.probabilities.first().is_some_and(|p| *p >= PICK_AT) {
                picked.push(k.name.clone());
            }
        }
    }
    if !known {
        return resolve_phrase(vocab, text);
    }
    picked.sort();
    picked.dedup();
    picked
}

/// The path rule, else `pick_tags` when an asker is given, else `resolve_phrase`.
pub fn tags_for_span(asker: Option<&Asker>, vocab: &Vocabulary, paths: &[String], text: &str) -> Vec<String> {
    let by_path = tags_by_path(vocab, paths);
    if !by_path.is_empty() {
        return by_path;
    }
    match asker {
        Some(asker) => pick_tags(asker, vocab, text),
        None => resolve_phrase(vocab, text),
    }
}
