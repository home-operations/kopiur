use super::*;

mod catalog_size;
mod catalog_window;
mod create_gate;
mod foreign_prefilter;
mod seed_decision;

// --- #380: the seed init decision + seed outcomes ----------------------

/// Every `KopiaErrorClass`, so the matrices below cannot silently skip one
/// a future variant adds.
const ALL_CLASSES: [KopiaErrorClass; 8] = [
    KopiaErrorClass::RepositoryUnavailable,
    KopiaErrorClass::AuthFailure,
    KopiaErrorClass::AccessDenied,
    KopiaErrorClass::PermissionDenied,
    KopiaErrorClass::NotFound,
    KopiaErrorClass::Locked,
    KopiaErrorClass::SourceError,
    KopiaErrorClass::Unknown,
];

/// A blob seed fixture whose `resume` flag the caller chooses.
fn sample_seed(resume: bool) -> crate::workspec::SeedOpSpec {
    crate::workspec::SeedOpSpec {
        from: crate::workspec::SeedConnectSource::Backend(Box::new(
            crate::workspec::RepositoryConnect::Filesystem {
                path: "/mnt/mirror".into(),
            },
        )),
        source_description: "S3".into(),
        sync: None,
        migrate: None,
        allow_empty_source: false,
        resume,
        replica_throttle: Default::default(),
    }
}
