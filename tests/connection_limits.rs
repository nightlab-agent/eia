use clap::Parser;
use eia::config::Cli;
use eia::engine::GdsfPolicy;
use eia::lease::LeaseCoordinator;
use eia::metrics;
use eia::server::{DynPolicy, DynState, MAX_CLIENTS_REPLY, run_with_limit};
use eia::state::ServerState;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant, sleep, timeout};

const PING: &[u8] = b"*1\r\n$4\r\nPING\r\n";
const METRICS: &[u8] = b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n";
const WAIT: Duration = Duration::from_secs(3);

fn state() -> DynState {
    let policy: DynPolicy = Box::new(GdsfPolicy::new());
    Arc::new(Mutex::new(ServerState::new(
        Default::default(),
        policy,
        LeaseCoordinator::with_seed(0),
    )))
}

struct Server(JoinHandle<std::io::Result<()>>, SocketAddr);

impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn resp_server(max: usize) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    Server(
        tokio::spawn(run_with_limit(listener, state(), "GDSF".into(), max)),
        addr,
    )
}

async fn metrics_server(max: usize) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    Server(
        tokio::spawn(metrics::run_with_limit(listener, state(), max)),
        addr,
    )
}

/// Send `request` on a new connection and return everything until the server closes it.
async fn exchange(addr: SocketAddr, request: &[u8]) -> Vec<u8> {
    let mut client = TcpStream::connect(addr).await.unwrap();
    client.write_all(request).await.unwrap();
    let mut reply = Vec::new();
    let _ = timeout(WAIT, client.read_to_end(&mut reply)).await;
    reply
}

async fn ping(client: &mut TcpStream) -> Vec<u8> {
    client.write_all(PING).await.unwrap();
    let mut reply = [0u8; 7];
    timeout(WAIT, client.read_exact(&mut reply))
        .await
        .unwrap()
        .unwrap();
    reply.to_vec()
}

/// A permit comes back when the task that held it ends, so retry until it has.
async fn eventually_pong(addr: SocketAddr) {
    let deadline = Instant::now() + WAIT;
    loop {
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(PING).await.unwrap();
        let mut reply = Vec::new();
        let _ = timeout(WAIT, async {
            while !reply.ends_with(b"\r\n") {
                let mut byte = [0u8; 1];
                if client.read(&mut byte).await.unwrap_or(0) == 0 {
                    break;
                }
                reply.push(byte[0]);
            }
        })
        .await;
        if reply == b"+PONG\r\n" {
            return;
        }
        assert_eq!(reply, MAX_CLIENTS_REPLY, "unexpected reply while waiting");
        assert!(Instant::now() < deadline, "slot never came back");
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn resp_listener_refuses_clients_beyond_the_limit_and_recovers() {
    let server = resp_server(2).await;
    let mut first = TcpStream::connect(server.1).await.unwrap();
    let mut second = TcpStream::connect(server.1).await.unwrap();
    assert_eq!(ping(&mut first).await, b"+PONG\r\n");
    assert_eq!(ping(&mut second).await, b"+PONG\r\n");

    assert_eq!(exchange(server.1, PING).await, MAX_CLIENTS_REPLY);
    // A refused client takes no slot: the two admitted clients still work.
    assert_eq!(ping(&mut first).await, b"+PONG\r\n");
    assert_eq!(exchange(server.1, PING).await, MAX_CLIENTS_REPLY);

    drop(first);
    eventually_pong(server.1).await;
    assert_eq!(ping(&mut second).await, b"+PONG\r\n");
}

#[tokio::test]
async fn resp_slot_is_released_when_the_server_ends_a_connection_on_an_error() {
    let server = resp_server(1).await;
    let mut bad = TcpStream::connect(server.1).await.unwrap();
    bad.write_all(b"*x\r\n").await.unwrap();
    let mut reply = Vec::new();
    timeout(WAIT, bad.read_to_end(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert!(reply.starts_with(b"-ERR"), "{reply:?}");
    // `bad` stays open on the client side; the server's task has ended.
    eventually_pong(server.1).await;
    drop(bad);
}

#[tokio::test]
async fn metrics_listener_answers_503_beyond_the_limit_and_recovers() {
    let server = metrics_server(1).await;
    // An idle connection holds the only slot while the server waits for its headers.
    let idle = TcpStream::connect(server.1).await.unwrap();
    let refused = exchange(server.1, METRICS).await;
    assert!(
        refused.starts_with(b"HTTP/1.1 503 Service Unavailable\r\n"),
        "{}",
        String::from_utf8_lossy(&refused)
    );
    assert!(refused.ends_with(b"\r\n\r\nService Unavailable\n"));

    drop(idle);
    let deadline = Instant::now() + WAIT;
    loop {
        let reply = exchange(server.1, METRICS).await;
        if reply.starts_with(b"HTTP/1.1 200 OK\r\n") {
            break;
        }
        assert!(reply.starts_with(b"HTTP/1.1 503"), "{reply:?}");
        assert!(Instant::now() < deadline, "metrics slot never came back");
        sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn cli_connection_limits_default_and_reject_zero() {
    let cli = Cli::try_parse_from(["eia"]).unwrap();
    assert_eq!(cli.max_connections, 512);
    assert_eq!(cli.max_metrics_connections, 64);
    for flag in ["--max-connections", "--max-metrics-connections"] {
        assert!(Cli::try_parse_from(["eia", flag, "0"]).is_err());
        assert!(Cli::try_parse_from(["eia", flag, "1"]).is_ok());
    }
}
