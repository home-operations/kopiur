use super::*;
use crate::common::PhaseLabel;
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

mod crd_shape;
mod effective_repository;
mod hook_plan;
mod labels_phase;
mod repository_derivation;
mod status;
