use super::*;

use http::header::{HeaderMap, HeaderName, HeaderValue};
use kopiur_ui_model::identity::IdentitySource;

use crate::config::{
    AnonymousIdentity, AuthConfig, AuthMode, DEFAULT_GROUPS_SEPARATOR, GroupsFormat,
};
use std::collections::BTreeSet;

use super::groups::looks_like_base64_json_array;

const USER_HEADER: &str = "x-forwarded-user";
const GROUPS_HEADER: &str = "x-forwarded-groups";
const EMAIL_HEADER: &str = "x-forwarded-email";

fn header_cfg() -> AuthConfig {
    AuthConfig {
        mode: AuthMode::Headers {
            user: HeaderName::from_static(USER_HEADER),
            groups: Some(HeaderName::from_static(GROUPS_HEADER)),
            anonymous_fallback: None,
        },
        groups_separator: DEFAULT_GROUPS_SEPARATOR.to_string(),
        groups_format: crate::config::GroupsFormat::Delimited,
        email_header: Some(HeaderName::from_static(EMAIL_HEADER)),
        extra_keys: Vec::new(),
        allowed_groups: None,
        proxy_secret: None,
    }
}

fn anonymous_cfg(user: &str, groups: &[&str]) -> AuthConfig {
    AuthConfig {
        mode: AuthMode::AnonymousOnly(AnonymousIdentity {
            user: user.to_string(),
            groups: groups.iter().map(|g| (*g).to_string()).collect(),
        }),
        groups_separator: DEFAULT_GROUPS_SEPARATOR.to_string(),
        groups_format: crate::config::GroupsFormat::Delimited,
        email_header: None,
        extra_keys: Vec::new(),
        allowed_groups: None,
        proxy_secret: None,
    }
}

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.append(
            HeaderName::try_from(*name).expect("test header name"),
            HeaderValue::from_str(value).expect("test header value"),
        );
    }
    map
}

mod groups_format;
mod identity_source;
mod principal_validation;
