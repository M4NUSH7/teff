//! Trigger matching: BM25 candidates, the judge's pick, what each answer puts in the dynamic block,
//! the card shape and size, and the invocation rows.

use crate::tools_common;
use crate::skills_support as support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use support::*;
use teff_core::context::{DynamicSection, TurnInfo, TurnPart};
use teff_core::protocol::Role;
use teff_core::skills::{Armed, InvocationLog, SkillMatcher, Skills};
use teff_core::tokens;
use teff_gate::ask::Asker;
use teff_store::TeffHome;
use tools_common::Env;

const DOCKER_PROMPT: &str = "my healthcheck and dockerfile entrypoint are failing";
const DOCKER_HOOK: &str = "Run and debug multi-container setups from compose files";

struct Rig {
    env: Env,
    skills: Arc<Skills>,
    log: Arc<InvocationLog>,
    armed: Arc<Armed>,
}

fn rig() -> Rig {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    install_valid(&home);
    write_skill(&home.skills(), "big-body", "big-body", "Zebracorn handling for the oversized notes.", "", &"word ".repeat(3000));
    let (skills, warnings) = Skills::load(&home, &env.root, &["workflow-reference".to_string()]);
    assert!(warnings.is_empty(), "{warnings:?}");
    Rig {
        log: Arc::new(InvocationLog::new(Some(env.db.clone()))),
        armed: Arc::new(Armed::default()),
        skills: Arc::new(skills),
        env,
    }
}

impl Rig {
    fn matcher(&self, asker: Option<Arc<Asker>>) -> SkillMatcher {
        SkillMatcher::new(self.skills.clone(), asker, self.log.clone(), self.armed.clone())
    }

    fn info(&self, turn: u32, prompt: &str) -> TurnInfo {
        TurnInfo {
            write_set: true,
            session: self.env.cx("c").session,
            turn,
            role: Role::Orchestrator,
            prompt: prompt.into(),
            context_used: 0.1,
        }
    }

    /// `(how, skill, hash, turn)` of every invocation row, oldest first.
    fn rows(&self) -> Vec<(String, String, String, u32)> {
        self.env.db.flush().unwrap();
        self.env
            .db
            .read(|c| {
                let mut stmt = c.prepare("SELECT how, skill, hash, turn FROM skill_invocations ORDER BY created_at, rowid")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap()
    }
}

#[tokio::test]
async fn no_candidates_means_no_section_and_no_question() {
    let r = rig();
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = asked.clone();
    let judge = asker(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        choice(0)
    });
    let m = r.matcher(Some(judge));
    assert_eq!(m.build(&r.info(1, "completely unrelated question")).await, None);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert!(r.rows().is_empty());
}

#[tokio::test]
async fn judge_picking_an_auto_skill_loads_its_body_and_logs_auto_with_the_hash() {
    let r = rig();
    let cards = Arc::new(Mutex::new(Vec::new()));
    let seen = cards.clone();
    let judge = asker(move |card| {
        seen.lock().unwrap().push(card.to_string());
        choice(0)
    });
    let docker = r.skills.get("docker-compose").unwrap().clone();
    let got = r.matcher(Some(judge)).build(&r.info(1, DOCKER_PROMPT)).await.unwrap();
    let head = format!("skill docker-compose (loaded)\ndirectory: {}\n# Docker Compose", docker.dir.display());
    assert!(got.starts_with(&head), "{got}");
    assert!(got.contains("Common mistakes: forgetting dockerfile"), "{got}");
    assert_eq!(*cards.lock().unwrap(), [format!("prompt: {DOCKER_PROMPT}\ndocker-compose: {DOCKER_HOOK}")]);
    assert_eq!(r.rows(), [("auto".to_string(), "docker-compose".to_string(), docker.hash.clone(), 1)]);
}

#[tokio::test]
async fn none_loads_nothing_and_logs_nothing() {
    let r = rig();
    // Options are the candidate and `none`: index 1 is `none`.
    assert_eq!(r.matcher(Some(asker(|_| choice(1)))).build(&r.info(1, DOCKER_PROMPT)).await, None);
    assert!(r.rows().is_empty());
}

#[tokio::test]
async fn unknown_user_only_oversized_and_missing_judge_only_name_the_candidates() {
    let r = rig();
    let named = |name: &str| format!("possibly relevant skills: {name}; load with the skill tool");
    let tf = "tfstate drift hcl backend-lock";
    let big = "zebracorn oversized notes";
    let unavailable = Arc::new(Asker::new(Arc::new(tokens::count), None));
    let cases: Vec<(Option<Arc<Asker>>, &str, &str)> = vec![
        (Some(asker(|_| unknown())), DOCKER_PROMPT, "docker-compose"),
        (Some(asker(|_| choice(0))), tf, "terraform-plan"),
        (Some(asker(|_| choice(0))), big, "big-body"),
        (None, DOCKER_PROMPT, "docker-compose"),
        (Some(unavailable), DOCKER_PROMPT, "docker-compose"),
    ];
    for (judge, prompt, name) in cases {
        let got = r.matcher(judge).build(&r.info(1, prompt)).await;
        assert_eq!(got, Some(named(name)), "{prompt}");
    }
    assert!(r.rows().is_empty(), "naming a skill is not an invocation");
}

#[tokio::test]
async fn several_candidates_are_all_named_and_the_card_lists_each_hook() {
    let r = rig();
    let cards = Arc::new(Mutex::new(Vec::new()));
    let seen = cards.clone();
    let judge = asker(move |card| {
        seen.lock().unwrap().push(card.to_string());
        unknown()
    });
    let got = r.matcher(Some(judge)).build(&r.info(1, "healthcheck tfstate")).await.unwrap();
    assert!(got.starts_with("possibly relevant skills: "), "{got}");
    assert!(got.contains("docker-compose") && got.contains("terraform-plan"), "{got}");
    let card = cards.lock().unwrap()[0].clone();
    assert!(card.starts_with("prompt: healthcheck tfstate\n"), "{card}");
    assert!(card.contains(&format!("docker-compose: {DOCKER_HOOK}")), "{card}");
    assert!(card.contains("terraform-plan: Plan and review infrastructure changes before applying them"), "{card}");
}

#[tokio::test]
async fn a_user_invocation_rides_on_the_next_turn_with_its_arguments_and_logs_user() {
    let r = rig();
    let m = r.matcher(None);
    let session = r.info(1, "x").session;
    r.armed.arm(&session, "docker-compose", " fix the healthcheck ");
    r.armed.arm(&session, "not-a-skill", "");
    let got = m.build(&r.info(2, "an unrelated prompt")).await.unwrap();
    assert!(got.starts_with("skill docker-compose (loaded)\ndirectory: "), "{got}");
    assert!(got.ends_with("\narguments: fix the healthcheck"), "{got}");
    assert!(!got.contains("not-a-skill"));
    assert_eq!(m.build(&r.info(3, "an unrelated prompt")).await, None, "taken once");
    let rows = r.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_str(), rows[0].1.as_str(), rows[0].3), ("user", "docker-compose", 2));
}

