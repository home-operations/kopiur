use super::*;

use std::net::TcpListener;

#[test]
fn the_forwarded_port_is_read_from_kubectls_ipv4_line() {
    assert_eq!(
        parse_forwarded_port("Forwarding from 127.0.0.1:37367 -> 9000"),
        Some(37367)
    );
}

#[test]
fn the_forwarded_port_is_read_from_kubectls_ipv6_line() {
    assert_eq!(
        parse_forwarded_port("Forwarding from [::1]:37367 -> 9000"),
        Some(37367)
    );
}

#[test]
fn a_line_that_announces_no_forward_yields_no_port() {
    for line in [
        "",
        "Handling connection for 37367",
        "Forwarding from 127.0.0.1:notaport -> 9000",
        "Forwarding from 127.0.0.1:99999 -> 9000",
        "error: unable to listen on any of the requested ports: [{9100 9000}]",
    ] {
        assert_eq!(parse_forwarded_port(line), None, "{line:?}");
    }
}

#[test]
fn a_minio_health_response_is_recognised() {
    let response = "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: 0\r\n\
                    Server: MinIO\r\nVary: Origin\r\n\r\n";
    assert!(is_minio_health_response(response));
    // Header names are case-insensitive on the wire.
    assert!(is_minio_health_response(
        "HTTP/1.1 200 OK\r\nserver: MinIO\r\n\r\n"
    ));
}

/// The exact confusion this module exists for: a host `node_exporter` on the
/// port the test asked for answers the health path with a 404 of its own.
#[test]
fn another_servers_answer_is_not_minio() {
    assert!(!is_minio_health_response(
        "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n404 page not found\n"
    ));
    // A 200 from something that is not MinIO.
    assert!(!is_minio_health_response(
        "HTTP/1.1 200 OK\r\nServer: nginx\r\n\r\n"
    ));
    assert!(!is_minio_health_response(
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
    ));
    // MinIO itself, but not healthy.
    assert!(!is_minio_health_response(
        "HTTP/1.1 503 Service Unavailable\r\nServer: MinIO\r\n\r\n"
    ));
    // "Server: MinIO" in a BODY is not a header.
    assert!(!is_minio_health_response(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nServer: MinIO\r\n"
    ));
    assert!(!is_minio_health_response(""));
    assert!(!is_minio_health_response("SSH-2.0-OpenSSH_9.9\r\n"));
}

/// Serve `response` once to the first connection on an ephemeral port.
fn serve_once(response: &'static str) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind an ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(response.as_bytes());
        }
    });
    port
}

#[test]
fn the_probe_accepts_a_listener_that_answers_as_minio() {
    let port = serve_once("HTTP/1.1 200 OK\r\nServer: MinIO\r\nContent-Length: 0\r\n\r\n");
    assert!(probe_minio(port));
}

#[test]
fn the_probe_rejects_a_listener_that_is_not_minio() {
    let port = serve_once("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    assert!(!probe_minio(port));
}

#[test]
fn the_probe_rejects_a_port_nobody_listens_on() {
    // Bind then drop: the port was free a moment ago and nothing serves it.
    let port = TcpListener::bind(("127.0.0.1", 0))
        .expect("bind")
        .local_addr()
        .expect("local addr")
        .port();
    assert!(!probe_minio(port));
}

#[cfg(unix)]
fn sh(script: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", script]);
    cmd
}

/// A forward that cannot bind exits at once; the error must carry what the
/// child said rather than a bare timeout.
#[cfg(unix)]
#[test]
fn a_child_that_exits_before_forwarding_fails_with_its_stderr() {
    let err = PortForward::spawn(
        sh("echo 'bind: address already in use' >&2; exit 1"),
        "svc/minio",
    )
    .err()
    .expect("a child that never forwards must be an error");
    let msg = err.to_string();
    assert!(msg.contains("svc/minio"), "{msg}");
    assert!(msg.contains("exited before it forwarded"), "{msg}");
    assert!(msg.contains("bind: address already in use"), "{msg}");
}

#[cfg(unix)]
#[test]
fn a_started_forward_reports_the_port_the_child_announced() {
    let pf = PortForward::spawn(
        sh("echo 'Forwarding from 127.0.0.1:41234 -> 9000'; exec sleep 30"),
        "svc/minio",
    )
    .expect("the child announced a forward");
    assert_eq!(pf.local_port(), 41234);
}

/// The forward dying AFTER it started must end the wait immediately, with
/// the child's stderr — not burn the whole readiness timeout.
#[cfg(unix)]
#[test]
fn a_forward_that_dies_while_waiting_fails_with_its_stderr() {
    let mut pf = PortForward::spawn(
        sh("echo 'Forwarding from 127.0.0.1:1 -> 9000'; echo 'lost connection to pod' >&2; exit 1"),
        "svc/minio",
    )
    .expect("the child announced a forward");
    let started = Instant::now();
    let err = pf
        .wait_for_minio(Duration::from_secs(30))
        .expect_err("a dead forward can never become ready");
    let msg = err.to_string();
    assert!(msg.contains("exited"), "{msg}");
    assert!(msg.contains("lost connection to pod"), "{msg}");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "a dead forward must fail fast, took {:?}",
        started.elapsed()
    );
}

/// A live forward whose port answers as something else times out naming the
/// port, instead of being taken for ready.
#[cfg(unix)]
#[test]
fn a_live_forward_that_never_answers_as_minio_times_out() {
    let port = TcpListener::bind(("127.0.0.1", 0))
        .expect("bind")
        .local_addr()
        .expect("local addr")
        .port();
    let mut pf = PortForward::spawn(
        sh(&format!(
            "echo 'Forwarding from 127.0.0.1:{port} -> 9000'; exec sleep 30"
        )),
        "svc/minio",
    )
    .expect("the child announced a forward");
    let err = pf
        .wait_for_minio(Duration::from_millis(600))
        .expect_err("nothing answers as MinIO");
    let msg = err.to_string();
    assert!(msg.contains(&format!("127.0.0.1:{port}")), "{msg}");
    assert!(msg.contains("never answered as MinIO"), "{msg}");
}
