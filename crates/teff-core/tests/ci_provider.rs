//! 22/05: CI providers against a local mock server, `poll` bounds, `auto` detection, the command
//! provider's exit codes, and the enforce results. Every wait is bounded by a short timeout.
#![allow(unsafe_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::json;
use teff_core::ci::actions::GithubActions;
use teff_core::ci::bitbucket::BitbucketPipelines;
use teff_core::ci::command::CommandCi;
use teff_core::ci::detect::{self, Kind, Origin};
use teff_core::ci::gitlab::GitlabCi;
use teff_core::ci::jenkins::Jenkins;
use teff_core::ci::{
    CiError, CiOutcome, CiProvider, CiReport, CiRequest, CiState, Pacing, RunRef, Verdict, note_text, run_ci, status_action, trigger_action,
};
use teff_core::config::CiCfg;
use teff_core::config::rules;
use teff_core::config::schema::Registry;
use teff_core::tool::ActionKind;

const TOKEN: &str = "tok-ci-7f3a9";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// Sets the token variables once, before any provider reads them.
fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for name in ["CI_TEST_TOKEN", "CI_TEST_JENKINS_USER", "CI_TEST_JENKINS_TOKEN"] {
            let value = if name.ends_with("USER") { "bob" } else { TOKEN };
            unsafe { std::env::set_var(name, value) };
        }
    });
}

// ---- mock HTTP server ----

struct Route {
    method: &'static str,
    needle: &'static str,
    /// Answered in order; the last one repeats.
    replies: Vec<(u16, String)>,
    location: Option<String>,
    served: AtomicUsize,
}

fn route(method: &'static str, needle: &'static str, status: u16, body: serde_json::Value) -> Route {
    Route { method, needle, replies: vec![(status, body.to_string())], location: None, served: AtomicUsize::new(0) }
}

fn sequence(method: &'static str, needle: &'static str, bodies: Vec<serde_json::Value>) -> Route {
    Route { method, needle, replies: bodies.into_iter().map(|b| (200, b.to_string())).collect(), location: None, served: AtomicUsize::new(0) }
}

struct Mock {
    base: String,
    /// `METHOD target` per request, then the lowercased header block.
    seen: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
}

impl Mock {
    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().iter().map(|(r, _)| r.clone()).collect()
    }

    fn count(&self, needle: &str) -> usize {
        self.requests().iter().filter(|r| r.contains(needle)).count()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn serve(routes: Vec<Route>) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (routes, seen, stop) = (Arc::new(routes), Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
    let (r, s, flag) = (routes.clone(), seen.clone(), stop.clone());
    std::thread::spawn(move || {
        while !flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let (r, s) = (r.clone(), s.clone());
                    std::thread::spawn(move || answer(stream, &r, &s));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    Mock { base, seen, stop }
}

fn answer(mut stream: TcpStream, routes: &[Route], seen: &Mutex<Vec<(String, String)>>) {
    stream.set_nonblocking(false).ok();
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut data = Vec::new();
    let mut buf = [0u8; 2048];
    let head_end = loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end]).to_lowercase();
    let length = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
    while data.len() < head_end + length {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
    }
    let body = String::from_utf8_lossy(&data[head_end..]).into_owned();
    let line = String::from_utf8_lossy(&data[..head_end]).lines().next().unwrap_or_default().to_string();
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    seen.lock().unwrap().push((format!("{method} {target} {body}"), head));
    let hit = routes.iter().find(|r| r.method == method && target.contains(r.needle));
    let (status, text, location) = match hit {
        Some(r) => {
            let i = r.served.fetch_add(1, Ordering::SeqCst).min(r.replies.len() - 1);
            (r.replies[i].0, r.replies[i].1.clone(), r.location.clone())
        }
        None => (404, "{}".to_string(), None),
    };
    let extra = location.map(|l| format!("Location: {l}\r\n")).unwrap_or_default();
    let reply = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{text}", text.len());
    let _ = stream.write_all(reply.as_bytes());
}

fn cfg_with(token_env: &str) -> CiCfg {
    CiCfg { token_env: token_env.into(), ..Default::default() }
}

fn fast() -> Pacing {
    Pacing { poll: Duration::from_millis(20), timeout: Duration::from_millis(400), find_wait: Duration::from_millis(300) }
}

fn allow() -> impl Fn(teff_core::tool::Action) -> BoxFuture<'static, bool> + Send + Sync {
    |_| Box::pin(async { true })
}

