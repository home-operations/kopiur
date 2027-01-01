//! The **kopia server fixture**: somebody else's `kopia server`, as a
//! `backend.kopiaServer` finds it.
//!
//! [`Need::KopiaServer`](crate::Need::KopiaServer) runs the real kopia binary in a
//! Deployment with a repository of its own. Nothing in it comes from Kopiur's
//! `spec.server`, so it also catches a wrong idea of how a server behaves.
//! [`World::kopia_server`](crate::World::kopia_server) returns the [`KopiaServer`]
//! handle that a scenario uses to act as the server's administrator.
//!
//! State outlives a scenario: accounts and snapshots are on a PVC, and every scenario
//! shares one server. `ensure` starts the server again and resets the passwords and
//! login Secrets, but keeps snapshots and any ACL rules a scenario added.

use anyhow::{Context, Result, ensure};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{AttachParams, ListParams, Patch, PatchParams};
use kube::{Api, Client};
use tokio::io::AsyncReadExt;

use crate::{apply_secret, consts, default_timeout, poll_interval, wait_until};

/// The host part of every fixture login.
pub const LOGIN_HOSTNAME: &str = "e2e";

/// A directory inside the server's image, for snapshots made on the server's side.
const SAMPLE_DIR: &str = "/kopiur-e2e";

/// The users registered on the server. Each has a Secret in the operator namespace
/// ([`KopiaLogin::secret_name`]) that holds its password and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KopiaLogin {
    /// Has both rules `snapshotIdentity: PerPolicy` needs.
    PerPolicy,
    /// Has no rules of its own, for `snapshotIdentity: Login`.
    OwnIdentity,
    /// Has no rules either, for a `PerPolicy` repository whose administrator forgot
    /// them. Apart from [`KopiaLogin::OwnIdentity`], so neither lists the other's
    /// snapshots.
    MissingGrants,
}

impl KopiaLogin {
    /// Every login.
    pub const ALL: [Self; 3] = [Self::PerPolicy, Self::OwnIdentity, Self::MissingGrants];

    /// `login.username`.
    pub fn username(self) -> &'static str {
        match self {
            Self::PerPolicy => "perpolicy",
            Self::OwnIdentity => "ownidentity",
            Self::MissingGrants => "missinggrants",
        }
    }

    /// `username@hostname`, as kopia names the user.
    pub fn user(self) -> String {
        format!("{}@{LOGIN_HOSTNAME}", self.username())
    }

    /// The password `ensure` sets.
    pub fn password(self) -> String {
        format!("{}-password", self.username())
    }

    /// The Secret with this login's password under
    /// [`KEY_KOPIA_PASSWORD`](consts::KEY_KOPIA_PASSWORD).
    pub fn secret_name(self) -> String {
        format!("e2e-kopia-login-{}", self.username())
    }

    /// `kopia server acl add` targets this login gets FULL access to.
    pub(crate) fn granted_targets(self) -> &'static [&'static str] {
        match self {
            Self::PerPolicy => &["type=snapshot", "type=policy"],
            Self::OwnIdentity | Self::MissingGrants => &[],
        }
    }
}

/// A snapshot as the server's owner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSnapshot {
    /// The kopia snapshot ID.
    pub id: String,
    /// `username@hostname:/path`, as kopia recorded it.
    pub identity: String,
}

impl ServerSnapshot {
    fn parse(entry: &serde_json::Value) -> Result<Self> {
        let text = |v: &serde_json::Value, what: &str| {
            let found = v.as_str().map(str::to_string);
            found.with_context(|| format!("snapshot without {what}: {entry}"))
        };
        let source = &entry["source"];
        Ok(Self {
            id: text(&entry["id"], "id")?,
            identity: format!(
                "{}@{}:{}",
                text(&source["userName"], "userName")?,
                text(&source["host"], "host")?,
                text(&source["path"], "path")?
            ),
        })
    }
}

/// The running fixture server, driven as its administrator.
#[derive(Clone)]
pub struct KopiaServer {
    client: Client,
    fingerprint: String,
}

impl KopiaServer {
    pub(crate) fn new(client: Client, fingerprint: String) -> Self {
        Self {
            client,
            fingerprint,
        }
    }

