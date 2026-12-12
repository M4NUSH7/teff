//! 46-01: a profile decides which role uses the lead model and which the worker model, and never names a model.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use config_common::Env;
use teff_core::config::profile::{Profile, Slot, Tier, models_for, reviewer_models, slots, tier_of, verifier_order};
use teff_core::config::rules::ValueKind;
use teff_core::config::schema::{Registry, presets};
use teff_core::config::{ModelRef, Role, Workflow};

const ROLES: [Role; 5] = [Role::Orchestrator, Role::Implementor, Role::Worker, Role::Reviewer, Role::Utility];
const PROFILES: [Profile; 3] = [Profile::Economy, Profile::Balanced, Profile::Quality];

fn model(text: &str) -> ModelRef {
    text.parse().unwrap()
}

fn list(names: &[&str]) -> Vec<ModelRef> {
    names.iter().map(|n| model(n)).collect()
}

fn one(name: &str) -> Vec<ModelRef> {
    vec![model(&format!("p/{name}"))]
}

/// The list a role has of its own, to set or read.
fn own(w: &mut Workflow, role: Role) -> &mut Vec<ModelRef> {
    match role {
        Role::Orchestrator => &mut w.roles.orchestrator,
        Role::Implementor => &mut w.roles.implementor,
        Role::Worker => &mut w.roles.worker,
        Role::Reviewer => &mut w.roles.reviewer,
        Role::Utility => &mut w.roles.utility,
    }
}

/// A workflow whose lists are filled where `mask` has a bit: 0 orchestrator, 1 implementor, 2 worker, 3 reviewer, 4 utility, 5 default.
fn filled(mask: u32, profile: Profile) -> Workflow {
    let mut w = Workflow { profile, ..Workflow::default() };
    for (bit, role) in ROLES.into_iter().enumerate() {
        if mask & (1 << bit) != 0 {
            *own(&mut w, role) = one(role.as_str());
        }
    }
    if mask & (1 << 5) != 0 {
        w.roles.default = one("default");
    }
    w
}

/// Only the worker and the default lists are set.
fn worker_and_default(profile: Profile) -> Workflow {
    let mut w = Workflow { profile, ..Workflow::default() };
    w.roles.worker = one("worker");
    w.roles.default = one("default");
    w
}

/// The chain `Workflow::models_for` had before profiles existed.
fn legacy(w: &Workflow, role: Role) -> Option<Vec<ModelRef>> {
    let r = &w.roles;
    let chain: Vec<&Vec<ModelRef>> = match role {
        Role::Orchestrator => vec![&r.orchestrator, &r.implementor, &r.default],
        Role::Implementor => vec![&r.implementor, &r.default],
        Role::Worker => vec![&r.worker, &r.default],
        Role::Reviewer => vec![&r.reviewer, &r.default],
        Role::Utility => vec![&r.utility, &r.worker, &r.default],
    };
    chain.into_iter().find(|l| !l.is_empty()).cloned()
}

#[test]
fn balanced_chain_equals_the_legacy_chain() {
    for mask in 0..64 {
        let w = filled(mask, Profile::Balanced);
        for role in ROLES {
            let got = models_for(&w, role).map(<[ModelRef]>::to_vec);
            match legacy(&w, role) {
                Some(want) => assert_eq!(got, Ok(want), "mask {mask:06b}, {role}"),
                None => {
                    let err = got.unwrap_err();
                    assert_eq!(err.role, role);
                    assert_eq!(err.hint, format!("no model is set for the {role} role and no default model; set one with /model default"));
                }
            }
        }
    }
    assert_eq!(slots(Profile::Balanced, Role::Orchestrator), &[Slot::Own, Slot::Implementor, Slot::Default]);
    assert_eq!(slots(Profile::Balanced, Role::Implementor), &[Slot::Own, Slot::Default]);
    assert_eq!(slots(Profile::Balanced, Role::Worker), &[Slot::Own, Slot::Default]);
    assert_eq!(slots(Profile::Balanced, Role::Reviewer), &[Slot::Own, Slot::Default]);
    assert_eq!(slots(Profile::Balanced, Role::Utility), &[Slot::Own, Slot::Worker, Slot::Default]);
}

#[test]
fn default_profile_is_balanced() {
    assert_eq!(Profile::default(), Profile::Balanced);
    assert_eq!(Workflow::default().profile, Profile::Balanced);
    let env = Env::new();
    assert_eq!(env.load().0.workflow.profile, Profile::Balanced, "no file sets it");
    env.global_toml("profile = \"quality\"\n");
    let (settings, _) = env.load();
    assert!(settings.warnings.is_empty(), "{:?}", settings.warnings);
    assert_eq!(settings.workflow.profile, Profile::Quality, "workflow.profile is read");
}

#[test]
fn parse_rejects_unknown_with_the_three_names() {
    let err = Profile::parse("fast").unwrap_err();
    for name in ["economy", "balanced", "quality"] {
        assert!(err.contains(name), "{err}");
    }
    for profile in PROFILES {
        assert_eq!(Profile::parse(profile.as_str()), Ok(profile));
    }
}

#[test]
fn economy_tiers() {
    let want = [
        (Role::Orchestrator, Tier::Lead),
        (Role::Reviewer, Tier::Lead),
        (Role::Implementor, Tier::Worker),
        (Role::Worker, Tier::Worker),
        (Role::Utility, Tier::Worker),
    ];
    for (role, tier) in want {
        assert_eq!(tier_of(Profile::Economy, role), tier, "{role}");
    }
}

