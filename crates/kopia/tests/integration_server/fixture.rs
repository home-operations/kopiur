//! A throwaway kopia server and isolated kopia clients, driven with raw argv.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

const REPO_PASSWORD: &str = "repo-pw";
const CONTROL_USER: &str = "control";
const CONTROL_PASSWORD: &str = "control-pw";

/// Accounts every fixture repository starts with. The password is `<username>-pw`.
pub const ALICE: &str = "alice@home";
pub const BOB: &str = "bob@home";

/// The outcome of one kopia invocation.
#[derive(Debug)]
pub struct Out {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {self:?}"))
    }
}

/// One kopia user's isolated state: its own home, config, cache and log directory.
pub struct Client {
    dir: PathBuf,
    password: String,
    env: Vec<(String, String)>,
}

impl Client {
    pub fn new(root: &Path, name: &str, password: &str) -> Self {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).expect("create client dir");
        Self {
            dir,
            password: password.into(),
            env: Vec::new(),
        }
    }

    pub fn with_env(mut self, key: &str, value: &str) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The same config, cache and environment, presenting a different password.
    pub fn with_password(&self, password: &str) -> Self {
        Self {
            dir: self.dir.clone(),
            password: password.into(),
            env: self.env.clone(),
        }
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join("repository.config")
    }

    pub fn config(&self) -> Value {
        let text = std::fs::read_to_string(self.config_path()).expect("read kopia config");
        serde_json::from_str(&text).expect("kopia config is JSON")
    }

    /// Point an already-connected config at another server address, as if the server
    /// behind a stable name had been replaced.
    pub fn repoint(&self, url: &str) {
        let mut config = self.config();
        config["apiServer"]["url"] = Value::from(url);
        std::fs::write(self.config_path(), config.to_string()).expect("rewrite kopia config");
    }

    /// Nothing is inherited from the developer's environment except `PATH`, so neither a
    /// real kopia config nor an exported `KOPIA_*`/`SSL_CERT_*` can leak into a test.
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("kopia");
        cmd.args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH is set"))
            .env("HOME", &self.dir)
            .env("TZ", "UTC")
            .env("KOPIA_CHECK_FOR_UPDATES", "false")
            .env("KOPIA_PASSWORD", &self.password)
            .env("KOPIA_CONFIG_PATH", self.config_path())
            .env("KOPIA_CACHE_DIRECTORY", self.dir.join("cache"))
            .env("KOPIA_LOG_DIR", self.dir.join("logs"))
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null());
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Out {
        Self::capture(&mut self.command(args))
    }

    /// `snapshot migrate` opens two repositories in one process, so a pinned cache
    /// directory would be shared between them (see `integration_migrate`).
    pub fn run_without_shared_cache(&self, args: &[&str]) -> Out {
        Self::capture(self.command(args).env_remove("KOPIA_CACHE_DIRECTORY"))
    }

    fn capture(cmd: &mut Command) -> Out {
        let out = cmd.output().expect("spawn kopia (is it on PATH?)");
        Out {
            code: out.status.code(),
            stdout: String::from_utf8(out.stdout).expect("utf-8 stdout"),
            stderr: String::from_utf8(out.stderr).expect("utf-8 stderr"),
        }
    }

    pub fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(out.code, Some(0), "kopia {args:?} should succeed: {out:?}");
        out
    }

    /// Every refusal observed exits 1, so the exit code never tells two apart.
    pub fn fails(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(out.code, Some(1), "kopia {args:?} should fail: {out:?}");
        out
    }

    /// Snapshot `source` under `identity` and return the manifest ID.
    pub fn snapshot(&self, source: &str, identity: &str) -> String {
        let out = self.ok(&snapshot_args(source, identity));
        out.json()["id"].as_str().expect("snapshot id").to_string()
    }

    /// Take two more snapshots of `source` under `identity`, then let `snapshot expire`
    /// apply a policy that keeps only the newest. Asserts that exactly the last one is
    /// left and returns its ID. Leaves that policy behind on `identity`.
    pub fn expire_down_to_one(&self, source: &str, identity: &str) -> String {
        self.snapshot(source, identity);
        let newest = self.snapshot(source, identity);
        self.ok(&[
            "policy",
            "set",
            identity,
            "--keep-latest=1",
            "--keep-hourly=0",
            "--keep-daily=0",
            "--keep-weekly=0",
            "--keep-monthly=0",
            "--keep-annual=0",
        ]);
        assert!(self.list(&[identity]).len() >= 2, "expire has work to do");
        self.ok(&["snapshot", "expire", identity, "--delete"]);
        assert_eq!(
            self.list(&[identity]),
            [(newest.clone(), identity.to_string())]
        );
        newest
    }

    /// `(id, user@host:path)` of what `snapshot list --json <args>` returns, sorted by
    /// identity. JSON only: the text listing hides other users' snapshots behind a hint.
    pub fn list(&self, args: &[&str]) -> Vec<(String, String)> {
        let mut argv = vec!["snapshot", "list", "--json"];
        argv.extend_from_slice(args);
        let mut rows: Vec<_> = self
            .ok(&argv)
            .json()
            .as_array()
            .expect("snapshot list is an array")
            .iter()
            .map(|s| {
                let part = |k: &str| s["source"][k].as_str().expect("source part").to_string();
                let identity = format!("{}@{}:{}", part("userName"), part("host"), part("path"));
                (s["id"].as_str().expect("id").to_string(), identity)
            })
            .collect();
        rows.sort_by(|a, b| a.1.cmp(&b.1));
        rows
    }

    /// The identities `snapshot list --json <args>` returns, sorted.
    pub fn identities(&self, args: &[&str]) -> Vec<String> {
        self.list(args).into_iter().map(|(_, i)| i).collect()
    }
}

