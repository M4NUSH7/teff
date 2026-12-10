//! Regenerates the embedded catalogue snapshot from models.dev with the same filter that
//! `teff update` uses.
//!
//! `cargo run -p teff-provider --example refresh_catalogue -- <out> [--from <api.json>]`

use teff_provider::catalogue::{self, PACKAGE_FORMATS};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = args
        .first()
        .ok_or("usage: refresh_catalogue <out> [--from <api.json>]")?;
    let raw = match args.iter().position(|a| a == "--from") {
        Some(i) => std::fs::read_to_string(args.get(i + 1).ok_or("--from needs a path")?)?,
        None => {
            let client = teff_provider::http::client()?;
            let resp = client
                .get(catalogue::SOURCE_URL)
                .send()
                .await?
                .error_for_status()?;
            resp.text().await?
        }
    };
    let (cat, report) = catalogue::filter(&serde_json::from_str(&raw)?)?;
    let snapshot = catalogue::to_snapshot(&cat)?;
    std::fs::write(out, &snapshot)?;

    println!("source bytes: {}", raw.len());
    println!("snapshot bytes: {}", snapshot.len());
    println!(
        "providers kept: {}, models kept: {}, models dropped: {}",
        report.kept_providers, report.kept_models, report.dropped_models
    );
    println!("format mapping:");
    for (package, format, base) in PACKAGE_FORMATS {
        println!(
            "  {package} -> {format:?}{}",
            base.map(|b| format!(" (default base {b})"))
                .unwrap_or_default()
        );
    }
    let added: Vec<_> = catalogue::added().iter().map(|p| p.id.as_str()).collect();
    println!("added from catalogue/added.json (when the source lacks them): {}", added.join(", "));
    println!("dropped providers:");
    for (id, why) in &report.dropped_providers {
        println!("  {id}: {why}");
    }
    Ok(())
}
