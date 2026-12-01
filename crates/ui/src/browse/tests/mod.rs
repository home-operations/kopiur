use super::*;
use std::collections::BTreeMap;

use kopiur_kopia::DirManifest;
use kopiur_ops::browse::parse_oid;
use tokio::io::AsyncWriteExt as _;

fn entry(value: serde_json::Value) -> DirEntry {
    serde_json::from_value(value).expect("entry fixture")
}

mod downloads;
mod listing;
mod requests_and_problems;