#[tokio::test]
async fn the_card_stays_within_800_tokens_for_a_long_prompt() {
    let r = rig();
    let widest = Arc::new(Mutex::new(0usize));
    let seen = widest.clone();
    let judge = Arc::new(
        Asker::scripted(Arc::new(move |_use, card: &teff_gate::protocol::Card, qs: &[teff_gate::protocol::Question]| {
            let mut w = seen.lock().unwrap();
            *w = (*w).max(tokens::count(&card.text));
            qs.iter().map(|_| choice(0)).collect()
        }))
        .with_counter(Arc::new(tokens::count)),
    );
    let long = format!("{DOCKER_PROMPT} {}", "padding words about nothing in particular ".repeat(600));
    let got = r.matcher(Some(judge)).build(&r.info(1, &long)).await.unwrap();
    assert!(got.starts_with("skill docker-compose (loaded)"), "{got}");
    let widest = *widest.lock().unwrap();
    assert!(widest > 0 && widest <= 800, "{widest}");
}

#[test]
fn candidates_are_bm25_over_name_and_description_at_most_n() {
    let r = rig();
    let first = r.skills.candidates("docker compose", 3);
    assert_eq!(first.first().map(|s| s.name.as_str()), Some("docker-compose"));
    let many = "container tfstate rebase postgres kubernetes redis graphql";
    assert_eq!(r.skills.candidates(many, 3).len(), 3);
    assert_eq!(r.skills.candidates(many, 1).len(), 1);
    assert!(r.skills.candidates("a of it", 3).is_empty(), "no keywords");
    assert!(r.skills.candidates("zzzunmatched", 3).is_empty());
}

#[tokio::test]
async fn it_is_the_skills_section_of_the_dynamic_block() {
    let r = rig();
    let m = r.matcher(None);
    assert_eq!(m.section(), DynamicSection::Skills);
    let info = r.info(1, DOCKER_PROMPT);
    assert_eq!(m.render(&info).await, Some("possibly relevant skills: docker-compose; load with the skill tool".into()));
}
