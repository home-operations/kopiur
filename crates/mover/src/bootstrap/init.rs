//! The pure decisions after the first bootstrap connect: whether to proceed,
//! fail, create, or seed ([`bootstrap_init_action`]), which seed outcome a
//! successful connect must report, and whether a failed connect may `create`.

use kopiur_kopia::KopiaErrorClass;

use super::SeedOutcome;

/// What the mover should do about initializing the repository, after its first
/// bootstrap connect. Closed enum + exhaustive `match`: a new outcome cannot
/// compile until every caller accounts for it, which for backup software is the
/// difference between a declined create and a silently emptied repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapInitAction {
    /// The repository is connected and usable as-is — initialize nothing and
    /// carry on with the rest of the bootstrap. The ordinary connect-to-existing
    /// outcome, and the one a standing (non-resuming) `spec.seed` gets on an
    /// already-initialized repository.
    Proceed,
    /// Do not initialize anything — report the failure. Covers a repository
    /// that exists but cannot be opened, a backend that denied or could not be
    /// reached, and the create/seed opt-outs.
    Fail,
    /// Initialize an EMPTY repository here (`kopia repository create`), the
    /// pre-#380 `spec.create.enabled` fallback.
    Create,
    /// Run `spec.seed`: either initializing this repository from its source, or
    /// — when `resume` is set and the backend is already initialized —
    /// finishing a copy a previous attempt started.
    Seed,
}

/// The create permission a bootstrap carries — WHY `create` is allowed, not
/// just whether. Closed, so the create arm of [`bootstrap_init_action`] cannot
/// treat the two grants alike (review wave 2, finding 1b).
///
/// The controller grants create for two very different reasons. On a FIRST
/// bootstrap (`spec.create.enabled`, no pinned `uniqueId`) any miss the connect
/// cannot explain is fair game: kopia's own `create` refuses to overwrite an
/// existing repository, and there is no history to lose. Under a valid
/// `allow-reinitialize` ack the situation is the opposite: the repository WAS
/// once `Ready`, the ack says "the backend is empty, make a new one", and the
/// one thing that must never happen is creating somewhere the ack did not mean —
/// an unbound NFS mount, a wrong bucket prefix, a path that is simply not there.
/// Those all classify `NotFound` too. So [`ReinitAck`](Self::ReinitAck) creates
/// ONLY on a `NotFound` whose stderr carries kopia's "repository not initialized"
/// (the backend answered, and holds no repository), and declines everything else
/// with the connect's real class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateGrant {
    /// Create is not permitted on this launch (spec opt-out, or a once-`Ready`
    /// pin with no valid ack).
    Denied,
    /// The ordinary first-bootstrap permission (`spec.create.enabled` on a
    /// never-bootstrapped repository).
    Enabled,
    /// Create is permitted ONLY because a valid, armed `allow-reinitialize` ack
    /// is present. Narrower than [`Enabled`](Self::Enabled): see the type docs.
    ReinitAck,
}

impl CreateGrant {
    /// From the wire pair on
    /// [`BootstrapRepositoryOp`](crate::workspec::BootstrapRepositoryOp)
    /// (`auto_create`, `create_via_reinit_ack`). Total: a `via_reinit_ack` flag
    /// with `auto_create: false` is meaningless and reads as `Denied`, so a
    /// hand-edited work spec cannot conjure a permission the controller did not
    /// grant.
    pub fn from_flags(auto_create: bool, via_reinit_ack: bool) -> Self {
        match (auto_create, via_reinit_ack) {
            (false, _) => Self::Denied,
            (true, false) => Self::Enabled,
            (true, true) => Self::ReinitAck,
        }
    }
}

