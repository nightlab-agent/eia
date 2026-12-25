# EIA benchmarks

## GET wait behind observability requests · 2026-12-21

```sh
cargo bench --locked --bench observability
```

One client repeats a request over loopback TCP. A second thread takes the state mutex for a GET, sleeps 100 µs and repeats, and records how long it waited for the mutex. Each row runs for at least one second and at least 10 requests. "Before" is commit 3f0f7d1 with this benchmark added; "after" counts `COST.STATS CLASSES` in one pass and selects `TOPKEYS` under the lock, then sorts `TOPKEYS` and formats both after release. The policy is GDSF. This is one run of each on x86-64 Linux (i5-11400F, 4 virtual CPUs) with Rust 1.99.1. Times are in µs, before → after.

| Entries | Classes | Repeated request | Request p50 | GET wait p99 | GET wait max |
|---:|---:|---|---:|---:|---:|
| 1,000 | 10 | `COST.STATS TOPKEYS` | 163 → 85 | 164 → 47 | 435 → 317 |
| 1,000 | 10 | `COST.STATS TOPKEYS 100000` | 1,008 → 906 | 1,711 → 83 | 5,200 → 154 |
| 1,000 | 10 | `COST.STATS CLASSES` | 147 → 109 | 129 → 78 | 344 → 201 |
| 100,000 | 10 | `COST.STATS TOPKEYS` | 33,607 → 5,018 | 39,184 → 8,324 | 44,368 → 9,802 |
| 100,000 | 10 | `COST.STATS TOPKEYS 100000` | 165,711 → 130,501 | 173,675 → 0 | 200,396 → 19,690 |
| 100,000 | 10 | `COST.STATS CLASSES` | 27,494 → 15,449 | 40,961 → 27,314 | 45,732 → 28,605 |
| 100,000 | 1,000 | `COST.STATS TOPKEYS` | 24,265 → 2,284 | 46,757 → 3,140 | 54,441 → 3,315 |
| 100,000 | 1,000 | `COST.STATS TOPKEYS 100000` | 152,089 → 131,736 | 164,393 → 0 | 211,703 → 13,543 |
| 100,000 | 1,000 | `COST.STATS CLASSES` | 2,513,862 → 13,367 | 2,773,642 → 17,957 | 2,936,654 → 23,259 |

`CLASSES` scanned every entry once per class. It now makes one pass, so its cost no longer grows with entries times classes. `TOPKEYS` sorted every entry; it now selects the requested number first. With 100,000 entries and a limit that covers them all, the request still takes over 100 ms, but most of that is now outside the lock. Its p99 of 0 does not mean that no GET waits: a blocked GET counts as one sample however long it waits, so read the maximum, 14 to 20 ms.

The benchmark also prints `/metrics`, INFO, plain `COST.STATS` and a GET baseline, which this change does not touch. The GET wait p99 for the first three was 4 to 36 µs with 1,000 entries and 0.9 to 2.1 ms with 100,000. Their formatting does not depend on the number of entries, but the expiration sweep they run first does, so with many entries formatting them outside the lock would save little. The adaptive policy also sums its candidate metadata for these three under the lock; that was not measured. `CLASSES` and `TOPKEYS` still visit every entry under the lock, so their wait grows with the number of entries.

## Independent fill replay · 2026-12-19

These measurements use the corrected simulator on x86-64 Linux with Rust 1.98.1. The timing runs included the companion fixes for #11. The replay tests compare costs directly and can run independently. Replay the fixed-seed inputs from the repository root.

```sh
cargo bench --locked --bench workloads
cargo bench --locked --bench workloads -- --large
cargo bench --locked --bench workloads -- --realistic
cargo test --locked --test bench_replay --test policy_replay
```

Each policy fills its own misses. Savings are the standalone LRU cost minus production cost. A negative value means production cost more than LRU. Across all three modes, the full-state rows matched standalone LRU for shadow hits, misses and cost, including all three phase deltas.

| Trace | Production | Shadow hits / misses | Production µUSD | Shadow and standalone LRU µUSD | Savings µUSD |
|---|---|---:|---:|---:|---:|
| expensive_llm | GDSF-f1+Shadow | 4,969 / 15,031 | 1,148,750 | 95,606,600 | 94,457,850 |
| shifting_hot_set | GDSF-f1+Shadow | 16,761 / 3,239 | 365,200 | 323,900 | -41,300 |
| llm_mixed_100k | Adaptive | 73,683 / 26,317 | 79,929,400 | 192,145,150 | 112,215,750 |
| shifting_uniform_100k | Adaptive | 78,777 / 21,223 | 2,166,300 | 2,122,300 | -44,000 |
| phase_change_150k | Adaptive | 115,350 / 34,650 | 50,209,350 | 103,810,250 | 53,600,900 |
| phase_shift_first | Adaptive | 39,358 / 10,642 | 1,069,700 | 1,064,200 | -5,500 |
| phase_llm_middle | Adaptive | 36,624 / 13,376 | 47,917,850 | 101,682,850 | 53,765,000 |
| phase_shift_final | Adaptive | 39,368 / 10,632 | 1,221,800 | 1,063,200 | -158,600 |
| size_cost_100k | Adaptive | 9,979 / 90,021 | 405,659,533 | 448,965,129 | 43,305,596 |

On the 20,000-read shifting trace, the old simulator priced some misses repeatedly and reported +795,200 µUSD. Filling simulated misses yields −41,300 µUSD, the same result as subtracting direct GDSF-f1 cost from direct LRU cost. Both 20,000-read runs ended with 1,119 logical bytes of Shadow metadata.

### Larger-capacity runs with corrected candidates

Each variant receives the same synthetic trace with 1,000 entries and a 4 MiB logical limit. The shifting generator selects the hot region with probability 85%. Its fallback can also hit that region. The 150k trace runs three uninterrupted 50k phases. Phase rows show deltas for counts and costs, with policy and metadata at the phase end.

Five consecutive release runs produced identical counts, costs and switch decisions. Time columns use the median and range of the five elapsed times, excluding trace generation. Direct-cache timings omit the simulation and accounting work included in Adaptive. All costs are estimates. No external computation or network time was measured.

