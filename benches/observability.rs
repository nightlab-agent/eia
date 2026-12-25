//! How long INFO, COST.STATS and /metrics keep other clients off the state mutex.
//!
//! One client repeats an observability request over TCP while a second thread
//! takes the same mutex for a GET every 100 µs and records how long it waited.
use bytes::Bytes;
use eia::economics::CostInput;
use eia::engine::GdsfPolicy;
use eia::lease::LeaseCoordinator;
use eia::server::{DynPolicy, DynState};
use eia::state::{ServerState, StateConfig};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const MIN_REQUESTS: usize = 10;
const MIN_TIME: Duration = Duration::from_secs(1);

fn populated(entries: usize, classes: usize) -> DynState {
    let policy: DynPolicy = Box::new(GdsfPolicy::new());
    let mut state = ServerState::new(
        StateConfig::default(),
        policy,
        LeaseCoordinator::with_seed(0),
    );
    for class in 0..classes {
        state
            .set_class(format!("class:{class}"), class as u64 + 1)
            .unwrap();
    }
    let now = Instant::now();
    for i in 0..entries {
        let input = CostInput {
            class: Some(format!("class:{}", i % classes)),
            ..Default::default()
        };
        let key = Bytes::from(format!("key:{i:08}"));
        state
            .set(key, Bytes::from_static(b"value"), input, None, now)
            .unwrap();
    }
    assert_eq!(state.cache().entry_count(), entries);
    Arc::new(Mutex::new(state))
}

fn resp(stream: &mut BufReader<TcpStream>, command: &str) {
    let words: Vec<_> = command.split(' ').collect();
    let mut request = format!("*{}\r\n", words.len());
    for word in words {
        request.push_str(&format!("${}\r\n{word}\r\n", word.len()));
    }
    stream.get_mut().write_all(request.as_bytes()).unwrap();
    let mut header = String::new();
    stream.read_line(&mut header).unwrap();
    let length: usize = header.trim_end()[1..].parse().unwrap();
    stream.read_exact(&mut vec![0; length + 2]).unwrap();
}

fn scrape(address: SocketAddr) {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(b"GET /metrics HTTP/1.0\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"));
}

fn percentile(sorted: &[Duration], percent: usize) -> f64 {
    sorted[(sorted.len() - 1) * percent / 100].as_secs_f64() * 1e6
}

fn measure(state: &DynState, mut request: impl FnMut()) -> (Vec<Duration>, Vec<Duration>) {
    let stop = Arc::new(AtomicBool::new(false));
    let probe = {
        let (state, stop) = (Arc::clone(state), Arc::clone(&stop));
        thread::spawn(move || {
            let mut waits = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let start = Instant::now();
                let mut guard = state.lock().unwrap();
                waits.push(start.elapsed());
                guard.get(b"key:00000001", Instant::now()).unwrap();
                drop(guard);
                thread::sleep(Duration::from_micros(100));
            }
            waits
        })
    };
    let start = Instant::now();
    let mut latencies = Vec::new();
    while latencies.len() < MIN_REQUESTS || start.elapsed() < MIN_TIME {
        let sent = Instant::now();
        request();
        latencies.push(sent.elapsed());
    }
    stop.store(true, Ordering::Relaxed);
    let mut waits = probe.join().unwrap();
    latencies.sort();
    waits.sort();
    (latencies, waits)
}

fn main() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    println!("entries,classes,request,requests,latency_p50_us,get_wait_p99_us,get_wait_max_us");
    for (entries, classes) in [(1_000, 10), (100_000, 10), (100_000, 1_000)] {
        let state = populated(entries, classes);
        let (server, metrics) = runtime.block_on(async {
            let resp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addresses = (resp.local_addr().unwrap(), http.local_addr().unwrap());
            tokio::spawn(eia::server::run(resp, Arc::clone(&state), "GDSF".into()));
            tokio::spawn(eia::metrics::run(http, Arc::clone(&state)));
            addresses
        });
        let mut client = BufReader::new(TcpStream::connect(server).unwrap());
        client.get_ref().set_nodelay(true).unwrap();
        for name in [
            "GET key:00000002",
            "/metrics",
            "INFO",
            "COST.STATS",
            "COST.STATS TOPKEYS",
            "COST.STATS TOPKEYS 100000",
            "COST.STATS CLASSES",
        ] {
            let (latencies, waits) = measure(&state, || match name {
                "/metrics" => scrape(metrics),
                command => resp(&mut client, command),
            });
            println!(
                "{entries},{classes},{name},{},{:.0},{:.0},{:.0}",
                latencies.len(),
                percentile(&latencies, 50),
                percentile(&waits, 99),
                percentile(&waits, 100),
            );
        }
    }
}
