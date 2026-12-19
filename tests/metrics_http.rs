use eia::engine::GdsfPolicy;
use eia::lease::LeaseCoordinator;
use eia::metrics;
use eia::server::{DynPolicy, DynState};
use eia::state::ServerState;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn state() -> DynState {
    let policy: DynPolicy = Box::new(GdsfPolicy::new());
    Arc::new(Mutex::new(ServerState::new(
        Default::default(),
        policy,
        LeaseCoordinator::with_seed(0),
    )))
}

async fn assert_status(request: &[u8], expected: u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(metrics::run(listener, state()));
    let mut client = TcpStream::connect(addr).await.unwrap();
    client.write_all(request).await.unwrap();
    let mut status = [0; 12];
    tokio::time::timeout(Duration::from_secs(3), client.read_exact(&mut status))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        std::str::from_utf8(&status).unwrap(),
        format!("HTTP/1.1 {expected}")
    );
    task.abort();
}

#[tokio::test]
async fn metrics_rejects_malformed_requests_before_routing() {
    for request in [
        "GET /metrics HTTP/1.1\r\nHost: localhost\r\nInvalidHeader\r\n\r\n",
        "GET /metrics HTTP/1.1\r\n\r\n",
        "GET /metrics HTTP/1.1\r\nHost: a\r\nhost: b\r\n\r\n",
        "GET /metrics HTTP/1.1\r\nHost: \t\r\n\r\n",
        "GET /metrics HTTP/1.0\r\nBad Name: x\r\n\r\n",
        "GET /metrics HTTP/1.0\r\nBad : x\r\n\r\n",
        "GET /metrics HTTP/1.0\r\nX: \x00\r\n\r\n",
        "GET /metrics HTTP/1.0\nX: x\r\n\r\n",
        "GET /metrics HTTP/1.0 extra\r\n\r\n",
        "GET /other HTTP/1.0\r\nBad\r\n\r\n",
    ] {
        assert_status(request.as_bytes(), 400).await;
    }
    assert_status(b"GET /metrics HTTP/1.0\r\n\r\n", 200).await;
    assert_status(
        b"GET /metrics HTTP/1.1\r\nhost: [::1]:9090\r\nX-Info: a:\tb\r\n\r\n",
        200,
    )
    .await;
    assert_status(b"GET /other HTTP/1.0\r\n\r\n", 404).await;
}

#[tokio::test]
async fn metrics_limit_includes_terminator_and_excludes_trailing_bytes() {
    let mut request = b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nX-Test: ".to_vec();
    request.resize(8192 - 4, b'a');
    request.extend_from_slice(b"\r\n\r\n");
    assert_status(&request, 200).await;
    request.extend_from_slice(b"extra bytes");
    assert_status(&request, 200).await;
    request.insert(8192 - 4, b'a');
    assert_status(&request, 400).await;
}
