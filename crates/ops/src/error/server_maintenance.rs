//! [`ServerRunsMaintenance`]: a maintenance run Kopiur cannot start.

/// A maintenance run was asked for on a repository behind a kopia server.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "{repository} is behind a kopia server, and whoever runs that server runs its maintenance: \
     kopia refuses it to clients, so Kopiur has none to start. Fix: ask them, or run \
     `kopia maintenance run` on the server's own machine"
)]
pub struct ServerRunsMaintenance {
    /// The repository, as `Kind/name`.
    pub repository: String,
}
