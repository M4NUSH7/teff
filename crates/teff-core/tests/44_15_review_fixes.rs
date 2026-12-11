use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::json;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::judge_remote::RemoteJudge;
use teff_core::judge_transport::{
    DecisionTransport, JevTransport, Source, TransportError, TransportLimits, TransportReply,
};
use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeRequest};
use teff_gate::protocol::{Card, Kind, Question};
use teff_provider::catalogue::Catalogue;
use teff_provider::{Registry, Secret};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A transport that waits `delay`, records the timeout it was given and returns `result`.
struct Fake {
    model: &'static str,
    delay: Duration,
    result: Result<TransportReply, TransportError>,
    given: Mutex<Option<Duration>>,
}

impl Fake {
    fn new(model: &'static str, delay_ms: u64, result: Result<TransportReply, TransportError>) -> Arc<Fake> {
        Arc::new(Fake { model, delay: Duration::from_millis(delay_ms), result, given: Mutex::new(None) })
    }
}

impl DecisionTransport for Fake {
    fn source(&self) -> Source {
        Source::Jev
    }

    fn model(&self) -> &str {
        self.model
    }

    fn limits(&self) -> TransportLimits {
        TransportLimits { max_items: 1, max_questions: 12, max_tokens: 800 }
    }

    fn send<'a>(
        &'a self,
        _reqs: &'a [JudgeRequest<'a>],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        *self.given.lock().unwrap() = Some(timeout);
        Box::pin(async move {
            tokio::time::sleep(self.delay).await;
            self.result.clone()
        })
    }
}

fn one_question() -> Vec<Question> {
    vec![Question { kind: Kind::Noul, text: "Is it safe?".into(), options: vec!["unsafe".into(), "safe".into()] }]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_model_gets_the_rest_of_the_ask_budget() {
    let first = Fake::new("first", 300, Err(TransportError::Server { status: 503 }));
    let answer = TransportReply { model: "second".into(), answers: vec![vec![Some(vec![0.95])]], usage: None };
    let second = Fake::new("second", 0, Ok(answer));
    let mut config = Config::default();
    config.judge.timeout_ms = 1000;
    config.judge.consent.google = true;
    config.judge.consent.jev = true;
    let settings = Settings {
        config,
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: vec![],
    };
    let judge = RemoteJudge::from_transports(
        &settings,
        tokio::runtime::Handle::current(),
        vec![first.clone(), second.clone()],
    )
    .unwrap();
    tokio::task::spawn_blocking(move || {
        let card = Card { text: "The change is small.".into() };
        let qs = one_question();
        let reqs = [JudgeRequest { use_: Use::Scope, card: &card, questions: &qs, context: None }];
        judge.ask_batch(&reqs).remove(0).unwrap();
    })
    .await
    .unwrap();
    let given = second.given.lock().unwrap().expect("the second model is tried");
    assert!(given <= Duration::from_millis(750), "{given:?}");
}

/// Answers every request on one connection and keeps it open.
async fn keep_alive(mut socket: TcpStream) {
    const BODY: &str = "{}";
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) else {
            match socket.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
        let length: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        while buf.len() < head_end + length {
            match socket.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        buf.drain(..head_end + length);
        let out = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{BODY}", BODY.len());
        if socket.write_all(out.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn jev(base: &str) -> JevTransport {
    let catalogue: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"fixture","name":"Fixture","base_url":base,"key_env":[],"format":"chat_completions","local":true,"models":[]
    }]}))
    .unwrap();
    let entry = Registry::from_catalogue(&catalogue, &BTreeMap::new()).unwrap().provider("fixture").unwrap().clone();
    JevTransport::new(entry, Some(Secret::new("fixture-secret")), format!("{base}/decisions"), "judge".into(), None, None)
        .unwrap()
}

async fn send_one(transport: &JevTransport, timeout: Duration) -> Result<TransportReply, TransportError> {
    let card = Card { text: "The change is small.".into() };
    let qs = one_question();
    let reqs = [JudgeRequest { use_: Use::Scope, card: &card, questions: &qs, context: None }];
    transport.send(&reqs, timeout).await
}

#[tokio::test]
async fn jev_transport_reuses_its_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let transport = jev(&format!("http://{}/v1", listener.local_addr().unwrap()));
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(keep_alive(socket));
        }
    });
    for _ in 0..2 {
        send_one(&transport, Duration::from_secs(5)).await.unwrap();
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn jev_transport_is_bounded_by_the_send_timeout() {
    // Bound but never accepted: the connection opens and no reply ever comes.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let transport = jev(&format!("http://{}/v1", listener.local_addr().unwrap()));
    let result = tokio::time::timeout(Duration::from_secs(5), send_one(&transport, Duration::from_millis(200))).await;
    assert_eq!(result.expect("send ends at its own timeout"), Err(TransportError::Timeout));
}
