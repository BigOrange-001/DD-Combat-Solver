//! Full native save output archive with per-field original writer evidence.
//! Source names are never used for filesystem extraction. No action is executed.
use crate::{
    native_dson::Document,
    native_runtime::RuntimeInput,
    native_schema::{FieldObservation, Kind, Projection, Schema, Value as NativeValue},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
fn hash(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn number(v: &Value, key: &str) -> Result<usize, String> {
    usize::try_from(
        v[key]
            .as_u64()
            .ok_or_else(|| format!("missing native archive {key}"))?,
    )
    .map_err(|e| e.to_string())
}
fn unhex(text: &str) -> Result<Vec<u8>, String> {
    if !text.is_ascii() || !text.len().is_multiple_of(2) {
        return Err("invalid native hex".into());
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).map_err(|e| e.to_string()))
        .collect()
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub sequence: usize,
    pub writer: String,
    pub generation: u32,
    pub field_index: usize,
    pub slot: u32,
    pub kind: Kind,
    pub caller_rva: u32,
    pub archive_entry: u32,
    pub name_hex: String,
}
#[derive(Debug, Clone)]
pub struct File {
    pub name: String,
    pub sha256: String,
    pub document: Document,
    pub projection: Projection,
}
#[derive(Debug, Clone)]
pub struct Archive {
    pub files: Vec<File>,
    pub observed_events: usize,
    pub unassigned_events: usize,
    /// Import-only evidence for nested Hero writers. Never consulted by execution.
    pub(crate) field_events: Vec<Event>,
}
impl Archive {
    pub fn parse(
        raw: &[u8],
        proof: &Value,
        trace: &[u8],
        runtime_raw: &[u8],
        battle_raw: &[u8],
    ) -> Result<Self, String> {
        for key in [
            "returned",
            "captured",
            "observer_invariants_unchanged",
            "payload_written",
            "hashes_known",
            "field_trace_written",
        ] {
            if proof[key] != true {
                return Err(format!("无法预测: full-save proof {key} unavailable"));
            }
        }
        if proof["error"] != 0
            || proof["exception"] != 0
            || proof["observer_random_overflow"] != false
            || proof["field_trace_overflow"] != false
            || proof["complete_playable_state"] != false
            || raw.len() > 8 * 1024 * 1024
            || number(proof, "payload_bytes")? != raw.len()
            || proof["payload_sha256"] != hash(raw)
            || proof["field_trace_sha256"] != hash(trace)
            || proof["runtime_sha256"] != hash(runtime_raw)
            || proof["dson_before_sha256"] != hash(battle_raw)
        {
            return Err("无法预测: native full-save bounds, hashes or invariants differ".into());
        }
        if trace.len() > 32768 * 512 + 1024 {
            return Err("excessive native field trace".into());
        }
        let events = std::str::from_utf8(trace)
            .map_err(|e| e.to_string())?
            .lines()
            .map(|line| serde_json::from_str::<Event>(line).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        if events.len() != number(proof, "field_trace_events")?
            || events.len() > 32768
            || events.is_empty()
        {
            return Err("无法预测: native field trace count differs".into());
        }
        let runtime = RuntimeInput::parse(runtime_raw)?;
        let before = Document::parse(battle_raw)?;
        runtime.check_battle(&before)?;
        let logs = proof["observer_original_logs_hex"]
            .as_array()
            .ok_or("missing original observer messages")?;
        if logs.len() != number(proof, "observer_random_messages")? {
            return Err("original observer message count differs".into());
        }
        for line in logs {
            let bytes = unhex(line.as_str().ok_or("invalid original observer encoding")?)?;
            let call = crate::differential::parse_native(
                std::str::from_utf8(&bytes)
                    .map_err(|e| e.to_string())?
                    .trim_end(),
            )?;
            let state = match call.stream.as_str() {
                "Rules" => runtime.rules_seed,
                "Battle" => runtime.battle_seed,
                _ => return Err("无法预测: unknown observer stream".into()),
            };
            if call.kind != "get_seed" || call.result != vec![state.to_string()] {
                return Err(
                    "无法预测: original full-save observation consumed/misreported random state"
                        .into(),
                );
            }
        }
        let archive = Self::decode_observed_documents(raw, proof, events)?;
        let raid = archive.file("persist.raid.json")?;
        runtime.check_battle_core(&raid.document)?;
        if raid
            .projection
            .known
            .get("/base_root/torchlight")
            .map(|v| &v.value)
            != Some(&NativeValue::Float32 {
                bits: runtime.torch.bits,
                value: runtime.torch.value,
            })
        {
            return Err("无法预测: original raid/runtime torch differs".into());
        }
        let registered = Schema::registered()?.project(&before);
        let expected = registered
            .known
            .iter()
            .filter(|(key, _)| key.starts_with("/base_root/battle/"))
            .map(|(key, v)| (key, &v.value))
            .collect::<BTreeMap<_, _>>();
        let actual = raid
            .projection
            .known
            .iter()
            .filter(|(key, _)| key.starts_with("/base_root/battle/"))
            .map(|(key, v)| (key, &v.value))
            .collect::<BTreeMap<_, _>>();
        if expected != actual {
            return Err(
                "无法预测: original Raid/Battle-Hero recognized battle values differ".into(),
            );
        }
        // The same original Party writer must agree whether called alone or
        // by the original whole-Raid saver. No guessed inventory slot rebuild.
        crate::native_party::Party::import_raid(&raid.document, &runtime, &raid.projection)?;
        Ok(archive)
    }
    /// Raw document/type decoding shared by separately bound pre- and post-state
    /// readers. Callers must validate their own complete atomic provenance first.
    pub(crate) fn decode_observed_documents(
        raw: &[u8],
        proof: &Value,
        events: Vec<Event>,
    ) -> Result<Self, String> {
        let files = proof["files"]
            .as_array()
            .ok_or("missing native archive file inventory")?;
        if files.is_empty()
            || files.len() > 64
            || number(proof, "entries")? != files.len()
            || number(proof, "sink_calls")? != files.len()
            || proof["raid_documents"] != 1
        {
            return Err("无法预测: original archive file count differs".into());
        }
        for (index, event) in events.iter().enumerate() {
            if event.sequence != index + 1
                || (event.archive_entry != u32::MAX && event.archive_entry as usize >= files.len())
                || u64::from_str_radix(
                    event
                        .writer
                        .strip_prefix("0x")
                        .ok_or("missing original writer address")?,
                    16,
                )
                .map_err(|e| e.to_string())?
                    == 0
            {
                return Err("无法预测: invalid original field event identity/order".into());
            }
        }
        let mut output = vec![];
        let mut used = 0;
        let mut names = BTreeSet::new();
        for (index, file) in files.iter().enumerate() {
            let offset = number(file, "offset")?;
            let length = number(file, "bytes")?;
            if offset != used
                || length < 64
                || offset.checked_add(length).is_none_or(|end| end > raw.len())
                || file["hash_known"] != true
                || file["format"] != "dson"
            {
                return Err(
                    "无法预测: unsupported/overlapping/missing archive source bytes".into(),
                );
            }
            let bytes = &raw[offset..offset + length];
            if file["sha256"] != hash(bytes) {
                return Err("无法预测: original archive member digest differs".into());
            }
            let name = String::from_utf8(unhex(
                file["name_hex"]
                    .as_str()
                    .ok_or("missing native source name")?,
            )?)
            .map_err(|e| e.to_string())?;
            if !names.insert(name.clone()) {
                return Err("无法预测: duplicate original save source".into());
            }
            let doc = Document::parse(bytes)?;
            let selected = events
                .iter()
                .filter(|e| e.archive_entry as usize == index)
                .collect::<Vec<_>>();
            let identities = selected
                .iter()
                .map(|e| (&e.writer, e.generation))
                .collect::<BTreeSet<_>>();
            if identities.len() != 1 {
                return Err("无法预测: ambiguous original writer generation".into());
            }
            let fields = selected
                .iter()
                .map(|e| {
                    Ok(FieldObservation {
                        field_index: e.field_index,
                        name: String::from_utf8(unhex(&e.name_hex)?).map_err(|e| e.to_string())?,
                        slot: e.slot,
                        kind: e.kind,
                        caller_rva: e.caller_rva,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let projection = Projection::from_observations(&doc, &fields)?;
            output.push(File {
                name,
                sha256: hash(bytes),
                document: doc,
                projection,
            });
            used = offset + length;
        }
        if used != raw.len() {
            return Err("无法预测: extra native archive bytes".into());
        }
        let archive = Self {
            files: output,
            observed_events: events.len(),
            unassigned_events: events
                .iter()
                .filter(|e| e.archive_entry == u32::MAX)
                .count(),
            field_events: events,
        };
        Ok(archive)
    }
    pub fn file(&self, name: &str) -> Result<&File, String> {
        let matched = self
            .files
            .iter()
            .filter(|file| file.name.rsplit(['\\', '/']).next() == Some(name))
            .collect::<Vec<_>>();
        if matched.len() != 1 {
            return Err(format!("无法预测: unique original {name} unavailable"));
        }
        Ok(matched[0])
    }
}
