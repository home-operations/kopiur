//! Kubernetes `Quantity` → bytes / MiB: the one Quantity parser every Kopiur
//! sizing path (cache budgets, admission, staged-PVC sizing) shares.

const MIB: i128 = 1024 * 1024;

/// Parse any valid Kubernetes `Quantity` (binary/decimal SI suffixes, decimal
/// mantissas like `1.5Gi`, exponents like `1e9`, milli) into bytes,
/// rounded away from zero to a whole byte exactly as Kubernetes'
/// `Quantity.Value()` does. `None` when it does not parse.
///
/// `kube_quantity` validates the syntax, but its `to_bytes_i128` truncates a
/// decimal mantissa BEFORE scaling (`1.5Gi` → 1 GiB) and refuses milli, so the
/// value comes from its `f64` rendering — exact for every magnitude below 2^53
/// bytes (8 PiB) — and only larger, necessarily integral-mantissa quantities use
/// the exact integer path.
pub fn quantity_to_bytes(q: &str) -> Option<i128> {
    /// 2^53: every integer below it is exactly representable as `f64`.
    const F64_EXACT: f64 = 9_007_199_254_740_992.0;
    let parsed = kube_quantity::ParsedQuantity::try_from(q.trim()).ok()?;
    let bytes = parsed.to_bytes_f64()?;
    if bytes.abs() < F64_EXACT {
        let whole = if bytes < 0.0 {
            bytes.floor()
        } else {
            bytes.ceil()
        };
        // In range by the guard above, so the cast is lossless.
        return Some(whole as i128);
    }
    parsed.to_bytes_i128()
}

/// Parse a Kubernetes quantity into whole MiB, rounding down. `None` when it does
/// not parse or is negative.
pub fn quantity_to_mib(q: &str) -> Option<i64> {
    let bytes = quantity_to_bytes(q)?;
    if bytes < 0 {
        return None;
    }
    i64::try_from(bytes / MIB).ok()
}
