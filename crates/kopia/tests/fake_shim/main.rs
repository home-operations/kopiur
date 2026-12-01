//! Fake-kopia shim tests. We write a tiny shell script that mimics kopia's
//! stdout-JSON / stderr-progress split and a chosen exit code, point a
//! `KopiaClient` at it, and assert the client parses success and surfaces
//! errors correctly. This exercises the full subprocess path with NO real
//! kopia.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use kopiur_kopia::{
    ConnectSpec, KopiaClient, KopiaError, KopiaErrorClass, PolicyArgs, RestoreOptions,
    SnapshotCreateOptions, SnapshotCreateOutcome, VerifyOptions,
};

mod error_classification;
mod raw_streaming;
mod snapshot_create;
mod snapshot_delete_and_list;
mod verb_argv;

/// Write an executable shell script to a tempdir and return its path. The
/// tempdir is leaked into the returned guard so the file outlives the test
/// body. Written via [`kopiur_kopia::testutil::write_executable`] so a sibling
/// test's fork can never hold a writer to it (the ETXTBSY flake).
struct Shim {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn shim(script: &str) -> Shim {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kopia-shim.sh");
    kopiur_kopia::testutil::write_executable(&path, script);
    Shim { _dir: dir, path }
}

fn client_for(shim: &Shim) -> KopiaClient {
    KopiaClient::builder().binary(shim.path.clone()).build()
}

/// A shim that exits 0 iff its argv contains `$NEEDLE`, else 9 with a diagnostic.
fn argv_gate_shim(needle: &str) -> Shim {
    shim(&format!(
        r#"#!/bin/sh
case "$*" in
  *"{needle}"*) exit 0 ;;
  *) echo "argv did not contain [{needle}]: $*" 1>&2; exit 9 ;;
esac
"#
    ))
}
