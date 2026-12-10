//! The widest access each base role allows.

use super::{Access, Base, Network};

/// A list entry that stands for "anything": a tool, pattern, glob or server name.
const ANY: [&str; 2] = ["*", "**"];

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// The ceiling of a base: an agent entry never exceeds it; `tools` names the built-in tools and `*` is any entry.
pub fn ceiling(base: Base) -> Access {
    let writer = || Access {
        tools: list(&["read", "search", "edit", "write"]),
        read: list(&["**"]),
        write: list(&["**"]),
        exec: list(&["*"]),
        network: Network::Hosts(list(&["*"])),
        mcp: list(&["*"]),
    };
    match base {
        Base::Orchestrator => Access { tools: list(&["*"]), ..writer() },
        Base::Implementor | Base::Worker => writer(),
        Base::Explore => Access { tools: list(&["read", "search"]), write: Vec::new(), exec: Vec::new(), ..writer() },
        Base::Reviewer => Access { tools: list(&["read", "search", "shell"]), write: Vec::new(), ..writer() },
        Base::Utility => Access {
            tools: Vec::new(),
            read: Vec::new(),
            write: Vec::new(),
            exec: Vec::new(),
            network: Network::Off,
            mcp: Vec::new(),
        },
    }
}

/// Whether a ceiling list covers `item`: it holds `*` or `**`, or the same entry.
pub(super) fn covers(ceiling: &[String], item: &str) -> bool {
    ceiling.iter().any(|c| ANY.contains(&c.as_str()) || c == item)
}

/// `requested` cut down to `ceiling`; the second value is what was dropped.
pub(super) fn clamp_list(requested: Vec<String>, ceiling: &[String]) -> (Vec<String>, Vec<String>) {
    requested.into_iter().partition(|item| covers(ceiling, item))
}

/// `requested` cut down to `ceiling`; the second value says what changed, if anything.
pub(super) fn clamp_network(requested: Network, ceiling: &Network) -> (Network, Option<String>) {
    match (requested, ceiling) {
        (Network::Off, _) => (Network::Off, None),
        (_, Network::Off) => (Network::Off, Some("network is off for this base".into())),
        (Network::Ask, _) => (Network::Ask, None),
        (Network::Hosts(hosts), Network::Hosts(allowed)) => {
            let (kept, dropped) = clamp_list(hosts, allowed);
            match (kept.is_empty(), dropped.is_empty()) {
                (_, true) => (Network::Hosts(kept), None),
                (true, false) => (Network::Off, Some(format!("hosts {} are above the ceiling", dropped.join(", ")))),
                (false, false) => (Network::Hosts(kept), Some(format!("hosts {} are above the ceiling", dropped.join(", ")))),
            }
        }
        (Network::Hosts(_), Network::Ask) => (Network::Ask, Some("a host list is above the ceiling".into())),
    }
}
