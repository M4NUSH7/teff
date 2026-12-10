//! Per-agent tool, path, shell and network access.

use globset::GlobBuilder;
use serde::{Deserialize, Serialize};

use super::{AgentDef, EffectiveAgent};
use crate::policy;

/// Network access: none, ask each time, or a host allowlist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "NetworkRepr", into = "NetworkRepr")]
pub enum Network {
    #[default]
    Off,
    Ask,
    Hosts(Vec<String>),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum NetworkRepr {
    Word(String),
    Hosts(Vec<String>),
}

impl TryFrom<NetworkRepr> for Network {
    type Error = String;
    fn try_from(r: NetworkRepr) -> Result<Self, String> {
        match r {
            NetworkRepr::Word(w) if w == "off" => Ok(Network::Off),
            NetworkRepr::Word(w) if w == "ask" => Ok(Network::Ask),
            NetworkRepr::Word(w) => Err(format!("network must be \"off\", \"ask\" or a list of hosts, got \"{w}\"")),
            NetworkRepr::Hosts(h) => Ok(Network::Hosts(h)),
        }
    }
}

impl From<Network> for NetworkRepr {
    fn from(n: Network) -> Self {
        match n {
            Network::Off => NetworkRepr::Word("off".into()),
            Network::Ask => NetworkRepr::Word("ask".into()),
            Network::Hosts(h) => NetworkRepr::Hosts(h),
        }
    }
}

// [SOT:agents:access] Tools, read and write globs, exec patterns, network and MCP servers of one agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub tools: Vec<String>,
    pub read: Vec<String>,
    pub write: Vec<String>,
    pub exec: Vec<String>,
    pub network: Network,
    pub mcp: Vec<String>,
}

/// A list entry that stands for "anything": a tool, pattern, glob or host.
const ANY: [&str; 2] = ["*", "**"];

/// The tools `tools` narrows; every other tool (spawn, plan, message, code) is not an access matter.
const NARROWED: [&str; 5] = ["read", "search", "edit", "write", "shell"];

fn open(list: &[String]) -> bool {
    list.iter().any(|g| ANY.contains(&g.as_str()))
}

fn norm(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_string()
}

/// A project-relative path against one glob: `*` and `?` stay inside a segment, `**` crosses them.
fn path_hit(glob: &str, rel: &str) -> bool {
    let mut g = norm(glob);
    if g.ends_with('/') {
        g.push_str("**");
    }
    GlobBuilder::new(&g)
        .literal_separator(true)
        .case_insensitive(cfg!(windows))
        .build()
        .is_ok_and(|g| g.compile_matcher().is_match(norm(rel)))
}

/// The folder a glob starts under (with a trailing `/`), or the file itself when it has no wildcard.
fn base_of(glob: &str) -> String {
    let g = norm(glob);
    let parts: Vec<&str> = g.split('/').collect();
    let wild = |p: &str| p.contains(['*', '?', '[', '{']);
    match parts.iter().position(|p| wild(p)) {
        None => g,
        Some(0) => String::new(),
        Some(i) => format!("{}/", parts[..i].join("/")),
    }
}

impl Access {
    /// `read` holds `*` or `**`: every path, inside the project or not.
    pub fn read_open(&self) -> bool {
        open(&self.read)
    }

    /// `write` holds `*` or `**`: every path the other guards let through.
    pub fn write_open(&self) -> bool {
        open(&self.write)
    }

    /// The project-relative path matches a `read` glob.
    pub fn allows_read(&self, rel: &str) -> bool {
        self.read_open() || self.read.iter().any(|g| path_hit(g, rel))
    }

    /// The project-relative path matches a `write` glob.
    pub fn allows_write(&self, rel: &str) -> bool {
        self.write_open() || self.write.iter().any(|g| path_hit(g, rel))
    }

    /// The command matches an `exec` pattern: every segment of it matches one.
    pub fn allows_exec(&self, command: &str) -> bool {
        if open(&self.exec) {
            return true;
        }
        if self.exec.is_empty() {
            return false;
        }
        match policy::parse(command, policy::ShellKind::native()) {
            Ok(segments) if !segments.is_empty() => segments
                .iter()
                .all(|s| self.exec.iter().any(|p| policy::rules_glob(p, &s.raw))),
            _ => false,
        }
    }

