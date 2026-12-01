use super::*;

#[test]
fn scope_flag_suffix_matches_kubectl_flags() {
    assert_eq!(Scope::Namespace("media".into()).flag_suffix(), " -n media");
    assert_eq!(Scope::All.flag_suffix(), " -A");
}

#[test]
fn merge_patch_params_carries_the_managers_name_and_never_forces() {
    let params = merge_patch_params("kubectl-kopiur");
    assert_eq!(params.field_manager.as_deref(), Some("kubectl-kopiur"));
    assert!(!params.force, "a merge patch must not force-take ownership");
    assert!(!params.dry_run);
}
