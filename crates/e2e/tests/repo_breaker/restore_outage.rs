//! #813: the restores caught in a repository outage, driven by the backup-outage scenario.

use super::*;

// --- #813: restores caught in a repository outage ----------------------------

/// The populator `Restore` that fills a PVC before the outage.
pub(super) const POPULATOR: &str = "e2e-breaker-populator";
/// Its claims: filled before the outage, launched into it, created while Degraded.
pub(super) const CLAIM_BEFORE: &str = "e2e-breaker-claim-before";
pub(super) const CLAIM_UNDETECTED: &str = "e2e-breaker-claim-undetected";
pub(super) const CLAIM_DEGRADED: &str = "e2e-breaker-claim-degraded";
/// Direct restores launched into the undetected outage: the default (retry
/// without a cap), the cap, and the off switch.
pub(super) const DIRECT_RETRY: &str = "e2e-breaker-direct-retry";
pub(super) const DIRECT_CAPPED: &str = "e2e-breaker-direct-capped";
pub(super) const DIRECT_FAIL: &str = "e2e-breaker-direct-fail";

/// How long a restore may take to finish once the repository is `Ready` again:
/// its own backoff (at most the 10m ceiling) plus the Job.
pub(super) const RESTORE_RECOVERY_TIMEOUT: Duration = Duration::from_secs(900);

/// The restores that ride the outage window. See the module doc.
pub(super) struct RestoreOutage {
    restores: Api<Restore>,
    pvcs: Api<PersistentVolumeClaim>,
    jobs: Api<Job>,
    /// The baseline Snapshot every restore reads.
    seed: String,
    /// Whether a populator-aware CSI class is installed. Without one only the
    /// direct restores run.
    populator: bool,
}

impl RestoreOutage {
    /// Delete everything this struct creates, tolerating absence. Restores
    /// first, so nothing re-creates a populate Job for a claim being deleted.
    pub(super) async fn drain(client: &Client) {
        let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        for r in [POPULATOR, DIRECT_RETRY, DIRECT_CAPPED, DIRECT_FAIL] {
            let _ = restores.delete(r, &DeleteParams::default()).await;
        }
        for c in [CLAIM_BEFORE, CLAIM_UNDETECTED, CLAIM_DEGRADED] {
            let _ = pvcs.delete(c, &DeleteParams::default()).await;
        }
        let _ = wait_until(
            "prior-attempt restores drained",
            default_timeout(),
            poll_interval(),
            || async {
                for r in [POPULATOR, DIRECT_RETRY, DIRECT_CAPPED, DIRECT_FAIL] {
                    if restores.get_opt(r).await?.is_some() {
                        return Ok(None);
                    }
                }
                for c in [CLAIM_BEFORE, CLAIM_UNDETECTED, CLAIM_DEGRADED] {
                    if pvcs.get_opt(c).await?.is_some() {
                        return Ok(None);
                    }
                }
                Ok(Some(()))
            },
        )
        .await;
    }

