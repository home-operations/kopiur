use super::*;
use crate::consts;
use serde_json::Value;

/// Re-serialize a typed object to JSON so assertions read the API field names
/// (the way the cluster sees them), independent of k8s-openapi's Rust idents.
fn val<T: serde::Serialize>(o: &T) -> Value {
    serde_json::to_value(o).unwrap()
}

#[test]
fn hostpath_pv_has_path_rwo_and_empty_storage_class() {
    let pv = hostpath_pv(consts::PV_REPO, consts::HOSTPATH_REPO, "1Gi");
    let v = val(&pv);
    assert_eq!(v.pointer("/metadata/name").unwrap(), consts::PV_REPO);
    assert_eq!(
        v.pointer("/spec/hostPath/path").unwrap(),
        consts::HOSTPATH_REPO
    );
    assert_eq!(v.pointer("/spec/hostPath/type").unwrap(), "Directory");
    assert_eq!(v.pointer("/spec/accessModes/0").unwrap(), "ReadWriteOnce");
    // "" keeps a dynamic provisioner from hijacking the static binding.
    assert_eq!(v.pointer("/spec/storageClassName").unwrap(), "");
    assert_eq!(v.pointer("/spec/capacity/storage").unwrap(), "1Gi");
}

#[test]
fn static_pvc_binds_named_volume() {
    let pvc = static_pvc(
        consts::OPERATOR_NS,
        consts::PVC_REPO,
        consts::PV_REPO,
        "1Gi",
    );
    let v = val(&pvc);
    assert_eq!(
        v.pointer("/metadata/namespace").unwrap(),
        consts::OPERATOR_NS
    );
    assert_eq!(v.pointer("/spec/volumeName").unwrap(), consts::PV_REPO);
    assert_eq!(v.pointer("/spec/storageClassName").unwrap(), "");
    assert_eq!(
        v.pointer("/spec/resources/requests/storage").unwrap(),
        "1Gi"
    );
}

#[test]
fn dynamic_pvc_omits_volume_and_storage_class() {
    let pvc = dynamic_pvc(consts::OPERATOR_NS, consts::PVC_DST, "1Gi");
    let v = val(&pvc);
    assert!(v.pointer("/spec/volumeName").is_none());
    assert!(v.pointer("/spec/storageClassName").is_none());
    assert_eq!(
        v.pointer("/spec/resources/requests/storage").unwrap(),
        "1Gi"
    );
}

/// `ensure_namespace` / `apply_secret` build their objects here: the namespace
/// must carry its name, and the Secret its name + namespace (server-side apply
/// keys the patch on `metadata.name` inside the namespaced `Api`).
#[test]
fn namespace_and_secret_carry_identity_for_lib_helpers() {
    let ns = val(&namespace("kopiur-e2e-xns"));
    assert_eq!(ns.pointer("/kind").unwrap(), "Namespace");
    assert_eq!(ns.pointer("/metadata/name").unwrap(), "kopiur-e2e-xns");
    let sec = val(&opaque_secret("app-ns", "creds", &[("K", "v")]));
    assert_eq!(sec.pointer("/metadata/name").unwrap(), "creds");
    assert_eq!(sec.pointer("/metadata/namespace").unwrap(), "app-ns");
    assert_eq!(sec.pointer("/stringData/K").unwrap(), "v");
}

#[test]
fn opaque_secret_carries_string_data() {
    let sec = opaque_secret(
        consts::OPERATOR_NS,
        consts::SECRET_S3_CREDS,
        &[
            (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD),
            (consts::KEY_AWS_ACCESS_KEY_ID, consts::MINIO_USER),
        ],
    );
    let v = val(&sec);
    assert_eq!(v.pointer("/type").unwrap(), "Opaque");
    assert_eq!(
        v.pointer("/stringData/KOPIA_PASSWORD").unwrap(),
        consts::KOPIA_PASSWORD
    );
    assert_eq!(
        v.pointer("/stringData/AWS_ACCESS_KEY_ID").unwrap(),
        consts::MINIO_USER
    );
}

