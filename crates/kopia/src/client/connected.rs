//! Connected sessions: the proof that a connect succeeded, typed by what the connection
//! can do ([`Route`]) and by what Kopiur may do with it (read or write).
//!
//! ```text
//! WriteSession<R>  --deref-->  ReadSession<R>
//! ```
//!
//! A session comes only from a connect or create on [`KopiaClient`](super::KopiaClient)
//! and never leads back to one. Verbs live on the least capable session that supports
//! them, so a verb a connection cannot or must not use does not compile there.

use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;

use super::process::Runner;
use crate::error::KopiaErrorClass;

/// Where a runner's commands end up, which decides how kopia's stderr is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// kopia opens the repository's storage itself.
    Storage,
    /// kopia talks to a repository server, which opens the storage.
    Server,
}

impl Endpoint {
    /// Classify kopia's stderr. The server classes are only ever produced for a server,
    /// so the reading of a storage backend's errors cannot shift.
    pub(super) fn classify(self, stderr: &str) -> KopiaErrorClass {
        match self {
            Endpoint::Storage => KopiaErrorClass::classify(stderr),
            Endpoint::Server => KopiaErrorClass::classify_from_server(stderr),
        }
    }
}

mod sealed {
    pub trait Sealed {
        const ENDPOINT: super::Endpoint;
    }
}

/// How a session reaches its repository: [`DirectRoute`] or [`ServerRoute`]. Sealed, so
/// code generic over `R: Route` handles exactly these two.
pub trait Route: sealed::Sealed + fmt::Debug + Clone + Send + Sync + 'static {}

/// The repository's storage is opened by kopia itself, with the repository password.
#[derive(Debug, Clone)]
pub enum DirectRoute {}

impl sealed::Sealed for DirectRoute {
    const ENDPOINT: Endpoint = Endpoint::Storage;
}
impl Route for DirectRoute {}

/// The repository is reached through a kopia repository server, with a user's login.
#[derive(Debug, Clone)]
pub enum ServerRoute {}

impl sealed::Sealed for ServerRoute {
    const ENDPOINT: Endpoint = Endpoint::Server;
}
impl Route for ServerRoute {}

/// A connected repository that may only be read.
///
/// **This type is what enforces read-only.** kopia's own `--readonly` stops writes on a
/// direct connection, but a repository server ignores it: `create`, `pin`, `delete` and
/// `policy set` all still go through (pinned by `tests/integration_server/readonly.rs`).
#[derive(Debug, Clone)]
pub struct ReadSession<R: Route> {
    runner: Runner,
    route: PhantomData<fn() -> R>,
}

impl<R: Route> ReadSession<R> {
    /// Run the connecting command `args`, and hand out a session once it succeeded.
    pub(super) async fn open(
        runner: &Runner,
        args: &[String],
    ) -> Result<Self, crate::error::KopiaError> {
        let session = Self::over(runner);
        session.runner.run_ok(args).await?;
        Ok(session)
    }

    fn over(runner: &Runner) -> Self {
        Self {
            runner: runner.at(R::ENDPOINT),
            route: PhantomData,
        }
    }

    pub(super) fn runner(&self) -> &Runner {
        &self.runner
    }
}

/// A connected repository that may be read and written. Everything [`ReadSession`]
/// offers is available through `Deref`.
#[derive(Debug, Clone)]
pub struct WriteSession<R: Route> {
    read: ReadSession<R>,
}

impl<R: Route> WriteSession<R> {
    pub(super) async fn open(
        runner: &Runner,
        args: &[String],
    ) -> Result<Self, crate::error::KopiaError> {
        let read = ReadSession::open(runner, args).await?;
        Ok(Self { read })
    }

    /// Give up the right to write.
    pub fn into_read(self) -> ReadSession<R> {
        self.read
    }
}

impl<R: Route> Deref for WriteSession<R> {
    type Target = ReadSession<R>;

    fn deref(&self) -> &ReadSession<R> {
        &self.read
    }
}

/// Test support: a session over a client that never connected, for code driven by a fake
/// kopia. Absent from shipped binaries, where only a connect or create makes a session.
#[cfg(any(test, feature = "testutil"))]
impl<R: Route> ReadSession<R> {
    /// Pretend `client` has connected read-only.
    pub fn assume_connected(client: &super::KopiaClient) -> Self {
        Self::over(&client.runner)
    }
}

/// Test support, see [`ReadSession::assume_connected`].
#[cfg(any(test, feature = "testutil"))]
impl<R: Route> WriteSession<R> {
    /// Pretend `client` has connected read-write.
    pub fn assume_connected(client: &super::KopiaClient) -> Self {
        Self {
            read: ReadSession::over(&client.runner),
        }
    }
}
