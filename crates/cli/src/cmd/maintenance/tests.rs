use super::*;
use crate::cli::RepositoryKindArg;

fn args(
    name: Option<&str>,
    repository: Option<&str>,
    kind: RepositoryKindArg,
) -> MaintenanceRunArgs {
    MaintenanceRunArgs {
        name: name.map(str::to_string),
        repository: repository.map(str::to_string),
        repository_kind: kind,
        full: false,
        wait: false,
        timeout: None,
    }
}

#[test]
fn target_follows_the_flag_the_user_gave() {
    assert_eq!(
        target_of(&args(
            Some("nas-maint"),
            None,
            RepositoryKindArg::Repository
        )),
        MaintenanceTarget::Named("nas-maint".into())
    );
    assert_eq!(
        target_of(&args(
            None,
            Some("shared"),
            RepositoryKindArg::ClusterRepository
        )),
        MaintenanceTarget::ByRepository {
            kind: RepositoryKind::ClusterRepository,
            name: "shared".into(),
        }
    );
}
