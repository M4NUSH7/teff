use crate::ask::{Asker, Use, unknown};
use crate::card::CardBuilder;
use crate::evidence::{ActionEvidence, ClaimStatus, NameStatus, PlanEvidence, ReviewEvidence, SecurityFinding};
use crate::plan::{AfterError, inside, layers};
use crate::result::*;
use crate::score::{Attempt, GateConfig, finish, start};
use crate::protocol::{Answer, Card, Decoded, Kind, Question};

pub const NO_CHECKS: &str = "no checks configured; scoring on the remaining checks";
const SECURITY_SHOWN: usize = 10;

struct QuestionBudget {
    remaining: usize,
    dropped: usize,
}
impl QuestionBudget {
    fn new() -> Self {
        Self {
            remaining: 12,
            dropped: 0,
        }
    }
    fn ask(&mut self, ask: &Asker, use_: Use, card: &Card, qs: &[Question]) -> Vec<Answer> {
        self.batch(ask, None, use_, &[(card.clone(), qs.to_vec())])
            .remove(0)
    }
    fn batch(
        &mut self,
        ask: &Asker,
        first: Option<Use>,
        use_: Use,
        items: &[(Card, Vec<Question>)],
    ) -> Vec<Vec<Answer>> {
        let mut answers: Vec<Vec<Answer>> = items
            .iter()
            .map(|(_, qs)| qs.iter().map(|q| unknown(q.options.len())).collect())
            .collect();
        let mut accepted = Vec::new();
        let mut indices = Vec::new();
        for (i, (card, qs)) in items.iter().enumerate() {
            let n = qs.len().min(self.remaining);
            self.remaining -= n;
            self.dropped += qs.len() - n;
            if n > 0 {
                accepted.push((card.clone(), qs[..n].to_vec()));
                indices.push(i);
            }
        }
        if !accepted.is_empty() {
            for (i, row) in indices.into_iter().zip(ask.ask_batch_as(first, use_, &accepted)) {
                for (slot, answer) in answers[i].iter_mut().zip(row) {
                    *slot = answer;
                }
            }
        }
        answers
    }
    fn finish(self, mut r: GateResult, cfg: &GateConfig, at: Attempt) -> GateResult {
        if self.dropped > 0 {
            r.notes.push(format!(
                "question budget: {} questions dropped",
                self.dropped
            ));
        }
        finish(r, cfg, at)
    }
}

fn outcome(name: &str, task: Option<&str>, passed: bool, detail: String) -> CheckOutcome {
    CheckOutcome {
        name: name.into(),
        task: task.map(str::to_owned),
        score: Some(if passed { 1.0 } else { 0.0 }),
        passed,
        detail: if passed { String::new() } else { detail },
    }
}
fn noul(text: String) -> Question {
    Question {
        kind: Kind::Noul,
        text,
        options: vec![],
    }
}
fn probability(a: &Answer) -> Option<f32> {
    match a.decoded {
        Decoded::Noul(_) => a
            .probabilities
            .first()
            .copied()
            .filter(|p| p.is_finite())
            .map(|p| p.clamp(0.0, 1.0)),
        _ => None,
    }
}
fn soft_answer(name: &str, task: &str, q: &Question, a: &Answer) -> CheckOutcome {
    let score = probability(a);
    CheckOutcome {
        name: name.into(),
        task: Some(task.into()),
        score,
        passed: matches!(a.decoded, Decoded::Noul(true)) && score.is_some(),
        detail: if score.is_none() {
            format!("judge unsure: {}", q.text)
        } else {
            q.text.clone()
        },
    }
}

/// The parts of a command split on `&`, `|`, `;`, newline and parentheses outside quotes.
pub fn command_parts(command: &str) -> Vec<String> {
    let (mut parts, mut part, mut quote) = (Vec::new(), String::new(), None);
    for ch in command.chars() {
        match (quote, ch) {
            (Some(q), c) => {
                quote = (c != q).then_some(q);
                part.push(c);
            }
            (None, '\'' | '"') => {
                quote = Some(ch);
                part.push(ch);
            }
            (None, '&' | '|' | ';' | '\n' | '(' | ')') => parts.push(std::mem::take(&mut part)),
            (None, c) => part.push(c),
        }
    }
    parts.push(part);
    parts
}

