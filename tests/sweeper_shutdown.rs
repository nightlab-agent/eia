use eia::engine::LruPolicy;
use eia::lease::LeaseCoordinator;
use eia::state::{ServerState, StateConfig, start_sweeper};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn sweeper_shutdown_does_not_wait_for_the_state_lock() {
    let state = Arc::new(Mutex::new(ServerState::new(
        StateConfig::default(),
        LruPolicy::new(),
        LeaseCoordinator::with_seed(0),
    )));
    let guard = state.lock().unwrap();
    let worker = start_sweeper(&state, Duration::from_millis(1));
    // Only the sweeper can upgrade its weak reference. Wait for it to reach
    // the contended lock before testing shutdown.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Arc::strong_count(&state) == 1 {
        assert!(Instant::now() < deadline, "sweeper never started");
        thread::yield_now();
    }
    let (done, finished) = mpsc::channel();
    let join = thread::spawn(move || {
        drop(worker);
        done.send(()).unwrap();
    });
    let result = finished.recv_timeout(Duration::from_secs(2));
    drop(guard);
    join.join().unwrap();
    result.expect("sweeper needed the state lock to shut down");
}
