use super::*;

// --- enum self-discovery ----------------------------------------------------

#[test]
fn the_api_phase_enum_list_matches_the_real_source() {
    // The self-ratchet: a SIXTH CR phase enum cannot be added without this
    // failing, because a phase enum the list does not name is a phase enum none
    // of the five rules cover.
    let discovered = discover_api_phase_enums().expect("api sources");
    let expected: BTreeSet<String> = API_PHASE_ENUMS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(discovered, expected);
}

#[test]
fn discovery_stays_api_scoped_because_of_the_hook_phase_name_collision() {
    // `crates/controller/src/hooks.rs` defines `HookPhase`, a Before/After hook
    // slot with nothing to do with CR status. A workspace-wide `pub enum
    // \w*Phase` sweep would pull it in and flag every hook dispatch. Pin both
    // halves of that reasoning so the scope is not "simplified" away.
    assert!(!phase_enums().contains(&"HookPhase"));
    let controller = crate::scan::sources(&["controller"]).expect("controller sources");
    let found: Vec<String> = controller
        .iter()
        .flat_map(|(_, raw)| declared_phase_enums(&crate::scan::scrub(raw)))
        .collect();
    assert!(
        found.contains(&"HookPhase".to_string()),
        "fixture assumption: controller declares HookPhase; got {found:?}"
    );
}

#[test]
fn the_mover_phase_is_named_explicitly_because_it_is_not_in_the_api_crate() {
    assert!(phase_enums().contains(&MOVER_PHASE));
    let mover = crate::scan::sources(&["mover"]).expect("mover sources");
    let found: Vec<String> = mover
        .iter()
        .flat_map(|(_, raw)| declared_phase_enums(&crate::scan::scrub(raw)))
        .collect();
    assert!(
        found.contains(&MOVER_PHASE.to_string()),
        "MoverPhase is no longer declared in crates/mover; got {found:?}"
    );
}
