use super::*;

#[tokio::test]
async fn release_clears_our_holder_identity() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let held = lease_json(ME, 1, 3);
    let client = mock_client(
        vec![
            ("GET", StatusCode::OK, held.clone()),
            ("PUT", StatusCode::OK, held),
        ],
        log.clone(),
    );
    release(&client, &election_cfg(), ME).await;
    let log = log.lock().unwrap();
    let (_, put_body) = log
        .iter()
        .find(|(m, _)| m == "PUT")
        .expect("release must write the lease");
    assert!(
        put_body["spec"]["holderIdentity"].is_null(),
        "release must clear the holder so the successor claims immediately"
    );
}

#[tokio::test]
async fn release_of_a_foreign_lease_is_a_no_op() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = mock_client(
        vec![("GET", StatusCode::OK, lease_json(OTHER, 1, 3))],
        log.clone(),
    );
    release(&client, &election_cfg(), ME).await;
    assert!(
        !log.lock().unwrap().iter().any(|(m, _)| m == "PUT"),
        "we must never clear a Lease another replica holds"
    );
}