pub fn snapshot_args<'a>(source: &'a str, identity: &'a str) -> [&'a str; 7] {
    [
        "snapshot",
        "create",
        "--json",
        "--no-progress",
        "--override-source",
        identity,
        source,
    ]
}

/// How a server presents itself.
pub enum Tls {
    /// Generate a certificate valid for the bound IP address.
    Generate,
    /// Generate a certificate naming only this DNS name.
    GenerateFor(&'static str),
    /// Plain HTTP, the way an ingress-terminated web UI is hosted.
    Off,
}

/// A running `kopia server start`, killed on drop.
pub struct KopiaServer {
    pub dir: TempDir,
    /// Direct (non-server) access to the repository, the way its owner has it.
    pub admin: Client,
    pub url: String,
    /// Lower-case hex SHA-256 of the served certificate, empty without TLS.
    pub fingerprint: String,
    child: Child,
}

impl KopiaServer {
    /// Repository, `alice@home` and `bob@home`, ACLs enabled with kopia's default rules,
    /// and a generated certificate.
    pub fn start() -> Self {
        Self::start_with(|admin| {
            admin.ok(&["server", "acl", "enable"]);
        })
    }

    /// Like [`Self::start`], with `configure` in charge of the ACLs. It runs before the
    /// server does, so whatever it writes needs no `server refresh`.
    pub fn start_with(configure: impl FnOnce(&Client)) -> Self {
        Self::start_as(Tls::Generate, &[], configure)
    }

    pub fn start_as(tls: Tls, env: &[(&str, &str)], configure: impl FnOnce(&Client)) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let admin = Client::new(dir.path(), "admin", REPO_PASSWORD);
        admin.ok(&[
            "repository",
            "create",
            "filesystem",
            "--path",
            &path_str(&dir.path().join("repo")),
            "--override-username=admin",
            "--override-hostname=operator",
        ]);
        for user in [ALICE, BOB] {
            admin.ok(&["server", "user", "add", user, &password_flag(user)]);
        }
        configure(&admin);
        let (child, url, fingerprint) = spawn(dir.path(), &admin, &tls, env);
        Self {
            dir,
            admin,
            url,
            fingerprint,
            child,
        }
    }

    pub fn cert_path(&self) -> PathBuf {
        self.dir.path().join("cert.pem")
    }

    /// Stop the server. The repository and its clients' configs stay.
    pub fn stop(&mut self) {
        self.child.kill().expect("kill kopia server");
        self.child.wait().expect("reap kopia server");
    }

    /// Unconnected client state inside this server's tempdir.
    pub fn client(&self, name: &str, password: &str) -> Client {
        Client::new(self.dir.path(), name, password)
    }

    /// `repository connect server` argv for `login` (`user@host`), pinning the
    /// certificate, plus `extra` flags.
    pub fn connect_args(&self, login: &str, extra: &[&str]) -> Vec<String> {
        connect_args(&self.url, Some(&self.fingerprint), login, extra)
    }

    /// A client logged in as `login` with its registered password.
    pub fn login(&self, login: &str) -> Client {
        self.login_with(login, &[])
    }

    pub fn login_with(&self, login: &str, extra: &[&str]) -> Client {
        let client = self.client(&format!("client-{login}"), &password_of(login));
        client.ok(&as_refs(&self.connect_args(login, extra)));
        client
    }

    /// Ask the running server to reload accounts, ACLs and manifests now.
    pub fn refresh(&self) {
        // Needs no repository connection of its own, so it runs from blank state.
        let out = self
            .client("refresh", "unused")
            .run(&as_refs(&self.refresh_args(CONTROL_PASSWORD)));
        assert_eq!(out.code, Some(0), "server refresh: {out:?}");
    }

