use super::*;

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::Secret;

// The pure translation core lives in the `kopiur-migrate` crate. The bare
// `kopia::`/`translate::`/`volsync_types::` paths used throughout this file
// resolve through these aliases, so the call sites stay byte-identical.
use kopiur_migrate::translate;

use crate::cli::{GlobalArgs, MigrateVolsyncArgs};
use translate::PASSWORD_PLACEHOLDER;

// --- offline / GitOps mode (end-to-end through run(), no cluster) ---

/// Parse a full CLI invocation into the global + migrate args run() takes.
fn parse(argv: &[&str]) -> (GlobalArgs, MigrateVolsyncArgs) {
    use clap::Parser;
    let cli = crate::Cli::parse_from(argv);
    match cli.command {
        crate::cli::Command::Migrate(crate::cli::MigrateCommand::Volsync(a)) => (cli.global, a),
        _ => panic!("expected migrate volsync"),
    }
}

/// A throwaway directory unique to `label`, recreated empty.
fn scratch(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kopiur-migrate-test-{label}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const KOPIA_SOURCE: &str = "\
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app, namespace: media }
spec:
  sourcePVC: app-data
  trigger: { schedule: \"0 * * * *\" }
  kopia:
    repository: vs-kopia
";
const KOPIA_SECRET: &str = "\
apiVersion: v1
kind: Secret
metadata: { name: vs-kopia, namespace: media }
stringData:
  KOPIA_REPOSITORY: s3://bucket/app
  KOPIA_PASSWORD: the-real-password
  AWS_ACCESS_KEY_ID: AK
  AWS_SECRET_ACCESS_KEY: SK
";
const RESTIC_SOURCE: &str = "\
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app, namespace: media }
spec:
  sourcePVC: app-data
  trigger: { schedule: \"0 * * * *\" }
  restic:
    repository: vs-restic
";
const RESTIC_SECRET: &str = "\
apiVersion: v1
kind: Secret
metadata: { name: vs-restic, namespace: media }
stringData:
  RESTIC_REPOSITORY: s3:https://minio.local:9000/bucket/app
  RESTIC_PASSWORD: old-restic-pass
  AWS_ACCESS_KEY_ID: AK
  AWS_SECRET_ACCESS_KEY: SK
";

fn write(dir: &std::path::Path, name: &str, content: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path.display().to_string()
}

fn base64(s: &str) -> String {
    use std::fmt::Write;
    // tiny local base64 (test-only; avoids a dev-dependency)
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = s.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | (b[2] as u32);
        let _ = write!(
            out,
            "{}{}",
            TABLE[(n >> 18) as usize & 63] as char,
            TABLE[(n >> 12) as usize & 63] as char
        );
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

mod emission;
mod manual_merge;
mod offline_mode;
