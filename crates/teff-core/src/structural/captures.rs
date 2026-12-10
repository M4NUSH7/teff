use super::NodeRef;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
pub struct Capture<'t> {
    pub node: NodeRef<'t>,
}

// [SOT:structural:captures] Capture bindings compare trimmed text and merge without changing their inputs.
#[derive(Clone, Default, Debug)]
pub struct Captures<'t> {
    singles: BTreeMap<String, Capture<'t>>,
    multis: BTreeMap<String, Vec<Capture<'t>>>,
}

impl<'t> Captures<'t> {
    pub(super) fn weight(&self) -> usize {
        self.singles.len() + self.multis.values().map(Vec::len).sum::<usize>()
    }
    pub fn single(&self, name: &str) -> Option<&Capture<'t>> {
        self.singles.get(name)
    }
    pub fn multi(&self, name: &str) -> Option<&[Capture<'t>]> {
        self.multis.get(name).map(Vec::as_slice)
    }
    pub fn names(&self) -> Vec<String> {
        self.singles
            .keys()
            .chain(self.multis.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    pub fn merge(&self, other: &Captures<'t>) -> Option<Captures<'t>> {
        let mut merged = self.clone();
        for (name, cap) in &other.singles {
            if !merged.bind_single(name, cap.node) {
                return None;
            }
        }
        for (name, caps) in &other.multis {
            if !merged.bind_multi(name, caps.clone()) {
                return None;
            }
        }
        Some(merged)
    }
    pub(super) fn bind_single(&mut self, name: &str, node: NodeRef<'t>) -> bool {
        if name == "_" {
            return true;
        }
        if self
            .single(name)
            .is_some_and(|old| old.node.text().trim() != node.text().trim())
            || self
                .multi(name)
                .is_some_and(|old| multi_text(old).trim() != node.text().trim())
        {
            return false;
        }
        self.singles
            .entry(name.to_owned())
            .or_insert(Capture { node });
        true
    }
    pub(super) fn bind_multi(&mut self, name: &str, caps: Vec<Capture<'t>>) -> bool {
        if name == "_" {
            return true;
        }
        if self.multi(name).is_some_and(|old| {
            old.len() != caps.len()
                || old
                    .iter()
                    .zip(&caps)
                    .any(|(a, b)| a.node.text().trim() != b.node.text().trim())
        }) || self
            .single(name)
            .is_some_and(|old| old.node.text().trim() != multi_text(&caps).trim())
        {
            return false;
        }
        self.multis.entry(name.to_owned()).or_insert(caps);
        true
    }
}

pub(super) fn multi_text<'t>(caps: &[Capture<'t>]) -> &'t str {
    match (caps.first(), caps.last()) {
        (Some(first), Some(last)) => {
            &first.node.source[first.node.byte_range().start..last.node.byte_range().end]
        }
        _ => "",
    }
}
