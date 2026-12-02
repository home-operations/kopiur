//! MinIO fixtures: the plain-HTTP and TLS instances, their Services, the TLS
//! certificate minting, and the one-shot bucket-creation Pods.

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Pod, Service};
use serde_json::json;

use super::from_json;
use crate::consts;

/// A single-pod, HTTP-only MinIO `Deployment`. `IfNotPresent` because the image
/// is preloaded into the node (a slow docker.io pull otherwise times out the
/// rollout). A readiness probe gates the `wait::deployment_ready` the harness does.
pub fn minio_deployment(ns: &str) -> Deployment {
    from_json(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": "minio", "namespace": ns },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": "minio" } },
            "template": {
                "metadata": { "labels": { "app": "minio" } },
                "spec": {
                    "containers": [{
                        "name": "minio",
                        "image": consts::MINIO_IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        "args": ["server", "/data", "--console-address", ":9001"],
                        "env": [
                            { "name": "MINIO_ROOT_USER", "value": consts::MINIO_USER },
                            { "name": "MINIO_ROOT_PASSWORD", "value": consts::MINIO_PASS },
                        ],
                        "ports": [{ "containerPort": 9000 }],
                        "readinessProbe": {
                            "httpGet": { "path": "/minio/health/ready", "port": 9000 },
                            "periodSeconds": 3,
                        },
                    }],
                },
            },
        },
    }))
}

/// The `Service` fronting MinIO on port 9000 (the in-cluster S3 endpoint).
pub fn minio_service(ns: &str) -> Service {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": "minio", "namespace": ns },
        "spec": {
            "selector": { "app": "minio" },
            "ports": [{ "name": "s3", "port": 9000, "targetPort": 9000 }],
        },
    }))
}

/// The DNS SANs the TLS MinIO's leaf certificate must carry. kopia dials the
/// endpoint host verbatim, so the FQDN form ([`consts::MINIO_TLS_ENDPOINT`]'s
/// host) MUST be covered; the short Service forms ride along for any in-cluster
/// client (the `mc` bucket pod) that prefers them.
pub fn minio_tls_san_names() -> Vec<String> {
    vec![
        "minio-tls.kopiur-e2e.svc.cluster.local".to_string(),
        "minio-tls.kopiur-e2e.svc".to_string(),
        "minio-tls".to_string(),
    ]
}

/// Throwaway TLS material for the TLS MinIO fixture: a private CA plus a leaf
/// serving cert/key signed by it, all PEM. Minted fresh at test runtime.
#[derive(Debug, Clone)]
pub struct MinioTlsCerts {
    /// CA certificate PEM — what lands in the `minio-ca` ConfigMap's `ca.crt`
    /// key and must reach kopia as `--root-ca-pem-base64`.
    pub ca_pem: String,
    /// Leaf certificate PEM (MinIO's `public.crt`), SANs from
    /// [`minio_tls_san_names`].
    pub cert_pem: String,
    /// Leaf private key PEM (MinIO's `private.key`).
    pub key_pem: String,
}

/// Mint the [`MinioTlsCerts`] with `rcgen` (pure — no IO, no cluster). Mirrors
/// `crates/controller/src/webhook_tls.rs`: a self-signed CA, then a ServerAuth
/// leaf signed by an `Issuer` reloaded from the CA PEM. rcgen's default validity
/// window (1975–4096) is fine for a throwaway e2e cert.
pub fn mint_minio_tls_certs() -> Result<MinioTlsCerts, rcgen::Error> {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose,
    };

    let ca_key = KeyPair::generate()?;
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "kopiur-e2e-minio-ca");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let ca_cert = ca_params.self_signed(&ca_key)?;
    let ca_pem = ca_cert.pem();

    let issuer = Issuer::from_ca_cert_pem(&ca_pem, ca_key)?;
    let leaf_key = KeyPair::generate()?;
    // `new` populates `subject_alt_names` with a DnsName SAN per entry.
    let mut leaf_params = CertificateParams::new(minio_tls_san_names())?;
    leaf_params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer)?;

    Ok(MinioTlsCerts {
        ca_pem,
        cert_pem: leaf_cert.pem(),
        key_pem: leaf_key.serialize_pem(),
    })
}

/// A single-pod **HTTPS** MinIO `Deployment` (`minio-tls`) serving with the
/// private-CA leaf from [`consts::SECRET_MINIO_TLS_CERTS`]. Same preloaded
/// [`consts::MINIO_IMAGE`] as the plain instance.
///
/// MinIO tries to create a `CAs/` subdirectory under its `--certs-dir`, and a
/// Secret projection is a read-only mount — so the Secret is mounted at a
/// staging path and an initContainer (the MinIO image itself, which ships `sh`
/// and `cp`) copies the two files into a writable emptyDir mounted at `/certs`.
/// Readiness is an HTTPS `httpGet` (the kubelet probe skips cert verification).
pub fn minio_tls_deployment(ns: &str) -> Deployment {
    from_json(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": "minio-tls", "namespace": ns },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": "minio-tls" } },
            "template": {
                "metadata": { "labels": { "app": "minio-tls" } },
                "spec": {
                    "initContainers": [{
                        "name": "copy-certs",
                        "image": consts::MINIO_IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["sh", "-c", format!(
                            "cp /certs-src/{crt} /certs-src/{key} /certs/ && mkdir -p /certs/CAs",
                            crt = consts::KEY_MINIO_TLS_PUBLIC,
                            key = consts::KEY_MINIO_TLS_PRIVATE,
                        )],
                        "volumeMounts": [
                            { "name": "certs-src", "mountPath": "/certs-src", "readOnly": true },
                            { "name": "certs", "mountPath": "/certs" },
                        ],
                    }],
                    "containers": [{
                        "name": "minio",
                        "image": consts::MINIO_IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        "args": ["server", "/data", "--certs-dir", "/certs", "--console-address", ":9001"],
                        "env": [
                            { "name": "MINIO_ROOT_USER", "value": consts::MINIO_USER },
                            { "name": "MINIO_ROOT_PASSWORD", "value": consts::MINIO_PASS },
                        ],
                        "ports": [{ "containerPort": 9000 }],
                        "volumeMounts": [{ "name": "certs", "mountPath": "/certs" }],
                        "readinessProbe": {
                            "httpGet": {
                                "path": "/minio/health/ready",
                                "port": 9000,
                                "scheme": "HTTPS",
                            },
                            "periodSeconds": 3,
                        },
                    }],
                    "volumes": [
                        {
                            "name": "certs-src",
                            "secret": { "secretName": consts::SECRET_MINIO_TLS_CERTS },
                        },
                        { "name": "certs", "emptyDir": {} },
                    ],
                },
            },
        },
    }))
}

