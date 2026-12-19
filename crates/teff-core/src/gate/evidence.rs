use super::{GateBridge, MemorySource};
use crate::index::{Lang, SymbolId, walker};
use crate::memory::verify::{Verifier, adr_exists};
use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use teff_gate::evidence::{ClaimStatus, FileFacts, MemoryRef, NameStatus, PlanEvidence};
use teff_gate::plan::Plan;
use teff_store::Db;

pub(crate) struct Decisions(pub Arc<Db>);
impl MemorySource for Decisions {
    fn candidates(&self, text: &str, n: usize) -> Vec<MemoryRef> {
        let terms: Vec<_> = text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .take(24)
            .map(|s| format!("\"{s}\""))
            .collect();
        if terms.is_empty() {
            return vec![];
        }
        self.0.read(|c| {
            let mut stmt = c.prepare("SELECT d.id,d.understanding,COALESCE(s.sot_tags,'[]')
                FROM prompts_fts f JOIN prompts d ON d.rowid=f.rowid
                LEFT JOIN turn_summaries s ON s.session_id=d.session_id AND s.turn=d.turn
                WHERE prompts_fts MATCH ?1 AND d.understanding IS NOT NULL ORDER BY rank LIMIT ?2")?;
            Ok(stmt.query_map((terms.join(" OR "), n as i64), |r| {
                let tags: String = r.get(2)?;
                Ok(MemoryRef { id:r.get(0)?, content:r.get(1)?, kind:"decision".into(), tags:serde_json::from_str(&tags).unwrap_or_default() })
            })?.collect::<Result<Vec<_>,_>>()?)
        }).unwrap_or_default()
    }
    fn failures(&self, paths: &[String]) -> Vec<String> {
        self.0.read(|c| {
            let mut stmt = c.prepare("SELECT DISTINCT s.summary FROM turn_summaries s
                JOIN turn_facts f ON f.session_id=s.session_id AND f.turn=s.turn,
                json_each(f.paths) p, json_each(?1) wanted WHERE s.status='FAILURE'
                AND (p.value=wanted.value OR (substr(wanted.value,-1)='/' AND substr(p.value,1,length(wanted.value))=wanted.value))")?;
            Ok(stmt.query_map([serde_json::json!(paths).to_string()], |r| r.get(0))?.collect::<Result<Vec<_>,_>>()?)
        }).unwrap_or_default()
    }
}

// [SOT:mem:verify] The ids a plan cites: `mem:`/`dec:` ids, `turn:session:n`, ADR numbers, commit shas, `sym:` names.
static CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:(mem|dec):([0-9a-f]{8,32})\b|turn:([A-Za-z0-9_-]+:[0-9]+)\b|adr[-: #]?([0-9]{3,4})\b|commit[: ]+([0-9a-f]{7,40})\b|sym(?:bol)?:([A-Za-z_][A-Za-z0-9_:.]*[A-Za-z0-9_]))",
    )
    .expect("claim regex")
});

/// The claims in `text`, as the keys `Verifier::resolves` reads (`adr:0033`, `commit:<sha>`, ...).
fn claim_keys(text: &str, out: &mut Vec<String>) {
    for c in CLAIM.captures_iter(text) {
        let key = if let (Some(kind), Some(id)) = (c.get(1), c.get(2)) {
            // A memory or decision id is hex with a digit in it; `mem:recall` is a SOT key, not an id.
            id.as_str().bytes().any(|b| b.is_ascii_digit()).then(|| format!("{}:{}", kind.as_str().to_lowercase(), id.as_str().to_lowercase()))
        } else if let Some(turn) = c.get(3) {
            Some(format!("turn:{}", turn.as_str()))
        } else if let Some(n) = c.get(4) {
            n.as_str().parse::<u32>().ok().map(|n| format!("adr:{n:04}"))
        } else if let Some(sha) = c.get(5) {
            sha.as_str().bytes().any(|b| b.is_ascii_digit()).then(|| format!("commit:{}", sha.as_str().to_lowercase()))
        } else {
            c.get(6).map(|name| format!("sym:{}", name.as_str()))
        };
        if let Some(key) = key
            && !out.contains(&key)
        {
            out.push(key);
        }
    }
}

