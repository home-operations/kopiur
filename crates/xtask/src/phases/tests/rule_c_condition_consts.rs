use super::*;

// --- Rule C: controller-side condition consts -------------------------------

#[test]
fn rule_c_finds_condition_consts_and_only_those() {
    let hits = condition_consts(
        "pub const PINNED_CONDITION: &str = ;\n\
         pub const PIN_JOB_FAILED_REASON: &str = ;\n\
         const PRIVATE_CONDITION: &str = ;\n\
         pub const HOOKS_SUCCEEDED_CONDITION: &str = ;\n",
    );
    let names: Vec<&str> = hits.iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(names, vec!["PINNED_CONDITION", "HOOKS_SUCCEEDED_CONDITION"]);
}

#[test]
fn rule_c_charges_the_real_controller_consts_and_nothing_hoisted() {
    // The exempt half: still controller-side, so still flagged.
    let findings = collect().expect("collect");
    let flagged: BTreeSet<&str> = findings
        .iter()
        .filter(|f| f.rule == Rule::ControllerCondition)
        .map(|f| f.snippet.as_str())
        .collect();
    assert!(flagged.contains("PINNED_CONDITION"), "{flagged:?}");
    assert!(flagged.contains("SOURCE_STAGED_CONDITION"), "{flagged:?}");

    // The hoisted half: these moved to `kopiur_api::consts` precisely so the CLI
    // can read the same row, so Rule C must NOT see them any more. If one of
    // these ever reappears here, it was un-hoisted and #359 is back.
    for hoisted in [
        "MOVER_PERMITTED_CONDITION",
        "CREDENTIALS_AVAILABLE_CONDITION",
        "SCHEDULE_RUNNABLE_CONDITION",
        "DELETION_HELD_CONDITION",
        "REPOSITORY_WRITABLE_CONDITION",
        "MASS_DELETION_HELD_CONDITION",
    ] {
        assert!(
            !flagged.contains(hoisted),
            "`{hoisted}` is defined controller-side again — it belongs in kopiur_api::consts"
        );
    }
}

#[test]
fn every_registered_gate_condition_lives_in_the_api_crate() {
    // The other half of the same guarantee, asserted from the registry's side:
    // a row in `kopiur_api::gates` naming a condition that Rule C still sees
    // controller-side would mean the two sides disagree about where it lives.
    let findings = collect().expect("collect");
    let flagged: BTreeSet<&str> = findings
        .iter()
        .filter(|f| f.rule == Rule::ControllerCondition)
        .map(|f| f.snippet.as_str())
        .collect();
    for gate in kopiur_api::gates::STRUCTURAL_GATES {
        let screaming = gate
            .condition
            .chars()
            .flat_map(|c| {
                if c.is_ascii_uppercase() {
                    vec!['_', c]
                } else {
                    vec![c.to_ascii_uppercase()]
                }
            })
            .collect::<String>();
        let name = format!("{}_CONDITION", screaming.trim_start_matches('_'));
        assert!(
            !flagged.contains(name.as_str()),
            "gate condition `{}` is still defined controller-side as `{name}`",
            gate.condition
        );
    }
}