| Workload | Policy | Hits / misses | Cost µUSD | Evictions | Logical bytes | Shadow / adaptive bytes | Switches | End policy | Median ms [min, max] |
|---|---|---:|---:|---:|---:|---:|---:|---|---:|
| llm_mixed_100k | LRU | 73,683 / 26,317 | 192,145,150 | 25,317 | 199,411 | 0 / 0 | 0 | LRU | 58.41 [56.80, 59.34] |
| llm_mixed_100k | LFU | 77,817 / 22,183 | 88,841,650 | 21,183 | 199,200 | 0 / 0 | 0 | LFU | 48.43 [46.02, 48.82] |
| llm_mixed_100k | GDSF-f1 | 72,203 / 27,797 | 78,183,300 | 26,797 | 200,093 | 0 / 0 | 0 | GDSF-f1 | 58.73 [55.49, 59.46] |
| llm_mixed_100k | GDSF-f0 | 77,825 / 22,175 | 88,841,250 | 21,175 | 199,196 | 0 / 0 | 0 | GDSF-f0 | 49.75 [47.55, 72.71] |
| llm_mixed_100k | Adaptive | 72,246 / 27,754 | 79,929,400 | 26,754 | 200,091 | 71,411 / 286,704 | 1 | GDSF-f1 | 207.44 [202.36, 218.08] |
| shifting_uniform_100k | LRU | 78,777 / 21,223 | 2,122,300 | 20,223 | 201,901 | 0 / 0 | 0 | LRU | 51.48 [50.37, 53.87] |
| shifting_uniform_100k | LFU | 19,112 / 80,888 | 8,088,800 | 79,888 | 200,958 | 0 / 0 | 0 | LFU | 93.53 [89.81, 100.91] |
| shifting_uniform_100k | GDSF-f1 | 70,782 / 29,218 | 2,921,800 | 28,218 | 201,961 | 0 / 0 | 0 | GDSF-f1 | 64.89 [60.37, 77.65] |
| shifting_uniform_100k | GDSF-f0 | 20,067 / 79,933 | 7,993,300 | 78,933 | 201,121 | 0 / 0 | 0 | GDSF-f0 | 95.90 [88.24, 99.70] |
| shifting_uniform_100k | Adaptive | 78,337 / 21,663 | 2,166,300 | 20,663 | 201,901 | 73,901 / 292,820 | 6 | LRU | 206.53 [199.29, 209.74] |
| phase_change_150k | LRU | 115,350 / 34,650 | 103,810,250 | 33,650 | 201,882 | 0 / 0 | 0 | LRU | 80.01 [78.24, 84.98] |
| phase_change_150k | LFU | 30,835 / 119,165 | 1,160,168,550 | 118,165 | 200,933 | 0 / 0 | 0 | LFU | 140.41 [135.42, 143.87] |
| phase_change_150k | GDSF-f1 | 85,078 / 64,922 | 51,715,450 | 63,922 | 200,465 | 0 / 0 | 0 | GDSF-f1 | 111.75 [108.10, 119.70] |
| phase_change_150k | GDSF-f0 | 42,176 / 107,824 | 599,459,350 | 106,824 | 200,926 | 0 / 0 | 0 | GDSF-f0 | 131.65 [126.14, 136.64] |
| phase_change_150k | Adaptive | 114,085 / 35,915 | 50,209,350 | 34,915 | 201,882 | 73,882 / 291,280 | 6 | LRU | 306.79 [299.20, 331.63] |
| size_cost_100k | LRU | 9,979 / 90,021 | 448,965,129 | 89,021 | 1,046,366 | 0 / 0 | 0 | LRU | 126.89 [122.95, 131.46] |
| size_cost_100k | LFU | 9,955 / 90,045 | 449,065,143 | 89,045 | 1,129,025 | 0 / 0 | 0 | LFU | 116.15 [111.64, 117.28] |
| size_cost_100k | GDSF-f1 | 9,901 / 90,099 | 404,669,637 | 89,099 | 179,581 | 0 / 0 | 0 | GDSF-f1 | 125.46 [121.59, 128.81] |
| size_cost_100k | GDSF-f0 | 9,957 / 90,043 | 448,875,160 | 89,043 | 1,116,929 | 0 / 0 | 0 | GDSF-f0 | 114.73 [112.57, 118.21] |
| size_cost_100k | Adaptive | 9,906 / 90,094 | 405,659,533 | 89,094 | 171,519 | 72,894 / 290,780 | 1 | GDSF-f1 | 325.74 [309.41, 348.97] |
| phase_shift_first | LRU | 39,358 / 10,642 | 1,064,200 | 9,642 | 201,868 | 0 / 0 | 0 | LRU | 25.39 [24.50, 26.52] |
| phase_shift_first | LFU | 9,046 / 40,954 | 4,095,400 | 39,954 | 200,958 | 0 / 0 | 0 | LFU | 47.05 [45.61, 49.35] |
| phase_shift_first | GDSF-f1 | 35,549 / 14,451 | 1,445,100 | 13,451 | 201,949 | 0 / 0 | 0 | GDSF-f1 | 30.94 [29.89, 41.09] |
| phase_shift_first | GDSF-f0 | 10,045 / 39,955 | 3,995,500 | 38,955 | 201,127 | 0 / 0 | 0 | GDSF-f0 | 46.97 [45.29, 52.81] |
| phase_shift_first | Adaptive | 39,303 / 10,697 | 1,069,700 | 9,697 | 201,868 | 73,868 / 292,775 | 2 | LRU | 98.42 [97.75, 100.94] |
| phase_llm_middle | LRU | 36,624 / 13,376 | 101,682,850 | 13,376 | 199,382 | 0 / 0 | 0 | LRU | 29.55 [28.50, 31.15] |
| phase_llm_middle | LFU | 11,764 / 38,236 | 1,152,075,650 | 38,236 | 200,931 | 0 / 0 | 0 | LFU | 46.22 [44.34, 46.84] |
| phase_llm_middle | GDSF-f1 | 36,081 / 13,919 | 46,615,150 | 13,919 | 200,008 | 0 / 0 | 0 | GDSF-f1 | 28.79 [27.85, 29.78] |
| phase_llm_middle | GDSF-f0 | 23,048 / 26,952 | 591,372,150 | 26,952 | 200,843 | 0 / 0 | 0 | GDSF-f0 | 35.53 [34.09, 36.12] |
| phase_llm_middle | Adaptive | 37,000 / 13,000 | 47,917,850 | 13,000 | 199,978 | 71,382 / 288,321 | 1 | GDSF-f1 | 103.53 [99.92, 124.19] |
| phase_shift_final | LRU | 39,368 / 10,632 | 1,063,200 | 10,632 | 201,882 | 0 / 0 | 0 | LRU | 25.40 [25.18, 27.31] |
| phase_shift_final | LFU | 10,025 / 39,975 | 3,997,500 | 39,975 | 200,933 | 0 / 0 | 0 | LFU | 47.14 [45.47, 48.11] |
| phase_shift_final | GDSF-f1 | 13,448 / 36,552 | 3,655,200 | 36,552 | 200,465 | 0 / 0 | 0 | GDSF-f1 | 51.40 [49.90, 52.66] |
| phase_shift_final | GDSF-f0 | 9,083 / 40,917 | 4,091,700 | 40,917 | 200,926 | 0 / 0 | 0 | GDSF-f0 | 48.76 [46.76, 49.43] |
| phase_shift_final | Adaptive | 37,782 / 12,218 | 1,221,800 | 12,218 | 201,882 | 73,882 / 291,280 | 3 | LRU | 103.73 [100.30, 106.49] |

