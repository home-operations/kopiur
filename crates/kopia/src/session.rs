//! The closed command surface of a browse session.
//!
//! A `kubectl kopiur browse` session pod connects to its repository
//! **read-only** ([`crate::KopiaClient::repository_connect_readonly`]) and then
//! only ever executes commands rendered by [`SessionCmd`]. The enum is closed
//! and every transport (the CLI's pod-exec path) builds argv exclusively
//! through [`SessionCmd::argv`], so a mutating kopia verb is *structurally*
//! impossible — the type system, not a denylist, is the guarantee (ADR §5.5).

/// A kopia object id as it appears in manifests. Validated so a repository
/// entry can never smuggle a flag onto the session argv.
///
/// kopia's id space is wider than plain hex: content ids (`k…`/`x…`), indirect
/// ids (`Ix…`), and *section* ids (`S<start>,<length>,<base>`) all appear in
/// real manifests, and entry names carry through into ids that hold `-`, `_`
/// or `.`. The gate is therefore a **deny-list**, not an allow-list: the only
/// threat is argv flag injection (the session never goes through a shell —
/// [`SessionCmd::argv`] is exec'd directly), so a legitimate-but-unforeseen id
/// form must not be rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectId(String);

/// A string that is not a well-formed kopia object id, naming the value and the
/// rule it broke.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid kopia object id {value:?}: {reason}")]
pub struct InvalidObjectId {
    /// The rejected value, verbatim.
    pub value: String,
    /// Which rule it broke (e.g. `must not start with '-'`).
    pub reason: &'static str,
}

impl ObjectId {
    /// Parse an object id read out of a repository manifest, rejecting only
    /// what could subvert the session's argv or its logs: an empty string, a
    /// leading `-` (kopia would read the id as a flag), a `/` (a path, never an
    /// id), whitespace (argv word-splitting in anything that re-renders the
    /// command), and control/non-ASCII bytes (terminal escapes in error text).
    /// Everything else — commas, dashes, dots, underscores — is a shape kopia
    /// itself emits and passes through.
    pub fn parse(s: &str) -> Result<Self, InvalidObjectId> {
        let reject = |reason: &'static str| {
            Err(InvalidObjectId {
                value: s.to_string(),
                reason,
            })
        };
        if s.is_empty() {
            return reject("must not be empty");
        }
        if s.starts_with('-') {
            return reject("must not start with '-', which kopia would read as a flag");
        }
        if s.contains('/') {
            return reject("must not contain '/'");
        }
        if s.bytes().any(|b| b.is_ascii_whitespace()) {
            return reject("must not contain whitespace");
        }
        if s.bytes().any(|b| !b.is_ascii() || b.is_ascii_control()) {
            return reject("must be printable ASCII");
        }
        Ok(Self(s.to_string()))
    }

    /// The validated id, for rendering onto argv.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The ONLY kopia invocations a browse session may issue. Closed enum — the
/// CLI/exec transport renders argv exclusively through this, so a mutating
/// verb is structurally impossible. A new variant cannot compile until
/// [`SessionCmd::argv`] (and its read-only test) accounts for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCmd {
    /// `kopia snapshot list --json --all`: the repository's full snapshot
    /// catalog (every user@host identity), parsed as
    /// [`Vec<SnapshotListEntry>`](crate::SnapshotListEntry).
    SnapshotListJson,
    /// `kopia show <oid>`: a directory object's manifest
    /// ([`DirManifest`](crate::DirManifest) JSON) or a file object's raw bytes.
    ShowObject {
        /// The kopia object id to show (a directory's manifest or a file's
        /// content stream).
        oid: ObjectId,
    },
}

impl SessionCmd {
    /// Render the full argv (binary first) for this command. Exhaustive
    /// `match`: a new session command must decide its argv here to compile.
    pub fn argv(&self, kopia_bin: &str) -> Vec<String> {
        match self {
            SessionCmd::SnapshotListJson => vec![
                kopia_bin.to_string(),
                "snapshot".to_string(),
                "list".to_string(),
                "--json".to_string(),
                "--all".to_string(),
            ],
            SessionCmd::ShowObject { oid } => {
                vec![
                    kopia_bin.to_string(),
                    "show".to_string(),
                    oid.as_str().to_string(),
                ]
            }
        }
    }
}

#[cfg(test)]
mod tests;
