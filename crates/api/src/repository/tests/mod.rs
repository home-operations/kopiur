use super::*;
use crate::common::{PhaseLabel, RepositoryMode};
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

mod catalog_and_storage;
mod crd_schema;
mod deletion_concurrency;
mod health;
mod spec_roundtrip;