    /// Pick the baseline Snapshot, and (with CSI) have the populator fill one
    /// PVC so it is a `Restore` that has already been used.
    pub(super) async fn seed(client: &Client, backups: &Api<Snapshot>) -> Self {
        let lp = ListParams::default().labels(&format!("{SCHEDULE_LABEL}={SCHEDULE}"));
        let seed = backups
            .list(&lp)
            .await
            .expect("list scheduled Snapshots")
            .items
            .into_iter()
            .find(|b| {
                serde_json::to_value(&b.status)
                    .ok()
                    .and_then(|s| s.get("phase").and_then(|p| p.as_str()).map(str::to_string))
                    .as_deref()
                    == Some("Succeeded")
            })
            .map(|b| b.name_any())
            .expect("the baseline produced a Succeeded Snapshot to restore");
        let this = Self {
            restores: Api::namespaced(client.clone(), E2E_NAMESPACE),
            pvcs: Api::namespaced(client.clone(), E2E_NAMESPACE),
            jobs: Api::namespaced(client.clone(), E2E_NAMESPACE),
            seed,
            populator: common::csi_class_present_or_skip(client, common::CSI_STORAGE_CLASS).await,
        };
        if this.populator {
            // One mover attempt per Job, so a connect failure is observed in
            // seconds rather than after three pod back-offs.
            let mut populator = common::populator_restore_json(POPULATOR, REPO, &this.seed);
            populator["spec"]["failurePolicy"] = serde_json::json!({ "backoffLimit": 0 });
            this.restores
                .create(&PostParams::default(), &cr(populator))
                .await
                .expect("create the populator Restore");
            this.create_claim(CLAIM_BEFORE)
                .await
                .expect("create the first claim");
            this.wait_claim(CLAIM_BEFORE, default_timeout(), |c| {
                c.get("phase").and_then(|p| p.as_str()) == Some("Populated")
            })
            .await
            .expect("the populator fills its first PVC before the outage");
        }
        this
    }

    async fn create_claim(&self, name: &str) -> anyhow::Result<()> {
        self.pvcs
            .create(
                &PostParams::default(),
                &cr(common::claiming_pvc_json(
                    name,
                    common::CSI_STORAGE_CLASS,
                    POPULATOR,
                )),
            )
            .await?;
        Ok(())
    }

