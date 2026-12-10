use sha2::{Digest, Sha256};
use teff_gate::judge::JudgeContext;

use super::{ActionKind, ContextInputs, drop_outside_root};

pub(super) fn line(text: &str, limit: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

fn joined(items: &[String], removed: usize, separator: &str) -> String {
    let mut items = items.to_vec();
    if removed > 0 {
        items.push(format!("+{removed} more"));
    }
    items.join(separator)
}

// [SOT:judge:context] Sanitize before counting and remove the lowest-priority evidence first.
pub fn build(
    inputs: &ContextInputs,
    cap_tokens: usize,
    count: &dyn Fn(&str) -> usize,
    secrets: &[String],
) -> JudgeContext {
    let clean = |text: &str, limit| {
        line(
            &drop_outside_root(&super::redact::redact(text, secrets), &inputs.root),
            limit,
        )
    };
    let mut project = Vec::new();
    if let Some(branch) = &inputs.branch {
        project.push(format!("branch: {}", clean(branch, 120)));
    }
    project.push(format!(
        "worktree: {}",
        if inputs.linked_worktree {
            "linked"
        } else {
            "main"
        }
    ));
    if let Some(dirty) = inputs.dirty_files {
        project.push(format!("dirty: {dirty}"));
    }
    let mut labels = Vec::new();
    if let Some(phase) = &inputs.phase {
        labels.push(format!("phase: {}", clean(phase, 120)));
    }
    if let Some(wave) = &inputs.wave {
        labels.push(format!("wave: {}", clean(wave, 120)));
    }
    let mut settings = Vec::new();
    if !inputs.permission_mode.is_empty() {
        settings.push(format!(
            "permission: {}",
            clean(&inputs.permission_mode, 120)
        ));
    }
    settings.push(format!("plan.enforce: {}", inputs.plan_enforce));
    if !inputs.git_policy.is_empty() {
        settings.push(format!("git: {}", clean(&inputs.git_policy, 120)));
    }
    let mut writes: Vec<_> = inputs.write_set.iter().map(|s| clean(s, 120)).collect();
    writes.sort();
    writes.dedup();
    let mut recent: Vec<_> = inputs
        .recent
        .iter()
        .map(|a| {
            let kind = match a.kind {
                ActionKind::Tool => "tool",
                ActionKind::Approval => "approval",
                ActionKind::Gate => "gate",
            };
            clean(&format!("{kind} {}", a.text), 120)
        })
        .collect();
    let mut decisions = inputs.decisions.clone();
    decisions.sort_by(|a, b| {
        b.0.len()
            .cmp(&a.0.len())
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    decisions.dedup();
    let mut decisions: Vec<_> = decisions
        .iter()
        .map(|(id, title)| clean(&format!("{id} {}", clean(title, 80)), 120))
        .collect();
    let mut memory = inputs.memory.clone();
    memory.sort();
    memory.dedup();
    let mut memory: Vec<_> = memory
        .iter()
        .map(|(id, kind)| clean(&format!("{id} {kind}"), 120))
        .collect();
    let mut removed = [0usize; 4];
    let mut project = project.join("  ");
    let labels = labels.join("  ");
    let render = |project: &str,
                  writes: &[String],
                  recent: &[String],
                  decisions: &[String],
                  memory: &[String],
                  removed: [usize; 4]| {
        let mut text = format!("[project]\n{project}\n");
        if !labels.is_empty() {
            text.push_str(&format!("{labels}\n"));
        }
        text.push_str(&format!("[settings]\n{}\n", settings.join("  ")));
        if !writes.is_empty() || removed[3] > 0 {
            text.push_str(&format!(
                "write_set: {}\n",
                joined(writes, removed[3], ", ")
            ));
        }
        text.push_str(&format!(
            "[recent]\n{}\n[decisions]\n{}\n[memory]\n{}\n",
            joined(recent, removed[2], " | "),
            joined(decisions, removed[1], "\n"),
            joined(memory, removed[0], ", ")
        ));
        super::redact::redact(&text, secrets)
    };
    let budget =
        memory.len() + decisions.len() + recent.len() + writes.len() + project.chars().count() + 1;
    let mut text = render(&project, &writes, &recent, &decisions, &memory, removed);
    for _ in 0..budget {
        if count(&text) <= cap_tokens {
            break;
        }
        if !memory.is_empty() {
            memory.pop();
            removed[0] += 1;
        } else if !decisions.is_empty() {
            decisions.pop();
            removed[1] += 1;
        } else if !recent.is_empty() {
            recent.remove(0);
            removed[2] += 1;
        } else if !writes.is_empty() {
            writes.pop();
            removed[3] += 1;
        } else if !project.is_empty() {
            project = project
                .strip_suffix(" +1 more")
                .unwrap_or(&project)
                .to_string();
            project.pop();
            if !project.is_empty() {
                project.push_str(" +1 more");
            }
        } else {
            break;
        }
        text = render(&project, &writes, &recent, &decisions, &memory, removed);
    }
    if count(&text) > cap_tokens {
        text = inputs
            .branch
            .as_ref()
            .map(|s| format!("[project]\nbranch: {}", clean(s, 120)))
            .unwrap_or_default();
        let budget = text.chars().count();
        for _ in 0..budget {
            if count(&text) <= cap_tokens {
                break;
            }
            text.pop();
        }
        if count(&text) > cap_tokens {
            text.clear();
        }
    }
    JudgeContext {
        sha: Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        text,
    }
}
