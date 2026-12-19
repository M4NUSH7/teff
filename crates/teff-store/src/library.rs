//! `library/index.db`: the project registry and trust pins, keyed by the id in each project.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::db::connect;
use crate::error::{Result, StoreError, io};
use crate::home::TeffHome;
use crate::migrations;
use crate::now_ms;
use crate::paths::StorePaths;
use crate::project::{self, ProjectRef};

/// The folders every library project folder holds.
const PROJECT_SUBDIRS: [&str; 2] = ["blobs", "handoffs"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub created_at: i64,
    pub last_opened: i64,
}

impl ProjectRow {
    /// `<name>-<id>`, the folder under `library/`.
    pub fn folder_name(&self) -> String {
        project::folder_name(&self.name, &self.id)
    }
}

pub struct Library {
    dir: PathBuf,
    home: TeffHome,
    conn: Connection,
}

impl Library {
    pub fn open(home: &TeffHome) -> Result<Self> {
        let dir = home.library();
        std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
        let index = dir.join("index.db");
        set_aside_old(&index)?;
        let mut conn = connect(&index)?;
        migrations::library().to_latest(&mut conn)?;
        Ok(Self { dir, home: home.clone(), conn })
    }

    /// [`TeffHome::store_dir`] under this library's home.
    pub fn store_dir(&self, root: &Path) -> PathBuf {
        self.home.store_dir(root)
    }

    /// The folder of a project: `library/<name>-<id>/`.
    pub fn folder(&self, row: &ProjectRow) -> PathBuf {
        self.dir.join(row.folder_name())
    }

    /// Registers the project or updates `last_opened`; returns its state folder, else `library/<name>-<id>/`.
    pub fn touch(&self, p: &ProjectRef) -> Result<PathBuf> {
        let (main, linked) = project::main_checkout(&p.root);
        let id = self.claim(&p.id, &main)?;
        let name = self.register(p, &id, &main, linked)?;
        let is_home = project::is_user_home(&main, self.home.user_home());
        if main.is_dir() && main.parent().is_some() && !is_home {
            project::keep_id(&main, &id)?;
        }
        let state = StorePaths::at(project::state_dir(&main));
        if state.blobs().is_dir() {
            return Ok(state.state().to_path_buf());
        }
        let folder = self.dir.join(project::folder_name(&name, &id));
        create_project_folder(&folder)?;
        Ok(folder)
    }

    /// Registers a folder that gets no store or updates `last_opened`; nothing is written in the folder.
    pub fn touch_without_store(&self, p: &ProjectRef) -> Result<()> {
        let (main, linked) = project::main_checkout(&p.root);
        self.register(p, &p.id, &main, linked)?;
        Ok(())
    }

    /// Writes the row of `id`; returns the name it was given.
    fn register(&self, p: &ProjectRef, id: &str, main: &Path, linked: bool) -> Result<String> {
        let name = if linked { project::project_name(main) } else { p.name.clone() };
        self.conn.execute(
            "INSERT INTO projects (id, name, path, created_at, last_opened) VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, path = excluded.path,
               last_opened = excluded.last_opened",
            params![id, name, path_str(main), now_ms()],
        )?;
        Ok(name)
    }

    // [SOT:store:registry] An id at a new path is a move; while the old path still holds it, the new one is a copy and gets its own.
    pub(crate) fn claim(&self, id: &str, main: &Path) -> Result<String> {
        match self.row(id)? {
            Some(row) if !same_dir(&row.path, main) && project::holds_id(&row.path, id) => {
                project::renew_id(main)
            }
            _ => Ok(id.to_string()),
        }
    }