#[test]
fn minio_deployment_pulls_ifnotpresent_and_exposes_9000() {
    let d = minio_deployment(consts::OPERATOR_NS);
    let v = val(&d);
    let c = v
        .pointer("/spec/template/spec/containers/0")
        .expect("container");
    assert_eq!(c.pointer("/image").unwrap(), consts::MINIO_IMAGE);
    assert_eq!(c.pointer("/imagePullPolicy").unwrap(), "IfNotPresent");
    assert_eq!(c.pointer("/ports/0/containerPort").unwrap(), 9000);
    assert_eq!(
        c.pointer("/readinessProbe/httpGet/path").unwrap(),
        "/minio/health/ready"
    );
}

#[test]
fn minio_service_targets_9000() {
    let s = minio_service(consts::OPERATOR_NS);
    let v = val(&s);
    assert_eq!(v.pointer("/spec/ports/0/port").unwrap(), 9000);
    assert_eq!(v.pointer("/spec/selector/app").unwrap(), "minio");
}

#[test]
fn config_map_carries_data() {
    let cm = config_map(
        consts::OPERATOR_NS,
        consts::CM_MINIO_CA,
        &[("ca.crt", "PEM")],
    );
    let v = val(&cm);
    assert_eq!(v.pointer("/metadata/name").unwrap(), consts::CM_MINIO_CA);
    assert_eq!(
        v.pointer("/metadata/namespace").unwrap(),
        consts::OPERATOR_NS
    );
    assert_eq!(v.pointer("/data/ca.crt").unwrap(), "PEM");
}

#[test]
fn minio_tls_san_names_cover_the_endpoint_host() {
    let sans = minio_tls_san_names();
    // kopia dials the endpoint host verbatim — the FQDN SAN is load-bearing.
    let host = consts::MINIO_TLS_ENDPOINT
        .split(':')
        .next()
        .expect("endpoint has a host");
    assert!(
        sans.iter().any(|s| s == host),
        "leaf SANs {sans:?} must cover the dialed endpoint host {host}"
    );
    assert!(sans.iter().any(|s| s == "minio-tls.kopiur-e2e.svc"));
    assert!(sans.iter().any(|s| s == "minio-tls"));
}

#[test]
fn mint_minio_tls_certs_yields_distinct_pem_material() {
    let certs = mint_minio_tls_certs().expect("mint CA + leaf");
    assert!(certs.ca_pem.starts_with("-----BEGIN CERTIFICATE-----"));
    assert!(certs.cert_pem.starts_with("-----BEGIN CERTIFICATE-----"));
    assert!(certs.key_pem.contains("PRIVATE KEY"));
    assert_ne!(certs.ca_pem, certs.cert_pem, "leaf must not BE the CA");
}

