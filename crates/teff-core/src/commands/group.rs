//! A group command: one name over a few children. A bare run opens a menu of them; a child
//! typed after the name is routed to its command before this command is reached.

use futures_util::future::BoxFuture;

use super::primaries;
use super::menu::{close_menu, complain, menu_key, menu_row, open_menu};
use super::registry::{Command, CommandSpec, Registry};
use crate::engine::{CommandCx, Commands};
use crate::protocol::{Menu, MenuAct};

pub struct GroupCommand {
    spec: CommandSpec,
    children: &'static [&'static str],
}

impl GroupCommand {
    // [SOT:cmd:group] `/session`: the five children, a menu when bare.
    pub fn session() -> Self {
        GroupCommand {
            spec: CommandSpec::new(
                "session",
                "Start, resume, compact or end a session",
                "/session [new | resume | compact | handoff | quit]",
            ),
            children: &["new", "resume", "compact", "handoff", "quit"],
        }
    }

    fn open(&self, cx: &CommandCx<'_>) {
        let name = &self.spec.name;
        let registry = cx.get::<Registry>();
        let rows = self
            .children
            .iter()
            .map(|child| {
                let listed = primaries::find(name).and_then(|p| p.child(child));
                let what = listed.map_or_else(String::new, |c| match &registry {
                    Some(r) => r.child_summary(c),
                    None => c.summary.to_string(),
                });
                menu_row(child, vec![format!("/{name} {child}"), what])
            })
            .collect();
        open_menu(
            cx,
            name,
            Menu {
                menu: name.clone(),
                title: "Session".into(),
                columns: vec!["command".into(), "what".into()],
                rows,
                keys: vec![menu_key("enter", "run"), menu_key("esc", "close")],
                selected: self.children.first().map(|c| (*c).to_string()),
                ..Menu::default()
            },
        );
    }
}

impl Command for GroupCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match args.split_whitespace().next() {
                None => self.open(cx),
                Some(word) => complain(
                    cx,
                    &format!("{} has no {word}; children: {}", self.spec.name, self.children.join(", ")),
                ),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let (true, Some(child)) = (act.key == "enter", act.row.as_deref()) else {
                return;
            };
            let Some(registry) = cx.get::<Registry>() else {
                return;
            };
            close_menu(cx, &act.menu);
            let (name, args) = registry.route(&self.spec.name, child);
            registry.run(&name, &args, cx).await;
        })
    }
}
