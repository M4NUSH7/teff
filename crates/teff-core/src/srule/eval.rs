use std::collections::HashMap;

use super::model::{Expr, Relation, Rule};
use crate::structural::{Captures, Match, NodeRef, Pattern, Tree, find_all, match_at};

const VISIT_BUDGET: usize = 2_000_000;

struct Eval<'t> {
    tree: &'t Tree,
    remaining: usize,
    sequences: HashMap<usize, Vec<Match<'t>>>,
    node_count: usize,
}

#[derive(Clone)]
struct State<'t> {
    captures: Captures<'t>,
    end_byte: usize,
}

impl Eval<'_> {
    fn spend(&mut self, count: usize) -> bool {
        if self.remaining < count {
            self.remaining = 0;
            false
        } else {
            self.remaining -= count;
            true
        }
    }
}

// [SOT:srule:eval] Ordered evaluation and bounded relational walks share a per-rule visit budget.
pub fn eval_rule<'t>(rule: &Rule, tree: &'t Tree) -> Vec<Match<'t>> {
    if !rule.languages.contains(&tree.lang()) {
        return Vec::new();
    }
    let mut nodes = Vec::new();
    let mut pending = vec![tree.root()];
    for _ in 0..VISIT_BUDGET {
        let Some(node) = pending.pop() else { break };
        nodes.push(node);
        pending.extend(node.children().into_iter().rev());
    }
    let mut eval = Eval {
        tree,
        remaining: VISIT_BUDGET,
        sequences: HashMap::new(),
        node_count: nodes.len(),
    };
    let mut matches = Vec::new();
    for node in nodes {
        if !eval.spend(1) {
            break;
        }
        if !candidate(&rule.expression, node, tree) || !node.valid() {
            continue;
        }
        let seed = State {
            captures: Captures::default(),
            end_byte: node.byte_range().end,
        };
        let Some(mut state) = evaluate(&rule.expression, node, &seed, &mut eval) else {
            continue;
        };
        let mut valid = true;
        for (name, constraint) in &rule.constraints {
            let captures: Vec<_> = if let Some(capture) = state.captures.single(name) {
                vec![capture.node]
            } else if let Some(captures) = state.captures.multi(name) {
                captures.iter().map(|capture| capture.node).collect()
            } else {
                valid = false;
                break;
            };
            for captured in captures {
                if let Some(result) = evaluate(constraint, captured, &state, &mut eval) {
                    state.captures = result.captures;
                } else {
                    valid = false;
                    break;
                }
            }
            if !valid {
                break;
            }
        }
        if valid && eval.remaining > 0 {
            matches.push(Match {
                node,
                end_byte: state.end_byte,
                captures: state.captures,
            });
        }
    }
    matches
}

fn candidate(expr: &Expr, node: NodeRef<'_>, tree: &Tree) -> bool {
    if expr.kind.as_deref().is_some_and(|kind| kind != node.kind()) {
        return false;
    }
    if let Some(compiled) = &expr.pattern {
        let Some(pattern) = compiled.patterns.iter().find(|p| p.lang() == tree.lang()) else {
            return false;
        };
        if !compiled.wildcard
            && pattern.root_kind() != tree.root().kind()
            && pattern.root_kind() != node.kind()
        {
            return false;
        }
    }
    true
}

fn evaluate<'t>(
    expr: &Expr,
    node: NodeRef<'t>,
    seed: &State<'t>,
    eval: &mut Eval<'t>,
) -> Option<State<'t>> {
    if !eval.spend(1) || !node.valid() {
        return None;
    }
    let mut state = seed.clone();
    if let Some(compiled) = &expr.pattern {
        let pattern = compiled
            .patterns
            .iter()
            .find(|p| p.lang() == eval.tree.lang())?;
        if pattern.root_kind() == eval.tree.root().kind() {
            let matched = sequence_at(pattern, node, eval)?;
            state.captures = state.captures.merge(&matched.captures)?;
            state.end_byte = state.end_byte.max(matched.end_byte);
        } else {
            state.captures = match_at(pattern, node, &state.captures)?;
        }
    }
    if expr.kind.as_deref().is_some_and(|kind| kind != node.kind())
        || expr
            .regex
            .as_ref()
            .is_some_and(|regex| !regex.is_match(node.text()))
    {
        return None;
    }
    for expression in &expr.all {
        state = evaluate(expression, node, &state, eval)?;
    }
    if let Some(alternatives) = &expr.any {
        state = alternatives
            .iter()
            .find_map(|expression| evaluate(expression, node, &state, eval))?;
    }
    if let Some(negative) = &expr.not
        && (evaluate(negative, node, &state, eval).is_some() || eval.remaining == 0)
    {
        return None;
    }
    if let Some(relation) = &expr.inside {
        state = related(relation, node, &state, eval, true)?;
    }
    if let Some(relation) = &expr.has {
        state = related(relation, node, &state, eval, false)?;
    }
    (eval.remaining > 0).then_some(state)
}

fn sequence_at<'t>(pattern: &Pattern, node: NodeRef<'t>, eval: &mut Eval<'t>) -> Option<Match<'t>> {
    let key = std::ptr::from_ref(pattern) as usize;
    if !eval.sequences.contains_key(&key) {
        if !eval.spend(eval.node_count) {
            return None;
        }
        eval.sequences
            .insert(key, find_all(pattern, eval.tree, VISIT_BUDGET));
    }
    eval.sequences
        .get(&key)?
        .iter()
        .find(|matched| matched.node.id() == node.id())
        .map(|matched| Match {
            node: matched.node,
            end_byte: matched.end_byte,
            captures: matched.captures.clone(),
        })
}

fn related<'t>(
    relation: &Relation,
    node: NodeRef<'t>,
    seed: &State<'t>,
    eval: &mut Eval<'t>,
    ancestors: bool,
) -> Option<State<'t>> {
    let mut pending = if ancestors {
        node.parent().into_iter().collect()
    } else {
        node.children().into_iter().rev().collect::<Vec<_>>()
    };
    for _ in 0..VISIT_BUDGET {
        let related = pending.pop()?;
        if !eval.spend(1) {
            return None;
        }
        if let Some(state) = evaluate(&relation.expression, related, seed, eval) {
            return Some(State {
                captures: state.captures,
                end_byte: seed.end_byte,
            });
        }
        if !relation.neighbor {
            if ancestors {
                pending.extend(related.parent());
            } else {
                pending.extend(related.children().into_iter().rev());
            }
        }
    }
    None
}
