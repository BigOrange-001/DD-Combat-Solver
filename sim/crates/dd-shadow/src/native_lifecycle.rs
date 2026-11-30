//! Optional D1 parent reads. Missing legacy input stays absent. The recorded
//! clock is the decision's time, not an inferred future event timestamp.
use crate::{
    battle_state::{ActorKey, Side},
    native_actout,
    native_runtime::RuntimeInput,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
pub const BYTES: usize = 1520;
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    schema: u32,
    scope: String,
    parent_pid: u32,
    process_birth: String,
    probe_sequence: u32,
    captured: bool,
    observer_invariants_unchanged: bool,
    parent_runtime_unchanged: bool,
    error: u32,
    exception: u32,
    query_rng_before: u32,
    query_rng_after: u32,
    original_functions_called: bool,
    payload_bytes: usize,
    payload_sha256: String,
    runtime_sha256: String,
    dson_before_sha256: String,
    hashes_known: bool,
    payload_hex: String,
    checked_hex: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Actor {
    pub key: ActorKey,
    pub original_index: u32,
    pub address: u64,
    pub death_stage1_started: bool,
    pub death_stage2_started: bool,
}
#[derive(Debug, Clone, Serialize)]
pub struct Input {
    pub parent_pid: u32,
    pub process_birth: String,
    pub probe_sequence: u32,
    pub root: u64,
    pub decision_clock_bits: u32,
    pub actors: Vec<Actor>,
    pub source_sha256: String,
}
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn pointer(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn fail() -> String {
    "无法预测: lifecycle D1 schema/identity/hash/atomic input differs".into()
}
impl Input {
    pub fn parse(
        bytes: &[u8],
        runtime: &RuntimeInput,
        origin: &native_actout::Input,
        runtime_sha: &str,
        battle_sha: &str,
    ) -> Result<Self, String> {
        let raw: Raw = serde_json::from_slice(bytes)
            .map_err(|e| format!("无法预测: lifecycle D1 schema: {e}"))?;
        let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if raw.schema != 1
            || raw.scope.is_empty()
            || !raw.captured
            || !raw.observer_invariants_unchanged
            || !raw.parent_runtime_unchanged
            || !raw.hashes_known
            || raw.error != 0
            || raw.exception != 0
            || raw.original_functions_called
            || raw.query_rng_before != raw.query_rng_after
            || raw.query_rng_after != origin.observation_rng
            || raw.parent_pid != origin.parent_pid
            || raw.parent_pid == 0
            || raw.process_birth != origin.process_birth
            || raw.process_birth.len() != 16
            || !raw.process_birth.bytes().all(|b| b.is_ascii_hexdigit())
            || u64::from_str_radix(&raw.process_birth, 16)
                .ok()
                .is_none_or(|v| v == 0)
            || raw.probe_sequence != origin.probe_sequence
            || raw.probe_sequence == 0
            || raw.runtime_sha256 != runtime_sha
            || raw.dson_before_sha256 != battle_sha
            || !digest(runtime_sha)
            || !digest(battle_sha)
            || !digest(&raw.payload_sha256)
            || raw.payload_bytes != BYTES
            || raw.payload_hex != raw.checked_hex
            || raw.payload_hex.len() != 2 * BYTES
            || !raw.payload_hex.is_ascii()
        {
            return Err(fail());
        }
        let data = (0..raw.payload_hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&raw.payload_hex[i..i + 2], 16).map_err(|_| fail()))
            .collect::<Result<Vec<_>, _>>()?;
        if format!("{:x}", Sha256::digest(&data)) != raw.payload_sha256
            || runtime.root != origin.root
        {
            return Err(fail());
        }
        let mut decoded = Self::parse_payload(
            &data, runtime, raw.parent_pid, raw.process_birth, raw.probe_sequence,
        )?;
        decoded.source_sha256 = format!("{:x}", Sha256::digest(bytes));
        Ok(decoded)
    }

    pub(crate) fn parse_payload(
        data: &[u8],
        runtime: &RuntimeInput,
        parent_pid: u32,
        process_birth: String,
        probe_sequence: u32,
    ) -> Result<Self, String> {
        if data.len() != BYTES || &data[..8] != b"DD004D1\0"
            || word(&data, 8) != 1
            || word(&data, 12) as usize != BYTES
            || runtime.version != 2
            || pointer(&data, 16) != runtime.root
            || word(&data, 24) != 29
            || word(&data, 24) != runtime.phase
            || word(&data, 28) != runtime.round
            || word(&data, 32) != runtime.cursor
            || word(&data, 36) != runtime.battle_seed
            || data[40..104] != *runtime.rules_object.as_slice()
            || !f32::from_bits(word(&data, 104)).is_finite()
        {
            return Err(fail());
        }
        let originals = runtime
            .parties
            .iter()
            .enumerate()
            .flat_map(|(party, p)| {
                p.slots
                    .iter()
                    .enumerate()
                    .filter_map(move |(index, a)| a.as_ref().map(|a| (party, index, a)))
            })
            .collect::<Vec<_>>();
        if word(&data, 108) as usize != originals.len()
            || originals.len() > 64
            || data[112 + 22 * originals.len()..].iter().any(|b| *b != 0)
        {
            return Err(fail());
        }
        let mut actors = vec![];
        for (i, (party, index, a)) in originals.into_iter().enumerate() {
            let at = 112 + 22 * i;
            if pointer(&data, at) != a.address
                || word(&data, at + 8) as usize != party
                || word(&data, at + 12) as usize != index
                || word(&data, at + 16) != a.guid
                || data[at + 20] > 1
                || data[at + 21] > 1
                || a.is_hero != (party == 0)
            {
                return Err(fail());
            }
            actors.push(Actor {
                key: ActorKey {
                    side: if party == 0 {
                        Side::Heroes
                    } else {
                        Side::Monsters
                    },
                    guid: a.guid,
                },
                original_index: index as u32,
                address: a.address,
                death_stage1_started: data[at + 20] != 0,
                death_stage2_started: data[at + 21] != 0,
            });
        }
        Ok(Self {
            parent_pid,
            process_birth,
            probe_sequence,
            root: runtime.root,
            decision_clock_bits: word(&data, 104),
            actors,
            source_sha256: format!("{:x}", Sha256::digest(data)),
        })
    }
}
