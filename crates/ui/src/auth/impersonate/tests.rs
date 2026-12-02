use super::*;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, Ordering};

use http::Response;
use kopiur_ui_model::identity::IdentitySource;
use tower::{ServiceExt as _, service_fn};

fn identity(user: &str, groups: &[&str]) -> Identity {
    Identity {
        user: user.to_string(),
        groups: groups.iter().map(|g| (*g).to_string()).collect(),
        dropped_groups: Vec::new(),
        email: None,
        extra: BTreeMap::new(),
        source: IdentitySource::TrustedHeaders,
    }
}

/// Every value of `name` on the request the inner service received.
fn values(headers: &HeaderMap, name: &str) -> Vec<String> {
    headers
        .get_all(name)
        .iter()
        .map(|v| v.to_str().expect("ascii header").to_string())
        .collect()
}

/// Run one request through the layer and hand back the headers the inner
/// service saw.
async fn through(layer: ImpersonateLayer, req: Request<()>) -> HeaderMap {
    let captured = Arc::new(Mutex::new(HeaderMap::new()));
    let sink = {
        let captured = Arc::clone(&captured);
        service_fn(move |req: Request<()>| {
            let captured = Arc::clone(&captured);
            async move {
                *captured.lock().expect("capture lock") = req.headers().clone();
                Ok::<_, Infallible>(Response::new(()))
            }
        })
    };

    layer
        .layer(sink)
        .oneshot(req)
        .await
        .expect("the sink never fails");

    let captured = captured.lock().expect("capture lock");
    captured.clone()
}

#[tokio::test]
async fn inbound_impersonation_headers_are_removed_and_replaced() {
    let id = identity("alice", &["ops", "dev", "system:authenticated"]);
    let req = Request::builder()
        .header("impersonate-user", "evil")
        .header("impersonate-group", "system:masters")
        .header("impersonate-extra-scopes", "everything")
        .header("x-unrelated", "kept")
        .body(())
        .expect("test request");

    let headers = through(
        ImpersonateLayer::new(&id, &[]).expect("valid identity"),
        req,
    )
    .await;

    assert_eq!(values(&headers, IMPERSONATE_USER), vec!["alice"]);
    assert_eq!(
        values(&headers, IMPERSONATE_GROUP),
        vec!["ops", "dev", "system:authenticated"],
        "the identity's groups, in the identity's order, and nothing else"
    );
    assert!(
        !values(&headers, IMPERSONATE_GROUP).contains(&"system:masters".to_string()),
        "an inbound Impersonate-Group must never survive"
    );
    assert!(
        headers.get("impersonate-extra-scopes").is_none(),
        "every impersonate-* header is stripped, not just the ones we set"
    );
    assert_eq!(values(&headers, "x-unrelated"), vec!["kept"]);
}

#[tokio::test]
async fn groups_are_emitted_in_the_identitys_canonical_sorted_order() {
    // What `extract_identity` produces: sorted and deduped.
    let id = identity("alice", &["dev", "ops", "system:authenticated"]);
    let headers = through(
        ImpersonateLayer::new(&id, &[]).expect("valid identity"),
        Request::builder().body(()).expect("test request"),
    )
    .await;

    assert_eq!(
        values(&headers, IMPERSONATE_GROUP),
        vec!["dev", "ops", "system:authenticated"]
    );
}

#[tokio::test]
async fn only_configured_extra_keys_are_emitted() {
    let mut id = identity("alice", &["system:authenticated"]);
    id.extra
        .insert("email".to_string(), vec!["alice@example.com".to_string()]);
    id.extra
        .insert("scopes".to_string(), vec!["openid".to_string()]);

    let headers = through(
        ImpersonateLayer::new(&id, &["email".to_string()]).expect("valid identity"),
        Request::builder().body(()).expect("test request"),
    )
    .await;

    assert_eq!(
        values(&headers, "impersonate-extra-email"),
        vec!["alice@example.com"]
    );
    assert!(
        headers.get("impersonate-extra-scopes").is_none(),
        "an extra the ClusterRole does not enumerate must not be asserted"
    );
}

#[tokio::test]
async fn an_identity_with_no_extras_emits_only_user_and_groups() {
    let id = identity("alice", &["system:authenticated"]);
    let headers = through(
        ImpersonateLayer::new(&id, &["email".to_string()]).expect("valid identity"),
        Request::builder().body(()).expect("test request"),
    )
    .await;

    assert_eq!(headers.len(), 2, "{headers:?}");
}

