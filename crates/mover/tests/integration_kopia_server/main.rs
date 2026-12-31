//! The real `kopiur-mover` binary against a real kopia repository server.
//!
//! ```text
//! cargo nextest run -p kopiur-mover --features integration --run-ignored all \
//!     -E 'binary(/integration_kopia_server/)'
//! ```
//!
//! Each test starts its own `kopia server start` on a loopback port over a throwaway
//! repository, runs the mover the way a Job does (work spec and credentials in the
//! environment), and reads what it reported from a stand-in for the Kubernetes API.
//! Claims about the repository are checked with kopia itself, opened directly on the
//! storage, which sees what the server hides from a login.
//!
//! The behaviour of kopia these flows are built on is pinned one by one in
//! `crates/kopia/tests/integration_server`.

#![cfg(all(unix, feature = "integration"))]

mod bootstrap;
mod deletes;
mod kube_api;
mod lifecycle;
mod server;
mod stream;
