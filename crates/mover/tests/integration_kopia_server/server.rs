//! A throwaway kopia server, and the mover running against it.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::kube_api::KubeApi;

/// The mover's login.
pub const LOGIN: &str = "kopiur@home";
/// Someone else on the same server.
pub const OTHER: &str = "bob@home";

/// What `kopia server acl add` grants a login beyond its own identity.
pub struct Grant {
    pub access: &'static str,
    pub target: &'static str,
}

/// Both rules `snapshotIdentity: PerPolicy` needs.
pub const PER_POLICY: [Grant; 2] = [
    Grant {
        access: "FULL",
        target: "type=snapshot",
    },
    Grant {
        access: "FULL",
        target: "type=policy",
    },
];

/// How the mover verifies the server.
#[derive(Clone, Copy)]
pub enum Trust {
    Fingerprint,
    CaBundle,
    SystemRoots,
}

/// A running `kopia server start`, killed on drop, with a fake Kubernetes API beside it.
pub struct Server {
    dir: TempDir,
    url: String,
    fingerprint: String,
    child: Child,
    pub kube: KubeApi,
}

impl Server {
    /// A server whose ACLs are kopia's defaults plus `grants` for [`LOGIN`].
    pub fn start(grants: &[Grant]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        kopia(
            dir.path(),
            &[
                "repository",
                "create",
                "filesystem",
                "--path",
                &under(dir.path(), "repo"),
            ],
        );
        for user in [LOGIN, OTHER] {
            let password = format!("--user-password={}", password(user));
            kopia(dir.path(), &["server", "user", "add", user, &password]);
        }
        kopia(dir.path(), &["server", "acl", "enable"]);
        for Grant { access, target } in grants {
            let (access, target) = (format!("--access={access}"), format!("--target={target}"));
            kopia(
                dir.path(),
                &["server", "acl", "add", "--user", LOGIN, &access, &target],
            );
        }
        let (child, url, fingerprint) = serve(dir.path());
        Self {
            dir,
            url,
            fingerprint,
            child,
            kube: KubeApi::start(),
        }
    }