async fn drive(provider: &dyn CiProvider, cfg: &CiCfg, pacing: &Pacing) -> CiReport {
    let req = CiRequest { sha: SHA, git_ref: "main", wave: "W2" };
    let permit = allow();
    run_ci(provider, cfg, pacing, &req, &permit, &|_| {}).await
}

fn github(mock: &Mock, workflow: &str) -> GithubActions {
    let mut cfg = cfg_with("CI_TEST_TOKEN");
    cfg.workflow = workflow.into();
    GithubActions::new(&cfg, Origin::fixed("github.com", "acme/app")).with_base(&mock.base).with_settle(Duration::from_millis(10))
}

fn gitlab(mock: &Mock) -> GitlabCi {
    GitlabCi::new(&cfg_with("CI_TEST_TOKEN"), Origin::fixed("gitlab.com", "acme/group/app")).with_base(&mock.base)
}

fn bitbucket(mock: &Mock) -> BitbucketPipelines {
    BitbucketPipelines::new(&cfg_with("CI_TEST_TOKEN"), Origin::fixed("bitbucket.org", "acme/app")).with_base(&mock.base)
}

fn jenkins(mock: &Mock) -> Jenkins {
    let mut cfg = CiCfg::default();
    cfg.jenkins.url = mock.base.clone();
    cfg.jenkins.job = "team/app".into();
    cfg.jenkins.user_env = "CI_TEST_JENKINS_USER".into();
    cfg.jenkins.token_env = "CI_TEST_JENKINS_TOKEN".into();
    Jenkins::new(&cfg)
}

// ---- GitHub Actions ----

#[tokio::test]
async fn github_find_returns_the_run_of_the_commit() {
    init();
    let mock = serve(vec![route("GET", "/repos/acme/app/actions/runs?head_sha=", 200, json!({"workflow_runs":[{"id":4411,"html_url":"https://gh/run/4411"}]}))]);
    let run = github(&mock, "").find(SHA).await.unwrap().unwrap();
    assert_eq!(run, RunRef { id: "4411".into(), url: "https://gh/run/4411".into() });
    let seen = mock.seen.lock().unwrap().clone();
    assert!(seen[0].0.contains(SHA), "{seen:?}");
    assert!(seen[0].1.contains(&format!("authorization: bearer {}", TOKEN.to_lowercase())), "{seen:?}");
}

#[tokio::test]
async fn github_find_without_a_run_is_none() {
    init();
    let mock = serve(vec![route("GET", "/actions/runs", 200, json!({"workflow_runs":[]}))]);
    assert_eq!(github(&mock, "").find(SHA).await.unwrap(), None);
}

