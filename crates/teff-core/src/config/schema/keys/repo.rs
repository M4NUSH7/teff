//! `repo` keys.

use super::super::Key;
use crate::config::RepoCfg;
use crate::config::rules::ValueKind;

pub fn rows() -> Vec<Key> {
    let cfg = RepoCfg::default();
    vec![
        Key::workflow(
            "workflow.repo.provider",
            ValueKind::Choice(&["auto", "github", "gitlab", "bitbucket", "command", "none"]),
            "Repository host or command provider",
        )
        .d_text(&cfg.provider)
        .trusted(),
        Key::workflow(
            "workflow.repo.slug",
            ValueKind::Text,
            "Repository path; empty derives it from origin",
        )
        .d_text(&cfg.slug)
        .trusted(),
        Key::workflow(
            "workflow.repo.api_url",
            ValueKind::Text,
            "REST API base URL; empty uses the host default",
        )
        .d_text(&cfg.api_url)
        .trusted(),
        Key::workflow(
            "workflow.repo.token_env",
            ValueKind::Text,
            "Environment variable containing the repository token",
        )
        .d_text(&cfg.token_env)
        .trusted(),
        Key::workflow(
            "workflow.repo.pr_title",
            ValueKind::Text,
            "Pull or merge request title template",
        )
        .d_text(&cfg.pr_title)
        .as_template()
        .trusted(),
        Key::workflow(
            "workflow.repo.pr_body",
            ValueKind::Text,
            "Request body template; empty lists the wave units",
        )
        .d_text(&cfg.pr_body)
        .as_template()
        .trusted(),
        Key::workflow(
            "workflow.repo.pr_draft",
            ValueKind::Bool,
            "Open requests as drafts",
        )
        .d_bool(cfg.pr_draft)
        .trusted(),
        Key::workflow(
            "workflow.repo.command.open_pr",
            ValueKind::Text,
            "Command whose first stdout line is a request URL or id",
        )
        .d_text(&cfg.command.open_pr)
        .as_template()
        .trusted(),
        Key::workflow(
            "workflow.repo.command.pr_status",
            ValueKind::Text,
            "Command whose first stdout line is open, merged or closed",
        )
        .d_text(&cfg.command.pr_status)
        .as_template()
        .trusted(),
    ]
}
