use super::*;

const ME: &str = "kopiur-abc";
const OTHER: &str = "kopiur-xyz";

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

// --- the IO protocol (act_on_observation / spawn_renewal) against a mock
// API server: a `tower::service_fn` Client returning canned responses and
// recording every request, so the CAS/409 paths — the part of an election
// that actually prevents split-brain — are proven without a cluster. ---

mod protocol;

mod lease_decisions;
