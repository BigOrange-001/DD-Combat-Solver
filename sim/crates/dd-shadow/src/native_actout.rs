//! Optional atomic Hero repeat-action word. No value is inferred from a
//! selected action or a native afterstate. Absent old sidecars stay absent.
use crate::native_runtime::RuntimeInput;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub struct Identity<'a> {
    pub parent_pid: u32,
    pub process_birth: &'a str,
    pub sequence: u32,
    pub runtime_sha256: &'a str,
    pub history_sha256: &'a str,
    pub battle_sha256: &'a str,
    pub observation_rng: u32,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    schema: u32,
    scope: String,
    parent_pid: u32,
    process_birth: String,
    probe_sequence: u32,
    root: String,
    phase: u32,
    round: u32,
    cursor: u32,
    battle_seed: u32,
    field_offset: u32,
    previous_hero_actout: u32,
    checked_previous_hero_actout: u32,
    raw_le_hex: String,
    captured: bool,
    observer_invariants_unchanged: bool,
    parent_runtime_unchanged: bool,
    error: u32,
    exception: u32,
    query_rng_before: u32,
    query_rng_after: u32,
    query_random_messages: u32,
    original_functions_called: bool,
    runtime_sha256: String,
    history_sha256: String,
    dson_before_sha256: String,
    hashes_known: bool,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub parent_pid: u32,
    pub process_birth: String,
    pub probe_sequence: u32,
    pub root: u64,
    pub previous_hero_actout: u32,
    pub observation_rng: u32,
    pub source_sha256: String,
}
impl Input {
    pub fn parse(bytes: &[u8], runtime: &RuntimeInput, id: Identity<'_>) -> Result<Self, String> {
        let raw: Raw = serde_json::from_slice(bytes)
            .map_err(|e| format!("无法预测: previous Hero actout schema: {e}"))?;
        let root = raw
            .root
            .strip_prefix("0x")
            .and_then(|s| u64::from_str_radix(s, 16).ok())
            .ok_or("无法预测: previous Hero actout Root address")?;
        let raw_le = raw
            .previous_hero_actout
            .to_le_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if raw.schema != 1
            || raw.scope.is_empty()
            || raw.field_offset != 0x430
            || !raw.captured
            || !raw.observer_invariants_unchanged
            || !raw.parent_runtime_unchanged
            || !raw.hashes_known
            || raw.error != 0
            || raw.exception != 0
            || raw.original_functions_called
            || raw.query_random_messages != 0
            || raw.query_rng_before != raw.query_rng_after
            || raw.query_rng_after != id.observation_rng
            || raw.checked_previous_hero_actout != raw.previous_hero_actout
            || raw.raw_le_hex != raw_le
            || id.parent_pid == 0
            || id.sequence == 0
            || raw.parent_pid != id.parent_pid
            || id.process_birth.len() != 16
            || !id.process_birth.bytes().all(|b| b.is_ascii_hexdigit())
            || u64::from_str_radix(id.process_birth, 16)
                .ok()
                .is_none_or(|n| n == 0)
            || !digest(id.runtime_sha256)
            || !digest(id.history_sha256)
            || !digest(id.battle_sha256)
            || raw.process_birth != id.process_birth
            || raw.probe_sequence != id.sequence
            || runtime.version != 2
            || root == 0
            || root != runtime.root
            || raw.phase != 29
            || raw.phase != runtime.phase
            || raw.round != runtime.round
            || raw.cursor != runtime.cursor
            || raw.battle_seed != runtime.battle_seed
            || raw.runtime_sha256 != id.runtime_sha256
            || raw.history_sha256 != id.history_sha256
            || raw.dson_before_sha256 != id.battle_sha256
        {
            return Err(
                "无法预测: previous Hero actout identity/hash/atomic boundary differs".into(),
            );
        }
        Ok(Self {
            parent_pid: raw.parent_pid,
            process_birth: raw.process_birth,
            probe_sequence: raw.probe_sequence,
            root,
            previous_hero_actout: raw.previous_hero_actout,
            observation_rng: id.observation_rng,
            source_sha256: format!("{:x}", Sha256::digest(bytes)),
        })
    }
}

