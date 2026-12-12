use crate::loop_common;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use teff_core::agent::AgentSpec;
use teff_core::context::{Context, Prefix};
use teff_core::engine::{EngineError, Pipeline, Turn, TurnIo};
use teff_core::facts::codec;
use teff_core::hooks::{HookEvent, HookKind, HookReply};
use teff_core::models::{Models, PickError, Picked, RoleModels};
use teff_core::protocol::{ContextCategory, Event, FrontEnd, ImageInput, Op, Role};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, text_reply, tool_reply};
use teff_core::tool::AgentInfo;
use teff_provider::fallback::ModelKey;
use teff_provider::{Image, ImageType, Message, Part, ProviderError, Usage};

fn input() -> ImageInput {
    ImageInput {
        mime: "image/png".into(),
        data: STANDARD.encode(include_bytes!("../fixtures/images/red.png")),
        width: 4,
        height: 4,
        name: Some("clipboard".into()),
    }
}

struct ImageModels {
    inner: StaticModels,
    accepts: AtomicBool,
}
impl Models for ImageModels {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        let mut picked = self.inner.pick(role)?;
        picked.entry.caps.image_input = self.accepts.load(Ordering::SeqCst);
        if !picked.entry.caps.image_input {
            picked.key.model = "scripted-text-only".into();
            picked.entry.id = picked.key.model.clone();
        }
        Ok(picked)
    }
    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }
    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }
}

fn session(env: &Env, script: ScriptedProvider, accepts: bool) -> (FrontEnd, SessionHandle) {
    let models = Arc::new(ImageModels {
        inner: StaticModels::new(Arc::new(script.clone())),
        accepts: AtomicBool::new(accepts),
    });
    engine_with(&env.root, script, Approvals::DenyAll, move |b| {
        b.models(models);
    })
}

async fn send_image(front: &mut FrontEnd, image: ImageInput) -> Vec<Event> {
    front
        .ops
        .send(Op::UserPrompt {
            text: "describe".into(),
            images: vec![image],
        })
        .await
        .unwrap();
    until(front, |e| matches!(e, Event::TurnEnded { .. })).await
}

