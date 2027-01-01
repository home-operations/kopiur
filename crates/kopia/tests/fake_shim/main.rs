//! Fake-kopia shim tests. We write a tiny shell script that mimics kopia's
//! stdout-JSON / stderr-progress split and a chosen exit code, point a
//! `KopiaClient` at it, and assert the client parses success and surfaces
//! errors correctly. This exercises the full subprocess path with NO real
//! kopia.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use kopiur_kopia::{
    ConnectSpec, DirectClient, KopiaClient, KopiaError, KopiaErrorClass, PolicyArgs,
    RestoreOptions, SnapshotCreateOptions, SnapshotCreateOutcome, VerifyOptions,
};

mod error_classification;
mod failed_create;
mod migrate_and_policies;
mod raw_streaming;
mod snapshot_create;
mod snapshot_delete_and_list;
mod verb_argv;

// The fake kopia binary (`Shim`/`shim`) is the shared one in
// `kopiur_kopia::testutil`; `Shim::session()` points a session at it.
use kopiur_kopia::testutil::{Shim, shim, shim_in};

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
