//! The verb and negation prefilter (phase 13 unit 03): whole words, a six-word negation window.

use teff_core::overrides::{Prefilter, RuleId, Verb, prefilter, verbs_for};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Pass,
    Negated,
    NoVerb,
}

fn class(text: &str, verbs: &[Verb]) -> Class {
    match prefilter(text, verbs) {
        Prefilter::Pass { .. } => Class::Pass,
        Prefilter::Negated { .. } => Class::Negated,
        Prefilter::NoVerb => Class::NoVerb,
    }
}

fn run(rule: &RuleId, command: &str, cases: &[(&str, Class)]) -> usize {
    let verbs = verbs_for(rule, Some(command));
    for (text, want) in cases {
        assert_eq!(class(text, &verbs), *want, "{rule:?} {command:?}: {text:?}");
    }
    cases.len()
}

// Each verb's phrases, instantiated with one of its words.
fn templated(word: &str) -> Vec<(String, Class)> {
    let pass = [
        "please {w} it", "{w}", "{w} the branch now", "go ahead and {w}", "yes, {w} it", "I said {w}", "{w}!",
        "OK. {w} that, thanks", "could you {w} this?", "PLEASE {W} IT", "thanks; {w} it", "line one\n{w} it",
        "you can {w} that", "when ready, {w}",
    ];
    let negated = [
        "don't {w} it", "do not {w}", "never {w} this", "dont {w}", "please don't {w} yet", "no, {w} is not wanted",
        "without {w}", "avoid {w}", "stop, {w} nothing", "you shouldn't {w}", "shouldnt {w}", "NEVER {W}",
        "I do not want you to {w}", "{w} it. actually do not {w}", "{w} now, no wait, never {w}", "don\u{2019}t {w}",
    ];
    let none = ["looks good", "thanks", "what is the status?", "ship it", "the {w}over is fine", "un{w}ed"];
    let mut out = Vec::new();
    for (list, class) in [(&pass[..], Class::Pass), (&negated[..], Class::Negated), (&none[..], Class::NoVerb)] {
        for t in list {
            let expect = if t.contains("{w}over") || t.contains("un{w}") { Class::NoVerb } else { class };
            let text = t.replace("{w}", word).replace("{W}", &word.to_uppercase());
            out.push((text, expect));
        }
    }
    out
}

fn borrowed(v: &[(String, Class)]) -> Vec<(&str, Class)> {
    v.iter().map(|(t, c)| (t.as_str(), *c)).collect()
}

#[test]
fn push_rules_listed_phrases() {
    let listed: &[(&str, Class)] = &[
        ("please push the branch", Class::Pass),
        ("don't push yet", Class::Negated),
        ("never force push", Class::Negated),
        ("push it. actually do not push", Class::Negated),
        ("can you push?", Class::Pass),
        ("git push --force origin x", Class::Pass),
        ("git push --force origin x", Class::Pass),
        ("looks good", Class::NoVerb),
        ("pushover", Class::NoVerb),
        ("PUSH IT", Class::Pass),
        ("Don't. Push", Class::Pass),
        ("don't think about it at all just push", Class::Pass),
        ("don't think about it just push", Class::Negated),
        ("force it", Class::Pass),
        ("overwrite the remote", Class::Pass),
        ("publish the branch", Class::Pass),
        ("uploading is fine", Class::NoVerb),
        ("upload it", Class::Pass),
        ("force-push please", Class::Pass),
        ("don't force-push", Class::Negated),
        ("pushed", Class::Pass),
        ("pushing", Class::Pass),
        ("\u{4e0d}\u{8981} push", Class::Pass),
        ("push\u{2014}now", Class::Pass),
        ("\u{00c9}T\u{00c9} PUSH \u{00c9}T\u{00c9}", Class::Pass),
        ("pushup", Class::NoVerb),
        ("", Class::NoVerb),
        ("   \n  ", Class::NoVerb),
    ];
    for rule in [RuleId::GitPushKind, RuleId::GitPushNever] {
        let mut cases: Vec<(&str, Class)> = listed.to_vec();
        let generated = templated("push");
        cases.extend(borrowed(&generated));
        assert!(run(&rule, "git push --force origin x", &cases) >= 40);
    }
}

#[test]
fn protect_default_phrases() {
    let listed: &[(&str, Class)] = &[
        ("commit this", Class::Pass),
        ("don't commit to main", Class::Negated),
        ("push it", Class::NoVerb),
        ("looks good", Class::NoVerb),
        ("committing is fine", Class::Pass),
        ("the commits are fine", Class::Pass),
        ("never commit", Class::Negated),
        ("commitment", Class::NoVerb),
    ];
    let mut cases: Vec<(&str, Class)> = listed.to_vec();
    let generated = templated("commit");
    cases.extend(borrowed(&generated));
    assert!(run(&RuleId::GitProtectDefault, "git commit -m x", &cases) >= 40);
}