fn images(messages: &[Message]) -> Vec<Image> {
    messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| match p {
            Part::Image(i) => Some(i.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn image_history_blobs_resume_and_missing_placeholder() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("c1", "echo", json!({"text":"x"}))]),
        text_reply("red square"),
        text_reply("still red"),
    ]);
    let observed = Arc::new(Mutex::new(Vec::new()));
    let hook_seen = observed.clone();
    let models = Arc::new(ImageModels {
        inner: StaticModels::new(Arc::new(script.clone())),
        accepts: AtomicBool::new(true),
    });
    let (mut front, handle) =
        engine_with(&env.root, script.clone(), Approvals::DenyAll, move |b| {
            b.models(models);
            b.hook(FnHook::new(
                "prompt-text",
                &[HookKind::UserPrompt],
                move |e| {
                    if let HookEvent::UserPrompt { prompt, .. } = e {
                        hook_seen.lock().unwrap().push(prompt.clone());
                    }
                    HookReply::default()
                },
            ));
        });
    let (id, _) = started(&mut front).await;
    let events = send_image(&mut front, input()).await;
    assert!(
        events.iter().all(|e| !matches!(e, Event::Error { .. })),
        "{events:?}"
    );
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Status { verb, target, .. } if verb == "attached" && target == "1 image(s)")).count(), 1);
    run_turn(&mut front, "again").await;
    finish(front, handle).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 3);
    let first = &requests[0].messages[0];
    assert_eq!(first.role, teff_provider::Role::User);
    assert_eq!(first.parts[0], Part::Text("describe".into()));
    let image = images(&requests[0].messages).pop().unwrap();
    assert_eq!(
        image.data.as_ref(),
        include_bytes!("../fixtures/images/red.png")
    );
    assert_eq!(image.kind, ImageType::Png);
    for request in &requests {
        assert_eq!(images(&request.messages), vec![image.clone()]);
    }
    let body = teff_provider::ChatCompletions::new(
        teff_provider::ProviderEntry {
            id: "scripted".into(),
            name: "Scripted".into(),
            base_url: "http://127.0.0.1:1".into(),
            key_env: vec![],
            format: teff_provider::WireFormat::ChatCompletions,
            local: true,
            headers: Default::default(),
            models: vec![],
        },
        None,
    )
    .unwrap()
    .body(&requests[0])
    .unwrap();
    println!("request body: {body}");
    assert_eq!(*observed.lock().unwrap(), ["describe", "again"]);

    let db = env.db();
    let rows = read_session(&db, &id);
    let stored = rows.iter().find(|r| r.role == "user").unwrap();
    assert_eq!(stored.content.as_deref(), Some("describe\n[image 4x4]"));
    let blocks = stored.blocks.as_ref().unwrap();
    assert!(!blocks.contains(&input().data));
    let value: Value = serde_json::from_str(blocks).unwrap();
    assert_eq!(
        value[1],
        json!({"type":"image", "kind":"png", "sha256":image.sha256, "width":4, "height":4})
    );
    let folder = env.db_path().parent().unwrap().to_path_buf();
    assert_eq!(
        teff_store::blobs::get(&folder, &image.sha256).unwrap(),
        image.data.as_ref()
    );
    let count: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM blobs WHERE sha256=?1",
                [&image.sha256],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(count, 1);
    for missing in [false, true] {
        if missing {
            std::fs::remove_file(teff_store::blobs::blob_path(&folder, &image.sha256)).unwrap();
        }
        let resumed = ScriptedProvider::new(vec![text_reply("resumed")]);
        let provider = resumed.clone();
        let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
        let (mut front, handle) = open(
            prepared,
            SessionOptions {
                resume: Some(id.clone()),
                builder: Some(Box::new(move |b| {
                    b.models(Arc::new(ImageModels {
                        inner: StaticModels::new(Arc::new(provider)),
                        accepts: AtomicBool::new(true),
                    }));
                })),
                ..Default::default()
            },
        )
        .unwrap();
        started(&mut front).await;
        run_turn(&mut front, "continue").await;
        finish(front, handle).await;
        let history = &resumed.requests()[0].messages;
        if missing {
            assert!(images(history).is_empty());
            assert!(history[0].parts.contains(&Part::Text(format!(
                "[image {} missing]",
                &image.sha256[..8]
            ))));
        } else {
            assert_eq!(images(history), vec![image.clone()]);
        }
    }
}

