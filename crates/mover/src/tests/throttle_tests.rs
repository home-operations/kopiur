use super::*;

fn full_throttle() -> ThrottleSpec {
    ThrottleSpec {
        upload_bytes_per_second: Some(1_000),
        download_bytes_per_second: Some(2_000),
        read_ops_per_second: Some(3),
        write_ops_per_second: Some(4),
    }
}

/// An empty throttle must not spawn kopia at all: the common case (no
/// `moverDefaults.throttle`) now runs on EVERY connect, so a wasted
/// subprocess per connect would be the cost of the fix.
#[tokio::test]
async fn empty_throttle_never_invokes_kopia() {
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("invoked");
    let s = shim(&format!(
        "#!/bin/sh\ntouch \"{}\"\nexit 0\n",
        marker.display()
    ));
    apply_repository_throttle(&s.session(), &ThrottleSpec::default())
        .await
        .expect("an empty throttle is a no-op");
    assert!(
        !marker.exists(),
        "an empty throttle must not spawn a kopia process"
    );
}

/// Every configured limit reaches kopia's argv. The controller resolves
/// all four knobs; dropping one on the floor here would be #374 again,
/// one field at a time.
#[tokio::test]
async fn every_limit_reaches_kopia_argv() {
    let argv_dir = tempfile::tempdir().unwrap();
    let argv = argv_dir.path().join("argv");
    let s = shim(&format!(
        "#!/bin/sh\necho \"$*\" > \"{}\"\nexit 0\n",
        argv.display()
    ));
    apply_repository_throttle(&s.session(), &full_throttle())
        .await
        .expect("throttle set succeeds");
    let recorded = std::fs::read_to_string(&argv).expect("the shim recorded its argv");
    for expected in [
        "repository throttle set",
        "--upload-bytes-per-second 1000",
        "--download-bytes-per-second 2000",
        "--read-requests-per-second 3",
        "--write-requests-per-second 4",
    ] {
        assert!(
            recorded.contains(expected),
            "kopia argv must carry `{expected}`; got: {recorded}"
        );
    }
}

/// A throttle kopia refused is TERMINAL and labeled `ThrottleSet` — the
/// run must not continue uncapped over the link the user capped, and the
/// persisted failure must name the invocation that failed rather than
/// the connect that preceded it.
#[tokio::test]
async fn a_refused_throttle_is_terminal_and_labeled() {
    let s = shim("#!/bin/sh\necho 'nope' >&2\nexit 1\n");
    let err = apply_repository_throttle(&s.session(), &full_throttle())
        .await
        .expect_err("a failing throttle set must surface");
    assert!(
        matches!(
            err,
            MoverError::Kopia {
                op: KopiaOp::ThrottleSet,
                ..
            }
        ),
        "expected a ThrottleSet kopia failure, got {err:?}"
    );
}

/// The kopia argv of `open_and_throttle(.., access)`, recorded by a shim.
async fn connect_argv(access: RepositoryAccess) -> String {
    let argv_dir = tempfile::tempdir().unwrap();
    let argv = argv_dir.path().join("argv");
    let s = shim(&format!(
        "#!/bin/sh\necho \"$*\" >> \"{}\"\nexit 0\n",
        argv.display()
    ));
    let connect = ConnectSpec::Filesystem {
        path: "/repo".into(),
    };
    if open_and_throttle(
        &s.client(),
        &connect,
        kopiur_kopia::CacheTuning::default(),
        &ThrottleSpec::default(),
        access,
    )
    .await
    .is_err()
    {
        panic!("the shim accepts every connect");
    }
    std::fs::read_to_string(&argv).expect("the shim recorded its argv")
}

/// The populator-fanout flake, from the mover side: a restore reads a
/// filesystem repository through a READ-ONLY mount, so its connect must
/// be `--readonly` — or kopia auto-compacts the manifest set on load
/// (16+ contents), the write hits the read-only mount, and the restore
/// fails `read-only file system`. The generic arm hands a restore
/// `RestoreOp::REPOSITORY_ACCESS`; this pins that the funnel turns it
/// into kopia's flag, and that read-write flows do not get it.
#[tokio::test]
async fn a_read_only_access_connects_readonly_and_a_read_write_one_does_not() {
    assert_eq!(RestoreOp::REPOSITORY_ACCESS, RepositoryAccess::ReadOnly);
    let restore = connect_argv(RestoreOp::REPOSITORY_ACCESS).await;
    assert!(
        restore.starts_with("repository connect filesystem") && restore.contains("--readonly"),
        "a restore must connect --readonly; got: {restore}"
    );
    let snapshot = connect_argv(RepositoryAccess::ReadWrite).await;
    assert!(
        snapshot.starts_with("repository connect filesystem") && !snapshot.contains("--readonly"),
        "a read-write flow must not connect --readonly; got: {snapshot}"
    );
}

