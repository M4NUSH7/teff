use super::RuleSet;

pub fn embedded(files: &[(&str, &str)]) -> RuleSet {
    let mut set = RuleSet::default();
    for &(name, source) in files {
        let rules = RuleSet::from_str(source)
            .unwrap_or_else(|issue| panic!("embedded rule {name}: {issue}"));
        for (id, rule) in rules.0 {
            assert!(
                !set.0.contains_key(&id),
                "embedded rule {name}: duplicate id {id}"
            );
            set.0.insert(id, rule);
        }
    }
    set
}

impl RuleSet {
    pub fn overlay(mut self, higher: RuleSet) -> RuleSet {
        self.0.extend(higher.0);
        self
    }

    pub fn without(mut self, ids: &[String]) -> RuleSet {
        for id in ids {
            self.0.remove(id);
        }
        self
    }
}
