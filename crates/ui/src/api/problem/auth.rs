//! Problems for the auth layer's failures: the trusted-proxy identity, the
//! impersonating client, and the CSRF guard.

use super::{ApiError, problem, split_fix};
use crate::auth::csrf::CsrfError;
use crate::auth::identity::AuthError;
use crate::auth::impersonate::ClientBuildError;

impl From<AuthError> for ApiError {
    fn from(error: AuthError) -> Self {
        // The two proxy-secret variants deliberately share one detail as well as
        // one problem type: telling a caller *which* of "no token" and "wrong
        // token" it was hands them a probe for whether a secret is configured.
        let detail = match &error {
            AuthError::ProxySecretMissing | AuthError::ProxySecretMismatch => {
                "the request did not come through the trusted proxy".to_string()
            }
            other => other.to_string(),
        };
        let api = match &error {
            AuthError::NoIdentity { expected_header } => problem(
                401,
                "no-identity",
                "kopiur-ui could not tell who you are.",
                "The request carried no trusted identity.",
                match expected_header {
                    Some(header) => format!(
                        "open the UI through the authenticating proxy, which must set the \
                         {header} header"
                    ),
                    None => "open the UI through the authenticating proxy".to_string(),
                },
            ),
            AuthError::InvalidHeaderValue { header, reason } => problem(
                400,
                "invalid-header-value",
                format!("The {header} header is not a usable identity."),
                format!("{reason}."),
                format!("fix what the authenticating proxy puts in {header}"),
            ),
            AuthError::MalformedGroupsHeader {
                header,
                format,
                reason,
            } => problem(
                400,
                "invalid-header-value",
                format!("The {header} header could not be read as a {format} groups list."),
                format!("{reason}."),
                "set ui.auth.groupsFormat to the encoding your proxy sends: delimited for \
                 oauth2-proxy, base64Json for Envoy Gateway claimToHeaders, json for a plain \
                 JSON array",
            ),
            AuthError::ForbiddenPrincipal { principal, why } => problem(
                403,
                "forbidden-principal",
                format!("kopiur-ui refuses to act as {principal}."),
                format!("{why}."),
                "have the proxy send your real user and groups, and bind kopiur-ui-user to them",
            ),
            AuthError::TooManyGroups { count, max } => problem(
                400,
                "too-many-groups",
                format!("The request asserted {count} groups."),
                format!("kopiur-ui accepts at most {max}."),
                "send fewer groups from the proxy, or set KOPIUR_UI_ALLOWED_GROUPS to the \
                 groups that grant kopiur access",
            ),
            AuthError::ProxySecretMissing | AuthError::ProxySecretMismatch => problem(
                401,
                "proxy-secret",
                "This request did not come through the trusted proxy.",
                "Its X-Kopiur-Proxy-Token was missing or wrong.",
                "open the UI through its proxy; if you run the proxy, give it and kopiur-ui \
                 the same Secret",
            ),
            AuthError::NotWired => problem(
                500,
                "not-wired",
                "kopiur-ui was started without wiring its authentication state.",
                "It cannot tell who any caller is, so it refuses every request.",
                "this is a kopiur-ui bug; report it at \
                 https://github.com/home-operations/kopiur/issues",
            ),
        };
        api.with_detail(detail)
    }
}

impl From<ClientBuildError> for ApiError {
    fn from(error: ClientBuildError) -> Self {
        let detail = error.to_string();
        let api = match &error {
            ClientBuildError::InvalidIdentity(inner) => problem(
                500,
                "client-build",
                "kopiur-ui could not build a Kubernetes client for this caller's identity.",
                format!(
                    "The caller's {} is not a valid impersonation header, so the request was \
                     refused rather than run as the UI's ServiceAccount.",
                    inner.what
                ),
                "this is a bug in kopiur-ui; report it at \
                 https://github.com/home-operations/kopiur/issues",
            ),
            ClientBuildError::Kube(_) => problem(
                500,
                "client-build",
                "kopiur-ui could not build a Kubernetes client from its own configuration.",
                "Its TLS, proxy, or cluster URL settings are not usable.",
                "check the UI's ServiceAccount token mount and any KUBECONFIG or proxy \
                 settings, then restart it",
            ),
        };
        api.with_detail(detail)
    }
}

impl From<CsrfError> for ApiError {
    fn from(error: CsrfError) -> Self {
        let detail = error.to_string();
        // Same discipline as the `OpsError` path: the remediation belongs in
        // `fix`, so it must not be repeated inside `why`.
        let (why, _) = split_fix(&detail);
        problem(
            403,
            "csrf",
            "kopiur-ui refused a change that did not come from its own pages.",
            why,
            match &error {
                CsrfError::MissingRequestHeader => {
                    "use the kopiur UI; scripts must send X-Kopiur-Request: 1"
                }
                CsrfError::WrongContentType { .. } => "send the request body as application/json",
                CsrfError::CrossSite { .. } | CsrfError::OriginMismatch { .. } => {
                    "make the change from the kopiur UI itself"
                }
            },
        )
        .with_detail(error.to_string())
    }
}