    /// A direct `Restore` of the seed into the shared destination PVC, with
    /// `policy` merged in.
    fn direct_json(&self, name: &str, policy: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Restore",
            "metadata": { "name": name, "namespace": E2E_NAMESPACE },
            "spec": {
                "repository": { "kind": "Repository", "name": REPO },
                "source": { "snapshotRef": { "name": self.seed } },
                "target": { "pvcRef": { "name": consts::PVC_DST } },
                "failurePolicy": { "backoffLimit": 0 },
                "policy": policy,
            }
        })
    }

    async fn restore_status(&self, name: &str) -> Result<serde_json::Value, kube::Error> {
        let r = self.restores.get(name).await?;
        Ok(serde_json::to_value(&r.status).unwrap_or(serde_json::Value::Null))
    }

    /// Poll claim `pvc`'s record under the populator until `done` accepts it.
    async fn wait_claim(
        &self,
        pvc: &str,
        timeout: Duration,
        done: impl Fn(&serde_json::Value) -> bool,
    ) -> anyhow::Result<()> {
        wait_until(
            &format!("{POPULATOR} claim {pvc}"),
            timeout,
            poll_interval(),
            || async {
                let status = self.restore_status(POPULATOR).await?;
                let claim = status.get("claims").and_then(|c| c.get(pvc)).cloned();
                Ok(claim.filter(|c| done(c)).map(|_| ()))
            },
        )
        .await
    }

    /// Poll a direct restore's status until `done` accepts it; a status `bad`
    /// accepts fails at once with the status, instead of waiting out a timeout.
    async fn wait_direct(
        &self,
        name: &str,
        timeout: Duration,
        done: impl Fn(&serde_json::Value) -> bool,
        bad: impl Fn(&serde_json::Value) -> bool,
    ) -> anyhow::Result<()> {
        let outcome: Result<(), String> = wait_until(
            &format!("direct restore {name}"),
            timeout,
            poll_interval(),
            || async {
                let status = self.restore_status(name).await?;
                if bad(&status) {
                    return Ok(Some(Err(format!(
                        "{name} reached a state it must not: {status}"
                    ))));
                }
                Ok(done(&status).then_some(Ok(())))
            },
        )
        .await?;
        outcome.map_err(|m| anyhow::anyhow!(m))
    }

    /// Round 1. The backend is down and nobody knows yet.
    pub(super) async fn launch_into_undetected_outage(&self) -> anyhow::Result<()> {
        self.restores
            .create(
                &PostParams::default(),
                &cr(self.direct_json(DIRECT_RETRY, serde_json::json!({}))),
            )
            .await?;
        self.restores
            .create(
                &PostParams::default(),
                &cr(self.direct_json(
                    DIRECT_CAPPED,
                    serde_json::json!({ "repositoryRetry": { "maxAttempts": 1 } }),
                )),
            )
            .await?;
        self.restores
            .create(
                &PostParams::default(),
                &cr(self.direct_json(
                    DIRECT_FAIL,
                    serde_json::json!({ "onRepositoryUnavailable": "Fail" }),
                )),
            )
            .await?;
        if self.populator {
            self.create_claim(CLAIM_UNDETECTED).await?;
        }

        let attempts = |v: &serde_json::Value| {
            v.get("retry")
                .and_then(|r| r.get("attempts"))
                .and_then(|a| a.as_u64())
                .unwrap_or(0)
        };
        let phase = |v: &serde_json::Value| {
            v.get("phase")
                .and_then(|p| p.as_str())
                .unwrap_or("")
                .to_string()
        };
        let ready_reason = |v: &serde_json::Value| condition_field(v, "Ready", "reason");

        // The default: back to Pending with the failure counted and the reason
        // kept. `attempts` is asserted, not the Ready reason: once the breaker
        // opens, the repository gate re-words a Pending restore as
        // `RepositoryNotReady`.
        self.wait_direct(
            DIRECT_RETRY,
            default_timeout(),
            |s| attempts(s) >= 1 && phase(s) == "Pending",
            |s| ready_reason(s).as_deref() == Some("RepositoryRetriesExhausted"),
        )
        .await?;
        let status = self.restore_status(DIRECT_RETRY).await?;
        anyhow::ensure!(
            status
                .get("retry")
                .and_then(|r| r.get("lastFailure"))
                .and_then(|f| f.get("class"))
                .and_then(|c| c.as_str())
                == Some("RepositoryUnavailable"),
            "the retry record must say why the attempt failed: {status}"
        );
        // The failed Job is removed so the next attempt can use the name.
        wait_until(
            &format!("{DIRECT_RETRY} failed mover Job removed"),
            default_timeout(),
            poll_interval(),
            || async {
                Ok(self
                    .jobs
                    .get_opt(DIRECT_RETRY)
                    .await?
                    .is_none()
                    .then_some(()))
            },
        )
        .await?;

        // The cap: one failed attempt, then final under its own reason.
        self.wait_direct(
            DIRECT_CAPPED,
            default_timeout(),
            |s| {
                phase(s) == "Failed"
                    && ready_reason(s).as_deref() == Some("RepositoryRetriesExhausted")
            },
            |_| false,
        )
        .await?;
        // The off switch: final at once, exactly as before #813, no retry record.
        self.wait_direct(
            DIRECT_FAIL,
            default_timeout(),
            |s| phase(s) == "Failed",
            |s| attempts(s) >= 1,
        )
        .await?;
        let status = self.restore_status(DIRECT_FAIL).await?;
        anyhow::ensure!(
            attempts(&status) == 0
                && ready_reason(&status).as_deref() != Some("RepositoryRetriesExhausted"),
            "onRepositoryUnavailable: Fail must not count or retry anything: {status}"
        );

        if self.populator {
            self.wait_claim(CLAIM_UNDETECTED, default_timeout(), |c| {
                attempts(c) >= 1 && phase(c) == "Pending" && c.get("job").is_none()
            })
            .await?;
            // The prime PVC is kept for the next attempt: a connect failure
            // wrote nothing into it.
            let status = self.restore_status(POPULATOR).await?;
            let claim = &status["claims"][CLAIM_UNDETECTED];
            anyhow::ensure!(
                claim.get("pvcPrime").and_then(|p| p.as_str()).is_some(),
                "a claim waiting to retry keeps its prime PVC: {claim}"
            );
            // The claim that was filled before the outage is untouched.
            anyhow::ensure!(
                status["claims"][CLAIM_BEFORE]["phase"] == "Populated",
                "an already-filled claim must not be disturbed: {status}"
            );
        }
        eprintln!(
            "[repo_breaker] restores launched into the undetected outage are waiting to retry"
        );
        Ok(())
    }

    /// Round 2: the issue's exact case.
    pub(super) async fn claim_while_degraded(&self) -> anyhow::Result<()> {
        if !self.populator {
            return Ok(());
        }
        self.create_claim(CLAIM_DEGRADED).await?;
        self.wait_claim(CLAIM_DEGRADED, default_timeout(), |c| {
            c.get("phase").and_then(|p| p.as_str()) == Some("Pending")
                && c.get("reason").and_then(|r| r.as_str()) == Some("RepositoryNotReady")
        })
        .await?;
        eprintln!("[repo_breaker] a new claim on the already-used populator is held");
        Ok(())
    }

    /// After the whole hold: still waiting, nothing failed for good, and the
    /// held claim never got a mover.
    pub(super) async fn assert_waiting_at_end_of_outage(&self) -> anyhow::Result<()> {
        let direct = self.restore_status(DIRECT_RETRY).await?;
        anyhow::ensure!(
            direct.get("phase").and_then(|p| p.as_str()) == Some("Pending"),
            "a direct restore caught in the outage must still be Pending at its end, \
             never Failed: {direct}"
        );
        if !self.populator {
            return Ok(());
        }
        let status = self.restore_status(POPULATOR).await?;
        for claim in [CLAIM_UNDETECTED, CLAIM_DEGRADED] {
            let record = &status["claims"][claim];
            anyhow::ensure!(
                record["phase"] == "Pending",
                "claim {claim} must still be Pending at the end of the outage: {record}"
            );
        }
        let held = &status["claims"][CLAIM_DEGRADED];
        anyhow::ensure!(
            held.get("job").is_none() && held.get("retry").is_none(),
            "a claim created while the repository was Degraded must never have launched \
             a mover (no Job, nothing to retry): {held}"
        );
        anyhow::ensure!(
            status.get("phase").and_then(|p| p.as_str()) != Some("Failed"),
            "a populator with claims waiting on the repository must not report Failed: {status}"
        );
        Ok(())
    }

    /// After the heal: everything finishes without anyone touching it.
    pub(super) async fn assert_recovered(&self) {
        self.wait_direct(
            DIRECT_RETRY,
            RESTORE_RECOVERY_TIMEOUT,
            |s| s.get("phase").and_then(|p| p.as_str()) == Some("Completed"),
            |s| s.get("phase").and_then(|p| p.as_str()) == Some("Failed"),
        )
        .await
        .expect("a direct restore caught in the outage completes once the repository returns");
        let status = self
            .restore_status(DIRECT_RETRY)
            .await
            .expect("read the recovered restore");
        assert!(
            status.get("retry").is_none(),
            "a restore that completed has no retry left to track: {status}"
        );
        if !self.populator {
            return;
        }
        for claim in [CLAIM_UNDETECTED, CLAIM_DEGRADED] {
            self.wait_claim(claim, RESTORE_RECOVERY_TIMEOUT, |c| {
                c.get("phase").and_then(|p| p.as_str()) == Some("Populated")
                    && c.get("retry").is_none()
            })
            .await
            .unwrap_or_else(|e| {
                panic!("claim {claim} must be populated on its own after the outage: {e}")
            });
            wait_until(
                &format!("PVC {claim} Bound"),
                default_timeout(),
                poll_interval(),
                || async {
                    let pvc = self.pvcs.get(claim).await?;
                    let bound = pvc.status.and_then(|s| s.phase).as_deref() == Some("Bound");
                    Ok(bound.then_some(()))
                },
            )
            .await
            .unwrap_or_else(|e| panic!("PVC {claim} must bind after the outage: {e}"));
        }
        eprintln!("[repo_breaker] every restore caught in the outage finished on its own");
    }
}
