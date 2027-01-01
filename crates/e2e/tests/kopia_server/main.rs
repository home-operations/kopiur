//! e2e: `spec.backend.kopiaServer`, repositories behind a kopia server that somebody
//! else runs.
//!
//! The server is real ([`Need::KopiaServer`]): its own repository, certificate, users and
//! access rules. What Kopiur did is read back on the server's side as the repository's
//! owner, because a login only ever sees what its rules show it.
//!
//! | Module | What it proves |
//! |---|---|
//! | `round_trip` | backup, restore and delete under both `snapshotIdentity` modes |
//! | `access` | a login without its rules: what is said, what is left behind, how it recovers |
//! | `connection` | wrong certificate, wrong password, a server that is down |
//! | `guards` | edits and objects that are refused |
//! | `fan_out` | one policy over a direct and a server repository, applied in the wrong order |
//! | `read_only` | `mode: ReadOnly` writes nothing, though the server would let it |
//! | `browse` | `ls`, `cat`, `download` and the plugin's listings |
//!
//! Every object is named after the run ([`Scene::name`]), so a retry in place, or a run on
//! a reused cluster, never meets the leftovers of an earlier one. The server is shared:
//! assertions are about the identities of the scenario's own policies.
//!
//! Gated by the `e2e` feature and `#[ignore]`; driven by `mise run //crates/e2e:test`.