impl GateBridge {
    /// Every id the plan's prose cites and whether it resolves; an id that cannot be checked is missing.
    fn claims(&self, plan: &Plan) -> BTreeMap<String, ClaimStatus> {
        let mut texts: Vec<&str> = vec![&plan.understanding];
        for t in &plan.tasks {
            texts.push(&t.title);
            texts.extend(t.steps.iter().chain(&t.requirements).map(String::as_str));
        }
        for d in &plan.decisions {
            texts.extend([d.title.as_str(), d.context.as_str(), d.decision.as_str(), d.consequences.as_str()]);
        }
        let mut keys = Vec::new();
        for text in texts {
            claim_keys(text, &mut keys);
        }
        let verifier = Verifier::new(self.db.clone(), self.root.clone());
        let adr_dir = self.settings.workflow.waves.adr_dir.as_str();
        keys.into_iter()
            .map(|key| {
                let found = match key.split_once(':') {
                    Some(("adr", n)) => adr_exists(&self.root, &[adr_dir], n),
                    Some(("sym", name)) => {
                        verifier.resolves(&key)
                            || self.index.as_ref().is_some_and(|i| i.resolve_name(name).is_ok_and(|s| !s.is_empty()))
                            || self.search_name(name)
                    }
                    _ => verifier.resolves(&key),
                };
                (key, if found { ClaimStatus::Resolved } else { ClaimStatus::Missing })
            })
            .collect()
    }

    pub(crate) fn evidence(&self, request: &str, plan: &Plan) -> PlanEvidence {
        let checks = &self.settings.workflow.checks;
        let mut ev = PlanEvidence {
            request: request.into(),
            plan: plan.clone(),
            checks_configured: checks.typecheck.is_some()
                || checks.test.is_some()
                || checks.lint.is_some(),
            lockfile: lockfiles(&self.root),
            claims: self.claims(plan),
            ..Default::default()
        };
        let memory = self
            .memory
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        for task in &plan.tasks {
            for file in &task.files {
                let abs = self.root.join(file);
                let facts = crate::policy::paths::rel_path(&abs, &self.root).and_then(|rel| {
                    let meta = std::fs::metadata(&abs).ok()?;
                    if !meta.is_file() {
                        return None;
                    }
                    let indexed_path = abs
                        .strip_prefix(&self.root)
                        .unwrap_or(Path::new(&rel))
                        .to_string_lossy()
                        .replace('\\', "/");
                    let symbols = self
                        .index
                        .as_ref()
                        .and_then(|i| i.top_symbols(&indexed_path, 5).ok())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|s| s.signature)
                        .collect();
                    let lines = if secret(&abs) {
                        0
                    } else {
                        std::fs::read_to_string(&abs)
                            .map(|s| s.lines().count() as u32)
                            .unwrap_or(0)
                    };
                    Some(FileFacts {
                        bytes: meta.len(),
                        lines,
                        symbols,
                    })
                });
                ev.files.insert(file.clone(), facts);
            }
            for name in &task.symbols {
                let indexed = self.index.as_ref().is_some_and(|i| {
                    i.symbol(&SymbolId(name.clone())).ok().flatten().is_some()
                        || i.resolve_name(name).is_ok_and(|s| !s.is_empty())
                });
                ev.names.insert(
                    name.clone(),
                    if indexed {
                        NameStatus::Found
                    } else if self.search_name(name) {
                        NameStatus::Unindexed
                    } else {
                        NameStatus::Missing
                    },
                );
            }
            let mut tags = Vec::new();
            if let Some(sot) = &self.sot {
                let vocab = sot.snapshot();
                for path in &task.write_set {
                    tags.extend(vocab.tags_for_path(path));
                    if !secret(Path::new(path)) {
                        tags.extend(sot.file_tags(&self.root.join(path)));
                    }
                }
            }
            tags.sort();
            tags.dedup();
            ev.task_tags.insert(task.id.clone(), tags);
            let mut memories =
                memory.candidates(&format!("{} {}", task.title, task.steps.join(" ")), 3);
            memories.truncate(3);
            ev.memories.insert(task.id.clone(), memories);
            ev.failures
                .insert(task.id.clone(), memory.failures(&task.write_set));
        }
        ev
    }
    fn search_name(&self, name: &str) -> bool {
        let Ok(re) = Regex::new(&format!(r"\b{}\b", regex::escape(name))) else {
            return false;
        };
        walker(&self.root).build().filter_map(Result::ok).any(|e| {
            let path = e.path();
            e.file_type().is_some_and(|t| t.is_file())
                && Lang::from_path(&path.to_string_lossy()).is_none()
                && !secret(path)
                && e.metadata().is_ok_and(|m| m.len() <= 1024 * 1024)
                && std::fs::read_to_string(path).is_ok_and(|s| re.is_match(&s))
        })
    }
}
fn secret(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().contains(".env"))
}

