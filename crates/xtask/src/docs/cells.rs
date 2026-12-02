//! Table-cell rendering for one schema field: its type string, its default,
//! and the escaping that keeps descriptions from breaking the Markdown table.

use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::{
    JSONSchemaProps, JSONSchemaPropsOrArray, JSONSchemaPropsOrBool,
};

/// Human-readable type string for an inline (non-breakout) field.
pub(super) fn type_name(s: &JSONSchemaProps) -> String {
    if s.x_kubernetes_int_or_string == Some(true) {
        return "int-or-string".into();
    }
    if let Some(values) = &s.enum_ {
        let rendered = values
            .iter()
            .map(|v| match &v.0 {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(" | ");
        return format!("enum: {rendered}");
    }
    match s.type_.as_deref() {
        Some("string") => "string".into(),
        Some("boolean") => "boolean".into(),
        Some("integer") => "integer".into(),
        Some("number") => "number".into(),
        Some("array") => {
            let elem = match &s.items {
                Some(JSONSchemaPropsOrArray::Schema(item)) => type_name(item),
                _ => "object".into(),
            };
            format!("[]{elem}")
        }
        Some("object") => match &s.additional_properties {
            Some(JSONSchemaPropsOrBool::Schema(v)) => format!("map[string]{}", type_name(v)),
            _ => "object".into(),
        },
        _ if s.x_kubernetes_preserve_unknown_fields == Some(true) => "object (free-form)".into(),
        _ => "object".into(),
    }
}

/// The Default cell: the schema `default:` (backticked), `**required**`, or `—`,
/// plus any numeric/length/pattern constraints folded into the same cell.
pub(super) fn default_cell(s: &JSONSchemaProps, required: bool) -> String {
    let mut cell = if let Some(d) = &s.default {
        format!("`{}`", render_json(&d.0))
    } else if required {
        "**required**".into()
    } else {
        "—".into()
    };
    let mut constraints = Vec::new();
    if let Some(m) = s.minimum {
        constraints.push(format!("min {}", num(m)));
    }
    if let Some(m) = s.maximum {
        constraints.push(format!("max {}", num(m)));
    }
    if let Some(m) = s.min_length {
        constraints.push(format!("minLength {m}"));
    }
    if let Some(m) = s.max_length {
        constraints.push(format!("maxLength {m}"));
    }
    if let Some(m) = s.min_items {
        constraints.push(format!("minItems {m}"));
    }
    if let Some(m) = s.max_items {
        constraints.push(format!("maxItems {m}"));
    }
    if !constraints.is_empty() {
        cell.push_str(&format!("<br><sub>{}</sub>", constraints.join("; ")));
    }
    cell
}

/// Compactly render a JSON default: strings bare, everything else canonical.
pub(super) fn render_json(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Format an `f64` bound as an integer when it is whole (`0` not `0.0`).
pub(super) fn num(f: f64) -> String {
    if f.fract() == 0.0 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// Escape a value for a Markdown table cell: pipes, newlines, angle brackets.
/// `<br>` inserts are re-emitted after escaping so multi-line descriptions and
/// `<svc>.<ns>` text never break the table.
pub(super) fn escape_cell(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    // Collapse hard-wrapped doc-comment lines into single spaces, then real
    // paragraph breaks (blank line) into <br>.
    escaped
        .replace("\n\n", "<br>")
        .replace('\n', " ")
        .trim()
        .to_string()
}

/// Escape prose (validation messages) that renders outside a table cell.
pub(super) fn escape_prose(s: &str) -> String {
    s.replace('\n', " ").trim().to_string()
}

/// Rewrite rustdoc intra-doc links to plain Markdown. Doc comments are written
/// for rustdoc, so descriptions carry `[`Type`]`, `[`field`](Self::field)`, and
/// `[`crate::consts::X`]` — which render as broken links on the site. Keep the
/// label text (a code span), drop the brackets and any `(target)`.
pub(super) fn strip_rustdoc_links(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            // No closing bracket — emit the '[' literally and stop scanning.
            out.push('[');
            rest = after_open;
            continue;
        };
        let label = &after_open[..close];
        // Only rewrite when the label is a rustdoc-ish token (a code span or a
        // bare path/identifier) — never a real prose `[word]`.
        let looks_rustdoc = label.starts_with('`')
            || (!label.is_empty()
                && label
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '`')));
        if !looks_rustdoc {
            // Leave the bracket as prose and keep scanning after it.
            out.push('[');
            rest = after_open;
            continue;
        }
        // Rustdoc link: keep the label, drop the brackets and any `(target)`.
        let mut tail = &after_open[close + 1..];
        if tail.starts_with('(')
            && let Some(cp) = tail.find(')')
        {
            tail = &tail[cp + 1..];
        }
        out.push_str(label);
        rest = tail;
    }
    out.push_str(rest);
    out
}
