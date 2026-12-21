# EIA

[![CI](https://github.com/shayen71421/eia/actions/workflows/ci.yml/badge.svg)](https://github.com/shayen71421/eia/actions/workflows/ci.yml)

**The cache that optimizes your bill, not your hit rate.**

EIA is a RESP2-compatible in-memory cache implementing the [documented command subset](docs/PROTOCOL.md). It combines four primitives inside one server:

- **Cost-aware GDSF eviction** ranks entries by integer micro-USD recomputation cost, accounted size, and access frequency. Named cost classes use write-time snapshots.
- **Native single-flight leases** (`CACHE.LEASE.*`) use fencing tokens that increase within a server process. `DEL`, direct `SET`, `EXPIRE <= 0`, and `FLUSHDB` invalidate active leases.
- **Metadata-only Shadow LRU** simulates conventional LRU under the same logical capacity limits. Its counterfactual eviction savings are separate from stampede avoidance.
- **Built-in observability** exposes `COST.STATS*` JSON replies and Prometheus metrics at `/metrics` with the `eia_` prefix.

EIA does not claim to invent economic caching, GDSF, single-flight, or shadow caching. Its contribution is bringing cost-aware eviction, server-side leases with fencing tokens, Shadow LRU counterfactual savings, and Prometheus observability into one Rust RESP2 server.

The opt-in `--eviction-policy adaptive` mode runs metadata-only LRU, LFU, and GDSF-f1 competitors under the same limits. At the first hit or successful write after reaching the read threshold (default 2,000), it compares their known-cost estimates with the observed active-policy cost and switches only when an alternative clears the configured gain and cooldown gates. A switch re-indexes resident entries without dropping values, costs, frequencies, or TTLs. This is a heuristic inspired by adaptive caching research, not an optimal-policy guarantee.

```mermaid
flowchart LR
    client[RESP2 client] --> connection[server::connection + protocol::parser]
    connection --> state
    sweep[server::runtime periodic sweep] --> state
    metrics[metrics::prometheus /metrics listener] --> state
    subgraph state[Single Mutex state::ServerState]
        engine[engine::Cache + active EvictionPolicy]
        leases[lease::LeaseCoordinator]
        shadows[shadow::ShadowLru + state::AdaptiveController]
        classes[economics::CostClasses + CostStats]
    end
```

## Larger-capacity results

These are deterministic in-process traces with 1,000 entries and a 4 MiB logical byte cap. Policy columns share the same inputs. Economic counts come from the reproducible trace; elapsed times are medians of five release runs. Adaptive includes the full Shadow LRU and accounting path, so its runtime measures more than the policy controller alone. See [methodology, timing ranges, and complete tables](docs/BENCHMARKS.md).

| Workload | Policy | Hits / misses | Hit rate | Est. recomputation cost | Evictions | Shadow / adaptive metadata | Median elapsed |
|---|---|---:|---:|---:|---:|---:|---:|
| LLM mixed-cost, 100k | LRU | 73,683 / 26,317 | 73.68% | $192.145150 (`192,145,150` µUSD) | 25,317 | 0 / 0 B | 58.41 ms |
| LLM mixed-cost, 100k | GDSF-f1 | 72,203 / 27,797 | 72.20% | $78.183300 (`78,183,300` µUSD) | 26,797 | 0 / 0 B | 58.73 ms |
| LLM mixed-cost, 100k | Adaptive | 72,246 / 27,754 | 72.25% | $79.929400 (`79,929,400` µUSD) | 26,754 | 71,411 / 286,704 B | 207.44 ms |
| Shifting uniform-cost, 100k | LRU | 78,777 / 21,223 | 78.78% | $2.122300 (`2,122,300` µUSD) | 20,223 | 0 / 0 B | 51.48 ms |
| Shifting uniform-cost, 100k | GDSF-f1 | 70,782 / 29,218 | 70.78% | $2.921800 (`2,921,800` µUSD) | 28,218 | 0 / 0 B | 64.89 ms |
| Shifting uniform-cost, 100k | Adaptive | 78,337 / 21,663 | 78.34% | $2.166300 (`2,166,300` µUSD) | 20,663 | 73,901 / 292,820 B | 206.53 ms |
| Shift → LLM → shift, 150k | LRU | 115,350 / 34,650 | 76.90% | $103.810250 (`103,810,250` µUSD) | 33,650 | 0 / 0 B | 80.01 ms |
| Shift → LLM → shift, 150k | GDSF-f1 | 85,078 / 64,922 | 56.72% | $51.715450 (`51,715,450` µUSD) | 63,922 | 0 / 0 B | 111.75 ms |
| Shift → LLM → shift, 150k | Adaptive | 114,085 / 35,915 | 76.06% | $50.209350 (`50,209,350` µUSD) | 34,915 | 73,882 / 291,280 B | 306.79 ms |

On the 100k LLM trace, GDSF-f1 cut estimated recomputation cost by **59.31%** versus LRU despite a 1.48 percentage-point lower hit rate. Across the 150k shift → LLM → shift trace, Adaptive cost **51.63% less than static LRU** and **2.91% less than static GDSF-f1**. It ended the middle phase on GDSF-f1 and the final phase on LRU.

Adaptive cost **2.07% more** than LRU on the uniform shifting workload and **14.92% more** in the last 50k reads of the phase-change trace. Adaptive also used more CPU time and metadata than the direct-cache baselines. The Shadow and adaptive columns report separate logical estimates outside the production limit. Add them to estimate the total simulation overhead in bytes.

## Why hit rate can mislead

These are **synthetic, deterministic 20,000-operation traces** with a 16-entry cache. Elapsed times come from one run; the generator, full 400-operation results, and Criterion timings are in [BENCHMARKS.md](docs/BENCHMARKS.md).

| Workload | Policy | Hit rate | Est. recomputation cost | Evictions | Shadow metadata | Elapsed |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| Expensive LLM | LRU | 24.85% | $95.606600 (`95,606,600` µUSD) | 15,015 | 0 B | 5.16 ms |
| Expensive LLM | GDSF (`initial_freq=0`) | 25.05% | $26.523650 (`26,523,650` µUSD) | 14,973 | 0 B | 4.96 ms |
| Expensive LLM | **GDSF (`initial_freq=1`)** | **25.09%** | **$1.148750 (`1,148,750` µUSD)** | 14,967 | 0 B | 5.05 ms |
| Expensive LLM | GDSF (`f1`) + Shadow/accounting | 25.09% | $1.148750 (`1,148,750` µUSD) | 14,967 | 1,119 B | 11.88 ms |
| Shifting hot-set | **LRU** | **83.80%** | **$0.323900 (`323,900` µUSD)** | 3,223 | 0 B | 3.50 ms |
| Shifting hot-set | GDSF (`initial_freq=1`) | 81.74% | $0.365200 (`365,200` µUSD) | 3,636 | 0 B | 3.38 ms |
| Shifting hot-set | GDSF (`initial_freq=0`) | 80.13% | $0.397400 (`397,400` µUSD) | 3,958 | 0 B | 3.28 ms |
| Shifting hot-set | GDSF (`f1`) + Shadow/accounting | 81.74% | $0.365200 (`365,200` µUSD) | 3,636 | 1,119 B | 8.26 ms |

On the mixed-cost LLM trace, GDSF-f1 has a 0.24 percentage-point higher hit rate than LRU and **98.8% lower estimated recomputation cost** (83.2×). GDSF-f0 costs 23.1× more than f1: an expensive new entry starts with no cost-weighted priority until it is accessed again. On the uniform-cost shifting hot-set, GDSF-f1 costs 12.8% more than LRU and has a 2.06 percentage-point lower hit rate as formerly hot keys retain frequency.

Shadow LRU and standalone LRU agreed on hits, misses and cost in both runs. On the shifting hot set, the live estimate correctly shows **−41,300 µUSD** in savings. These figures describe synthetic requests and estimated costs. `coalesced_waits` counts `WAIT` replies to competing `CACHE.LEASE.ACQUIRE` calls, including retries by the same client, rather than unique client identities. The `+ Shadow/accounting` timings include the full server-state path; they do not isolate Shadow LRU CPU cost.

## Build and run

Rust stable with edition 2024 support is required.

```sh
git clone https://github.com/shayen71421/eia.git

cd eia
cargo build --release
cargo test
cargo run --release -- --host 127.0.0.1 --port 6379 --metrics-port 9090 \
  --max-entries 100000 --max-bytes 67108864 --eviction-policy gdsf --initial-freq 1
```

The default policy is GDSF with `--initial-freq 1`. Use `--eviction-policy lru` for a recency baseline or `--initial-freq 0` to compare GDSF admission behavior. Opt in to the controller with `--eviction-policy adaptive`; tune it with `--adaptive-window-ops` (default 2000), `--adaptive-cooldown-ops` (default 1000), and `--adaptive-min-gain-bps` (default 300, or 3%). Adaptive requires `--initial-freq 1`. `--ms-to-microusd RATE` converts supplied or observed milliseconds into micro-USD; without it, durations are telemetry only. `cargo run -- --help` lists all flags. Structured logs honor `RUST_LOG`. The Prometheus listener uses port 9090 by default. `--max-connections` (default 512) caps the RESP clients served at once; a client beyond it receives `-ERR max number of clients reached` and is closed. `--max-metrics-connections` (default 64) does the same for the metrics listener, which answers `503 Service Unavailable`. A slot comes back when its connection closes, normally or on an error. Keep both limits together below the process's open-file limit (`ulimit -n`); a failed accept is logged and retried rather than stopping the server.

## Try the commands

With the server running, use a RESP2 client such as `redis-cli`:

```sh
redis-cli PING
redis-cli COST.CLASS.SET sql:heavy 2500
redis-cli SET report payload CLASS sql:heavy EX 60
redis-cli GET report
redis-cli COST.STATS
redis-cli COST.STATS TOPKEYS 5
curl http://127.0.0.1:9090/metrics
```

For a missing key, run `redis-cli --raw CACHE.LEASE.ACQUIRE missing-key`. A `LEASE` reply contains the fencing token and timeout in milliseconds. Commit with **the token returned by your own acquisition**:

```sh
redis-cli CACHE.LEASE.COMMIT missing-key TOKEN_FROM_ACQUIRE result COST_MICROUSD 800
```

Replace `TOKEN_FROM_ACQUIRE` with that integer before running the command. A competing acquisition returns `WAIT` with a retry interval. Invalid, expired, or invalidated tokens cannot commit. See the [protocol reference](docs/PROTOCOL.md) for exact syntax and replies; EIA does not implement the full Redis command set.

## Further reading

[Architecture](docs/ARCHITECTURE.md) · [Cost model](docs/COST_MODEL.md) · [Benchmarks](docs/BENCHMARKS.md) · [Design decisions](docs/DESIGN_DECISIONS.md) · [Contributing](CONTRIBUTING.md) · [Specification](SPEC.md)

## Prior art

- **GDSF** is the established cost, size, and frequency-aware eviction family; EIA implements a fixed-point version.
- [Go singleflight](https://pkg.go.dev/golang.org/x/sync/singleflight) suppresses duplicate calls, while [Facebook Memcache leases](https://www.usenix.org/system/files/conference/nsdi13/nsdi13-final170_update.pdf) address stampedes and stale writes with lease tokens.
- [Google Research's linear elastic caching for Spanner](https://research.google/blog/optimizing-cloud-economics-with-linear-elastic-caching/) evaluates against GDSF as a baseline while optimizing cache economics.
- [Redis LangCache](https://redis.io/docs/latest/operate/rc/langcache/) is managed semantic caching aimed in part at LLM API expenditure; EIA is an exact-key cache.
- [LeCaR (HotStorage '18)](https://www.usenix.org/system/files/conference/hotstorage18/hotstorage18-paper-vietri.pdf) adapts between LRU and LFU using regret and history tracking.

## Known limitations

EIA implements a RESP2 command subset, so it is not a drop-in full Redis replacement. It has no authentication or TLS yet. Costs generally require manual assignment; `AUTO_COST` records observed fill latency and converts it to micro-USD only when `--ms-to-microusd` is supplied, so the result is a latency proxy rather than a provider bill. The in-memory v1 design uses one Mutex for state. Its `ENTRY_OVERHEAD` estimate represents logical accounting, not allocator RSS.

The project was renamed from EZÃ/eza to EIA/eia because `eza` already names a widely used `ls` replacement. [SPEC.md](SPEC.md) is retained unchanged as the original v1 specification artifact.
