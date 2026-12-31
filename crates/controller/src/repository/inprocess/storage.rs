//! The storage the in-process arm opens.

use kopiur_api::repository::{DirectAccess, RepositoryRoute};

use crate::error::{Error, Result};

/// The storage behind `route`. A kopia server has no path on this filesystem, so this arm
/// is never picked for one.
pub(super) fn opened_in_process(route: &RepositoryRoute) -> Result<&DirectAccess> {
    match route {
        RepositoryRoute::Direct(storage) => Ok(storage),
        RepositoryRoute::Server(_) => Err(Error::Invariant(
            "a repository behind a kopia server was about to be opened in-process".into(),
        )),
    }
}
