use super::*;
use crate::backend::NfsVolume;
use crate::common::{PvcAccessMode, RepositoryKind};
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

mod crd_schema;
mod deletion_adoption;
mod ignore_rules;
mod multi_repo;
mod pinned_identities;
mod spec_roundtrip;
mod staging_copy;
mod status_wire;
mod trigger;
mod verification_preflight;
