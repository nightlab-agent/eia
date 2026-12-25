use crate::engine::EvictionPolicy;
use crate::protocol::{self, Frame, MAX_BULK_LEN, encode, parse_frame};
use crate::state::ServerState;
use bytes::{Buf, BytesMut};
use std::io;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

// Two maximum-sized arguments (key and value), plus framing and options.
const MAX_REQUEST_LEN: usize = 2 * MAX_BULK_LEN + 1024 * 1024;

pub async fn handle_connection<P: EvictionPolicy + Send + 'static>(
    mut stream: TcpStream,
    state: Arc<Mutex<ServerState<P>>>,
    policy: String,
) -> io::Result<()> {
    let mut buffer = BytesMut::with_capacity(4096);
    loop {
        loop {
            match parse_frame(&buffer) {
                Ok(Some((request, used))) => {
                    buffer.advance(used);
                    let reply = {
                        let mut guard = state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        protocol::run(&mut *guard, request, &policy)
                    };
                    // Reports are formatted here, after the state lock is released.
                    stream.write_all(&encode(&reply.into_frame())).await?;
                }
                Ok(None) => break,
                Err(error) => {
                    stream
                        .write_all(&encode(&Frame::err(format!("ERR {error}"))))
                        .await?;
                    return Ok(());
                }
            }
        }
        if buffer.len() == MAX_REQUEST_LEN {
            stream
                .write_all(&encode(&Frame::err("ERR request exceeds size limit")))
                .await?;
            return Ok(());
        }
        // Never read past the current request budget. A complete frame at
        // the exact limit is parsed first, and pipelined frames start fresh.
        let read = (&mut stream)
            .take((MAX_REQUEST_LEN - buffer.len()) as u64)
            .read_buf(&mut buffer)
            .await?;
        if read == 0 {
            return Ok(());
        }
    }
}
