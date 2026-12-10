use super::*;

fn scan(file: &str, src: &str) -> Vec<Finding> {
    let scrubbed = scan::scrub_lines(&scan::strip_cfg_test_lines(src));
    scan_source(file, src, &scrubbed)
}

const SYNC_GAUGE: &str = r#"
fn build(m: &Meter) {
    let g = m
        .i64_gauge("kopiur_repo_size_bytes")
        .build();
}
"#;

const SYNC_COUNTER_WITH_NAME: &str = r#"
fn inc(&self, ns: &str, name: &str) {
    self.c.add(
        1,
        &[
            KeyValue::new("namespace", ns.to_string()),
            KeyValue::new("name", name.to_string()),
        ],
    );
}
"#;

#[test]
fn rule_g_flags_a_sync_gauge_by_its_metric_name() {
    let got = scan("crates/controller/src/metrics/repository.rs", SYNC_GAUGE);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].rule, Rule::SyncGauge);
    assert_eq!(got[0].key, "kopiur_repo_size_bytes");
    assert_eq!(got[0].line, 4);
}

#[test]
fn rule_g_ignores_observable_gauges() {
    let src = r#"fn f(m: &Meter) { m.i64_observable_gauge("kopiur_resource_phase"); }"#;
    assert!(scan("crates/controller/src/metrics.rs", src).is_empty());
}

#[test]
fn rule_l_flags_an_identity_label_and_not_a_closed_set_one() {
    let got = scan(
        "crates/controller/src/metrics/snapshot.rs",
        SYNC_COUNTER_WITH_NAME,
    );
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].rule, Rule::IdentityLabel);
    assert_eq!(got[0].key, "name");
}

/// Greptile on #862: only the first constructor on a line used to be read,
/// so an identity label after a closed-set one slipped through.
#[test]
fn rule_l_reads_every_constructor_on_a_line() {
    let src = r#"fn f() { c.add(1, &[KeyValue::new("namespace", ns), KeyValue::new("name", n), KeyValue::new("policy", p)]); }"#;
    let got = scan("crates/controller/src/metrics/snapshot.rs", src);
    let keys: Vec<&str> = got.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(keys, ["name", "policy"], "{got:?}");
}

#[test]
fn rule_g_reads_every_builder_on_a_line() {
    let src = r#"fn f(m: &Meter) { (m.i64_gauge("kopiur_a").build(), m.i64_gauge("kopiur_b").build()); }"#;
    let got = scan("crates/controller/src/metrics.rs", src);
    let keys: Vec<&str> = got.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(keys, ["kopiur_a", "kopiur_b"], "{got:?}");
}

#[test]
fn rule_l_reads_a_key_rustfmt_moved_to_the_next_line() {
    let src = "fn f() {\n    let a = [opentelemetry::KeyValue::new(\n        \"policy\",\n        p.to_string(),\n    )];\n}\n";
    let got = scan("crates/ui/src/metrics.rs", src);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].key, "policy");
}

#[test]
fn rule_l_exempts_the_store_backed_and_bound_modules() {
    for file in [
        "crates/controller/src/metrics/observers/policy.rs",
        "crates/controller/src/metrics/bound.rs",
        "crates/controller/src/metrics/bound/instruments.rs",
    ] {
        assert!(scan(file, SYNC_COUNTER_WITH_NAME).is_empty(), "{file}");
    }
}

#[test]
fn comments_strings_and_test_code_are_not_flagged() {
    let src = r#"
// m.i64_gauge("kopiur_commented_out")
fn f() { let s = "KeyValue::new(\"name\", x)"; }
#[cfg(test)]
mod t { fn g(m: &Meter) { m.i64_gauge("kopiur_fixture"); } }
"#;
    assert!(scan("crates/controller/src/metrics.rs", src).is_empty());
}

fn entry(rule: Rule, file: &str, key: &str) -> Entry {
    Entry {
        rule,
        file: file.into(),
        key: key.into(),
        reason: "reviewed".into(),
    }
}

#[test]
fn evaluate_fails_uncovered_stale_and_duplicate_entries() {
    let f = "crates/controller/src/metrics/leader.rs";
    let findings = scan(
        f,
        &SYNC_GAUGE.replace("kopiur_repo_size_bytes", "kopiur_leader_is_leader"),
    );
    let ok = Allowlist {
        allow: vec![entry(Rule::SyncGauge, f, "kopiur_leader_is_leader")],
    };
    assert!(evaluate(&findings, &ok).ok());

    let uncovered = evaluate(&findings, &Allowlist::default());
    assert_eq!(uncovered.uncovered.len(), 1);

    let stale = Allowlist {
        allow: vec![
            entry(Rule::SyncGauge, f, "kopiur_leader_is_leader"),
            entry(Rule::SyncGauge, f, "kopiur_gone"),
        ],
    };
    assert_eq!(evaluate(&findings, &stale).stale.len(), 1);

    let dup = Allowlist {
        allow: vec![
            entry(Rule::SyncGauge, f, "kopiur_leader_is_leader"),
            entry(Rule::SyncGauge, f, "kopiur_leader_is_leader"),
        ],
    };
    assert_eq!(evaluate(&findings, &dup).duplicates.len(), 1);
}

/// The ratchet against the real tree: no new sync gauge or object-identity
/// label without a reviewed reason, and no stale reason left behind.
#[test]
fn working_tree_passes() {
    let allow: Allowlist = crate::yaml::load_checked_in(ALLOWLIST_REL).expect("allowlist");
    let report = evaluate(&collect().expect("scan"), &allow);
    assert!(report.ok(), "{report:#?}");
}
