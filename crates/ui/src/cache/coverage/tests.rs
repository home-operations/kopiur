use std::collections::BTreeMap;

use kopiur_api::{ClusterRepository, Repository};
use kopiur_ui_model::identity::IdentitySource;

use super::*;

fn ana() -> Identity {
    Identity {
        user: "ana".into(),
        groups: Vec::new(),
        dropped_groups: Vec::new(),
        email: None,
        extra: BTreeMap::new(),
        source: IdentitySource::TrustedHeaders,
    }
}

/// A list that answered covered what it asked for: the one namespace, or
/// everything. A namespace means nothing to a cluster-scoped kind.
#[tokio::test]
async fn an_impersonated_list_covers_exactly_what_it_asked_for() {
    let source = Source::Impersonated;
    let asked = BTreeSet::from(["infra".to_string()]);
    let namespaced = source
        .list_coverage::<Repository>(&ana(), Some("media"), &asked)
        .await
        .unwrap();
    assert_eq!(
        namespaced,
        Visibility::Namespaces(["media".to_string()].into())
    );
    let everywhere = source
        .list_coverage::<Repository>(&ana(), None, &asked)
        .await
        .unwrap();
    assert_eq!(everywhere, Visibility::All);
    let cluster = source
        .list_coverage::<ClusterRepository>(&ana(), Some("media"), &asked)
        .await
        .unwrap();
    assert_eq!(cluster, Visibility::All);
}