#![cfg(all(unix, feature = "e2e"))]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::core::NamespaceResourceScope;
use kube::{Api, Client, Resource, ResourceExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use kopiur_api::{Maintenance, Repository, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::common::*;
use kopiur_e2e::{
    E2E_NAMESPACE, KopiaLogin, KopiaServer, Need, World, apply, builders, consts, default_timeout,
    poll_interval, wait, wait_until,
};

mod access;
mod browse;
mod connection;
mod fan_out;
mod guards;
mod read_only;
mod round_trip;
mod silent_address;

use silent_address::SilentAddress;

/// The backup source of every scenario. Its own volume, because other binaries write to
/// the shared `e2e-src`.
const SOURCE_PVC: &str = "e2e-kserver-src";
/// A file with fixed content in [`SOURCE_PVC`].
const NOTE: (&str, &str) = ("sub/note.txt", "through a kopia server");

/// One scenario's cluster, server and names.
struct Scene {
    world: World,
    run: String,
}

impl Scene {
    /// `None` without a cluster. `label` goes into every name.
    async fn new(label: &str) -> Option<Self> {
        let world = World::connect().await?;
        world
            .ensure(&[Need::KopiaServer])
            .await
            .expect("provision the kopia server");
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let seconds = since.expect("a clock after 1970").as_secs();
        let run = format!("ks-{label}-{:x}", seconds & 0xff_ffff);
        let scene = Self { world, run };
        scene.ensure_source().await;
        Some(scene)
    }

    fn client(&self) -> Client {
        self.world.client().clone()
    }

    fn server(&self) -> &KopiaServer {
        self.world.kopia_server()
    }

    fn api<K>(&self) -> Api<K>
    where
        K: Resource<Scope = NamespaceResourceScope>,
        K::DynamicType: Default,
    {
        Api::namespaced(self.client(), E2E_NAMESPACE)
    }

    /// The name of this run's `what`.
    fn name(&self, what: &str) -> String {
        format!("{}-{what}", self.run)
    }

    /// Fill [`SOURCE_PVC`] once per cluster: random data over several kopia chunks, a
    /// nested file, an empty one and a name that needs quoting.
    async fn ensure_source(&self) {
        let pvc = builders::dynamic_pvc(E2E_NAMESPACE, SOURCE_PVC, "1Gi");
        apply::apply_all(&self.client(), &[pvc.into()])
            .await
            .expect("source PVC");
        let (file, text) = NOTE;
        let script = format!(
            "set -e; cd /src; mkdir -p sub; head -c 6291456 /dev/urandom > random.bin; \
             printf '%s' '{text}' > {file}; : > empty; echo x > 'sub/a name with spaces'; \
             chmod -R a+rX ."
        );
        self.run_pod("e2e-kserver-src-writer", &script, &[(SOURCE_PVC, "/src")])
            .await;
    }

    /// Run `script` in a pod called `name` and wait for it to succeed. A pod of that name
    /// that already ran counts.
    async fn run_pod(&self, name: &str, script: &str, volumes: &[(&str, &str)]) {
        let pod = builders::one_shot_pod(E2E_NAMESPACE, name, &["sh", "-c", script], volumes);
        create_idempotent(&self.api(), &pod, "create helper pod").await;
        wait::pod_succeeded(&self.client(), E2E_NAMESPACE, name)
            .await
            .unwrap_or_else(|e| panic!("{e:#}"));
    }

    /// `restored` holds the same files as the source, with the same SHA-256.
    async fn assert_same_data(&self, restored: &str) {
        let script = "set -e; list() { (cd $1; find . -type f | sort); }; \
             list /src > /tmp/want; list /restored > /tmp/got; diff /tmp/want /tmp/got; \
             test $(wc -l < /tmp/want) -ge 4; \
             (cd /src; find . -type f -exec sha256sum {} +) > /tmp/sums; \
             cd /restored; sha256sum -c /tmp/sums";
        let volumes = [(SOURCE_PVC, "/src"), (restored, "/restored")];
        self.run_pod(&format!("{restored}-check"), script, &volumes)
            .await;
    }

    async fn create<K>(&self, object: Value) -> K
    where
        K: Resource<Scope = NamespaceResourceScope>
            + Clone
            + Serialize
            + DeserializeOwned
            + std::fmt::Debug,
        K::DynamicType: Default,
    {
        let what = format!("{} {}", object["kind"], object["metadata"]["name"]);
        self.api()
            .create(&PostParams::default(), &cr::<K>(object))
            .await
            .unwrap_or_else(|e| panic!("create {what}: {e}"))
    }

    async fn merge<K>(&self, name: &str, patch: Value) -> kube::Result<K>
    where
        K: Resource<Scope = NamespaceResourceScope> + Clone + DeserializeOwned + std::fmt::Debug,
        K::DynamicType: Default,
    {
        self.api()
            .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
    }

    /// Create a `Repository` and wait until it is `Ready`.
    async fn ready_repository(&self, name: &str, backend: Value, extra: Value) -> Repository {
        self.create::<Repository>(server_repository(name, backend, extra))
            .await;
        self.repository_phase(name, "Ready").await
    }

    /// Wait for a phase of the repository, and show its conditions if it never comes.
    async fn repository_phase(&self, name: &str, phase: &str) -> Repository {
        let api: Api<Repository> = self.api();
        if let Err(e) = wait_phase(&api, name, phase).await {
            panic!("{e}; status: {:#}", status_json(&api, name).await);
        }
        api.get(name).await.expect("read the repository")
    }

    async fn policy(&self, name: &str, repository: &str, extra: Value) {
        self.create::<SnapshotPolicy>(snapshot_policy_json_for_pvc(
            E2E_NAMESPACE,
            name,
            "Repository",
            repository,
            SOURCE_PVC,
            extra,
        ))
        .await;
    }

    /// Start a backup whose kopia snapshot goes when the object goes.
    async fn start_backup(&self, name: &str, policy: &str, extra: Value) {
        self.create::<Snapshot>(snapshot_json_unlabelled(E2E_NAMESPACE, name, policy, extra))
            .await;
    }

    /// Wait for a backup and return its kopia snapshot ID.
    async fn backed_up(&self, name: &str) -> String {
        self.snapshot_phase(name, "Succeeded").await;
        let api: Api<Snapshot> = self.api();
        let id = snapshot_kopia_id(&api.get(name).await.expect("read the Snapshot"));
        assert!(!id.is_empty(), "{name} succeeded without a kopia ID");
        id
    }

    async fn backup(&self, name: &str, policy: &str) -> String {
        self.start_backup(name, policy, json!({})).await;
        self.backed_up(name).await
    }

    async fn snapshot_phase(&self, name: &str, phase: &str) {
        let api: Api<Snapshot> = self.api();
        if let Err(e) = wait_phase(&api, name, phase).await {
            panic!("{e}; status: {:#}", status_json(&api, name).await);
        }
    }

    /// Restore into a new PVC named after the restore, and wait for `phase`.
    async fn restore(&self, name: &str, repository: &str, source: Value, phase: &str) -> Value {
        self.create::<Restore>(json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Restore",
            "metadata": { "name": name, "namespace": E2E_NAMESPACE },
            "spec": {
                "repository": { "kind": "Repository", "name": repository },
                "source": source,
                "target": { "pvc": { "name": name, "capacity": "1Gi",
                                     "accessModes": ["ReadWriteOnce"] } },
            },
        }))
        .await;
        let api: Api<Restore> = self.api();
        let reached = wait_phase(&api, name, phase).await;
        let status = status_json(&api, name).await;
        if let Err(e) = reached {
            panic!("{e}; status: {status:#}");
        }
        status
    }

    /// The IDs the server has under `identity`, in listing order.
    async fn on_server(&self, identity: &str) -> Vec<String> {
        let all = self.server().snapshots().await.expect("list on the server");
        let own = all.into_iter().filter(|s| s.identity == identity);
        own.map(|s| s.id).collect()
    }

    async fn delete_snapshot(&self, name: &str) {
        let api: Api<Snapshot> = self.api();
        api.delete(name, &DeleteParams::default())
            .await
            .expect("delete the Snapshot");
    }

    async fn wait_gone(&self, name: &str) {
        let api: Api<Snapshot> = self.api();
        let gone = wait_until(
            &format!("Snapshot {name} is gone"),
            default_timeout(),
            poll_interval(),
            || async { Ok(api.get_opt(name).await?.is_none().then_some(())) },
        )
        .await;
        if let Err(e) = gone {
            panic!("{e}; status: {:#}", status_json(&api, name).await);
        }
    }

    /// Wait until condition `type_` of `K` `name` has `reason`, and return its message.
    async fn message_of<K>(&self, name: &str, type_: &str, reason: &str) -> String
    where
        K: Resource<Scope = NamespaceResourceScope>
            + Clone
            + Serialize
            + DeserializeOwned
            + std::fmt::Debug,
        K::DynamicType: Default,
    {
        let api: Api<K> = self.api();
        let found = wait_until(
            &format!("{name}: {type_} has the reason {reason}"),
            default_timeout(),
            poll_interval(),
            || async {
                let status = status_json(&api, name).await;
                let same = condition_field(&status, type_, "reason").as_deref() == Some(reason);
                Ok(same
                    .then(|| condition_field(&status, type_, "message"))
                    .flatten())
            },
        )
        .await;
        match found {
            Ok(message) => message,
            Err(e) => panic!("{e}; status: {:#}", status_json(&api, name).await),
        }
    }
}