Accurate candidate histories changed the controller's choices. Compared with the earlier run below, the standalone shifting trace went from two switches to six and cost rose from 2,127,800 to 2,166,300 µUSD. The three-phase run went from four switches to six and cost rose from 50,162,650 to 50,209,350 µUSD. Correcting past estimates cannot guarantee the best policy for future requests.

---

## Historical results before independent fills · 2026-12-17

The remaining tables preserve the earlier implementation's measurements, including the original Criterion results. Use the tables above for current adaptive decisions and Shadow estimates.

These are executed measurements from 2026-12-17 (UTC) on Linux 7.2.15+kali-amd64, x86_64, 12th Gen Intel Core i3-1215U (8 logical CPUs), 7.5 GiB RAM, `rustc 1.100.1`. Timings vary with system load.

## Reading the shadow columns

The workload CSV appends `shadow_lru_hits`, `shadow_lru_misses`, `shadow_lru_cost_micro_usd` and `eviction_savings_micro_usd`. Direct-cache variants leave these fields empty. A negative saving means production cost more than the simulated LRU. Each phase reports changes since its previous checkpoint. Compare the shadow columns with the standalone LRU row on the same trace to check the simulation.

## Reproduce

From the repository root:

```sh
cargo bench --bench workloads
cargo bench --bench workloads -- --large
cargo bench --bench eviction -- --noplot
```

`benches/support/mod.rs` generates deterministic traces using a fixed xorshift seed. The original non-stampede run replays 400 operations with `max_entries=16` and `max_bytes=4096`. Uniform draws 64 keys; Zipfian samples integer harmonic rank weights; hot-set puts 80% of accesses in 8 keys; shifting hot-set moves those 8 keys halfway through. LLM and SQL workloads assign high recomputation costs to selected keys. Large cheap values are 512 bytes; small expensive values are 8 bytes. Cold single-access uses 400 unique keys. Stampede runs 20 rounds of 8 simultaneous acquisitions for economic metrics, and one round of 4 for Criterion. Each successful stampede fill costs 1,000 micro-USD.

LRU, GDSF with initial frequency 1, and GDSF with initial frequency 0 use the same direct cache API and limits. `GDSF-f1+Shadow` uses the full `ServerState`, including Shadow LRU and economic accounting. The timing difference therefore includes all extra state work, and is not an isolated Shadow LRU allocation cost. For stampede, baseline variants use the same cache and lease coordinator under one mutex, while the Shadow variant uses the full state. `shadow_metadata_bytes` is the separate estimate outside the simulated cache limit.

The economic run counts estimated recomputation cost only on cache misses or completed fills. It does not measure actual billed expenditure. Its `elapsed_ns`, throughput, and latency are one executed run; the trace and counts are reproducible, while timings vary. In the stampede rows, `ops` counts acquisition attempts and `misses` counts lease grants; WAIT replies are not second misses.

## Original 400-operation deterministic economic run


The original expensive LLM result is a **small, deterministic 400-operation trace**. It is useful for checking policy behavior quickly, but it can be sensitive to initial cache filling and a short sequence of key choices. The separate 20,000-operation run below uses the same generator, costs, and memory budget to show whether the policy pattern persists over a longer trace. It is still one deterministic workload, not a claim about production traffic or statistical confidence.

**Initial frequency audit.** `GDSF-f1` gives a new item its cost-weighted priority immediately. `GDSF-f0` starts it at the inflation value `L`; an expensive item must receive a hit before its high cost raises its priority. That explains why f0 can have a similar or even higher hit rate yet incur much higher estimated cost on the LLM traces. On `cold_single_access`, every key appears once: LRU, f1, and f0 each record 0 hits, 400 misses, and 4,000,000 micro-USD. Their insertion priorities can change which unused key is evicted, but cannot avoid a recomputation in this trace. The small timing differences there are measured runtime variation, not an economic win for either frequency setting.

