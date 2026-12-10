//! `/resume`: this project's earlier sessions, and the list `teff resume` shares.

use futures_util::future::BoxFuture;
use teff_store::Db;

use super::menu::{close_menu, complain, menu_key, menu_row, open_menu, say, say_sections};
use super::registry::{Command, CommandSpec};
use crate::engine::CommandCx;
use crate::protocol::{Menu, MenuAct, SessionId};

pub const RESUME_MENU: &str = "resume";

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
               (SELECT COALESCE(SUM(u.cost_usd), 0.0) FROM usage_log u WHERE u.session_id = s.id)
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
                    title: one_line(title.filter(|t| !t.trim().is_empty()).or(prompt).as_deref().unwrap_or("")),
                    turns: r.get::<_, i64>(4)? as u32,
                    cost_usd: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// The first line, cut to 50 characters.
fn one_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut out: String = line.chars().take(50).collect();
    if line.chars().count() > 50 {
        out.push('~');
    }
    out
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
    for s in sessions {
        let started = format_time(s.started);
        let (day, time) = started.split_once(' ').unwrap_or((started.as_str(), ""));
        let id: String = s.id.chars().take(8).collect();
        let line = format!("{time}  {id}  {}  {} turns  ${:.2}", s.title, s.turns, s.cost_usd);
        match groups.last_mut() {
            Some((title, lines)) if title == day => lines.push(line),
            _ => groups.push((day.to_string(), vec![line])),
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
                return complain(cx, "no earlier session in this project");
            }
            if arg == "list" {
                say_sections(cx, &session_groups(&sessions)).await;
                say(cx, "/resume <id> reopens one (a prefix of the id is enough)");
                return;
            }
            let rows = sessions
                .iter()
                .map(|s| {
                    menu_row(
                        &s.id,
                        vec![
                            format_time(s.started),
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
                    keys: vec![menu_key("enter", "resume"), menu_key("esc", "close")],
                    footer: None,
                    selected: None,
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
            let Some(id) = act.row.clone() else { return };
            close_menu(cx, &act.menu);
            cx.switch_session(Some(SessionId(id)));
        })
    }
}
