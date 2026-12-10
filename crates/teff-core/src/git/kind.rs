use teff_gate::ask::{Asker, Use};
use teff_gate::card::CardBuilder;
use teff_gate::plan::Plan;
use teff_gate::protocol::{Decoded, Kind, Question};

pub fn decide(asker: Option<&Asker>, plan: &Plan) -> String {
    let paths: Vec<_> = plan.tasks.iter().flat_map(|t| &t.write_set).collect();
    if !paths.is_empty()
        && paths.iter().all(|p| {
            let path = p.replace('\\', "/");
            path.starts_with("docs/")
                || std::path::Path::new(&path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| {
                        matches!(
                            e.to_ascii_lowercase().as_str(),
                            "md" | "rst" | "adoc" | "txt"
                        )
                    })
        })
    {
        return "docs".into();
    }
    let Some(asker) = asker else {
        return "feature".into();
    };
    let kinds = ["feature", "fix", "refactor", "docs", "chore"];
    let options = [
        "feature: new behaviour",
        "fix: corrects a bug",
        "refactor: restructures code without changing behaviour",
        "docs: documentation only",
        "chore: build, config, dependencies or tooling",
    ];
    let mut card = CardBuilder::new(asker.counter(), 800);
    card.field("understanding", &plan.understanding, 2).field(
        "paths",
        &paths
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        1,
    );
    let q = Question {
        kind: Kind::Choice,
        text: "What kind of change is this?".into(),
        options: options.map(String::from).to_vec(),
    };
    match asker
        .ask(Use::GitKind, &card.build(), &[q])
        .first()
        .map(|a| &a.decoded)
    {
        Some(Decoded::Choice(i)) => kinds.get(*i).unwrap_or(&"feature").to_string(),
        _ => "feature".into(),
    }
}

pub fn slug(text: &str) -> String {
    let words: Vec<_> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let slug = words.join("-").to_ascii_lowercase();
    let slug = slug[..slug.len().min(40)].trim_end_matches('-');
    if slug.is_empty() {
        "change".into()
    } else {
        slug.into()
    }
}
