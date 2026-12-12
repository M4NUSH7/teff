//! Skills that ship inside the binary: `(name, SKILL.md text)`, inserted below any global or project skill of the same name.

// [SOT:skills:bundled] The shipped skills as (name, SKILL.md text).
pub fn skills() -> Vec<(&'static str, &'static str)> {
    vec![("workflow-reference", include_str!("bundled/workflow-reference/SKILL.md"))]
}