/// The writers must stay writers. A snapshot, a (batch) delete and a pin
/// all write manifests, so the generic arm must connect them read-write.
/// On a `--readonly` connection kopia refuses the write, and a
/// `Snapshot` would hang on its cleanup finalizer forever. This drives
/// each one's REAL access, `Operation::repository_access`, through the
/// funnel and reads the argv kopia receives.
#[tokio::test]
async fn writer_operations_connect_read_write_through_the_generic_arm() {
    let anchor = serde_json::json!({ "sourcePath": "/pvc/db" });
    for wire in [
        serde_json::json!({ "snapshot": { "sourcePath": "/data" } }),
        serde_json::json!({ "snapshotDelete": { "snapshotId": "k1", "anchor": anchor } }),
        serde_json::json!({ "snapshotDeleteBatch": { "items": [
                    { "snapshotId": "k1", "anchor": anchor }
                ] } }),
        serde_json::json!({ "snapshotPin": { "snapshotId": "k1", "pin": true, "anchor": anchor } }),
    ] {
        let op: Operation = serde_json::from_value(wire).expect("fixture decodes");
        let argv = connect_argv(op.repository_access()).await;
        assert!(
            argv.starts_with("repository connect filesystem") && !argv.contains("--readonly"),
            "{} must connect read-write; got: {argv}",
            op.kind_str()
        );
    }
}

/// Every source file of the mover BINARY — `main.rs` plus every module it
/// declares (today only `flow`, where the operation handlers live) — for the
/// source-level ratchet below. `include_str!` is relative to this file, so
/// `../<path>` is exactly the module whose flows are being policed.
/// `binary_sources_lists_every_flow_file` fails when a new file is added to any
/// module `main.rs` declares (or a new `src/<x>.rs` module is declared) without
/// being listed here, so the ratchet cannot be dodged by putting a connect in a
/// new module.
const BINARY_SOURCES: &[(&str, &str)] = &[
    ("flow.rs", include_str!("../flow.rs")),
    ("flow/bootstrap.rs", include_str!("../flow/bootstrap.rs")),
    (
        "flow/bootstrap/init.rs",
        include_str!("../flow/bootstrap/init.rs"),
    ),
    (
        "flow/bootstrap/observe.rs",
        include_str!("../flow/bootstrap/observe.rs"),
    ),
    (
        "flow/bootstrap/result.rs",
        include_str!("../flow/bootstrap/result.rs"),
    ),
    (
        "flow/bootstrap/seed.rs",
        include_str!("../flow/bootstrap/seed.rs"),
    ),
    (
        "flow/bootstrap/seed/local.rs",
        include_str!("../flow/bootstrap/seed/local.rs"),
    ),
    (
        "flow/bootstrap/seed/source.rs",
        include_str!("../flow/bootstrap/seed/source.rs"),
    ),
    (
        "flow/bootstrap/server.rs",
        include_str!("../flow/bootstrap/server.rs"),
    ),
    ("flow/browse.rs", include_str!("../flow/browse.rs")),
    ("flow/cache.rs", include_str!("../flow/cache.rs")),
    ("flow/connect.rs", include_str!("../flow/connect.rs")),
    ("flow/delete.rs", include_str!("../flow/delete.rs")),
    (
        "flow/delete/server.rs",
        include_str!("../flow/delete/server.rs"),
    ),
    ("flow/generic.rs", include_str!("../flow/generic.rs")),
    ("flow/heal.rs", include_str!("../flow/heal.rs")),
    (
        "flow/maintenance.rs",
        include_str!("../flow/maintenance.rs"),
    ),
    ("flow/pin.rs", include_str!("../flow/pin.rs")),
    ("flow/replicate.rs", include_str!("../flow/replicate.rs")),
    ("flow/restore.rs", include_str!("../flow/restore.rs")),
    (
        "flow/restore/partial.rs",
        include_str!("../flow/restore/partial.rs"),
    ),
    (
        "flow/restore/resolve.rs",
        include_str!("../flow/restore/resolve.rs"),
    ),
    (
        "flow/result_configmap.rs",
        include_str!("../flow/result_configmap.rs"),
    ),
    ("flow/serve.rs", include_str!("../flow/serve.rs")),
    ("flow/snapshot.rs", include_str!("../flow/snapshot.rs")),
    (
        "flow/snapshot_replicate.rs",
        include_str!("../flow/snapshot_replicate.rs"),
    ),
    (
        "flow/snapshot_replicate/migrate.rs",
        include_str!("../flow/snapshot_replicate/migrate.rs"),
    ),
    ("flow/verify.rs", include_str!("../flow/verify.rs")),
    ("main.rs", include_str!("../main.rs")),
];

