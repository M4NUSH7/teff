use std::cell::RefCell;
use std::collections::BTreeMap;

use teff_core::config::layers::Span;
use teff_core::config::vars::{check_names, Shell, Template, VarError, VarSource, VarValue};

#[derive(Default)]
struct Source(RefCell<BTreeMap<String, VarValue>>);

impl Source {
    fn set(&self, name: &str, value: &str) {
        self.0
            .borrow_mut()
            .insert(name.into(), VarValue::Str(value.into()));
    }

    fn list(&self, name: &str, values: &[&str]) {
        self.0.borrow_mut().insert(
            name.into(),
            VarValue::List(values.iter().map(|value| (*value).into()).collect()),
        );
    }
}

impl VarSource for Source {
    fn get(&self, name: &str) -> Option<VarValue> {
        self.0.borrow().get(name).cloned()
    }
}

fn template(text: &str) -> Template {
    Template::parse(text, Span { line: 4, col: 7 }).unwrap()
}

fn argv(text: &str, source: &Source) -> Result<String, VarError> {
    template(text).render_argv(source)
}

#[test]
fn syntax_escapes_and_literal_text() {
    let source = Source::default();
    source.set("project.name", "demo");
    assert_eq!(
        argv("é $${vars.missing} {slug} $HOME ${project.name}", &source).unwrap(),
        "é ${vars.missing} {slug} $HOME demo"
    );
    assert_eq!(argv("", &source).unwrap(), "");
    check_names(&template("$${missing}"), &|_| false).unwrap();
}

#[test]
fn parse_errors_have_toml_positions_and_file() {
    for text in ["${}", "${vars.}", "${vars.a b}", "${vars.${x}}", "${vars.a"] {
        let error =
            Template::parse_in(text, Span { line: 8, col: 3 }, "workflow.toml").unwrap_err();
        assert!(error.to_string().starts_with("workflow.toml:8:3:"));
    }
    assert!(matches!(
        Template::parse("é\n  ${vars.}", Span { line: 8, col: 3 }),
        Err(VarError::Syntax {
            at: Span { line: 9, col: 3 },
            ..
        })
    ));
    assert!(matches!(
        Template::parse("é ${vars.}", Span { line: 8, col: 3 }),
        Err(VarError::Syntax {
            at: Span { line: 8, col: 5 },
            ..
        })
    ));
    for text in ["${vars.x|}", "${vars.x|bogus}", "${vars.x|or:default}"] {
        assert!(matches!(
            Template::parse(text, Span::default()),
            Err(VarError::Format { .. })
        ));
    }
}

#[test]
fn names_are_checked_without_requiring_runtime_values() {
    let builtins = [
        "project.root",
        "project.name",
        "git.branch",
        "git.default_branch",
        "git.base_sha",
        "git.head_sha",
        "wave.id",
        "unit.id",
        "unit.attempt",
        "plan.id",
        "task.id",
        "phase.id",
        "run.id",
        "agent.id",
        "agent.role",
        "agent.display_id",
        "orchestrator.id",
        "repo.provider",
        "repo.slug",
        "repo.url",
        "pr.number",
        "ci.provider",
        "ci.run_id",
        "os",
        "shell",
        "home",
        "library",
        "date",
        "datetime",
        "changed.files",
        "affected.packages",
        "model",
        "budget.remaining",
    ];
    for name in builtins {
        let parsed = template(&format!("${{{name}}}"));
        check_names(&parsed, &|_| false).unwrap();
        assert!(matches!(
            parsed.render(&Source::default(), Shell::Posix),
            Err(VarError::Unknown { name: missing, .. }) if missing == name
        ));
    }
    check_names(
        &template("${vars.tool} ${cfg.checks.build} ${env.ANY_NAME}"),
        &|name| matches!(name, "vars.tool" | "cfg.checks.build"),
    )
    .unwrap();
    for name in [
        "project.typo",
        "wave.typo",
        "git.branch.slug",
        "other.name",
        "vars.missing",
        "cfg.missing",
    ] {
        assert!(matches!(
            check_names(&template(&format!("${{{name}}}")), &|_| false),
            Err(VarError::Unknown { name: missing, .. }) if missing == name
        ));
    }
    assert!(check_names(&template("${other.name}"), &|_| true).is_err());
}

