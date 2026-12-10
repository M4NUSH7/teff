//! The keyword rule every memory FTS query follows: words of 3 or more characters, lower-cased,
//! minus a fixed English stopword list; identifiers and paths are kept whole.

use std::collections::BTreeSet;

/// Most keywords one query carries.
const MAX_KEYWORDS: usize = 32;

const STOPWORDS: &[&str] = &[
    "about", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be",
    "because", "been", "before", "being", "both", "but", "by", "can", "could", "did", "do",
    "does", "doing", "done", "down", "each", "few", "for", "from", "further", "had", "has",
    "have", "having", "he", "her", "here", "hers", "him", "his", "how", "if", "in", "into",
    "is", "it", "its", "just", "may", "me", "might", "more", "most", "must", "my", "no", "not",
    "now", "of", "off", "on", "once", "only", "or", "other", "our", "ours", "out", "over",
    "own", "per", "same", "shall", "she", "should", "so", "some", "such", "than", "that", "the",
    "their", "theirs", "them", "then", "there", "these", "they", "this", "those", "through",
    "to", "too", "under", "until", "up", "upon", "us", "very", "was", "we", "were", "what",
    "when", "where", "which", "while", "who", "whom", "why", "will", "with", "without", "would",
    "yet", "you", "your", "yours",
];

fn is_stopword(word: &str) -> bool {
    STOPWORDS.binary_search(&word).is_ok()
}

/// True for a token that is one name: snake_case, CamelCase, `a::b`, a path or a file name.
fn is_identifier(token: &str) -> bool {
    token.contains('_')
        || token.contains("::")
        || token.contains('/')
        || token.contains('\\')
        || token.trim_matches('.').contains('.')
        || token.chars().skip(1).any(char::is_uppercase)
}

/// The keywords of `text`, in first-seen order without repeats.
pub fn keywords(text: &str) -> Vec<String> {
    keywords_with(text, &|_| false)
}

/// True when `text` has a two-letter word that is not a stopword, the only kind `keywords_with` asks `keep` about.
pub fn has_short_word(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|w| w.chars().count() == 2 && !is_stopword(&w.to_lowercase()))
}

/// Like `keywords`, keeping a two-letter word when `keep` (given lower-case) says it names an SOT keyword or symbol.
pub fn keywords_with(text: &str, keep: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut push = |word: String| {
        let n = word.chars().count();
        if (n >= 3 || (n == 2 && keep(&word))) && !is_stopword(&word) && seen.insert(word.clone()) {
            out.push(word);
        }
    };
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | ':' | '/' | '\\' | '.' | '-');
    for token in text.split(|c: char| !name_char(c)).filter(|t| !t.is_empty()) {
        let trimmed = token.trim_matches(|c: char| matches!(c, ':' | '/' | '\\' | '.' | '-'));
        if trimmed.is_empty() {
            continue;
        }
        if is_identifier(trimmed) {
            push(trimmed.to_lowercase());
        } else {
            for word in trimmed.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
                push(word.to_lowercase());
            }
        }
    }
    out.truncate(MAX_KEYWORDS);
    out
}

/// The FTS5 query for `text`: each keyword quoted, joined with `OR`; `None` when no keyword is left.
pub fn fts_query(text: &str) -> Option<String> {
    let words = keywords(text);
    (!words.is_empty()).then(|| {
        words
            .iter()
            .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ")
    })
}

/// Jaccard similarity of two keyword sets; two empty sets are not similar.
pub fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    a.intersection(b).count() as f64 / union as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopwords_are_sorted_for_binary_search() {
        assert!(STOPWORDS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn short_words_and_stopwords_drop_and_identifiers_stay_whole() {
        let k = keywords("Use the snake_case names in src/lib.rs and Foo::bar, not TabWidth!");
        assert_eq!(k, ["use", "snake_case", "names", "src/lib.rs", "foo::bar", "tabwidth"]);
    }

    #[test]
    fn query_quotes_and_joins() {
        assert_eq!(fts_query("tabs in Go files").as_deref(), Some("\"tabs\" OR \"files\""));
        assert_eq!(fts_query("a of it"), None);
    }

    #[test]
    fn a_known_two_letter_word_is_kept() {
        let known = |w: &str| matches!(w, "ci" | "go");
        assert_eq!(keywords_with("Why is CI red for Go in db code", &known), ["ci", "red", "go", "code"]);
        assert_eq!(keywords("Why is CI red for Go"), ["red"]);
        assert!(has_short_word("fix CI") && !has_short_word("fix the build"));
    }

    #[test]
    fn a_two_letter_stopword_is_not_a_short_word() {
        assert!(!has_short_word("fix the bug in parser"));
        assert!(!has_short_word("Is it up to us or me?"));
        assert!(has_short_word("fix the bug in CI"));
    }

    #[test]
    fn jaccard_of_sets() {
        let set = |s: &str| keywords(s).into_iter().collect::<BTreeSet<_>>();
        assert!((jaccard(&set("alpha beta gamma"), &set("alpha beta delta")) - 0.5).abs() < 1e-9);
        assert_eq!(jaccard(&BTreeSet::new(), &BTreeSet::new()), 0.0);
    }
}