| Workload | Variant | Ops | Hits | Misses | Hit ratio | Est. cost (micro-USD) | Evictions | Memory B | Shadow metadata B | Stampede avoided (micro-USD) | Elapsed ns | Ops/s | µs/op |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| uniform_random | LRU | 400 | 93 | 307 | 0.2325 | 30700 | 291 | 1630 | 0 | 0 | 195188 | 2049306.3 | 0.488 |
| uniform_random | GDSF-f1 | 400 | 89 | 311 | 0.2225 | 31100 | 295 | 1630 | 0 | 0 | 177978 | 2247468.8 | 0.445 |
| uniform_random | GDSF-f0 | 400 | 97 | 303 | 0.2425 | 30300 | 287 | 1632 | 0 | 0 | 166034 | 2409145.1 | 0.415 |
| uniform_random | GDSF-f1+Shadow | 400 | 89 | 311 | 0.2225 | 31100 | 295 | 1630 | 1118 | 0 | 343487 | 1164527.3 | 0.859 |
| zipfian | LRU | 400 | 220 | 180 | 0.5500 | 18000 | 164 | 1626 | 0 | 0 | 135494 | 2952160.2 | 0.339 |
| zipfian | GDSF-f1 | 400 | 242 | 158 | 0.6050 | 15800 | 142 | 1623 | 0 | 0 | 137205 | 2915345.7 | 0.343 |
| zipfian | GDSF-f0 | 400 | 245 | 155 | 0.6125 | 15500 | 139 | 1623 | 0 | 0 | 132398 | 3021193.7 | 0.331 |
| zipfian | GDSF-f1+Shadow | 400 | 242 | 158 | 0.6050 | 15800 | 142 | 1623 | 1116 | 0 | 275852 | 1450052.9 | 0.690 |
| hot_set | LRU | 400 | 321 | 79 | 0.8025 | 7900 | 63 | 1624 | 0 | 0 | 112248 | 3563537.9 | 0.281 |
| hot_set | GDSF-f1 | 400 | 324 | 76 | 0.8100 | 7600 | 60 | 1624 | 0 | 0 | 115248 | 3470776.1 | 0.288 |
| hot_set | GDSF-f0 | 400 | 323 | 77 | 0.8075 | 7700 | 61 | 1624 | 0 | 0 | 123239 | 3245725.8 | 0.308 |
| hot_set | GDSF-f1+Shadow | 400 | 324 | 76 | 0.8100 | 7600 | 60 | 1624 | 1114 | 0 | 245712 | 1627922.1 | 0.614 |
| shifting_hot_set | LRU | 400 | 323 | 77 | 0.8075 | 7700 | 61 | 1630 | 0 | 0 | 109772 | 3643916.5 | 0.274 |
| shifting_hot_set | GDSF-f1 | 400 | 310 | 90 | 0.7750 | 9000 | 74 | 1627 | 0 | 0 | 169283 | 2362907.1 | 0.423 |
| shifting_hot_set | GDSF-f0 | 400 | 306 | 94 | 0.7650 | 9400 | 78 | 1624 | 0 | 0 | 83864 | 4769627.0 | 0.210 |
| shifting_hot_set | GDSF-f1+Shadow | 400 | 310 | 90 | 0.7750 | 9000 | 74 | 1627 | 1118 | 0 | 159334 | 2510449.7 | 0.398 |
| expensive_llm | LRU | 400 | 93 | 307 | 0.2325 | 1813550 | 291 | 1630 | 0 | 0 | 107473 | 3721865.0 | 0.269 |
| expensive_llm | GDSF-f1 | 400 | 88 | 312 | 0.2200 | 415200 | 296 | 1624 | 0 | 0 | 112447 | 3557231.4 | 0.281 |
| expensive_llm | GDSF-f0 | 400 | 97 | 303 | 0.2425 | 2163000 | 287 | 1632 | 0 | 0 | 103262 | 3873641.8 | 0.258 |
| expensive_llm | GDSF-f1+Shadow | 400 | 88 | 312 | 0.2200 | 415200 | 296 | 1624 | 1119 | 0 | 221318 | 1807354.1 | 0.553 |
| expensive_sql | LRU | 400 | 93 | 307 | 0.2325 | 293420 | 291 | 1630 | 0 | 0 | 105425 | 3794166.5 | 0.264 |
| expensive_sql | GDSF-f1 | 400 | 90 | 310 | 0.2250 | 70040 | 294 | 1629 | 0 | 0 | 110159 | 3631115.0 | 0.275 |
| expensive_sql | GDSF-f0 | 400 | 97 | 303 | 0.2425 | 325260 | 287 | 1632 | 0 | 0 | 104269 | 3836231.3 | 0.261 |
| expensive_sql | GDSF-f1+Shadow | 400 | 90 | 310 | 0.2250 | 70040 | 294 | 1629 | 1118 | 0 | 220987 | 1810061.2 | 0.552 |
| large_cheap | LRU | 400 | 37 | 363 | 0.0925 | 363 | 356 | 4074 | 0 | 0 | 105482 | 3792116.2 | 0.264 |
| large_cheap | GDSF-f1 | 400 | 36 | 364 | 0.0900 | 364 | 357 | 4074 | 0 | 0 | 102896 | 3887420.3 | 0.257 |
| large_cheap | GDSF-f0 | 400 | 33 | 367 | 0.0825 | 367 | 360 | 4073 | 0 | 0 | 102772 | 3892110.7 | 0.257 |
| large_cheap | GDSF-f1+Shadow | 400 | 36 | 364 | 0.0900 | 364 | 357 | 4074 | 490 | 0 | 213155 | 1876568.7 | 0.533 |
| small_expensive | LRU | 400 | 93 | 307 | 0.2325 | 614000 | 291 | 1246 | 0 | 0 | 154496 | 2589063.8 | 0.386 |
| small_expensive | GDSF-f1 | 400 | 89 | 311 | 0.2225 | 622000 | 295 | 1246 | 0 | 0 | 169756 | 2356323.2 | 0.424 |
| small_expensive | GDSF-f0 | 400 | 97 | 303 | 0.2425 | 606000 | 287 | 1248 | 0 | 0 | 303468 | 1318096.1 | 0.759 |
| small_expensive | GDSF-f1+Shadow | 400 | 89 | 311 | 0.2225 | 622000 | 295 | 1246 | 1118 | 0 | 401738 | 995673.8 | 1.004 |
| cold_single_access | LRU | 400 | 0 | 400 | 0.0000 | 4000000 | 384 | 1392 | 0 | 0 | 128878 | 3103710.5 | 0.322 |
| cold_single_access | GDSF-f1 | 400 | 0 | 400 | 0.0000 | 4000000 | 384 | 1392 | 0 | 0 | 129225 | 3095376.3 | 0.323 |
| cold_single_access | GDSF-f0 | 400 | 0 | 400 | 0.0000 | 4000000 | 384 | 1392 | 0 | 0 | 127319 | 3141714.9 | 0.318 |
| cold_single_access | GDSF-f1+Shadow | 400 | 0 | 400 | 0.0000 | 4000000 | 384 | 1392 | 1136 | 0 | 270793 | 1477143.1 | 0.677 |
| concurrent_stampede | LRU | 160 | 0 | 20 | 0.0000 | 20000 | 4 | 1322 | 0 | 140000 | 6593150 | 24267.6 | 41.207 |
| concurrent_stampede | GDSF-f1 | 160 | 0 | 20 | 0.0000 | 20000 | 4 | 1318 | 0 | 140000 | 2785582 | 57438.6 | 17.410 |
| concurrent_stampede | GDSF-f0 | 160 | 0 | 20 | 0.0000 | 20000 | 4 | 1322 | 0 | 140000 | 3231642 | 49510.4 | 20.198 |
| concurrent_stampede | GDSF-f1+Shadow | 160 | 0 | 20 | 0.0000 | 20000 | 4 | 1318 | 1194 | 140000 | 2785676 | 57436.7 | 17.410 |

