//! Widening the process's file-descriptor headroom at boot.

/// Raise the `RLIMIT_NOFILE` soft limit to the hard limit, returning
/// `(old_soft, new_soft)`. Defense in depth for the apiserver-outage EMFILE
/// incident: the container inherits the runtime's soft limit (commonly 1024)
/// while the hard limit is far higher, and raising soft→hard never needs
/// privileges (`CAP_SYS_RESOURCE` gates only the hard limit). Applies to
/// in-process kopia children too — kopia is Go/epoll, so there is no
/// `FD_SETSIZE` hazard in widening it. Degrade-and-log at the call site,
/// never fatal.
#[cfg(unix)]
pub(super) fn raise_nofile_soft_limit() -> std::io::Result<(u64, u64)> {
    let mut rl = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit/setrlimit read/write a valid rlimit struct owned by
    // this frame; both are thread-safe syscall wrappers with no other side
    // effects on failure.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let old = rl.rlim_cur;
    if rl.rlim_cur >= rl.rlim_max {
        return Ok((old, old));
    }
    rl.rlim_cur = rl.rlim_max;
    // SAFETY: as above; `rl` holds the validated current hard limit.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rl) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((old, rl.rlim_max))
}

/// Raise the fd soft limit and log the result. Non-critical: degrade-and-log,
/// never fatal.
#[cfg(unix)]
pub(super) fn widen_fd_headroom() {
    match raise_nofile_soft_limit() {
        Ok((old, new)) if old != new => {
            tracing::info!(
                old_soft = old,
                new_soft = new,
                "raised RLIMIT_NOFILE soft limit to the hard limit"
            );
        }
        Ok((_, soft)) => {
            tracing::debug!(
                soft = soft,
                "RLIMIT_NOFILE soft limit already at the hard limit"
            );
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "could not raise the RLIMIT_NOFILE soft limit; keeping the inherited limit"
            );
        }
    }
}
