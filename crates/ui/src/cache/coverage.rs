//! What a list that answered actually covered.
//!
//! A list never says what it left out: `?namespace=` narrows it, and a
//! cluster-wide list from the cache is silently filtered to the namespaces the
//! caller may read. A reference to an object that is not in the list is only
//! evidence that the object is *missing* when the list covered the place it
//! would be in.

use std::collections::BTreeSet;

use kopiur_ops::OpsError;

use super::authz::Visibility;
use super::{KopiurKind, Source, effective_namespace};
use crate::auth::identity::Identity;

impl Source {
    /// Which namespaces a **successful** [`Source::list`] of `K` with this
    /// `namespace` covered, judged for the namespaces in `asked`.
    ///
    /// For a cluster-scoped kind [`Visibility::Namespaces`] means nothing was
    /// covered, as it does everywhere else.
    ///
    /// # Errors
    ///
    /// [`OpsError`] when an access review could not be made.
    pub async fn list_coverage<K: KopiurKind>(
        &self,
        id: &Identity,
        namespace: Option<&str>,
        asked: &BTreeSet<String>,
    ) -> Result<Visibility, OpsError> {
        if let Some(ns) = effective_namespace::<K>(namespace) {
            return Ok(Visibility::Namespaces([ns.to_owned()].into()));
        }
        match self {
            Self::Cache { sar, .. } => sar.visible_namespaces(id, K::PLURAL, asked).await,
            // The API server refuses a cluster-wide list outright rather than
            // filtering it, so one that answered covered everything.
            Self::Impersonated => Ok(Visibility::All),
        }
    }
}

#[cfg(test)]
mod tests;
