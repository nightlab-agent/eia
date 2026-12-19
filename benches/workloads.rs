mod support;
use support::{
    REAL_WORKLOADS, RealVariant, Variant, WORKLOADS, realistic_trace, run_realistic, run_stampede,
    run_trace, trace,
};

const SHADOW_COLUMNS: &str =
    "shadow_lru_hits,shadow_lru_misses,shadow_lru_cost_micro_usd,eviction_savings_micro_usd";

fn main() {
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--bench")
        .collect();
    let mode = match args.as_slice() {
        [] => "default",
        [flag] if flag == "--large" => "large",
        [flag] if flag == "--realistic" => "realistic",
        _ => {
            eprintln!("usage: workloads [--large|--realistic]");
            std::process::exit(2);
        }
    };
    if mode == "realistic" {
        println!(
            "workload,variant,ops,hits,misses,hit_rate_pct,estimated_cost_micro_usd,evictions,memory_bytes,shadow_metadata_bytes,adaptive_metadata_bytes,switches,active_policy,elapsed_ns,{SHADOW_COLUMNS}"
        );
        for workload in REAL_WORKLOADS {
            let operations = realistic_trace(workload);
            for variant in RealVariant::ALL {
                let row = run_realistic(&operations, variant);
                println!("{}", row.csv(workload, variant));
                for phase in row.phase_csv(variant) {
                    println!("{phase}");
                }
            }
        }
        return;
    }
    println!(
        "workload,variant,ops,hits,misses,hit_ratio,estimated_cost_micro_usd,evictions,memory_bytes,shadow_metadata_bytes,stampede_avoided_micro_usd,elapsed_ns,throughput_ops_s,latency_us_per_op,{SHADOW_COLUMNS}"
    );
    if mode == "large" {
        for workload in ["expensive_llm", "shifting_hot_set"] {
            let operations = trace(workload, 20_000);
            for variant in Variant::ALL {
                println!("{}", run_trace(&operations, variant).csv(workload, variant));
            }
        }
    } else {
        for workload in WORKLOADS {
            let operations = if workload == "concurrent_stampede" {
                Vec::new()
            } else {
                trace(workload, 400)
            };
            for variant in Variant::ALL {
                let row = if workload == "concurrent_stampede" {
                    run_stampede(20, 8, variant)
                } else {
                    run_trace(&operations, variant)
                };
                println!("{}", row.csv(workload, variant));
            }
        }
    }
}