#[test]
fn deny_rule_phrases() {
    let rule = RuleId::DenyRule("git branch -D *".into());
    let listed: &[(&str, Class)] = &[
        ("delete the branch", Class::Pass),
        ("remove it", Class::Pass),
        ("drop that branch", Class::Pass),
        ("don't delete it", Class::Negated),
        ("never remove anything", Class::Negated),
        ("push it", Class::NoVerb),
        ("git branch -D old", Class::NoVerb),
        ("rm the branch", Class::Pass),
        ("deleting is fine", Class::Pass),
    ];
    let mut cases: Vec<(&str, Class)> = listed.to_vec();
    let generated = templated("delete");
    cases.extend(borrowed(&generated));
    let mut total = run(&rule, "git branch -D old", &cases);

    let rebase = RuleId::DenyRule("git rebase *".into());
    let generated = templated("rebase");
    total += run(&rebase, "git rebase main", &borrowed(&generated));
    let reset = RuleId::DenyRule("git reset *".into());
    let generated = templated("reset");
    total += run(&reset, "git reset --hard", &borrowed(&generated));
    let named = RuleId::DenyRule("docker *".into());
    let generated = templated("docker");
    total += run(&named, "docker system prune", &borrowed(&generated));
    assert!(total >= 40);
}

#[test]
fn six_word_window_is_the_edge() {
    let verbs = [Verb::Push];
    // Six words sit between the negator and the verb: still negated. Seven: not.
    assert_eq!(class("don't a b c d e push", &verbs), Class::Negated);
    assert_eq!(class("don't a b c d e f push", &verbs), Class::Pass);
    // A negator in an earlier sentence does not reach.
    assert_eq!(class("never. push", &verbs), Class::Pass);
    assert_eq!(class("never; push", &verbs), Class::Pass);
    assert_eq!(class("never\npush", &verbs), Class::Pass);
}

#[test]
fn any_negated_occurrence_wins() {
    let verbs = [Verb::Push];
    assert_eq!(class("push it! push it again? don't push", &verbs), Class::Negated);
    assert_eq!(class("don't push. push", &verbs), Class::Negated);
    assert!(matches!(prefilter("please push", &verbs), Prefilter::Pass { verb } if verb == "push"));
    assert!(matches!(prefilter("never publish", &[Verb::Push]), Prefilter::Negated { verb } if verb == "publish"));
}

#[test]
fn verbs_follow_the_command() {
    assert_eq!(verbs_for(&RuleId::GitPushKind, Some("git push origin x")), vec![Verb::Push]);
    assert_eq!(verbs_for(&RuleId::GitPushNever, Some("git push --force origin x")), vec![Verb::Push, Verb::Force]);
    assert_eq!(verbs_for(&RuleId::GitPushNever, Some("git push -f")), vec![Verb::Push, Verb::Force]);
    assert_eq!(
        verbs_for(&RuleId::GitPushKind, Some("git push --force-with-lease")),
        vec![Verb::Push, Verb::Force]
    );
    assert_eq!(verbs_for(&RuleId::GitProtectDefault, Some("git commit -m x")), vec![Verb::Commit]);
    let deny = |c: &str| verbs_for(&RuleId::DenyRule("p".into()), Some(c));
    assert_eq!(deny("git push origin x"), vec![Verb::Push]);
    assert_eq!(deny("git branch -d old"), vec![Verb::Delete]);
    assert_eq!(deny("git branch -D old"), vec![Verb::Delete]);
    assert_eq!(deny("git rebase main"), vec![Verb::Rebase]);
    assert_eq!(deny("git reset --hard"), vec![Verb::Reset]);
    assert_eq!(deny("git clean -fd"), vec![Verb::Delete]);
    assert_eq!(deny("rm -rf build"), vec![Verb::Delete]);
    assert_eq!(deny("rmdir build"), vec![Verb::Delete]);
    assert_eq!(deny("del build"), vec![Verb::Delete]);
    assert_eq!(deny("cargo publish"), vec![Verb::Named("cargo".into())]);
    assert_eq!(verbs_for(&RuleId::DenyRule("p".into()), None), vec![]);
}

#[test]
fn rule_strings_are_stable() {
    assert_eq!(RuleId::GitPushKind.as_str(), "git.push.kind");
    assert_eq!(RuleId::GitPushNever.as_str(), "git.push.never");
    assert_eq!(RuleId::GitProtectDefault.as_str(), "git.protect_default");
    assert_eq!(RuleId::DenyRule("rm *".into()).as_str(), "deny:rm *");
}