#[test]
fn minio_tls_deployment_serves_https_from_a_writable_certs_dir() {
    let d = minio_tls_deployment(consts::OPERATOR_NS);
    let v = val(&d);
    let c = v
        .pointer("/spec/template/spec/containers/0")
        .expect("container");
    assert_eq!(c.pointer("/image").unwrap(), consts::MINIO_IMAGE);
    assert_eq!(c.pointer("/imagePullPolicy").unwrap(), "IfNotPresent");
    // `--certs-dir /certs` points MinIO at the writable emptyDir copy.
    let args: Vec<&str> = c
        .pointer("/args")
        .and_then(|a| a.as_array())
        .unwrap()
        .iter()
        .filter_map(|a| a.as_str())
        .collect();
    assert_eq!(
        args,
        vec![
            "server",
            "/data",
            "--certs-dir",
            "/certs",
            "--console-address",
            ":9001"
        ]
    );
    // The probe must be HTTPS — an HTTP GET against a TLS listener never readies.
    assert_eq!(
        c.pointer("/readinessProbe/httpGet/scheme").unwrap(),
        "HTTPS"
    );
    assert_eq!(
        c.pointer("/readinessProbe/httpGet/path").unwrap(),
        "/minio/health/ready"
    );
    assert_eq!(c.pointer("/readinessProbe/httpGet/port").unwrap(), 9000);
    // The Secret projection is read-only and MinIO creates `CAs/` under the
    // certs dir, so the init container must copy BOTH fixed-name files into
    // the emptyDir the server actually reads.
    let init = v
        .pointer("/spec/template/spec/initContainers/0")
        .expect("copy-certs init container");
    assert_eq!(init.pointer("/image").unwrap(), consts::MINIO_IMAGE);
    let copy = init
        .pointer("/command/2")
        .and_then(|s| s.as_str())
        .unwrap_or_default();
    assert!(
        copy.contains(consts::KEY_MINIO_TLS_PUBLIC)
            && copy.contains(consts::KEY_MINIO_TLS_PRIVATE)
            && copy.contains("/certs/"),
        "init container must copy public.crt + private.key into /certs, got: {copy}"
    );
    // MinIO's REQUIRED file names come from the Secret's key names verbatim.
    assert_eq!(consts::KEY_MINIO_TLS_PUBLIC, "public.crt");
    assert_eq!(consts::KEY_MINIO_TLS_PRIVATE, "private.key");
    let secret_vol = v
        .pointer("/spec/template/spec/volumes/0")
        .expect("certs-src volume");
    assert_eq!(
        secret_vol.pointer("/secret/secretName").unwrap(),
        consts::SECRET_MINIO_TLS_CERTS
    );
}

#[test]
fn minio_tls_service_targets_9000() {
    let s = minio_tls_service(consts::OPERATOR_NS);
    let v = val(&s);
    assert_eq!(v.pointer("/spec/ports/0/port").unwrap(), 9000);
    assert_eq!(v.pointer("/spec/selector/app").unwrap(), "minio-tls");
}

#[test]
fn mc_tls_bucket_pod_dials_https_and_creates_the_tls_bucket() {
    let p = mc_tls_bucket_pod(consts::OPERATOR_NS, "mc-mkbucket-tls");
    let v = val(&p);
    assert_eq!(v.pointer("/spec/restartPolicy").unwrap(), "Never");
    let script = v
        .pointer("/spec/containers/0/command/2")
        .unwrap()
        .as_str()
        .unwrap();
    // HTTPS against the TLS instance, with --insecure (the throwaway CA is
    // not in mc's trust store — trusting it is the MOVER's job in the test).
    assert!(
        script.contains(&format!("https://{}", consts::MINIO_TLS_ENDPOINT)),
        "mc must dial the TLS endpoint over https, got: {script}"
    );
    assert!(script.contains("--insecure"));
    assert!(script.contains(&format!(
        "mc mb --insecure --ignore-existing localtls/{}",
        consts::MINIO_TLS_BUCKET
    )));
}

#[test]
fn sftp_deployment_pins_host_key_0600_and_passes_user_spec() {
    let d = sftp_deployment(consts::OPERATOR_NS);
    let v = val(&d);
    let c = v
        .pointer("/spec/template/spec/containers/0")
        .expect("container");
    assert_eq!(c.pointer("/image").unwrap(), consts::SFTP_IMAGE);
    // atmoz user spec: user:pass:::dir (dir = repo path without leading slash).
    assert_eq!(
        c.pointer("/args/0").unwrap(),
        &serde_json::json!(format!(
            "{}:{}:::kopia",
            consts::SFTP_USER,
            consts::SFTP_PASSWORD
        ))
    );
    assert_eq!(c.pointer("/readinessProbe/tcpSocket/port").unwrap(), 22);
    // The host key must be mounted 0600 (decimal 384) or sshd ignores it.
    let host_vol = v
        .pointer("/spec/template/spec/volumes/1")
        .expect("host-key volume");
    assert_eq!(host_vol.pointer("/secret/items/0/mode").unwrap(), 384);
    assert_eq!(
        host_vol.pointer("/secret/secretName").unwrap(),
        consts::SECRET_SFTP_SERVER
    );
}

