//! The webhook's runtime configuration: the clap surface ([`WebhookArgs`])
//! plus the names of every environment variable it reads. Every knob is a
//! `--flag` with its env var as fallback (flag > env > default); the env names
//! are the chart contract (`webhook-deployment.tpl`) and must never change.

use std::net::SocketAddr;

use clap::Parser;

/// Address the webhook server binds to.
pub const WEBHOOK_ADDR_ENV: &str = "KOPIUR_WEBHOOK_ADDR";
/// PEM cert chain path; presence (with the key) enables TLS.
pub const WEBHOOK_TLS_CERT_ENV: &str = "KOPIUR_WEBHOOK_TLS_CERT";
/// PEM private key path.
pub const WEBHOOK_TLS_KEY_ENV: &str = "KOPIUR_WEBHOOK_TLS_KEY";

/// Default bind address when [`WEBHOOK_ADDR_ENV`] is unset (k8s requires HTTPS
/// for admission; the chart maps Service 443 → this container port). Dual-stack
/// `[::]` so a single bind serves both IPv4 and IPv6 API servers (a wildcard
/// IPv6 bind also accepts IPv4 on Linux when `net.ipv6.bindv6only=0`, the
/// default); override to `0.0.0.0:8443` only where IPv6 is disabled in the pod
/// network namespace.
pub const DEFAULT_ADDR: &str = "[::]:8443";

/// How often the TLS server re-reads its cert/key files so an operator-rotated
/// serving leaf (the `webhook.tls.mode: self` path — the controller rewrites the
/// mounted Secret) is picked up without a pod restart. Rotation is rare and the
/// reload is a cheap PEM read, so a calm cadence is plenty.
pub const TLS_RELOAD_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

/// The webhook's command-line/environment surface (flag > env > default).
///
/// No empty-string filtering is needed here: the chart hardcodes the TLS paths
/// (`/tls/tls.crt`, `/tls/tls.key`), and an empty path fails at
/// `RustlsConfig::from_pem_file` exactly like the pre-clap env reads did.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "kopiur-webhook",
    version,
    about = "Kopiur admission webhook server"
)]
pub struct WebhookArgs {
    /// Bind address for the admission server.
    #[arg(long, env = WEBHOOK_ADDR_ENV, default_value = DEFAULT_ADDR, value_parser = parse_webhook_addr)]
    pub addr: SocketAddr,

    /// PEM cert chain path; together with --tls-key, enables HTTPS.
    #[arg(long, env = WEBHOOK_TLS_CERT_ENV)]
    pub tls_cert: Option<String>,

    /// PEM private key path; together with --tls-cert, enables HTTPS.
    #[arg(long, env = WEBHOOK_TLS_KEY_ENV)]
    pub tls_key: Option<String>,
}

/// Value parser for [`WEBHOOK_ADDR_ENV`]/`--addr`. A typo'd bind address must
/// fail loudly at startup with the what/why/fix, mirroring the controller's
/// `KOPIUR_HTTP_ADDR` contract — never silently bind the default. An EMPTY
/// value means "unset" (the default): the chart can render an env var as `""`,
/// and clap consults the env before any downstream filter could run.
fn parse_webhook_addr(value: &str) -> Result<SocketAddr, String> {
    let value = if value.is_empty() {
        DEFAULT_ADDR
    } else {
        value
    };
    value.parse::<SocketAddr>().map_err(|_| {
        format!(
            "KOPIUR_WEBHOOK_ADDR='{value}' is not a valid address. Fix: use host:port, e.g. \
             0.0.0.0:8443 for IPv4-only hosts, or unset it for the default [::]:8443"
        )
    })
}

#[cfg(test)]
mod tests;
