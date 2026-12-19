use eia::engine::LruPolicy;
use eia::lease::LeaseCoordinator;
use eia::protocol::{Frame, MAX_BULK_LEN, ParseError, encode, parse_frame};
use eia::server::handle_connection;
use eia::state::{ServerState, StateConfig};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[test]
fn lengths_are_unsigned_except_for_the_exact_null_sentinel() {
    for prefix in ['*', '$'] {
        for length in ["", "+1", "-0", "-01", "-2", "1a"] {
            let wire = format!("{prefix}{length}\r\n");
            assert_eq!(parse_frame(wire.as_bytes()), Err(ParseError::InvalidLength));
        }
    }
    assert_eq!(parse_frame(b"*-1\r\n"), Ok(Some((Frame::NullArray, 5))));
    assert_eq!(parse_frame(b"$-1\r\n"), Ok(Some((Frame::Bulk(None), 5))));
}

#[test]
fn resp_integers_are_signed_64_bit_on_input_and_output() {
    for n in [i64::MIN, 0, i64::MAX] {
        let frame = Frame::Integer(n.into());
        let wire = format!(":{n}\r\n");
        assert_eq!(encode(&frame), wire.as_bytes());
        assert_eq!(parse_frame(wire.as_bytes()), Ok(Some((frame, wire.len()))));
    }
    assert_eq!(parse_frame(b":+1\r\n"), Ok(Some((Frame::Integer(1), 5))));
    for n in [i128::from(i64::MIN) - 1, i128::from(i64::MAX) + 1] {
        assert!(parse_frame(format!(":{n}\r\n").as_bytes()).is_err());
        let reply = Frame::Array(vec![Frame::bulk("LEASE"), Frame::Integer(n)]);
        assert_eq!(encode(&reply), b"-ERR integer outside RESP2 range\r\n");
    }
}

#[test]
fn split_crlf_at_the_line_limit_is_still_incomplete() {
    let mut line = vec![b'x'; MAX_BULK_LEN + 1];
    line[0] = b'+';
    line.push(b'\r');
    assert_eq!(parse_frame(&line), Ok(None));
    line.push(b'\n');
    let (Frame::Simple(body), used) = parse_frame(&line).unwrap().unwrap() else {
        panic!("expected a simple string");
    };
    assert_eq!((body.len(), used), (MAX_BULK_LEN, line.len()));
    line[MAX_BULK_LEN + 1] = b'x';
    assert_eq!(parse_frame(&line), Err(ParseError::TooLarge));
}

fn state(seed: u64) -> ServerState<LruPolicy> {
    ServerState::new(
        StateConfig::default(),
        LruPolicy::new(),
        LeaseCoordinator::with_seed(seed),
    )
}

#[tokio::test]
async fn tcp_request_budget_applies_to_one_frame_across_reads() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let shared = Arc::new(Mutex::new(state(0)));
        let worker = tokio::spawn(handle_connection(server, shared, "LRU".to_string()));

        // Two maximum-length keys and one smaller key. The first request
        // fits exactly, and the second needs one more byte to complete.
        let limit = 33 * 1024 * 1024;
        let start = b"*4\r\n+EXISTS\r\n";
        let header = format!("${MAX_BULK_LEN}\r\n");
        let chunk = vec![b'x'; 256 * 1024];
        let remaining = limit - start.len() - 2 * (header.len() + MAX_BULK_LEN + 2);
        for extra in 0..=1 {
            client.write_all(start).await.unwrap();
            for _ in 0..2 {
                client.write_all(header.as_bytes()).await.unwrap();
                for _ in 0..MAX_BULK_LEN / chunk.len() {
                    client.write_all(&chunk).await.unwrap();
                }
                client.write_all(b"\r\n").await.unwrap();
            }
            let last = remaining - b"$0000000\r\n\r\n".len() + extra;
            let mut end = format!("${last}\r\n").into_bytes();
            end.resize(end.len() + last, b'z');
            end.extend_from_slice(b"\r\n");
            assert_eq!(end.len(), remaining + extra);
            if extra == 0 {
                end.extend_from_slice(b"*1\r\n+PING\r\n");
                client.write_all(&end).await.unwrap();
                let mut replies = [0; 11];
                client.read_exact(&mut replies).await.unwrap();
                assert_eq!(&replies, b":0\r\n+PONG\r\n");
            } else {
                client.write_all(&end[..remaining]).await.unwrap();
                let mut reply = Vec::new();
                client.read_to_end(&mut reply).await.unwrap();
                assert_eq!(reply, b"-ERR request exceeds size limit\r\n");
            }
        }
        worker.await.unwrap().unwrap();
    })
    .await
    .expect("timed out waiting for framed commands");
}