/// Emitted only for captures with the optional atomic input. It contains no
/// original endpoint; differential evidence is loaded by a separate process.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Prediction {
    pub schema: u32,
    pub input: Input,
    pub phase_after: u32,
    pub previous_hero_actout: Option<u32>,
}
impl Prediction {
    pub fn from_state(input: &Input, state: &crate::battle_state::BattleState) -> Self {
        Self {
            schema: 1,
            input: input.clone(),
            phase_after: state.context.phase,
            previous_hero_actout: state.input_context.last_combat_actout,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    schema: u32,
    parent_pid: u32,
    process_birth: String,
    probe_sequence: u32,
    root: String,
    phase: u32,
    round: u32,
    cursor: u32,
    battle_seed: u32,
    field_offset: u32,
    previous_hero_actout: u32,
    checked_previous_hero_actout: u32,
    raw_le_hex: String,
    captured: bool,
    observer_invariants_unchanged: bool,
    error: u32,
    exception: u32,
    query_rng_before: u32,
    query_rng_after: u32,
    original_functions_called: bool,
    dson_after_sha256: String,
}
/// Judge only. Not called by Capture or by the battle kernel.
pub fn compare_endpoint(
    prediction: &Prediction,
    real: &serde_json::Value,
    after: &[u8],
    messages: u64,
) -> Result<serde_json::Value, String> {
    use serde_json::json;
    let e: Endpoint = serde_json::from_value(real["hero_actout"].clone())
        .map_err(|e| format!("无法预测: missing/invalid original Hero actout endpoint: {e}"))?;
    let root = e
        .root
        .strip_prefix("0x")
        .and_then(|s| u64::from_str_radix(s, 16).ok());
    let raw_le = e
        .previous_hero_actout
        .to_le_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let id = &prediction.input;
    let word = |v: &serde_json::Value| v.as_u64();
    let begin = word(&real["observation_interval"]["rng_begin_exclusive"]);
    let end = word(&real["observation_interval"]["rng_end_inclusive"]);
    if prediction.schema != 1
        || e.schema != 1
        || e.parent_pid != id.parent_pid
        || e.process_birth != id.process_birth
        || e.probe_sequence != id.probe_sequence
        || root != Some(id.root)
        || id.root == 0
        || id.parent_pid == 0
        || id.probe_sequence == 0
        || e.field_offset != 0x430
        || !e.captured
        || !e.observer_invariants_unchanged
        || e.error != 0
        || e.exception != 0
        || e.original_functions_called
        || e.checked_previous_hero_actout != e.previous_hero_actout
        || e.raw_le_hex != raw_le
        || e.query_rng_before != e.query_rng_after
        || end != Some(u64::from(e.query_rng_after))
        || begin != Some(u64::from(id.observation_rng))
        || end.and_then(|n| n.checked_sub(u64::from(id.observation_rng))) != Some(messages)
        || e.dson_after_sha256 != format!("{:x}", Sha256::digest(after))
        || word(&real["pid"]) != Some(u64::from(id.parent_pid))
        || word(&real["probe_sequence"]) != Some(u64::from(id.probe_sequence))
        || real["state"]["ok"].as_bool() != Some(true)
        || word(&real["state"]["exception"]) != Some(0)
        || !matches!(e.phase, 0 | 29)
        || e.phase != prediction.phase_after
        || word(&real["state"]["phase"]) != Some(u64::from(e.phase))
        || word(&real["state"]["round"]) != Some(u64::from(e.round))
        || word(&real["state"]["turn"]) != Some(u64::from(e.cursor))
        || word(&real["state"]["battle_seed"]) != Some(u64::from(e.battle_seed))
        || real["endpoint_kind"].as_str()
            != Some(if e.phase == 0 {
                "battle-ended-candidate"
            } else {
                "hero-decision-candidate"
            })
    {
        return Err(
            "无法预测: original Hero actout endpoint identity/hash/atomic boundary differs".into(),
        );
    }
    let value = prediction
        .previous_hero_actout
        .ok_or("无法预测: shadow Hero actout afterword is unknown")?;
    let equal = value == e.previous_hero_actout;
    Ok(
        json!({"equal":equal,"fields_compared":1,"first_difference":if equal{serde_json::Value::Null}else{
        json!({"field":"Raid+0x430 previous Hero actout","expected":e.previous_hero_actout,"actual":value})}}),
    )
}
