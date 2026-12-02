//! The non-MinIO fixture servers: SFTP, WebDAV, an HTTP echo, and NFS.

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Service;
use serde_json::json;

use super::from_json;
use crate::consts;

/// An in-cluster SFTP server (atmoz/sftp) for the SFTP-backend e2e. The user +
/// repo subdirectory come from the container args (atmoz `user:pass:::dir`
/// format); the client's authorized public key and the server's fixed host key
/// are mounted from [`consts::SECRET_SFTP_SERVER`] so host-key verification is
/// deterministic. Readiness is a TCP probe (SFTP has no HTTP health endpoint).
pub fn sftp_deployment(ns: &str) -> Deployment {
    let repo_dir = consts::SFTP_PATH.trim_start_matches('/');
    let user_spec = format!(
        "{}:{}:::{}",
        consts::SFTP_USER,
        consts::SFTP_PASSWORD,
        repo_dir
    );
    from_json(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": "sftp", "namespace": ns },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": "sftp" } },
            "template": {
                "metadata": { "labels": { "app": "sftp" } },
                "spec": {
                    "containers": [{
                        "name": "sftp",
                        "image": consts::SFTP_IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        "args": [user_spec],
                        "ports": [{ "containerPort": 22 }],
                        "readinessProbe": {
                            "tcpSocket": { "port": 22 },
                            "periodSeconds": 3,
                        },
                        "volumeMounts": [
                            // atmoz installs every *.pub under .ssh/keys into the
                            // user's authorized_keys at startup.
                            {
                                "name": "client-key",
                                "mountPath": format!("/home/{}/.ssh/keys", consts::SFTP_USER),
                                "readOnly": true,
                            },
                            // A fixed host key so `known_hosts` can be pinned.
                            {
                                "name": "host-key",
                                "mountPath": "/etc/ssh/ssh_host_ed25519_key",
                                "subPath": "ssh_host_ed25519_key",
                                "readOnly": true,
                            },
                            // Startup script that drops the random RSA/ECDSA host
                            // keys so only the pinned ed25519 key is offered.
                            {
                                "name": "sftpd",
                                "mountPath": "/etc/sftp.d",
                                "readOnly": true,
                            },
                        ],
                    }],
                    "volumes": [
                        {
                            "name": "client-key",
                            "secret": {
                                "secretName": consts::SECRET_SFTP_SERVER,
                                "items": [{ "key": consts::KEY_SFTP_AUTHORIZED, "path": "client.pub" }],
                            },
                        },
                        {
                            "name": "host-key",
                            "secret": {
                                "secretName": consts::SECRET_SFTP_SERVER,
                                // 0600 — sshd refuses a group/world-readable host key.
                                "defaultMode": 384,
                                "items": [{
                                    "key": consts::KEY_SFTP_HOST_KEY,
                                    "path": "ssh_host_ed25519_key",
                                    "mode": 384,
                                }],
                            },
                        },
                        {
                            "name": "sftpd",
                            "secret": {
                                "secretName": consts::SECRET_SFTP_SERVER,
                                // 0755 — atmoz only runs /etc/sftp.d/* files that are executable.
                                "items": [{
                                    "key": consts::KEY_SFTP_ONLY_ED25519,
                                    "path": "00-only-ed25519.sh",
                                    "mode": 493,
                                }],
                            },
                        },
                    ],
                },
            },
        },
    }))
}

/// The `Service` fronting the SFTP server on port 22.
pub fn sftp_service(ns: &str) -> Service {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": "sftp", "namespace": ns },
        "spec": {
            "selector": { "app": "sftp" },
            "ports": [{ "name": "sftp", "port": 22, "targetPort": 22 }],
        },
    }))
}

/// An in-cluster WebDAV server (Apache + mod_dav) with HTTP basic auth from env.
/// Readiness is a TCP probe — an unauthenticated HTTP GET returns 401, which a
/// `httpGet` probe would treat as unready.
pub fn webdav_deployment(ns: &str) -> Deployment {
    from_json(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": "webdav", "namespace": ns },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": "webdav" } },
            "template": {
                "metadata": { "labels": { "app": "webdav" } },
                "spec": {
                    "containers": [{
                        "name": "webdav",
                        "image": consts::WEBDAV_IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        "env": [
                            { "name": "AUTH_TYPE", "value": "Basic" },
                            { "name": "USERNAME", "value": consts::WEBDAV_USER },
                            { "name": "PASSWORD", "value": consts::WEBDAV_PASSWORD },
                        ],
                        "ports": [{ "containerPort": 80 }],
                        "readinessProbe": {
                            "tcpSocket": { "port": 80 },
                            "periodSeconds": 3,
                        },
                    }],
                },
            },
        },
    }))
}

