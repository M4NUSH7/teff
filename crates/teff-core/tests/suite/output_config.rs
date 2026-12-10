use crate::config_common;

use config_common::Env;
use serde_json::json;
use teff_core::config::{
    self, DEFAULT_WORKFLOW_JSON, MaxOutput, OutputCfg, Target, Workflow, rules,
};

#[test]
fn defaults_and_output_rules_round_trip_and_validate_bounds() {
    let cfg = OutputCfg::default();
    assert_eq!(cfg.narration, "strip");
    assert_eq!(cfg.narration_chars, 600);
    assert_eq!(cfg.continue_max, 3);
    assert_eq!(
        cfg.max_output,
        MaxOutput {
            orchestrator: 8192,
            implementor: 0,
            worker: 8192,
            reviewer: 4096,
            utility: 1024,
        }
    );
    let workflow: Workflow = serde_json::from_str(DEFAULT_WORKFLOW_JSON).unwrap();
    assert_eq!(workflow.output, cfg);
    assert_eq!(workflow.effort.utility, "low");
    let value = serde_json::to_value(&workflow).unwrap();
    rules::check("workflow", &value).unwrap();
    assert_eq!(serde_json::from_value::<Workflow>(value).unwrap(), workflow);
    assert_eq!(serde_json::from_str::<Workflow>("{}").unwrap().output, cfg);
    for mode in ["strip", "keep"] {
        rules::check("workflow.output.narration", &json!(mode)).unwrap();
    }
    let err = rules::check("workflow.output.narration", &json!("x")).unwrap_err();
    assert!(err.contains("strip") && err.contains("keep"), "{err}");
    for (key, max) in [
        ("workflow.output.narration_chars", 100_000),
        ("workflow.output.continue_max", 10),
        ("workflow.output.max_output.orchestrator", 1_000_000),
        ("workflow.output.max_output.implementor", 1_000_000),
        ("workflow.output.max_output.worker", 1_000_000),
        ("workflow.output.max_output.reviewer", 1_000_000),
        ("workflow.output.max_output.utility", 1_000_000),
    ] {
        for accepted in [0, max] {
            rules::check(key, &json!(accepted)).unwrap();
        }
        for rejected in [
            json!(-1),
            json!(max + 1),
            json!(0.5),
            json!("1"),
            json!(true),
        ] {
            assert!(rules::check(key, &rejected).is_err(), "{key} = {rejected}");
        }
    }
    for effort in ["low", "medium", "high"] {
        rules::check("workflow.effort.utility", &json!(effort)).unwrap();
    }
    assert!(rules::check("workflow.effort.utility", &json!("extreme")).is_err());
    let env = Env::new();
    let err = config::set(
        &env.home,
        &env.project,
        "workflow.output.narration",
        "x",
        Target::Global,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("strip") && err.contains("keep"), "{err}");
    env.write_home(
        "workflow.json",
        r#"{"output":{"narration":"x"},"effort":{"utility":"extreme"}}"#,
    );
    let (settings, _) = env.load();
    assert_eq!(settings.workflow.output, cfg);
    assert_eq!(settings.workflow.effort.utility, "low");
    let warnings = settings.warnings.join("\n");
    assert!(
        warnings.contains("strip") && warnings.contains("keep"),
        "{warnings}"
    );
    assert!(warnings.contains("workflow.effort.utility"), "{warnings}");
}