#[test]
fn runtime_values_are_resolved_at_each_use() {
    let source = Source::default();
    let parsed = template("${wave.id}");
    assert!(parsed.render(&source, Shell::Posix).is_err());
    source.set("wave.id", "W18");
    assert_eq!(parsed.render(&source, Shell::Posix).unwrap(), "'W18'");
    source.set("wave.id", "W19");
    assert_eq!(parsed.render_argv(&source).unwrap(), "W19");
    let missing = Template::parse_in(
        "check ${wave.id}",
        Span { line: 2, col: 1 },
        "workflow.toml",
    )
    .unwrap()
    .render(&Source::default(), Shell::Posix)
    .unwrap_err();
    assert_eq!(
        missing.to_string(),
        "workflow.toml:2:7: unknown variable `wave.id`"
    );
    let unknown =
        Template::parse_in("${vars.missing}", Span { line: 2, col: 1 }, "workflow.toml").unwrap();
    assert!(check_names(&unknown, &|_| false)
        .unwrap_err()
        .to_string()
        .starts_with("workflow.toml:2:1:"));
}

#[test]
fn user_values_recurse_and_are_quoted_once() {
    let source = Source::default();
    source.set("vars.outer", "prefix ${vars.inner} ${project.name}");
    source.set("vars.inner", "a'b; $HOME `echo x`");
    source.set("project.name", "${vars.not_expanded}");
    assert_eq!(
        argv("${vars.outer}", &source).unwrap(),
        "prefix a'b; $HOME `echo x` ${vars.not_expanded}"
    );
    assert_eq!(
        template("run ${vars.outer}")
            .render(&source, Shell::Posix)
            .unwrap(),
        "run 'prefix a'\"'\"'b; $HOME `echo x` ${vars.not_expanded}'"
    );
    source.list("vars.items", &["${vars.inner}", "$${vars.inner}"]);
    assert_eq!(
        argv("${vars.items|csv}", &source).unwrap(),
        "a'b; $HOME `echo x`,${vars.inner}"
    );
}

#[test]
fn effective_cfg_values_are_literal_and_source_controls_precedence() {
    let source = Source::default();
    source.set("cfg.build.command", "echo ${vars.literal}");
    source.set("vars.literal", "value");
    source.set("vars.layer", "global");
    source.set("vars.layer", "project");
    source.set("vars.layer", "session");
    assert_eq!(
        argv("${cfg.build.command}: ${vars.layer}", &source).unwrap(),
        "echo ${vars.literal}: session"
    );
    source.list("cfg.packages", &["a", "b"]);
    assert_eq!(argv("${cfg.packages|csv}", &source).unwrap(), "a,b");
}

#[test]
fn user_cfg_and_mixed_cycles_report_names_and_position() {
    for (first, second) in [
        ("vars.a", "vars.b"),
        ("cfg.a", "cfg.b"),
        ("vars.a", "cfg.b"),
        ("cfg.a", "vars.b"),
    ] {
        let source = Source::default();
        source.set(first, &format!("${{{second}}}"));
        source.set(second, &format!("${{{first}}}"));
        let error = argv(&format!("${{{first}}}"), &source).unwrap_err();
        assert!(
            matches!(&error, VarError::Cycle { at: Span { line: 4, col: 7 }, names }
            if names == &[first, second, first])
        );
        assert!(error.to_string().contains(first));
        assert!(error.to_string().contains(second));
    }
    let source = Source::default();
    source.set("vars.a", "${vars.a}");
    assert!(matches!(
        argv("${vars.a}", &source),
        Err(VarError::Cycle { .. })
    ));
    source.set("vars.a", "done");
    assert_eq!(argv("${vars.a} ${vars.a}", &source).unwrap(), "done done");
}

#[test]
fn expansion_has_depth_and_work_limits() {
    let source = Source::default();
    for index in 0..70 {
        source.set(
            &format!("vars.n{index}"),
            &format!("${{vars.n{}}}", index + 1),
        );
    }
    source.set("vars.n70", "end");
    assert!(matches!(
        argv("${vars.n0}", &source),
        Err(VarError::Limit { .. })
    ));
    source.set("vars.leaf", "x");
    assert!(matches!(
        argv(&"${vars.leaf}".repeat(4097), &source),
        Err(VarError::Limit { .. })
    ));
}

#[test]
fn lists_support_every_formatter_on_both_shells_and_argv() {
    let source = Source::default();
    source.list("affected.packages", &["a", "b c"]);
    for shell in [Shell::Posix, Shell::PowerShell] {
        for (formatter, expected) in [
            ("", "'a' 'b c'"),
            ("|cargo-p", "-p 'a' -p 'b c'"),
            ("|csv", "'a,b c'"),
            ("|lines", "'a\nb c'"),
            ("|first", "'a'"),
        ] {
            assert_eq!(
                template(&format!("${{affected.packages{formatter}}}"))
                    .render(&source, shell)
                    .unwrap(),
                expected
            );
        }
    }
    for (formatter, expected) in [
        ("", "a b c"),
        ("|cargo-p", "-p a -p b c"),
        ("|csv", "a,b c"),
        ("|lines", "a\nb c"),
        ("|first", "a"),
    ] {
        assert_eq!(
            argv(&format!("${{affected.packages{formatter}}}"), &source).unwrap(),
            expected
        );
    }
    source.set("project.name", "one");
    assert!(matches!(
        argv("${project.name|cargo-p}", &source),
        Err(VarError::Format { .. })
    ));
    for formatter in ["csv", "lines", "first"] {
        assert_eq!(
            argv(&format!("${{project.name|{formatter}}}"), &source).unwrap(),
            "one"
        );
    }
}