    /// SHA-256 of the served certificate, for `trust.fingerprint.sha256`.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Stop the server and wait until its pod is gone. Clients then get
    /// `connection refused`. The repository stays.
    pub async fn stop(&self) -> Result<()> {
        self.scale(0).await?;
        wait_until(
            "the kopia server's pod is gone",
            default_timeout(),
            poll_interval(),
            || async { Ok(self.pods().await?.is_empty().then_some(())) },
        )
        .await
    }

    /// Start a stopped server and wait until it accepts connections. Harmless when it
    /// is already running.
    pub async fn start(&self) -> Result<()> {
        self.scale(1).await?;
        self.wait_ready().await.map(|_| ())
    }

    /// Set the password the server accepts for `login`. The login's Secret keeps the old
    /// one until [`KopiaServer::put_login_secret`].
    pub async fn change_password(&self, login: KopiaLogin, password: &str) -> Result<()> {
        self.set_password(login, password).await?;
        self.refresh().await
    }

    /// Write `password` into the Secret Kopiur reads for `login`, right or wrong. The
    /// server is not told.
    pub async fn put_login_secret(&self, login: KopiaLogin, password: &str) -> Result<()> {
        apply_secret(
            &self.client,
            consts::OPERATOR_NS,
            &login.secret_name(),
            &[(consts::KEY_KOPIA_PASSWORD, password)],
        )
        .await
    }

    /// Record a small snapshot as `identity` (`username@hostname:/path`), the way another
    /// client of this server would, and return its ID. A login without grants cannot see
    /// it unless `identity` is its own.
    pub async fn snapshot_as(&self, identity: &str) -> Result<String> {
        let out = self
            .kopia(&[
                "snapshot",
                "create",
                "--json",
                "--no-progress",
                "--override-source",
                identity,
                SAMPLE_DIR,
            ])
            .await?;
        self.refresh().await?;
        let created: serde_json::Value =
            serde_json::from_str(&out).context("parse `kopia snapshot create` output")?;
        let id = created["id"].as_str().context("snapshot has no id")?;
        Ok(id.to_string())
    }

    /// Every snapshot on the server, whoever took it and whatever the ACLs say.
    pub async fn snapshots(&self) -> Result<Vec<ServerSnapshot>> {
        let out = self
            .kopia(&["snapshot", "list", "--all", "--json", "--show-identical"])
            .await?;
        let listed: Vec<serde_json::Value> =
            serde_json::from_str(&out).context("parse `kopia snapshot list` output")?;
        listed.iter().map(ServerSnapshot::parse).collect()
    }

    /// Add one of the rules `snapshotIdentity: PerPolicy` needs. `target` is `snapshot`
    /// or `policy`. kopia refuses a rule that is already there, so
    /// [`KopiaServer::revoke`] first on a server that other scenarios used.
    pub async fn grant(&self, login: KopiaLogin, target: &str) -> Result<()> {
        let target = format!("--target=type={target}");
        self.kopia(&[
            "server",
            "acl",
            "add",
            "--user",
            &login.user(),
            "--access=FULL",
            &target,
        ])
        .await?;
        self.refresh().await
    }

    /// Remove every rule that names `login`. kopia's default rules stay, so the login can
    /// still work under its own identity.
    pub async fn revoke(&self, login: KopiaLogin) -> Result<()> {
        let out = self.kopia(&["server", "acl", "list", "--json"]).await?;
        let rules: Vec<serde_json::Value> =
            serde_json::from_str(&out).context("parse `kopia server acl list` output")?;
        for rule in rules.iter().filter(|r| r["user"] == login.user().as_str()) {
            let id = rule["id"].as_str().context("ACL rule has no id")?;
            self.kopia(&["server", "acl", "delete", id, "--delete"])
                .await?;
        }
        self.refresh().await
    }