    fn row(&self, id: &str) -> Result<Option<ProjectRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name, path, created_at, last_opened FROM projects WHERE id = ?1",
                [id],
                project_row,
            )
            .optional()?)
    }

    /// Every project, most recently opened first.
    pub fn list(&self) -> Result<Vec<ProjectRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, path, created_at, last_opened FROM projects
             ORDER BY last_opened DESC, id",
        )?;
        let rows = stmt
            .query_map([], project_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// An exact id first (`proj:` optional), then an exact name. Two projects with that name is an error.
    pub fn get(&self, name_or_id: &str) -> Result<Option<ProjectRow>> {
        let key = project::strip(name_or_id);
        let by_id = self.row(key)?;
        if by_id.is_some() {
            return Ok(by_id);
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, name, path, created_at, last_opened FROM projects WHERE name = ?1 ORDER BY id",
        )?;
        let mut rows: Vec<ProjectRow> = stmt
            .query_map([key], project_row)?
            .collect::<rusqlite::Result<_>>()?;
        match rows.len() {
            0 | 1 => Ok(rows.pop()),
            _ => Err(StoreError::Ambiguous {
                name: key.to_string(),
                ids: rows.into_iter().map(|r| project::shown(&r.id)).collect(),
            }),
        }
    }

    /// Deletes the project folder, then the row and its pins; a folder that stays keeps its row.
    pub fn remove(&self, name_or_id: &str) -> Result<()> {
        let row = self
            .get(name_or_id)?
            .ok_or_else(|| StoreError::NotFound(name_or_id.to_string()))?;
        let folder = self.folder(&row);
        if folder.exists() {
            remove_folder(&folder).map_err(io("remove", &folder))?;
        }
        self.conn
            .execute("DELETE FROM projects WHERE id = ?1", [&row.id])?;
        Ok(())
    }

    /// Records the approved hash of a project file, replacing an earlier one.
    pub fn pin(&self, project_id: &str, file: &str, sha256: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO trust_pins (project_id, file, sha256, approved_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(project_id, file) DO UPDATE SET sha256 = excluded.sha256,
               approved_at = excluded.approved_at",
            params![project_id, file, sha256, now_ms()],
        )?;
        Ok(())
    }

    pub fn pinned(&self, project_id: &str, file: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT sha256 FROM trust_pins WHERE project_id = ?1 AND file = ?2",
                [project_id, file],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Stored mode and yolo confirmation time, if any.
    pub fn mode(&self, project_id: &str) -> Result<Option<(String, Option<i64>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT mode, yolo_confirmed_at FROM project_modes WHERE project_id = ?1",
                [project_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Writes `mode`. When `yolo_confirmed` is true, records the time if none is stored yet.
    pub fn set_mode(&self, project_id: &str, mode: &str, yolo_confirmed: bool) -> Result<()> {
        let now = now_ms();
        let confirmed_at: Option<i64> = yolo_confirmed.then_some(now);
        self.conn.execute(
            "INSERT INTO project_modes (project_id, mode, yolo_confirmed_at, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(project_id) DO UPDATE SET
               mode = excluded.mode,
               yolo_confirmed_at = CASE
                 WHEN ?5 THEN COALESCE(project_modes.yolo_confirmed_at, excluded.yolo_confirmed_at)
                 ELSE project_modes.yolo_confirmed_at
               END,
               updated_at = excluded.updated_at",
            params![project_id, mode, confirmed_at, now, yolo_confirmed],
        )?;
        Ok(())
    }

    /// A per-project setting (`output_style`), if one was stored.
    pub fn setting(&self, project_id: &str, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM project_settings WHERE project_id = ?1 AND key = ?2",
                [project_id, key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&self, project_id: &str, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO project_settings (project_id, key, value, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(project_id, key) DO UPDATE SET value = excluded.value,
               updated_at = excluded.updated_at",
            params![project_id, key, value, now_ms()],
        )?;
        Ok(())
    }

    pub fn rules(&self, project_id: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT rule FROM permission_rules WHERE project_id = ?1 ORDER BY created_at, rule",
        )?;
        let rows = stmt
            .query_map([project_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn add_rule(&self, project_id: &str, rule: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO permission_rules (project_id, rule, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id, rule) DO NOTHING",
            params![project_id, rule, now_ms()],
        )?;
        Ok(())
    }

    /// Deletes one stored rule; `true` when a row was removed.
    pub fn remove_rule(&self, project_id: &str, rule: &str) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM permission_rules WHERE project_id = ?1 AND rule = ?2",
            params![project_id, rule],
        )?;
        Ok(n > 0)
    }
}

fn project_row(r: &Row<'_>) -> rusqlite::Result<ProjectRow> {
    Ok(ProjectRow {
        id: r.get(0)?,
        name: r.get(1)?,
        path: PathBuf::from(r.get::<_, String>(2)?),
        created_at: r.get(3)?,
        last_opened: r.get(4)?,
    })
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Renames a registry of another schema version to `index.db.old-<unix seconds>`; no row is carried over.
fn set_aside_old(index: &Path) -> Result<()> {
    if !index.exists() || !is_old(index)? {
        return Ok(());
    }
    let mut name = index.as_os_str().to_owned();
    name.push(format!(".old-{}", now_ms() / 1000));
    match std::fs::rename(index, PathBuf::from(name)) {
        Ok(()) => eprintln!("the project registry was started again"),
        // Another process set it aside first.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io("set aside", index)(e)),
    }
    Ok(())
}

/// Holds tables at a version other than the current one; the connection is closed on return.
fn is_old(index: &Path) -> Result<bool> {
    let conn = Connection::open(index)?;
    let tables: i64 = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
    if tables == 0 {
        return Ok(false);
    }
    let mut fresh = Connection::open_in_memory()?;
    migrations::library().to_latest(&mut fresh)?;
    let old: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let current: i64 = fresh.pragma_query_value(None, "user_version", |r| r.get(0))?;
    Ok(old != current)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((project::canonical(a), project::canonical(b)), (Ok(a), Ok(b)) if a == b)
}

/// Deletes the folder; one already gone counts as removed.
fn remove_folder(folder: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn create_project_folder(folder: &Path) -> Result<()> {
    for sub in PROJECT_SUBDIRS {
        let dir = folder.join(sub);
        std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
    }
    Ok(())
}