    pub fn stop(&mut self) {
        self.child.kill().expect("kill kopia server");
        self.child.wait().expect("reap kopia server");
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn path(&self, name: &str) -> String {
        under(self.dir.path(), name)
    }

    /// A small directory to back up.
    pub fn source(&self) -> String {
        let source = self.dir.path().join("source");
        std::fs::create_dir_all(source.join("sub")).expect("create source");
        std::fs::write(source.join("hello.txt"), "hello\n").expect("write");
        std::fs::write(source.join("sub/nested.txt"), "nested\n").expect("write");
        source.display().to_string()
    }

    /// `(id, user@host:path)` of every snapshot, as the owner of the storage sees them.
    pub fn snapshots(&self) -> Vec<(String, String)> {
        let out = kopia(self.dir.path(), &["snapshot", "list", "--json", "--all"]);
        let list: Value = serde_json::from_slice(&out.stdout).expect("a JSON listing");
        list.as_array()
            .expect("an array")
            .iter()
            .map(|s| {
                let text = |v: &Value| v.as_str().expect("text").to_string();
                let source = &s["source"];
                let identity = format!(
                    "{}@{}:{}",
                    text(&source["userName"]),
                    text(&source["host"]),
                    text(&source["path"])
                );
                (text(&s["id"]), identity)
            })
            .collect()
    }

    /// Have [`OTHER`] take a snapshot through the server, and return its ID.
    pub fn snapshot_of_someone_else(&self) -> String {
        let home = self.dir.path().join("bob");
        std::fs::create_dir_all(&home).expect("create home");
        let pin = format!("--server-cert-fingerprint={}", self.fingerprint);
        let connect = [
            "repository",
            "connect",
            "server",
            "--url",
            &self.url,
            &pin,
            "--override-username=bob",
            "--override-hostname=home",
        ];
        let run = |args: &[&str]| ok(command("kopia", &home, &password(OTHER)).args(args));
        run(&connect);
        let source = self.source();
        let out = run(&[
            "snapshot",
            "create",
            "--json",
            "--no-progress",
            "--override-source",
            "bob@home:/docs",
            &source,
        ]);
        let created: Value = serde_json::from_slice(&out.stdout).expect("JSON");
        created["id"].as_str().expect("an ID").to_string()
    }

    /// Whether kopia lets an access rule select its target with `label`.
    pub fn accepts_rule_label(&self, label: &str) -> bool {
        let target = format!("--target=type=snapshot,{label}=x");
        let out = admin(self.dir.path())
            .args([
                "server",
                "acl",
                "add",
                "--user",
                OTHER,
                "--access=READ",
                &target,
            ])
            .output()
            .expect("spawn kopia");
        out.status.success()
    }

    /// The work spec's `repository` for this server.
    pub fn repository(&self, trust: Trust, snapshot_identity: &str) -> Value {
        let trust = match trust {
            Trust::Fingerprint => json!({ "fingerprint": { "sha256": self.fingerprint } }),
            Trust::CaBundle => {
                // kopia's certificate is self-signed, so it is its own CA.
                let pem = std::fs::read_to_string(self.dir.path().join("cert.pem")).expect("cert");
                json!({ "caBundle": { "file": self.path("mover/ca.pem"), "pem": pem } })
            }
            Trust::SystemRoots => json!({ "systemRoots": {} }),
        };
        json!({ "kopiaServer": {
            "url": self.url,
            "trust": trust,
            "login": { "username": "kopiur", "hostname": "home" },
            "snapshotIdentity": snapshot_identity,
            "mode": "ReadWrite",
        } })
    }

    /// Run the mover like a Job would, with `password` as the Secret's content.
    pub fn mover_with_password(&self, spec: &Value, password: &str) -> Output {
        let home = self.dir.path().join("mover");
        std::fs::create_dir_all(&home).expect("create home");
        let mut mover = command(&mover_binary(), &home, password);
        mover
            .env("KOPIUR_WORK_SPEC", spec.to_string())
            .env("KOPIUR_RESULT_CONFIGMAP", "result")
            .env("KUBECONFIG", self.kube.kubeconfig(&home));
        // What `build_job` puts into the container for a CA bundle.
        if let Some(file) = spec["repository"]["kopiaServer"]["trust"]["caBundle"]["file"].as_str()
        {
            mover.env("SSL_CERT_FILE", file);
        }
        mover.output().expect("run the mover")
    }

    pub fn mover(&self, spec: &Value) -> Output {
        self.mover_with_password(spec, &password(LOGIN))
    }

    pub fn mover_ok(&self, spec: &Value) {
        let out = self.mover(spec);
        assert!(out.status.success(), "{spec:#}\n{}", text(&out));
    }

    pub fn mover_fails(&self, spec: &Value) {
        let out = self.mover(spec);
        assert!(!out.status.success(), "{spec:#}\n{}", text(&out));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Already stopped is fine; anything else has nowhere to be reported.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A work spec that reports to a `Snapshot` called `n`.
pub fn work_spec(operation: Value, repository: Value, identity: (&str, &str, &str)) -> Value {
    let (username, hostname, path) = identity;
    json!({
        "version": 1,
        "operation": operation,
        "identity": { "username": username, "hostname": hostname, "sourcePath": path },
        "repository": repository,
        "targetRef": {
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot", "name": "n", "namespace": "ns",
        },
    })
}

pub fn password(login: &str) -> String {
    format!("{login}-pw")
}

pub fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn under(dir: &Path, name: &str) -> String {
    dir.join(name).display().to_string()
}

/// The mover binary under test.
///
/// CI builds the tests on one machine and runs them from a nextest archive on another,
/// where the path cargo compiled in does not exist. nextest says at run time where it
/// put the binary; plain `cargo test` does not, and has it where it was built.
fn mover_binary() -> String {
    std::env::var("NEXTEST_BIN_EXE_kopiur-mover")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_kopiur-mover").to_string())
}

/// `program` with nothing from the developer's environment but `PATH`, so no real kopia
/// config or kubeconfig can be picked up.
fn command(program: &str, home: &Path, password: &str) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", home)
        .env("KOPIA_PASSWORD", password)
        .env("KOPIA_CHECK_FOR_UPDATES", "false")
        .env("KOPIA_CONFIG_PATH", home.join("repository.config"))
        .env("KOPIA_CACHE_DIRECTORY", home.join("kopia/cache"))
        .env("KOPIA_LOG_DIR", home.join("logs"))
        .stdin(Stdio::null());
    command
}

fn ok(command: &mut Command) -> Output {
    let out = command.output().expect("spawn kopia (is it on PATH?)");
    assert!(out.status.success(), "{command:?}: {}", text(&out));
    out
}

/// kopia as the owner of the storage.
fn kopia(dir: &Path, args: &[&str]) -> Output {
    ok(admin(dir).args(args))
}

fn admin(dir: &Path) -> Command {
    command("kopia", &dir.join("admin"), "repository-pw")
}

/// Start the server and wait for the lines in which it announces its address and
/// certificate, once it listens.
fn serve(dir: &Path) -> (Child, String, String) {
    let log = dir.join("server.log");
    let pem = |name: &str| PathBuf::from(dir).join(name).display().to_string();
    let mut child = admin(dir)
        .args([
            "server",
            "start",
            "--address=127.0.0.1:0",
            "--tls-generate-cert",
        ])
        // Only to start quickly: kopia's default is a 4096-bit key.
        .arg("--tls-generate-rsa-key-size=2048")
        .args([
            "--tls-cert-file",
            &pem("cert.pem"),
            "--tls-key-file",
            &pem("key.pem"),
        ])
        .args(["--server-control-username=c", "--server-control-password=c"])
        .stdout(Stdio::null())
        // A file, not a pipe: nobody reads it, and a full pipe would block the server.
        .stderr(File::create(&log).expect("create server log"))
        .spawn()
        .expect("spawn kopia server");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let text = std::fs::read_to_string(&log).expect("read server log");
        let after = |prefix: &str| {
            let rest = text.split_once(prefix)?.1;
            // Only a whole line: the file may be read while it is written.
            rest.split_once('\n')
                .map(|(line, _)| line.trim().to_string())
        };
        if let (Some(url), Some(pin)) = (after("SERVER ADDRESS: "), after("SERVER CERT SHA256: ")) {
            return (child, url, pin);
        }
        let exited = child.try_wait().expect("poll kopia server");
        if exited.is_some() || Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("kopia server did not start ({exited:?}):\n{text}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