#[tokio::test]
async fn unsupported_model_is_refused_without_a_request() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("unused")]);
    let (mut front, handle) = session(&env, script.clone(), false);
    started(&mut front).await;
    let events = send_image(&mut front, input()).await;
    assert!(events.iter().any(|e| matches!(e, Event::Error { message } if message.contains("scripted/scripted-text-only") && message.contains("/model") && message.contains("img column"))));
    assert!(script.requests().is_empty());
    run_turn(&mut front, "after refusal").await;
    finish(front, handle).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert!(images(&requests[0].messages).is_empty());
    assert_eq!(requests[0].messages[0], Message::user("after refusal"));
    let stored: Vec<String> = env
        .db()
        .read(|c| {
            let mut q = c.prepare("SELECT content FROM messages WHERE role='user'")?;
            Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(stored, ["after refusal"]);
    let codes: Vec<String> = env
        .db()
        .read(|c| {
            let mut q = c.prepare("SELECT code FROM errors WHERE kind='provider'")?;
            Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(codes, ["no_image_input"]);
}

#[tokio::test]
async fn switching_to_a_text_model_omits_historical_images_only_in_the_request() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        text_reply("image accepted"),
        text_reply("text model"),
        text_reply("image model again"),
    ]);
    let models = Arc::new(ImageModels {
        inner: StaticModels::new(Arc::new(script.clone())),
        accepts: AtomicBool::new(true),
    });
    let shared_models = models.clone();
    let (mut front, handle) =
        engine_with(&env.root, script.clone(), Approvals::DenyAll, move |b| {
            b.models(shared_models);
        });
    started(&mut front).await;
    send_image(&mut front, input()).await;
    let image = images(&script.requests()[0].messages).pop().unwrap();
    models.accepts.store(false, Ordering::SeqCst);
    let events = run_turn(&mut front, "continue without image input").await;
    assert!(
        events.iter().all(|e| !matches!(e, Event::Error { .. })),
        "{events:?}"
    );
    models.accepts.store(true, Ordering::SeqCst);
    run_turn(&mut front, "continue with image input").await;
    finish(front, handle).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].model, "scripted-1");
    assert_eq!(requests[1].model, "scripted-text-only");
    assert_eq!(requests[2].model, "scripted-1");
    assert!(images(&requests[1].messages).is_empty());
    assert_eq!(
        requests[1].messages[0].parts,
        vec![
            Part::Text("describe".into()),
            Part::Text(format!(
                "[image {} omitted: model has no image input]",
                &image.sha256[..8]
            )),
        ]
    );
    assert_eq!(images(&requests[2].messages), vec![image]);
}

#[tokio::test]
async fn empty_images_and_declared_type_mismatches_are_refused_before_a_turn() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("valid")]);
    let (mut front, handle) = session(&env, script.clone(), true);
    started(&mut front).await;
    let mut empty = input();
    empty.data.clear();
    let mut mismatch = input();
    mismatch.mime = "image/jpeg".into();
    for bad in [empty, mismatch] {
        front
            .ops
            .send(Op::UserPrompt {
                text: "bad image".into(),
                images: vec![bad],
            })
            .await
            .unwrap();
        let events = until(&mut front, |e| {
            matches!(e, Event::Error { .. } | Event::TurnEnded { .. })
        })
        .await;
        assert!(
            matches!(events.last(), Some(Event::Error { message }) if message.contains("clipboard")),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::TurnStarted { .. }))
        );
        assert!(script.requests().is_empty());
    }
    run_turn(&mut front, "valid text").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn invalid_inputs_never_start_a_turn() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("valid")]);
    let (mut front, handle) = session(&env, script.clone(), true);
    started(&mut front).await;
    let mut bad = input();
    bad.data = "%%%".into();
    let mut mime = input();
    mime.mime = "image/unknown".into();
    let mut big = input();
    big.data = STANDARD.encode(vec![0u8; 5 * 1024 * 1024 + 1]);
    for (bad, reason) in [(bad, "base64"), (mime, "mime"), (big, "5 MB")] {
        front
            .ops
            .send(Op::UserPrompt {
                text: "bad".into(),
                images: vec![input(), bad],
            })
            .await
            .unwrap();
        let events = until(&mut front, |e| matches!(e, Event::Error { .. })).await;
        assert!(
            events
                .iter()
                .all(|e| !matches!(e, Event::TurnStarted { .. })
                    && !matches!(e, Event::Status { verb, .. } if verb == "attached"))
        );
        assert!(
            matches!(events.last(), Some(Event::Error { message }) if message.contains("clipboard") && message.contains(reason)),
            "{events:?}"
        );
        assert!(script.requests().is_empty());
    }
    run_turn(&mut front, "valid").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 1);
    assert!(images(&script.requests()[0].messages).is_empty());
}

