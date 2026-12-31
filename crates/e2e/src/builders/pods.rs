//! One-shot and long-lived helper Pods: PVC markers, the foreign-kopia seeder,
//! and the sleeper.

use k8s_openapi::api::core::v1::Pod;
use serde_json::json;

use super::from_json;
use crate::consts;

/// A one-shot helper Pod (`restartPolicy: Never`) running `command` under
/// [`consts::BUSYBOX_IMAGE`], with each `(pvc, mount_path)` in `pvc_mounts`
/// mounted read-write. Drive it with `wait::pod_succeeded` — a non-zero exit
/// leaves the pod `Failed` and the wait reports it. Used by hook/sentinel
/// scenarios (write a marker into a source PVC; read one out of a restore).
pub fn one_shot_pod(ns: &str, name: &str, command: &[&str], pvc_mounts: &[(&str, &str)]) -> Pod {
    let mounts: Vec<serde_json::Value> = pvc_mounts
        .iter()
        .enumerate()
        .map(|(i, (_, path))| json!({ "name": format!("vol{i}"), "mountPath": path }))
        .collect();
    let volumes: Vec<serde_json::Value> = pvc_mounts
        .iter()
        .enumerate()
        .map(|(i, (pvc, _))| {
            json!({ "name": format!("vol{i}"), "persistentVolumeClaim": { "claimName": pvc } })
        })
        .collect();
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "restartPolicy": "Never",
            "containers": [{
                "name": "task",
                "image": consts::BUSYBOX_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": command,
                "volumeMounts": mounts,
            }],
            "volumes": volumes,
        },
    }))
}

/// One step of a foreign-repo seeder pod ([`foreign_kopia_pod`]): each step runs
/// as one sequential initContainer, so a multi-step seed (wipe → write → create →
/// snapshot → connect-as-someone-else → snapshot) needs no shell in the
/// distroless mover image.
pub enum SeedStep<'a> {
    /// Empty the MinIO bucket (mc, `--force`) so a reused cluster can't leak a
    /// previous run's repository into a `kopia repository create`.
    WipeBucket {
        /// Bucket to empty (must already exist — `World::ensure(Minio)`).
        bucket: &'a str,
    },
    /// Write `content` to `/data/<dir>/<file>` (busybox), creating the dir.
    WriteFile {
        /// Data dir under `/data` (becomes the kopia source path `/data/<dir>`).
        dir: &'a str,
        /// File name inside the dir.
        file: &'a str,
        /// File content (keep it shell-safe: alnum/dash/space).
        content: &'a str,
    },
    /// `kopia repository create s3` against MinIO under the given identity —
    /// a repository kopiur did NOT create.
    CreateRepo {
        /// Target bucket.
        bucket: &'a str,
        /// kopia `--override-username` (the foreign identity's user).
        username: &'a str,
        /// kopia `--override-hostname` (the foreign identity's host — for a
        /// ClusterRepository this is the namespace the discovered Snapshot
        /// should land in).
        hostname: &'a str,
    },
    /// `kopia repository connect s3` — same flags as [`SeedStep::CreateRepo`]
    /// but joins an EXISTING repository (out-of-band writers, new identities).
    ConnectRepo {
        /// Target bucket.
        bucket: &'a str,
        /// kopia `--override-username`.
        username: &'a str,
        /// kopia `--override-hostname`.
        hostname: &'a str,
    },
    /// `kopia snapshot create /data/<dir>` under the identity of the most recent
    /// create/connect step.
    Snapshot {
        /// Data dir under `/data` to snapshot.
        dir: &'a str,
    },
    /// `kopia maintenance set --owner me` under the identity of the most recent
    /// create/connect step — claims kopia's maintenance ownership for that
    /// identity, simulating a peer cluster's (or legacy-format) stamped owner
    /// (M7a multi-cluster shared-repository scenarios: `tests/multi_cluster/`).
    ClaimMaintenance,
    /// `kopia snapshot delete <ids..> --delete` under the identity of the most
    /// recent create/connect step — an out-of-band prune, simulating a peer
    /// cluster's GFS retention deleting snapshots this cluster only DISCOVERED
    /// (issue #476). kopia's multi-id delete is all-or-nothing: an id that is
    /// already gone fails the whole step.
    DeleteSnapshots {
        /// kopia snapshot manifest ids to delete.
        ids: &'a [String],
    },
    /// Change a MinIO user's access with `mc admin` — an out-of-band backend
    /// change no Kubernetes object sees (issue #830: a backend fault the
    /// operator must recover from without any spec or Secret edit).
    MinioUser {
        /// The MinIO user (the S3 access key).
        user: &'a str,
        /// What to do to it.
        op: MinioUserOp<'a>,
    },
}

/// A [`SeedStep::MinioUser`] operation.
#[derive(Debug, Clone, Copy)]
pub enum MinioUserOp<'a> {
    /// Create (or reset) the user with this secret key and grant it `readwrite`.
    Create {
        /// The S3 secret key.
        secret: &'a str,
    },
    /// Detach `readwrite`: every S3 request now answers `Access Denied`.
    Revoke,
    /// Re-attach `readwrite`: the backend works again.
    Grant,
}