#[test]
fn webdav_deployment_sets_basic_auth_and_tcp_probe() {
    let d = webdav_deployment(consts::OPERATOR_NS);
    let v = val(&d);
    let c = v
        .pointer("/spec/template/spec/containers/0")
        .expect("container");
    assert_eq!(c.pointer("/image").unwrap(), consts::WEBDAV_IMAGE);
    assert_eq!(c.pointer("/readinessProbe/tcpSocket/port").unwrap(), 80);
    let env = c.pointer("/env").unwrap().as_array().unwrap();
    // USERNAME/PASSWORD/AUTH_TYPE are present for basic auth.
    let names: Vec<&str> = env
        .iter()
        .filter_map(|e| e.get("name").and_then(|n| n.as_str()))
        .collect();
    assert!(names.contains(&"USERNAME") && names.contains(&"PASSWORD"));
}

#[test]
fn http_echo_deployment_sets_image_and_httpget_probe_on_8080() {
    let d = http_echo_deployment(consts::OPERATOR_NS);
    let v = val(&d);
    let c = v
        .pointer("/spec/template/spec/containers/0")
        .expect("container");
    assert_eq!(c.pointer("/image").unwrap(), consts::HTTP_ECHO_IMAGE);
    assert_eq!(c.pointer("/ports/0/containerPort").unwrap(), 8080);
    // The echo answers 200 on every path, so a plain httpGet / probe is fine.
    assert_eq!(c.pointer("/readinessProbe/httpGet/port").unwrap(), 8080);
    assert_eq!(c.pointer("/readinessProbe/httpGet/path").unwrap(), "/");
}

#[test]
fn http_echo_service_targets_8080() {
    let s = http_echo_service(consts::OPERATOR_NS);
    let v = val(&s);
    assert_eq!(v.pointer("/spec/ports/0/port").unwrap(), 8080);
    assert_eq!(v.pointer("/spec/ports/0/targetPort").unwrap(), 8080);
    assert_eq!(v.pointer("/spec/selector/app").unwrap(), "http-echo");
}