/// Decide how the first bootstrap connect is answered (issue #380). Pure, so
/// the whole matrix is unit-tested without kopia.
///
/// `connect_class` is `None` when the connect SUCCEEDED and `Some(class)` when
/// it failed. `uninitialized` is the caller's
/// `notfound_is_uninitialized(stderr)` verdict: a `NotFound` is only "there is
/// no repository here" when the backend ANSWERED and the format blob is absent.
/// A missing path or unbound mount also classifies `NotFound` (`no such file or
/// directory`), and treating that as an empty backend is how a mis-mounted
/// volume would get seeded — or created — over.
///
/// The rules, in order:
///
/// 1. **The connect succeeded.** The repository exists and opens.
///    * `resume` (with a seed armed) ⇒ [`Seed`](BootstrapInitAction::Seed): a
///      previous attempt started a copy and did not finish it, so re-run it
///      against the existing backend. Without this edge an interrupted seed is
///      unrecoverable by retry — the retry connects fine, reports the
///      `AlreadyInitialized` no-op, and the repository goes `Ready` with
///      partial history.
///    * otherwise ⇒ [`Proceed`](BootstrapInitAction::Proceed). A standing
///      `spec.seed` over a repository someone else initialized is the
///      documented no-op; clobbering it would be the opposite of safe.
/// 2. `AuthFailure` / `Locked` / `AccessDenied` / `PermissionDenied` ⇒
///    [`Fail`](BootstrapInitAction::Fail), whatever else is set. A repository
///    exists here that we cannot open, another writer holds it, or the backend
///    refused us. Creating would risk a second repository and seeding would
///    write another cluster's data over a state we could not even read; both
///    mask the real, fixable error.
/// 3. Seed armed ⇒ [`Seed`](BootstrapInitAction::Seed), but ONLY on a genuinely
///    uninitialized `NotFound`. Anything else — an unreachable backend, an
///    unclassified error — is [`Fail`](BootstrapInitAction::Fail): a seed is a
///    whole-repository copy, and the create fallback is deliberately NOT taken
///    behind it (falling back would produce the empty repository #380 is about).
/// 4. Otherwise the create gate, exhaustive over [`CreateGrant`]:
///    [`Enabled`](CreateGrant::Enabled) ⇒ [`Create`](BootstrapInitAction::Create)
///    (the pre-#380 fallback; kopia's own `create` refuses to overwrite an
///    existing repository, so this can never smash data);
///    [`ReinitAck`](CreateGrant::ReinitAck) ⇒ `Create` ONLY on a `NotFound`
///    with the "not initialized" proof, else [`Fail`](BootstrapInitAction::Fail)
///    — the ack means "the backend is empty", and a plain `NotFound` (unbound
///    mount, wrong prefix) is not that; [`Denied`](CreateGrant::Denied) ⇒ `Fail`.
///
/// [`should_attempt_create`] is exactly this function's `Create` arm, kept as
/// the narrow published predicate.
///
/// ```
/// use kopiur_kopia::KopiaErrorClass;
/// use kopiur_mover::bootstrap::{BootstrapInitAction, CreateGrant, bootstrap_init_action};
///
/// // An acked re-initialize creates only where the backend PROVED empty…
/// assert_eq!(
///     bootstrap_init_action(false, false, CreateGrant::ReinitAck, Some(KopiaErrorClass::NotFound), true),
///     BootstrapInitAction::Create
/// );
/// // …and declines a plain NotFound (a missing mount is not a wiped repository).
/// assert_eq!(
///     bootstrap_init_action(false, false, CreateGrant::ReinitAck, Some(KopiaErrorClass::NotFound), false),
///     BootstrapInitAction::Fail
/// );
/// // Connect succeeded, nothing to do.
/// assert_eq!(
///     bootstrap_init_action(false, false, CreateGrant::Enabled, None, false),
///     BootstrapInitAction::Proceed
/// );
/// // Connect succeeded, a seed is armed but not resuming: the documented no-op.
/// assert_eq!(
///     bootstrap_init_action(true, false, CreateGrant::Denied, None, false),
///     BootstrapInitAction::Proceed
/// );
/// // Connect succeeded and we are RESUMING an interrupted seed: run it anyway.
/// assert_eq!(
///     bootstrap_init_action(true, true, CreateGrant::Denied, None, false),
///     BootstrapInitAction::Seed
/// );
/// // No seed, create enabled, repo genuinely absent ⇒ create an empty one.
/// assert_eq!(
///     bootstrap_init_action(false, false, CreateGrant::Enabled, Some(KopiaErrorClass::NotFound), true),
///     BootstrapInitAction::Create
/// );
/// // Seed armed on the same miss ⇒ seed instead; create is never the fallback.
/// assert_eq!(
///     bootstrap_init_action(true, false, CreateGrant::Enabled, Some(KopiaErrorClass::NotFound), true),
///     BootstrapInitAction::Seed
/// );
/// // A NotFound that is a missing mount, not an empty backend ⇒ never touch it.
/// assert_eq!(
///     bootstrap_init_action(true, false, CreateGrant::Enabled, Some(KopiaErrorClass::NotFound), false),
///     BootstrapInitAction::Fail
/// );
/// // A repository we cannot open is never recreated and never seeded over.
/// assert_eq!(
///     bootstrap_init_action(true, true, CreateGrant::Enabled, Some(KopiaErrorClass::AuthFailure), true),
///     BootstrapInitAction::Fail
/// );
/// ```
pub fn bootstrap_init_action(
    seed_armed: bool,
    resume: bool,
    grant: CreateGrant,
    connect_class: Option<KopiaErrorClass>,
    uninitialized: bool,
) -> BootstrapInitAction {
    // The create arm, exhaustive over the grant. `ReinitAck` is the narrow one:
    // the human said "the backend is empty" — creating anywhere that has not
    // PROVED empty (kopia's own "not initialized" on stderr) would put a fresh
    // repository on an unbound mount or under a wrong prefix, and then re-pin
    // it as the real one. `proven_empty` is only ever true for a `NotFound`.
    let create_or_fail = |proven_empty: bool| match grant {
        CreateGrant::Enabled => BootstrapInitAction::Create,
        CreateGrant::ReinitAck => {
            if proven_empty {
                BootstrapInitAction::Create
            } else {
                BootstrapInitAction::Fail
            }
        }
        CreateGrant::Denied => BootstrapInitAction::Fail,
    };
    let Some(class) = connect_class else {
        // The connect succeeded: the repository exists and opens. Only a
        // RESUMING seed has work to do against it.
        return if seed_armed && resume {
            BootstrapInitAction::Seed
        } else {
            BootstrapInitAction::Proceed
        };
    };
    // Exhaustive, no `_ =>`: a new kopia error class must be classified here
    // before it can reach a repository-initializing decision.
    match class {
        KopiaErrorClass::AuthFailure
        | KopiaErrorClass::Locked
        | KopiaErrorClass::AccessDenied
        | KopiaErrorClass::PermissionDenied
        // A repository server holds the repository already; its refusals are never an
        // empty backend, and there is nothing Kopiur could create on it.
        | KopiaErrorClass::ServerAccessDenied
        | KopiaErrorClass::ServerCertificateUntrusted
        | KopiaErrorClass::UnsupportedOnServer => BootstrapInitAction::Fail,
        KopiaErrorClass::NotFound => {
            if seed_armed {
                // `resume` does not gate this arm: a marker-bearing repository
                // whose backend turns out to be genuinely empty (the copy died
                // before writing the format blob, or someone cleared it) still
                // needs the seed run from the start.
                if uninitialized {
                    BootstrapInitAction::Seed
                } else {
                    BootstrapInitAction::Fail
                }
            } else {
                create_or_fail(uninitialized)
            }
        }
        KopiaErrorClass::RepositoryUnavailable
        | KopiaErrorClass::SourceError
        | KopiaErrorClass::Unknown => {
            // A seed never runs on an unclassified miss: the connect never got
            // far enough to prove anything about the backend, and a
            // whole-repository copy onto an unknown state is not a recoverable
            // mistake. An acked re-initialize never creates here either — the
            // backend has not answered "empty", so nothing is proven.
            if seed_armed {
                BootstrapInitAction::Fail
            } else {
                create_or_fail(false)
            }
        }
    }
}