#[tokio::test]
async fn github_dispatch_posts_the_ref_and_returns_the_new_run() {
    init();
    let mock = serve(vec![
        route("POST", "/actions/workflows/ci.yml/dispatches", 204, json!(null)),
        sequence(
            "GET",
            "/actions/workflows/ci.yml/runs",
            vec![json!({"workflow_runs":[{"id":10,"html_url":"u10"}]}), json!({"workflow_runs":[{"id":11,"html_url":"u11"}]})],
        ),
    ]);
    let run = github(&mock, "ci.yml").trigger("feature/x").await.unwrap();
    assert_eq!(run.id, "11");
    let posts: Vec<String> = mock.requests().into_iter().filter(|r| r.starts_with("POST")).collect();
    assert_eq!(posts.len(), 1, "one dispatch, never repeated: {posts:?}");
    assert!(posts[0].contains(r#"{"ref":"feature/x"}"#), "{posts:?}");
}

#[tokio::test]
async fn github_dispatch_without_a_workflow_names_the_key() {
    init();
    let mock = serve(vec![]);
    let err = github(&mock, "").trigger("main").await.unwrap_err();
    assert!(matches!(err, CiError::NoProvider(ref m) if m.contains("ci.workflow")), "{err}");
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn github_status_pending_then_passed() {
    init();
    let mock = serve(vec![sequence(
        "GET",
        "/actions/runs/9",
        vec![json!({"status":"in_progress","conclusion":null}), json!({"status":"completed","conclusion":"success","html_url":"u"})],
    )]);
    let (gh, run) = (github(&mock, ""), RunRef { id: "9".into(), url: "u".into() });
    assert_eq!(gh.status(&run).await.unwrap(), CiState::Pending);
    assert_eq!(gh.status(&run).await.unwrap(), CiState::Passed);
}

#[tokio::test]
async fn github_failed_run_carries_the_url_and_the_first_failing_job() {
    init();
    let mock = serve(vec![
        route("GET", "/actions/runs/9/jobs", 200, json!({"jobs":[{"name":"lint","conclusion":"success"},{"name":"unit-tests","conclusion":"failure"},{"name":"e2e","conclusion":"failure"}]})),
        route("GET", "/actions/runs/9", 200, json!({"status":"completed","conclusion":"failure","html_url":"https://gh/run/9"})),
    ]);
    let state = github(&mock, "").status(&RunRef { id: "9".into(), url: String::new() }).await.unwrap();
    assert_eq!(state, CiState::Failed { url: "https://gh/run/9".into(), summary: "unit-tests".into() });
}

#[tokio::test]
async fn github_a_run_that_never_ends_times_out_within_the_bound() {
    init();
    let mock = serve(vec![
        route("GET", "/actions/runs?head_sha=", 200, json!({"workflow_runs":[{"id":5,"html_url":"u"}]})),
        route("GET", "/actions/runs/5", 200, json!({"status":"in_progress"})),
    ]);
    let gh = github(&mock, "");
    let report = tokio::time::timeout(Duration::from_secs(10), drive(&gh, &CiCfg::default(), &fast())).await.expect("bounded");
    assert_eq!(report.outcome, CiOutcome::TimedOut);
    let polls = mock.count("GET /repos/acme/app/actions/runs/5");
    assert!((2..=40).contains(&polls), "polled at the interval, not in a hot loop: {polls}");
}

#[tokio::test]
async fn a_failed_request_never_prints_the_token() {
    init();
    let mock = serve(vec![route("GET", "/actions/runs", 401, json!({"message": format!("bad credentials {TOKEN}")}))]);
    let err = github(&mock, "").find(SHA).await.unwrap_err();
    let text = err.to_string();
    assert!(matches!(err, CiError::Http { status: 401, .. }), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
}

#[tokio::test]
async fn a_missing_token_names_the_variable() {
    init();
    let mock = serve(vec![]);
    let cfg = cfg_with("CI_TEST_UNSET_TOKEN_VAR");
    let gh = GithubActions::new(&cfg, Origin::fixed("github.com", "acme/app")).with_base(&mock.base);
    let err = gh.find(SHA).await.unwrap_err();
    assert!(matches!(err, CiError::MissingToken(ref n) if n == "CI_TEST_UNSET_TOKEN_VAR"), "{err}");
    assert!(mock.requests().is_empty());
}

// ---- GitLab CI ----

#[tokio::test]
async fn gitlab_find_trigger_pass_and_fail() {
    init();
    let mock = serve(vec![
        route("POST", "/projects/acme%2Fgroup%2Fapp/pipeline", 201, json!({"id":77,"web_url":"https://gl/p/77"})),
        route("GET", "/pipelines?sha=", 200, json!([{"id":76,"web_url":"https://gl/p/76"}])),
        route("GET", "/pipelines/75/jobs", 200, json!([{"name":"rspec"},{"name":"deploy"}])),
        route("GET", "/pipelines/75", 200, json!({"id":75,"status":"failed","web_url":"https://gl/p/75"})),
        sequence("GET", "/pipelines/76", vec![json!({"status":"running"}), json!({"status":"success"})]),
    ]);
    let gl = gitlab(&mock);
    assert_eq!(gl.find(SHA).await.unwrap().unwrap().id, "76");
    let run = gl.trigger("main").await.unwrap();
    assert_eq!((run.id.as_str(), run.url.as_str()), ("77", "https://gl/p/77"));
    let seen = mock.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|(r, h)| r.starts_with("POST") && r.contains(r#"{"ref":"main"}"#) && h.contains(&format!("private-token: {}", TOKEN.to_lowercase()))), "{seen:?}");
    let p76 = RunRef { id: "76".into(), url: String::new() };
    assert_eq!(gl.status(&p76).await.unwrap(), CiState::Pending);
    assert_eq!(gl.status(&p76).await.unwrap(), CiState::Passed);
    let state = gl.status(&RunRef { id: "75".into(), url: String::new() }).await.unwrap();
    assert_eq!(state, CiState::Failed { url: "https://gl/p/75".into(), summary: "rspec".into() });
}

// ---- Bitbucket Pipelines ----

#[tokio::test]
async fn bitbucket_find_trigger_pass_and_fail() {
    init();
    let mock = serve(vec![
        route("POST", "/repositories/acme/app/pipelines/", 201, json!({"uuid":"{u-new}","build_number":9})),
        route("GET", "sort=-created_on", 200, json!({"values":[
            {"uuid":"{u-other}","build_number":4,"target":{"commit":{"hash":"ffffffffffffffffffffffffffffffffffffffff"}}},
            {"uuid":"{u-mine}","build_number":3,"target":{"commit":{"hash":SHA}}}]})),
        route("GET", "/pipelines/%7Bu-bad%7D/steps/", 200, json!({"values":[{"name":"Build","state":{"result":{"name":"SUCCESSFUL"}}},{"name":"Test","state":{"result":{"name":"FAILED"}}}]})),
        route("GET", "/pipelines/%7Bu-bad%7D", 200, json!({"state":{"name":"COMPLETED","result":{"name":"FAILED"}}})),
        sequence("GET", "/pipelines/%7Bu-mine%7D", vec![json!({"state":{"name":"IN_PROGRESS"}}), json!({"state":{"name":"COMPLETED","result":{"name":"SUCCESSFUL"}}})]),
    ]);
    let bb = bitbucket(&mock);
    let found = bb.find(SHA).await.unwrap().unwrap();
    assert_eq!(found.id, "{u-mine}");
    assert_eq!(found.url, "https://bitbucket.org/acme/app/pipelines/results/3");
    assert_eq!(bb.trigger("main").await.unwrap().id, "{u-new}");
    assert!(mock.requests().iter().any(|r| r.starts_with("POST") && r.contains(r#""ref_name":"main""#)));
    assert_eq!(bb.status(&found).await.unwrap(), CiState::Pending);
    assert_eq!(bb.status(&found).await.unwrap(), CiState::Passed);
    let bad = RunRef { id: "{u-bad}".into(), url: "https://bb/bad".into() };
    assert_eq!(bb.status(&bad).await.unwrap(), CiState::Failed { url: "https://bb/bad".into(), summary: "Test".into() });
}

// ---- Jenkins ----

#[tokio::test]
async fn jenkins_trigger_queue_then_pass() {
    init();
    let mut post = route("POST", "/job/team/job/app/build", 201, json!(null));
    post.location = Some("http://jenkins.invalid/queue/item/31/".into());
    let mock = serve(vec![
        post,
        sequence("GET", "/queue/item/31/api/json", vec![json!({"why":"waiting"}), json!({"executable":{"number":8,"url":"https://j/job/app/8/"}})]),
        sequence("GET", "/job/team/job/app/8/api/json", vec![json!({"building":true,"result":null}), json!({"building":false,"result":"SUCCESS"})]),
    ]);
    let j = jenkins(&mock);
    let run = j.trigger("main").await.unwrap();
    assert_eq!(run.id, "q31");
    assert_eq!(j.status(&run).await.unwrap(), CiState::Pending, "still queued");
    assert_eq!(j.status(&run).await.unwrap(), CiState::Pending, "building");
    assert_eq!(j.status(&run).await.unwrap(), CiState::Passed);
    let seen = mock.seen.lock().unwrap().clone();
    assert!(seen.iter().all(|(_, h)| h.contains("authorization: basic")), "basic auth on every call: {seen:?}");
    assert_eq!(mock.count("POST"), 1);
}

#[tokio::test]
async fn jenkins_failed_build_names_the_failing_stage() {
    init();
    let mock = serve(vec![
        route("GET", "/job/team/job/app/12/wfapi/describe", 200, json!({"stages":[{"name":"Build","status":"SUCCESS"},{"name":"Integration","status":"FAILED"}]})),
        route("GET", "/job/team/job/app/12/api/json", 200, json!({"building":false,"result":"FAILURE","url":"https://j/job/app/12/"})),
    ]);
    let state = jenkins(&mock).status(&RunRef { id: "12".into(), url: String::new() }).await.unwrap();
    assert_eq!(state, CiState::Failed { url: "https://j/job/app/12/".into(), summary: "Integration".into() });
}

#[tokio::test]
async fn jenkins_find_matches_the_built_revision() {
    init();
    let mock = serve(vec![route("GET", "/job/team/job/app/api/json", 200, json!({"builds":[
        {"number":5,"url":"https://j/5/","actions":[{"lastBuiltRevision":{"SHA1":"aaaa"}}]},
        {"number":4,"url":"https://j/4/","actions":[{},{"lastBuiltRevision":{"SHA1":SHA}}]}]}))]);
    let run = jenkins(&mock).find(SHA).await.unwrap().unwrap();
    assert_eq!(run, RunRef { id: "4".into(), url: "https://j/4/".into() });
    assert_eq!(jenkins(&mock).find("bbbb").await.unwrap(), None);
}

// ---- poll minimum, auto detection ----

#[test]
fn poll_is_never_below_ten_seconds_and_timeout_stays_in_range() {
    let mut cfg = CiCfg { poll: "1s".into(), timeout: "10s".into(), ..Default::default() };
    let p = Pacing::from_cfg(&cfg);
    assert_eq!(p.poll, Duration::from_secs(10));
    assert_eq!(p.timeout, Duration::from_secs(60));
    cfg.poll = "45s".into();
    cfg.timeout = "90h".into();
    let p = Pacing::from_cfg(&cfg);
    assert_eq!((p.poll, p.timeout), (Duration::from_secs(45), Duration::from_secs(86_400)));
    assert_eq!(Pacing::from_cfg(&CiCfg::default()).find_wait, Duration::from_secs(300));
}

#[test]
fn the_registry_validates_poll_and_timeout_bounds() {
    use serde_json::json as j;
    assert!(rules::check("workflow.ci.poll", &j!("5s")).is_err());
    assert!(rules::check("workflow.ci.poll", &j!("10s")).is_ok());
    assert!(rules::check("workflow.ci.timeout", &j!("30s")).is_err());
    assert!(rules::check("workflow.ci.timeout", &j!("1m")).is_ok());
    assert!(rules::check("workflow.ci.timeout", &j!("25h")).is_err());
    assert!(rules::check("workflow.ci.provider", &j!("circleci")).is_err());
    assert!(rules::check("workflow.ci.enforce", &j!("off")).is_err());
}

#[test]
fn every_ci_key_has_a_row_with_the_struct_default() {
    let reg = Registry::builtin();
    let d = CiCfg::default();
    let text = |k: &str| reg.get(k).unwrap_or_else(|| panic!("no row {k}")).default.as_ref().and_then(|v| v.as_str().map(String::from)).unwrap();
    assert_eq!(text("workflow.ci.provider"), d.provider);
    assert_eq!(text("workflow.ci.when"), d.when);
    assert_eq!(text("workflow.ci.trigger"), d.trigger);
    assert_eq!(text("workflow.ci.workflow"), d.workflow);
    assert_eq!(text("workflow.ci.timeout"), d.timeout);
    assert_eq!(text("workflow.ci.poll"), d.poll);
    assert_eq!(text("workflow.ci.enforce"), d.enforce);
    assert_eq!(text("workflow.ci.token_env"), d.token_env);
    assert_eq!(text("workflow.ci.jenkins.url"), d.jenkins.url);
    assert_eq!(text("workflow.ci.jenkins.job"), d.jenkins.job);
    assert_eq!(text("workflow.ci.jenkins.user_env"), d.jenkins.user_env);
    assert_eq!(text("workflow.ci.jenkins.token_env"), d.jenkins.token_env);
    for k in ["run", "trigger", "status"] {
        let row = reg.get(&format!("workflow.ci.command.{k}")).unwrap();
        assert!(row.template, "{k} is a template");
    }
}

fn touch(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "x").unwrap();
}

#[test]
fn auto_picks_the_provider_from_the_ci_files() {
    let cases = [
        (".github/workflows/ci.yml", Kind::GithubActions),
        (".github/workflows/ci.yaml", Kind::GithubActions),
        (".gitlab-ci.yml", Kind::GitlabCi),
        ("bitbucket-pipelines.yml", Kind::BitbucketPipelines),
    ];
    for (file, kind) in cases {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), file);
        let r = detect::resolve(&CiCfg::default(), dir.path());
        assert_eq!((r.kind, r.warning), (kind, None), "{file}");
        assert_eq!(teff_core::ci::open(&CiCfg::default(), dir.path()).provider(), kind.name());
    }
    let dir = tempfile::tempdir().unwrap();
    touch(dir.path(), ".github/workflows/notes.txt");
    assert_eq!(detect::resolve(&CiCfg::default(), dir.path()).kind, Kind::None, "a workflows dir without yml files");
    assert_eq!(teff_core::ci::open(&CiCfg::default(), dir.path()).provider(), "none");
}

#[test]
fn auto_prefers_github_when_several_systems_have_files() {
    let dir = tempfile::tempdir().unwrap();
    touch(dir.path(), ".gitlab-ci.yml");
    touch(dir.path(), ".github/workflows/ci.yml");
    touch(dir.path(), "Jenkinsfile");
    assert_eq!(detect::resolve(&CiCfg::default(), dir.path()).kind, Kind::GithubActions);
}

#[test]
fn a_jenkinsfile_needs_the_url_else_none_with_one_warning() {
    let dir = tempfile::tempdir().unwrap();
    touch(dir.path(), "Jenkinsfile");
    let r = detect::resolve(&CiCfg::default(), dir.path());
    assert_eq!(r.kind, Kind::None);
    assert!(r.warning.as_deref().is_some_and(|w| w.contains("ci.jenkins.url")), "{r:?}");
    let mut cfg = CiCfg::default();
    cfg.jenkins.url = "https://jenkins.example".into();
    let r = detect::resolve(&cfg, dir.path());
    assert_eq!((r.kind, r.warning), (Kind::Jenkins, None));
}

#[test]
fn nothing_found_is_none_and_an_explicit_provider_wins() {
    let dir = tempfile::tempdir().unwrap();
    let r = detect::resolve(&CiCfg::default(), dir.path());
    assert_eq!((r.kind, r.warning), (Kind::None, None));
    touch(dir.path(), ".github/workflows/ci.yml");
    let mut cfg = CiCfg { provider: "gitlab-ci".into(), ..Default::default() };
    assert_eq!(detect::resolve(&cfg, dir.path()).kind, Kind::GitlabCi);
    cfg.provider = "none".into();
    assert_eq!(detect::resolve(&cfg, dir.path()).kind, Kind::None);
    cfg.provider = "command".into();
    assert_eq!(detect::resolve(&cfg, dir.path()).kind, Kind::Command);
}

#[test]
fn origin_urls_give_a_host_and_path() {
    use detect::parse_origin as p;
    let want = Some(("github.com".to_string(), "acme/app".to_string()));
    assert_eq!(p("https://github.com/acme/app.git"), want);
    assert_eq!(p("git@github.com:acme/app.git"), want);
    assert_eq!(p("ssh://git@github.com:22/acme/app"), want);
    assert_eq!(p("https://user:pw@github.com/acme/app/"), want);
    assert_eq!(p("https://gitlab.example/g/sub/app.git"), Some(("gitlab.example".into(), "g/sub/app".into())));
    assert_eq!(p("not a url"), None);
}

// ---- command provider ----

fn command(run: &str, trigger: &str, status: &str) -> CommandCi {
    let mut cfg = CiCfg::default();
    cfg.command.run = run.into();
    cfg.command.trigger = trigger.into();
    cfg.command.status = status.into();
    CommandCi::new(&cfg, Path::new(".")).with_timeout(Duration::from_secs(20))
}

#[tokio::test]
async fn command_run_exit_zero_passes_and_nonzero_fails() {
    let ok = drive(&command("exit 0", "", ""), &CiCfg::default(), &fast()).await;
    assert_eq!(ok.outcome, CiOutcome::Passed, "{ok:?}");
    let bad = drive(&command("echo boom; exit 3", "", ""), &CiCfg::default(), &fast()).await;
    match bad.outcome {
        CiOutcome::Failed { ref summary, .. } => assert!(summary.contains("exited 3") && summary.contains("boom"), "{summary}"),
        ref other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn command_status_exit_codes_are_passed_failed_pending() {
    let p = command("", "echo run-7", "exit 0");
    let run = p.trigger("main").await.unwrap();
    assert_eq!(run.id, "run-7");
    assert_eq!(p.status(&run).await.unwrap(), CiState::Passed);
    let p = command("", "echo run-7", "exit 1");
    assert!(matches!(p.status(&run).await.unwrap(), CiState::Failed { .. }));
    let p = command("", "echo run-7", "exit 2");
    assert_eq!(p.status(&run).await.unwrap(), CiState::Pending);
    let p = command("", "echo run-7", "exit 9");
    assert!(matches!(p.status(&run).await.unwrap_err(), CiError::Command(_)));
}

#[tokio::test]
async fn command_status_template_gets_the_run_id() {
    let p = command("", "echo run-7", "echo ${ci.run_id}; exit 1");
    let run = p.trigger("main").await.unwrap();
    match p.status(&run).await.unwrap() {
        CiState::Failed { summary, .. } => assert!(summary.contains("run-7"), "{summary}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn command_pending_forever_times_out_and_failed_trigger_is_an_error() {
    let p = command("", "echo r1", "exit 2");
    let report = tokio::time::timeout(Duration::from_secs(20), drive(&p, &CiCfg::default(), &fast())).await.expect("bounded");
    assert_eq!(report.outcome, CiOutcome::TimedOut);
    let p = command("", "exit 4", "exit 0");
    assert!(matches!(drive(&p, &CiCfg::default(), &fast()).await.outcome, CiOutcome::Error(_)));
    let p = command("", "", "");
    assert!(matches!(p.trigger("main").await.unwrap_err(), CiError::NoProvider(_)));
}

// ---- the step: permissions, notes, bounds, enforce ----

/// A scripted provider that counts its calls.
struct Fake {
    finds: Mutex<Vec<Result<Option<RunRef>, u16>>>,
    states: Mutex<Vec<Result<CiState, u16>>>,
    calls: Mutex<Vec<&'static str>>,
}

fn http_err(status: u16) -> CiError {
    CiError::Http { host: "fake".into(), status, message: "x".into() }
}

impl Fake {
    fn new(finds: Vec<Result<Option<RunRef>, u16>>, states: Vec<Result<CiState, u16>>) -> Fake {
        Fake { finds: Mutex::new(finds), states: Mutex::new(states), calls: Mutex::new(Vec::new()) }
    }
    fn calls(&self, name: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|c| **c == name).count()
    }
}

fn next<T: Clone>(list: &Mutex<Vec<T>>) -> T {
    let mut l = list.lock().unwrap();
    if l.len() > 1 { l.remove(0) } else { l[0].clone() }
}

impl CiProvider for Fake {
    fn provider(&self) -> &str {
        "fake"
    }
    fn trigger<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<RunRef, CiError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push("trigger");
            Ok(RunRef { id: "1".into(), url: "u".into() })
        })
    }
    fn find<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<RunRef>, CiError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push("find");
            next(&self.finds).map_err(http_err)
        })
    }
    fn status<'a>(&'a self, _: &'a RunRef) -> BoxFuture<'a, Result<CiState, CiError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push("status");
            next(&self.states).map_err(http_err)
        })
    }
}

