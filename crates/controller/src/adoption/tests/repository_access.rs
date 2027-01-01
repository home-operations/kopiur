//! What a policy adopts by default from each kind of repository.

use kopiur_api::common::{RepositoryMode, SnapshotAdoption};

use super::*;
use crate::test_fixtures::{direct_repo, server_repo};

#[test]
fn a_shared_server_is_not_adopted_from_unless_asked_and_a_read_only_one_never() {
    use RepositoryMode::{ReadOnly, ReadWrite};
    use SnapshotAdoption::{Adopt, Ignore};
    let direct = direct_repo().route().unwrap();
    let server = server_repo("PerPolicy").route().unwrap();
    for (what, route, mode, policy, want) in [
        ("direct", &direct, ReadWrite, None, Adopt),
        ("direct", &direct, ReadOnly, None, Adopt),
        ("server", &server, ReadWrite, None, Ignore),
        ("server", &server, ReadWrite, Some(Adopt), Adopt),
        ("server", &server, ReadOnly, None, Ignore),
        // Its retention would ask for deletes that are refused.
        ("server", &server, ReadOnly, Some(Adopt), Ignore),
    ] {
        let got = adoption_in(policy, None, route, mode);
        assert_eq!(got, want, "{what} {mode:?} {policy:?}");
    }
}
