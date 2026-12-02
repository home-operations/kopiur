//! Degrade-not-crash: turning a refused or undecodable kube read into a typed
//! [`Outcome`], and folding those degradations into a check's verdict.

use super::{Denial, Outcome, dedup_denials};

/// The fix line for every "this plugin is older than the server" verdict, so
/// the three skew paths (an undecodable list, an unknown phase, an unregistered
/// gate reason) tell the user the same thing.
pub(super) const UPGRADE_PLUGIN_FIX: &str = "upgrade the plugin to the operator's version (`kubectl krew upgrade kopiur`) and re-run doctor";

/// **Pure.** A kube error in a few words: `403 Forbidden`, or
/// `500 InternalError: etcd timeout`.
///
/// Never `{e}` on an API error: that prints the whole `Status` struct, which
/// is what put a `Status { status: Some(Failure), … }` dump in the console's
/// doctor report (issue #798).
pub(super) fn short_kube_error(e: &kube::Error) -> String {
    match e {
        kube::Error::Api(status) => {
            let head = format!("{} {}", status.code, status.reason);
            if status.message.is_empty() {
                head.trim().to_string()
            } else {
                format!("{}: {}", head.trim(), status.message)
            }
        }
        other => other.to_string(),
    }
}

/// **Pure.** Whether the API server refused the request (a 403).
pub(super) fn is_forbidden(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(status) if status.code == 403)
}

/// Map a kube error on a check into an outcome.
///
/// A refused request is [`Outcome::NotPermitted`] naming the verb, resource
/// and namespace; a transport failure is a `Warn`. Neither crashes the run:
/// doctor must work on a restricted kubeconfig.
///
/// A **decode** failure is neither: it means the API server is serving a shape
/// this plugin cannot read, so every object of that kind silently vanished from
/// the checks that follow. Reporting "could not verify" for a whole kind and
/// still exiting 0 is the #359 failure mode one level up, so it is a Fail.
pub(super) fn degraded_for(
    verb: &'static str,
    resource: &str,
    namespace: Option<&str>,
    e: &kube::Error,
) -> Outcome {
    match e {
        kube::Error::SerdeError(se) => Outcome::Fail {
            what: format!("cannot decode the {resource} this cluster serves: {se}"),
            why: "the operator is newer than this plugin (or mid-upgrade), so none of these \
                  objects could be checked"
                .into(),
            fix: UPGRADE_PLUGIN_FIX.into(),
        },
        forbidden if is_forbidden(forbidden) => {
            Outcome::NotPermitted(vec![Denial::new(verb, resource, namespace)])
        }
        other => Outcome::Warn(format!(
            "cannot {verb} {resource}: {}",
            short_kube_error(other)
        )),
    }
}

/// The one-line summary of an outcome that has words. A refusal has none here:
/// it travels as a [`Denial`], never as text.
pub(super) fn degradation_note(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Warn(msg) => Some(msg.clone()),
        Outcome::Fail { what, .. } => Some(what.clone()),
        Outcome::Pass | Outcome::NotPermitted(_) => None,
    }
}

/// `head` and `notes` as one sentence list, skipping whichever is empty.
pub(super) fn with_notes(head: Option<String>, notes: &[String]) -> String {
    head.into_iter()
        .chain(notes.iter().cloned())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Fold per-kind listing degradations into a check's verdict, returning it
/// with the requests the listings were refused. Pure.
///
/// A finding always survives: a degradation with words is appended to a
/// `Fail`'s `what` rather than replacing it, so "a Snapshot is blocked AND
/// schedules were unreadable" reports both. A degradation that is itself fatal
/// (a decode/skew failure) escalates a Pass/Warn to `Fail`, because a kind
/// nobody could read is not a kind anybody verified.
///
/// A refused listing adds no words. It is returned as a [`Denial`] for
/// [`CheckResult::with_denials`], which turns an otherwise clean `Pass` into
/// `NotPermitted`.
pub fn merge_degradation(base: Outcome, degraded: &[Outcome]) -> (Outcome, Vec<Denial>) {
    let denied = dedup_denials(degraded.iter().flat_map(|o| match o {
        Outcome::NotPermitted(denials) => denials.clone(),
        Outcome::Pass | Outcome::Warn(_) | Outcome::Fail { .. } => Vec::new(),
    }));
    let notes: Vec<String> = degraded.iter().filter_map(degradation_note).collect();
    let fatal = degraded.iter().find_map(|o| match o {
        Outcome::Fail { why, fix, .. } => Some((why.clone(), fix.clone())),
        Outcome::Pass | Outcome::Warn(_) | Outcome::NotPermitted(_) => None,
    });
    let outcome = match (base, fatal) {
        (Outcome::Fail { what, why, fix }, _) => Outcome::Fail {
            what: with_notes(Some(what), &notes),
            why,
            fix,
        },
        (other, Some((why, fix))) => Outcome::Fail {
            what: with_notes(degradation_note(&other), &notes),
            why,
            fix,
        },
        (other, None) if notes.is_empty() => other,
        (other, None) => Outcome::Warn(with_notes(degradation_note(&other), &notes)),
    };
    (outcome, denied)
}
