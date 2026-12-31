//! `kopia policy list --json` models. Only the target and the retention block
//! are typed: that is what Kopiur reasons about.

use serde::Deserialize;

use super::SnapshotSource;

/// One defined policy from `kopia policy list --json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PolicyEntry {
    /// What the policy applies to. Empty fields widen the scope: no path is a
    /// `user@host` policy, no user either is a host policy, all empty is global.
    pub target: SnapshotSource,
    /// The retention values DEFINED at this target, not the effective ones.
    #[serde(default)]
    pub retention: PolicyRetention,
    /// The policy inherits nothing from less specific scopes.
    #[serde(default, rename = "noParent")]
    pub no_parent: bool,
}

impl PolicyEntry {
    /// The target the way kopia spells it on the command line and in `policy
    /// export` keys.
    pub fn target_spec(&self) -> String {
        let t = &self.target;
        if t.user_name.is_empty() && t.host.is_empty() && t.path.is_empty() {
            "(global)".to_string()
        } else if t.path.is_empty() {
            format!("{}@{}", t.user_name, t.host)
        } else {
            t.identity()
        }
    }
}

/// The six `keep-*` values of a policy. `None` means inherited from the parent
/// scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PolicyRetention {
    /// `--keep-latest`.
    pub keep_latest: Option<i64>,
    /// `--keep-hourly`.
    pub keep_hourly: Option<i64>,
    /// `--keep-daily`.
    pub keep_daily: Option<i64>,
    /// `--keep-weekly`.
    pub keep_weekly: Option<i64>,
    /// `--keep-monthly`.
    pub keep_monthly: Option<i64>,
    /// `--keep-annual`.
    pub keep_annual: Option<i64>,
}

impl PolicyRetention {
    /// All six values.
    pub fn all(&self) -> [Option<i64>; 6] {
        [
            self.keep_latest,
            self.keep_hourly,
            self.keep_daily,
            self.keep_weekly,
            self.keep_monthly,
            self.keep_annual,
        ]
    }
}
