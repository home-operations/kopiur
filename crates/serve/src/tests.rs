use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use super::{TlsFiles, serve_http, serve_tls};

/// Occupy an ephemeral loopback port and return the listener (kept alive so the
/// port stays taken) together with its address.
fn occupied_port() -> (std::net::TcpListener, SocketAddr) {
    let listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind an ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    (listener, addr)
}

#[tokio::test]
async fn serve_http_bind_error_carries_hint() {
    let (_held, addr) = occupied_port();
    let hint = format!(
        "could not bind the test server to {addr}. Fix: set TEST_ADDR=0.0.0.0:{}",
        addr.port()
    );

    let err = serve_http(addr, axum::Router::new(), &hint)
        .await
        .expect_err("binding an in-use port must fail");

    // The caller's remediation is the outermost context, verbatim; the OS cause
    // stays attached underneath it.
    assert_eq!(err.to_string(), hint);
    let chain = format!("{err:#}");
    assert!(chain.starts_with(&hint), "{chain}");
    assert!(chain.len() > hint.len(), "OS cause missing: {chain}");
}

#[tokio::test]
async fn serve_tls_missing_cert_names_label_and_paths() {
    let (_held, addr) = occupied_port();
    let cert = Path::new("/nonexistent/kopiur-serve/tls.crt");
    let key = Path::new("/nonexistent/kopiur-serve/tls.key");
    let tls = TlsFiles {
        cert,
        key,
        reload_every: Duration::from_secs(300),
    };

    let err = serve_tls(addr, axum::Router::new(), tls, "bind hint", "test-server")
        .await
        .expect_err("an unreadable cert must fail before binding");

    let msg = err.to_string();
    assert!(
        msg.starts_with("failed to load the test-server TLS cert/key from "),
        "{msg}"
    );
    assert!(msg.contains(&cert.display().to_string()), "{msg}");
    assert!(msg.contains(&key.display().to_string()), "{msg}");
    // The cert is loaded before the listener: the bind hint must not appear.
    assert!(!msg.contains("bind hint"), "{msg}");
}
