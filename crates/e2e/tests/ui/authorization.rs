//! Who the console trusts and what it lets them do: the proxy trust boundary and
//! Kubernetes-authorized, CSRF-gated actions.

use super::*;

// --- scenario 1: identity, the proxy secret, and the deny-list ------------------

/// The trust boundary, end to end.
///
/// Four refusals and one confirmation, all against the *live* console:
///
/// * no identity headers at all → `401 no-identity`;
/// * identity with a wrong proxy token → `401 proxy-secret`, and the body names
///   the secret rather than the user, because the user is not what is wrong;
/// * identity with no proxy token at all → the same;
/// * `X-Forwarded-User: system:masters` **with** the right token →
///   `403 forbidden-principal`. This is the one that could only ever be proven
///   here: the deny-list is a unit test's assertion about a function, and this
///   asserts it survives a real request all the way to a real apiserver.
///
/// Plus `/readyz` on the ops port, which is how the console reports the
/// impersonation self-check. A `200 ok` there means a real authorizer answered a
/// real `SelfSubjectAccessReview` "yes" for `users` and `groups` — the one
/// permission the whole design rests on, and the one a security-conscious operator
/// trims first.
#[tokio::test]
#[ignore = "requires the e2e harness (KOPIUR_E2E_UI=1 mise run //crates/e2e:test)"]
async fn console_trusts_only_a_proven_proxy_and_refuses_system_principals() {
    let Some((_client, ui)) = setup().await else {
        return;
    };

    // The console is in the Service at all, which means its readiness gate passed.
    // Assert the body too: `ok` is what a passing self-check prints, and every
    // failing subsystem names itself there instead (`impersonation-unavailable`,
    // `cache-syncing`, …). A pod that is Ready for the wrong reason is exactly the
    // failure /readyz exists to make visible.
    let ready = ui
        .send(UiRequest::ops("/readyz"))
        .await
        .expect("scrape the console's ops port")
        .expect_status(200);
    let body = ready.text();
    // `starts_with`, not equality: the body is `ok` plus any non-blocking NOTES in
    // parentheses (a placeholder SPA bundle is reported there and is never worth
    // refusing traffic over). Pinning the exact string would fail this scenario for
    // a reason that has nothing to do with identity.
    assert!(
        body.trim_end().starts_with("ok"),
        "/readyz must report `ok` once the console's ServiceAccount has been confirmed able to \
         impersonate; it reported {body:?}. `impersonation-unavailable` there means the \
         chart's ui.rbac ClusterRole did not grant `impersonate` on users/groups, and every \
         console request would 403 with something the caller cannot fix."
    );

    let anonymous = ui
        .send(UiRequest::get(&Subject::editor(), "/api/v1/me").without_identity())
        .await
        .expect("call /me with no identity headers")
        .expect_status(401)
        .expect_problem("urn:kopiur:problem:no-identity");
    assert!(
        !anonymous.fix.is_empty(),
        "a 401 must tell the caller what to do; fix was empty"
    );

    for (label, token) in [("a wrong", Some("not-the-shared-token")), ("no", None)] {
        let problem = ui
            .send(UiRequest::get(&Subject::editor(), "/api/v1/me").with_token(token))
            .await
            .unwrap_or_else(|e| panic!("call /me with {label} proxy token: {e}"))
            .expect_status(401)
            .expect_problem("urn:kopiur:problem:proxy-secret");
        assert!(
            problem.detail.contains("X-Kopiur-Proxy-Token")
                || problem.why.contains("X-Kopiur-Proxy-Token")
                || problem.fix.contains("X-Kopiur-Proxy-Token"),
            "a {label} proxy token must be refused by naming the SECRET, not the user — the \
             caller's identity is not what is wrong. Got detail={:?} why={:?} fix={:?}",
            problem.detail,
            problem.why,
            problem.fix
        );
    }

    // The deny-list, through the whole stack. A correct token is sent on purpose:
    // this must be refused because of WHO it claims to be, not because the request
    // was unproven — otherwise the assertion would pass with the deny-list removed.
    for principal in ["system:masters", "system:kube-controller-manager"] {
        ui.send(UiRequest::get(&Subject::bare(principal), "/api/v1/me"))
            .await
            .unwrap_or_else(|e| panic!("call /me as {principal}: {e}"))
            .expect_status(403)
            .expect_problem("urn:kopiur:problem:forbidden-principal");
    }

    // And the identity that IS proven resolves to the person the proxy asserted.
    let me: Me = ui
        .send(UiRequest::get(&Subject::editor(), "/api/v1/me"))
        .await
        .expect("call /me as the bound editor")
        .expect_status(200)
        .json();
    assert_eq!(
        me.user,
        kopiur_e2e::ui::EDITOR_USER,
        "the console must impersonate the user the proxy asserted, not its own \
         ServiceAccount; /me reported {:?}",
        me.user
    );
    assert!(
        me.groups.contains(&kopiur_e2e::ui::E2E_GROUP.to_string()),
        "the groups header must survive the apiserver's Service proxy and reach \
         Impersonate-Group; /me reported groups {:?}",
        me.groups
    );
}

// --- scenario 4: actions, and the two ways they are refused --------------------

