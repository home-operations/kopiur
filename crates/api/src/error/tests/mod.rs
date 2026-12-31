//! Pre-split behaviour table for [`ValidationError`]: every one of the 65
//! variants the flat enum had (before the domain sub-enums) must render the
//! byte-identical admission message, expose no `source()`, and land in the
//! expected domain. The expected strings were captured from the flat enum
//! before the split; admission messages are user-visible, so any drift here is
//! a behaviour change.

use super::*;

mod field_and_repository;
mod identity_and_expr;
mod recorded_names;
mod workload;

/// `(former flat variant name, domain, value, pre-split Display)`.
type Row = (&'static str, &'static str, ValidationError, &'static str);

/// Which top-level slot a [`ValidationError`] occupies. Exhaustive on purpose:
/// a new wrapper variant must be classified (and given table rows) here.
fn domain(err: &ValidationError) -> &'static str {
    match err {
        ValidationError::KopiaArgNotAllowed { .. }
        | ValidationError::MutuallyExclusive { .. }
        | ValidationError::MissingRequiredField { .. }
        | ValidationError::InvalidFieldValue { .. }
        | ValidationError::Immutable { .. } => "field",
        ValidationError::Repository(_) => "Repository",
        ValidationError::Schedule(_) => "Schedule",
        ValidationError::Identity(_) => "Identity",
        ValidationError::Expr(_) => "Expr",
        ValidationError::Replication(_) => "Replication",
        ValidationError::Policy(_) => "Policy",
        ValidationError::Snapshot(_) => "Snapshot",
        ValidationError::Restore(_) => "Restore",
        ValidationError::Seed(_) => "Seed",
        // Newer than the flat enum, so the table has no rows for these.
        ValidationError::Route(_) => "Route",
        ValidationError::ServerAccess(_) => "ServerAccess",
    }
}

#[test]
fn every_former_variant_keeps_its_display_source_and_domain() {
    let table: Vec<Row> = [
        field_and_repository::rows(),
        identity_and_expr::rows(),
        workload::rows(),
    ]
    .concat();
    assert_eq!(table.len(), 65, "the flat enum had 65 variants");
    let mut names: Vec<&str> = table.iter().map(|(n, ..)| *n).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 65, "each former variant appears exactly once");
    for (name, want_domain, err, want_display) in table {
        assert_eq!(err.to_string(), want_display, "Display drifted for {name}");
        assert!(
            std::error::Error::source(&err).is_none(),
            "{name} must expose no source(), as the flat variant did"
        );
        assert_eq!(domain(&err), want_domain, "{name} is in the wrong domain");
    }
}
