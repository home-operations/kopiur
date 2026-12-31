//! [`KopiaErrorClass`] for the output of a command that went to a repository server.

use super::KopiaErrorClass;

/// How the lines begin in which kopia only repeats what it was asked to do. They name
/// addresses, logins and paths, and never an error.
const PROGRESS_PREFIXES: [&str; 5] = [
    "Connecting to server ",
    "Snapshotting ",
    "Setting policy for ",
    "Restoring to ",
    " - ",
];

impl KopiaErrorClass {
    /// [`Self::classify`] for a command that went to a kopia repository server. Every
    /// text the server and its transport use themselves gets a server class; anything
    /// else is read like a direct connection's. Sessions pick the right one themselves.
    ///
    /// Two texts also occur in errors of the server's own storage, which it passes
    /// through and which the login cannot fix. Those keep their storage class: kopia
    /// writes `access denied` where S3 writes `Access Denied`, and only a failed
    /// handshake with the server itself says `authentication handshake failed`.
    ///
    /// kopia repeats the server's address, the login and paths in its output, and any of
    /// them can read like an error (`kopia.block-storage.svc` contains `lock`). So the
    /// server's texts are matched where kopia puts them, and names are removed before
    /// the rest goes to [`Self::classify`]. Only what follows a space in an unquoted
    /// path is still read.
    ///
    /// ```
    /// use kopiur_kopia::KopiaErrorClass;
    ///
    /// let stopped = "unable to open repository: error establishing session: Session(): \
    ///     rpc error: code = Unavailable desc = connection error: desc = \"transport: \
    ///     Error while dialing: dial tcp: lookup kopia.block-storage.svc: no such host\"";
    /// assert_eq!(
    ///     KopiaErrorClass::classify_from_server(stopped),
    ///     KopiaErrorClass::RepositoryUnavailable
    /// );
    /// ```
    pub fn classify_from_server(stderr: &str) -> KopiaErrorClass {
        let lines: Vec<&str> = stderr
            .lines()
            .map(str::trim_end)
            .filter(|line| !PROGRESS_PREFIXES.iter().any(|p| line.starts_with(p)))
            .collect();
        let any = |is: fn(&str) -> bool| lines.iter().any(|line| is(line));

        if any(is_direct_only) {
            KopiaErrorClass::UnsupportedOnServer
        } else if any(is_denied) {
            KopiaErrorClass::ServerAccessDenied
        } else if any(is_untrusted_certificate) {
            KopiaErrorClass::ServerCertificateUntrusted
        } else if any(|line| line.contains("rpc error: code = Unavailable")) {
            KopiaErrorClass::RepositoryUnavailable
        } else if any(|line| line.contains(": parsing base URL: ")) {
            // An address kopia does not accept. It would otherwise be read as a failed
            // open, which is retried.
            KopiaErrorClass::Unknown
        } else {
            let nameless: Vec<String> = lines.iter().map(|line| without_names(line)).collect();
            Self::classify(&nameless.join("\n"))
        }
    }
}

fn is_direct_only(line: &str) -> bool {
    line.ends_with("supported only on direct repository")
        || line.ends_with("only supports directly-connected repositories")
}

/// A refused command ends in the bare text, a refused login names the login after it.
fn is_denied(line: &str) -> bool {
    line == "access denied"
        || line.ends_with(": access denied")
        || line.contains("desc = access denied for ")
}

fn is_untrusted_certificate(line: &str) -> bool {
    line.split_once("authentication handshake failed: ")
        .is_some_and(|(_, cause)| {
            cause.contains("x509: ")
                || cause.starts_with("can't find certificate matching SHA256 fingerprint")
        })
}

/// The line without quoted text and without the words that are a URL, a path or a login.
///
/// A name can itself hold a quote. With an odd number of them there is no telling which
/// belong together, and a wrong guess would remove the cause, so the quoted text stays.
fn without_names(line: &str) -> String {
    let unquoted: String = if line.matches('"').count().is_multiple_of(2) {
        line.split('"').step_by(2).collect()
    } else {
        line.to_string()
    };
    let words: Vec<&str> = unquoted
        .split_whitespace()
        .filter(|word| !word.contains(['/', '@']))
        .collect();
    words.join(" ")
}
