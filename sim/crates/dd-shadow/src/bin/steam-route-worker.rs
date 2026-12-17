//! Run Steam decision import and route search outside the game process.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(windows)]
#[path = "steam_route_worker/mapped_reply.rs"]
mod mapped_reply;

use dd_shadow::{
    route_search::{SearchProgress, Session, Settings},
    steam_battle::{Importer, SAVE_BEHIND_FARM_TRANSFORMATION, SAVE_IN_PROGRESS},
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, Write},
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    pid: u32,
    sequence: u32,
    snapshot: PathBuf,
    profile: PathBuf,
    settings: Settings,
    previous_published: Option<String>,
    #[serde(default)]
    expected_checkpoints: Vec<String>,
    #[serde(default)]
    shared_route_prefixes: bool,
    #[serde(default)]
    verify_only: bool,
    #[serde(default)]
    playback_interval: Option<serde_json::Value>,
    #[serde(default)]
    playback_route_rank: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prewarm {
    prewarm_profile: PathBuf,
}

// The first published route is the reference. Equality includes all RNG and
// playback checkpoint fields, even when two visible actions look identical.
fn compact_routes(plan: &mut serde_json::Value) {
    let Some((first, rest)) = plan["routes"].as_array_mut().and_then(|r| r.split_first_mut()) else { return };
    for route in rest {
        for field in ["steps", "decision_steps"] {
            let Some(reference) = first[field].as_array() else { continue };
            let Some(items) = route[field].as_array_mut() else { continue };
            let prefix = reference.iter().zip(items.iter()).take_while(|(a, b)| a == b).count();
            if prefix > 0 {
                items.drain(..prefix);
                route["shared_prefix"][field] = json!(prefix);
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().ok_or("usage: steam-route-worker GAME_DIR")?);
    if args.next().is_some() {
        return Err("usage: steam-route-worker GAME_DIR".into());
    }
    let model = format!("{:x}", Sha256::digest(fs::read(std::env::current_exe()?)?));
    let mut importer = Importer::for_live_prediction(root);
    let mut routes = Session::default();
    #[cfg(feature = "long-combat-benchmark")]
    if let Ok(raw) = std::env::var("DD_ROUTE_BENCHMARK_SEED") {
        let seed = u64::from_str_radix(raw.trim_start_matches("0x"), 16)?;
        if seed == 0 {
            return Err("pruning seed must be nonzero".into());
        }
        routes = Session::for_benchmark(seed);
    }
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut input = io::stdin().lock().lines();
    #[cfg(windows)]
    let mut mapped = std::env::var_os("DD_ROUTE_REPLY_MAP")
        .map(|name| mapped_reply::Mapping::open(&name)).transpose()?;
    while let Some(line) = input.next() {
        let request = line?;
        let mut send = |reply: &serde_json::Value| -> io::Result<()> {
            #[cfg(windows)]
            if let Some(mapping) = &mut mapped
                && reply.get("plan").is_some()
            {
                return mapping.send(reply, &mut stdout, &mut input);
            }
            writeln!(stdout, "{reply}")?;
            stdout.flush()
        };
        if let Ok(hint) = serde_json::from_str::<Prewarm>(&request) {
            // One-way hint. The authoritative request always rechecks the current profile.
            let _ = importer.prewarm(&hint.prewarm_profile);
            continue;
        }
        let result = (|| -> Result<_, String> {
            let decision: Decision =
                serde_json::from_str(&request).map_err(|error| error.to_string())?;
            let cancel = decision.snapshot.join("cancel-route");
            let read = |file: &str| {
                fs::read(decision.snapshot.join(file)).map_err(|error| error.to_string())
            };
            let capture = match importer.load(
                decision.pid,
                decision.sequence,
                &decision.profile,
                &read("decision.i2")?,
                &read("decision.h2")?,
                &read("decision.json")?,
            ) {
                Ok(capture) => capture,
                Err(reason) if decision.verify_only && reason == SAVE_IN_PROGRESS => {
                    return Ok(json!({"status":"snapshot_retry", "sequence":decision.sequence}));
                }
                Err(reason) if decision.verify_only && reason == SAVE_BEHIND_FARM_TRANSFORMATION => {
                    return Ok(json!({"status":"snapshot_retry", "sequence":decision.sequence, "reason":reason}));
                }
                Err(reason) => return Err(reason),
            };
            let checkpoint_miss = |reason: String| json!({
                "status": "snapshot_checkpoint_miss",
                "sequence": decision.sequence,
                "reason": reason,
                "actual": Session::playback_checkpoint(&capture),
            });
            // Frozen manual routes also restrict continuation to the selected
            // published line. Normal checkpoint matching still applies.
            if !cancel.exists()
                && let Some((source, rank)) = decision.previous_published.as_deref().zip(decision.playback_route_rank)
            {
                routes.select_playback_route(source, rank);
            }
            let interval = decision.playback_interval.as_ref();
            let mut proof = None;
            if decision.verify_only && !cancel.exists()
                && let Some(skill_interval) = interval.filter(|row| row["steps"][0]["kind"] == "skill")
            {
                // The checkpoint can agree while the route's predicted
                // settlement differs from replaying the dispatch from live input.
                match Session::replay_playback_interval(&capture, skill_interval, &decision.settings) {
                    Ok(replayed) => proof = Some(replayed),
                    Err(reason) => return Ok(checkpoint_miss(reason)),
                }
            }
            if !cancel.exists() && !decision.expected_checkpoints.is_empty()
                && let Some(checkpoint) = match &proof {
                    Some(replayed) => routes.advance_replayed_playback(&capture, replayed, &decision.expected_checkpoints,
                        &decision.settings, &model, decision.previous_published.as_deref())?,
                    None => routes.advance_playback_checkpoint(&capture, &decision.expected_checkpoints,
                        &decision.settings, &model, decision.previous_published.as_deref())?,
                }
            {
                return Ok(json!({"status":"snapshot_checkpoint", "sequence":decision.sequence,
                    "checkpoint":checkpoint}));
            }
            if decision.verify_only {
                if !cancel.exists() && let Some(interval) = interval {
                    let confirmation = match proof {
                        Some(verified) => Ok(verified),
                        None => Session::replay_playback_interval(&capture, interval, &decision.settings),
                    };
                    return Ok(match confirmation {
                        Ok(checkpoint) => json!({"status":"snapshot_checkpoint",
                            "sequence":decision.sequence, "checkpoint":checkpoint}),
                        Err(reason) => checkpoint_miss(reason),
                    });
                }
                return Ok(checkpoint_miss("当前行动点与所选路线的核对点不同".into()));
            }
            #[cfg(feature = "long-combat-benchmark")]
            let solve_started = std::time::Instant::now();
            let (identity, mut plan) = routes.solve_with_progress(
                &capture,
                decision.settings,
                &model,
                decision.previous_published.as_deref(),
                None,
                None,
                None,
                || cancel.exists(),
                |event| {
                    let progress = match event {
                        SearchProgress::LootSearch =>
                            json!({"status":"snapshot_loot_search", "sequence":decision.sequence}),
                        SearchProgress::LootResults =>
                            json!({"status":"snapshot_loot_results", "sequence":decision.sequence}),
                        SearchProgress::ImprovedRoute(plan) =>
                            json!({"status":"snapshot_improved_route", "sequence":decision.sequence, "plan":plan}),
                    };
                    send(&progress)
                        .map_err(|error| error.to_string())
                },
            )?;
            #[cfg(feature = "long-combat-benchmark")]
            eprintln!("SOLVE_MS {}", solve_started.elapsed().as_secs_f64() * 1000.0);
            plan["applied_mods"] = json!(importer.applied_mods());
            if decision.shared_route_prefixes { compact_routes(&mut plan); }
            let mut reply = json!({"status":"snapshot_route","sequence":decision.sequence,"identity":identity});
            reply["plan"] = plan;
            Ok(reply)
        })();
        let response =
            result.unwrap_or_else(|reason| json!({"status":"unavailable","reason":reason}));
        send(&response)?;
    }
    Ok(())
}
