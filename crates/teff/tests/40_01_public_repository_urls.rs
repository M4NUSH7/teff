//! The updater, the licence listing and the workspace manifest name the public repository.

const RELEASE: &str = include_str!("../src/release.rs");
const LICENCES: &str = include_str!("../../../THIRD-PARTY-LICENSES");
const MANIFEST: &str = include_str!("../../../Cargo.toml");
const PUBLIC: &str = "https://github.com/M4NUSH7/teff";

fn has_line(text: &str, want: &str) -> bool {
    text.lines().any(|l| l.trim_end() == want)
}

#[test]
fn release_repo_constant_is_the_public_repository() {
    let want = format!("pub const REPO: &str = \"{PUBLIC}\";");
    assert!(has_line(RELEASE, &want), "release.rs must hold the line: {want}");
}

#[test]
fn release_unit_test_expects_the_public_slug() {
    assert!(RELEASE.contains("assert_eq!(repo_slug(), \"M4NUSH7/teff\","));
}

#[test]
fn third_party_licences_name_the_public_repository() {
    let want = format!("teff 0.2.0 - {PUBLIC}");
    let own: Vec<&str> = LICENCES.lines().map(str::trim).filter(|l| l.starts_with("teff 0.2.0 - ")).collect();
    assert_eq!(own, vec![want.as_str()]);
}

#[test]
fn workspace_manifest_names_the_public_repository() {
    let want = format!("repository = \"{PUBLIC}\"");
    assert!(has_line(MANIFEST, &want), "Cargo.toml must hold the line: {want}");
}

#[test]
fn workspace_manifest_points_at_the_licence_file() {
    assert!(has_line(MANIFEST, "license-file = \"LICENSE\""));
    assert!(!MANIFEST.lines().any(|l| l.starts_with("license = ")));
}
