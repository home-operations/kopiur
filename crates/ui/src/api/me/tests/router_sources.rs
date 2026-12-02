//! The route-coverage scan's input: every router-building source file of the API.

/// Every module that builds a `Router`, as source text — and every file of
/// a module that was split into submodules, so a router that moves into one
/// of them is still read.
///
/// `include_str!` rather than a reflective walk because axum's `Router` does
/// not expose its routing table. The scan in `tests/mod.rs` reads the `fn router*`
/// bodies out of these, so a mutating route added ANYWHERE in the API — not
/// just one added to a list a test author remembered to update — fails.
pub(super) const ROUTER_SOURCES: &[(&str, &str)] = &[
    ("api/mod.rs", include_str!("../../mod.rs")),
    ("api/extract.rs", include_str!("../../extract.rs")),
    ("api/paging.rs", include_str!("../../paging.rs")),
    ("api/views.rs", include_str!("../../views.rs")),
    ("api/doctor.rs", include_str!("../../doctor.rs")),
    ("api/events.rs", include_str!("../../events.rs")),
    ("api/gates.rs", include_str!("../../gates.rs")),
    ("api/graph.rs", include_str!("../../graph.rs")),
    ("api/graph/edges.rs", include_str!("../../graph/edges.rs")),
    ("api/graph/health.rs", include_str!("../../graph/health.rs")),
    ("api/graph/nodes.rs", include_str!("../../graph/nodes.rs")),
    ("api/maintenance.rs", include_str!("../../maintenance.rs")),
    ("api/me.rs", include_str!("../../me.rs")),
    ("api/namespaces.rs", include_str!("../../namespaces.rs")),
    ("api/overview.rs", include_str!("../../overview.rs")),
    ("api/policies.rs", include_str!("../../policies.rs")),
    ("api/replications.rs", include_str!("../../replications.rs")),
    ("api/repositories.rs", include_str!("../../repositories.rs")),
    (
        "api/repositories/handlers.rs",
        include_str!("../../repositories/handlers.rs"),
    ),
    (
        "api/repositories/related.rs",
        include_str!("../../repositories/related.rs"),
    ),
    (
        "api/repositories/view.rs",
        include_str!("../../repositories/view.rs"),
    ),
    ("api/restores.rs", include_str!("../../restores.rs")),
    ("api/schedules.rs", include_str!("../../schedules.rs")),
    ("api/snapshots.rs", include_str!("../../snapshots.rs")),
    (
        "api/snapshots/handlers.rs",
        include_str!("../../snapshots/handlers.rs"),
    ),
    (
        "api/snapshots/plan.rs",
        include_str!("../../snapshots/plan.rs"),
    ),
    (
        "api/snapshots/preview.rs",
        include_str!("../../snapshots/preview.rs"),
    ),
    (
        "api/snapshots/query.rs",
        include_str!("../../snapshots/query.rs"),
    ),
    (
        "api/snapshots/view.rs",
        include_str!("../../snapshots/view.rs"),
    ),
    ("api/status.rs", include_str!("../../status.rs")),
    ("actions/mod.rs", include_str!("../../../actions/mod.rs")),
    (
        "actions/extract.rs",
        include_str!("../../../actions/extract.rs"),
    ),
    (
        "actions/handlers.rs",
        include_str!("../../../actions/handlers.rs"),
    ),
    (
        "actions/receipts.rs",
        include_str!("../../../actions/receipts.rs"),
    ),
    (
        "actions/restore_mapping.rs",
        include_str!("../../../actions/restore_mapping.rs"),
    ),
    (
        "actions/targets.rs",
        include_str!("../../../actions/targets.rs"),
    ),
    ("browse/mod.rs", include_str!("../../../browse/mod.rs")),
    (
        "browse/capped.rs",
        include_str!("../../../browse/capped.rs"),
    ),
    (
        "browse/contents.rs",
        include_str!("../../../browse/contents.rs"),
    ),
    ("browse/live.rs", include_str!("../../../browse/live.rs")),
    (
        "browse/problems.rs",
        include_str!("../../../browse/problems.rs"),
    ),
    (
        "browse/sessions.rs",
        include_str!("../../../browse/sessions.rs"),
    ),
];