## Larger 20,000-operation deterministic run

The same `max_entries=16`, `max_bytes=4096`, fixed xorshift seed, and per-key costs apply to every variant. `elapsed_ns`, ops/s, and µs/op are from this one executed run and will vary on rerun.

| Workload | Variant | Ops | Hits | Misses | Hit ratio | Est. cost (micro-USD) | Evictions | Memory B | Shadow metadata B | Stampede avoided (micro-USD) | Elapsed ns | Ops/s | µs/op |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| expensive_llm | LRU | 20000 | 4969 | 15031 | 0.2485 | 95606600 | 15015 | 1631 | 0 | 0 | 9943298 | 2011405.1 | 0.497 |
| expensive_llm | GDSF-f1 | 20000 | 5017 | 14983 | 0.2509 | 1148750 | 14967 | 1624 | 0 | 0 | 8236977 | 2428075.3 | 0.412 |
| expensive_llm | GDSF-f0 | 20000 | 5011 | 14989 | 0.2505 | 26523650 | 14973 | 1624 | 0 | 0 | 5611402 | 3564171.7 | 0.281 |
| expensive_llm | GDSF-f1+Shadow | 20000 | 5017 | 14983 | 0.2509 | 1148750 | 14967 | 1624 | 1120 | 0 | 10947359 | 1826924.6 | 0.547 |
| shifting_hot_set | LRU | 20000 | 16761 | 3239 | 0.8380 | 323900 | 3223 | 1631 | 0 | 0 | 3473029 | 5758662.0 | 0.174 |
| shifting_hot_set | GDSF-f1 | 20000 | 16348 | 3652 | 0.8174 | 365200 | 3636 | 1624 | 0 | 0 | 3597866 | 5558850.7 | 0.180 |
| shifting_hot_set | GDSF-f0 | 20000 | 16026 | 3974 | 0.8013 | 397400 | 3958 | 1624 | 0 | 0 | 3427485 | 5835182.4 | 0.171 |
| shifting_hot_set | GDSF-f1+Shadow | 20000 | 16348 | 3652 | 0.8174 | 365200 | 3636 | 1624 | 1120 | 0 | 7198904 | 2778200.7 | 0.360 |

For the larger LLM trace, GDSF-f1 recorded 5,017 hits and 1,148,750 micro-USD estimated cost, while f0 recorded 5,011 hits and 26,523,650 micro-USD. LRU recorded 4,969 hits and 95,606,600 micro-USD. The longer trace supports the earlier observation that cost-weighted first admission matters for these expensive keys. On the shifting hot-set, LRU recorded 16,761 hits and 323,900 micro-USD; GDSF-f1 recorded 16,348 hits and 365,200 micro-USD; f0 recorded 16,026 hits and 397,400 micro-USD. Frequency and aging can retain formerly hot entries after the hot set moves.

The full GDSF-f1+Shadow state reported 1,120 estimated shadow metadata bytes at the end of both larger runs. Its LLM run took 10,947,359 ns versus 8,236,977 ns for direct GDSF-f1; its shifting hot-set run took 7,198,904 ns versus 3,597,866 ns. This in-process trade-off pays extra CPU time to keep counterfactual LRU and accounting data. It includes `ServerState` dispatch and attribution work as well as Shadow LRU, so these timings do not isolate the simulator's own CPU cost. The Shadow view is observational and does not change Production's hit, miss, or eviction choices.

## Criterion throughput and latency

Criterion 0.5.1 used 10 samples, 50 ms warm-up, and 120 ms measurement time per case. Values below are the middle estimates printed by the executed run. Each non-stampede iteration processes 400 operations; stampede iterations process 4 concurrent acquisition attempts. Throughput units are Criterion's elements per second.