#[test]
fn balanced_tiers() {
    let want = [
        (Role::Orchestrator, Tier::Lead),
        (Role::Implementor, Tier::Lead),
        (Role::Reviewer, Tier::Lead),
        (Role::Worker, Tier::Worker),
        (Role::Utility, Tier::Worker),
    ];
    for (role, tier) in want {
        assert_eq!(tier_of(Profile::Balanced, role), tier, "{role}");
    }
}

#[test]
fn quality_tiers_are_all_lead() {
    for role in ROLES {
        assert_eq!(tier_of(Profile::Quality, role), Tier::Lead, "{role}");
    }
}

#[test]
fn economy_implementor_falls_to_worker_list() {
    let economy = worker_and_default(Profile::Economy);
    assert_eq!(models_for(&economy, Role::Implementor).unwrap(), one("worker"));
    let balanced = worker_and_default(Profile::Balanced);
    assert_eq!(models_for(&balanced, Role::Implementor).unwrap(), one("default"));
    assert_eq!(slots(Profile::Economy, Role::Orchestrator), &[Slot::Own, Slot::Default]);
    assert_eq!(slots(Profile::Economy, Role::Reviewer), &[Slot::Own, Slot::Default]);
    assert_eq!(slots(Profile::Economy, Role::Implementor), &[Slot::Own, Slot::Worker, Slot::Default]);
    assert_eq!(slots(Profile::Economy, Role::Utility), &[Slot::Own, Slot::Worker, Slot::Default]);
    assert_eq!(slots(Profile::Economy, Role::Worker), &[Slot::Own, Slot::Default]);
}

#[test]
fn quality_ignores_the_worker_list() {
    let quality = worker_and_default(Profile::Quality);
    assert_eq!(models_for(&quality, Role::Worker).unwrap(), one("default"));
    assert_eq!(models_for(&quality, Role::Utility).unwrap(), one("default"));
    for role in [Role::Orchestrator, Role::Implementor, Role::Reviewer, Role::Utility] {
        assert_eq!(slots(Profile::Quality, role), &[Slot::Own, Slot::Default], "{role}");
    }
    assert_eq!(slots(Profile::Quality, Role::Worker), &[Slot::Default]);
}

#[test]
fn own_role_list_always_wins() {
    for profile in PROFILES {
        for role in [Role::Orchestrator, Role::Implementor, Role::Reviewer, Role::Utility] {
            let mut w = worker_and_default(profile);
            *own(&mut w, role) = list(&["own/list", "own/second"]);
            assert_eq!(models_for(&w, role).unwrap(), list(&["own/list", "own/second"]), "{profile:?} {role}");
        }
        let mut w = Workflow { profile, ..Workflow::default() };
        w.roles.reviewer = one("reviewer");
        w.roles.default = one("default");
        assert_eq!(models_for(&w, Role::Reviewer).unwrap(), one("reviewer"), "{profile:?}");
    }
}

#[test]
fn verifier_prefers_second_vendor() {
    let writer = model("a/x");
    assert_eq!(verifier_order(&list(&["a/y", "b/z"]), &writer), list(&["b/z", "a/y"]));
    assert_eq!(verifier_order(&list(&["a/y"]), &writer), list(&["a/y"]), "no second vendor: unchanged");
    assert_eq!(
        verifier_order(&list(&["a/y", "b/z", "c/w", "a/v"]), &writer),
        list(&["b/z", "c/w", "a/y", "a/v"]),
        "the other vendors first, each side in its own order"
    );
}

#[test]
fn reviewer_models_only_reorders_under_quality() {
    let writer = model("a/x");
    for profile in PROFILES {
        let mut w = Workflow { profile, ..Workflow::default() };
        w.roles.reviewer = list(&["a/y", "b/z"]);
        let got = reviewer_models(&w, &writer);
        let want = if profile == Profile::Quality { list(&["b/z", "a/y"]) } else { list(&["a/y", "b/z"]) };
        assert_eq!(got, want, "{profile:?}");
    }
}

#[test]
fn routing_pins_are_unchanged() {
    for profile in PROFILES {
        let w = filled(1 << 5, profile);
        for role in ROLES {
            assert!(models_for(&w, role).is_ok(), "{profile:?} {role}");
        }
        assert!(!reviewer_models(&w, &model("a/x")).is_empty());
        assert_eq!(w.routing.worker_min_confidence, 0.85, "{profile:?}");
        assert_eq!(w.routing.worker_max_difficulty, 0.5, "{profile:?}");
    }
}

#[test]
fn presets_and_row_name_no_model() {
    let row = Registry::shared().get("workflow.profile").expect("the profile row");
    assert_eq!(row.kind.0, ValueKind::Choice(&["economy", "balanced", "quality"]));
    assert_eq!(row.default, Some(toml::Value::String("balanced".into())));
    for preset in presets::all().unwrap() {
        assert!(!preset.workflow.contains_key("roles"), "{} has a roles table", preset.name);
        for value in preset.values() {
            assert!(!value.path.starts_with("workflow.roles"), "{}: {}", preset.name, value.path);
            assert!(!value.path.ends_with(".models"), "{}: {}", preset.name, value.path);
        }
    }
}