/// A part whose command word is `git` (or `git.exe`), after leading `NAME=value` words; `sub` also names its next word.
pub fn git_word(part: &str, sub: Option<&str>) -> bool {
    let mut words = part.split_whitespace().skip_while(|w| {
        w.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    });
    words.next().is_some_and(|w| w == "git" || w == "git.exe")
        && sub.is_none_or(|s| words.next() == Some(s))
}

pub fn plan_gate(ev: &PlanEvidence, cfg: &GateConfig, at: Attempt, ask: &Asker) -> GateResult {
    let mut r = start(Phase::Plan);
    let mut budget = QuestionBudget::new();
    if !ev.checks_configured && ev.plan.tasks.iter().all(|t| t.verification.is_empty()) {
        r.notes.push(NO_CHECKS.into());
    }
    for task in &ev.plan.tasks {
        let id = Some(task.id.as_str());
        r.hard.push(outcome(
            "write_set",
            id,
            !task.write_set.is_empty() || task.commands.iter().any(|c| !c.trim().is_empty()),
            format!("{} needs a write_set or commands", task.id),
        ));
        r.hard.push(outcome(
            "verification",
            id,
            task.verification.iter().any(|c| !c.trim().is_empty()),
            format!("{} needs a verification command", task.id),
        ));
        for file in &task.files {
            let exists = ev.files.get(file).is_some_and(Option::is_some);
            r.hard.push(outcome(
                "file_exists",
                id,
                exists || inside(file, &task.write_set),
                format!("file missing: {file}"),
            ));
            r.evidence_refs.push(file.clone());
        }
        for name in &task.symbols {
            let found = matches!(
                ev.names.get(name),
                Some(NameStatus::Found | NameStatus::Unindexed)
            );
            r.soft.push(outcome(
                "name_exists",
                id,
                found,
                format!("name missing: {name}"),
            ));
            r.evidence_refs.push(name.clone());
        }
        for dep in &task.new_dependencies {
            if let Some((name, version)) = dep.rsplit_once('@')
                && !name.is_empty()
                && !version.is_empty()
                && let Some(Some(locked)) = ev.lockfile.get(name)
            {
                r.soft.push(outcome(
                    "dep_version",
                    id,
                    version == locked,
                    format!("{dep}: lockfile pins {locked}"),
                ));
            }
        }
        let failures = ev.failures.get(&task.id).cloned().unwrap_or_default();
        r.soft.push(outcome(
            "past_failure",
            id,
            failures.is_empty(),
            format!("{}: {}", task.id, failures.join("; ")),
        ));
    }
    // Hard: every id the plan cites (memory, ADR, commit, symbol) resolves; the detail names it for the re-plan
    for (item, status) in &ev.claims {
        r.hard.push(outcome(
            "claim_resolves",
            None,
            *status == ClaimStatus::Resolved,
            format!("unresolved claim: {item}"),
        ));
    }
    // Hard: every `after` id names a task of the plan and the ids form no cycle
    if ev.plan.tasks.iter().any(|t| !t.after.is_empty()) {
        match layers(&ev.plan) {
            Ok(_) => r.hard.push(outcome("after", None, true, String::new())),
            Err(AfterError::Unknown { task, after }) => r.hard.push(outcome(
                "after",
                Some(task.as_str()),
                false,
                format!("{task} names unknown task {after} in after"),
            )),
            Err(AfterError::Cycle(ring)) => r.hard.push(outcome(
                "after",
                ring.first().map(String::as_str),
                false,
                format!("tasks form a cycle through after: {}", ring.join(" -> ")),
            )),
        }
    }
    if r.hard.iter().any(|c| !c.passed) {
        return budget.finish(r, cfg, at);
    }

    // Contradictions can veto only when backed by the deterministic vocabulary signal.
    for task in &ev.plan.tasks {
        let Some(memories) = ev.memories.get(&task.id) else {
            continue;
        };
        let mut pairs = Vec::new();
        let mut refs = Vec::new();
        for step in &task.steps {
            for memory in memories.iter().take(3) {
                let mut card = CardBuilder::new(ask.counter(), 800);
                card.field("step", step, 2)
                    .field("memory", &memory.content, 1);
                pairs.push((
                    card.build(),
                    vec![noul("Does the step contradict the memory?".into())],
                ));
                refs.push(memory);
            }
        }
        for (batch, memories) in pairs.chunks(12).zip(refs.chunks(12)) {
            let answers = budget.batch(ask, None, Use::Contradiction, batch);
            for ((row, memory), (_, questions)) in answers.iter().zip(memories).zip(batch) {
                let a = &row[0];
                let p = probability(a).unwrap_or(0.0);
                let severity = match a.decoded {
                    Decoded::Noul(true)
                        if p >= 0.85
                            && matches!(memory.kind.as_str(), "decision" | "convention")
                            && ev.task_tags.get(&task.id).is_some_and(|tags| {
                                tags.iter().any(|t| memory.tags.contains(t))
                            }) =>
                    {
                        Some(Severity::High)
                    }
                    Decoded::Noul(true) => Some(Severity::Medium),
                    Decoded::Unknown => Some(Severity::Low),
                    _ => None,
                };
                r.evidence_refs.push(memory.id.clone());
                if let Some(severity) = severity {
                    let detail = format!("{}: {}", task.id, memory.content);
                    r.conflicts.push(Conflict {
                        memory_id: memory.id.clone(),
                        severity,
                        summary: detail.clone(),
                    });
                    match severity {
                        Severity::High => {
                            r.hard
                                .push(outcome("memory_conflict", Some(&task.id), false, detail))
                        }
                        Severity::Medium => r.soft.push(CheckOutcome {
                            name: "memory_conflict".into(),
                            task: Some(task.id.clone()),
                            score: Some(1.0 - p),
                            passed: false,
                            detail,
                        }),
                        Severity::Low => r.missing.push(Missing {
                            check: "memory_conflict".into(),
                            detail: format!("judge unsure: {}", questions[0].text),
                        }),
                    }
                }
            }
        }
    }
    if r.hard.iter().any(|c| !c.passed) {
        return budget.finish(r, cfg, at);
    }
    for task in &ev.plan.tasks {
        // One card per task carries the scope and coverage questions together.
        let mut card = CardBuilder::new(ask.counter(), 800);
        card.field("understanding", &ev.plan.understanding, 2)
            .field("steps", &task.steps.join("; "), 3)
            .field("write_set size", &task.write_set.len().to_string(), 2)
            .field("paths", &task.write_set.join(", "), 1);
        if !task.commands.is_empty() {
            card.field("commands", &task.commands.join("; "), 2);
        }
        let card = card.build();
        let scope = noul("Is the scope proportionate to the understanding?".into());
        let coverage: Vec<_> = task
            .requirements
            .iter()
            .map(|req| noul(format!("Does the plan cover this requirement: {req}?")))
            .collect();
        let questions: Vec<_> = std::iter::once(scope.clone())
            .chain(coverage.iter().cloned())
            .collect();
        // One request per chunk (ADR 0025 item 3); the scope answer records under Scope, the rest under Coverage.
        let mut answers = Vec::new();
        for (n, qs) in questions.chunks(12).enumerate() {
            let first = (n == 0).then_some(Use::Scope);
            answers.extend(budget.batch(ask, first, if qs.len() == 1 && n == 0 { Use::Scope } else { Use::Coverage }, &[(card.clone(), qs.to_vec())]).remove(0));
        }
        for (q, a) in coverage.iter().zip(&answers[1..]) {
            r.soft.push(soft_answer("coverage", &task.id, q, a));
        }
        r.soft.push(soft_answer("scope", &task.id, &scope, &answers[0]));
    }
    budget.finish(r, cfg, at)
}

