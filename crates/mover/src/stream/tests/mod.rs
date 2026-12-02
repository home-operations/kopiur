//! Unit coverage for the pure halves of the stream path: pod selection, exec
//! verdicts, and the messages an operator actually reads when it goes wrong.

use super::*;
use k8s_openapi::api::core::v1::{Pod, PodStatus};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Status, Time};

mod commit_verdict;
mod error_messages;
mod pod_selection;