#[test]
fn an_identity_that_cannot_be_a_header_is_refused_rather_than_partially_sent() {
    // A request with no Impersonate-User runs as the UI's ServiceAccount, so
    // "drop the bad value and carry on" would be a privilege escalation.
    let bad_user = ImpersonateLayer::new(&identity("alice\nbob", &[]), &[])
        .expect_err("a control character in the user must not build a layer");
    assert_eq!(bad_user.what, IdentityHeaderKind::User);
    assert_eq!(bad_user.value, "alice\nbob");

    let bad_group = ImpersonateLayer::new(&identity("alice", &["ops\r\nx"]), &[])
        .expect_err("a control character in a group must not build a layer");
    assert_eq!(bad_group.what, IdentityHeaderKind::Group);

    let mut with_bad_extra = identity("alice", &[]);
    with_bad_extra
        .extra
        .insert("email".to_string(), vec!["a\u{0}b".to_string()]);
    let bad_extra = ImpersonateLayer::new(&with_bad_extra, &["email".to_string()])
        .expect_err("a control character in an extra must not build a layer");
    assert_eq!(bad_extra.what, IdentityHeaderKind::Extra);

    let mut bad_key = identity("alice", &[]);
    bad_key
        .extra
        .insert("not a header".to_string(), vec!["x".to_string()]);
    let bad_key = ImpersonateLayer::new(&bad_key, &["not a header".to_string()])
        .expect_err("an extras key that is not a header name must not build a layer");
    assert_eq!(bad_key.what, IdentityHeaderKind::Extra);
    assert_eq!(bad_key.value, "not a header");

    assert!(bad_user.to_string().contains("Fix:"), "{bad_user}");
}

// --- sanitize_base ------------------------------------------------------

/// A base config that impersonates on its own behalf — a developer's
/// kubeconfig with `as-groups: [system:masters]`, most plausibly.
fn impersonating_base() -> kube::Config {
    let mut cfg = base_config();
    cfg.auth_info.impersonate = Some("cluster-admin".to_string());
    cfg.auth_info.impersonate_uid = Some("1".to_string());
    cfg.auth_info.impersonate_groups = Some(vec!["system:masters".to_string()]);
    cfg.auth_info.impersonate_user_extra = Some(
        [("scopes".to_string(), vec!["everything".to_string()])]
            .into_iter()
            .collect(),
    );
    cfg.headers.push((
        HeaderName::from_static("impersonate-group"),
        HeaderValue::from_static("system:masters"),
    ));
    cfg.headers.push((
        HeaderName::from_static("x-audit-id"),
        HeaderValue::from_static("keep-me"),
    ));
    cfg
}

#[test]
fn sanitize_base_empties_every_impersonation_the_config_carries() {
    let clean = sanitize_base(impersonating_base());

    assert_eq!(clean.auth_info.impersonate, None);
    assert_eq!(clean.auth_info.impersonate_uid, None);
    assert_eq!(clean.auth_info.impersonate_groups, None);
    assert_eq!(clean.auth_info.impersonate_user_extra, None);
    assert!(
        !clean
            .headers
            .iter()
            .any(|(name, _)| name.as_str().starts_with("impersonate-")),
        "{:?}",
        clean.headers
    );
    assert!(
        clean.headers.iter().any(|(name, _)| name == "x-audit-id"),
        "unrelated static headers are the operator's, not ours to drop"
    );
}

#[test]
fn a_cache_built_over_an_impersonating_config_sanitizes_it() {
    let cache = ClientCache::new(impersonating_base(), limits(8, 600), Vec::new());
    assert_eq!(cache.base.auth_info.impersonate_groups, None);
    assert_eq!(cache.base.auth_info.impersonate, None);

    // And the only thing left that can emit Impersonate-* is the layer, whose
    // set is exactly the identity's.
    let layer = ImpersonateLayer::new(&identity("alice", &["ops"]), &[]).expect("valid identity");
    let emitted: Vec<String> = layer
        .headers()
        .iter()
        .map(|(name, value)| format!("{}: {}", name.as_str(), value.to_str().expect("ascii")))
        .collect();
    assert_eq!(
        emitted,
        vec![
            "impersonate-user: alice".to_string(),
            "impersonate-group: ops".to_string(),
        ]
    );
    assert!(
        !emitted.iter().any(|h| h.contains("system:masters")),
        "{emitted:?}"
    );
}

// --- ClientCache --------------------------------------------------------

fn base_config() -> kube::Config {
    // `ClientBuilder::try_from` builds a rustls connector even for an http
    // URL, and rustls refuses to construct one without a process-wide crypto
    // provider. `main` installs ring before anything else; tests must too.
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    // Never connected to: building a client only constructs the stack.
    kube::Config::new("http://127.0.0.1:1/".parse().expect("test cluster url"))
}