/// The `Service` fronting the WebDAV server on port 80.
pub fn webdav_service(ns: &str) -> Service {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": "webdav", "namespace": ns },
        "spec": {
            "selector": { "app": "webdav" },
            "ports": [{ "name": "http", "port": 80, "targetPort": 80 }],
        },
    }))
}

/// An in-cluster HTTP header-echo receiver (`mendhak/http-https-echo`) for the
/// `httpRequest`-hook headers e2e (#290): it logs every request — method, path,
/// and every header — as one JSON object on stdout, so a scenario can PROVE a
/// hook header arrived by reading the pod logs. The echo answers `200` on every
/// path, so a plain `httpGet /` readiness probe is fine here (unlike WebDAV,
/// whose unauthenticated GET is a 401 and needs a TCP probe).
pub fn http_echo_deployment(ns: &str) -> Deployment {
    from_json(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": "http-echo", "namespace": ns },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": "http-echo" } },
            "template": {
                "metadata": { "labels": { "app": "http-echo" } },
                "spec": {
                    "containers": [{
                        "name": "http-echo",
                        "image": consts::HTTP_ECHO_IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        "ports": [{ "containerPort": 8080 }],
                        "readinessProbe": {
                            "httpGet": { "path": "/", "port": 8080 },
                            "periodSeconds": 3,
                        },
                    }],
                },
            },
        },
    }))
}

/// The `Service` fronting the header-echo receiver on port 8080.
pub fn http_echo_service(ns: &str) -> Service {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": "http-echo", "namespace": ns },
        "spec": {
            "selector": { "app": "http-echo" },
            "ports": [{ "name": "http", "port": 8080, "targetPort": 8080 }],
        },
    }))
}

