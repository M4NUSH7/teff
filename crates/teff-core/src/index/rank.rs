//! PageRank over caller → callee edges.

use std::collections::HashMap;

const DAMPING: f64 = 0.85;
const ITERATIONS: u32 = 40;
const EXPORTED_WEIGHT: f64 = 3.0;

/// Ranks keyed by symbol id. Iterate in sorted id order; store rounded to 9 dp.
pub(crate) fn rank(ids: &[(String, bool)], edges: &[(String, String)]) -> HashMap<String, f64> {
    if ids.is_empty() {
        return HashMap::new();
    }
    let mut nodes: Vec<(String, bool)> = ids.to_vec();
    nodes.sort_by(|a, b| a.0.cmp(&b.0));

    let n = nodes.len() as f64;
    let mut weight_sum = 0.0;
    let mut restart = HashMap::with_capacity(nodes.len());
    for (id, exported) in &nodes {
        let w = if *exported { EXPORTED_WEIGHT } else { 1.0 };
        restart.insert(id.clone(), w);
        weight_sum += w;
    }
    for v in restart.values_mut() {
        *v /= weight_sum;
    }

    let mut callees: HashMap<String, Vec<String>> = HashMap::new();
    let mut callers: HashMap<String, Vec<String>> = HashMap::new();
    for (from, to) in edges {
        callees.entry(from.clone()).or_default().push(to.clone());
        callers.entry(to.clone()).or_default().push(from.clone());
    }
    for v in callees.values_mut() {
        v.sort();
        v.dedup();
    }
    for v in callers.values_mut() {
        v.sort();
        v.dedup();
    }

    let mut ranks: HashMap<String, f64> =
        nodes.iter().map(|(id, _)| (id.clone(), 1.0 / n)).collect();

    for _ in 0..ITERATIONS {
        let mut dangling = 0.0;
        for (id, _) in &nodes {
            if callees.get(id).is_none_or(|c| c.is_empty()) {
                dangling += ranks.get(id).copied().unwrap_or(0.0);
            }
        }
        let mut next = HashMap::with_capacity(nodes.len());
        for (id, _) in &nodes {
            let teleport = restart.get(id).copied().unwrap_or(0.0);
            let mut inflow = 0.0;
            if let Some(froms) = callers.get(id) {
                for caller in froms {
                    let out = callees.get(caller).map(|c| c.len()).unwrap_or(0);
                    if out > 0 {
                        inflow += ranks.get(caller).copied().unwrap_or(0.0) / out as f64;
                    }
                }
            }
            next.insert(
                id.clone(),
                (1.0 - DAMPING) * teleport + DAMPING * (inflow + dangling * teleport),
            );
        }
        ranks = next;
    }

    for v in ranks.values_mut() {
        *v = (*v * 1_000_000_000.0).round() / 1_000_000_000.0;
    }
    ranks
}