struct WithSubagent;
impl Pipeline for WithSubagent {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let parent = t.agent().session().0.clone();
            t.db().flush()?;
            let mut row = t
                .db()
                .read(|c| teff_store::rows::session(c, &parent))?
                .ok_or_else(|| EngineError::Internal("missing parent session".into()))?;
            row.id = teff_store::new_id();
            row.parent_id = Some(parent);
            row.role = "worker".into();
            let child = row.id.clone().into();
            t.db()
                .write(move |tx| teff_store::rows::insert_session(tx, &row))?;
            let spec = AgentSpec {
                role: Role::Worker,
                info: AgentInfo {
                    role: Role::Worker,
                    depth: 1,
                    writes: false,
                    mcp: vec![],
                    skills: None,
                },
                session: child,
                agent: Some("sub1".into()),
                write_set: None,
            };
            let prefix = t.agent().context().prefix().clone();
            let mut sub = t.spawn_agent(spec, prefix);
            sub.run("brief".into(), t.io()).await?;
            let (agent, io) = t.split();
            agent.run(prompt, io).await.map(|_| ())
        })
    }
}

#[tokio::test]
async fn subagent_does_not_take_the_parent_images() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("child"), text_reply("parent")]);
    let models = Arc::new(ImageModels {
        inner: StaticModels::new(Arc::new(script.clone())),
        accepts: AtomicBool::new(true),
    });
    let (mut front, handle) =
        engine_with(&env.root, script.clone(), Approvals::DenyAll, move |b| {
            b.models(models);
            b.pipeline(Arc::new(WithSubagent));
        });
    started(&mut front).await;
    send_image(&mut front, input()).await;
    finish(front, handle).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 2);
    assert!(images(&requests[0].messages).is_empty());
    assert_eq!(images(&requests[1].messages).len(), 1);
    let (events, _rx) = tokio::sync::mpsc::channel(4);
    let (_cancel, rx) = tokio::sync::watch::channel(false);
    let io = TurnIo::detached(1, events, rx, Approvals::DenyAll);
    assert!(io.take_images().is_empty());
}

#[test]
fn image_tokens_are_counted_as_messages_and_missing_blobs_are_text() {
    let image = Image {
        kind: ImageType::Jpeg,
        data: include_bytes!("../fixtures/images/red.jpg").as_slice().into(),
        sha256: "0".repeat(64),
        width: 750,
        height: 300,
    };
    let mut cx = Context::new(Prefix {
        system: String::new(),
        tools: vec![],
        session: String::new(),
        project: String::new(),
        pieces: vec![],
    });
    cx.push(Message {
        role: teff_provider::Role::User,
        parts: vec![Part::Image(image.clone())],
    });
    assert_eq!(
        cx.breakdown()
            .rows
            .into_iter()
            .find(|(c, _)| *c == ContextCategory::Messages)
            .unwrap()
            .1,
        300
    );
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(
        codec::from_blocks(&codec::to_blocks(&[Part::Image(image)]), temp.path()).unwrap(),
        vec![Part::Text("[image 00000000 missing]".into())]
    );
}

#[test]
fn config_image_override_survives_serialization_and_model_choices() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[providers.fixture]\nbase_url='http://127.0.0.1:1'\nformat='chat_completions'\n[providers.fixture.models.vision]\nimage_input=true\n[providers.fixture.models.text]\nimage_input=false\n").unwrap();
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let models = RoleModels::with_cache(
        Arc::new(prepared.settings.clone()),
        &env.tmp.path().join("cache"),
        Arc::new(teff_provider::wire::connect),
        Arc::new(|_| None),
        Arc::new(std::time::SystemTime::now),
    )
    .unwrap();
    let choices = models.choices();
    assert!(
        choices
            .iter()
            .find(|c| c.key.model == "vision")
            .unwrap()
            .image_input
    );
    assert!(
        !choices
            .iter()
            .find(|c| c.key.model == "text")
            .unwrap()
            .image_input
    );
    let config = &prepared.settings.config;
    let serialized = toml::to_string(config).unwrap();
    let back: teff_core::config::Config = toml::from_str(&serialized).unwrap();
    assert_eq!(
        back.providers["fixture"].models["vision"].image_input,
        Some(true)
    );
    assert_eq!(
        back.providers["fixture"].models["text"].image_input,
        Some(false)
    );
}