fn run1() -> Option<RunRef> {
    Some(RunRef { id: "1".into(), url: "u".into() })
}

#[tokio::test]
async fn push_polls_find_until_the_run_appears() {
    let fake = Fake::new(vec![Ok(None), Ok(None), Ok(run1())], vec![Ok(CiState::Passed)]);
    let report = drive(&fake, &CiCfg::default(), &fast()).await;
    assert_eq!(report.outcome, CiOutcome::Passed);
    assert_eq!((fake.calls("find"), fake.calls("trigger")), (3, 0));
}

#[tokio::test]
async fn push_with_no_run_reports_no_ci_run_found() {
    let fake = Fake::new(vec![Ok(None)], vec![Ok(CiState::Passed)]);
    let report = tokio::time::timeout(Duration::from_secs(10), drive(&fake, &CiCfg::default(), &fast())).await.expect("bounded");
    assert_eq!(report.outcome, CiOutcome::NotFound);
    assert!(report.message().contains(&format!("no CI run found for {SHA}")), "{}", report.message());
    assert_eq!(fake.calls("status"), 0);
    assert!(fake.calls("find") >= 2 && fake.calls("find") <= 30, "{}", fake.calls("find"));
}

#[tokio::test]
async fn dispatch_triggers_exactly_once_even_when_status_errors() {
    let cfg = CiCfg { trigger: "dispatch".into(), ..Default::default() };
    let fake = Fake::new(vec![Ok(None)], vec![Err(503)]);
    let report = drive(&fake, &cfg, &fast()).await;
    assert!(matches!(report.outcome, CiOutcome::Error(_)), "{report:?}");
    assert_eq!(fake.calls("trigger"), 1, "a trigger is never retried");
    assert_eq!(fake.calls("find"), 0);
    assert_eq!(fake.calls("status"), 3, "three transient errors, then it stops");
}

