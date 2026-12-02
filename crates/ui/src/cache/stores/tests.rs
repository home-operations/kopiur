use super::*;
use std::collections::BTreeSet;

use kube::Resource;
use kube::runtime::reflector::store::Writer;

use crate::cache::StoreAccess;

/// The nine writers, held so the stores stay cold until a test says
/// otherwise.
///
/// `store::<K>()` returns a reader and a writer; dropping a writer makes its
/// store permanently un-syncable, so a test that wants to control readiness
/// has to keep them. `Event::InitDone` is what kube uses to mark a store's
/// initial list complete, which is exactly the transition under test.
struct Writers {
    repositories: Writer<Repository>,
    cluster_repositories: Writer<ClusterRepository>,
    policies: Writer<SnapshotPolicy>,
    snapshots: Writer<Snapshot>,
    schedules: Writer<SnapshotSchedule>,
    restores: Writer<Restore>,
    maintenances: Writer<Maintenance>,
    repository_replications: Writer<RepositoryReplication>,
    snapshot_replications: Writer<SnapshotReplication>,
}

impl Writers {
    fn new() -> Self {
        Self {
            repositories: Writer::default(),
            cluster_repositories: Writer::default(),
            policies: Writer::default(),
            snapshots: Writer::default(),
            schedules: Writer::default(),
            restores: Writer::default(),
            maintenances: Writer::default(),
            repository_replications: Writer::default(),
            snapshot_replications: Writer::default(),
        }
    }

    fn stores(&self) -> Stores {
        Stores {
            repositories: self.repositories.as_reader(),
            cluster_repositories: self.cluster_repositories.as_reader(),
            policies: self.policies.as_reader(),
            snapshots: self.snapshots.as_reader(),
            schedules: self.schedules.as_reader(),
            restores: self.restores.as_reader(),
            maintenances: self.maintenances.as_reader(),
            repository_replications: self.repository_replications.as_reader(),
            snapshot_replications: self.snapshot_replications.as_reader(),
        }
    }

    /// Complete the initial list of every store but `snapshots`, so a test
    /// can prove one laggard holds the whole cache un-ready.
    fn mark_all_ready_except_snapshots(&mut self) {
        self.repositories
            .apply_watcher_event(&watcher::Event::InitDone);
        self.cluster_repositories
            .apply_watcher_event(&watcher::Event::InitDone);
        self.policies.apply_watcher_event(&watcher::Event::InitDone);
        self.schedules
            .apply_watcher_event(&watcher::Event::InitDone);
        self.restores.apply_watcher_event(&watcher::Event::InitDone);
        self.maintenances
            .apply_watcher_event(&watcher::Event::InitDone);
        self.repository_replications
            .apply_watcher_event(&watcher::Event::InitDone);
        self.snapshot_replications
            .apply_watcher_event(&watcher::Event::InitDone);
    }

    fn mark_snapshots_ready(&mut self) {
        self.snapshots
            .apply_watcher_event(&watcher::Event::InitDone);
    }
}

/// Build a `Stores` whose every store is empty and permanently cold. No
/// client, no cluster: `store::<K>()` hands back a reader and a writer, and
/// dropping the writer is what the pure read-path tests want.
fn empty_stores() -> Stores {
    Stores {
        repositories: store::<Repository>().0,
        cluster_repositories: store::<ClusterRepository>().0,
        policies: store::<SnapshotPolicy>().0,
        snapshots: store::<Snapshot>().0,
        schedules: store::<SnapshotSchedule>().0,
        restores: store::<Restore>().0,
        maintenances: store::<Maintenance>().0,
        repository_replications: store::<RepositoryReplication>().0,
        snapshot_replications: store::<SnapshotReplication>().0,
    }
}

/// `K::KIND` is the metric label AND the `classify_kube` kind argument. If
/// it drifted from the real kind, `kopiur_ui_cache_objects{kind=…}` would
/// name the wrong resource and error messages would misreport what failed.
#[test]
fn every_kind_label_matches_the_resources_real_kind() {
    fn check<K: KopiurKind>() {
        assert_eq!(
            K::KIND,
            <K as Resource>::kind(&()).as_ref(),
            "KopiurKind::KIND must equal the type's real Kubernetes kind",
        );
    }

    check::<Repository>();
    check::<ClusterRepository>();
    check::<SnapshotPolicy>();
    check::<Snapshot>();
    check::<SnapshotSchedule>();
    check::<Restore>();
    check::<Maintenance>();
    check::<RepositoryReplication>();
    check::<SnapshotReplication>();
}

