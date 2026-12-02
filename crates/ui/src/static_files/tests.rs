use super::*;
use http_body_util::BodyExt as _;

/// Whatever `build.rs` staged, there is always an entry point to serve.
#[test]
fn an_index_html_is_always_embedded() {
    assert!(
        Web::get(INDEX).is_some(),
        "build.rs must stage an index.html — the real bundle or the placeholder"
    );
}

/// Whether this test binary was built with a real `web/dist` to embed.
///
/// `build.rs` reruns when `web/dist` changes, so the embed and this check
/// see the same tree: the bundle is either in both or in neither.
fn web_dist_present() -> bool {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("web")
        .join("dist")
        .join(INDEX)
        .is_file()
}

/// `is_placeholder()` must agree with the marker `build.rs` writes — the
/// invariant `/readyz`'s `placeholder-web` reason depends on — and it must
/// come out the right way for *whichever* tree this binary was built from.
///
/// Both arms assert. An earlier version asserted only when `web/dist` was
/// absent, so a full build that embedded the real SPA asserted nothing at
/// all: a bundle that accidentally shipped the marker, or an embed that
/// silently staged the placeholder over a real `dist/`, passed the test.
#[test]
fn is_placeholder_agrees_with_the_embedded_marker() {
    let index = Web::get(INDEX).expect("index.html must be embedded");
    let html = String::from_utf8(index.data.into_owned()).expect("index.html must be UTF-8");
    assert_eq!(
        is_placeholder(),
        html.contains(PLACEHOLDER_MARKER),
        "is_placeholder() must reflect the marker build.rs writes"
    );
    if web_dist_present() {
        assert!(
            !is_placeholder(),
            "web/dist exists, so the real bundle must be embedded, not the placeholder"
        );
    } else {
        assert!(
            is_placeholder(),
            "with no web/dist, the placeholder must be what is embedded"
        );
    }
}

/// With a real bundle embedded, the entry point is the SPA's own
/// `index.html` — it names a hashed script under `assets/`, which the
/// placeholder never does — and at least one hashed asset is embedded
/// beside it, so `spa_fallback` can actually serve the app rather than a
/// page whose script tag 404s.
#[test]
fn a_real_bundle_embeds_the_spa_index_and_its_hashed_assets() {
    if !web_dist_present() {
        // Nothing to assert about a bundle that was not built; the
        // placeholder arm of `is_placeholder_agrees_with_the_embedded_marker`
        // covers this checkout.
        return;
    }
    assert!(
        !is_placeholder(),
        "web/dist exists, so is_placeholder() must be false"
    );
    let index = Web::get(INDEX).expect("index.html must be embedded");
    let html = String::from_utf8(index.data.into_owned()).expect("index.html must be UTF-8");
    assert!(
        html.contains("/assets/"),
        "the real index.html must reference the bundler's hashed assets, got: {html}"
    );
    assert!(
        Web::iter().any(|path| path.starts_with(HASHED_ASSET_PREFIX)),
        "at least one hashed asset must be embedded beside index.html"
    );
}

#[tokio::test]
async fn an_unknown_path_falls_back_to_the_index_uncached() {
    let response = spa_fallback("/snapshots/prod/nightly-1".parse().unwrap()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(CACHE_CONTROL)
            .map(|v| v.to_str().unwrap()),
        Some("no-cache"),
        "index.html names the current hashed bundle, so it must never be cached"
    );
    assert_eq!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .map(|v| v.to_str().unwrap()),
        Some("text/html")
    );

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let expected = Web::get(INDEX).unwrap().data.into_owned();
    assert_eq!(body.as_ref(), expected.as_slice());
}

#[tokio::test]
async fn the_root_path_serves_the_index() {
    let response = spa_fallback("/".parse().unwrap()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        body.as_ref(),
        Web::get(INDEX).unwrap().data.into_owned().as_slice()
    );
}
