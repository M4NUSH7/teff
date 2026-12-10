//! Repository providers use only loopback HTTP and fixture credentials.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use teff_core::config::RepoCfg;
use teff_core::config::vars::{Template, VarSource, VarValue};
use teff_core::repo::{self, PrRef, PrRequest, PrState, RepoError, RepoVars};

const TOKEN: &str = "repo-fixture\"token\\value";
const WAIT: Duration = Duration::from_secs(5);

struct Mock {
    url: String,
    requests: Receiver<Vec<String>>,
    worker: thread::JoinHandle<()>,
}

impl Mock {
    fn new(responses: Vec<(u16, String)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/custom", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let (tx, requests) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let deadline = Instant::now() + WAIT;
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "mock accept timed out");
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(e) => panic!("mock accept: {e}"),
                    }
                };
                // Windows hands the accepted socket the listener's non-blocking mode.
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(WAIT)).unwrap();
                stream.set_write_timeout(Some(WAIT)).unwrap();
                let mut bytes = Vec::new();
                loop {
                    assert!(Instant::now() < deadline, "mock read timed out");
                    let mut buf = [0; 4096];
                    let read = stream.read(&mut buf).unwrap();
                    assert!(read > 0, "request ended before its body");
                    bytes.extend_from_slice(&buf[..read]);
                    if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..end]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8(bytes).unwrap());
                write!(stream, "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            tx.send(requests).unwrap();
        });
        Self {
            url,
            requests,
            worker,
        }
    }

    fn finish(self) -> Vec<String> {
        let requests = self.requests.recv_timeout(WAIT).unwrap();
        self.worker.join().unwrap();
        requests
    }
}

fn run_http_child(provider: &str) {
    let name = format!("{}::http_provider_child", module_path!().split_once("::").map_or(module_path!(), |(_, m)| m));
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name.as_str(), "--nocapture"])
        .env("TEFF_REPO_TEST_PROVIDER", provider)
        .env("TEFF_REPO_TEST_TOKEN", TOKEN)
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .env("GITHUB_TOKEN", TOKEN)
        .env("GITLAB_TOKEN", TOKEN)
        .env("BITBUCKET_TOKEN", TOKEN)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "provider child: {status}");
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("provider child timed out");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("running 1 test"), "{stdout}");
}

#[test]
fn github_open_status_and_host_errors() {
    run_http_child("github");
}

#[test]
fn gitlab_open_status_and_host_errors() {
    run_http_child("gitlab");
}

#[test]
fn bitbucket_open_status_and_host_errors() {
    run_http_child("bitbucket");
}

