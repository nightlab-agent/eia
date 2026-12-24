use crate::server::DynState;
use crate::server::limit::{ConnectionLimit, DEFAULT_MAX_METRICS_CONNECTIONS, accept, refuse};
use std::io;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Duration, timeout};

const MAX_HEADERS: usize = 8192;
const HEADER_TIMEOUT: Duration = Duration::from_secs(2);

/// Snapshot all counters while holding one short mutex guard.
pub fn render(state: &DynState) -> String {
    let mut guard = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.sweep_expired(Instant::now());
    let stats = guard.stats();
    let values = [
        (
            "eia_production_hits_total",
            "counter",
            stats.production_hits.to_string(),
        ),
        (
            "eia_production_misses_total",
            "counter",
            stats.production_misses.to_string(),
        ),
        (
            "eia_shadow_lru_hits_total",
            "counter",
            stats.shadow_lru_hits.to_string(),
        ),
        (
            "eia_shadow_lru_misses_total",
            "counter",
            stats.shadow_lru_misses.to_string(),
        ),
        (
            "eia_production_cost_micro_usd_total",
            "counter",
            stats.production_cost_micro_usd.to_string(),
        ),
        (
            "eia_shadow_lru_cost_micro_usd_total",
            "counter",
            stats.shadow_lru_cost_micro_usd.to_string(),
        ),
        (
            "eia_eviction_savings_micro_usd",
            "gauge",
            stats.eviction_savings_micro_usd.to_string(),
        ),
        (
            "eia_stampede_avoided_micro_usd_total",
            "counter",
            stats.stampede_avoided_micro_usd.to_string(),
        ),
        (
            "eia_coalesced_waits_total",
            "counter",
            stats.coalesced_waits.to_string(),
        ),
        (
            "eia_lease_token_refusals_total",
            "counter",
            stats.lease_token_refusals.to_string(),
        ),
        (
            "eia_evictions_total",
            "counter",
            guard.cache().evictions().to_string(),
        ),
        (
            "eia_expirations_total",
            "counter",
            guard.cache().expirations().to_string(),
        ),
        (
            "eia_entries_current",
            "gauge",
            guard.cache().entry_count().to_string(),
        ),
        (
            "eia_memory_bytes_current",
            "gauge",
            stats.production_bytes.to_string(),
        ),
        (
            "eia_shadow_metadata_bytes_current",
            "gauge",
            stats.shadow_metadata_bytes.to_string(),
        ),
        (
            "eia_active_leases_current",
            "gauge",
            guard.active_lease_count().to_string(),
        ),
    ];
    let mut output = String::new();
    for (name, kind, value) in values {
        output.push_str(&format!("# TYPE {name} {kind}\n{name} {value}\n"));
    }
    if let Some(adaptive) = guard.adaptive() {
        output.push_str(&format!(
            "# TYPE eia_active_policy gauge\neia_active_policy{{policy=\"{}\"}} 1\n",
            guard.policy_name("ADAPTIVE")
        ));
        output.push_str(&format!("# TYPE eia_adaptive_last_switch_info gauge\neia_adaptive_last_switch_info{{reason=\"{}\"}} 1\n", adaptive.last_reason_code()));
        output.push_str(&format!("# TYPE eia_active_policy_switches_total counter\neia_active_policy_switches_total {}\n", adaptive.switches()));
        output.push_str(&format!("# TYPE eia_adaptive_metadata_bytes_current gauge\neia_adaptive_metadata_bytes_current {}\n", adaptive.metadata_bytes()));
        output.push_str(&format!("# TYPE eia_adaptive_production_window_cost_micro_usd gauge\neia_adaptive_production_window_cost_micro_usd {}\n", adaptive.production_window_cost()));
        for (name, cost) in ["lru", "lfu", "gdsf_f1"]
            .into_iter()
            .zip(adaptive.window_costs())
        {
            output.push_str(&format!("# TYPE eia_adaptive_{name}_window_cost_micro_usd gauge\neia_adaptive_{name}_window_cost_micro_usd {cost}\n"));
        }
    }
    output
}