/// The in-cluster NFS server `Deployment` (`obeone/docker-nfs-server`, kernel
/// `nfsd`). Runs **privileged** — it loads `nfsd` and mounts the nfsd/rpc_pipefs
/// filesystems inside the container — and exports [`consts::NFS_EXPORT_PATH`]
/// read-write with `fsid=0` (the NFSv4 root). We serve **NFSv4 only**
/// (`NFS_DISABLE_VERSION_3=1`), so a client mounts the export at `/`
/// ([`consts::NFS_MOUNT_PATH`]) and only port 2049 is needed.
///
/// The export is backed by a **memory-medium** `emptyDir` (tmpfs) so each fresh
/// server starts clean (a reused server keeps prior repo/snapshot state, which
/// the tests tolerate). tmpfs is load-bearing, not an optimization: Ganesha's
/// VFS FSAL resolves the export root with `name_to_handle_at(2)`, which a default
/// (disk-backed) `emptyDir` cannot service when the node's backing store is
/// overlayfs — Ganesha then logs `init_export_root ... FSAL_ERROR=(Operation not
/// supported,95)`, never binds 2049, and every mover NFS mount fails with
/// `exit status 32`. tmpfs implements the exportfs file-handle ops, so the
/// export root resolves and the server listens. An init container `chmod 0777`s
/// it so the non-root mover (uid [`consts::MOVER_UID`]) can write the repo —
/// `no_root_squash` alone is not enough because the mover does not run as root.
/// The mover mounts this export inline (no PVC) as the filesystem repo volume or
/// as an NFS backup source.
pub fn nfs_deployment(ns: &str) -> Deployment {
    from_json(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": "nfs", "namespace": ns },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": "nfs" } },
            "template": {
                "metadata": { "labels": { "app": "nfs" } },
                "spec": {
                    // Make the exported emptyDir world-writable before Ganesha
                    // starts so the non-root mover can create the kopia repo under it.
                    "initContainers": [{
                        "name": "chmod-export",
                        "image": consts::NFS_IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        // Each NFS consumer gets its OWN `0777` subtree — `repo` for
                        // the plain repository, `source` for the snapshot source — so
                        // none mounts the bare pseudo-root. That matters because the
                        // `grouprepo` subdir (below) is owned `root:NFS_REPO_GID` mode
                        // 2770 (group rwx, setgid, others NONE) — writable ONLY by a
                        // process carrying NFS_REPO_GID as a supplemental group, never
                        // by the bare mover uid. kopia's `repository create` /
                        // `snapshot create` recurse into every child of their path, so
                        // a repo/source rooted at `/` would trip on `grouprepo` with
                        // `permission denied`; isolated subtrees keep them clear of it.
                        // `grouprepo` proves the shared-group recipe (and that fsGroup
                        // wouldn't have helped — it's a no-op on NFS).
                        "command": ["sh", "-c", format!(
                            "chmod 0777 {export} \
                             && mkdir -p {export}{repo} && chmod 0777 {export}{repo} \
                             && mkdir -p {export}{src} && chmod 0777 {export}{src} \
                             && mkdir -p {export}{grp} && chown 0:{gid} {export}{grp} && chmod 2770 {export}{grp}",
                            export = consts::NFS_EXPORT_PATH,
                            repo = consts::NFS_REPO_PATH,
                            src = consts::NFS_SOURCE_PATH,
                            grp = consts::NFS_GROUP_REPO_PATH,
                            gid = consts::NFS_REPO_GID,
                        )],
                        "volumeMounts": [{ "name": "export", "mountPath": consts::NFS_EXPORT_PATH }],
                    }],
                    "containers": [{
                        "name": "nfs",
                        "image": consts::NFS_IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        // Force NFSv4 NUMERIC owner handling. The image's entrypoint
                        // (`/opt/start_nfs.sh`) hardcodes `NFSV4 { Graceless = …; }` with no
                        // id-mapping options, so Ganesha tries to resolve owners as
                        // `user@domain`; with no shared idmap domain, every container uid/gid
                        // (0, the mover uid, the shared gid) maps to `nobody`/anon and the
                        // server then honors ONLY the `others` permission bits — so a 0777
                        // export works but the group-restricted `grouprepo` (and even a
                        // mover-owned dir) is unwritable (`EROFS`/anon-squash), failing the
                        // shared-group test. `Only_Numeric_Owners`/`Allow_Numeric_Owners` make
                        // Ganesha pass the numeric ids straight through (AUTH_SYS already sends
                        // them), so owner/group perms apply. We sed the single NFSV4 line and
                        // exec the original entrypoint, keeping all its rpc/dbus/config setup.
                        "command": ["/bin/bash", "-c"],
                        "args": ["sed -i '/^NFSV4 {/ s/; }$/; Allow_Numeric_Owners = true; Only_Numeric_Owners = true; }/' /opt/start_nfs.sh && exec /opt/start_nfs.sh"],
                        // Userspace NFS-Ganesha: no kernel nfsd module, so no
                        // `privileged` — just the two capabilities the image needs to
                        // bind/mount in its own namespace (per its docs).
                        "securityContext": {
                            "capabilities": { "add": ["SYS_ADMIN", "DAC_READ_SEARCH"] },
                        },
                        "env": [
                            // Export the emptyDir at the NFSv4 pseudo-root `/` (so
                            // clients mount NFS_MOUNT_PATH = "/"), NFSv4 only.
                            // No_Root_Squash + the init chmod let the non-root mover
                            // write under the export.
                            { "name": "EXPORT_PATH", "value": consts::NFS_EXPORT_PATH },
                            { "name": "PSEUDO_PATH", "value": "/" },
                            { "name": "PROTOCOLS", "value": "4" },
                            { "name": "SQUASH_MODE", "value": "No_Root_Squash" },
                        ],
                        "ports": [{ "name": "nfs", "containerPort": 2049 }],
                        "volumeMounts": [{ "name": "export", "mountPath": consts::NFS_EXPORT_PATH }],
                        "readinessProbe": {
                            "tcpSocket": { "port": 2049 },
                            "periodSeconds": 3,
                        },
                    }],
                    // tmpfs (memory medium): the VFS FSAL needs file-handle
                    // support (`name_to_handle_at`) on the export root, which an
                    // overlayfs-backed emptyDir does not provide — see the doc
                    // comment above. sizeLimit bounds the throwaway repo.
                    "volumes": [{ "name": "export", "emptyDir": { "medium": "Memory", "sizeLimit": "512Mi" } }],
                },
            },
        },
    }))
}

/// The `Service` fronting the NFSv4 server (nfsd on 2049 only — v3 is disabled,
/// so there is no rpcbind/mountd to expose).
pub fn nfs_service(ns: &str) -> Service {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": { "name": "nfs", "namespace": ns },
        "spec": {
            "selector": { "app": "nfs" },
            "ports": [{ "name": "nfs", "port": 2049, "targetPort": 2049 }],
        },
    }))
}