#[tokio::test]
async fn http_provider_child() {
    let Ok(provider) = std::env::var("TEFF_REPO_TEST_PROVIDER") else {
        return;
    };
    let url = "https://review.invalid/team/project/pull/7";
    let (opened, states, path) = match provider.as_str() {
        "github" => (
            json!({"number": 7, "html_url": url, "extra": true}),
            vec![
                json!({"state": "open"}),
                json!({"state": "closed", "merged": true}),
                json!({"state": "closed", "merged": false}),
            ],
            "/custom/repos/team/project/pulls",
        ),
        "gitlab" => (
            json!({"id": 400, "iid": 7, "web_url": url}),
            vec![
                json!({"state": "opened"}),
                json!({"state": "merged"}),
                json!({"state": "closed"}),
            ],
            "/custom/projects/team%2Fproject/merge_requests",
        ),
        "bitbucket" => (
            json!({"id": 7, "links": {"html": {"href": url}}}),
            vec![
                json!({"state": "OPEN"}),
                json!({"state": "MERGED"}),
                json!({"state": "DECLINED"}),
            ],
            "/custom/repositories/team/project/pullrequests",
        ),
        _ => panic!("unknown fixture provider"),
    };
    let error = if provider == "bitbucket" {
        json!({"error": {"message": format!("host refused {TOKEN}")}})
    } else {
        json!({"message": format!("host refused {TOKEN}")})
    };
    let mut responses = vec![(201, opened.to_string())];
    responses.extend(states.iter().map(|v| (200, v.to_string())));
    responses.extend([
        (422, error.to_string()),
        (403, error.to_string()),
        (200, json!({"state": "unexpected"}).to_string()),
        (201, "{}".into()),
        (200, "not json".into()),
    ]);
    let mock = Mock::new(responses);
    let mut cfg = RepoCfg {
        provider: provider.clone(),
        slug: "team/project".into(),
        api_url: mock.url.clone(),
        pr_draft: true,
        ..RepoCfg::default()
    };
    let client = repo::open(&cfg, None);
    let req = PrRequest {
        head: "integ/W20".into(),
        base: "main".into(),
        title: "Wave W20".into(),
        body: "- unit one\n- unit two".into(),
        draft: false,
    };
    let pr = client.open_pr(&req).await.unwrap();
    assert_eq!(
        pr,
        PrRef {
            number: 7,
            url: url.into()
        }
    );
    for state in [PrState::Open, PrState::Merged, PrState::Closed] {
        assert_eq!(client.pr_status(&pr).await.unwrap(), state);
    }
    cfg.token_env = "TEFF_REPO_TEST_TOKEN".into();
    let custom = repo::open(&cfg, None);
    for error in [
        custom.open_pr(&req).await.unwrap_err(),
        custom.pr_status(&pr).await.unwrap_err(),
    ] {
        assert!(matches!(
            &error,
            RepoError::Http {
                status: 422 | 403,
                ..
            }
        ));
        let text = error.to_string();
        assert!(text.contains("host refused [redacted]"), "{text}");
        assert!(!text.contains(TOKEN));
        assert!(text.contains(&provider));
    }
    assert!(matches!(
        custom.pr_status(&pr).await,
        Err(RepoError::Invalid(_))
    ));
    assert!(matches!(
        custom.open_pr(&req).await,
        Err(RepoError::Invalid(_))
    ));
    assert!(matches!(
        custom.pr_status(&pr).await,
        Err(RepoError::Invalid(_))
    ));
    let requests = mock.finish();
    assert_eq!(requests.len(), 9);
    assert!(requests[0].starts_with(&format!("POST {path} HTTP/1.1\r\n")));
    assert!(requests[1].starts_with(&format!("GET {path}/7 HTTP/1.1\r\n")));
    for request in &requests {
        let lower = request.to_ascii_lowercase();
        let header = if provider == "gitlab" {
            format!("private-token: {TOKEN}\r\n")
        } else {
            format!("authorization: bearer {TOKEN}\r\n")
        };
        assert!(lower.contains(&header), "missing fixture authorization");
    }
    let body: Value = serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1).unwrap();
    match provider.as_str() {
        "github" => {
            assert_eq!(body["head"], req.head);
            assert_eq!(body["base"], req.base);
            assert_eq!(body["title"], req.title);
            assert_eq!(body["body"], req.body);
            assert_eq!(body["draft"], true);
        }
        "gitlab" => {
            assert_eq!(body["source_branch"], req.head);
            assert_eq!(body["target_branch"], req.base);
            assert_eq!(body["title"], "Draft: Wave W20");
            assert_eq!(body["description"], req.body);
        }
        "bitbucket" => {
            assert_eq!(body["source"]["branch"]["name"], req.head);
            assert_eq!(body["destination"]["branch"]["name"], req.base);
            assert_eq!(body["title"], req.title);
            assert_eq!(body["description"], req.body);
            assert_eq!(body["draft"], true);
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn missing_token_names_variable_on_both_calls() {
    for provider in ["github", "gitlab", "bitbucket"] {
        let name = format!(
            "TEFF_MISSING_REPO_TOKEN_{}_{}",
            std::process::id(),
            provider
        );
        let cfg = RepoCfg {
            provider: provider.into(),
            slug: "team/project".into(),
            token_env: name.clone(),
            api_url: "http://127.0.0.1:1".into(),
            ..RepoCfg::default()
        };
        let client = repo::open(&cfg, None);
        let pr = PrRef {
            number: 7,
            url: String::new(),
        };
        for error in [
            client.open_pr(&PrRequest::default()).await.unwrap_err(),
            client.pr_status(&pr).await.unwrap_err(),
        ] {
            assert!(matches!(&error, RepoError::MissingToken(var) if var == &name));
            assert!(error.to_string().contains(&name));
        }
    }
}

fn run_git(dir: &std::path::Path, args: &[&str]) -> bool {
    match Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"]).args(args).output() {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

#[tokio::test]
async fn the_origin_url_is_read_through_git_so_a_worktree_and_a_subfolder_resolve_it() {
    let dir = tempfile::tempdir().unwrap();
    let (main, linked) = (dir.path().join("main"), dir.path().join("linked"));
    std::fs::create_dir_all(main.join("sub")).unwrap();
    if !run_git(&main, &["init", "-b", "main"]) {
        eprintln!("skip: git cannot run here");
        return;
    }
    let url = "git@github.com:team/project.git";
    assert!(run_git(&main, &["commit", "--allow-empty", "-m", "chore: initial"]));
    assert!(run_git(&main, &["remote", "add", "origin", url]));
    assert!(run_git(&main, &["worktree", "add", "-b", "other", &linked.to_string_lossy()]));
    std::fs::create_dir_all(linked.join("sub")).unwrap();
    assert!(linked.join(".git").is_file(), "a worktree has a .git file, not a folder");
    for root in [main.clone(), main.join("sub"), linked.clone(), linked.join("sub")] {
        assert_eq!(teff_core::git::runner::origin_url_of(&root).await.as_deref(), Some(url), "{}", root.display());
    }

    let bare = dir.path().join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    assert!(run_git(&bare, &["init", "-b", "main"]));
    assert_eq!(teff_core::git::runner::origin_url_of(&bare).await, None, "no origin remote: none");
}

#[test]
fn auto_detection_and_explicit_overrides() {
    for (origin, provider, slug) in [
        ("git@github.com:team/project.git", "github", "team/project"),
        (
            "https://github.com/team/project.git",
            "github",
            "team/project",
        ),
        (
            "ssh://git@gitlab.com:2222/group/sub/project.git",
            "gitlab",
            "group/sub/project",
        ),
        (
            "https://bitbucket.org/team/project/",
            "bitbucket",
            "team/project",
        ),
        (
            "https://github.com.evil.invalid/team/project",
            "none",
            "team/project",
        ),
        (
            "git@internal.invalid:team/project.git",
            "none",
            "team/project",
        ),
    ] {
        let cfg = RepoCfg::default();
        assert_eq!(repo::open(&cfg, Some(origin)).provider(), provider);
        assert_eq!(RepoVars::new(&cfg, Some(origin), None).slug, slug);
    }
    assert_eq!(repo::open(&RepoCfg::default(), None).provider(), "none");
    assert_eq!(
        repo::open(&RepoCfg::default(), Some("/local/repo")).provider(),
        "none"
    );
    let cfg = RepoCfg {
        provider: "gitlab".into(),
        slug: "configured/project".into(),
        api_url: "https://internal.invalid/api/v4".into(),
        ..RepoCfg::default()
    };
    assert_eq!(
        repo::open(&cfg, Some("https://internal.invalid/team/project")).provider(),
        "gitlab"
    );
    assert_eq!(RepoVars::new(&cfg, None, None).slug, "configured/project");
    assert_eq!(
        repo::open(
            &RepoCfg {
                api_url: cfg.api_url,
                ..RepoCfg::default()
            },
            Some("https://internal.invalid/team/project")
        )
        .provider(),
        "none"
    );
}

#[test]
fn workflow_variables_include_repo_and_request() {
    let cfg = RepoCfg::default();
    let pr = PrRef {
        number: 7,
        url: "https://github.com/team/project/pull/7".into(),
    };
    let vars = RepoVars::new(&cfg, Some("git@github.com:team/project.git"), Some(&pr));
    let template = Template::parse(
        "${repo.provider} ${repo.slug} ${repo.url} ${pr.number}",
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        template.render_argv(&vars).unwrap(),
        "github team/project https://github.com/team/project 7"
    );
    assert_eq!(vars.get("pr.number"), Some(VarValue::Str("7".into())));
    assert!(RepoVars::new(&cfg, None, None).get("pr.number").is_none());
}

#[tokio::test]
async fn disabled_provider_returns_clear_errors() {
    let client = repo::open(
        &RepoCfg {
            provider: "none".into(),
            ..RepoCfg::default()
        },
        None,
    );
    assert!(matches!(
        client.open_pr(&PrRequest::default()).await,
        Err(RepoError::NoProvider(_))
    ));
    assert!(matches!(
        client.pr_status(&PrRef::default()).await,
        Err(RepoError::NoProvider(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn command_first_line_templates_and_status() {
    let mut cfg = RepoCfg {
        provider: "command".into(),
        slug: "team/project".into(),
        ..RepoCfg::default()
    };
    cfg.command.open_pr = "printf '%s\\nignored\\n' https://review.invalid/pull/7".into();
    cfg.command.pr_status = "test ${pr.number} = 7 && printf 'merged\\nignored\\n'".into();
    let client = repo::open(&cfg, None);
    let pr = client.open_pr(&PrRequest::default()).await.unwrap();
    assert_eq!(
        pr,
        PrRef {
            number: 7,
            url: "https://review.invalid/pull/7".into()
        }
    );
    assert_eq!(client.pr_status(&pr).await.unwrap(), PrState::Merged);
    cfg.command.open_pr = "test ${repo.slug} = team/project && test ${git.branch} = 'topic; exit 9' && printf '8\\nsecond\\n'".into();
    let client = repo::open(&cfg, None);
    let pr = client
        .open_pr(&PrRequest {
            head: "topic; exit 9".into(),
            ..PrRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(
        pr,
        PrRef {
            number: 8,
            url: String::new()
        }
    );
    for (text, expected) in [("open", PrState::Open), ("closed", PrState::Closed)] {
        cfg.command.pr_status = format!("printf '{text}\\n'");
        assert_eq!(
            repo::open(&cfg, None).pr_status(&pr).await.unwrap(),
            expected
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn command_nonzero_empty_and_invalid_outputs_are_errors() {
    let mut cfg = RepoCfg {
        provider: "command".into(),
        ..RepoCfg::default()
    };
    for command in [
        "exit 23",
        "printf '\\n7\\n'",
        "printf 'invalid\\n'",
        "printf '0\\n'",
        "",
    ] {
        cfg.command.open_pr = command.into();
        assert!(matches!(
            repo::open(&cfg, None).open_pr(&PrRequest::default()).await,
            Err(RepoError::Command(_))
        ));
    }
    for command in ["exit 24", "printf 'unknown\\n'", ""] {
        cfg.command.pr_status = command.into();
        assert!(matches!(
            repo::open(&cfg, None).pr_status(&PrRef::default()).await,
            Err(RepoError::Command(_))
        ));
    }
}
