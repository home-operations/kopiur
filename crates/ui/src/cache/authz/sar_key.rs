//! [`SarKey`]: one access question, keyed by the whole identity it is asked for.

use std::collections::BTreeMap;

use crate::auth::identity::Identity;

use super::KOPIUR_GROUP;

/// The identity + question a cached authorization decision answers.
///
/// Every field is part of the question, which is why the key is this wide.
/// `groups` and `extra` are here because impersonation asserts them and an
/// authorizer may key on them: two callers with the same username but different
/// groups are different subjects, and sharing a decision between them would let
/// one inherit the other's access. `groups` is canonicalized (sorted, deduped)
/// on construction so that the same subject spelled in a different header order
/// is one cache entry rather than two.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SarKey {
    /// The impersonated username.
    pub user: String,
    /// The impersonated groups, sorted and deduped — a group list is a set, so
    /// header order must not fork the cache.
    pub groups: Vec<String>,
    /// The impersonated `userextras`. A `BTreeMap` so iteration (and therefore
    /// hashing) is deterministic.
    pub extra: BTreeMap<String, Vec<String>>,
    /// The verb asked about (`list`, `get`).
    pub verb: &'static str,
    /// The API group — always [`KOPIUR_GROUP`] today, but carried explicitly so
    /// the key stays honest if that ever stops being true.
    pub group: &'static str,
    /// The plural resource name (`snapshots`, `clusterrepositories`, …).
    pub resource: &'static str,
    /// The namespace asked about; `None` means cluster-wide.
    pub namespace: Option<String>,
    /// The object name asked about; `None` means the whole collection.
    pub name: Option<String>,
}

impl SarKey {
    /// Build the canonical key for one authorization question.
    #[must_use]
    pub fn new(
        id: &Identity,
        verb: &'static str,
        resource: &'static str,
        namespace: Option<&str>,
        name: Option<&str>,
    ) -> Self {
        let mut groups = id.groups.clone();
        groups.sort_unstable();
        groups.dedup();

        Self {
            user: id.user.clone(),
            groups,
            extra: id.extra.clone(),
            verb,
            group: KOPIUR_GROUP,
            resource,
            namespace: namespace.map(str::to_owned),
            name: name.map(str::to_owned),
        }
    }
}
