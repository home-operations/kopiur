//! A `kube::Error` in the few words a person reads.

/// **Pure.** A kube error in a few words: `403 Forbidden`, or
/// `500 InternalError: etcd timeout`.
///
/// Never `{e}` on an API error: that prints the whole `Status` struct, which
/// is what put a `Status { status: Some(Failure), … }` dump in the console's
/// doctor report (issue #798) and in every 403 it showed. Every message that
/// quotes a kube error, here and in the CLI, goes through this one function;
/// the whole error stays reachable as the `#[source]`.
pub fn short_kube_error(e: &kube::Error) -> String {
    match e {
        kube::Error::Api(status) => {
            let head = format!("{} {}", status.code, status.reason);
            if status.message.is_empty() {
                head.trim().to_string()
            } else {
                format!("{}: {}", head.trim(), status.message)
            }
        }
        other => other.to_string(),
    }
}
