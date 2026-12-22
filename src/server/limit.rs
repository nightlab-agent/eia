use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Default for `--max-connections`, the RESP listener's limit.
/// RESP and metrics defaults together stay under the common soft limit of
/// 1024 open files, so the limit is reached before the process runs out.
pub const DEFAULT_MAX_CONNECTIONS: usize = 512;
/// Default for `--max-metrics-connections`, the metrics listener's limit.
pub const DEFAULT_MAX_METRICS_CONNECTIONS: usize = 64;

/// Bounds the connection tasks one listener runs at the same time.
///
/// A task holds its permit until it returns, so a permit comes back on a
/// normal close, an I/O error or a panic alike.
#[derive(Clone, Debug)]
pub(crate) struct ConnectionLimit(Arc<Semaphore>);

impl ConnectionLimit {
    /// Panics if `max` is zero: a listener that admits nobody is a configuration error.
    pub(crate) fn new(max: usize) -> Self {
        assert!(max > 0, "connection limit must be at least 1");
        Self(Arc::new(Semaphore::new(max)))
    }

    /// A permit for one more connection, or `None` when the listener is full.
    pub(crate) fn try_admit(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.0).try_acquire_owned().ok()
    }
}

/// Answer a connection the listener cannot admit, without spawning a task.
///
/// The socket leaves the runtime and the reply goes out with one non-blocking
/// write, which a new socket's send buffer holds. Bytes the client already sent
/// are read off first, so closing does not turn into a reset that could discard
/// the reply.
pub(crate) fn refuse(socket: TcpStream, reply: &[u8]) {
    let mut socket = match socket.into_std() {
        Ok(socket) => socket,
        Err(error) => {
            tracing::debug!(%error, "could not detach refused connection");
            return;
        }
    };
    let mut scratch = [0u8; 4096];
    while matches!(socket.read(&mut scratch), Ok(n) if n > 0) {}
    if let Err(error) = socket.write(reply) {
        tracing::debug!(%error, "could not write saturation reply");
    }
}

/// Accept the next connection. A failed accept (for example, out of file
/// descriptors) is logged and retried after a short pause instead of ending the
/// listener, so clients already connected keep their service.
pub(crate) async fn accept(listener: &TcpListener) -> TcpStream {
    loop {
        match listener.accept().await {
            Ok((socket, _)) => return socket,
            Err(error) => {
                tracing::warn!(%error, "accept failed; retrying");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}
