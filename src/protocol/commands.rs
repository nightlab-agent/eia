use super::Frame;
use crate::economics::{
    CostInput,
    stats::{self, Snapshot},
};
use crate::engine::EvictionPolicy;
use crate::lease::LeaseStatus;
use crate::state::{AcquireResult, ServerState};
use bytes::Bytes;
use std::time::{Duration, Instant};

fn args(frame: Frame) -> Result<Vec<Bytes>, String> {
    match frame {
        Frame::Array(values) if !values.is_empty() => values
            .into_iter()
            .map(|v| match v {
                Frame::Bulk(Some(b)) | Frame::Simple(b) => Ok(b),
                _ => Err("ERR command arguments must be strings".into()),
            })
            .collect(),
        _ => Err("ERR expected nonempty command array".into()),
    }
}
fn text_arg(b: &Bytes) -> Result<&str, String> {
    std::str::from_utf8(b).map_err(|_| "ERR argument must be UTF-8".into())
}
fn u64_arg(b: &Bytes) -> Result<u64, String> {
    text_arg(b)?
        .parse()
        .map_err(|_| "ERR invalid unsigned integer".into())
}
fn i64_arg(b: &Bytes) -> Result<i64, String> {
    text_arg(b)?
        .parse()
        .map_err(|_| "ERR invalid integer".into())
}
fn arity(args: &[Bytes], min: usize, max: usize) -> Result<(), String> {
    if args.len() < min || args.len() > max {
        Err("ERR wrong number of arguments".into())
    } else {
        Ok(())
    }
}
fn ok() -> Frame {
    Frame::simple("OK")
}
fn write_options(args: &[Bytes], start: usize) -> Result<(Option<Duration>, CostInput), String> {
    let mut ttl = None;
    let mut cost = CostInput::default();
    let mut seen_cost = false;
    let mut seen_class = false;
    let mut i = start;
    while i < args.len() {
        if i + 1 >= args.len() {
            return Err("ERR option requires a value".into());
        }
        let flag = text_arg(&args[i])?.to_ascii_uppercase();
        let value = &args[i + 1];
        match flag.as_str() {
            "EX" | "PX" => {
                if ttl.is_some() {
                    return Err("ERR duplicate TTL".into());
                }
                let n = i64_arg(value)?;
                if n <= 0 {
                    return Err("ERR TTL must be positive".into());
                }
                ttl = Some(if flag == "EX" {
                    Duration::from_secs(n as u64)
                } else {
                    Duration::from_millis(n as u64)
                });
            }
            "CLASS" => {
                if seen_class {
                    return Err("ERR duplicate CLASS".into());
                }
                cost.class = Some(text_arg(value)?.to_owned());
                seen_class = true;
            }
            "COST_MICROUSD" | "COST_MS" => {
                if seen_cost {
                    return Err("ERR duplicate cost option".into());
                }
                let n = u64_arg(value)?;
                if flag == "COST_MICROUSD" {
                    cost.explicit_micro_usd = Some(n);
                } else {
                    cost.cost_ms = Some(n);
                }
                seen_cost = true;
            }
            _ => return Err("ERR unknown write option".into()),
        }
        i += 2;
    }
    Ok((ttl, cost))
}

/// Result of a command. A report still has to be formatted.
#[derive(Debug, Clone)]
pub enum Reply {
    Frame(Frame),
    Report(Snapshot),
}

impl Reply {
    /// Format the reply. The state lock is not needed here.
    pub fn into_frame(self) -> Frame {
        match self {
            Self::Frame(frame) => frame,
            Self::Report(snapshot) => Frame::bulk(snapshot.into_json().to_string()),
        }
    }
}

/// Run one command and return its finished frame.
pub fn dispatch<P: EvictionPolicy>(
    state: &mut ServerState<P>,
    request: Frame,
    policy: &str,
) -> Frame {
    run(state, request, policy).into_frame()
}

