use super::*;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Query;
use axum::http::{StatusCode, header};

use k8s_openapi::api::batch::v1::Job;

use kopiur_api::common::RepositoryKind;
use kopiur_kopia::{DirEntry, ObjectId};
use kopiur_ops::browse::validate_rel_path;
use kopiur_ops::error::OpsError;
use kopiur_ui_model::views::EntryKind;

use super::contents::download_response;
use super::live::{is_same_object, session_ttl};
use super::problems::{no_session, session_error, session_ready_timeout};
use super::sessions::{
    missing_session_namespace, parse_repository_kind, parse_session_body, require_namespace,
};

use std::collections::BTreeMap;

use kopiur_ops::browse::parse_oid;
use tokio::io::AsyncWriteExt as _;

fn entry(value: serde_json::Value) -> DirEntry {
    serde_json::from_value(value).expect("entry fixture")
}

mod downloads;
mod listing;
mod requests_and_problems;
