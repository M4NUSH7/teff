//! `/resume`: this project's earlier sessions, and the list `teff resume` shares.

use futures_util::future::BoxFuture;
use teff_store::Db;

use super::menu::{close_menu, complain, menu_key, menu_key_prompt, menu_row, open_menu, say, say_sections};
use super::registry::{Command, CommandSpec};
use crate::engine::CommandCx;
use crate::protocol::{Event, Menu, MenuAct, MenuPrompt, MenuRow, SessionId};

pub const RESUME_MENU: &str = "resume";
pub const RENAME_MENU: &str = "rename";
/// The longest name of a session, in characters.
const NAME_LIMIT: usize = 60;

/// One earlier session of a project.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    /// Unix milliseconds.
    pub started: i64,
    /// The title, else the first line of the first prompt.
    pub title: String,
    pub turns: u32,
    pub cost_usd: f64,
    pub messages: u32,
    pub branch: Option<String>,
}

/// Top-level sessions that hold at least one message, newest first. `except` leaves out the
/// session in use.
pub fn recent_sessions(
    db: &Db,
    limit: usize,
    except: Option<&str>,
) -> teff_store::Result<Vec<SessionSummary>> {
    db.flush()?;
    db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT s.id, s.created_at, s.title,
               (SELECT m.content FROM messages m WHERE m.session_id = s.id AND m.role = 'user'
                  AND m.content IS NOT NULL ORDER BY m.turn, m.seq LIMIT 1),
               (SELECT COUNT(DISTINCT m.turn) FROM messages m
                  WHERE m.session_id = s.id AND m.role = 'user'),
               (SELECT COALESCE(SUM(u.cost_usd), 0.0) FROM usage_log u WHERE u.session_id = s.id),
               (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id),
               (SELECT ts.branch FROM turn_state ts
                  WHERE ts.session_id = s.id AND ts.branch IS NOT NULL AND ts.branch <> ''
                  ORDER BY ts.turn DESC LIMIT 1)
             FROM sessions s
             WHERE s.parent_id IS NULL AND (?1 IS NULL OR s.id != ?1)
               AND EXISTS (SELECT 1 FROM messages m WHERE m.session_id = s.id)
             ORDER BY s.created_at DESC, s.id DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map((except, limit as i64), |r| {
                let title: Option<String> = r.get(2)?;
                let prompt: Option<String> = r.get(3)?;
                Ok(SessionSummary {
                    id: r.get(0)?,
                    started: r.get(1)?,
                    title: match title.filter(|t| !t.trim().is_empty()) {
                        Some(name) => one_line(&name, NAME_LIMIT),
                        None => one_line(prompt.as_deref().unwrap_or(""), 50),
                    },
                    turns: r.get::<_, i64>(4)? as u32,
                    cost_usd: r.get(5)?,
                    messages: r.get::<_, i64>(6)? as u32,
                    branch: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// The first line, cut to `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('~');
    }
    out
}

/// A name as it is stored: line breaks become spaces, spaces at the ends go, at most 60 characters.
pub fn clean_name(text: &str) -> String {
    let joined = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    joined.chars().take(NAME_LIMIT).collect::<String>().trim_end().to_string()
}

// [SOT:session:rename] The name of a session is `sessions.title`; an empty name removes it.
pub fn set_title(db: &Db, session: &str, name: &str) -> teff_store::Result<()> {
    let (id, title) = (session.to_string(), (!name.is_empty()).then(|| name.to_string()));
    db.write(move |tx| {
        tx.execute("UPDATE sessions SET title = ?1 WHERE id = ?2", (title, id))?;
        Ok(())
    })
}

/// `YYYY-MM-DD HH:MM` in UTC.
pub fn format_time(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

/// A session id typed in full, or as a prefix that names one session.
pub fn resolve_session(db: &Db, text: &str) -> Result<String, String> {
    let text = text.trim();
    let matches: Vec<String> = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT id FROM sessions WHERE parent_id IS NULL AND id LIKE ?1 ESCAPE '\\' LIMIT 3",
            )?;
            let pattern = format!("{}%", text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            let ids = stmt
                .query_map([pattern], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(ids)
        })
        .map_err(|e| e.to_string())?;
    match matches.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!("no session `{text}`")),
        _ => Err(format!("`{text}` names more than one session")),
    }
}

/// `/resume list`: the earlier sessions as text, one section per day they started.
pub fn session_groups(sessions: &[SessionSummary]) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    let now = crate::when::now_ms();
    for s in sessions {
        let offset = crate::when::offset_at(s.started);
        let day = match crate::when::day(s.started, now, offset).as_str() {
            "today" => "today".to_string(),
            "yesterday" => "yesterday".to_string(),
            _ => "earlier".to_string(),
        };
        let time = crate::when::clock(s.started, offset);
        let id = crate::hexid::short(&s.id);
        let count = if s.messages == 1 { "1 message".to_string() } else { format!("{} messages", s.messages) };
        let mut line = format!("{time}  {id}  {}  {count}  ${:.2}", s.title, s.cost_usd);
        if let Some(branch) = s.branch.as_deref().filter(|b| !b.is_empty()) {
            line.push_str(&format!("  {branch}"));
        }
        match groups.last_mut() {
            Some((title, lines)) if *title == day => lines.push(line),
            _ => groups.push((day, vec![line])),
        }
    }
    groups
}

pub struct ResumeCommand {
    spec: CommandSpec,
}

impl Default for ResumeCommand {
    fn default() -> Self {
        ResumeCommand {
            spec: CommandSpec::new("resume", "Reopen an earlier session", "/resume [session id | list]"),
        }
    }
}