| Workload | Variant | Time per iteration | Throughput |
|---|---|---:|---:|
| uniform_random | LRU | 96.430 µs | 4.1481 Melem/s |
| uniform_random | GDSF-f1 | 96.207 µs | 4.1577 Melem/s |
| uniform_random | GDSF-f0 | 91.094 µs | 4.3910 Melem/s |
| uniform_random | GDSF-f1+Shadow | 218.69 µs | 1.8291 Melem/s |
| zipfian | LRU | 78.394 µs | 5.1024 Melem/s |
| zipfian | GDSF-f1 | 78.540 µs | 5.0929 Melem/s |
| zipfian | GDSF-f0 | 75.514 µs | 5.2970 Melem/s |
| zipfian | GDSF-f1+Shadow | 163.77 µs | 2.4425 Melem/s |
| hot_set | LRU | 66.270 µs | 6.0359 Melem/s |
| hot_set | GDSF-f1 | 66.407 µs | 6.0235 Melem/s |
| hot_set | GDSF-f0 | 65.545 µs | 6.1027 Melem/s |
| hot_set | GDSF-f1+Shadow | 141.18 µs | 2.8332 Melem/s |
| shifting_hot_set | LRU | 67.299 µs | 5.9437 Melem/s |
| shifting_hot_set | GDSF-f1 | 68.874 µs | 5.8077 Melem/s |
| shifting_hot_set | GDSF-f0 | 69.672 µs | 5.7412 Melem/s |
| shifting_hot_set | GDSF-f1+Shadow | 143.29 µs | 2.7916 Melem/s |
| expensive_llm | LRU | 94.438 µs | 4.2356 Melem/s |
| expensive_llm | GDSF-f1 | 101.22 µs | 3.9517 Melem/s |
| expensive_llm | GDSF-f0 | 90.372 µs | 4.4262 Melem/s |
| expensive_llm | GDSF-f1+Shadow | 214.86 µs | 1.8617 Melem/s |
| expensive_sql | LRU | 93.940 µs | 4.2580 Melem/s |
| expensive_sql | GDSF-f1 | 98.688 µs | 4.0532 Melem/s |
| expensive_sql | GDSF-f0 | 97.230 µs | 4.1139 Melem/s |
| expensive_sql | GDSF-f1+Shadow | 213.30 µs | 1.8753 Melem/s |
| large_cheap | LRU | 89.581 µs | 4.4652 Melem/s |
| large_cheap | GDSF-f1 | 88.380 µs | 4.5259 Melem/s |
| large_cheap | GDSF-f0 | 93.617 µs | 4.2727 Melem/s |
| large_cheap | GDSF-f1+Shadow | 209.24 µs | 1.9117 Melem/s |
| small_expensive | LRU | 93.274 µs | 4.2885 Melem/s |
| small_expensive | GDSF-f1 | 104.24 µs | 3.8374 Melem/s |
| small_expensive | GDSF-f0 | 94.998 µs | 4.2106 Melem/s |
| small_expensive | GDSF-f1+Shadow | 216.58 µs | 1.8469 Melem/s |
| cold_single_access | LRU | 100.64 µs | 3.9745 Melem/s |
| cold_single_access | GDSF-f1 | 105.45 µs | 3.7932 Melem/s |
| cold_single_access | GDSF-f0 | 103.23 µs | 3.8750 Melem/s |
| cold_single_access | GDSF-f1+Shadow | 238.37 µs | 1.6781 Melem/s |
| concurrent_stampede | LRU | 83.986 µs | 47.627 Kelem/s |
| concurrent_stampede | GDSF-f1 | 80.971 µs | 49.400 Kelem/s |
| concurrent_stampede | GDSF-f0 | 79.334 µs | 50.420 Kelem/s |
| concurrent_stampede | GDSF-f1+Shadow | 80.533 µs | 49.669 Kelem/s |

