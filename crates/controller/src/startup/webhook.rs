//! Self-managed webhook TLS (`webhook.tls.mode: self`): assembling its config
//! from the resolved controller config, the best-effort boot attempt, and the
//! background drift/rotation loop.

use kube::Client;

use crate::config;
use crate::webhook_tls;

/// Self-managed webhook TLS (`webhook.tls.mode: self`): mint the serving cert
/// and inject the caBundle so the API server trusts the webhook — no
/// cert-manager. Best-effort at boot (the webhook configs may not exist yet on
/// a first apply); a slow background task then handles drift + leaf rotation.
/// Absent the managed-mode config, this is a no-op (cert-manager / manual mode).
pub(super) async fn boot_webhook_tls(client: &Client, config: &config::ControllerConfig) {
    let Some(webhook_tls) = webhook_tls_config(config) else {
        return;
    };
    let ns = webhook_tls.namespace.clone();
    let boot_ok = match webhook_tls::ensure(client, &webhook_tls).await {
        Ok(()) => {
            tracing::info!(namespace = %ns, "self-managed webhook TLS ready");
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "initial webhook TLS setup failed; retrying shortly");
            false
        }
    };
    spawn_webhook_tls_reconcile(client.clone(), webhook_tls, boot_ok);
}

/// Assemble the [`webhook_tls::WebhookTlsConfig`] from the resolved controller
/// config, or `None` when the chart did not enable self-managed webhook TLS
/// (cert-manager / manual mode, or off-chart). Requires the managed gate plus a
/// known operator namespace and both webhook-configuration names; a partial
/// config is treated as not-managed and logged, rather than guessed. Pure over
/// its input, so the skip decisions are unit-testable.
fn webhook_tls_config(config: &config::ControllerConfig) -> Option<webhook_tls::WebhookTlsConfig> {
    if !config.webhook_tls_managed {
        return None;
    }

    let namespace = match &config.operator_namespace {
        Some(ns) => ns.clone(),
        None => {
            tracing::warn!(
                "{} is set but {} is unset; skipping self-managed webhook TLS",
                config::WEBHOOK_TLS_MANAGED_ENV,
                config::OPERATOR_NAMESPACE_ENV
            );
            return None;
        }
    };
    let (Some(validating_config), Some(mutating_config)) = (
        config.webhook_validating_config.clone(),
        config.webhook_mutating_config.clone(),
    ) else {
        tracing::warn!(
            "self-managed webhook TLS requested but {}/{} are unset; skipping",
            config::WEBHOOK_VALIDATING_CONFIG_ENV,
            config::WEBHOOK_MUTATING_CONFIG_ENV
        );
        return None;
    };

    Some(webhook_tls::WebhookTlsConfig {
        namespace,
        secret_name: config.webhook_secret_name.clone(),
        service_name: config.webhook_service_name.clone(),
        validating_config,
        mutating_config,
    })
}

/// Drive [`webhook_tls::ensure`] in the background so the serving leaf rotates
/// before expiry and the `caBundle` self-heals if anything overwrites it.
///
/// The cadence is adaptive: after a success it waits the slow steady-state
/// interval ([`config::WEBHOOK_TLS_RECONCILE_INTERVAL`]); after a failure it
/// retries soon ([`config::WEBHOOK_TLS_RETRY_INTERVAL`]). This matters at boot —
/// if the webhook configurations aren't registered yet when the controller
/// starts, the first inject fails, and a fixed slow tick would leave admission
/// untrusted for hours. `boot_ok` seeds the first wait from the boot attempt's
/// result. Errors are logged, never fatal (degrade-not-crash).
fn spawn_webhook_tls_reconcile(client: Client, cfg: webhook_tls::WebhookTlsConfig, boot_ok: bool) {
    tokio::spawn(async move {
        let mut ok = boot_ok;
        loop {
            let delay = if ok {
                config::WEBHOOK_TLS_RECONCILE_INTERVAL
            } else {
                config::WEBHOOK_TLS_RETRY_INTERVAL
            };
            tokio::time::sleep(delay).await;
            ok = match webhook_tls::ensure(&client, &cfg).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(error = %e, "webhook TLS reconcile failed; will retry soon");
                    false
                }
            };
        }
    });
}
