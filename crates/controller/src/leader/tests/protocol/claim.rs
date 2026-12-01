use super::*;

fn lease_api(client: &Client) -> Api<Lease> {
    Api::namespaced(client.clone(), "test-ns")
}

fn typed_lease(v: serde_json::Value) -> Lease {
    serde_json::from_value(v).expect("lease JSON deserializes")
}

#[tokio::test]
async fn renew_stamps_renew_time_and_keeps_holder_and_transitions() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let held = lease_json(ME, 9, 3);
    let client = mock_client(vec![("PUT", StatusCode::OK, held.clone())], log.clone());
    let won = act_on_observation(
        &lease_api(&client),
        "kopiur-leader",
        ME,
        Some(typed_lease(held)),
        Duration::from_secs(0),
        LeaseTimings::default(),
    )
    .await
    .expect("renew must not error");
    assert!(won, "the current holder keeps leadership on renew");

    let log = log.lock().unwrap();
    let (_, put_body) = log
        .iter()
        .find(|(m, _)| m == "PUT")
        .expect("renew must write the lease");
    let spec = &put_body["spec"];
    assert_eq!(
        spec["holderIdentity"], ME,
        "renew must not steal the holder"
    );
    assert_eq!(
        spec["leaseTransitions"], 3,
        "renew must not bump transitions"
    );
    // The renewTime must have been re-stamped (newer than the 9s-old one).
    let renewed: Timestamp = spec["renewTime"]
        .as_str()
        .expect("renewTime written")
        .parse()
        .expect("renewTime parses");
    assert!(
        Timestamp::now().duration_since(renewed) < SignedDuration::from_secs(5),
        "renewTime must be freshly stamped"
    );
}

#[tokio::test]
async fn claim_of_expired_foreign_lease_bumps_transitions() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let stale = lease_json(OTHER, 60, 4);
    let client = mock_client(vec![("PUT", StatusCode::OK, stale.clone())], log.clone());
    let won = act_on_observation(
        &lease_api(&client),
        "kopiur-leader",
        ME,
        Some(typed_lease(stale)),
        // Observed unchanged past the lease duration → claimable.
        LEASE_DURATION + Duration::from_secs(1),
        LeaseTimings::default(),
    )
    .await
    .expect("claim must not error");
    assert!(won, "an expired foreign lease is claimable");

    let log = log.lock().unwrap();
    let (_, put_body) = log.iter().find(|(m, _)| m == "PUT").expect("claim writes");
    assert_eq!(put_body["spec"]["holderIdentity"], ME);
    assert_eq!(
        put_body["spec"]["leaseTransitions"], 5,
        "a takeover must record the transition"
    );
}

#[tokio::test]
async fn fresh_foreign_lease_stands_by_without_writing() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = mock_client(vec![], log.clone());
    let won = act_on_observation(
        &lease_api(&client),
        "kopiur-leader",
        ME,
        Some(typed_lease(lease_json(OTHER, 1, 1))),
        Duration::from_secs(1),
        LeaseTimings::default(),
    )
    .await
    .expect("standby must not error");
    assert!(!won, "a freshly-observed foreign lease is honored");
    assert!(
        log.lock().unwrap().is_empty(),
        "standby must be read-only — writing would churn the holder's lease"
    );
}

#[tokio::test]
async fn create_race_409_is_standby_not_error() {
    // No lease observed; another replica creates it first; our create
    // 409s. That is a lost race (Ok(false)), never an error.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = mock_client(
        vec![(
            "POST",
            StatusCode::CONFLICT,
            status_json(409, "AlreadyExists"),
        )],
        log.clone(),
    );
    let won = act_on_observation(
        &lease_api(&client),
        "kopiur-leader",
        ME,
        None,
        Duration::from_secs(0),
        LeaseTimings::default(),
    )
    .await
    .expect("a lost create race must not error");
    assert!(!won);
}

#[tokio::test]
async fn cas_conflict_on_claim_is_standby_not_error() {
    // Two replicas observe the same expired lease; the loser's replace
    // (CAS on resourceVersion) 409s — Ok(false), re-observe next tick.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = mock_client(
        vec![("PUT", StatusCode::CONFLICT, status_json(409, "Conflict"))],
        log.clone(),
    );
    let won = act_on_observation(
        &lease_api(&client),
        "kopiur-leader",
        ME,
        Some(typed_lease(lease_json(OTHER, 60, 4))),
        LEASE_DURATION + Duration::from_secs(1),
        LeaseTimings::default(),
    )
    .await
    .expect("a lost CAS race must not error");
    assert!(!won);
}