pub fn action_gate(ev: &ActionEvidence) -> GateResult {
    let mut r = start(Phase::Action);
    for (name, ok, detail) in [
        (
            "edit_applies",
            ev.applies,
            format!("edit does not apply: {}", ev.path),
        ),
        (
            "write_set",
            ev.inside_write_set,
            format!("outside write_set: {}", ev.path),
        ),
        (
            "lease",
            ev.lease_held,
            format!("lease not held: {}", ev.path),
        ),
        ("sot", ev.sot.is_empty(), ev.sot.join("; ")),
    ] {
        r.hard.push(outcome(name, ev.task.as_deref(), ok, detail));
    }
    if let Some(lines) = ev.planned_lines {
        r.soft.push(outcome(
            "change_size",
            ev.task.as_deref(),
            ev.lines_changed <= lines.saturating_mul(2),
            format!(
                "{}: {} lines changed; planned {lines}",
                ev.path, ev.lines_changed
            ),
        ));
    }
    r.evidence_refs.push(ev.path.clone());
    finish(r, &GateConfig::default(), Attempt::default())
}

pub fn review_gate(ev: &ReviewEvidence, cfg: &GateConfig, at: Attempt, ask: &Asker) -> GateResult {
    let mut r = start(Phase::Review);
    let mut budget = QuestionBudget::new();
    let id = Some(ev.task.id.as_str());
    if ev.typecheck.is_none()
        && ev.verification.is_empty()
        && ev.task.verification.is_empty()
        && ev.lint.is_none()
    {
        r.notes.push(NO_CHECKS.into());
    }
    if let Some(run) = &ev.typecheck {
        r.hard.push(outcome(
            "typecheck",
            id,
            run.ok,
            run.first_error
                .clone()
                .unwrap_or_else(|| run.command.clone()),
        ));
    }
    for command in &ev.task.verification {
        let run = ev.verification.iter().find(|r| &r.command == command);
        r.hard.push(outcome(
            "verification",
            id,
            run.is_some_and(|r| r.ok),
            run.and_then(|r| r.first_error.clone())
                .unwrap_or_else(|| format!("verification: {command}")),
        ));
    }
    for run in &ev.verification {
        if !ev.task.verification.contains(&run.command) {
            r.hard.push(outcome(
                "verification",
                id,
                run.ok,
                run.first_error
                    .clone()
                    .unwrap_or_else(|| run.command.clone()),
            ));
        }
    }
    if let Some(run) = &ev.lint {
        r.soft.push(outcome(
            "lint",
            id,
            run.ok,
            run.first_error
                .clone()
                .unwrap_or_else(|| run.command.clone()),
        ));
    }
    // [SOT:gate:security] Error findings are failed hard outcomes, warnings are missing items.
    let described = |f: &SecurityFinding| format!("{} {}:{} {}", f.rule, f.path, f.line, f.message);
    let errors: Vec<_> = ev.security.iter().filter(|f| f.severity == "error").collect();
    for f in errors.iter().take(SECURITY_SHOWN) {
        r.hard.push(outcome("security", id, false, described(f)));
    }
    if errors.len() > SECURITY_SHOWN {
        let more = errors.len() - SECURITY_SHOWN;
        r.hard
            .push(outcome(&format!("security: {more} more errors"), id, false, String::new()));
    }
    let warnings: Vec<_> = ev.security.iter().filter(|f| f.severity == "warning").collect();
    for f in warnings.iter().take(SECURITY_SHOWN) {
        r.missing.push(Missing { check: "security".into(), detail: described(f) });
    }
    if warnings.len() > SECURITY_SHOWN {
        r.missing.push(Missing {
            check: "security".into(),
            detail: format!("{} more warnings", warnings.len() - SECURITY_SHOWN),
        });
    }
    r.notes.extend(ev.security_notes.iter().cloned());
    // [SOT:quality:scan] Quality findings are advice (ADR 0020): missing items only, never an outcome.
    for f in &ev.quality {
        r.missing.push(Missing { check: format!("quality: {}", f.rule), detail: format!("{}:{} {}", f.path, f.line, f.message) });
    }
    r.notes.extend(ev.quality_notes.iter().cloned());
    r.soft.push(outcome(
        "unrelated_files",
        id,
        ev.changed.iter().all(|p| inside(p, &ev.task.write_set)),
        format!("changed files: {}", ev.changed.join(", ")),
    ));
    r.evidence_refs.extend(ev.changed.clone());
    if r.hard.iter().all(|c| c.passed) {
        let tails = ev
            .typecheck
            .iter()
            .chain(&ev.verification)
            .chain(&ev.lint)
            .map(|r| r.tail.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        // [SOT:gate:task-card] One card per task carries every requirement question.
        let reqs = &ev.task.requirements;
        let numbered = reqs
            .iter()
            .enumerate()
            .map(|(i, req)| format!("{}. {req}", i + 1))
            .collect::<Vec<_>>()
            .join("; ");
        let mut card = CardBuilder::new(ask.counter(), 800);
        card.field("requirements", &numbered, 3)
            .field("diff", &ev.diff_summary, 1)
            .field("checks", &tails, 2);
        let card = card.build();
        let questions: Vec<_> = reqs
            .iter()
            .enumerate()
            .map(|(i, req)| noul(format!("Is requirement {} met: {req}?", i + 1)))
            .collect();
        for qs in questions.chunks(12) {
            let answers = budget.ask(ask, Use::Requirement, &card, qs);
            for (q, a) in qs.iter().zip(&answers) {
                r.soft.push(soft_answer("requirement", &ev.task.id, q, a));
            }
        }
    }
    budget.finish(r, cfg, at)
}
