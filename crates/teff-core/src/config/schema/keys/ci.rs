//! `ci` keys.

use super::super::{Key, Strict};
use crate::config::rules::ValueKind;

const PROVIDERS: ValueKind = ValueKind::Choice(&["auto", "github-actions", "gitlab-ci", "bitbucket-pipelines", "jenkins", "command", "none"]);
const WHEN: ValueKind = ValueKind::Choice(&["per_wave", "per_plan", "off"]);
const TRIGGER: ValueKind = ValueKind::Choice(&["push", "dispatch"]);
const ENFORCE: ValueKind = ValueKind::Choice(&["warn", "block"]);
const TIMEOUT: ValueKind = ValueKind::DurationMs { min: 60_000, max: 86_400_000 };
const POLL: ValueKind = ValueKind::DurationMs { min: 10_000, max: 86_400_000 };

pub fn rows() -> Vec<Key> {
    vec![
        Key::workflow("workflow.ci.provider", PROVIDERS, "CI system; auto reads the CI files in the project").d_text("auto").trusted(),
        Key::workflow("workflow.ci.when", WHEN, "When a CI run is checked: each wave, each plan, or never").d_text("off").trusted(),
        Key::workflow("workflow.ci.trigger", TRIGGER, "push waits for the run of the pushed commit; dispatch starts one").d_text("push").trusted(),
        Key::workflow("workflow.ci.workflow", ValueKind::Text, "Actions workflow file a dispatch starts").d_text("").trusted(),
        Key::workflow("workflow.ci.timeout", TIMEOUT, "How long to wait for a run to finish").d_text("60m").trusted(),
        Key::workflow("workflow.ci.poll", POLL, "Time between status checks, at least 10s").d_text("30s").trusted(),
        Key::workflow("workflow.ci.enforce", ENFORCE, "warn reports a red or timed-out run; block fails the wave").d_text("warn").locked(Strict::Enforce).trusted(),
        Key::workflow("workflow.ci.token_env", ValueKind::Text, "Environment variable holding the CI token; empty uses the provider's usual one").d_text("").trusted(),
        Key::workflow("workflow.ci.jenkins.url", ValueKind::Text, "Jenkins base URL").d_text("").trusted(),
        Key::workflow("workflow.ci.jenkins.job", ValueKind::Text, "Jenkins job to run; folders as a/b").d_text("").trusted(),
        Key::workflow("workflow.ci.jenkins.user_env", ValueKind::Text, "Environment variable holding the Jenkins user").d_text("JENKINS_USER").trusted(),
        Key::workflow("workflow.ci.jenkins.token_env", ValueKind::Text, "Environment variable holding the Jenkins API token").d_text("JENKINS_TOKEN").trusted(),
        Key::workflow("workflow.ci.command.run", ValueKind::Text, "Command whose exit code is the CI result").as_template().trusted().d_text(""),
        Key::workflow("workflow.ci.command.trigger", ValueKind::Text, "Command that starts a run and prints its id").as_template().trusted().d_text(""),
        Key::workflow("workflow.ci.command.status", ValueKind::Text, "Command that checks a run: exit 0 passed, 1 failed, 2 pending").as_template().trusted().d_text(""),
    ]
}
