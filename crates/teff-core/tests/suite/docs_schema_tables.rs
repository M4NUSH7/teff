use teff_core::config::schema::Registry;

const DOC_PATH: &str = "docs/settings.md";
const DOC: &str = include_str!("../../../../docs/settings.md");
const BEGIN: &str = "<!-- schema:begin -->";
const END: &str = "<!-- schema:end -->";

#[test]
fn docs_schema_tables_match_registry() {
    let files = ["workflow.toml", "config.toml"];
    assert_eq!(
        DOC.matches(BEGIN).count(),
        files.len(),
        "{DOC_PATH}: expected one schema table per file"
    );
    assert_eq!(
        DOC.matches(END).count(),
        files.len(),
        "{DOC_PATH}: unmatched schema end marker"
    );

    let rendered = Registry::shared().render(true);
    let rendered_rows: Vec<_> = rendered.lines().collect();
    assert!(
        rendered_rows.len() > 2,
        "schema registry rendered no key rows"
    );

    for (file, block) in files.into_iter().zip(DOC.split(BEGIN).skip(1)) {
        let (table, _) = block
            .split_once(END)
            .expect("schema table has no end marker");
        let actual: Vec<_> = table
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let expected: Vec<_> = rendered_rows
            .iter()
            .copied()
            .enumerate()
            .filter(|(index, row)| *index < 2 || row.split(" | ").nth(4) == Some(file))
            .map(|(_, row)| row)
            .collect();
        assert!(expected.len() > 2, "schema registry has no {file} keys");

        for row in 0..actual.len().max(expected.len()) {
            assert_eq!(
                actual.get(row),
                expected.get(row),
                "{DOC_PATH}: {file} schema differs at row {}; regenerate with teff config schema --md",
                row + 1
            );
        }
    }
}
