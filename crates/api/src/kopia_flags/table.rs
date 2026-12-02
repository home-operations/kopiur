//! The reviewed flag tables. One `const` per kopia command (or shared group), one
//! row per flag kopia's help lists for it, in help order. Edit these when the
//! ratchet tests name a flag: decide, write the reason, done.

use super::{Arity, FlagDisposition, FlagSpec};

mod inspect;
mod maintenance;
mod policy;
mod repository;
mod server;
mod snapshot;
mod storage;

pub(super) use inspect::*;
pub(super) use maintenance::*;
pub(super) use policy::*;
pub(super) use repository::*;
pub(super) use server::*;
pub(super) use snapshot::*;
pub(super) use storage::*;

const B: Arity = Arity::Bool;
const V: Arity = Arity::Value;

const fn modeled(name: &'static str, arity: Arity, spec_path: &'static str) -> FlagSpec {
    FlagSpec {
        name,
        short: None,
        arity,
        disposition: FlagDisposition::Modeled { spec_path },
    }
}

const fn owned(name: &'static str, arity: Arity, why: &'static str) -> FlagSpec {
    FlagSpec {
        name,
        short: None,
        arity,
        disposition: FlagDisposition::OwnedByKopiur { why },
    }
}

const fn global(name: &'static str, arity: Arity, why: &'static str) -> FlagSpec {
    FlagSpec {
        name,
        short: None,
        arity,
        disposition: FlagDisposition::Global { why },
    }
}

const fn rejected(
    name: &'static str,
    arity: Arity,
    why: &'static str,
    use_instead: Option<&'static str>,
) -> FlagSpec {
    FlagSpec {
        name,
        short: None,
        arity,
        disposition: FlagDisposition::Rejected { why, use_instead },
    }
}

const fn unmodeled(name: &'static str, arity: Arity, why: &'static str) -> FlagSpec {
    FlagSpec {
        name,
        short: None,
        arity,
        disposition: FlagDisposition::Unmodeled { why },
    }
}

/// Attach a single-letter alias.
const fn short(mut spec: FlagSpec, c: char) -> FlagSpec {
    spec.short = Some(c);
    spec
}

// Reasons repeated across tables.
const JSON: &str = "Kopiur parses kopia's JSON output; without it the result is unreadable";
const CREDS_ENV: &str = "credentials reach kopia as environment variables projected from the \
     backend's auth Secret, never on the command line where they would show up in the \
     process list and Job spec";
const EMBED: &str = "would copy the credential into kopia's config file on the mover's cache \
     volume, outliving the Secret it came from";
const FLAT: &str = "on-disk layout chosen when the repository was created; kopia's default \
     sharded layout is what Kopiur creates";
const SPEED_DOWN: &str = "RepositoryReplication:spec.sync.maxDownloadSpeedBytesPerSecond";
const SPEED_UP: &str = "RepositoryReplication:spec.sync.maxUploadSpeedBytesPerSecond";
const POINT_IN_TIME: &str = "a read-only view of versioned storage at a past time; Kopiur \
     restores by snapshot, which already pins the point in time";
const ACTIONS: &str = "kopia snapshot actions run inside the mover, which has none of the \
     workload's binaries; Kopiur runs hooks in the workload instead";
const LOG_DETAIL: &str = "per-entry log verbosity in the mover's log; changes no data";
const SCHEDULER: &str = "kopia's own snapshot scheduler never runs in a mover; Kopiur's \
     SnapshotSchedule decides when snapshots happen";
const KEEP: &str = "kopia-side retention would expire snapshots behind Kopiur's back (it pins \
     kopia's keep-* to effectively infinite at the identity scope); retention is GFS on the \
     SnapshotPolicy, enforced by pruning Snapshot CRs";
const REPLACED: &str = "Kopiur REPLACES the per-source policy on every run (delete, then set), \
     so remove/clear has nothing to act on — and kopia 0.23.1's `--clear-ignore` returns \
     before applying the `--add-ignore` beside it, storing an EMPTY list";
const ROOT_TARGET: &str = "Kopiur names the exact source/target itself";

/// Flags kopia accepts on every command.
pub const GLOBAL_FLAGS: &[FlagSpec] = &[
    owned("help", B, "prints help and exits without doing the work"),
    owned(
        "version",
        B,
        "prints the version and exits without doing the work",
    ),
    global(
        "log-file",
        V,
        "where kopia writes its file log; changes no data",
    ),
    global(
        "disable-file-logging",
        B,
        "file logging only; changes no data",
    ),
    global(
        "disable-content-log",
        B,
        "content logging only; changes no data",
    ),
    global(
        "log-dir",
        V,
        "where kopia writes its file logs; changes no data",
    ),
    global("log-level", V, "console log verbosity; changes no data"),
    global("file-log-level", V, "file log verbosity; changes no data"),
    owned(
        "help-full",
        B,
        "prints help and exits without doing the work",
    ),
    owned(
        "config-file",
        V,
        "the mover connects through its own config file; pointing elsewhere would \
         operate on a different repository connection",
    ),
    short(
        owned(
            "password",
            V,
            "the repository password comes from spec.encryption.passwordSecretRef as \
             KOPIA_PASSWORD, never on the command line",
        ),
        'p',
    ),
    owned(
        "persist-credentials",
        B,
        "Kopiur decides per connection whether the password is written beside the config \
         file (only for read-only browse sessions)",
    ),
    owned(
        "use-keyring",
        B,
        "movers have no keyring; the password comes from the repository Secret",
    ),
    global(
        "progress",
        B,
        "progress output on the console only; changes no data",
    ),
];