#[tokio::test]
async fn a_client_error_stops_the_wait_at_once() {
    let fake = Fake::new(vec![Ok(run1())], vec![Err(403)]);
    let report = drive(&fake, &CiCfg::default(), &fast()).await;
    assert!(matches!(report.outcome, CiOutcome::Error(ref m) if m.contains("403")), "{report:?}");
    assert_eq!(fake.calls("status"), 1);
}

#[tokio::test]
async fn permissions_are_ci_trigger_and_ci_status_and_a_refusal_runs_nothing() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let permit = move |a: teff_core::tool::Action| -> BoxFuture<'static, bool> {
        log.lock().unwrap().push((a.kind, a.tool.clone()));
        Box::pin(async { true })
    };
    let mut cfg = CiCfg { trigger: "dispatch".into(), ..Default::default() };
    let fake = Fake::new(vec![Ok(None)], vec![Ok(CiState::Pending), Ok(CiState::Passed)]);
    let req = CiRequest { sha: SHA, git_ref: "main", wave: "W2" };
    let report = run_ci(&fake, &cfg, &fast(), &req, &permit, &|_| {}).await;
    assert_eq!(report.outcome, CiOutcome::Passed);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0], (ActionKind::Ci, Some("trigger".to_string())));
    assert!(seen[1..].iter().all(|(k, t)| *k == ActionKind::Ci && t.as_deref() == Some("status")), "{seen:?}");
    assert_eq!(trigger_action("fake").tool.as_deref(), Some("trigger"));
    assert_eq!(status_action("fake").tool.as_deref(), Some("status"));

    let deny = |_: teff_core::tool::Action| -> BoxFuture<'static, bool> { Box::pin(async { false }) };
    let fake = Fake::new(vec![Ok(None)], vec![Ok(CiState::Passed)]);
    let report = run_ci(&fake, &cfg, &fast(), &req, &deny, &|_| {}).await;
    assert_eq!(report.outcome, CiOutcome::Denied);
    assert_eq!((fake.calls("trigger"), fake.calls("status")), (0, 0));
    cfg.trigger = "push".into();
    let report = run_ci(&fake, &cfg, &fast(), &req, &deny, &|_| {}).await;
    assert_eq!(report.outcome, CiOutcome::Denied);
    assert_eq!(fake.calls("find"), 0, "find is a ci(status) action too");
}

