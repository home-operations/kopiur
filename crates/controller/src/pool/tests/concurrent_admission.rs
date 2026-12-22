use super::*;

/// Decide-and-reserve is ATOMIC: N runners racing an empty pool with a cap
/// of 1 produce exactly one admission.
///
/// A multi-thread runtime with a barrier, so the calls really do land
/// together rather than being serialized by a current-thread scheduler —
/// which is the shape of the production bug (`KOPIUR_RECONCILE_CONCURRENCY`
/// runs the reconciles on a multi-thread runtime).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exactly_one_of_many_racing_runs_is_admitted() {
    const RUNNERS: usize = 16;
    let ledger = AdmissionLedger::default();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(RUNNERS));
    let admitted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(RUNNERS);
    for i in 0..RUNNERS {
        let ledger = ledger.clone();
        let barrier = barrier.clone();
        let admitted = admitted.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let verdict = ledger.admit(
                POOL_A,
                &format!("ns/run-{i}"),
                &ObservedPool::default(),
                PoolClass::Backup,
                repo_cap(1),
            );
            match verdict {
                LedgerVerdict::Admit { reservation } => {
                    admitted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    // HOLD it, as the launch path does, until every runner
                    // has decided — releasing early would let a later runner
                    // legitimately take the freed slot and mask the race.
                    Some(reservation)
                }
                LedgerVerdict::Park { .. } => None,
            }
        }));
    }
    let mut guards = Vec::new();
    for h in handles {
        guards.push(h.await.expect("runner"));
    }
    assert_eq!(
        admitted.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "maxConcurrentJobs=1 admitted more than one racing run",
    );
    drop(guards);
    assert!(ledger.outstanding().is_empty(), "every guard must release");
}

/// THE P1, under real contention: a restore is in flight — admitted, its
/// Job not yet visible to any LIST — and N backups are released together
/// into exactly that window against a `maxConcurrentJobs: 1` repository.
///
/// **Exactly ZERO backups may be admitted.** Before the restore reserved,
/// every one of them observed the empty pool the restore is invisible in,
/// saw `0 < 1`, and launched a mover beside the recovery.
///
/// The observation the backups are handed is deliberately EMPTY — the LIST
/// really cannot see the restore's Job yet, which is the whole window. So
/// the reservation is the only thing standing between them and the slot.
///
/// The restore takes its slot through [`AdmissionLedger::reserve`], the
/// production entry point, rather than a class-dispatched stand-in.
///
/// **Why the restore reserves BEFORE the barrier rather than racing into
/// it.** Admission is first-come — whoever takes the lock first takes the
/// slot — so a restore that lost that coin flip would (correctly, and by
/// design) be admitted over the cap beside one backup, and the assertion
/// would be a 1-in-N flake testing scheduler luck instead of the invariant.
/// The claim under test is scoped precisely: *while a restore's reservation
/// is outstanding*, nothing parkable gets in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_backups_all_park_on_an_in_flight_restores_reservation() {
    const BACKUPS: usize = 15;
    let ledger = AdmissionLedger::default();
    let restore_guard = ledger.reserve(POOL_A, "ns/restore", &ObservedPool::default(), repo_cap(1));
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(BACKUPS));
    let admitted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let mut backups = Vec::with_capacity(BACKUPS);
    for i in 0..BACKUPS {
        let ledger = ledger.clone();
        let barrier = barrier.clone();
        let admitted = admitted.clone();
        backups.push(tokio::spawn(async move {
            barrier.wait().await;
            match ledger.admit(
                POOL_A,
                &format!("ns/backup-{i}"),
                &ObservedPool::default(),
                PoolClass::Backup,
                repo_cap(1),
            ) {
                LedgerVerdict::Admit { reservation } => {
                    admitted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Some(reservation)
                }
                LedgerVerdict::Park { .. } => None,
            }
        }));
    }
    // HOLD every guard until all runners have decided — releasing early
    // would let a later backup legitimately take a freed slot and mask the
    // race the barrier exists to reproduce.
    let mut backup_guards = Vec::new();
    for h in backups {
        backup_guards.push(h.await.expect("backup runner"));
    }
    assert_eq!(
        admitted.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a backup ran beside an in-flight restore at maxConcurrentJobs=1",
    );
    // The restore's is the ONLY reservation standing — nothing leaked in.
    assert_eq!(
        ledger.outstanding()[POOL_A],
        ["ns/restore".to_string()]
            .into_iter()
            .collect::<BTreeSet<_>>(),
    );
    drop((restore_guard, backup_guards));
    assert!(ledger.outstanding().is_empty(), "every guard must release");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_restores_are_all_admitted_and_all_counted() {
    // The other half of "never parked": simultaneous recoveries must not
    // hold each other up, however full the pool already is — and each must
    // still record its own slot, so the backups behind them see the true
    // depth of the queue rather than one restore's worth of it.
    const RESTORES: usize = 8;
    let ledger = AdmissionLedger::default();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(RESTORES));
    let observed = ObservedPool {
        repo_live: 1,
        global_live: 1,
        seen: BTreeSet::new(),
    };

    let mut handles = Vec::with_capacity(RESTORES);
    for i in 0..RESTORES {
        let ledger = ledger.clone();
        let barrier = barrier.clone();
        let observed = observed.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            ledger.reserve(POOL_A, &format!("ns/restore-{i}"), &observed, repo_cap(1))
        }));
    }
    let mut guards = Vec::new();
    for h in handles {
        guards.push(h.await.expect("restore runner"));
    }
    assert_eq!(ledger.outstanding()[POOL_A].len(), RESTORES);
    // A backup arriving now sees all of them: 1 observed + 8 reserved.
    assert_eq!(
        park_counts(&admit_backup(
            &ledger,
            POOL_A,
            "ns/b",
            &observed,
            repo_cap(1)
        )),
        Some((1 + RESTORES, 1 + RESTORES)),
    );
    drop(guards);
    assert!(ledger.outstanding().is_empty(), "every guard must release");
}
