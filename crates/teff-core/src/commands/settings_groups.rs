//! The groups of the settings screen and the rows of each.

/// One row: the plain name and the registry key it changes (`workflow.effort.*` is the effort slider).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupRow {
    pub name: &'static str,
    pub key: &'static str,
}

/// One tab of the settings screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    pub name: &'static str,
    pub rows: &'static [GroupRow],
}

// [SOT:settings:groups] The groups in tab order, each with its rows in screen order.
pub static GROUPS: &[Group] = &[];

/// The group named `name`, any case.
pub fn find(name: &str) -> Option<&'static Group> {
    GROUPS.iter().find(|g| g.name.eq_ignore_ascii_case(name))
}
