use super::*;
use std::sync::atomic::Ordering;
use std::time::Duration;

use http::HeaderName;

use crate::config::{
    AnonymousIdentity, AuthConfig, AuthMode, CacheLimits, DEFAULT_ADDR, DEFAULT_CLIENT_CACHE_SIZE,
    DEFAULT_GROUPS_SEPARATOR, DEFAULT_MAX_DOWNLOAD_BYTES, DEFAULT_MAX_EXEC_GLOBAL,
    DEFAULT_MAX_EXEC_PER_IDENTITY, DEFAULT_MAX_MANIFEST_BYTES, DEFAULT_MAX_SESSION_STARTS,
    DEFAULT_OPS_ADDR, DEFAULT_SAR_CACHE_SIZE, DEFAULT_SNAPSHOT_LIST_CAP, SessionLimits,
};

fn config(extra_keys: &[&str]) -> UiConfig {
    UiConfig {
        addr: DEFAULT_ADDR.parse().expect("default addr"),
        ops_addr: DEFAULT_OPS_ADDR.parse().expect("default ops addr"),
        auth: AuthConfig {
            mode: AuthMode::AnonymousOnly(AnonymousIdentity {
                user: "viewer".to_string(),
                groups: Vec::new(),
            }),
            groups_separator: DEFAULT_GROUPS_SEPARATOR.to_string(),
            groups_format: crate::config::GroupsFormat::Delimited,
            email_header: None,
            extra_keys: extra_keys.iter().map(|k| (*k).to_string()).collect(),
            allowed_groups: None,
            proxy_secret: None,
        },
        operator_namespace: None,
        mover_image: None,
        mover_image_pull_secrets: Vec::new(),
        cache_enabled: true,
        session: SessionLimits {
            ttl: Duration::from_secs(900),
            ready_timeout: Duration::from_secs(300),
            max_starts: DEFAULT_MAX_SESSION_STARTS,
            max_exec_per_identity: DEFAULT_MAX_EXEC_PER_IDENTITY,
            max_exec_global: DEFAULT_MAX_EXEC_GLOBAL,
        },
        download_max_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
        download_chunk_timeout: Duration::from_secs(60),
        manifest_max_bytes: DEFAULT_MAX_MANIFEST_BYTES,
        snapshot_list_cap: DEFAULT_SNAPSHOT_LIST_CAP,
        client_cache: CacheLimits {
            size: DEFAULT_CLIENT_CACHE_SIZE,
            ttl: Duration::from_secs(600),
        },
        sar_ttl: Duration::from_secs(60),
        sar_cache_size: DEFAULT_SAR_CACHE_SIZE,
        tls: None,
        cors_origins: Vec::new(),
    }
}

mod impersonation_targets;
mod log_strings;
mod readiness;