enum Route {
    Metrics,
    Other,
}

fn token(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b))
}

// The input includes each line's CRLF, excluding the final blank line.
fn parse_route(headers: &[u8]) -> Option<Route> {
    let mut lines = headers.split_inclusive(|&b| b == b'\n');
    let mut parts = lines.next()?.strip_suffix(b"\r\n")?.split(|&b| b == b' ');
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if !token(method)
        || !target.starts_with(b"/")
        || !target.iter().all(u8::is_ascii_graphic)
        || !matches!(version, b"HTTP/1.0" | b"HTTP/1.1")
        || parts.next().is_some()
    {
        return None;
    }

    let mut has_host = false;
    for line in lines {
        let field = line.strip_suffix(b"\r\n")?;
        let colon = field.iter().position(|&b| b == b':')?;
        let name = &field[..colon];
        let value = &field[colon + 1..];
        if !token(name) || value.iter().any(|&b| b.is_ascii_control() && b != b'\t') {
            return None;
        }
        if name.eq_ignore_ascii_case(b"host") {
            let host = value.trim_ascii();
            if has_host || host.is_empty() || !host.iter().all(u8::is_ascii_graphic) {
                return None;
            }
            has_host = true;
        }
    }
    if version == b"HTTP/1.1" && !has_host {
        return None;
    }
    Some(if method == b"GET" && target == b"/metrics" {
        Route::Metrics
    } else {
        Route::Other
    })
}

async fn read_route(stream: &mut TcpStream) -> Option<Route> {
    let mut request = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while request.len() < MAX_HEADERS {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        // A terminator can span reads. Ignore any bytes following it in the same read.
        let start = request.len().saturating_sub(3);
        request.extend_from_slice(&chunk[..n.min(MAX_HEADERS - request.len())]);
        if let Some(pos) = request[start..].windows(4).position(|w| w == b"\r\n\r\n") {
            return parse_route(&request[..start + pos + 2]);
        }
    }
    None
}

async fn handle(mut stream: TcpStream, state: DynState) -> io::Result<()> {
    let (status, body, content_type) = match timeout(HEADER_TIMEOUT, read_route(&mut stream)).await
    {
        Ok(Some(Route::Metrics)) => ("200 OK", render(&state), "text/plain; version=0.0.4"),
        Ok(Some(Route::Other)) => ("404 Not Found", "Not Found\n".to_owned(), "text/plain"),
        _ => ("400 Bad Request", "Bad Request\n".to_owned(), "text/plain"),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    Ok(())
}

/// Reply to a metrics client that arrives while the listener is full.
const SATURATED_REPLY: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: 20\r\nConnection: close\r\n\r\nService Unavailable\n";

/// Serve `/metrics` with the default limit of
/// [`DEFAULT_MAX_METRICS_CONNECTIONS`] connections.
pub async fn run(listener: TcpListener, state: DynState) -> io::Result<()> {
    run_with_limit(listener, state, DEFAULT_MAX_METRICS_CONNECTIONS).await
}

/// Like [`run`], with at most `max_connections` requests served at once.
/// A connection beyond that receives `503 Service Unavailable` and is closed.
pub async fn run_with_limit(
    listener: TcpListener,
    state: DynState,
    max_connections: usize,
) -> io::Result<()> {
    let limit = ConnectionLimit::new(max_connections);
    loop {
        let socket = accept(&listener).await;
        let Some(permit) = limit.try_admit() else {
            tracing::debug!(max_connections, "metrics connection refused: limit reached");
            refuse(socket, SATURATED_REPLY);
            continue;
        };
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(error) = handle(socket, state).await {
                tracing::debug!(%error,"metrics connection error");
            }
        });
    }
}
