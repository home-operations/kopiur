//! The resolved-config side of startup: the boot log lines, the env forwarded
//! to mover Jobs, and the in-process kopia client factory.

use crate::config;
use crate::context::KopiaClientFactory;

/// Log the resolved install settings. Everything at and after this point reads
/// the pre-resolved config (flags with KOPIUR_* env fallback, parsed in main):
/// defaults applied, empty strings filtered, closed value sets already typed.
/// The startup log lines keep the same shape so operators grepping for them
/// see no change.
pub(super) fn log_resolved_config(config: &config::ControllerConfig) {
    tracing::info!(watch_scope = ?config.watch_scope, "install scope configured");
    log_mover_config(config);
    tracing::info!(operator_namespace = ?config.operator_namespace, "operator namespace configured");
}

/// The mover half of [`log_resolved_config`]: image, ServiceAccount, and role.
fn log_mover_config(config: &config::ControllerConfig) {
    tracing::info!(mover_image = %config.mover_image, "mover image configured");
    tracing::info!(mover_service_account = ?config.mover_service_account, "mover SA configured");
    tracing::info!(
        mover_clusterrole = %config.mover_clusterrole,
        mover_role_kind = %config.mover_role_kind.as_str(),
        "mover role configured"
    );
}

/// The writable base for the controller's in-process kopia cache/logs/config
/// (an emptyDir the chart mounts at the default). Overridable only if that
/// mount is relocated; without it kopia would try $HOME (/nonexistent) on the
/// read-only rootfs and fail to create its cache.
pub(super) fn kopia_client_factory(config: &config::ControllerConfig) -> KopiaClientFactory {
    match &config.kopia_cache_dir {
        Some(dir) => {
            tracing::info!(kopia_cache_dir = %dir, "kopia cache dir overridden");
            KopiaClientFactory::new().with_cache_dir(dir)
        }
        None => KopiaClientFactory::new(),
    }
}

/// Collect the env vars the controller stamps onto every mover `Job` so a mover
/// inherits the controller's telemetry + logging configuration. Two groups:
///
/// - **OTLP** (`OTEL_EXPORTER_OTLP_*`): forwarded only when a collector endpoint
///   is set, so movers stay fully offline (fmt-only) otherwise.
/// - **Logging** (`RUST_LOG`, `KOPIUR_LOG_FORMAT`): forwarded whenever present,
///   regardless of OTLP, so `kubectl logs` on a mover Job honors the same level
///   and format the controller runs with.
///
/// `(name, value)` pairs, de-duplicated by name (the two groups don't overlap).
pub(super) fn collect_mover_env_passthrough() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();

    // OTLP only when a collector is configured.
    if std::env::var(config::OTEL_EXPORTER_OTLP_ENDPOINT).is_ok() {
        env.extend(
            config::OTLP_PASSTHROUGH
                .iter()
                .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v))),
        );
    }

    // Logging always (when set in the controller's env).
    env.extend(
        config::LOG_PASSTHROUGH
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v))),
    );

    env
}
