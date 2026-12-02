//! Persistent cache claim resize reporting: the pure event decision and the
//! Event it emits.

use crate::io::CachePvcOwner;

/// Surface what [`crate::io::ensure_cache_pvc`] did about a cache PVC's size (#613)
/// as an Event on the claim's owner: `Normal` for a grow, `Warning` (what / why /
/// fix) when a capacity change could not be applied. Best-effort, never fatal.
pub async fn report_cache_pvc_resize(
    ctx: &crate::context::Context,
    ns: &str,
    owner: &CachePvcOwner,
    ensured: &crate::io::EnsuredCachePvc,
) {
    let claim = owner.claim_label(ns, &ensured.claim_name);
    let Some(ev) = cache_pvc_resize_event(&claim, &ensured.resize, &owner.recreate_hint()) else {
        return;
    };
    let regarding = owner.event_ref(ns);
    match ev.severity {
        ResizeEventSeverity::Normal => {
            crate::io::publish_normal_event_on_ref(ctx, &regarding, ev.reason, "Resize", &ev.note)
                .await;
        }
        ResizeEventSeverity::Warning => {
            crate::io::publish_warning_event_on_ref(ctx, &regarding, ev.reason, "Resize", &ev.note)
                .await;
        }
    }
}

/// Event severity for a cache-PVC resize outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEventSeverity {
    /// The resize happened.
    Normal,
    /// A capacity change could not be applied.
    Warning,
}

/// The Event a cache-PVC resize outcome produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeEvent {
    /// `Normal` or `Warning`.
    pub severity: ResizeEventSeverity,
    /// Machine-readable reason.
    pub reason: &'static str,
    /// What happened, why, and the fix.
    pub note: String,
}

/// The Event for a cache-PVC resize outcome; `None` when nothing changed.
/// `recreate` is how this claim's owner gets it re-created
/// ([`CachePvcOwner::recreate_hint`]). Pure, so the what/why/fix wording is
/// unit-tested.
pub fn cache_pvc_resize_event(
    claim: &str,
    resize: &crate::io::CachePvcResize,
    recreate: &str,
) -> Option<ResizeEvent> {
    use crate::io::CachePvcResize;
    // Exhaustive (no `_ =>`): a new outcome must decide whether it is surfaced.
    match resize {
        CachePvcResize::Unchanged => None,
        CachePvcResize::Expanded { from, to } => Some(ResizeEvent {
            severity: ResizeEventSeverity::Normal,
            reason: "CachePvcExpanded",
            note: format!(
                "Grew kopia cache PVC `{claim}` from {from} to {to} to match mover.cache.capacity. \
                 The volume resizes in the background; cache budgets use the smaller size until \
                 it has."
            ),
        }),
        CachePvcResize::ExpansionNotAllowed {
            current,
            requested,
            reason,
        } => Some(ResizeEvent {
            severity: ResizeEventSeverity::Warning,
            reason: "CachePvcExpansionNotAllowed",
            note: format!(
                "kopia cache PVC `{claim}` is {current} but mover.cache.capacity asks for \
                 {requested}; it was not grown because {reason}. Backups continue with cache \
                 budgets sized to {current}. Fix: use a StorageClass with \
                 `allowVolumeExpansion: true`, or {recreate} at \
                 {requested} (the cache is rebuilt; no backup data is lost)."
            ),
        }),
        CachePvcResize::ShrinkRefused { current, requested } => Some(ResizeEvent {
            severity: ResizeEventSeverity::Warning,
            reason: "CachePvcShrinkRefused",
            note: format!(
                "mover.cache.capacity {requested} is smaller than kopia cache PVC `{claim}` \
                 ({current}), and Kubernetes cannot shrink a PVC, so it keeps {current}. Cache \
                 budgets follow the smaller {requested}. Fix: {recreate} at {requested} (the \
                 cache is rebuilt; no backup data is lost), or \
                 set capacity back to {current}."
            ),
        }),
    }
}