/// A write through the console, and both refusals that guard it.
///
/// The permitted user's `snapshot-now` must reach `Succeeded` as a real backup —
/// a 201 that never becomes a snapshot is a button that lies. The same POST
/// without the SPA's marker header must be refused, because that header is the one
/// thing a cross-origin page cannot set. And the unbound user must be refused by
/// the *apiserver*, with its own words preserved and a fix naming the role to bind.
#[tokio::test]
#[ignore = "requires the e2e harness (KOPIUR_E2E_UI=1 mise run //crates/e2e:test)"]
async fn console_actions_are_authorized_by_kubernetes_and_gated_against_csrf() {
    let Some((client, ui)) = setup().await else {
        return;
    };
    let editor = Subject::editor();
    let nobody = Subject::nobody();
    let created_name = "e2e-ui-action-snap";

    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    // A retry must not 409 on its own leftovers.
    let _ = snapshots
        .delete(created_name, &DeleteParams::background())
        .await;
    wait_until(
        "a previous attempt's action Snapshot is gone",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(snapshots
                .get_opt(created_name)
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("leftover action Snapshot should delete");

    let body = serde_json::json!({
        "namespace": E2E_NAMESPACE,
        "policy": POLICY,
        "name": created_name,
    });

    // (a) No CSRF marker: refused before anything is created.
    ui.send(UiRequest::post(&editor, "/api/v1/actions/snapshot-now", &body).without_csrf())
        .await
        .expect("POST snapshot-now without X-Kopiur-Request")
        .expect_status(403)
        .expect_problem("urn:kopiur:problem:csrf");
    assert!(
        snapshots
            .get_opt(created_name)
            .await
            .expect("query the action Snapshot")
            .is_none(),
        "a CSRF-refused POST created {created_name} anyway — the guard must run BEFORE the \
         handler, not alongside it"
    );

    // (b) The unbound user: refused by Kubernetes, not by the console's own idea
    // of who may act. Both the action and the plain list.
    for (what, request) in [
        (
            "the snapshot-now action",
            UiRequest::post(&nobody, "/api/v1/actions/snapshot-now", &body),
        ),
        (
            "the snapshots list",
            UiRequest::get(
                &nobody,
                format!("/api/v1/snapshots?namespace={E2E_NAMESPACE}"),
            ),
        ),
    ] {
        let problem = ui
            .send(request)
            .await
            .unwrap_or_else(|e| panic!("call {what} as {}: {e}", kopiur_e2e::ui::NOBODY_USER))
            .expect_status(403)
            .expect_problem("urn:kopiur:problem:forbidden");
        assert_eq!(
            problem.kube_reason.as_deref(),
            Some("Forbidden"),
            "{what} as {} must be refused by the APISERVER (kubeReason=Forbidden), not by a \
             console-side check — otherwise the console, not Kubernetes, is the authorization \
             boundary. Problem: {problem:?}",
            kopiur_e2e::ui::NOBODY_USER
        );
        assert!(
            problem.why.contains(kopiur_e2e::ui::NOBODY_USER)
                || problem.why.contains("forbidden")
                || problem.why.contains("cannot"),
            "{what} as {}: the apiserver's own words must survive into `why` so the reader \
             can see which verb on which resource was refused. why={:?}",
            kopiur_e2e::ui::NOBODY_USER,
            problem.why
        );
        assert!(
            problem.fix.contains(consts::UI_USER_ROLE),
            "{what} as {}: the fix must name the role to bind ({}), because binding it is the \
             only thing that resolves this — a browser cannot change kubeconfig. fix={:?}",
            kopiur_e2e::ui::NOBODY_USER,
            consts::UI_USER_ROLE,
            problem.fix
        );
    }
    assert!(
        snapshots
            .get_opt(created_name)
            .await
            .expect("query the action Snapshot")
            .is_none(),
        "the unbound user's refused snapshot-now created {created_name} anyway"
    );

    // (c) The permitted user: 201, a real CR, and a real backup.
    let receipt: ActionReceipt = ui
        .send(UiRequest::post(
            &editor,
            "/api/v1/actions/snapshot-now",
            &body,
        ))
        .await
        .expect("POST snapshot-now as the bound editor")
        .expect_status(201)
        .json();
    assert!(
        receipt.created.iter().any(|r| r.name == created_name),
        "the snapshot-now receipt must name the Snapshot it created; it listed {:?}",
        receipt.created.iter().map(|r| &r.name).collect::<Vec<_>>()
    );

    let created = snapshots
        .get(created_name)
        .await
        .expect("the console's snapshot-now must have created a real Snapshot CR");
    assert_eq!(
        created.labels().get(ORIGIN_LABEL).map(String::as_str),
        Some("manual"),
        "a console-initiated backup must carry origin=manual, so retention and the snapshots \
         table can tell it apart from a scheduled run. Labels: {:?}",
        created.labels()
    );

    common::wait_phase(&snapshots, created_name, "Succeeded")
        .await
        .unwrap_or_else(|e| {
            panic!(
                "the Snapshot the console created never reached Succeeded — a 201 from \
                 snapshot-now that does not become a backup is a button that lies: {e}"
            )
        });
}