/// How many source lines of the mover binary contain `call`, comments aside.
fn calls_in_the_binary(call: &str) -> usize {
    BINARY_SOURCES
        .iter()
        .flat_map(|(_, src)| src.lines())
        .filter(|l| !l.trim_start().starts_with("//"))
        .filter(|l| l.contains(call))
        .count()
}

/// `repository_create` hands out a connected session too, and that one is NOT
/// throttled. Both callers drop it and open their own through the funnel; a third has
/// to do the same before it is counted here.
#[test]
fn a_created_repository_is_reconnected_through_the_funnel() {
    let created = calls_in_the_binary(&[".repository", "_create("].concat());
    assert_eq!(
        created, 2,
        "`repository_create` calls in the mover binary changed. Sanctioned: \
         bootstrap_create_arm and seed_create_local_if_absent, which both drop the \
         session it returns and connect again through `connect_and_throttle` or \
         `open_and_throttle`, because the created one carries no throttle"
    );
}

/// Every DIRECT `repository_connect*` call the mover binary is allowed to
/// contain. One is the funnel itself; the rest are the connects
/// that legitimately do not carry a `MoverWorkSpec.throttle` — keep in
/// step with the exception list on `apply_repository_throttle`.
const SANCTIONED_DIRECT_CONNECTS: &[(&str, &str)] = &[
    (
        "connect_and_throttle",
        "the read-write half of the funnel (1 call)",
    ),
    (
        "connect_read_only_and_throttle",
        "the read-only half of the funnel (1 call)",
    ),
    (
        "connect_before_serve",
        "kopia server start; ServerWorkSpec has no throttle field (2 calls)",
    ),
    (
        "seed_connect_source",
        "seed SOURCE/replica; dual-config connect, throttled in place from \
                 op.replicaThrottle immediately after (1 call)",
    ),
    (
        "srepl_connect_source",
        "snapshot-replication source; dual-config connect, throttled in place \
                 from spec.throttle immediately after (1 call)",
    ),
    (
        "srepl_connect_dest",
        "snapshot-replication destination; dual-config connect, throttled in \
                 place from op.destinationThrottle immediately after (1 call)",
    ),
    (
        "browse_connect_read_only",
        "CLI-built work spec, throttle always empty (2 calls, one per route)",
    ),
    (
        "open_server",
        "the kopia-server part of the funnel; kopia has no throttle there, and \
                 `prepare_connect` refuses a run that asks for one (2 calls)",
    ),
];

/// Total direct calls the sanctioned list above accounts for.
const SANCTIONED_DIRECT_CONNECT_CALLS: usize = 11;

/// **The #374 ratchet.** A mover flow must obtain its connection from
/// [`connect_and_throttle`], so that "connects
/// a repository" and "applies the repository throttle" are one
/// operation. Nothing in the type system stops a new flow from calling
/// `client.repository_connect` directly and quietly shipping #374 again
/// — every hermetic gate would stay green, because an uncapped run
/// still succeeds. So the ratchet is source-level and deliberately
/// blunt: add a direct connect and this test fails, forcing the author
/// to either use a funnel or state why their connect carries no cap.
#[test]
fn connect_funnel_is_the_only_way_flows_connect() {
    // Assembled at runtime, never written whole: a literal here would
    // match THIS test's own source lines and inflate the count.
    // The bare prefix also covers `_readonly`, `_readonly_with`, `_server` and any
    // connect method added later.
    let direct = calls_in_the_binary(&[".repository", "_connect"].concat());
    assert_eq!(
        direct, SANCTIONED_DIRECT_CONNECT_CALLS,
        "direct `repository_connect*` calls in the mover binary changed ({direct} found, \
                 {SANCTIONED_DIRECT_CONNECT_CALLS} sanctioned). A flow that connects a \
                 repository must go through `connect_and_throttle` \
                 so it cannot get a connection without its throttle — that separation is \
                 exactly how #374 shipped. If a new connect genuinely carries no \
                 `MoverWorkSpec.throttle`, add it here AND to the exception list on \
                 `apply_repository_throttle`, with the reason. Sanctioned today: \
                 {SANCTIONED_DIRECT_CONNECTS:?}"
    );
}

