//! One form for everything that goes wrong: `{what}: {why}; next: {step}`.

const WHY: &str = ": ";
const NEXT: &str = "; next: ";

/// The parts of a text in that form; a text without them is all `what`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trouble {
    pub what: String,
    pub why: Option<String>,
    pub next: Option<String>,
}

// [SOT:help:trouble] Joins the parts; an empty `why` or `next` is left out. A separator inside a part gets a no-break space, so `split` finds the real one.
pub fn build(what: &str, why: &str, next: &str) -> String {
    let mut out = hold(&hold(what, NEXT), WHY);
    if !why.is_empty() {
        out.push_str(WHY);
        out.push_str(&hold(why, NEXT));
    }
    if !next.is_empty() {
        out.push_str(NEXT);
        out.push_str(&hold(next, NEXT));
    }
    out
}

/// Takes a text of [`build`] apart again; any other text splits at its first `: ` and its last `; next: `.
pub fn split(text: &str) -> Trouble {
    let (head, next) = match text.rsplit_once(NEXT) {
        Some((head, next)) => (head, Some(next)),
        None => (text, None),
    };
    let (what, why) = match head.split_once(WHY) {
        Some((what, why)) => (what, Some(why)),
        None => (head, None),
    };
    let part = |text: &str| free(&free(text, WHY), NEXT);
    Trouble {
        what: part(what),
        why: why.map(part),
        next: next.map(part),
    }
}

/// `separator` with its last space made a no-break one.
fn held(separator: &str) -> String {
    format!("{}\u{a0}", separator.trim_end())
}

fn hold(text: &str, separator: &str) -> String {
    text.replace(separator, &held(separator))
}

fn free(text: &str, separator: &str) -> String {
    text.replace(&held(separator), separator)
}

#[cfg(test)]
mod tests {
    use super::{Trouble, build, split};

    fn trouble(what: &str, why: &str, next: &str) -> Trouble {
        let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
        Trouble { what: what.into(), why: some(why), next: some(next) }
    }

    #[test]
    fn the_form_is_plain_text() {
        assert_eq!(
            build("The handoff was not written", "the disk is full", "/handoff to try again"),
            "The handoff was not written: the disk is full; next: /handoff to try again"
        );
        assert_eq!(build("You stopped this answer", "", "send a message to go on"), "You stopped this answer; next: send a message to go on");
        assert_eq!(build("Saved", "", ""), "Saved");
    }

    #[test]
    fn every_part_comes_back() {
        for (what, why, next) in [
            ("The network is down", "no route", "check the cable"),
            ("Not run: git commit -m \"fix: a; b\"", "Your rule \"git: no\" never allows this.", "/permissions shows the rule"),
            ("Stopped: a", "It said: \"one: two; three\"; then it ended", "try: again; or stop"),
            ("a; next: b", "c; next: d: e", "f; next: g"),
            ("Only what: it is", "", ""),
            ("Stopped: a", "", "go on: now"),
            ("What", "why: because", ""),
        ] {
            assert_eq!(split(&build(what, why, next)), trouble(what, why, next), "{what}");
        }
    }

    #[test]
    fn any_other_text_splits_too() {
        assert_eq!(split("plain words"), trouble("plain words", "", ""));
        assert_eq!(split(""), trouble("", "", ""));
        assert_eq!(split("no plan: write one; next: use the plan tool"), trouble("no plan", "write one", "use the plan tool"));
        assert_eq!(split("see https://example.com; it helps"), trouble("see https://example.com; it helps", "", ""));
    }
}
