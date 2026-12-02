//! Gating WatchList streaming lists on the live apiserver's version.

use kube::Client;

/// Resolve the effective streaming-list setting against the live apiserver.
///
/// kube's watcher does not degrade from WatchList to paged lists by itself, so we
/// only enable streaming when the server actually supports it. Returns `false`
/// immediately when streaming was not requested; otherwise probes the apiserver
/// version and downgrades (with a warning) on a server that predates WatchList.
///
/// A probe that ANSWERS with a pre-1.32 version fails **closed** (paged lists):
/// kube cannot self-degrade from WatchList, so streaming against such a server
/// would leave every watcher retrying an unsupported verb forever — an inert
/// controller that also hammers the apiserver. An UNPARSEABLE version from a
/// live apiserver still honors the request ([`watchlist_supported`]) — evidence
/// of a server too new/odd to second-guess, not absence of evidence.
///
/// A probe that FAILS TO ANSWER fails **open** (honor the configured value).
/// This used to fail closed too, and that was backwards: the probe runs moments
/// after winning the Lease, so the restart most likely to hit it is one caused
/// by control-plane congestion — and the fail-closed answer put ~50 watchers on
/// the strictly more expensive paged path at exactly the wrong moment (#319's
/// self-reinforcing restart loop). A transport failure is not evidence about the
/// server's version, and a cluster whose chart floor is 1.32 is far likelier to
/// support WatchList than not.
pub(super) async fn effective_streaming_lists(client: &Client, configured: bool) -> bool {
    if !configured {
        return false;
    }
    // Bounded: this sits between acquiring the Lease and starting the watchers,
    // so an unbounded probe against a stalled apiserver would hold the whole
    // fan-out for the client's read timeout.
    let probe = tokio::time::timeout(VERSION_PROBE_TIMEOUT, client.apiserver_version());
    let (major, minor) = match probe.await {
        Ok(Ok(info)) => (info.major, info.minor),
        transport_failure => {
            let why: Box<dyn std::fmt::Display> = match transport_failure {
                Ok(Err(e)) => Box::new(e),
                _ => Box::new(format!(
                    "no response within {}s",
                    VERSION_PROBE_TIMEOUT.as_secs()
                )),
            };
            tracing::warn!(
                error = %why,
                "could not read the API server version; keeping the configured streamingLists \
                 value. Fix: set streamingLists: false if your API server is older than 1.32"
            );
            return configured;
        }
    };
    let supported = watchlist_supported(&major, &minor);
    if !supported {
        tracing::warn!(
            server_major = %major,
            server_minor = %minor,
            "streamingLists is on but the API server is older than 1.32; using paged \
             lists. Set streamingLists: false to silence this."
        );
    }
    supported
}

/// Bound on the startup `GET /version` probe. Short: it gates the watcher
/// fan-out, and its answer is an optimization, not a correctness input.
const VERSION_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a Kubernetes apiserver of the given `major.minor` version ships the
/// WatchList feature (beta and on by default from 1.32). The version strings come
/// straight from `/version` and can carry suffixes (e.g. minor `"32+"` on some
/// distributions), so we read the leading digit run. An unparseable version
/// returns `true` (honor the configured request rather than second-guess it).
pub(super) fn watchlist_supported(major: &str, minor: &str) -> bool {
    let leading_u32 = |s: &str| -> Option<u32> {
        let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    };
    match (leading_u32(major), leading_u32(minor)) {
        (Some(maj), Some(min)) => (maj, min) >= (1, 32),
        _ => true,
    }
}
