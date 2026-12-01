use super::*;
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

mod catalog;
mod crd_shape;
mod defaults;
mod execution_concurrency;