    pub fn refresh_args(&self, control_password: &str) -> Vec<String> {
        let mut args: Vec<String> = ["server", "refresh", "--address", &self.url]
            .map(String::from)
            .to_vec();
        args.push(format!("--server-control-username={CONTROL_USER}"));
        args.push(format!("--server-control-password={control_password}"));
        if !self.fingerprint.is_empty() {
            args.push(format!("--server-cert-fingerprint={}", self.fingerprint));
        }
        args
    }

    /// A small directory to snapshot: `hello.txt` and `sub/nested.txt`.
    pub fn source(&self) -> String {
        let source = self.dir.path().join("source");
        std::fs::create_dir_all(source.join("sub")).expect("create source");
        std::fs::write(source.join("hello.txt"), "hello from kopia\n").expect("write");
        std::fs::write(source.join("sub/nested.txt"), "nested\n").expect("write");
        path_str(&source)
    }

    pub fn path(&self, name: &str) -> String {
        path_str(&self.dir.path().join(name))
    }
}

impl Drop for KopiaServer {
    fn drop(&mut self) {
        // Already-stopped is fine; anything else has nowhere to be reported.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start the server and wait until it announces its address, which kopia prints once the
/// listener is bound.
fn spawn(dir: &Path, admin: &Client, tls: &Tls, env: &[(&str, &str)]) -> (Child, String, String) {
    let cert = path_str(&dir.join("cert.pem"));
    let key = path_str(&dir.join("key.pem"));
    let mut args = vec![
        "server".to_string(),
        "start".into(),
        "--address=127.0.0.1:0".into(),
        format!("--server-control-username={CONTROL_USER}"),
        format!("--server-control-password={CONTROL_PASSWORD}"),
    ];
    let generate = [
        "--tls-generate-cert".to_string(),
        // Only to start quickly: kopia's default is a 4096-bit key.
        "--tls-generate-rsa-key-size=2048".into(),
        format!("--tls-cert-file={cert}"),
        format!("--tls-key-file={key}"),
    ];
    match tls {
        Tls::Generate => args.extend(generate),
        Tls::GenerateFor(name) => {
            args.extend(generate);
            args.push(format!("--tls-generate-cert-name={name}"));
        }
        Tls::Off => args.push("--insecure".into()),
    }

    // A file, not a pipe: the server logs every session and would block on a full pipe.
    let log_path = dir.join("server.log");
    let mut child = admin
        .command(&as_refs(&args))
        .envs(env.iter().copied())
        .stdout(Stdio::null())
        .stderr(File::create(&log_path).expect("create server log"))
        .spawn()
        .expect("spawn kopia server");

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let log = std::fs::read_to_string(&log_path).expect("read server log");
        // Only a complete line: the file may be read mid-write.
        if let Some(url) = complete_line_after(&log, "SERVER ADDRESS: ") {
            let fingerprint = complete_line_after(&log, "SERVER CERT SHA256: ").unwrap_or_default();
            return (child, url, fingerprint);
        }
        let exited = child.try_wait().expect("poll kopia server");
        if exited.is_some() || Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("kopia server did not become ready ({exited:?}):\n{log}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn complete_line_after(log: &str, prefix: &str) -> Option<String> {
    let rest = &log[log.find(prefix)? + prefix.len()..];
    rest.split_once('\n').map(|(line, _)| line.trim().into())
}

pub fn connect_args(
    url: &str,
    fingerprint: Option<&str>,
    login: &str,
    extra: &[&str],
) -> Vec<String> {
    let (user, host) = login.split_once('@').expect("login is user@host");
    let mut args: Vec<String> = ["repository", "connect", "server", "--url", url]
        .map(String::from)
        .to_vec();
    args.push(format!("--override-username={user}"));
    args.push(format!("--override-hostname={host}"));
    args.extend(fingerprint.map(|f| format!("--server-cert-fingerprint={f}")));
    args.extend(extra.iter().map(ToString::to_string));
    args
}

/// Retry `attempt` for up to `limit`; the elapsed time once it held, or `None`.
pub fn poll(limit: Duration, mut attempt: impl FnMut() -> bool) -> Option<Duration> {
    let start = Instant::now();
    loop {
        if attempt() {
            return Some(start.elapsed());
        }
        if start.elapsed() >= limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

pub fn password_of(login: &str) -> String {
    let user = login.split_once('@').expect("login is user@host").0;
    format!("{user}-pw")
}

pub fn password_flag(login: &str) -> String {
    format!("--user-password={}", password_of(login))
}

pub fn as_refs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

pub fn path_str(path: &Path) -> String {
    path.to_str().expect("utf-8 path").into()
}