#[test]
fn nfs_deployment_is_userspace_ganesha_exporting_v4_with_probe() {
    let d = nfs_deployment(consts::OPERATOR_NS);
    let v = val(&d);
    let c = v
        .pointer("/spec/template/spec/containers/0")
        .expect("container");
    assert_eq!(c.pointer("/image").unwrap(), consts::NFS_IMAGE);
    // Userspace Ganesha: NOT privileged — just SYS_ADMIN + DAC_READ_SEARCH.
    assert!(
        c.pointer("/securityContext/privileged").is_none(),
        "userspace Ganesha must not need privileged"
    );
    let caps: Vec<String> = c
        .pointer("/securityContext/capabilities/add")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        caps.contains(&"SYS_ADMIN".to_string()) && caps.contains(&"DAC_READ_SEARCH".to_string())
    );
    // Readiness gates on 2049, so the server is up before a mover mounts.
    assert_eq!(c.pointer("/readinessProbe/tcpSocket/port").unwrap(), 2049);
    // The export dir is mounted (backed by an emptyDir on the pod).
    assert_eq!(
        c.pointer("/volumeMounts/0/mountPath").unwrap(),
        consts::NFS_EXPORT_PATH
    );
    // The export MUST be a memory-medium emptyDir (tmpfs): the VFS FSAL
    // resolves the export root with name_to_handle_at, which an overlayfs
    // emptyDir cannot service (Ganesha then never binds 2049 and every NFS
    // mount fails with `exit status 32`). Regression guard for that bug.
    assert_eq!(
        v.pointer("/spec/template/spec/volumes/0/emptyDir/medium")
            .and_then(|m| m.as_str()),
        Some("Memory"),
        "NFS export must be tmpfs-backed so Ganesha's VFS FSAL can resolve the export root"
    );
    // Ganesha export config via env: export the dir at the NFSv4 pseudo-root.
    let env: Vec<(String, String)> = c
        .pointer("/env")
        .and_then(|e| e.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    Some((
                        e.get("name")?.as_str()?.into(),
                        e.get("value")?.as_str()?.into(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let get = |k: &str| {
        env.iter()
            .find(|(n, _)| n == k)
            .map(|(_, val)| val.as_str())
    };
    assert_eq!(get("EXPORT_PATH"), Some(consts::NFS_EXPORT_PATH));
    assert_eq!(get("PSEUDO_PATH"), Some("/"));
    assert_eq!(get("PROTOCOLS"), Some("4"));
    // An init container makes the export world-writable for the non-root mover.
    assert!(
        v.pointer("/spec/template/spec/initContainers/0/command")
            .is_some()
    );
    // Regression guard: the entrypoint wrapper MUST inject NFSv4 numeric-owner
    // handling. Without it, Ganesha resolves owners as `user@domain`, every
    // container uid/gid maps to anon, and only world-writable exports work — the
    // group-restricted `grouprepo` is unwritable (`EROFS`) and the shared-group
    // test fails. Verified end-to-end: `Only_Numeric_Owners` makes group writes work.
    let args = c
        .pointer("/args/0")
        .and_then(|a| a.as_str())
        .unwrap_or_default();
    assert!(
        args.contains("Only_Numeric_Owners = true")
            && args.contains("Allow_Numeric_Owners = true")
            && args.contains("/opt/start_nfs.sh"),
        "nfs server must inject numeric-owner NFSv4 config and exec the original entrypoint; got: {args}"
    );
}

#[test]
fn nfs_service_exposes_only_nfsd_2049() {
    let s = nfs_service(consts::OPERATOR_NS);
    let v = val(&s);
    let ports: Vec<i64> = v
        .pointer("/spec/ports")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p.get("port").and_then(|n| n.as_i64()))
        .collect();
    // NFSv4-only: just 2049, no mountd/rpcbind.
    assert_eq!(ports, vec![2049]);
}

#[test]
fn mc_bucket_pod_creates_every_bucket_and_never_restarts() {
    let p = mc_bucket_pod(consts::OPERATOR_NS, "mc-mkbucket");
    let v = val(&p);
    assert_eq!(v.pointer("/spec/restartPolicy").unwrap(), "Never");
    let script = v
        .pointer("/spec/containers/0/command/2")
        .unwrap()
        .as_str()
        .unwrap();
    for bucket in consts::BUCKETS {
        assert!(
            script.contains(&format!("local/{bucket}")),
            "script missing bucket {bucket}"
        );
    }
    assert!(script.contains("--ignore-existing"));
    // The anonymous policy is scoped to exactly the workload-identity bucket.
    assert!(
        script.contains(&format!(
            "mc anonymous set public local/{}",
            consts::WI_BUCKET
        )),
        "script missing the workload-identity anonymous policy"
    );
    assert_eq!(
        script.matches("mc anonymous").count(),
        1,
        "anonymous access must apply to ONE bucket only"
    );
}

#[test]
fn minio_user_steps_revoke_and_grant_only_the_named_user() {
    let create = minio_user_script("u1", MinioUserOp::Create { secret: "s1" });
    assert!(create.contains("mc admin user add local u1 s1"), "{create}");
    assert!(
        create.contains("policy attach local readwrite --user u1"),
        "{create}"
    );
    let revoke = minio_user_script("u1", MinioUserOp::Revoke);
    assert!(
        revoke.ends_with("mc admin policy detach local readwrite --user u1"),
        "{revoke}"
    );
    // Re-granting an already-attached policy is the goal state, not an error.
    let grant = minio_user_script("u1", MinioUserOp::Grant);
    assert!(grant.contains("readwrite --user u1 || true"), "{grant}");
    for script in [&create, &revoke, &grant] {
        assert!(script.starts_with("mc alias set local http://"), "{script}");
    }
}
