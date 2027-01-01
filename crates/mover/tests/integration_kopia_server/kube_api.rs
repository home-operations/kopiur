//! A stand-in for the Kubernetes API: remembers the PATCHes, and answers a GET with the
//! last one to the same path.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

type Patches = Arc<Mutex<Vec<(String, Value)>>>;
type Outage = Arc<Mutex<Option<Refusal>>>;

/// Requests answered with a 500.
pub struct Refusal {
    pub method: &'static str,
    /// How many of them still go through first.
    pub after: usize,
    /// How many are then refused.
    pub times: usize,
}

/// Listens until the test process ends.
pub struct KubeApi {
    port: u16,
    patches: Patches,
    outage: Outage,
}

impl KubeApi {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let patches = Patches::default();
        let outage = Outage::default();
        let (seen, refusing) = (patches.clone(), outage.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (seen, refusing) = (seen.clone(), refusing.clone());
                std::thread::spawn(move || answer(stream, &seen, &refusing));
            }
        });
        Self {
            port,
            patches,
            outage,
        }
    }

    /// Refuse requests from now on; `None` ends it.
    pub fn refuse(&self, refusal: Option<Refusal>) {
        *self.outage.lock().expect("lock") = refusal;
    }

    /// Write a kubeconfig that points here, and return its path.
    pub fn kubeconfig(&self, dir: &Path) -> PathBuf {
        let path = dir.join("kubeconfig");
        let config = json!({
            "apiVersion": "v1",
            "kind": "Config",
            "clusters": [{
                "name": "c", "cluster": { "server": format!("http://127.0.0.1:{}", self.port) },
            }],
            "users": [{ "name": "u", "user": {} }],
            "contexts": [{ "name": "x", "context": { "cluster": "c", "user": "u" } }],
            "current-context": "x",
        });
        std::fs::write(&path, config.to_string()).expect("write kubeconfig");
        path
    }

    /// The last body PATCHed to a path containing `path`.
    pub fn last_patch(&self, path: &str) -> Value {
        let patches = self.patches.lock().expect("lock");
        patches
            .iter()
            .rev()
            .find(|(p, _)| p.contains(path))
            .unwrap_or_else(|| panic!("no PATCH to {path} in {patches:#?}"))
            .1
            .clone()
    }

    /// What the mover wrote to its result `ConfigMap`.
    pub fn result(&self) -> Value {
        let patch = self.last_patch("/configmaps/result");
        let text = patch["data"]["result.json"].as_str().expect("result.json");
        serde_json::from_str(text).expect("the result is JSON")
    }
}

/// One request per connection: read it, remember a PATCH, send back an empty object.
fn answer(mut stream: TcpStream, patches: &Patches, outage: &Outage) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request = String::new();
    if reader.read_line(&mut request).unwrap_or(0) == 0 {
        return;
    }
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        let header = header.to_ascii_lowercase();
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().expect("content-length");
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).expect("read body");

    let mut words = request.split_whitespace();
    let method = words.next().expect("method");
    // Without the query, so that a GET finds what was PATCHed.
    let path = words
        .next()
        .expect("path")
        .split('?')
        .next()
        .expect("path")
        .to_string();
    if refused(method, outage) {
        let _ = write!(
            stream,
            "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        );
        return;
    }
    let mut patches = patches.lock().expect("lock");
    if method == "PATCH" {
        let body = serde_json::from_slice(&body).expect("a JSON patch");
        patches.push((path.clone(), body));
    }
    let mut reply = json!({ "apiVersion": "v1", "kind": "ConfigMap", "metadata": { "name": "n" } });
    if let Some((_, patch)) = patches.iter().rev().find(|(p, _)| *p == path) {
        reply["data"] = patch["data"].clone();
        reply["status"] = patch["status"].clone();
    }
    drop(patches);
    let reply = reply.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn refused(method: &str, outage: &Outage) -> bool {
    let mut outage = outage.lock().expect("lock");
    match outage.as_mut() {
        Some(refusal) if refusal.method != method => false,
        Some(refusal) if refusal.after > 0 => {
            refusal.after -= 1;
            false
        }
        Some(refusal) if refusal.times > 0 => {
            refusal.times -= 1;
            true
        }
        Some(_) | None => false,
    }
}
