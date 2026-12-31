//! What a repository server's `access denied` means, and what to do about it.

/// Which of a repository server's two checks refused a command. Both read
/// `access denied` and both are
/// [`ServerAccessDenied`](super::KopiaErrorClass::ServerAccessDenied), but a login is
/// fixed in this cluster and an access rule on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerDenial {
    /// The server did not accept the login. It answers a wrong password and an unknown
    /// user with the same text, so the two cannot be told apart.
    Login,
    /// The login is fine, but no access rule allows it to do this.
    AccessRule,
}

impl ServerDenial {
    /// Read the stderr of a command that was denied.
    pub(super) fn from_stderr(stderr: &str) -> Self {
        // The login is checked while the session is set up, before any command runs.
        if stderr.contains("unable to initialize session") {
            ServerDenial::Login
        } else {
            ServerDenial::AccessRule
        }
    }

    /// What happened, why, and how to fix it.
    ///
    /// `acl_commands` are the `kopia server acl add` commands that would allow the
    /// refused identity, to be run where the server is hosted. The text of the refusal
    /// does not name the identity reliably, so only a caller that knows it can supply
    /// them. Empty gives the same advice in words. They do not apply to a refused login
    /// and are left out there.
    ///
    /// ```
    /// use kopiur_kopia::ServerDenial;
    ///
    /// let message = ServerDenial::AccessRule.message(&["kopia server acl add …".into()]);
    /// assert!(message.contains("`kopia server acl add …`"));
    /// ```
    pub fn message(&self, acl_commands: &[String]) -> String {
        match self {
            ServerDenial::Login => "the kopia server refused the login: the password is wrong \
                 or the user does not exist (the server does not say which). Fix: check the \
                 login's username and hostname, and that its password Secret matches the \
                 account on the server"
                .to_string(),
            ServerDenial::AccessRule => {
                let fix = if acl_commands.is_empty() {
                    "add access rules for this identity, for both snapshots and policies"
                        .to_string()
                } else {
                    let quoted: Vec<String> =
                        acl_commands.iter().map(|c| format!("`{c}`")).collect();
                    format!("run {}", quoted.join(" and "))
                };
                format!(
                    "the kopia server denied access: no access rule allows this login to do \
                     this. Fix: on the server, {fix}, then refresh or restart the server"
                )
            }
        }
    }
}
