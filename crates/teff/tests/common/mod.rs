use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;

use sha2::{Digest, Sha256};

type Routes = Arc<RwLock<HashMap<String, (u16, Vec<u8>)>>>;

#[allow(dead_code)]
pub struct MockServer {
    pub base_url: String,
    routes: Routes,
    requests: Arc<Mutex<Vec<String>>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

#[allow(dead_code)]
impl MockServer {
    pub fn new(routes_map: HashMap<String, (u16, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let port = listener.local_addr().expect("local addr").port();
        let base_url = format!("http://127.0.0.1:{port}");
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_clone = Arc::clone(&shutdown);
        let routes: Routes = Arc::new(RwLock::new(routes_map));
        let routes_clone = Arc::clone(&routes);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let requests_clone = Arc::clone(&requests);

        listener.set_nonblocking(true).expect("set nonblocking");

        let handle = thread::spawn(move || {
            while !shutdown_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // On Windows an accepted socket inherits the listener's non-blocking
                        // mode, and a read before the request arrives would then fail.
                        let _ = stream.set_nonblocking(false);
                        let routes_inner = Arc::clone(&routes_clone);
                        let requests_inner = Arc::clone(&requests_clone);
                        thread::spawn(move || {
                            handle_client(&mut stream, &routes_inner, &requests_inner);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url,
            routes,
            requests,
            shutdown,
            handle: Some(handle),
        }
    }

    pub fn insert(&self, path: impl Into<String>, status: u16, body: Vec<u8>) {
        self.routes.write().unwrap().insert(path.into(), (status, body));
    }

    /// The request paths seen so far, in arrival order.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    pub fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
    }
}

fn handle_client(stream: &mut TcpStream, routes: &Routes, requests: &Arc<Mutex<Vec<String>>>) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
    // A request can arrive in several pieces: read up to the blank line that ends the headers.
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    {
        if head.is_empty() {
            return;
        }
        let req = String::from_utf8_lossy(&head);
        let mut path = "";
        let mut range_start: Option<usize> = None;

        for (i, line) in req.lines().enumerate() {
            if i == 0 {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 {
                    path = parts[1];
                }
            } else if line.to_lowercase().starts_with("range: bytes=") {
                let range_val = line[13..].trim();
                if let Some(start_str) = range_val.split('-').next()
                    && let Ok(start) = start_str.parse::<usize>()
                {
                    range_start = Some(start);
                }
            }
        }
        requests.lock().unwrap().push(path.to_string());

        let maybe_route = {
            let r = routes.read().unwrap();
            r.get(path).cloned()
        };

        if let Some((status, body)) = maybe_route {
            if let Some(start) = range_start {
                if start < body.len() {
                    let slice = &body[start..];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                        slice.len(),
                        start,
                        body.len() - 1,
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(slice);
                } else {
                    let header = "HTTP/1.1 416 Range Not Satisfiable\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(header.as_bytes());
                }
            } else {
                let header = format!(
                    "HTTP/1.1 {} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    status,
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        } else {
            let body = b"not found";
            let header = format!(
                "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[allow(dead_code)]
pub fn run_teff(args: &[&str], teff_home: &Path, extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    scrub_keys(&mut cmd);
    cmd.args(args);
    cmd.env("TEFF_HOME", teff_home);
    cmd.env("HOME", teff_home.join("user")).env("USERPROFILE", teff_home.join("user"));
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("execute teff")
}

/// Lowercase hex SHA-256 of a byte string.
#[allow(dead_code)]
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The archive name and pins the synthetic RTK is installed under.
pub const FAKE_RTK_ASSET: &str = "rtk-test.zip";

/// A synthetic RTK release: a stored zip holding a copy of the `teff` binary named like the
/// RTK binary (it answers `--version` with the crate version, which the pins file names), and
/// the pins file that points `setup` at it.
#[allow(dead_code)]
pub struct FakeRtk {
    pub version: String,
    pub zip: Vec<u8>,
    pub pins_file: PathBuf,
}

#[allow(dead_code)]
impl FakeRtk {
    pub fn new(dir: &Path) -> FakeRtk {
        let version = env!("CARGO_PKG_VERSION").to_string();
        let bin_name = if cfg!(windows) { "rtk.exe" } else { "rtk" };
        let mut zip_bytes = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file(bin_name, options).expect("start zip entry");
            writer
                .write_all(&std::fs::read(env!("CARGO_BIN_EXE_teff")).expect("read teff"))
                .expect("write zip entry");
            writer.finish().expect("finish zip");
        }
        let sha256 = sha256_hex(&zip_bytes);

        let mut pins = format!(
            "version = \"{version}\"\nsource = \"https://github.com/rtk-ai/rtk\"\n"
        );
        for triple in [
            "x86_64-pc-windows-msvc",
            "x86_64-apple-darwin",
            "aarch64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-gnu",
        ] {
            pins.push_str(&format!(
                "\n[targets.{triple}]\nasset = \"{FAKE_RTK_ASSET}\"\nsha256 = \"{sha256}\"\n"
            ));
        }
        let pins_file = dir.join("rtk-pins.toml");
        std::fs::write(&pins_file, pins).expect("write pins");
        FakeRtk {
            version,
            zip: zip_bytes,
            pins_file,
        }
    }

    pub fn download_path(&self) -> String {
        format!("/releases/download/v{}/{FAKE_RTK_ASSET}", self.version)
    }
}

/// The bytes of one old model file (`models/laya/<name>/model.onnx`).
#[allow(dead_code)]
pub fn old_model_bytes(name: &str) -> Vec<u8> {
    format!("old model file {name}").repeat(64).into_bytes()
}

fn write_old_model(models: &Path, name: &str) {
    let dir = models.join("laya").join(name);
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("model.onnx"), old_model_bytes(name)).expect("write model file");
}

/// One test installation: a `TEFF_HOME`, an offline source holding the fixture models and the
/// synthetic RTK, and the pins file.
#[allow(dead_code)]
pub struct Sandbox {
    pub home: tempfile::TempDir,
    pub offline: tempfile::TempDir,
    pub rtk: FakeRtk,
}

#[allow(dead_code)]
impl Sandbox {
    /// `entries`: old model folder names written into the offline source's `models/laya/`.
    pub fn new(entries: &[&str]) -> Sandbox {
        let home = tempfile::tempdir().expect("tempdir");
        let offline = tempfile::tempdir().expect("tempdir");
        let rtk = FakeRtk::new(offline.path());
        std::fs::write(offline.path().join(FAKE_RTK_ASSET), &rtk.zip).expect("write rtk archive");

        let models = offline.path().join("models");
        std::fs::create_dir_all(&models).expect("mkdir models");
        for name in entries {
            write_old_model(&models, name);
        }
        Sandbox { home, offline, rtk }
    }

    pub fn models_dir(&self) -> PathBuf {
        self.home.path().join("models")
    }

    /// Writes old model folders into the home's `models/laya/`, as a 0.1.x install left them.
    pub fn install_fixture_models(&self, entries: &[&str]) {
        let models = self.models_dir();
        for name in entries {
            write_old_model(&models, name);
        }
    }

    /// Runs `teff` with this sandbox's `TEFF_HOME` and RTK pins.
    pub fn teff(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut env: Vec<(&str, &str)> =
            vec![("TEFF_RTK_PINS", self.rtk.pins_file.to_str().expect("utf-8 path"))];
        env.extend_from_slice(extra_env);
        run_teff(args, self.home.path(), &env)
    }

    /// `teff setup --offline <the source>`, with the network pointed at a closed port.
    pub fn setup_offline(&self) -> Output {
        let offline = self.offline.path().to_str().expect("utf-8 path").to_string();
        self.teff(
            &["setup", "--offline", &offline],
            &[("TEFF_RELEASE_BASE", "http://127.0.0.1:1")],
        )
    }

    /// A server with the synthetic RTK published at its release path.
    pub fn server(&self) -> MockServer {
        let server = MockServer::new(HashMap::new());
        server.insert(self.rtk.download_path(), 200, self.rtk.zip.clone());
        server
    }

    pub fn path_with_bin(&self) -> String {
        let mut paths = vec![self.home.path().join("bin")];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        std::env::join_paths(paths)
            .expect("join PATH")
            .to_string_lossy()
            .into_owned()
    }
}

#[allow(dead_code)]
pub fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[allow(dead_code)]
pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// True when an environment variable name looks like it holds a provider key.
#[allow(dead_code)]
pub fn is_key_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.contains("API_KEY")
        || name.contains("CREDENTIALS")
        || ["_KEY", "_TOKEN", "_SECRET", "_ACCESS_KEY_ID"].iter().any(|end| name.ends_with(end))
}

// [SOT:test:scrub-keys] removes every key-named variable from what `cmd` would inherit or set
#[allow(dead_code)]
pub fn scrub_keys(cmd: &mut Command) {
    let mut names: Vec<OsString> = std::env::vars_os().map(|(name, _)| name).collect();
    names.extend(cmd.get_envs().map(|(name, _)| name.to_os_string()));
    for name in names {
        if name.to_str().is_some_and(is_key_name) {
            cmd.env_remove(&name);
        }
    }
}