impl Command for ResumeCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let arg = args.trim();
            let db = cx.db().clone();
            if !arg.is_empty() && arg != "list" {
                let text = arg.to_string();
                let found = tokio::task::spawn_blocking(move || resolve_session(&db, &text)).await;
                match found {
                    Ok(Ok(id)) => cx.switch_session(Some(SessionId(id))),
                    Ok(Err(e)) => complain(cx, &e),
                    Err(e) => complain(cx, &format!("the lookup failed: {e}")),
                }
                return;
            }
            let current = cx.session().0.clone();
            let listed = tokio::task::spawn_blocking(move || recent_sessions(&db, 20, Some(&current))).await;
            let sessions = match listed {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => return complain(cx, &format!("cannot list the sessions: {e}")),
                Err(e) => return complain(cx, &format!("the lookup failed: {e}")),
            };
            if sessions.is_empty() {
                return complain(cx, "No earlier session in this project.");
            }
            if arg == "list" {
                let groups = session_groups(&sessions);
                let hint = "/resume <id> reopens one (a prefix of the id is enough)";
                if groups.len() == 1 && sessions.len() == 2 {
                    say_sections(cx, &groups).await;
                    say(cx, hint);
                } else {
                    let mut text = String::new();
                    for (title, rows) in &groups {
                        text.push_str(title);
                        for row in rows {
                            text.push('\n');
                            text.push_str(row);
                        }
                        text.push('\n');
                    }
                    text.push_str(hint);
                    say(cx, &text);
                }
                return;
            }
            let rows = sessions
                .iter()
                .map(|s| {
                    menu_row(
                        &s.id,
                        vec![
                            crate::when::local_now(s.started),
                            s.title.clone(),
                            s.turns.to_string(),
                            format!("${:.2}", s.cost_usd),
                        ],
                    )
                })
                .collect();
            open_menu(
                cx,
                "resume",
                Menu {
                    menu: RESUME_MENU.into(),
                    title: "Resume a session".into(),
                    columns: vec!["started".into(), "session".into(), "turns".into(), "cost".into()],
                    rows,
                    keys: vec![
                        menu_key("enter", "resume"),
                        menu_key_prompt("ctrl+r", "rename", MenuPrompt { label: "Name".into(), initial: String::new(), secret: false, choices: Vec::new() }),
                        menu_key("esc", "close"),
                    ],
                    footer: None,
                    selected: None,
                    ..Menu::default()
                },
            );
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(id) = act.row.clone() else { return };
            match act.key.as_str() {
                "enter" => {
                    close_menu(cx, &act.menu);
                    cx.switch_session(Some(SessionId(id)));
                }
                "ctrl+r" => {
                    let name = clean_name(act.input.as_deref().unwrap_or(""));
                    let db = cx.db().clone();
                    let saved = tokio::task::spawn_blocking(move || set_title(&db, &id, &name)).await;
                    match saved {
                        Ok(Ok(())) => self.run("", cx).await,
                        Ok(Err(e)) => complain(cx, &crate::trouble::build("The name was not saved", &e.to_string(), "ctrl+r on the session to try again")),
                        Err(e) => complain(cx, &crate::trouble::build("The name was not saved", &e.to_string(), "ctrl+r on the session to try again")),
                    }
                }
                _ => {}
            }
        })
    }
}

/// `/rename`: the name of this session; bare, a menu with one row.
// [SOT:cmd:rename-editor] /rename opens a one-line editor on the current name; one enter saves
pub struct RenameCommand {
    spec: CommandSpec,
}

impl Default for RenameCommand {
    fn default() -> Self {
        let mut spec = CommandSpec::new("rename", "Give this session a name", "/rename [name]");
        spec.aliases = vec!["name".into(), "title".into()];
        RenameCommand { spec }
    }
}

impl RenameCommand {
    /// Writes the name and sends it; the empty name removes it.
    async fn apply(cx: &mut CommandCx<'_>, text: &str) {
        let name = clean_name(text);
        let (db, id, shown) = (cx.db().clone(), cx.session().0.clone(), name.clone());
        let saved = tokio::task::spawn_blocking(move || set_title(&db, &id, &name)).await;
        match saved {
            Ok(Ok(())) => {
                let _ = cx.events().send(Event::StatusNote { key: "session.name".into(), text: shown }).await;
            }
            Ok(Err(e)) => complain(cx, &crate::trouble::build("The name was not saved", &e.to_string(), "/rename to try again")),
            Err(e) => complain(cx, &crate::trouble::build("The name was not saved", &e.to_string(), "/rename to try again")),
        }
    }
}

impl Command for RenameCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if !args.trim().is_empty() {
                return Self::apply(cx, args).await;
            }
            let (db, id) = (cx.db().clone(), cx.session().0.clone());
            let read = tokio::task::spawn_blocking(move || {
                db.read(|c| teff_store::rows::session(c, &id)).ok().flatten().and_then(|row| row.title).unwrap_or_default()
            })
            .await;
            let current = read.unwrap_or_default();
            let prompt = MenuPrompt { label: "enter saves, esc leaves".into(), initial: current.clone(), secret: false, choices: Vec::new() };
            let row = MenuRow { key: "name".into(), cells: vec!["Name".into(), current], prompt: Some(prompt), ..MenuRow::default() };
            open_menu(
                cx,
                "rename",
                Menu {
                    menu: RENAME_MENU.into(),
                    title: "Name this session".into(),
                    columns: vec!["setting".into(), "value".into()],
                    rows: vec![row],
                    keys: vec![menu_key("enter", "save"), menu_key("esc", "close")],
                    footer: Some("an empty name removes it".into()),
                    selected: Some("name".into()),
                    ..Menu::default()
                },
            );
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.key != "enter" {
                return;
            }
            let Some(text) = act.input.clone() else { return };
            close_menu(cx, &act.menu);
            Self::apply(cx, &text).await;
        })
    }
}