#[test]
fn empty_lists_and_scalars_have_defined_formatting() {
    let source = Source::default();
    source.list("changed.files", &[]);
    source.set("project.name", "");
    for shell in [Shell::Posix, Shell::PowerShell] {
        assert_eq!(
            template("${project.name}").render(&source, shell).unwrap(),
            "''"
        );
        assert_eq!(
            template("${changed.files}").render(&source, shell).unwrap(),
            ""
        );
        assert_eq!(
            template("${changed.files|cargo-p}")
                .render(&source, shell)
                .unwrap(),
            ""
        );
        for formatter in ["csv", "lines", "first"] {
            assert_eq!(
                template(&format!("${{changed.files|{formatter}}}"))
                    .render(&source, shell)
                    .unwrap(),
                "''"
            );
        }
    }
}

#[test]
fn quoting_handles_spaces_quotes_dollars_backticks_and_injection() {
    let source = Source::default();
    for (value, posix, powershell) in [
        ("two words", "'two words'", "'two words'"),
        ("a'b\"c", "'a'\"'\"'b\"c'", "'a''b\"c'"),
        (
            "$HOME $(echo x) `echo x`",
            "'$HOME $(echo x) `echo x`'",
            "'$HOME $(echo x) `echo x`'",
        ),
        (
            "x'; touch /tmp/pwn; #",
            "'x'\"'\"'; touch /tmp/pwn; #'",
            "'x''; touch /tmp/pwn; #'",
        ),
        ("a\nb\\c", "'a\nb\\c'", "'a\nb\\c'"),
    ] {
        source.set("vars.input", value);
        let parsed = template("${vars.input}");
        assert_eq!(parsed.render(&source, Shell::Posix).unwrap(), posix);
        assert_eq!(
            parsed.render(&source, Shell::PowerShell).unwrap(),
            powershell
        );
        assert_eq!(parsed.render_argv(&source).unwrap(), value);
        source.list("changed.files", &[value, "next"]);
        assert_eq!(
            template("${changed.files}")
                .render(&source, Shell::Posix)
                .unwrap(),
            format!("{posix} 'next'")
        );
        assert_eq!(
            template("${changed.files}")
                .render(&source, Shell::PowerShell)
                .unwrap(),
            format!("{powershell} 'next'")
        );
    }
}

#[test]
fn environment_is_read_at_render_and_redacted_through_user_values() {
    let source = Source::default();
    source.set("env.PATH", "source must not override process environment");
    source.set("vars.command", "path=${env.PATH}");
    let parsed = template("run ${vars.command}");
    let path = std::env::var("PATH").expect("test runner has PATH");
    assert_eq!(
        parsed.render_argv(&source).unwrap(),
        format!("run path={path}")
    );
    assert_eq!(
        parsed.render_argv_redacted(&source).unwrap(),
        "run path=${env.PATH}"
    );
    for shell in [Shell::Posix, Shell::PowerShell] {
        assert_eq!(
            parsed.render_redacted(&source, shell).unwrap(),
            "run 'path=${env.PATH}'"
        );
    }
    assert_eq!(parsed.source, "run ${vars.command}");
    assert_eq!(
        source.get("vars.command"),
        Some(VarValue::Str("path=${env.PATH}".into()))
    );
}

#[test]
fn unset_environment_requires_fallback_and_never_displays_it() {
    const MISSING: &str = "TEFF_CONFIG_VARS_TEST_UNSET_4F72E0D1";
    assert!(std::env::var_os(MISSING).is_none());
    let source = Source::default();
    let missing = template(&format!("${{env.{MISSING}}}"));
    assert!(matches!(
        missing.render_argv(&source),
        Err(VarError::Unknown { .. })
    ));
    assert!(missing.render_redacted(&source, Shell::Posix).is_err());
    for fallback in ["", "two words", "a'b $HOME `echo x`", "a|b"] {
        let parsed = template(&format!("${{env.{MISSING}|or:{fallback}}}"));
        assert_eq!(parsed.render_argv(&source).unwrap(), fallback);
        assert_eq!(
            parsed.render_argv_redacted(&source).unwrap(),
            format!("${{env.{MISSING}}}")
        );
        for shell in [Shell::Posix, Shell::PowerShell] {
            assert_eq!(
                parsed.render_redacted(&source, shell).unwrap(),
                format!("'${{env.{MISSING}}}'")
            );
        }
    }
}