#[tokio::test]
async fn the_status_note_reads_ci_provider_wave_state() {
    let notes = Arc::new(Mutex::new(Vec::new()));
    let sink = notes.clone();
    let note = move |t: String| sink.lock().unwrap().push(t);
    let fake = Fake::new(vec![Ok(run1())], vec![Ok(CiState::Pending), Ok(CiState::Passed)]);
    let req = CiRequest { sha: SHA, git_ref: "main", wave: "W2" };
    run_ci(&fake, &CiCfg::default(), &fast(), &req, &allow(), &note).await;
    let notes = notes.lock().unwrap().clone();
    assert!(notes.contains(&"ci: fake W2 running".to_string()), "{notes:?}");
    assert_eq!(notes.last().unwrap(), "ci: fake W2 passed");
    assert_eq!(note_text("github-actions", "W2", "running"), "ci: github-actions W2 running");
}

#[tokio::test]
async fn the_none_provider_skips_without_a_call() {
    let dir = tempfile::tempdir().unwrap();
    let none = teff_core::ci::open(&CiCfg::default(), dir.path());
    let report = drive(none.as_ref(), &CiCfg::default(), &fast()).await;
    assert_eq!(report.outcome, CiOutcome::Skipped);
    assert_eq!(report.verdict("block"), Verdict::Pass);
}

#[test]
fn enforce_warn_continues_and_block_stops_on_anything_but_a_pass() {
    let report = |outcome| CiReport { provider: "github-actions".into(), sha: SHA.into(), run: None, outcome };
    let failed = report(CiOutcome::Failed { url: "https://gh/run/9".into(), summary: "unit-tests".into() });
    match failed.verdict("warn") {
        Verdict::Warn(m) => assert!(m.contains("unit-tests") && m.contains("https://gh/run/9"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(failed.verdict("block"), Verdict::Block(_)));
    for outcome in [CiOutcome::TimedOut, CiOutcome::NotFound, CiOutcome::Denied, CiOutcome::Error("x".into())] {
        let r = report(outcome);
        assert!(matches!(r.verdict("warn"), Verdict::Warn(_)), "{r:?}");
        assert!(matches!(r.verdict("block"), Verdict::Block(_)), "{r:?}");
    }
    for outcome in [CiOutcome::Passed, CiOutcome::Skipped] {
        let r = report(outcome);
        assert_eq!((r.verdict("warn"), r.verdict("block")), (Verdict::Pass, Verdict::Pass));
    }
}