/// The non-test modules `main.rs` declares (`mod x;` / `pub(crate) mod x;`), in
/// source order. A `#[cfg(test)]` declaration is skipped: test code is not a
/// flow, and its own fixtures would otherwise trip the ratchet.
fn binary_module_decls(main_rs: &str) -> Vec<String> {
    let mut decls = Vec::new();
    let mut prev = "";
    for line in main_rs.lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        let decl = line
            .strip_prefix("pub(crate) ")
            .or_else(|| line.strip_prefix("pub "))
            .unwrap_or(line)
            .strip_prefix("mod ")
            .and_then(|rest| rest.strip_suffix(';'));
        if let Some(name) = decl
            && prev != "#[cfg(test)]"
        {
            decls.push(name.to_string());
        }
        prev = line;
    }
    decls
}

/// Every `.rs` file of the mover binary on disk: `main.rs`, plus, for each
/// module `main.rs` declares, its `src/<x>.rs` and everything under `src/<x>/`,
/// as paths relative to `src/`.
fn binary_source_files_on_disk(src: &std::path::Path, main_rs: &str) -> Vec<String> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("read a binary module dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let rel = path.strip_prefix(root).expect("under src/");
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut on_disk = vec!["main.rs".to_string()];
    for module in binary_module_decls(main_rs) {
        let file = src.join(format!("{module}.rs"));
        if file.is_file() {
            on_disk.push(format!("{module}.rs"));
        }
        let dir = src.join(&module);
        if dir.is_dir() {
            walk(&dir, src, &mut on_disk);
        }
    }
    on_disk.sort();
    on_disk
}

#[test]
fn binary_module_decls_skips_test_only_modules() {
    let main_rs = "mod flow;\npub(crate) mod extra;\n\n#[cfg(test)]\nmod tests;\n";
    assert_eq!(binary_module_decls(main_rs), ["flow", "extra"]);
}

/// [`BINARY_SOURCES`] must list every `.rs` file of every module `main.rs`
/// declares (not just `src/flow/`), so the connect ratchet above scans every
/// module a flow can live in — a connect in a new `src/<x>.rs` the binary
/// declares cannot dodge it either.
#[test]
fn binary_sources_lists_every_flow_file() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let main_rs = include_str!("../main.rs");
    let decls = binary_module_decls(main_rs);
    assert!(
        decls.iter().any(|m| m == "flow"),
        "the main.rs module scan found no `mod flow;` — the parser is broken: {decls:?}"
    );
    let on_disk = binary_source_files_on_disk(&src, main_rs);
    let mut listed: Vec<String> = BINARY_SOURCES
        .iter()
        .map(|(path, _)| path.to_string())
        .collect();
    listed.sort();
    assert_eq!(
        listed, on_disk,
        "BINARY_SOURCES must list every source file of every module main.rs declares \
         (and main.rs itself) so the connect ratchet scans it"
    );
}

/// A throttle failure during bootstrap must never be reported as a
/// CONNECT verdict. `bootstrap_connect_probe` reads a connect failure to
/// decide whether to CREATE or SEED a repository over the backend; a
/// throttle failure says nothing about the backend, and conflating them
/// could initialize a repository on the strength of an unrelated error.
#[test]
fn into_bootstrap_result_maps_connect_and_throttle() {
    let kopia_err = KopiaError::NonZeroExit {
        args: "repository connect filesystem".into(),
        code: Some(1),
        class: KopiaErrorClass::NotFound,
        stderr_tail: "repository not initialized".into(),
    };
    let connect = ConnectFailure::Connect(kopia_err).into_bootstrap_result();
    let cf = connect.failure.expect("a connect failure is reported");
    assert_eq!(cf.kopia_error_class, "NotFound");
    assert_eq!(cf.op, None, "a bare connect error carries no op label");

    let throttled = ConnectFailure::Throttle(KopiaError::NonZeroExit {
        args: "repository throttle set".into(),
        code: Some(1),
        class: KopiaErrorClass::RepositoryUnavailable,
        stderr_tail: "backend went away".into(),
    })
    .into_bootstrap_result();
    let tf = throttled.failure.expect("a throttle failure is reported");
    assert_eq!(tf.kopia_error_class, "RepositoryUnavailable");
    assert_eq!(
        tf.op.as_deref(),
        Some(KopiaOp::ThrottleSet.as_str()),
        "a throttle failure must name the throttle invocation, not the connect"
    );
}
