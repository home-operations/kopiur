//! A Job apiserver whose FIRST Job LIST answers late: the fixture for
//! "a LIST issued before X, answered after it" interleavings.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::StatusCode;
use kube::Client;
use serde_json::Value;

use crate::{job_list_body, not_found_body, routed_client};

/// How long a stalled LIST waits to be released before it answers anyway, so
/// a test that forgets to release fails instead of hanging.
const STALL_LIMIT: Duration = Duration::from_secs(30);

/// The handle on a [`stalled_job_list_client`]'s apiserver.
#[derive(Debug, Clone)]
pub struct StalledJobList {
    jobs: Arc<Mutex<Vec<Value>>>,
    stalled: Arc<AtomicBool>,
    release: mpsc::Sender<()>,
}

impl StalledJobList {
    /// Add a Job to the cluster: every LIST ISSUED from now on returns it.
    pub fn add_job(&self, job: Value) {
        self.jobs.lock().expect("jobs").push(job);
    }

    /// Whether the first LIST has arrived and is being held back.
    pub fn is_stalled(&self) -> bool {
        self.stalled.load(Ordering::SeqCst)
    }

    /// Let the held-back LIST answer, with the Jobs that existed when it was
    /// ISSUED. A no-op when it already answered.
    pub fn release(&self) {
        let _ = self.release.send(());
    }
}

/// A client over an apiserver that holds Jobs and nothing else, in which the
/// FIRST Job LIST is answered only once [`StalledJobList::release`] is called
/// — with the Jobs that existed when the request ARRIVED, as a quorum read
/// served at that moment and delivered late would be. Every later LIST
/// answers at once with the Jobs that exist then. Anything that is not a GET
/// of a `/jobs` collection is a 404.
///
/// The held-back request blocks its executor thread, so use it from a
/// multi-threaded runtime (`#[tokio::test(flavor = "multi_thread")]`).
pub fn stalled_job_list_client(default_ns: &str) -> (Client, StalledJobList) {
    let jobs: Arc<Mutex<Vec<Value>>> = Arc::default();
    let stalled = Arc::new(AtomicBool::new(false));
    let first = AtomicBool::new(true);
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let handle = StalledJobList {
        jobs: Arc::clone(&jobs),
        stalled: Arc::clone(&stalled),
        release,
    };
    let client = routed_client(default_ns, move |req| {
        if req.method != "GET" || !req.path.ends_with("/jobs") {
            return (StatusCode::NOT_FOUND, not_found_body());
        }
        let served = jobs.lock().expect("jobs").clone();
        if first.swap(false, Ordering::SeqCst) {
            stalled.store(true, Ordering::SeqCst);
            let _ = released
                .lock()
                .expect("release channel")
                .recv_timeout(STALL_LIMIT);
        }
        (StatusCode::OK, job_list_body(&served))
    });
    (client, handle)
}
