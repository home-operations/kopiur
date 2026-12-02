//! Kubernetes `Quantity` → bytes / MiB: the one Quantity parser every Kopiur
//! sizing path (cache budgets, admission, staged-PVC sizing) shares.

const MIB: i128 = 1024 * 1024;

/// Parse a Kubernetes `Quantity` (binary/decimal SI suffixes up to `P`/`Pi`,
/// decimal mantissas like `1.5Gi`, exponents like `1e9`, milli) into bytes,
/// rounded away from zero to a whole byte as Kubernetes' `Quantity.Value()`
/// does — never DOWN, because callers size volumes from it. `None` when it does
/// not parse (`kube_quantity` 0.9 rejects the `E`/`Ei` suffixes).
///
/// `kube_quantity` validates the syntax, but its `to_bytes_i128` truncates a
/// decimal mantissa BEFORE scaling (`1.5Gi` → 1 GiB) and refuses milli, so the
/// value comes from its `f64` rendering, rounded outward. Below 2^53 bytes
/// (8 PiB) that is exact to the byte. At or above it `f64` can be off by a few
/// bytes, so the result is the larger of the outward-rounded `f64` and the
/// integer path (exact for an integral mantissa, truncated for a fractional
/// one) — it can over-, but never under-, state the size.
pub fn quantity_to_bytes(q: &str) -> Option<i128> {
    /// 2^53: every integer below it is exactly representable as `f64`.
    const F64_EXACT: f64 = 9_007_199_254_740_992.0;
    let parsed = kube_quantity::ParsedQuantity::try_from(q.trim()).ok()?;
    let bytes = parsed.to_bytes_f64()?;
    // `as` saturates at the i128 bounds, so the cast cannot wrap.
    let outward = if bytes < 0.0 {
        bytes.floor()
    } else {
        bytes.ceil()
    } as i128;
    if bytes.abs() < F64_EXACT {
        return Some(outward);
    }
    // Away from zero: the larger magnitude of the two readings.
    Some(match parsed.to_bytes_i128() {
        Some(exact) if bytes < 0.0 => exact.min(outward),
        Some(exact) => exact.max(outward),
        None => outward,
    })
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
