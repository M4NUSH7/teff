use teff_gate::ask::{Asker, Use};
use teff_gate::plan::Plan;
use teff_gate::protocol::Decoded;
use teff_gate::templates::{self, TemplateId, Vars};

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
    let rendered = templates::render(
        TemplateId::GitKind,
        &Vars::new(asker.counter())
            .set("understanding", plan.understanding.as_str())
            .list("paths", paths.iter().map(|p| p.as_str())),
    );
    match asker
        .ask(Use::GitKind, &rendered.card, &rendered.questions)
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
