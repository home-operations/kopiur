//! The kopia repository server fixture: its `Deployment`, `Service` and setup script.

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Service;
use serde_json::json;

use super::from_json;
use crate::consts;
use crate::kopia_server::KopiaLogin;

/// The static busybox `docker/Dockerfile.mover-slow` adds to the distroless mover image.
const BUSYBOX: &str = "/kopiur-e2e/busybox";
/// Where the server's PVC is mounted.
const DATA_DIR: &str = "/srv/kopia";
/// Where the serving certificate is mounted.
const TLS_DIR: &str = "/tls";

/// The certificate's DNS names. Clients check the host they dial when they trust a CA,
/// so the one in [`consts::KOPIA_SERVER_URL`] has to be here.
pub fn kopia_server_san_names() -> Vec<String> {
    let (name, ns) = (consts::KOPIA_SERVER_NAME, consts::OPERATOR_NS);
    vec![
        format!("{name}.{ns}.svc.cluster.local"),
        format!("{name}.{ns}.svc"),
        name.to_string(),
    ]
}

/// Creates the repository, users and rules in `dir`, once: a marker file ends it, and
/// anything left by a run that was cut short is thrown away first. Running before the
/// server starts, it needs no `kopia server refresh`.
///
/// `acl enable` comes before the first rule. The other way round, kopia installs that
/// rule alone and locks every other login out.
fn setup_script(dir: &str, busybox: &str, kopia: &str) -> String {
    let mut script = format!(
        "set -eu\n\
         if [ -e {dir}/setup-done ]; then exit 0; fi\n\
         {busybox} rm -rf {dir}/repo {dir}/client\n\
         {busybox} mkdir -p {dir}/repo {dir}/client\n\
         {kopia} repository create filesystem --path={dir}/repo \
         --override-username=admin --override-hostname=kopia-server\n\
         {kopia} server acl enable\n"
    );
    for login in KopiaLogin::ALL {
        let (user, password) = (login.user(), login.password());
        script.push_str(&format!(
            "{kopia} server user add {user} --user-password={password}\n"
        ));
        for target in login.granted_targets() {
            script.push_str(&format!(
                "{kopia} server acl add --user={user} --access=FULL --target={target}\n"
            ));
        }
    }
    script.push_str(&format!(": > {dir}/setup-done\n"));
    script
}

/// A kopia server over its own filesystem repository on [`consts::PVC_KOPIA_SERVER`].
/// The container's environment also connects `kubectl exec ... kopia` to that repository
/// as its owner.
pub fn kopia_server_deployment(ns: &str) -> Deployment {
    let env = json!([
        { "name": "HOME", "value": format!("{DATA_DIR}/client") },
        { "name": "KOPIA_PASSWORD", "value": consts::KOPIA_SERVER_REPO_PASSWORD },
        { "name": "KOPIA_CONFIG_PATH", "value": format!("{DATA_DIR}/client/repository.config") },
        { "name": "KOPIA_CACHE_DIRECTORY", "value": format!("{DATA_DIR}/client/cache") },
        { "name": "KOPIA_LOG_DIR", "value": format!("{DATA_DIR}/client/logs") },
        { "name": "KOPIA_CHECK_FOR_UPDATES", "value": "false" },
    ]);
    let data = json!({ "name": "data", "mountPath": DATA_DIR });
    from_json(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": consts::KOPIA_SERVER_NAME, "namespace": ns },
        "spec": {
            "replicas": 1,
            // One server at a time on the PVC.
            "strategy": { "type": "Recreate" },
            "selector": { "matchLabels": { "app": consts::KOPIA_SERVER_NAME } },
            "template": {
                "metadata": { "labels": { "app": consts::KOPIA_SERVER_NAME } },
                "spec": {
                    "terminationGracePeriodSeconds": 5,
                    "securityContext": {
                        "runAsUser": consts::MOVER_UID,
                        "runAsGroup": consts::MOVER_UID,
                        "fsGroup": consts::MOVER_UID,
                    },
                    "initContainers": [{
                        "name": "setup",
                        "image": consts::SLOW_MOVER_IMAGE,
                        // Loaded into the node by the harness; no registry has it.
                        "imagePullPolicy": "Never",
                        "command": [BUSYBOX, "sh", "-c",
                            setup_script(DATA_DIR, BUSYBOX, consts::KOPIA_BIN)],
                        "env": env.clone(),
                        "volumeMounts": [data.clone()],
                    }],
                    "containers": [{
                        "name": consts::KOPIA_SERVER_NAME,
                        "image": consts::SLOW_MOVER_IMAGE,
                        "imagePullPolicy": "Never",
                        // `command` replaces the image's entrypoint, which sleeps first.
                        "command": [
                            consts::KOPIA_BIN,
                            "server",
                            "start",
                            format!("--address=0.0.0.0:{}", consts::KOPIA_SERVER_PORT),
                            format!("--tls-cert-file={TLS_DIR}/{}", consts::KEY_KOPIA_SERVER_CERT),
                            format!("--tls-key-file={TLS_DIR}/{}", consts::KEY_KOPIA_SERVER_KEY),
                            format!(
                                "--server-control-username={}",
                                consts::KOPIA_SERVER_CONTROL_USER
                            ),
                            format!(
                                "--server-control-password={}",
                                consts::KOPIA_SERVER_CONTROL_PASSWORD
                            ),
                        ],
                        "env": env,
                        "ports": [{ "containerPort": consts::KOPIA_SERVER_PORT }],
                        // Every HTTP path needs a login, so ask only whether it listens.
                        "readinessProbe": {
                            "tcpSocket": { "port": consts::KOPIA_SERVER_PORT },
                            "periodSeconds": 2,
                        },
                        "volumeMounts": [
                            data,
                            { "name": "tls", "mountPath": TLS_DIR, "readOnly": true },
                        ],
                    }],
                    "volumes": [
                        {
                            "name": "data",
                            "persistentVolumeClaim": { "claimName": consts::PVC_KOPIA_SERVER },
                        },
                        {
                            "name": "tls",
                            "secret": { "secretName": consts::SECRET_KOPIA_SERVER_TLS },
                        },
                    ],
                },
            },
        },
    }))
}

/// The `Service` in front of [`kopia_server_deployment`].
pub fn kopia_server_service(ns: &str) -> Service {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": consts::KOPIA_SERVER_NAME, "namespace": ns },
        "spec": {
            "selector": { "app": consts::KOPIA_SERVER_NAME },
            "ports": [{
                "name": "https",
                "port": consts::KOPIA_SERVER_PORT,
                "targetPort": consts::KOPIA_SERVER_PORT,
            }],
        },
    }))
}

#[cfg(test)]
mod tests;
