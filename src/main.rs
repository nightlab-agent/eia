use clap::Parser;
use eia::config::{Cli, PolicyChoice};
use eia::engine::{AdaptivePolicy, EvictionPolicy, GdsfPolicy, LruPolicy};
use eia::lease::LeaseCoordinator;
use eia::server::{DynState, run_with_limit};
use eia::state::ServerState;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let cli = Cli::parse();
    if cli.eviction_policy == PolicyChoice::Adaptive && cli.initial_freq != 1 {
        return Err("adaptive requires --initial-freq 1".into());
    }
    let (policy, name): (Box<dyn EvictionPolicy + Send>, &str) = match cli.eviction_policy {
        PolicyChoice::Gdsf => (Box::new(GdsfPolicy::new()), "GDSF"),
        PolicyChoice::Lru => (Box::new(LruPolicy::new()), "LRU"),
        PolicyChoice::Adaptive => (Box::new(AdaptivePolicy::new()), "ADAPTIVE"),
    };
    let state: DynState = Arc::new(Mutex::new(ServerState::new(
        cli.state_config(),
        policy,
        LeaseCoordinator::new()?,
    )));
    let listener = TcpListener::bind((cli.host.as_str(), cli.port)).await?;
    let metrics_listener = TcpListener::bind((cli.host.as_str(), cli.metrics_port)).await?;
    tracing::info!(address = %listener.local_addr()?, "EIA listening");
    tracing::info!(address = %metrics_listener.local_addr()?, "EIA metrics listening");
    tokio::try_join!(
        run_with_limit(
            listener,
            Arc::clone(&state),
            name.to_owned(),
            cli.max_connections
        ),
        eia::metrics::run_with_limit(metrics_listener, state, cli.max_metrics_connections)
    )?;
    Ok(())
}