/// `KopiurKind::store` must project out the field for its *own* kind. The
/// nine impls are hand-written, so a copy-paste that pointed `Restore` at
/// the `Snapshot` store would compile (both are `Store<_>` only after
/// monomorphization catches it — but a field swap between two same-typed
/// stores would not). Distinct pointer identities prove no two projections
/// alias.
#[test]
fn each_kind_projects_a_distinct_store() {
    let stores = empty_stores();

    // Compare by the address of the projected field: nine different fields
    // must yield nine different addresses.
    let a = StoreAccess::new();
    let addresses = [
        std::ptr::from_ref(Repository::store(&stores, a)).addr(),
        std::ptr::from_ref(ClusterRepository::store(&stores, a)).addr(),
        std::ptr::from_ref(SnapshotPolicy::store(&stores, a)).addr(),
        std::ptr::from_ref(Snapshot::store(&stores, a)).addr(),
        std::ptr::from_ref(SnapshotSchedule::store(&stores, a)).addr(),
        std::ptr::from_ref(Restore::store(&stores, a)).addr(),
        std::ptr::from_ref(Maintenance::store(&stores, a)).addr(),
        std::ptr::from_ref(RepositoryReplication::store(&stores, a)).addr(),
        std::ptr::from_ref(SnapshotReplication::store(&stores, a)).addr(),
    ];
    let unique: BTreeSet<usize> = addresses.iter().copied().collect();
    assert_eq!(
        unique.len(),
        addresses.len(),
        "two KopiurKind::store impls project the same field",
    );
}

/// `Debug` must never render cached objects. A `tracing` call at debug level
/// would otherwise dump the whole fleet — bodies the caller may not even be
/// authorized to see — into the log.
#[test]
fn debug_renders_sizes_not_objects() {
    let rendered = format!("{:?}", empty_stores());
    assert!(rendered.contains("snapshots: 0"), "{rendered}");
    assert!(
        !rendered.contains("ObjectMeta") && !rendered.contains("spec"),
        "Stores must never render object bodies: {rendered}",
    );
}

/// One reflector task per kind that never ends on its own, so a test can end
/// exactly the one it wants to and prove the supervisor names it.
fn immortal_tasks() -> Vec<ReflectorTask> {
    KINDS
        .iter()
        .map(|kind| ReflectorTask {
            kind,
            handle: tokio::spawn(std::future::pending::<()>()),
        })
        .collect()
}

/// The nine kinds, in the order `start` spawns them.
const KINDS: [&str; 9] = [
    "Repository",
    "ClusterRepository",
    "SnapshotPolicy",
    "Snapshot",
    "SnapshotSchedule",
    "Restore",
    "Maintenance",
    "RepositoryReplication",
    "SnapshotReplication",
];

/// Readiness must not flip until every store has listed, and must flip once
/// they have. This is the contract `/readyz` hangs off: a `Synced` here means
/// an empty `Snapshot` list is a genuinely empty fleet rather than a cold
/// cache.
#[tokio::test]
async fn readiness_flips_only_once_every_store_has_synced() {
    let mut writers = Writers::new();
    let stores = writers.stores();
    let (tx, mut rx) = watch::channel(CacheHealth::Syncing);
    let tasks = immortal_tasks();
    let task = tokio::spawn(supervise(stores, tasks, tx));

    assert_eq!(
        *rx.borrow(),
        CacheHealth::Syncing,
        "a cold cache must not report ready"
    );

    // Mark eight of nine synced; readiness must still be Syncing.
    writers.mark_all_ready_except_snapshots();
    tokio::task::yield_now().await;
    assert_eq!(
        *rx.borrow(),
        CacheHealth::Syncing,
        "one un-synced store must hold the whole cache un-ready",
    );

    writers.mark_snapshots_ready();
    rx.changed().await.expect("the supervisor must send");
    assert_eq!(
        *rx.borrow(),
        CacheHealth::Synced,
        "all nine synced means ready"
    );

    // And the supervisor is STILL running, holding the sender: that is what
    // lets it degrade later. A supervisor that returned here is the bug this
    // whole shape exists to prevent.
    assert!(
        !task.is_finished(),
        "the supervisor must outlive the first Synced so it can still say otherwise",
    );
    task.abort();
}

