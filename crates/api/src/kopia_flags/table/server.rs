//! Flag tables for `kopia server start`.

use super::*;

pub(in crate::kopia_flags) const SERVER_START: &[FlagSpec] = &[
    rejected(
        "html",
        V,
        "serves arbitrary HTML from the repository server",
        None,
    ),
    owned(
        "ui",
        B,
        "Kopiur enables kopia's UI on the repository server it runs for spec.server",
    ),
    unmodeled("grpc", B, "kopia's gRPC API; on by default"),
    unmodeled("control-api", B, "kopia's control API; on by default"),
    unmodeled(
        "refresh-interval",
        V,
        "how often the server refreshes repository status",
    ),
    unmodeled(
        "max-concurrency",
        V,
        "server goroutine cap; kopia's default is fine",
    ),
    unmodeled(
        "server-control-username",
        V,
        "control-API credentials; the control API is not exposed through the Service",
    ),
    unmodeled(
        "server-control-password",
        V,
        "control-API credentials; the control API is not exposed through the Service",
    ),
    rejected(
        "tls-cert-file",
        V,
        "in-pod TLS conflicts with the always-on `--insecure`; terminate TLS at your ingress",
        Some("Repository:spec.server.service"),
    ),
    rejected(
        "tls-key-file",
        V,
        "in-pod TLS conflicts with the always-on `--insecure`; terminate TLS at your ingress",
        Some("Repository:spec.server.service"),
    ),
    unmodeled(
        "persistent-logs",
        B,
        "writes server logs to a file in the (ephemeral) pod",
    ),
    unmodeled(
        "ui-preferences-file",
        V,
        "where the UI stores its preferences; ephemeral in the pod",
    ),
    unmodeled(
        "shutdown-grace-period",
        V,
        "grace period on shutdown; the pod's termination grace applies anyway",
    ),
    rejected(
        "kopiaui-notifications",
        B,
        "desktop KopiaUI integration; prints notifications to stdout",
        None,
    ),
    owned(
        "address",
        V,
        "the server binds where the Service Kopiur creates expects it",
    ),
    modeled("server-username", V, "Repository:spec.server.auth"),
    owned(
        "server-password",
        V,
        "appended at exec time from spec.server.auth's Secret, never in the Pod spec",
    ),
];

// --- storage backends ---------------------------------------------------------
