//! The command table as Markdown, for `docs/commands.md`.

use super::primaries::{self, Primary, Route};

// [SOT:docs:commands-md] the command table as Markdown; docs/commands.md holds exactly this text.
/// Markdown for every listed primary and its listed children, in table order.
pub fn render() -> String {
    primaries::table()
        .iter()
        .filter(|p| p.listed)
        .map(section)
        .collect::<Vec<_>>()
        .join("\n")
}

fn section(p: &Primary) -> String {
    let mut out = format!("## /{}\n\n{}\n", p.name, p.summary);
    if !p.aliases.is_empty() {
        let aliases: Vec<String> = p.aliases.iter().map(|a| format!("`/{a}`")).collect();
        out.push_str(&format!("\nAliases: {}\n", aliases.join(", ")));
    }
    let children: Vec<_> = p.children.iter().filter(|c| c.listed).collect();
    if !children.is_empty() {
        out.push_str("\n| Child | What it does | Runs |\n|---|---|---|\n");
        for c in children {
            out.push_str(&format!(
                "| `{}` | {} | {} |\n",
                c.name,
                c.summary,
                runs(c.route)
            ));
        }
    }
    out
}

fn runs(route: Route) -> String {
    match route {
        Route::To {
            target, args: "", ..
        } => format!("`/{target}`"),
        Route::To { target, args, .. } => format!("`/{target} {args}`"),
        Route::Bare | Route::Open | Route::Pass => "the primary".to_string(),
    }
}
