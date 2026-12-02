//! Message formatting shared by the checks' text: object labels and capped
//! lists.

/// `ns/name`, with the namespace omitted for cluster-scoped objects.
pub(super) fn object_label(kind: &str, meta: &kube::core::ObjectMeta) -> String {
    format!(
        "{kind} {}/{}",
        meta.namespace.clone().unwrap_or_default(),
        meta.name.clone().unwrap_or_default()
    )
}

/// Join at most `cap` items, summarizing the rest.
pub(super) fn join_capped(items: &[String], cap: usize) -> String {
    if items.len() <= cap {
        return items.join("; ");
    }
    format!("{}; (+{} more)", items[..cap].join("; "), items.len() - cap)
}