/// The degrade path: a reflector that dies AFTER the cache synced must flip
/// health back, naming the kind that stopped.
///
/// This is the case a long-lived pod actually hits — a watch gives up hours
/// in — and the one where a `bool` that only went `false → true` left
/// `/readyz` answering `ok` over a store frozen at whatever it last held. A
/// frozen `Snapshot` store answers a shape indistinguishable from a healthy
/// quiet cluster, which is why this must never be silent.
#[tokio::test]
async fn a_reflector_dying_after_the_sync_degrades_the_cache_and_names_the_kind() {
    let mut writers = Writers::new();
    let stores = writers.stores();
    let (tx, mut rx) = watch::channel(CacheHealth::Syncing);

    // Every kind immortal except `Snapshot`, which this test ends by hand.
    let tasks = immortal_tasks();
    let doomed = tasks
        .iter()
        .position(|t| t.kind == "Snapshot")
        .expect("Snapshot is one of the nine");
    let doomed_handle = tasks[doomed].handle.abort_handle();

    let supervisor = tokio::spawn(supervise(stores, tasks, tx));

    writers.mark_all_ready_except_snapshots();
    writers.mark_snapshots_ready();
    rx.changed()
        .await
        .expect("the supervisor must publish Synced");
    assert_eq!(*rx.borrow(), CacheHealth::Synced);

    // The watch gives up.
    doomed_handle.abort();

    rx.changed()
        .await
        .expect("a dead reflector must be published, not swallowed");
    assert_eq!(
        *rx.borrow(),
        CacheHealth::WatchEnded { kind: "Snapshot" },
        "readiness must degrade AND name the kind whose store is now frozen",
    );

    supervisor.await.expect("the supervisor must not panic");
}

/// A dropped writer must leave the cache un-ready rather than hang or falsely
/// report ready: startup has to be able to tell "still listing" from "this
/// cache will never work".
///
/// It ends as `WatchEnded` rather than staying `Syncing`, because the writer
/// is owned by the reflector task — a dropped writer means that task is
/// already gone, and "will never sync" deserves the terminal answer, not the
/// one that says to keep waiting.
#[tokio::test]
async fn a_dropped_writer_never_reports_ready() {
    let stores = empty_stores(); // every writer already dropped
    let (tx, rx) = watch::channel(CacheHealth::Syncing);

    // One already-finished task stands in for the reflector whose writer was
    // dropped, so the supervisor RETURNS rather than hanging.
    let tasks = vec![ReflectorTask {
        kind: "Snapshot",
        handle: tokio::spawn(std::future::ready(())),
    }];

    supervise(stores, tasks, tx).await;
    assert_eq!(
        *rx.borrow(),
        CacheHealth::WatchEnded { kind: "Snapshot" },
        "a cache that can never sync must never report ready",
    );
}

/// `first_reflector_to_end` must answer with the kind that actually ended,
/// not merely that something did — the label is the half of the message an
/// operator can act on.
#[tokio::test]
async fn the_supervisor_names_whichever_reflector_ends_first() {
    for expected in ["Repository", "Maintenance", "SnapshotReplication"] {
        let tasks = immortal_tasks();
        let doomed = tasks
            .iter()
            .position(|t| t.kind == expected)
            .expect("a spawned kind");
        tasks[doomed].handle.abort();

        assert_eq!(first_reflector_to_end(tasks).await, expected);
    }
}

/// The labels the supervisor reports must be the kinds' real names, since
/// they reach an operator's screen through `/readyz` and the error log.
#[test]
fn every_spawned_task_is_labelled_with_its_real_kind() {
    fn check<K: KopiurKind>(expected: &str) {
        assert_eq!(K::KIND, expected);
        assert_eq!(K::KIND, <K as Resource>::kind(&()).as_ref());
    }
    check::<Repository>(KINDS[0]);
    check::<ClusterRepository>(KINDS[1]);
    check::<SnapshotPolicy>(KINDS[2]);
    check::<Snapshot>(KINDS[3]);
    check::<SnapshotSchedule>(KINDS[4]);
    check::<Restore>(KINDS[5]);
    check::<Maintenance>(KINDS[6]);
    check::<RepositoryReplication>(KINDS[7]);
    check::<SnapshotReplication>(KINDS[8]);
}
