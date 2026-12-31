//! Real-kopia behaviour of a repository server and the clients that log in to it.
//!
//! ```text
//! cargo nextest run -p kopiur-kopia --features integration -E 'binary(/integration_server/)'
//! ```
//!
//! Every test spawns its own `kopia server start` on a loopback port, over its own
//! throwaway filesystem repository, and drives it with raw kopia argv. Only
//! `typed_session` goes through `KopiaClient`: the rest are the facts its server
//! sessions are built on, so they must not depend on it. The kopia binary is mise's pin (`v0.23.1`), the same one the
//! mover image ships, so a version bump that changes any of this fails here first.
//!
//! The findings that are easiest to get wrong:
//!
//! * `--readonly` on a server connection is recorded but NOT enforced (`readonly`).
//! * `repository status --json` succeeds with an EMPTY `uniqueIDHex` (`connect`).
//! * A create denied halfway through can still leave a snapshot behind (`acl`).
//! * One undeletable ID in a batch `snapshot delete` undoes the whole batch (`acl`).
//! * Adding an ACL rule before `acl enable` locks every client out (`acl_rules`).
//! * Accounts, ACL rules and snapshots written straight to the repository reach clients
//!   after `server refresh` (`accounts`).
//! * `snapshot migrate` exits 0 when the destination refused some snapshots (`migrate`).
//!
//! Captured outputs live in `tests/fixtures/server/` and are compared with the live
//! binary on every run, see `golden`.

#![cfg(all(unix, feature = "integration"))]

mod accounts;
mod acl;
mod acl_rules;
mod connect;
mod fixture;
mod golden;
mod identity;
mod migrate;
mod readonly;
mod tls;
mod typed_session;
mod verbs;