The expensive LLM trace illustrates why monetary cost can improve while hit ratio falls: LRU recorded 93 hits and 1,813,550 micro-USD of estimated recomputation; GDSF-f1 recorded 88 hits and 415,200 micro-USD. The shifting hot-set trace favors LRU in this run (77 misses versus GDSF-f1's 90). These are workload-specific outcomes, not general performance guarantees.

## Realistic-capacity deterministic run (executed 2026-12-17)

Run `cargo bench --bench workloads -- --realistic` to replay the fixed xorshift traces. Every policy receives the same operations and a **1,000-entry, 4 MiB logical capacity**. The LLM case uses 100,000 Zipfian requests over 5,000 ordinary keys plus a unique cold expensive call every 97th operation. The uniform case uses 100,000 requests over 5,000 keys, with 85% of requests in a 500-key hot region that shifts every 5,000 operations. The size/cost case uses 100,000 requests over 10,000 keys: half have 2,048-byte cheap values and half 32-byte expensive values. The phase case has 50,000 shifting requests, 50,000 LLM requests, and 50,000 shifting requests. LLM and shifting keys have distinct prefixes so a key's assigned economic cost does not change across phases.

LRU, LFU, GDSF-f1, and GDSF-f0 use the direct cache. Adaptive uses the full `ServerState`, including the existing Shadow LRU, three additional metadata-only competitors, and attribution accounting. `Shadow LRU B` and `Adaptive B` are separate estimated metadata sizes at the end of a run, outside the logical production budget. Adaptive starts with LRU, evaluates every 2,000 reads, observes a 1,000-read switch cooldown, and requires at least a 3% windowed cost gain. Timings below are **one run** in milliseconds; they are not isolated controller overhead measurements.

| Workload | Policy | Hits/misses | Hit rate | Est. cost µUSD | Evictions | Logical bytes | Shadow LRU B | Adaptive B | Switches | End policy | Elapsed ms |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|
| llm_mixed_100k | LRU | 73683/26317 | 73.68% | 192,145,150 | 25,317 | 199,411 | 0 | 0 | 0 | LRU | 68.50 |
| llm_mixed_100k | LFU | 77817/22183 | 77.82% | 88,841,650 | 21,183 | 199,200 | 0 | 0 | 0 | LFU | 57.48 |
| llm_mixed_100k | GDSF-f1 | 72203/27797 | 72.20% | 78,183,300 | 26,797 | 200,093 | 0 | 0 | 0 | GDSF-f1 | 63.21 |
| llm_mixed_100k | GDSF-f0 | 77825/22175 | 77.83% | 88,841,250 | 21,175 | 199,196 | 0 | 0 | 0 | GDSF-f0 | 59.44 |
| llm_mixed_100k | Adaptive | 72246/27754 | 72.25% | 79,929,400 | 26,754 | 200,091 | 71,580 | 287,051 | 1 | GDSF-f1 | 253.98 |
| shifting_uniform_100k | LRU | 78777/21223 | 78.78% | 2,122,300 | 20,223 | 201,901 | 0 | 0 | 0 | LRU | 51.69 |
| shifting_uniform_100k | LFU | 19112/80888 | 19.11% | 8,088,800 | 79,888 | 200,958 | 0 | 0 | 0 | LFU | 124.47 |
| shifting_uniform_100k | GDSF-f1 | 70782/29218 | 70.78% | 2,921,800 | 28,218 | 201,961 | 0 | 0 | 0 | GDSF-f1 | 65.85 |
| shifting_uniform_100k | GDSF-f0 | 20067/79933 | 20.07% | 7,993,300 | 78,933 | 201,121 | 0 | 0 | 0 | GDSF-f0 | 98.55 |
| shifting_uniform_100k | Adaptive | 78722/21278 | 78.72% | 2,127,800 | 20,278 | 201,901 | 73,901 | 293,679 | 2 | LRU | 277.77 |
| phase_change_150k | LRU | 115350/34650 | 76.90% | 103,810,250 | 33,650 | 201,882 | 0 | 0 | 0 | LRU | 98.91 |
| phase_change_150k | LFU | 30835/119165 | 20.56% | 1,160,168,550 | 118,165 | 200,933 | 0 | 0 | 0 | LFU | 184.89 |
| phase_change_150k | GDSF-f1 | 85078/64922 | 56.72% | 51,715,450 | 63,922 | 200,465 | 0 | 0 | 0 | GDSF-f1 | 142.28 |
| phase_change_150k | GDSF-f0 | 42176/107824 | 28.12% | 599,459,350 | 106,824 | 200,926 | 0 | 0 | 0 | GDSF-f0 | 161.81 |
| phase_change_150k | Adaptive | 114552/35448 | 76.37% | 50,162,650 | 34,448 | 201,882 | 73,882 | 291,827 | 4 | LRU | 882.62 |
| size_cost_100k | LRU | 9979/90021 | 9.98% | 448,965,129 | 89,021 | 1,046,366 | 0 | 0 | 0 | LRU | 332.88 |
| size_cost_100k | LFU | 9955/90045 | 9.96% | 449,065,143 | 89,045 | 1,129,025 | 0 | 0 | 0 | LFU | 245.31 |
| size_cost_100k | GDSF-f1 | 9901/90099 | 9.90% | 404,669,637 | 89,099 | 179,581 | 0 | 0 | 0 | GDSF-f1 | 297.28 |
| size_cost_100k | GDSF-f0 | 9957/90043 | 9.96% | 448,875,160 | 89,043 | 1,116,929 | 0 | 0 | 0 | GDSF-f0 | 210.38 |
| size_cost_100k | Adaptive | 9906/90094 | 9.91% | 405,659,533 | 89,094 | 171,519 | 72,879 | 290,803 | 1 | GDSF-f1 | 1326.33 |

### Phase-change detail (50,000 operations per phase)

Each phase row is a delta from the same uninterrupted 150,000-operation run; memory and policy are the end-of-phase snapshot. `Switches` counts switches in that phase.

| Workload | Policy | Hits/misses | Hit rate | Est. cost µUSD | Evictions | Logical bytes | Shadow LRU B | Adaptive B | Switches | End policy | Elapsed ms |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|
| phase_shift_first | LRU | 39358/10642 | 78.72% | 1,064,200 | 9,642 | 201,868 | 0 | 0 | 0 | LRU | 33.49 |
| phase_llm_middle | LRU | 36624/13376 | 73.25% | 101,682,850 | 13,376 | 199,382 | 0 | 0 | 0 | LRU | 36.25 |
| phase_shift_final | LRU | 39368/10632 | 78.74% | 1,063,200 | 10,632 | 201,882 | 0 | 0 | 0 | LRU | 29.18 |
| phase_shift_first | LFU | 9046/40954 | 18.09% | 4,095,400 | 39,954 | 200,958 | 0 | 0 | 0 | LFU | 63.49 |
| phase_llm_middle | LFU | 11764/38236 | 23.53% | 1,152,075,650 | 38,236 | 200,931 | 0 | 0 | 0 | LFU | 59.43 |
| phase_shift_final | LFU | 10025/39975 | 20.05% | 3,997,500 | 39,975 | 200,933 | 0 | 0 | 0 | LFU | 61.96 |
| phase_shift_first | GDSF-f1 | 35549/14451 | 71.10% | 1,445,100 | 13,451 | 201,949 | 0 | 0 | 0 | GDSF-f1 | 48.75 |
| phase_llm_middle | GDSF-f1 | 36081/13919 | 72.16% | 46,615,150 | 13,919 | 200,008 | 0 | 0 | 0 | GDSF-f1 | 37.28 |
| phase_shift_final | GDSF-f1 | 13448/36552 | 26.90% | 3,655,200 | 36,552 | 200,465 | 0 | 0 | 0 | GDSF-f1 | 56.26 |
| phase_shift_first | GDSF-f0 | 10045/39955 | 20.09% | 3,995,500 | 38,955 | 201,127 | 0 | 0 | 0 | GDSF-f0 | 51.52 |
| phase_llm_middle | GDSF-f0 | 23048/26952 | 46.10% | 591,372,150 | 26,952 | 200,843 | 0 | 0 | 0 | GDSF-f0 | 38.64 |
| phase_shift_final | GDSF-f0 | 9083/40917 | 18.17% | 4,091,700 | 40,917 | 200,926 | 0 | 0 | 0 | GDSF-f0 | 71.66 |
| phase_shift_first | Adaptive | 39303/10697 | 78.61% | 1,069,700 | 9,697 | 201,868 | 73,868 | 293,461 | 2 | LRU | 305.32 |
| phase_llm_middle | Adaptive | 37000/13000 | 74.00% | 47,917,850 | 13,000 | 199,978 | 71,546 | 288,937 | 1 | GDSF-f1 | 261.06 |
| phase_shift_final | Adaptive | 38249/11751 | 76.50% | 1,175,100 | 11,751 | 201,882 | 73,882 | 291,827 | 1 | LRU | 316.23 |

The adaptive controller switched to GDSF-f1 in the mixed-cost middle phase and back to LRU in the final shifting phase. Its total phase-change estimated cost (50,162,650 µUSD) was lower than static GDSF-f1 (51,715,450 µUSD) and LRU (103,810,250 µUSD), but it did **not** match an oracle's best policy in every phase. In the final shifting phase it incurred 1,175,100 µUSD versus static LRU's 1,063,200 µUSD (10.5% more). On the standalone LLM run it incurred 79,929,400 µUSD versus static GDSF-f1's 78,183,300 µUSD (2.2% more). On the standalone shifting run it incurred 2,127,800 µUSD versus LRU's 2,122,300 µUSD (0.26% more). The standalone size/cost run likewise favored GDSF-f1 (404,669,637 µUSD) over Adaptive (405,659,533 µUSD).

The adaptive path also costs CPU and metadata. The single-run table above recorded 253.98 ms versus 63.21 ms for direct GDSF-f1 on LLM; 277.77 ms versus 51.69 ms for direct LRU on shifting; and 882.62 ms versus 98.91 ms for direct LRU on phase change. The last figure was high relative to the five-run check below. The timings include Shadow LRU and all `ServerState` accounting, as well as the three candidate indexes and controller. Adaptive held roughly 69.9–72.2 KiB of standard Shadow LRU metadata plus 280.3–286.8 KiB of **separate, additive** candidate metadata in these end snapshots. Combined, those estimates were 8.55–8.76% of a 4 MiB logical budget, outside production's capacity accounting. They are not allocator RSS. No network or external recomputation was measured.

### Five-run release timing check

Executed `cargo bench --bench workloads -- --realistic` five consecutive times and selected the LLM, shifting, and phase-change rows for LRU, GDSF-f1, and Adaptive. Each invocation replays all realistic variants; trace generation occurs before each row's elapsed timer starts. These are **single-trace wall times**, not Criterion estimates. Economics and switch counts were identical across the five runs. Median, minimum, and maximum use the five measured `elapsed_ns` values; µs/op divides each statistic by 100,000 or 150,000 operations. The host and toolchain are listed at the top of this document.

| Trace | Policy | Median ms | Min ms | Max ms | µs/op median [min, max] |
|---|---|---:|---:|---:|---:|
| LLM 100k | LRU | 60.656 | 57.930 | 85.396 | 0.607 [0.579, 0.854] |
| LLM 100k | GDSF-f1 | 64.095 | 57.280 | 66.725 | 0.641 [0.573, 0.667] |
| LLM 100k | Adaptive | 247.284 | 230.934 | 417.386 | 2.473 [2.309, 4.174] |
| Shifting 100k | LRU | 55.221 | 50.604 | 113.758 | 0.552 [0.506, 1.138] |
| Shifting 100k | GDSF-f1 | 63.624 | 63.022 | 98.345 | 0.636 [0.630, 0.983] |
| Shifting 100k | Adaptive | 367.212 | 200.100 | 392.807 | 3.672 [2.001, 3.928] |
| Phase change 150k | LRU | 140.213 | 84.675 | 194.393 | 0.935 [0.565, 1.296] |
| Phase change 150k | GDSF-f1 | 122.369 | 113.894 | 199.766 | 0.816 [0.759, 1.332] |
| Phase change 150k | Adaptive | 323.896 | 309.239 | 642.510 | 2.159 [2.062, 4.283] |

The earlier 882.62 ms phase-change Adaptive run was above all five repeats. In this sample, its **median per-op time was lower** than both 100k Adaptive medians. The three 50k phases within the five repeats had Adaptive median times of 112.604, 111.367, and 103.888 ms, respectively (2.252, 2.227, and 2.078 µs/op). The controller made four switches in each phase-change run: two in the first phase, one in the LLM phase, and one in the final shift. The phase timings do not show a sustained slowdown around those switches. This evidence points to run-to-run timing variation as the explanation for the earlier 5.88 µs/op figure; it does not isolate the CPU cost of re-indexing, tree operations, or other contributors. Adaptive remains slower than direct LRU and GDSF-f1 in the five-run sample.

### Realistic-capacity Criterion timings

Executed with `cargo bench --bench eviction -- 'realistic/' --noplot` on the same host. Criterion 0.5.1 used 10 samples, 20 ms warm-up, and 100 ms requested measurement per case. Because each full-trace iteration is longer than the requested measurement period, Criterion collected 10 whole iterations per case and warned that the target time was short. These are the middle estimates from that run, including trace replay but excluding trace generation. They differ from the single-run timings above, illustrating CPU/load sensitivity.

| Workload | Policy | Time per full trace | Throughput |
|---|---|---:|---:|
| llm_mixed_100k | LRU | 79.362 ms | 1.2600 Melem/s |
| llm_mixed_100k | LFU | 160.54 ms | 622.89 Kelem/s |
| llm_mixed_100k | GDSF-f1 | 170.33 ms | 587.09 Kelem/s |
| llm_mixed_100k | GDSF-f0 | 142.29 ms | 702.81 Kelem/s |
| llm_mixed_100k | Adaptive | 631.11 ms | 158.45 Kelem/s |
| shifting_uniform_100k | LRU | 67.907 ms | 1.4726 Melem/s |
| shifting_uniform_100k | LFU | 119.72 ms | 835.27 Kelem/s |
| shifting_uniform_100k | GDSF-f1 | 81.452 ms | 1.2277 Melem/s |
| shifting_uniform_100k | GDSF-f0 | 174.66 ms | 572.54 Kelem/s |
| shifting_uniform_100k | Adaptive | 473.01 ms | 211.41 Kelem/s |
| phase_change_150k | LRU | 176.94 ms | 847.74 Kelem/s |
| phase_change_150k | LFU | 183.71 ms | 816.51 Kelem/s |
| phase_change_150k | GDSF-f1 | 132.01 ms | 1.1363 Melem/s |
| phase_change_150k | GDSF-f0 | 241.78 ms | 620.40 Kelem/s |
| phase_change_150k | Adaptive | 458.79 ms | 326.95 Kelem/s |
| size_cost_100k | LRU | 266.75 ms | 374.88 Kelem/s |
| size_cost_100k | LFU | 193.20 ms | 517.60 Kelem/s |
| size_cost_100k | GDSF-f1 | 276.22 ms | 362.02 Kelem/s |
| size_cost_100k | GDSF-f0 | 234.24 ms | 426.91 Kelem/s |
| size_cost_100k | Adaptive | 967.33 ms | 103.38 Kelem/s |
