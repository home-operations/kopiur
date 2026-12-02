//! Pure parsers for flag-or-env process configuration, shared by every Kopiur
//! binary that reads its settings through clap (`kopiur-controller`,
//! `kopiur-ui`), so one boolish vocabulary and one "empty means unset" rule hold
//! across all of them. Pure `std`.

/// clap value parser for a boolean flag-or-env field whose default is `D`.
///
/// Accepts the boolish value set (`true`/`t`/`yes`/`y`/`on`/`1` and
/// `false`/`f`/`no`/`n`/`off`/`0`, case-insensitive).
///
/// **An empty value means "unset", so it resolves to `D`.** Helm renders a
/// nulled value as `KOPIUR_X=""`, and clap consults the environment and runs
/// this parser before any `default_value_t` could rescue it — mapping `""` to a
/// fixed `false` would silently flip a default-on flag off. `D` must match the
/// flag's own `default_value_t`.
///
/// ```
/// use kopiur_api::env::flag_bool;
///
/// assert_eq!(flag_bool::<true>(""), Ok(true));
/// assert_eq!(flag_bool::<false>("YES"), Ok(true));
/// assert!(flag_bool::<false>("maybe").is_err());
/// ```
pub fn flag_bool<const D: bool>(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "" => Ok(D),
        "true" | "t" | "yes" | "y" | "on" | "1" => Ok(true),
        "false" | "f" | "no" | "n" | "off" | "0" => Ok(false),
        _ => Err(format!(
            "'{value}' is not a valid boolean; use true/false (also accepted: 1/0, yes/no, \
             on/off); unset it or leave it empty for the default"
        )),
    }
}

#[cfg(test)]
mod tests;
