//! Moving bytes between the exec channels and kopia: the dump pump and the
//! bounded stderr drain.

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::EXEC_STDERR_CAP;

/// Drain `reader` to EOF, keeping only the LAST [`EXEC_STDERR_CAP`] bytes.
///
/// # Why it must read to EOF
///
/// This used to be `reader.take(CAP).read_to_end(..)`, which STOPS READING at the
/// cap. stderr and stdout ride the SAME websocket, so a producer that printed
/// more than 8 KiB of diagnostics would fill the stderr channel, block kube-rs's
/// message loop, and stall the stdout pump — the dump would simply stop moving.
/// From the outside that is indistinguishable from a slow database: no error, no
/// progress, until the transfer timeout fires and blames the user's command. A
/// verbose `pg_dumpall` (every `--verbose` line goes to stderr) is enough to
/// trigger it.
///
/// Draining to EOF keeps the channel flowing. The cap then applies to what is
/// RETAINED, not to what is read, so the diagnostic stays bounded without
/// throttling the transfer.
///
/// # Why the tail and not the head
///
/// The last lines of a failed command are the ones that say why it failed; the
/// first 8 KiB of a verbose dump are its banner. The field this feeds is already
/// called `stderr_tail`.
pub async fn drain_stderr<R>(reader: &mut R) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut kept: std::collections::VecDeque<u8> = std::collections::VecDeque::new();
    let mut chunk = vec![0u8; 8 * 1024];
    // Tracked explicitly rather than inferred from `kept.len() == CAP`: a stderr
    // that happens to be EXACTLY the cap was never truncated, and inferring would
    // drop its genuine first line.
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk).await {
            // EOF, or a read error (the channel died) — either way we are done, and
            // whatever was retained is still worth reporting.
            Ok(0) | Err(_) => break,
            Ok(n) => {
                kept.extend(&chunk[..n]);
                if kept.len() > EXEC_STDERR_CAP {
                    kept.drain(..kept.len() - EXEC_STDERR_CAP);
                    truncated = true;
                }
            }
        }
    }
    let bytes: Vec<u8> = kept.into();
    // A byte-exact tail can start mid-UTF-8-sequence or mid-line; `from_utf8_lossy`
    // handles the former, and dropping everything before the first newline handles
    // the latter so the message never opens on half a word. Only when we actually
    // truncated — an untruncated stderr keeps its first line.
    let trimmed = match bytes.iter().position(|b| *b == b'\n') {
        Some(i) if truncated => &bytes[i + 1..],
        _ => &bytes[..],
    };
    String::from_utf8_lossy(trimmed).into_owned()
}

/// Copy `reader` into `writer` until EOF, returning the byte count.
///
/// A thin wrapper so the backup path has ONE place where the dump bytes are handled,
/// and it is obvious by inspection that they only ever move between the two pipes.
pub async fn pump<R, W>(reader: &mut R, writer: &mut W) -> std::io::Result<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let n = tokio::io::copy(reader, writer).await?;
    writer.flush().await?;
    Ok(n)
}
