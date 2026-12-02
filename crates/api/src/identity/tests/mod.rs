use super::*;
use crate::error::ValidationError;
use cel::Program;

mod classify_hostname;
mod cluster_hostname;
mod expr_validation;
mod resolution;

fn inputs<'a>(
    name: &'a str,
    ns: &'a str,
    overrides: Option<&'a Identity>,
    defaults: Option<&'a IdentityDefaults>,
    source_path: Option<&'a str>,
) -> IdentityInputs<'a> {
    IdentityInputs {
        object_name: name,
        namespace: ns,
        overrides,
        defaults,
        labels: None,
        annotations: None,
        source_path,
    }
}

fn defaults(host: Option<&str>, user: Option<&str>) -> IdentityDefaults {
    IdentityDefaults {
        cluster: None,
        hostname_expr: host.map(String::from),
        username_expr: user.map(String::from),
    }
}
