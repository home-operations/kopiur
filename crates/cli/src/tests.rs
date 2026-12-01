use clap::CommandFactory;

#[test]
fn clap_tree_is_internally_consistent() {
    // clap's own debug_assert catches conflicting flags/ids at build time.
    super::Cli::command().debug_assert();
}
