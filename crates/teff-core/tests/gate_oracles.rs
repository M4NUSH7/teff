use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use teff_core::gate::oracles::{AskerDepth, AskerKeyword, AskerRisk};
use teff_core::plan_gate::{DepthOracle, NEEDS_PLAN_OPTIONS, NEEDS_PLAN_QUESTION, Need};
use teff_core::policy::{Risk, RiskOracle};
use teff_core::sot::{AssignItem, ItemKind, Keyword, KeywordOracle};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Decoded};

#[test]
fn gate_depth_maps_every_option_probability_unknown_and_warms_without_waiting() {
    for (index, need) in [Need::Question, Need::SmallEdit, Need::Feature, Need::Fix]
        .into_iter()
        .enumerate()
    {
        let ask = Asker::scripted(Arc::new(move |use_, card, qs| {
            assert_eq!(use_, Use::NeedsPlan);
            assert_eq!(card.text, "prompt: hello");
            assert_eq!(qs[0].text, NEEDS_PLAN_QUESTION);
            assert_eq!(qs[0].options, NEEDS_PLAN_OPTIONS);
            vec![Answer {
                decoded: Decoded::Choice(index),
                probabilities: vec![0.7, 0.75, 0.8, 0.9],
                checkpoint: "fixture".into(),
                cached: true,
            }]
        }));
        let a = AskerDepth::new(Arc::new(ask)).classify("prompt: hello");
        assert_eq!(a.need, Some(need));
        assert_eq!(a.p, Some([0.7, 0.75, 0.8, 0.9][index]));
        assert!(a.cached);
    }
    let a = AskerDepth::new(Arc::new(Asker::new(Arc::new(|_| 1), None)))
        .classify("prompt: hello");
    assert_eq!((a.need, a.p), (None, None));
    let calls = Arc::new(AtomicUsize::new(0));
    let n = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, card, qs| {
        assert_eq!(card.text, "prompt: hello");
        std::thread::sleep(Duration::from_millis(300));
        n.fetch_add(1, Ordering::SeqCst);
        qs.iter().map(|_| teff_gate::ask::unknown(4)).collect()
    }));
    let oracle = AskerDepth::new(Arc::new(ask));
    let started = Instant::now();
    oracle.warm();
    assert!(started.elapsed() < Duration::from_millis(250));
    let deadline = Instant::now() + Duration::from_secs(3);
    while calls.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}
#[tokio::test]
async fn gate_risk_and_keyword_choices_and_abstention() {
    for index in 0..4 {
        let ask = Arc::new(Asker::scripted(Arc::new(move |_, _, _| {
            vec![Answer {
                decoded: if index == 3 {
                    Decoded::Unknown
                } else {
                    Decoded::Choice(index)
                },
                probabilities: vec![0.99; 3],
                checkpoint: "fixture".into(),
                cached: false,
            }]
        })));
        let risk = AskerRisk(ask.clone()).shell_risk("echo hello").await;
        assert_eq!(
            risk,
            [
                Some(Risk::ReadOnly),
                Some(Risk::Writes),
                Some(Risk::Destructive),
                None
            ][index]
        );
        let item = AssignItem {
            kind: ItemKind::File,
            reference: "a.rs".into(),
            path: Some("a.rs".into()),
            text: "component".into(),
            symbols: vec!["Component".into()],
        };
        let keyword = Keyword {
            name: "UI".into(),
            description: "components".into(),
            active: true,
            paths: vec![],
        };
        let picked = AskerKeyword(ask).pick(&item, &[keyword]).await;
        assert_eq!(picked, if index == 0 { Some("UI".into()) } else { None });
    }
}
