use super::*;

fn api_err(code: u16, reason: &str) -> kube::Error {
    kube::Error::Api(
        kube::core::Status::failure("boom", reason)
            .with_code(code)
            .boxed(),
    )
}

#[test]
fn a_404_is_missing_not_unreadable() {
    assert!(Referent::<()>::from_get(Err(api_err(404, "NotFound"))).is_missing());
    // The reason alone (an apiserver that omits the code) also counts.
    assert!(Referent::<()>::from_get(Err(api_err(0, "NotFound"))).is_missing());
}

#[test]
fn every_other_api_failure_is_unreadable() {
    for (code, reason) in [
        (403, "Forbidden"),
        (500, "InternalError"),
        (503, "ServiceUnavailable"),
        (401, "Unauthorized"),
    ] {
        match Referent::<()>::from_get(Err(api_err(code, reason))) {
            Referent::Unreadable(_) => {}
            other => panic!("{code} {reason} must be Unreadable, got {other:?}"),
        }
    }
}

#[test]
fn found_and_map_preserve_the_three_states() {
    assert_eq!(Referent::Found(2).map(|n| n * 2).found(), Some(4));
    assert!(Referent::<i32>::Missing.map(|n| n * 2).is_missing());
    assert!(
        Referent::<i32>::from_get(Err(api_err(500, "InternalError")))
            .found()
            .is_none()
    );
}

// --- the ratchet ------------------------------------------------------------

/// Byte offset of the first top-level test module, so test code (which
/// legitimately builds mock clients) is not scanned.
fn production_part(src: &str) -> &str {
    match src.find("#[cfg(test)]\nmod tests") {
        Some(i) => &src[..i],
        None => src,
    }
}

/// Every `.get*(..)` call in `src` that is immediately awaited — the shape of
/// a kube point-read (`api.get_opt(&name).await`). Map/JSON `.get(..)` calls are
/// never awaited, so they are not matched. Returns the offending snippets.
fn awaited_point_reads(src: &str) -> Vec<String> {
    const METHODS: [&str; 6] = [
        ".get(",
        ".get_opt(",
        ".get_with(",
        ".get_metadata(",
        ".get_metadata_opt(",
        ".get_status(",
    ];
    let bytes = src.as_bytes();
    let mut hits = Vec::new();
    for method in METHODS {
        let mut from = 0;
        while let Some(rel) = src[from..].find(method) {
            let start = from + rel;
            // Walk to the matching close paren.
            let mut depth = 0usize;
            let mut i = start + method.len() - 1; // at '('
            let mut end = None;
            while i < bytes.len() {
                match bytes[i] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(i + 1);
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            if let Some(end) = end
                && src[end..].trim_start().starts_with(".await")
            {
                hits.push(src[start..end].to_string());
            }
            from = start + method.len();
        }
    }
    hits
}

#[test]
fn the_ratchet_detector_finds_point_reads_and_ignores_map_gets() {
    let src = "let a = api.get_opt(&repo.name)\n    .await;\n\
                   let b = crepos.get(repo_name).await;\n\
                   let c = labels.get(&k).map(|v| v == x);\n\
                   let d = data.get(\"spec\").cloned();";
    let hits = awaited_point_reads(src);
    assert_eq!(hits, vec![".get(repo_name)", ".get_opt(&repo.name)"]);
}

/// Every production `.rs` file under `dir`, recursively — so a module split into
/// `foo.rs` + `foo/*.rs` (e.g. `handlers/`) stays covered. Skips this module
/// itself (`referent.rs` + `referent/`) and test-only files: `tests/`
/// directories and `tests.rs` / `*_tests.rs` modules.
fn production_sources(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read crates/webhook/src") {
        let path = entry.expect("dir entry").path();
        let name = path
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "tests" && name != "referent" {
                out.extend(production_sources(&path));
            }
            continue;
        }
        let is_rs = path.extension().and_then(|e| e.to_str()) == Some("rs");
        if !is_rs || name == "referent.rs" || name.ends_with("tests.rs") {
            continue;
        }
        out.push(path);
    }
    out
}

/// THE RATCHET (issue #677): no webhook code may await a kube point-read except
/// through [`fetch`], which forces the caller to handle [`Referent::Missing`]
/// explicitly. Before this, the tenancy gate's bare `crepos.get(..)` turned a
/// not-yet-applied `ClusterRepository` into a hard admission denial and broke
/// every GitOps apply that ordered the consumer first.
#[test]
fn no_referent_point_read_bypasses_this_module() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders = Vec::new();
    let mut scanned = 0;
    for path in production_sources(&dir) {
        let src = std::fs::read_to_string(&path).expect("read source");
        scanned += 1;
        for hit in awaited_point_reads(production_part(&src)) {
            offenders.push(format!("{}: {hit}", path.display()));
        }
    }
    assert!(
        scanned >= 10,
        "the scan must actually cover the webhook sources"
    );
    assert!(
        offenders.is_empty(),
        "kube point-reads must go through `referent::fetch` so a NotFound referent is \
             admitted, not denied (issue #677). Offenders:\n{}",
        offenders.join("\n")
    );
}
