//! `GET /api/v1/gates` — the typed gate-condition registry
//! ([`kopiur_api::gates`]), so the SPA explains a parked resource in the same
//! words the operator uses.
//!
//! # Why the whole registry, not just the gates that have fired
//!
//! A structural gate never self-heals: the object parks and waits for a human.
//! The UI has to be able to explain one it has never seen — including a gate a
//! *newer* operator raised — and the only way to do that without a lookup table
//! that drifts is to publish the registry both sides already share. There is no
//! IO here at all; the answer is a compile-time constant projected onto the wire.

use axum::{Json, Router, routing::get};

use kopiur_api::gates::{GateScope, STRUCTURAL_GATES, StructuralGate};
use kopiur_ui_model::views::GateDescriptor;

use crate::AppState;
use crate::api::gate_severity_view;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new().route("/gates", get(handler))
}

/// **Pure.** The CRD kinds a gate's condition appears on, as one display string.
///
/// Exhaustive over [`GateScope`], so a new scope must state how it reads before
/// it compiles.
fn scope_label(scope: GateScope) -> &'static str {
    match scope {
        GateScope::SnapshotOrRestore => "Snapshot,Restore",
        GateScope::Snapshot => "Snapshot",
        GateScope::Repository => "Repository,ClusterRepository",
        GateScope::SnapshotSchedule => "SnapshotSchedule",
        GateScope::SnapshotPolicy => "SnapshotPolicy",
    }
}

/// **Pure.** One registry row as its wire descriptor.
///
/// `severity` goes through [`gate_severity_view`], the same projection a live
/// [`GateHit`](kopiur_ui_model::graph::GateHit) uses, so this endpoint's
/// documentation of a gate and the hit the SPA receives when it fires describe
/// it identically. They once did not: `/gates` said `error` where a hit said
/// `Fail`, for the same registry row.
pub fn descriptor(gate: &StructuralGate) -> GateDescriptor {
    GateDescriptor {
        scope: scope_label(gate.applies_to).to_string(),
        condition: gate.condition.to_string(),
        blocked_status: gate.blocked_status.to_string(),
        reason: gate.reason.to_string(),
        severity: gate_severity_view(gate.severity),
    }
}

/// **Pure.** The whole registry.
pub fn view_all() -> Vec<GateDescriptor> {
    STRUCTURAL_GATES.iter().map(descriptor).collect()
}

/// `GET /api/v1/gates`
async fn handler() -> Json<Vec<GateDescriptor>> {
    Json(view_all())
}

#[cfg(test)]
mod tests;
