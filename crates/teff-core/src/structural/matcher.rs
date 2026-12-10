use super::{Budget, Capture, Captures, Match, NodeRef, Pattern, Tree, VISIT_BUDGET, ignored};
use std::collections::HashMap;
use std::rc::Rc;

type Kids<'t> = HashMap<usize, Rc<[NodeRef<'t>]>>;

#[derive(Clone)]
enum Task<'t> {
    Node(usize, NodeRef<'t>),
    List {
        pattern: usize,
        targets: Rc<[NodeRef<'t>]>,
        pi: usize,
        ti: usize,
        prefix: bool,
    },
    Sequence {
        pattern: usize,
        targets: Rc<[NodeRef<'t>]>,
        pi: usize,
        ti: usize,
        length: usize,
        prefix: bool,
    },
}

#[derive(Clone)]
struct State<'t> {
    tasks: Vec<Task<'t>>,
    caps: Captures<'t>,
    end: usize,
}

// [SOT:structural:match] Match with seeded bindings and bounded, shortest-first sibling backtracking.
pub fn match_at<'t>(p: &Pattern, node: NodeRef<'t>, env: &Captures<'t>) -> Option<Captures<'t>> {
    matching(p, node, env, &mut Budget::new(), &mut Kids::new()).map(|(caps, _)| caps)
}

pub fn find_all<'t>(p: &Pattern, tree: &'t Tree, limit: usize) -> Vec<Match<'t>> {
    if p.lang() != tree.lang() {
        return Vec::new();
    }
    let limit = if limit == 0 { 1000 } else { limit };
    let mut matches = Vec::new();
    let mut budget = Budget::new();
    let mut kids = Kids::new();
    let mut cursor = tree.tree.walk();
    let env = Captures::default();
    for _ in 0..VISIT_BUDGET {
        if !budget.spend(1) {
            break;
        }
        let node = tree.root().with_node(cursor.node());
        if (p.run || p.wildcard() && node.is_named() || node.kind() == p.root_kind())
            && let Some((captures, end_byte)) = matching(p, node, &env, &mut budget, &mut kids)
        {
            matches.push(Match {
                node,
                end_byte,
                captures,
            });
            if matches.len() >= limit {
                break;
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        let mut advanced = false;
        for _ in 0..VISIT_BUDGET {
            if !budget.spend(1) {
                break;
            }
            if cursor.goto_next_sibling() {
                advanced = true;
                break;
            }
            if !cursor.goto_parent() {
                break;
            }
        }
        if !advanced {
            break;
        }
    }
    matches
}

// Each parent's filtered children are built once per run and shared by node id.
fn children<'t>(
    node: NodeRef<'t>,
    budget: &mut Budget,
    kids: &mut Kids<'t>,
) -> Option<Rc<[NodeRef<'t>]>> {
    if !budget.spend(node.node.child_count() as usize + 1) {
        return None;
    }
    Some(
        kids.entry(node.id())
            .or_insert_with(|| {
                let mut cursor = node.node.walk();
                node.node
                    .children(&mut cursor)
                    .filter(|child| !ignored(*child))
                    .map(|child| node.with_node(child))
                    .collect::<Vec<_>>()
                    .into()
            })
            .clone(),
    )
}

fn matching<'t>(
    p: &Pattern,
    node: NodeRef<'t>,
    env: &Captures<'t>,
    budget: &mut Budget,
    kids: &mut Kids<'t>,
) -> Option<(Captures<'t>, usize)> {
    if p.lang() != node.lang || !node.valid() || ignored(node.node) {
        return None;
    }
    let task = if p.run {
        if !node.is_named() {
            return None;
        }
        let parent = node.parent()?;
        if !matches!(
            parent.kind(),
            "block" | "statement_block" | "statement_list" | "program" | "source_file" | "module"
        ) {
            return None;
        }
        let targets = children(parent, budget, kids)?;
        let start = targets.iter().position(|child| child.id() == node.id())?;
        Task::List {
            pattern: 0,
            targets,
            pi: 0,
            ti: start,
            prefix: true,
        }
    } else {
        Task::Node(0, node)
    };
    let mut state = State {
        tasks: vec![task],
        caps: env.clone(),
        end: node.byte_range().end,
    };
    let mut choices = Vec::new();
    for _ in 0..VISIT_BUDGET {
        if !budget.spend(1) {
            return None;
        }
        let Some(task) = state.tasks.pop() else {
            return Some((state.caps, state.end));
        };
        let success = match task {
            Task::Node(index, target) => {
                let pattern = &p.nodes[index];
                if !target.valid() {
                    false
                } else if let Some(meta) = &pattern.meta {
                    target.is_named()
                        && if meta.multi {
                            state
                                .caps
                                .bind_multi(&meta.name, vec![Capture { node: target }])
                        } else {
                            state.caps.bind_single(&meta.name, target)
                        }
                } else if pattern.kind != target.kind() {
                    false
                } else if pattern.children.is_empty() {
                    if target.node.child_count() == 0 {
                        pattern.text == target.text()
                    } else {
                        children(target, budget, kids)?.is_empty()
                    }
                } else {
                    state.tasks.push(Task::List {
                        pattern: index,
                        targets: children(target, budget, kids)?,
                        pi: 0,
                        ti: 0,
                        prefix: false,
                    });
                    true
                }
            }
            Task::List {
                pattern,
                targets,
                pi,
                ti,
                prefix,
            } => {
                let list = &p.nodes[pattern].children;
                if pi == list.len() {
                    prefix || ti == targets.len()
                } else if p.nodes[list[pi]]
                    .meta
                    .as_ref()
                    .is_some_and(|meta| meta.multi)
                {
                    state.tasks.push(Task::Sequence {
                        pattern,
                        targets,
                        pi,
                        ti,
                        length: 0,
                        prefix,
                    });
                    true
                } else if let Some(target) = targets.get(ti).copied() {
                    if prefix {
                        state.end = target.byte_range().end;
                    }
                    state.tasks.push(Task::List {
                        pattern,
                        targets,
                        pi: pi + 1,
                        ti: ti + 1,
                        prefix,
                    });
                    state.tasks.push(Task::Node(list[pi], target));
                    true
                } else {
                    false
                }
            }
            Task::Sequence {
                pattern,
                targets,
                pi,
                ti,
                length,
                prefix,
            } => {
                let meta = p.nodes[p.nodes[pattern].children[pi]]
                    .meta
                    .as_ref()
                    .expect("sequence task");
                if targets
                    .get(ti + length)
                    .is_some_and(|next| next.is_named() && next.valid())
                {
                    if !budget.spend(state.tasks.len() + state.caps.weight() + 1) {
                        return None;
                    }
                    let mut alternative = state.clone();
                    alternative.tasks.push(Task::Sequence {
                        pattern,
                        targets: targets.clone(),
                        pi,
                        ti,
                        length: length + 1,
                        prefix,
                    });
                    choices.push(alternative);
                }
                if !budget.spend(length + 1) {
                    return None;
                }
                let captures = if meta.name == "_" {
                    Vec::new()
                } else {
                    targets[ti..ti + length]
                        .iter()
                        .map(|node| Capture { node: *node })
                        .collect()
                };
                if state.caps.bind_multi(&meta.name, captures) {
                    if prefix && length > 0 {
                        state.end = targets[ti + length - 1].byte_range().end;
                    }
                    state.tasks.push(Task::List {
                        pattern,
                        targets,
                        pi: pi + 1,
                        ti: ti + length,
                        prefix,
                    });
                    true
                } else {
                    false
                }
            }
        };
        if !success {
            state = choices.pop()?;
        }
    }
    None
}