pub(crate) fn lockfiles(root: &Path) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    for file in ["Cargo.lock", "poetry.lock", "uv.lock"] {
        if let Ok(text) = std::fs::read_to_string(root.join(file))
            && let Ok(doc) = toml::from_str::<toml::Table>(&text)
            && let Some(packages) = doc.get("package").and_then(toml::Value::as_array)
        {
            for package in packages {
                if let Some(name) = package.get("name").and_then(toml::Value::as_str) {
                    out.insert(
                        name.into(),
                        package
                            .get("version")
                            .and_then(toml::Value::as_str)
                            .map(str::to_owned),
                    );
                }
            }
        }
    }
    fn npm(value: &serde_json::Value, out: &mut BTreeMap<String, Option<String>>) {
        if let Some(deps) = value
            .get("dependencies")
            .and_then(serde_json::Value::as_object)
        {
            for (name, dep) in deps {
                out.insert(
                    name.clone(),
                    dep.get("version")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                );
                npm(dep, out);
            }
        }
        if let Some(packages) = value.get("packages").and_then(serde_json::Value::as_object) {
            for (path, dep) in packages {
                if let Some((_, name)) = path.rsplit_once("node_modules/") {
                    out.insert(
                        name.into(),
                        dep.get("version")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned),
                    );
                }
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string(root.join("package-lock.json"))
        && let Ok(value) = serde_json::from_str(&text)
    {
        npm(&value, &mut out);
    }
    if let Ok(text) = std::fs::read_to_string(root.join("pnpm-lock.yaml")) {
        for line in text.lines() {
            let key = line
                .trim()
                .trim_end_matches(':')
                .trim_matches(['\'', '"'])
                .trim_start_matches('/');
            let key = key.split('(').next().unwrap_or(key);
            if let Some((name, version)) = key.rsplit_once('@')
                && !name.is_empty()
                && version.starts_with(|c: char| c.is_ascii_digit())
            {
                out.insert(
                    name.into(),
                    Some(version.split('(').next().unwrap_or(version).into()),
                );
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string(root.join("go.sum")) {
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if let (Some(name), Some(version)) = (words.next(), words.next()) {
                out.insert(
                    name.into(),
                    Some(version.trim_end_matches("/go.mod").into()),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::Facts;
    use crate::gate::DecisionSink;
    use teff_gate::ask::Asker;
    use teff_gate::plan::TaskPlan;

    #[test]
    fn all_supported_lockfiles_supply_versions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (name, text) in [
            (
                "Cargo.lock",
                "[[package]]\nname='rust-dep'\nversion='1.2.3'\n",
            ),
            (
                "poetry.lock",
                "[[package]]\nname='poetry-dep'\nversion='2.3.4'\n",
            ),
            ("uv.lock", "[[package]]\nname='uv-dep'\nversion='3.4.5'\n"),
            (
                "package-lock.json",
                r#"{"packages":{"node_modules/@scope/npm-dep":{"version":"4.5.6"}},"dependencies":{"legacy":{"version":"1.0.0"}}}"#,
            ),
            (
                "pnpm-lock.yaml",
                "packages:\n  '@scope/pnpm-dep@5.6.7(peer@1.0.0)':\n    resolution: {}\n",
            ),
            (
                "go.sum",
                "example.com/go-dep v6.7.8 h1:fixture\nexample.com/go-dep v6.7.8/go.mod h1:fixture\n",
            ),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        let versions = lockfiles(root);
        for (name, version) in [
            ("rust-dep", "1.2.3"),
            ("poetry-dep", "2.3.4"),
            ("uv-dep", "3.4.5"),
            ("@scope/npm-dep", "4.5.6"),
            ("@scope/pnpm-dep", "5.6.7"),
            ("legacy", "1.0.0"),
            ("example.com/go-dep", "v6.7.8"),
        ] {
            assert_eq!(versions.get(name), Some(&Some(version.into())), "{name}");
        }
        std::fs::write(root.join("Cargo.lock"), "malformed = [").unwrap();
        assert!(!lockfiles(root).contains_key("rust-dep"));
    }
    #[test]
    fn default_memory_retrieves_decisions_with_tags_and_failures_on_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(&tmp.path().join("test.db")).unwrap());
        db.write(|tx| {
            tx.execute_batch("INSERT INTO sessions(id,role,mode,output_style,created_at,updated_at) VALUES('s','orchestrator','manual','efficient',0,0);
                INSERT INTO prompts(id,session_id,turn,input,understanding,created_at,updated_at) VALUES('d','s',1,'component','preserve component',0,0);
                INSERT INTO turn_summaries(session_id,turn,status,summary,sot_tags,created_at) VALUES('s',1,'FAILURE','component failed','[\"UI\"]',0);
                INSERT INTO turn_facts(id,session_id,turn,seq,kind,paths,created_at) VALUES('f','s',1,1,'tool','[\"src/a.rs\"]',0);")?;Ok(())
        }).unwrap();
        let memory = Decisions(db);
        let candidates = memory.candidates("component", 3);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].tags, ["UI"]);
        assert_eq!(candidates[0].kind, "decision");
        assert_eq!(memory.failures(&["src/".into()]), ["component failed"]);
        assert!(memory.failures(&["other.rs".into()]).is_empty());
    }
    #[test]
    fn file_facts_indexed_names_and_whole_word_unindexed_search_are_gathered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        std::fs::create_dir_all(root.join(".teff")).unwrap();
        std::fs::write(root.join("Source.rs"), "pub fn known() {}\n").unwrap();
        std::fs::write(
            root.join("script.lua"),
            "function lua_function() end\nother_partial_thing\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".teff/sot.toml"),
            "[[keyword]]\nname='UI'\ndescription='components'\npaths=['*.rs']\n",
        )
        .unwrap();
        let p =
            crate::session::prepare_in(teff_store::TeffHome::at(tmp.path().join("home")), &root)
                .unwrap();
        let db = Arc::new(Db::open(&p.paths.memory_db()).unwrap());
        let code = crate::index::open_code(&p.paths).unwrap().db;
        let index = Arc::new(crate::index::CodeIndex::open(code, p.project.root.clone()).unwrap());
        index.rebuild().unwrap();
        let id = index.top_symbols("Source.rs", 1).unwrap()[0].id.0.clone();
        let sink = Arc::new(DecisionSink::new(db.clone()));
        let facts = Arc::new(Facts::new(db.clone()));
        let sot = Arc::new(crate::sot::SotState::load(
            p.project.root.clone(),
            Some(db.clone()),
        ));
        let bridge = GateBridge::new(
            Arc::new(Asker::new(
                Arc::new(crate::tokens::count),
                Some(sink.clone()),
            )),
            db,
            Some(index),
            Some(sot),
            Arc::new(p.settings),
            p.project.root,
            p.folder,
            sink,
            facts,
        );
        let task = TaskPlan {
            id: "T1".into(),
            files: vec!["Source.rs".into(), "script.lua".into(), "new.rs".into()],
            symbols: vec![
                "known".into(),
                "lua_function".into(),
                "partial".into(),
                id.clone(),
            ],
            write_set: vec!["new.rs".into()],
            ..Default::default()
        };
        let ev = bridge.evidence(
            "component",
            &Plan {
                decisions: Vec::new(),
                understanding: "component".into(),
                tasks: vec![task],
            },
        );
        assert_eq!(ev.files["Source.rs"].as_ref().unwrap().lines, 1);
        assert!(!ev.files["Source.rs"].as_ref().unwrap().symbols.is_empty());
        assert!(ev.files["new.rs"].is_none());
        assert_eq!(ev.names["known"], NameStatus::Found);
        assert_eq!(ev.names[&id], NameStatus::Found);
        assert_eq!(ev.names["lua_function"], NameStatus::Unindexed);
        assert_eq!(ev.names["partial"], NameStatus::Missing);
        assert_eq!(ev.task_tags["T1"], ["UI"]);
    }
}
