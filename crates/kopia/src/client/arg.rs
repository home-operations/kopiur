//! One kopia argument, marked as printable or secret, and the redaction of the errors
//! and log lines this crate writes.
//!
//! Almost every secret reaches kopia through the environment. The few it only takes as a
//! flag are carried as [`Arg::Secret`], so that no caller has to remember which command
//! lines must not be printed.
//!
//! Two things are out of reach. The process list shows a secret argument while kopia
//! runs. And `kopia server start` replaces this process, so what it prints goes straight
//! to the pod's log and never passes a [`Redactor`].

use std::borrow::Cow;
use std::fmt;

/// What a secret prints as.
const REDACTED: &str = "***";

/// One argument on kopia's command line.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Arg {
    /// Safe to show in an error or a log.
    Plain(String),
    /// Passed to kopia verbatim, printed as `***`.
    Secret(String),
}

impl Arg {
    /// The real value, for the process and nothing else.
    pub(super) fn expose(&self) -> &str {
        match self {
            Arg::Plain(value) | Arg::Secret(value) => value,
        }
    }

    fn shown(&self) -> &str {
        match self {
            Arg::Plain(value) => value,
            Arg::Secret(_) => REDACTED,
        }
    }
}

impl fmt::Debug for Arg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.shown(), f)
    }
}

/// Mark a whole argv as printable: what every pure argv builder returns.
pub(super) fn plain(args: &[String]) -> Vec<Arg> {
    args.iter().cloned().map(Arg::Plain).collect()
}

/// The argv as errors name it: space-joined, secrets as `***`.
pub(super) fn display_args(args: &[Arg]) -> String {
    let shown: Vec<&str> = args.iter().map(Arg::shown).collect();
    shown.join(" ")
}

/// Removes an argv's secrets from text kopia prints. kopia's flag parser quotes the
/// argument it rejects, so a secret can come back on stderr, and stderr ends up both in
/// the log and in the error.
#[derive(Clone)]
pub(super) struct Redactor(Vec<String>);

impl Redactor {
    pub(super) fn for_args(args: &[Arg]) -> Self {
        let secrets = args.iter().filter_map(|arg| match arg {
            Arg::Plain(_) => None,
            // Replacing "" would insert `***` between all characters.
            Arg::Secret(value) => (!value.is_empty()).then(|| value.clone()),
        });
        Self(secrets.collect())
    }

    pub(super) fn redact<'t>(&self, text: &'t str) -> Cow<'t, str> {
        self.0.iter().fold(Cow::Borrowed(text), |text, secret| {
            if text.contains(secret.as_str()) {
                Cow::Owned(text.replace(secret.as_str(), REDACTED))
            } else {
                text
            }
        })
    }
}