/// The [`SeedOutcome`] a bootstrap whose connect SUCCEEDED must report, or
/// `None` when there is none to report.
///
/// Pure, and the testable core of the mover-skew invariant: **every seed-armed
/// SUCCESS carries a `seed` block**, the standing no-op included, because its
/// presence is what proves to the controller that this mover image understood
/// `spec.seed` at all.
///
/// * no seed armed ⇒ `None` (nothing to acknowledge).
/// * seed armed, NOT resuming ⇒ the `AlreadyInitialized` no-op: the repository
///   was initialized by someone else and must not be clobbered.
/// * seed armed and RESUMING ⇒ `None` **here**, because the seed is about to
///   actually run ([`BootstrapInitAction::Seed`]) and will report what it did.
///   Emitting the no-op alongside a real run is the one way this could report a
///   seed that never happened.
pub fn already_initialized_outcome(
    seed: Option<&crate::workspec::SeedOpSpec>,
) -> Option<SeedOutcome> {
    let seed = seed?;
    if seed.resume {
        return None;
    }
    Some(SeedOutcome::already_initialized(
        seed.mode(),
        seed.source_description.clone(),
    ))
}

/// Whether, after a failed connect, the mover should attempt `repository
/// create`. Pure so it is unit-tested without kopia.
///
/// `uninitialized` is kopia's "repository not initialized" proof on the connect's
/// stderr ([`kopiur_kopia::notfound_is_uninitialized`]); it gates ONLY the
/// [`CreateGrant::ReinitAck`] arm and is ignored for [`CreateGrant::Enabled`].
///
/// Create is attempted only when the grant permits it AND the failure class does
/// not indicate an *existing* repository or a problem that `create` cannot fix:
/// - `AuthFailure` ⇒ a repo exists here that the password can't open — never
///   recreate (would risk a second repo / mask the real wrong-password error).
/// - `Locked` ⇒ a repo exists and is held by another writer — retry, don't create.
/// - `AccessDenied` ⇒ the backend denied access (bad creds, or the bucket/path
///   doesn't exist) — `create` would be denied too; don't mask it, surface the fix.
/// - `PermissionDenied` ⇒ the repo path isn't writable by our UID — `create`
///   would also fail with EACCES; surface the ownership/mode fix instead.
/// - everything else (`NotFound`, `RepositoryUnavailable`, `SourceError`,
///   `Unknown`) ⇒ attempt create. kopia's own `create` refuses to overwrite an
///   existing repository (the format blob backstop), so this can never smash
///   data; a genuinely unreachable backend simply fails `create` too, surfacing
///   the real error.
///
/// ```
/// use kopiur_kopia::KopiaErrorClass;
/// use kopiur_mover::bootstrap::{CreateGrant, should_attempt_create};
///
/// // Repo absent (or some other unclassified miss) + auto-create ⇒ create it.
/// assert!(should_attempt_create(CreateGrant::Enabled, KopiaErrorClass::NotFound, false));
/// // An existing repo we can't open (wrong password) must never be recreated.
/// assert!(!should_attempt_create(CreateGrant::Enabled, KopiaErrorClass::AuthFailure, false));
/// // auto-create off ⇒ never create, whatever the class.
/// assert!(!should_attempt_create(CreateGrant::Denied, KopiaErrorClass::NotFound, false));
/// // An acked re-initialize needs the backend to have PROVED empty.
/// assert!(should_attempt_create(CreateGrant::ReinitAck, KopiaErrorClass::NotFound, true));
/// assert!(!should_attempt_create(CreateGrant::ReinitAck, KopiaErrorClass::NotFound, false));
/// ```
pub fn should_attempt_create(
    grant: CreateGrant,
    class: KopiaErrorClass,
    uninitialized: bool,
) -> bool {
    // Delegates rather than restating the gate: [`bootstrap_init_action`] is the
    // single decision, and this is its `Create` arm. `seed_armed: false` (no
    // seed is in play on this call, so `resume` is moot too). `Some(class)`
    // because a create decision only arises from a FAILED connect.
    matches!(
        bootstrap_init_action(false, false, grant, Some(class), uninitialized),
        BootstrapInitAction::Create
    )
}