/// `spec.backend` for `login`, trusting the server by its fingerprint.
fn backend(server: &KopiaServer, login: KopiaLogin, snapshot_identity: &str) -> Value {
    json!({ "kopiaServer": {
        "url": consts::KOPIA_SERVER_URL,
        "trust": { "fingerprint": { "sha256": server.fingerprint() } },
        "login": {
            "username": login.username(),
            "hostname": kopiur_e2e::kopia_server::LOGIN_HOSTNAME,
            "passwordSecretRef": { "name": login.secret_name() },
        },
        "snapshotIdentity": snapshot_identity,
    } })
}

/// The same, trusting the server by the CA that signed its certificate.
fn trusting_the_ca(mut backend: Value) -> Value {
    backend["kopiaServer"]["trust"] = json!({ "caBundle": { "name": consts::CM_KOPIA_SERVER_CA } });
    backend
}

fn server_repository(name: &str, backend: Value, extra: Value) -> Value {
    let repository = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": { "backend": backend },
    });
    merge_spec(repository, extra)
}

/// What a repository at `url` pins as its `status.uniqueId`.
fn pin(url: &str) -> String {
    format!("kopia-server:{url}")
}

/// What `policy` calls itself and its source, which `PerPolicy` stores unchanged.
fn policy_identity(policy: &str) -> String {
    format!("{policy}@{E2E_NAMESPACE}:/pvc/{SOURCE_PVC}")
}

/// Where `Login` stores the same.
fn login_identity(login: KopiaLogin, policy: &str) -> String {
    let user = login.user();
    format!("{user}:/{E2E_NAMESPACE}/{policy}/pvc/{SOURCE_PVC}")
}

/// Everything in `parts` is in `message`.
fn assert_says(message: &str, parts: &[&str]) {
    for part in parts {
        assert!(message.contains(part), "missing {part:?} in: {message}");
    }
}

/// The two commands a `PerPolicy` login needs.
fn acl_commands(login: KopiaLogin) -> [String; 2] {
    ["snapshot", "policy"].map(|target| {
        let user = login.user();
        format!("kopia server acl add --user {user} --access FULL --target type={target}")
    })
}
