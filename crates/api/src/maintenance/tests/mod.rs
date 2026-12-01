use super::*;
use crate::common::{PhaseLabel, RepositoryKind};
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

mod crd_shape;
mod lease;
mod manual_run;
