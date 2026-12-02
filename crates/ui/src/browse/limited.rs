//! The one byte-limited [`AsyncWrite`] the browse plane uses.
//!
//! Two sinks bound a byte stream here — [`ExactSink`](super::download::ExactSink)
//! (a download must not exceed the size the snapshot promised) and
//! [`CappedSink`](super::CappedSink) (buffered kopia output must not exceed the
//! operator's memory cap). They are the same mechanism: refuse the first write
//! that would cross the limit, count what the inner writer accepted, pass flush
//! and shutdown through. Only the refusal's wording differs, and that is the
//! [`Overrun`] policy each alias names.

use std::io;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use tokio::io::AsyncWrite;

/// What a [`LimitedSink`] says when a write would cross its limit.
pub trait Overrun {
    /// The IO error for a write refused at `limit` bytes, worded for the log
    /// line or problem it ends up in.
    fn error(limit: u64) -> io::Error;
}

/// An [`AsyncWrite`] that accepts at most `limit` bytes and refuses — whole —
/// the first write that would cross it.
///
/// A refused write buffers nothing, so the inner writer never holds a partial
/// overrun. The count is published through an `Arc` as well as stored, so a
/// watchdog can observe progress while a copy holds `&mut self`.
pub struct LimitedSink<W, P> {
    inner: W,
    limit: u64,
    written: Arc<AtomicU64>,
    refused: bool,
    policy: PhantomData<fn() -> P>,
}

impl<W, P: Overrun> LimitedSink<W, P> {
    /// Wrap `inner`, accepting at most `limit` bytes.
    pub fn limited(inner: W, limit: u64) -> Self {
        Self {
            inner,
            limit,
            written: Arc::new(AtomicU64::new(0)),
            refused: false,
            policy: PhantomData,
        }
    }

    /// A handle on the running byte count.
    pub fn progress(&self) -> Arc<AtomicU64> {
        self.written.clone()
    }

    /// Bytes accepted so far.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    /// Whether a write was refused for crossing the limit.
    pub fn refused(&self) -> bool {
        self.refused
    }

    /// Unwrap the writer that was written into.
    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: AsyncWrite + Unpin, P: Overrun> AsyncWrite for LimitedSink<W, P> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.written().saturating_add(buf.len() as u64) > self.limit {
            self.refused = true;
            return Poll::Ready(Err(P::error(self.limit)));
        }
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(Ok(n)) => {
                self.written.fetch_add(n as u64, Ordering::Relaxed);
                Poll::Ready(Ok(n))
            }
            other => other,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests;