/// The `Service` fronting the TLS MinIO on port 9000 (the HTTPS S3 endpoint).
pub fn minio_tls_service(ns: &str) -> Service {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": "minio-tls", "namespace": ns },
        "spec": {
            "selector": { "app": "minio-tls" },
            "ports": [{ "name": "s3", "port": 9000, "targetPort": 9000 }],
        },
    }))
}

/// A one-shot `mc` Pod creating [`consts::MINIO_TLS_BUCKET`] on the **TLS**
/// MinIO instance (mirrors [`mc_bucket_pod`], which only ever talks plain HTTP
/// to the other instance's storage). `--insecure` because the throwaway CA is
/// not in the mc image's trust store — the point of the fixture is that the
/// *mover* must trust it via `caBundleRef`, not that `mc` does.
pub fn mc_tls_bucket_pod(ns: &str, name: &str) -> Pod {
    let script = format!(
        "set -e\nuntil mc alias set localtls https://{endpoint} {user} {pass} --insecure >/dev/null 2>&1; \
         do sleep 2; done\n\
         mc mb --insecure --ignore-existing localtls/{bucket}\n",
        endpoint = consts::MINIO_TLS_ENDPOINT,
        user = consts::MINIO_USER,
        pass = consts::MINIO_PASS,
        bucket = consts::MINIO_TLS_BUCKET,
    );
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "restartPolicy": "Never",
            "containers": [{
                "name": "mc",
                "image": consts::MC_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["/bin/sh", "-c", script],
            }],
        },
    }))
}

/// A one-shot `Pod` that creates all [`consts::BUCKETS`] via `mc` (idempotent
/// `mb --ignore-existing`), retrying `mc alias set` until MinIO answers. The
/// harness runs it to completion, then deletes it.
pub fn mc_bucket_pod(ns: &str, name: &str) -> Pod {
    let mut script = format!(
        "set -e\nuntil mc alias set local http://minio:9000 {user} {pass} >/dev/null 2>&1; \
         do sleep 2; done\n",
        user = consts::MINIO_USER,
        pass = consts::MINIO_PASS,
    );
    for bucket in consts::BUCKETS {
        script.push_str(&format!("mc mb --ignore-existing local/{bucket}\n"));
    }
    // Workload-identity scenario: anonymous read-write on exactly this bucket,
    // so kopia's ambient credential chain (no static keys) can reach it in kind.
    script.push_str(&format!(
        "mc anonymous set public local/{}\n",
        consts::WI_BUCKET
    ));
    // S3→S3 replication isolation (#200): two MinIO users, each scoped by an IAM
    // policy to exactly ONE bucket, so a replication mover can only mirror
    // source→destination if it authenticates the `sync-to` write with the
    // DESTINATION user's keys. Built via serde so the policy JSON is well-formed;
    // `|| true` keeps a re-provisioned MinIO from aborting the shared bucket pod.
    let bucket_policy = |bucket: &str| {
        json!({
            "Version": "2012-10-17",
            "Statement": [{
                "Effect": "Allow",
                "Action": ["s3:*"],
                "Resource": [
                    format!("arn:aws:s3:::{bucket}"),
                    format!("arn:aws:s3:::{bucket}/*"),
                ],
            }],
        })
        .to_string()
    };
    for (user, secret, bucket, policy) in [
        (
            consts::S3_REPL_SRC_KEY,
            consts::S3_REPL_SRC_SECRET,
            consts::S3_REPL_SRC_BUCKET,
            "repl-src",
        ),
        (
            consts::S3_REPL_DST_KEY,
            consts::S3_REPL_DST_SECRET,
            consts::S3_REPL_DST_BUCKET,
            "repl-dst",
        ),
    ] {
        script.push_str(&format!(
            "printf '%s' '{json}' > /tmp/{policy}.json\n\
             mc admin user add local {user} {secret} || true\n\
             mc admin policy create local {policy} /tmp/{policy}.json || true\n\
             mc admin policy attach local {policy} --user {user} || true\n",
            json = bucket_policy(bucket),
        ));
    }
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "restartPolicy": "Never",
            "containers": [{
                "name": "mc",
                "image": consts::MC_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["/bin/sh", "-c", script],
            }],
        },
    }))
}