/// The `mc` script for one [`SeedStep::MinioUser`] step.
pub fn minio_user_script(user: &str, op: MinioUserOp<'_>) -> String {
    let alias = format!(
        "mc alias set local http://{} {} {}",
        consts::MINIO_ENDPOINT,
        consts::MINIO_USER,
        consts::MINIO_PASS
    );
    // `attach` fails when the policy is already attached; that is the goal state.
    let grant = format!("(mc admin policy attach local readwrite --user {user} || true)");
    match op {
        MinioUserOp::Create { secret } => {
            format!("{alias} && mc admin user add local {user} {secret} && {grant}")
        }
        MinioUserOp::Revoke => {
            format!("{alias} && mc admin policy detach local readwrite --user {user}")
        }
        MinioUserOp::Grant => format!("{alias} && {grant}"),
    }
}

/// A one-shot Pod (`restartPolicy: Never`) that drives RAW kopia against the
/// in-cluster MinIO to seed a *foreign* repository — snapshots kopiur didn't
/// produce, under identities kopiur never resolved. The import e2e adopts the
/// result. Drive it with `wait::pod_succeeded`.
///
/// Credentials are the e2e MinIO root keys + the shared e2e repo password
/// (matching `kopia-s3-creds`, so a kopiur `Repository` can adopt the result);
/// kopia's config/cache/logs live on a pod-local emptyDir.
pub fn foreign_kopia_pod(ns: &str, name: &str, steps: &[SeedStep<'_>]) -> Pod {
    let kopia_env = json!([
        { "name": "KOPIA_PASSWORD", "value": consts::KOPIA_PASSWORD },
        { "name": "KOPIA_CONFIG_PATH", "value": "/kopia/repository.config" },
        { "name": "KOPIA_CACHE_DIRECTORY", "value": "/kopia/cache" },
        { "name": "KOPIA_LOG_DIR", "value": "/kopia/logs" },
        { "name": "KOPIA_CHECK_FOR_UPDATES", "value": "false" },
    ]);
    let kopia_mounts = json!([
        { "name": "data", "mountPath": "/data" },
        { "name": "kopia", "mountPath": "/kopia" },
    ]);
    let repo_args = |verb: &str, bucket: &str, username: &str, hostname: &str| {
        json!([
            consts::KOPIA_BIN,
            "repository",
            verb,
            "s3",
            "--bucket",
            bucket,
            "--endpoint",
            consts::MINIO_ENDPOINT,
            "--disable-tls",
            "--access-key",
            consts::MINIO_USER,
            "--secret-access-key",
            consts::MINIO_PASS,
            "--override-username",
            username,
            "--override-hostname",
            hostname,
        ])
    };
    let init: Vec<serde_json::Value> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| match step {
            SeedStep::WipeBucket { bucket } => json!({
                "name": format!("step-{i}-wipe"),
                "image": consts::MC_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["/bin/sh", "-c", format!(
                    "mc alias set local http://{endpoint} {user} {pass} && \
                     (mc rm -r --force local/{bucket} || true)",
                    endpoint = consts::MINIO_ENDPOINT,
                    user = consts::MINIO_USER,
                    pass = consts::MINIO_PASS,
                )],
            }),
            SeedStep::WriteFile { dir, file, content } => json!({
                "name": format!("step-{i}-write"),
                "image": consts::BUSYBOX_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["sh", "-c", format!(
                    // 0777/0666 so the 65532 kopia containers can read what the
                    // root busybox wrote into the shared emptyDir.
                    "mkdir -p /data/{dir} && chmod 0777 /data/{dir} && \
                     printf '%s' '{content}' > /data/{dir}/{file} && \
                     chmod 0666 /data/{dir}/{file}"
                )],
                "volumeMounts": [ { "name": "data", "mountPath": "/data" } ],
            }),
            SeedStep::CreateRepo {
                bucket,
                username,
                hostname,
            } => json!({
                "name": format!("step-{i}-create"),
                "image": consts::MOVER_IMAGE,
                "imagePullPolicy": "Never",
                "command": repo_args("create", bucket, username, hostname),
                "env": kopia_env.clone(),
                "volumeMounts": kopia_mounts.clone(),
            }),
            SeedStep::ConnectRepo {
                bucket,
                username,
                hostname,
            } => json!({
                "name": format!("step-{i}-connect"),
                "image": consts::MOVER_IMAGE,
                "imagePullPolicy": "Never",
                "command": repo_args("connect", bucket, username, hostname),
                "env": kopia_env.clone(),
                "volumeMounts": kopia_mounts.clone(),
            }),
            SeedStep::Snapshot { dir } => json!({
                "name": format!("step-{i}-snapshot"),
                "image": consts::MOVER_IMAGE,
                "imagePullPolicy": "Never",
                "command": [consts::KOPIA_BIN, "snapshot", "create", &format!("/data/{dir}")],
                "env": kopia_env.clone(),
                "volumeMounts": kopia_mounts.clone(),
            }),
            SeedStep::DeleteSnapshots { ids } => {
                let mut command: Vec<String> =
                    vec![consts::KOPIA_BIN.into(), "snapshot".into(), "delete".into()];
                command.extend(ids.iter().cloned());
                command.push("--delete".into());
                json!({
                    "name": format!("step-{i}-delete"),
                    "image": consts::MOVER_IMAGE,
                    "imagePullPolicy": "Never",
                    "command": command,
                    "env": kopia_env.clone(),
                    "volumeMounts": kopia_mounts.clone(),
                })
            }
            SeedStep::MinioUser { user, op } => json!({
                "name": format!("step-{i}-minio-user"),
                "image": consts::MC_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["/bin/sh", "-c", minio_user_script(user, *op)],
            }),
            SeedStep::ClaimMaintenance => json!({
                "name": format!("step-{i}-claim-maint"),
                "image": consts::MOVER_IMAGE,
                "imagePullPolicy": "Never",
                "command": [consts::KOPIA_BIN, "maintenance", "set", "--owner", "me"],
                "env": kopia_env.clone(),
                "volumeMounts": kopia_mounts.clone(),
            }),
        })
        .collect();
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "restartPolicy": "Never",
            "initContainers": init,
            "containers": [{
                "name": "done",
                "image": consts::BUSYBOX_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["true"],
            }],
            "volumes": [
                { "name": "data", "emptyDir": {} },
                { "name": "kopia", "emptyDir": {} },
            ],
        },
    }))
}

