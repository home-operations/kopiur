//! A kopia server's CA bundle: from the work spec into the file kopia reads.
//!
//! kopia takes extra root CAs only from the file `SSL_CERT_FILE` names, and when that
//! file is missing it says so nowhere: the connect just fails on the certificate. So
//! everything that can go wrong with the file is checked here, before kopia runs.

use std::path::Path;

use crate::env::SSL_CERT_FILE;
use crate::error::{CaBundleError, ServerRunError};
use crate::workspec::{ServerConnectSpec, ServerTrustSpec};

/// Write the CA bundle `server` is verified with, if it has one, and check that kopia
/// will find it. `env` looks up the environment kopia inherits.
pub fn stage_ca_bundle(
    server: &ServerConnectSpec,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), ServerRunError> {
    let (file, pem) = match &server.trust {
        ServerTrustSpec::CaBundle { file, pem } => (file, pem),
        ServerTrustSpec::Fingerprint(_) | ServerTrustSpec::SystemRoots => return Ok(()),
    };
    check_ca_pem(pem)?;
    let found = env(SSL_CERT_FILE);
    if found.as_ref() != Some(file) {
        return Err(ServerRunError::CaFileNotInEnvironment {
            file: file.clone(),
            found,
        });
    }
    write(Path::new(file), pem).map_err(|source| ServerRunError::CaFileWrite {
        file: file.clone(),
        source,
    })
}

/// Check that `pem` holds certificates and nothing else. Text around the blocks is fine:
/// published bundles name each certificate there.
pub fn check_ca_pem(pem: &str) -> Result<(), CaBundleError> {
    let refuse = |found: String| Err(CaBundleError::NotOnlyCertificates { found });
    let mut certificates = 0;
    for block in pem.split("-----BEGIN ").skip(1) {
        match block.split_once("-----").map(|(label, _)| label) {
            Some("CERTIFICATE") => certificates += 1,
            // Only what looks like a label is repeated. The rest could be anything.
            Some(label) if is_pem_label(label) => return refuse(format!("a {label} block")),
            Some(_) | None => return refuse("a block that is not a certificate".to_string()),
        }
    }
    // A key in some other spelling is still one.
    if pem.contains("PRIVATE KEY") {
        return refuse("a private key".to_string());
    }
    if certificates == 0 {
        return Err(CaBundleError::NoCertificate);
    }
    Ok(())
}

fn is_pem_label(label: &str) -> bool {
    label.len() <= 40 && label.bytes().all(|b| b.is_ascii_uppercase() || b == b' ')
}

/// `create_dir_all`, because the bundle is written before kopia makes its directories.
fn write(file: &Path, pem: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, pem)
}

#[cfg(test)]
mod tests;
