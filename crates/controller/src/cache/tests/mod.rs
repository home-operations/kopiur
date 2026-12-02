use super::*;
use kopiur_api::common::{CacheDefaults, CacheVolumeMode, ScratchDefaults};
use kopiur_api::snapshot_policy::DeepVerification;

use crate::io::{CachePvcOwner, ResolvedRepository};
use crate::jobs::CacheVolume;

use kopiur_api::backend::{Backend, FilesystemBackend};

use kopiur_api::common::{Encryption, SecretKeyRef};

fn cache(mode: Option<CacheVolumeMode>, capacity: Option<&str>) -> CacheDefaults {
    CacheDefaults {
        capacity: capacity.map(str::to_string),
        storage_class_name: Some("local-hostpath".into()),
        mode,
        ..Default::default()
    }
}

mod claim_conflicts;
mod effective_resolution;
mod snapshot_delete_cache;
mod volume_budgets;