/// A one-shot Pod (`restartPolicy: Never`) that runs one RAW kopia command
/// against the isolated filesystem repository over `subpath`: an initContainer
/// connects (the shared repository password), the main container runs
/// `kopia <args>`, so its log is that command's output alone. Uses the mover
/// image, hence the mover's uid, which can read the 0600 blobs movers wrote.
pub fn repo_kopia_pod(ns: &str, name: &str, subpath: &str, args: &[&str]) -> Pod {
    let kopia = |container: &str, args: &[&str]| {
        let mut command = vec![consts::KOPIA_BIN];
        command.extend(args);
        // Looking at a repository must not run its maintenance.
        command.push("--no-auto-maintenance");
        json!({
            "name": container,
            "image": consts::MOVER_IMAGE,
            "imagePullPolicy": "Never",
            "command": command,
            "env": [
                { "name": "KOPIA_PASSWORD", "value": consts::KOPIA_PASSWORD },
                { "name": "KOPIA_CONFIG_PATH", "value": "/kopia/repository.config" },
                { "name": "KOPIA_CACHE_DIRECTORY", "value": "/kopia/cache" },
                { "name": "KOPIA_LOG_DIR", "value": "/kopia/logs" },
                { "name": "KOPIA_CHECK_FOR_UPDATES", "value": "false" },
            ],
            "volumeMounts": [
                { "name": "kopia", "mountPath": "/kopia" },
                { "name": "repo", "mountPath": consts::ISOLATED_REPO_PATH },
            ],
        })
    };
    let connect = [
        "repository",
        "connect",
        "filesystem",
        "--path",
        consts::ISOLATED_REPO_PATH,
    ];
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "restartPolicy": "Never",
            "initContainers": [kopia("connect", &connect)],
            "containers": [kopia("kopia", args)],
            "volumes": [
                { "name": "kopia", "emptyDir": {} },
                { "name": "repo", "persistentVolumeClaim": {
                    "claimName": consts::isolated_repo_pvc(subpath)
                } },
            ],
        },
    }))
}

/// A long-running labeled workload Pod (busybox `sleep`) mounting `pvc` at
/// `mount_path` — the exec target for `workloadExec` hook scenarios.
pub fn sleeper_pod(
    ns: &str,
    name: &str,
    labels: &[(&str, &str)],
    pvc: &str,
    mount_path: &str,
) -> Pod {
    let labels: serde_json::Map<String, serde_json::Value> = labels
        .iter()
        .map(|(k, v)| (k.to_string(), json!(v)))
        .collect();
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": ns, "labels": labels },
        "spec": {
            "restartPolicy": "Never",
            "containers": [{
                "name": "app",
                "image": consts::BUSYBOX_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["sleep", "3600"],
                "volumeMounts": [{ "name": "data", "mountPath": mount_path }],
            }],
            "volumes": [{ "name": "data", "persistentVolumeClaim": { "claimName": pvc } }],
        },
    }))
}

// --- RBAC bindings for the web-console e2e -------------------------------------
//
// The chart renders the ROLES and deliberately renders no bindings: who may
// operate your backups is not a chart decision. So the console e2e has to make
// the same grant a real administrator makes, by hand, and in the same two shapes
// the docs prescribe — `kopiur-ui-user` cluster-wide, `kopiur-ui-browse` as a
// namespaced RoleBinding and never cluster-wide.

#[cfg(test)]
mod tests;