/// Run one command. Call [`Reply::into_frame`] after releasing the state lock.
pub fn run<P: EvictionPolicy>(state: &mut ServerState<P>, request: Frame, policy: &str) -> Reply {
    let result = args(request).and_then(|args| {
        if args[0].eq_ignore_ascii_case(b"COST.STATS") {
            cost_stats(state, &args, policy)
        } else {
            execute(state, &args, policy).map(Reply::Frame)
        }
    });
    result.unwrap_or_else(|message| Reply::Frame(Frame::err(message)))
}

fn execute<P: EvictionPolicy>(
    state: &mut ServerState<P>,
    a: &[Bytes],
    policy: &str,
) -> Result<Frame, String> {
    let command = text_arg(&a[0])?.to_ascii_uppercase();
    let now = Instant::now();
    match command.as_str() {
        "PING" => {
            arity(a, 1, 2)?;
            Ok(if a.len() == 1 {
                Frame::simple("PONG")
            } else {
                Frame::bulk(a[1].clone())
            })
        }
        "GET" => {
            arity(a, 2, 2)?;
            Ok(Frame::Bulk(
                state.get(&a[1], now).map_err(|e| format!("ERR {e}"))?,
            ))
        }
        "SET" => {
            if a.len() < 3 {
                return Err("ERR wrong number of arguments".into());
            }
            let (ttl, cost) = write_options(a, 3)?;
            state
                .set(a[1].clone(), a[2].clone(), cost, ttl, now)
                .map_err(|e| format!("ERR {e}"))?;
            Ok(ok())
        }
        "DEL" => {
            if a.len() < 2 {
                return Err("ERR wrong number of arguments".into());
            }
            let mut count = 0i128;
            for key in &a[1..] {
                if state.delete(key, now) {
                    count += 1;
                }
            }
            Ok(Frame::Integer(count))
        }
        "EXISTS" => {
            if a.len() < 2 {
                return Err("ERR wrong number of arguments".into());
            }
            let mut count = 0i128;
            for key in &a[1..] {
                if state.exists(key, now) {
                    count += 1;
                }
            }
            Ok(Frame::Integer(count))
        }
        "EXPIRE" => {
            arity(a, 3, 3)?;
            let sec = i64_arg(&a[2])?;
            Ok(Frame::Integer(
                state
                    .expire(&a[1], sec, now)
                    .map_err(|e| format!("ERR {e}"))? as i128,
            ))
        }
        "TTL" => {
            arity(a, 2, 2)?;
            let sec = match state.ttl(&a[1], now) {
                None => -2,
                Some(None) => -1,
                Some(Some(duration)) => duration.as_secs() as i128,
            };
            Ok(Frame::Integer(sec))
        }
        "FLUSHDB" => {
            arity(a, 1, 1)?;
            state.flush_db();
            Ok(ok())
        }
        "INFO" => {
            arity(a, 1, 1)?;
            state.sweep_expired(now);
            let stats = state.stats();
            let active = state.policy_name(policy);
            let adaptive_info = state.adaptive().map(|controller| format!(
                "adaptive_switches_total:{}\r\nadaptive_last_switch_reason:{}\r\nadaptive_lru_window_cost_micro_usd:{}\r\nadaptive_lfu_window_cost_micro_usd:{}\r\nadaptive_gdsf_f1_window_cost_micro_usd:{}\r\nadaptive_metadata_bytes:{}\r\n",
                controller.switches(), controller.last_reason(), controller.window_costs()[0], controller.window_costs()[1], controller.window_costs()[2], controller.metadata_bytes())).unwrap_or_default();
            Ok(Frame::bulk(format!(
                "# Server\r\nname:EIA\r\npolicy:{active}\r\n{adaptive_info}# Memory\r\nentries:{}\r\nused_memory:{}\r\nshadow_metadata_bytes:{}\r\n",
                state.cache().entry_count(),
                stats.production_bytes,
                stats.shadow_metadata_bytes
            )))
        }
        "COST.CLASS.SET" => {
            arity(a, 3, 3)?;
            state
                .set_class(text_arg(&a[1])?, u64_arg(&a[2])?)
                .map_err(|e| format!("ERR {e}"))?;
            Ok(ok())
        }
        "COST.CLASS.GET" => {
            arity(a, 2, 2)?;
            let name = text_arg(&a[1])?;
            Ok(match state.classes().get(name) {
                Ok(class) => Frame::bulk(stats::class_json(class).to_string()),
                Err(_) => Frame::Bulk(None),
            })
        }
        "COST.CLASS.LIST" => {
            arity(a, 1, 1)?;
            Ok(Frame::bulk(stats::class_list_json(state).to_string()))
        }
        "CACHE.LEASE.ACQUIRE" => {
            arity(a, 2, 3)?;
            let timeout = if a.len() == 3 {
                Some(u64_arg(&a[2])?)
            } else {
                None
            };
            let reply = state
                .acquire(a[1].clone(), timeout, now)
                .map_err(|e| format!("ERR {e}"))?;
            Ok(match reply {
                AcquireResult::Hit(value) => {
                    Frame::Array(vec![Frame::bulk("HIT"), Frame::bulk(value)])
                }
                AcquireResult::Lease { token, expires_ms } => Frame::Array(vec![
                    Frame::bulk("LEASE"),
                    Frame::Integer(token as i128),
                    Frame::Integer(expires_ms as i128),
                ]),
                AcquireResult::Wait { retry_ms } => {
                    Frame::Array(vec![Frame::bulk("WAIT"), Frame::Integer(retry_ms as i128)])
                }
            })
        }
        "CACHE.LEASE.COMMIT" => {
            if a.len() < 4 {
                return Err("ERR wrong number of arguments".into());
            }
            let token = u64_arg(&a[2])?;
            let (ttl, cost) = write_options(a, 4)?;
            state
                .commit(a[1].clone(), token, a[3].clone(), cost, ttl, now)
                .map_err(|e| format!("ERR {e}"))?;
            Ok(ok())
        }
        "CACHE.LEASE.RELEASE" => {
            arity(a, 3, 3)?;
            state
                .release(&a[1], u64_arg(&a[2])?, now)
                .map_err(|e| format!("ERR {e}"))?;
            Ok(ok())
        }
        "CACHE.LEASE.STATUS" => {
            arity(a, 2, 2)?;
            Ok(match state.status(&a[1], now) {
                LeaseStatus::None => Frame::Array(vec![Frame::bulk("NONE")]),
                LeaseStatus::Active {
                    expires_ms,
                    coalesced_waits,
                } => Frame::Array(vec![
                    Frame::bulk("ACTIVE"),
                    Frame::Integer(expires_ms as i128),
                    Frame::Integer(coalesced_waits as i128),
                ]),
            })
        }
        _ => Err("ERR unknown command".into()),
    }
}

fn cost_stats<P: EvictionPolicy>(
    state: &mut ServerState<P>,
    a: &[Bytes],
    policy: &str,
) -> Result<Reply, String> {
    state.sweep_expired(Instant::now());
    match a.len() {
        1 => Ok(Reply::Frame(Frame::bulk(
            stats::state_json(state, policy).to_string(),
        ))),
        2 if a[1].eq_ignore_ascii_case(b"RESET") => {
            stats::reset(state);
            Ok(Reply::Frame(ok()))
        }
        2 if a[1].eq_ignore_ascii_case(b"CLASSES") => {
            Ok(Reply::Report(stats::classes_snapshot(state)))
        }
        2 | 3 if a[1].eq_ignore_ascii_case(b"TOPKEYS") => {
            let limit = if a.len() == 3 {
                usize::try_from(u64_arg(&a[2])?).map_err(|_| "ERR invalid limit".to_string())?
            } else {
                10
            };
            Ok(Reply::Report(stats::topkeys_snapshot(state, limit)))
        }
        _ => Err("ERR invalid COST.STATS subcommand".into()),
    }
}