    /// Run `kopia <args>` in the server's pod, connected directly to its repository as the
    /// owner, and return stdout. A non-zero exit is an error carrying stderr. The server
    /// must be running.
    ///
    /// Everything is allowed and everything is visible here, whatever the ACLs say. The
    /// server notices accounts, rules and snapshots written this way after
    /// [`KopiaServer::refresh`]. List with `--json`: the text form leaves out other
    /// users' snapshots.
    pub async fn kopia(&self, args: &[&str]) -> Result<String> {
        let pod = self.wait_ready().await?;
        let command = std::iter::once(consts::KOPIA_BIN).chain(args.iter().copied());
        let params = AttachParams::default()
            .container(consts::KOPIA_SERVER_NAME)
            .stdout(true)
            .stderr(true);
        let mut process = self
            .pod_api()
            .exec(&pod, command, &params)
            .await
            .with_context(|| format!("exec `kopia {args:?}` in the kopia server"))?;
        let status = process
            .take_status()
            .context("exec has no status channel")?;
        let mut stdout = process.stdout().context("exec has no stdout")?;
        let mut stderr = process.stderr().context("exec has no stderr")?;
        let (mut out, mut err) = (String::new(), String::new());
        // Both at once: kopia would block on whichever pipe nobody reads.
        tokio::try_join!(
            stdout.read_to_string(&mut out),
            stderr.read_to_string(&mut err)
        )
        .with_context(|| format!("read the output of `kopia {args:?}`"))?;
        let status = status
            .await
            .with_context(|| format!("`kopia {args:?}` ended without a status"))?;
        ensure!(
            status.status.as_deref() == Some("Success"),
            "`kopia {args:?}` failed ({}): {err}",
            status.message.unwrap_or_default()
        );
        Ok(out)
    }

    /// Make the running server pick up accounts, rules and snapshots written to its
    /// repository. kopia does so by itself only after several minutes.
    pub async fn refresh(&self) -> Result<()> {
        let address = format!("--address=https://127.0.0.1:{}", consts::KOPIA_SERVER_PORT);
        let user = format!(
            "--server-control-username={}",
            consts::KOPIA_SERVER_CONTROL_USER
        );
        let password = format!(
            "--server-control-password={}",
            consts::KOPIA_SERVER_CONTROL_PASSWORD
        );
        let fingerprint = format!("--server-cert-fingerprint={}", self.fingerprint);
        self.kopia(&[
            "server",
            "refresh",
            &address,
            &user,
            &password,
            &fingerprint,
        ])
        .await
        .map(|_| ())
    }

    /// Undo what an earlier scenario did to the logins: known passwords on the server and
    /// in the Secrets.
    pub(crate) async fn reset_logins(&self) -> Result<()> {
        for login in KopiaLogin::ALL {
            self.set_password(login, &login.password()).await?;
            self.put_login_secret(login, &login.password()).await?;
        }
        self.refresh().await
    }

    /// The name of the pod serving right now, waiting for one if need be.
    pub(crate) async fn wait_ready(&self) -> Result<String> {
        wait_until(
            "the kopia server is ready",
            default_timeout(),
            poll_interval(),
            || async { Ok(ready_pod(&self.pods().await?)) },
        )
        .await
    }

    async fn set_password(&self, login: KopiaLogin, password: &str) -> Result<()> {
        let flag = format!("--user-password={password}");
        self.kopia(&["server", "user", "set", &login.user(), &flag])
            .await
            .map(|_| ())
    }

    async fn scale(&self, replicas: i32) -> Result<()> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), consts::OPERATOR_NS);
        let patch = serde_json::json!({ "spec": { "replicas": replicas } });
        api.patch(
            consts::KOPIA_SERVER_NAME,
            &PatchParams::default(),
            &Patch::Merge(&patch),
        )
        .await
        .with_context(|| format!("scale the kopia server to {replicas}"))?;
        Ok(())
    }

    fn pod_api(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), consts::OPERATOR_NS)
    }

    async fn pods(&self) -> kube::Result<Vec<Pod>> {
        let selector = format!("app={}", consts::KOPIA_SERVER_NAME);
        let params = ListParams::default().labels(&selector);
        Ok(self.pod_api().list(&params).await?.items)
    }
}

/// The first pod that is Ready and not being deleted. A terminating pod can stay Ready
/// until its process exits.
fn ready_pod(pods: &[Pod]) -> Option<String> {
    let ready = |pod: &&Pod| {
        pod.metadata.deletion_timestamp.is_none()
            && pod
                .status
                .iter()
                .flat_map(|s| s.conditions.iter().flatten())
                .any(|c| c.type_ == "Ready" && c.status == "True")
    };
    pods.iter().find(ready)?.metadata.name.clone()
}

#[cfg(test)]
mod tests;