fn limits(size: usize, ttl_secs: u64) -> CacheLimits {
    CacheLimits {
        size,
        ttl: Duration::from_secs(ttl_secs),
    }
}

/// A clock the test moves by hand.
struct TestClock {
    origin: Instant,
    offset: Arc<AtomicU64>,
}

impl TestClock {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            offset: Arc::new(AtomicU64::new(0)),
        }
    }

    fn handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.offset)
    }

    fn as_fn(&self) -> Box<dyn Fn() -> Instant + Send + Sync> {
        let origin = self.origin;
        let offset = Arc::clone(&self.offset);
        Box::new(move || origin + Duration::from_secs(offset.load(Ordering::SeqCst)))
    }
}

fn cache(size: usize, ttl_secs: u64, clock: &TestClock) -> ClientCache {
    ClientCache::with_clock(
        base_config(),
        limits(size, ttl_secs),
        Vec::new(),
        clock.as_fn(),
    )
}

#[tokio::test]
async fn a_repeated_identity_is_one_cached_client() {
    let clock = TestClock::new();
    let cache = cache(8, 600, &clock);
    let id = identity("alice", &["ops", "system:authenticated"]);

    cache.client_for(&id).expect("first build");
    assert_eq!(cache.len(), 1);
    cache.client_for(&id).expect("cache hit");
    assert_eq!(cache.len(), 1, "the same identity must not build twice");

    cache
        .client_for(&identity("bob", &["system:authenticated"]))
        .expect("second identity");
    assert_eq!(cache.len(), 2);
}

#[tokio::test]
async fn the_key_is_insensitive_to_group_order_and_repetition() {
    let clock = TestClock::new();
    let cache = cache(8, 600, &clock);

    cache
        .client_for(&identity("alice", &["ops", "dev"]))
        .expect("build");
    cache
        .client_for(&identity("alice", &["dev", "ops"]))
        .expect("build");
    cache
        .client_for(&identity("alice", &["ops", "dev", "ops"]))
        .expect("build");

    assert_eq!(cache.len(), 1, "one subject is one client");
}

#[tokio::test]
async fn a_different_group_set_is_a_different_subject() {
    let clock = TestClock::new();
    let cache = cache(8, 600, &clock);

    cache
        .client_for(&identity("alice", &["ops"]))
        .expect("build");
    cache
        .client_for(&identity("alice", &["ops", "admins"]))
        .expect("build");

    assert_eq!(
        cache.len(),
        2,
        "one extra group changes what the apiserver authorizes"
    );
}

#[tokio::test]
async fn the_cache_never_grows_past_its_size_and_evicts_the_least_recently_used() {
    let clock = TestClock::new();
    let offset = clock.handle();
    let cache = cache(2, 600, &clock);

    let alice = identity("alice", &[]);
    let bob = identity("bob", &[]);
    let carol = identity("carol", &[]);

    cache.client_for(&alice).expect("build");
    offset.store(1, Ordering::SeqCst);
    cache.client_for(&bob).expect("build");
    offset.store(2, Ordering::SeqCst);
    // Touch alice so bob is the least recently used.
    cache.client_for(&alice).expect("hit");
    assert_eq!(cache.len(), 2);

    offset.store(3, Ordering::SeqCst);
    cache.client_for(&carol).expect("build");

    assert_eq!(cache.len(), 2, "the bound is absolute");
    assert!(!cache.contains(&bob), "the least recently used one goes");
    assert!(cache.contains(&alice), "the one touched at t=2 stays");
    assert!(cache.contains(&carol));
}

#[tokio::test]
async fn an_idle_client_is_dropped_after_the_ttl() {
    let clock = TestClock::new();
    let offset = clock.handle();
    let cache = cache(8, 60, &clock);

    cache.client_for(&identity("alice", &[])).expect("build");
    assert_eq!(cache.len(), 1);

    offset.store(59, Ordering::SeqCst);
    assert_eq!(cache.len(), 1, "still within the idle window");

    offset.store(60, Ordering::SeqCst);
    assert_eq!(cache.len(), 0, "an idle client releases its connections");
    assert!(cache.is_empty());
}

#[tokio::test]
async fn using_a_client_refreshes_its_idle_deadline() {
    let clock = TestClock::new();
    let offset = clock.handle();
    let cache = cache(8, 60, &clock);
    let alice = identity("alice", &[]);

    cache.client_for(&alice).expect("build");
    offset.store(59, Ordering::SeqCst);
    cache.client_for(&alice).expect("hit");
    offset.store(118, Ordering::SeqCst);

    assert_eq!(cache.len(), 1, "the hit at t=59 reset the deadline");
}
