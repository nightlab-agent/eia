use super::connection::handle_connection;
use super::limit::{ConnectionLimit, DEFAULT_MAX_CONNECTIONS, accept, refuse};
use crate::engine::EvictionPolicy;
use crate::state::ServerState;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;

pub type DynPolicy = Box<dyn EvictionPolicy + Send>;
pub type DynState = Arc<Mutex<ServerState<DynPolicy>>>;

/// Reply to a RESP client that arrives while the listener is full.
pub const MAX_CLIENTS_REPLY: &[u8] = b"-ERR max number of clients reached\r\n";

/// Run TCP clients and periodic expiration cleanup with the default limit of
/// [`DEFAULT_MAX_CONNECTIONS`] connections. No lock is held over await.
pub async fn run(listener: TcpListener, state: DynState, policy: String) -> io::Result<()> {
    run_with_limit(listener, state, policy, DEFAULT_MAX_CONNECTIONS).await
}

/// Like [`run`], with at most `max_connections` clients served at once.
/// A client beyond that receives [`MAX_CLIENTS_REPLY`] and is closed; its slot
/// was never taken, and a served client's slot is returned when it disconnects.
pub async fn run_with_limit(
    listener: TcpListener,
    state: DynState,
    policy: String,
    max_connections: usize,
) -> io::Result<()> {
    let limit = ConnectionLimit::new(max_connections);
    let mut interval = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            socket = accept(&listener) => {
                let Some(permit) = limit.try_admit() else {
                    tracing::debug!(max_connections, "connection refused: limit reached");
                    refuse(socket, MAX_CLIENTS_REPLY);
                    continue;
                };
                let state = Arc::clone(&state);
                let policy = policy.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(error) = handle_connection(socket, state, policy).await {
                        tracing::debug!(%error, "connection ended with I/O error");
                    }
                });
            }
            _ = interval.tick() => {
                let mut guard = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.sweep_expired(Instant::now());
            }
        }
    }
}