    /// The host is reachable under `network`; `ask` never is (the caller asks).
    pub fn allows_host(&self, host: &str) -> bool {
        match &self.network {
            Network::Off | Network::Ask => false,
            Network::Hosts(list) => {
                let host = host.to_ascii_lowercase();
                open(list) || list.iter().any(|p| policy::rules_glob(&p.to_ascii_lowercase(), &host))
            }
        }
    }

    /// Whether `tools` keeps the tool; a tool outside the five built-ins is not narrowed.
    pub fn keeps_tool(&self, name: &str) -> bool {
        !NARROWED.contains(&name) || open(&self.tools) || self.tools.iter().any(|t| t == name)
    }

    /// Some `read` glob could match a file beneath the folder (`""` or `.` is the project root).
    pub fn reads_beneath(&self, folder: &str) -> bool {
        let n = norm(folder);
        let n = if n.is_empty() || n == "." { String::new() } else { format!("{}/", n.trim_end_matches('/')) };
        self.read_open()
            || self.read.iter().any(|g| {
                let b = base_of(g);
                b.starts_with(&n) || (n.starts_with(&b) && (b.is_empty() || b.ends_with('/')) && g.contains("**"))
            })
    }

    /// A brief's write set cut down to `write`: an entry outside every glob is dropped and a
    /// folder above a glob becomes the glob's folder. The guard still checks the globs per call.
    pub fn narrow_write_set(&self, entries: &[String]) -> Vec<String> {
        if self.write_open() {
            return entries.to_vec();
        }
        let mut out: Vec<String> = Vec::new();
        for entry in entries {
            let n = norm(entry);
            let kept: Vec<String> = if n.ends_with('/') {
                // A pattern glob (`src/**/*.rs`) allows files inside the folder though `<folder>/_` misses it.
                let inside = self.allows_write(&format!("{n}_")) || self.write.iter().any(|g| {
                    let b = base_of(g);
                    (b.is_empty() || b.ends_with('/')) && n.starts_with(&b) && (b == n || g.contains("**"))
                });
                let below = self.write.iter().map(|g| base_of(g)).filter(|b| b.starts_with(&n) && *b != n);
                if inside { vec![entry.clone()] } else { below.collect() }
            } else if self.allows_write(&n) {
                vec![entry.clone()]
            } else {
                Vec::new()
            };
            for k in kept {
                if !out.contains(&k) {
                    out.push(k);
                }
            }
        }
        out
    }

    /// The host of a URL, lower case, without user, port or path.
    pub fn host_of(url: &str) -> Option<String> {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = match host.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or(""),
            None => host.split(':').next().unwrap_or(""),
        };
        (!host.is_empty()).then(|| host.to_ascii_lowercase())
    }

    /// The access to enforce for an agent whose table sets `tools`, `read`, `write`, `exec` or
    /// `network`; `None` when none is set, so an entry that only names models or a prompt changes nothing.
    /// A key the table leaves out stays as open as today: the session agent's shell is unrestricted.
    pub fn enforced(entry: &EffectiveAgent, def: Option<&AgentDef>, depth: u8) -> Option<Access> {
        let d = def?;
        if d.tools.is_none() && d.read.is_none() && d.write.is_none() && d.exec.is_none() && d.network.is_none() {
            return None;
        }
        let a = &entry.access;
        let any = || vec!["*".to_string()];
        let all = || vec!["**".to_string()];
        Some(Access {
            tools: if d.tools.is_some() { a.tools.clone() } else { any() },
            read: if d.read.is_some() { a.read.clone() } else { all() },
            write: if d.write.is_some() { a.write.clone() } else { all() },
            exec: match (&d.exec, depth) {
                (Some(_), _) | (None, 1..) => a.exec.clone(),
                (None, 0) => any(),
            },
            network: if d.network.is_some() { a.network.clone() } else { Network::Hosts(any()) },
            mcp: a.mcp.clone(),
        })
    }
}
