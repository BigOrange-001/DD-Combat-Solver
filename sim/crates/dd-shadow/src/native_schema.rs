//! Typed projections backed by the original writer's explicit virtual slot.
//! Unknown fields are reported individually; no type is guessed from length.
use crate::native_dson::{Document, Field};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Bool,
    Byte,
    Bytes4,
    Bytes16,
    Bits64,
    Blob,
    Strings,
    F32,
    I32,
    U32,
    String,
    Words,
}
#[derive(Debug, Deserialize)]
pub struct Declaration {
    pub scope: String,
    pub name: Option<String>,
    pub kind: Kind,
    pub source_function: String,
    pub call_site: String,
    pub statistic_data_type: Option<u32>,
}
#[derive(Debug, Deserialize)]
pub struct Schema {
    pub exe_sha256: String,
    pub scalar_fields: Vec<Declaration>,
    pub dynamic_fields: Vec<Declaration>,
    pub statistic_categories: Vec<String>,
}
impl Schema {
    pub fn registered() -> Result<Self, String> {
        serde_json::from_str(include_str!("../schema/native-28063.json")).map_err(|e| e.to_string())
    }
    fn declarations<'a>(
        &'a self, doc: &Document, field: &Field, named: &[&'a Declaration],
    ) -> Vec<&'a Declaration> {
        let hero_snapshot = field.path.starts_with("/base_root/hero_snapshots/")
            || field.path.starts_with("/base_root/detached_hero_snapshots/")
            || field.path.starts_with("/base_root/controlled_hero_snapshots/");
        let hero_trinkets = hero_snapshot && field.path.contains("/trinkets/");
        let reward_child = field.path.strip_prefix("/base_root/raid_instance/threshold_rewards/")
            .and_then(|path| path.split_once('/'))
            .filter(|(index, _)| index.parse::<usize>().is_ok())
            .map(|(_, child)| child);
        let reward_item = reward_child.is_some_and(|path| [
            "items_definition/items/", "threshold_loot/items/", "trinket_retention_ids/items/",
        ].iter().any(|prefix| path.starts_with(prefix)));
        if reward_child.is_some_and(|path| path.strip_prefix("other_dungeon_xp/")
            .is_some_and(|key| !key.contains('/')))
        {
            return self.dynamic_fields.iter().filter(|row| row.scope == "threshold_dungeon_xp").collect();
        }
        let scope = if field.path.starts_with("/base_root/party/inventory/items/")
            || [
                "/base_root/loot/queue_items/items/",
                "/base_root/loot/owned_items/items/",
                "/base_root/loot/result/inventory_system/items/",
            ]
            .iter()
            .any(|p| field.path.starts_with(p))
            || (hero_trinkets && field.path.contains("/trinkets/items/"))
            || reward_item
        {
            if field.path.contains("/locking_condition/") {
                "locking_condition"
            } else {
                "item"
            }
        } else if let Some(child) = reward_child {
            if child.starts_with("additional_threshold_trinket_rewards/") {
                "threshold_trinket_reward"
            } else {
                "threshold_reward"
            }
        } else if field.path.starts_with("/base_root/wave_logic/backgroundGroups/") {
            "wave_background_group"
        } else if field.path == "/base_root/raid_instance/modifier" {
            "raid_quest"
        } else if field.path.starts_with("/base_root/party/inventory/") || hero_trinkets {
            "inventory"
        } else if field.path.starts_with("/base_root/party/") {
            "party"
        } else if field.path == "/base_root/loot/result/type" {
            "loot_result"
        } else if field.path.starts_with("/base_root/stat_database/") {
            if field.path.contains("/entries/") {
                "statistic"
            } else {
                "party"
            }
        } else if field.path.contains("/buff_group/") {
            "buff"
        } else if field.path.contains("/actor/") {
            "actor"
        } else if field.path.starts_with("/base_root/battle/enemies/")
            && field.path.contains("/data/")
        {
            "monster"
        } else if field.path.starts_with("/base_root/battle/") {
            "battle"
        } else if hero_snapshot {
            "hero"
        } else {
            "document"
        };
        if field
            .path
            .rsplit_once('/')
            .is_some_and(|(parent, _)| parent.ends_with("/actor/battle_limited_combat_skill_uses"))
        {
            return self
                .dynamic_fields
                .iter()
                .filter(|row| row.scope == "actor_skill_count")
                .collect();
        }
        if scope == "hero" {
            let parent = field.path.rsplit_once('/').map(|v| v.0).unwrap_or("");
            for (suffix, dynamic) in [
                ("/skills/selected_combat_skills", "hero_combat_skill"),
                ("/skills/selected_camping_skills", "hero_camping_skill"),
            ] {
                if parent.ends_with(suffix) {
                    return self
                        .dynamic_fields
                        .iter()
                        .filter(|row| row.scope == dynamic)
                        .collect();
                }
            }
        }
        let data_type = if scope == "statistic" && field.name == "data" {
            field
                .path
                .rsplit_once('/')
                .and_then(|(parent, _)| doc.u32(&format!("{parent}/data_type")).ok())
        } else {
            None
        };
        named.iter().copied()
            .filter(|row| {
                (row.scope == scope || (scope == "monster" && row.scope == "battle"))
                    && row
                        .statistic_data_type
                        .is_none_or(|kind| Some(kind) == data_type)
            })
            .collect()
    }
    pub fn project(&self, doc: &Document) -> Projection {
        let mut name_index = BTreeMap::<_, Vec<_>>::new();
        for row in &self.scalar_fields {
            if let Some(name) = row.name.as_deref() {
                name_index.entry(name).or_default().push(row);
            }
        }
        let mut projection = Projection {
            known: BTreeMap::new(),
            unknown: vec![],
            invalid: vec![],
        };
        for field in doc.fields.iter().filter(|field| !field.object) {
            let declarations = self.declarations(doc, field,
                name_index.get(field.name.as_str()).map_or(&[], Vec::as_slice));
            let kinds = declarations
                .iter()
                .map(|row| row.kind)
                .collect::<BTreeSet<_>>();
            if kinds.len() != 1 {
                projection.unknown.push(Issue {
                    path: field.path.clone(),
                    reason: format!("无法预测: no unambiguous native writer type ({kinds:?})"),
                });
                continue;
            }
            let kind = *kinds.first().unwrap();
            match decode(doc, field, kind) {
                Ok(value) => {
                    projection.known.insert(
                        field.path.clone(),
                        Known {
                            kind,
                            value,
                            source_calls: declarations
                                .iter()
                                .map(|row| row.call_site.clone())
                                .collect(),
                        },
                    );
                }
                Err(reason) => projection.invalid.push(Issue {
                    path: field.path.clone(),
                    reason,
                }),
            }
        }
        projection
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Value {
    Bool(bool),
    Byte(u8),
    Bytes4([u8; 4]),
    Bytes16([u8; 16]),
    Bits64(u64),
    Blob(Vec<u8>),
    Strings {
        values: Vec<String>,
        padding: Vec<Vec<u8>>,
    },
    Float32 {
        bits: u32,
        value: f64,
    },
    Int32(i32),
    Uint32(u32),
    String(String),
    Words(Vec<u32>),
}
impl Value {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Bool(_) => Kind::Bool,
            Self::Byte(_) => Kind::Byte,
            Self::Bytes4(_) => Kind::Bytes4,
            Self::Bytes16(_) => Kind::Bytes16,
            Self::Bits64(_) => Kind::Bits64,
            Self::Blob(_) => Kind::Blob,
            Self::Strings { .. } => Kind::Strings,
            Self::Float32 { .. } => Kind::F32,
            Self::Int32(_) => Kind::I32,
            Self::Uint32(_) => Kind::U32,
            Self::String(_) => Kind::String,
            Self::Words(_) => Kind::Words,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Known {
    pub kind: Kind,
    pub value: Value,
    pub source_calls: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Issue {
    pub path: String,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Projection {
    pub known: BTreeMap<String, Known>,
    pub unknown: Vec<Issue>,
    pub invalid: Vec<Issue>,
}
#[derive(Debug, Clone)]
pub struct FieldObservation {
    pub field_index: usize,
    pub name: String,
    pub slot: u32,
    pub kind: Kind,
    pub caller_rva: u32,
}
pub fn primitive_kind(slot: u32) -> Result<Kind, String> {
    Ok(match slot {
        0x28 | 0x30 | 0x38 => Kind::Words,
        0x40 => Kind::Strings,
        0x48 => Kind::Bytes16,
        0x50 | 0x58 => Kind::Bits64,
        0x60 => Kind::Bytes4,
        0x68 | 0x70 => Kind::String,
        0x78 | 0xa0 => Kind::Byte,
        0x80 => Kind::Bool,
        0x88 => Kind::F32,
        0x90 => Kind::I32,
        0x98 => Kind::U32,
        0xa8 => Kind::Blob,
        _ => {
            return Err(format!(
                "无法预测: unknown observed original writer slot {slot:#x}"
            ));
        }
    })
}
impl Projection {
    /// A type comes from the actual original virtual method for this exact
    /// writer generation, field index and name. No length/name inference.
    pub fn from_observations(
        doc: &Document,
        observed: &[FieldObservation],
    ) -> Result<Self, String> {
        let mut projection = Self {
            known: BTreeMap::new(),
            unknown: vec![],
            invalid: vec![],
        };
        let mut seen = BTreeSet::new();
        for row in observed {
            let field = doc
                .fields
                .get(row.field_index)
                .ok_or("无法预测: observed writer field index outside document")?;
            if field.object
                || field.name != row.name
                || !seen.insert(row.field_index)
                || row.caller_rva == 0
                || row.caller_rva >= 0xc4a000
            {
                return Err(format!(
                    "无法预测: original writer field identity/index/source mismatch: {} / {}",
                    row.field_index, row.name
                ));
            }
            if primitive_kind(row.slot)? != row.kind {
                return Err("无法预测: observed primitive kind/slot mismatch".into());
            }
            let value = decode(doc, field, row.kind)?;
            projection.known.insert(
                field.path.clone(),
                Known {
                    kind: row.kind,
                    value,
                    source_calls: vec![format!(
                        "observed-return-rva={:#x};writer-slot={:#x}",
                        row.caller_rva, row.slot
                    )],
                },
            );
        }
        if seen.len() != doc.fields.iter().filter(|f| !f.object).count() {
            return Err("无法预测: missing original primitive field observations".into());
        }
        let registered = Schema::registered()?.project(doc);
        for (path, known) in &registered.known {
            if projection
                .known
                .get(path)
                .is_none_or(|observed| observed.kind != known.kind || observed.value != known.value)
            {
                return Err(format!(
                    "无法预测: observed type disagrees with prior static proof at {path}"
                ));
            }
        }
        if projection.export(doc)? != doc.rebuild()? {
            return Err("无法预测: observed typed reconstruction differs".into());
        }
        Ok(projection)
    }
}
pub(crate) fn decode(doc: &Document, field: &Field, kind: Kind) -> Result<Value, String> {
    if kind == Kind::Byte {
        if field.raw_hex.len() != 2 {
            return Err("无法预测: native byte is not one byte".into());
        }
        return Ok(Value::Byte(
            u8::from_str_radix(&field.raw_hex, 16).map_err(|e| e.to_string())?,
        ));
    }
    if kind == Kind::Bool {
        return match field.raw_hex.as_str() {
            "00" => Ok(Value::Bool(false)),
            "01" => Ok(Value::Bool(true)),
            _ => Err("无法预测: native boolean is not one byte 0/1".into()),
        };
    }
    let payload = doc.aligned_payload(field)?;
    if kind == Kind::Bytes16 {
        return Ok(Value::Bytes16(
            payload
                .try_into()
                .map_err(|_| "无法预测: native 16-byte pattern differs")?,
        ));
    }
    if matches!(kind, Kind::Blob | Kind::Strings) {
        let n = u32::from_le_bytes(
            payload
                .get(..4)
                .ok_or("truncated native block count")?
                .try_into()
                .unwrap(),
        ) as usize;
        if kind == Kind::Blob {
            if n.checked_add(4) != Some(payload.len()) {
                return Err("无法预测: native byte-block bounds differ".into());
            }
            return Ok(Value::Blob(payload[4..].to_vec()));
        }
        if n > 1_000_000 {
            return Err("无法预测: excessive native string vector".into());
        }
        let mut position = 4usize;
        let mut values = vec![];
        let mut padding = vec![];
        for _ in 0..n {
            let aligned = (position + 3) & !3;
            padding.push(
                payload
                    .get(position..aligned)
                    .ok_or("truncated internal string padding")?
                    .to_vec(),
            );
            let length = u32::from_le_bytes(
                payload
                    .get(aligned..aligned + 4)
                    .ok_or("truncated native vector string length")?
                    .try_into()
                    .unwrap(),
            ) as usize;
            position = aligned + 4;
            let end = position
                .checked_add(length)
                .ok_or("native string-vector overflow")?;
            let bytes = payload
                .get(position..end)
                .ok_or("truncated native vector string")?;
            if bytes.last() != Some(&0) {
                return Err("无法预测: native vector string lacks terminator".into());
            }
            values.push(
                std::str::from_utf8(&bytes[..bytes.len() - 1])
                    .map_err(|e| e.to_string())?
                    .to_string(),
            );
            position = end;
        }
        if position != payload.len() {
            return Err("无法预测: extra native string-vector bytes".into());
        }
        return Ok(Value::Strings { values, padding });
    }
    if kind == Kind::Bits64 {
        let bits: [u8; 8] = payload
            .try_into()
            .map_err(|_| "无法预测: native 64-bit pattern is not eight bytes")?;
        return Ok(Value::Bits64(u64::from_le_bytes(bits)));
    }
    if kind == Kind::Bytes4 {
        return Ok(Value::Bytes4(
            payload
                .try_into()
                .map_err(|_| "无法预测: native four-byte token differs")?,
        ));
    }
    if kind == Kind::Words {
        let n = u32::from_le_bytes(
            payload
                .get(..4)
                .ok_or("truncated native collection count")?
                .try_into()
                .unwrap(),
        ) as usize;
        if n > 1_000_000 || n.checked_mul(4).and_then(|n| n.checked_add(4)) != Some(payload.len()) {
            return Err("无法预测: native collection length differs".into());
        }
        return Ok(Value::Words(
            payload[4..]
                .chunks_exact(4)
                .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
                .collect(),
        ));
    }
    if kind == Kind::String {
        let n = u32::from_le_bytes(
            payload
                .get(..4)
                .ok_or("truncated string length")?
                .try_into()
                .unwrap(),
        ) as usize;
        if n == 0 || n.checked_add(4) != Some(payload.len()) || payload.last() != Some(&0) {
            return Err("无法预测: native string bounds differ".into());
        }
        return Ok(Value::String(
            std::str::from_utf8(&payload[4..payload.len() - 1])
                .map_err(|e| format!("无法预测: native string UTF-8: {e}"))?
                .into(),
        ));
    }
    if payload.len() != 4 {
        return Err(format!(
            "无法预测: native {kind:?} is not four aligned bytes"
        ));
    }
    let bits = u32::from_le_bytes(payload.try_into().unwrap());
    Ok(match kind {
        Kind::U32 => Value::Uint32(bits),
        Kind::I32 => Value::Int32(bits as i32),
        Kind::F32 => {
            let value = f32::from_bits(bits);
            if !value.is_finite() {
                return Err("无法预测: non-finite native float32".into());
            }
            Value::Float32 {
                bits,
                value: f64::from(value),
            }
        }
        _ => unreachable!(),
    })
}
impl Projection {
    /// Re-encode every typed value into a clone of its original document. This
    /// preserves padding/opaque fields, but verifies typed values independently
    /// of a raw copy. It is not a claim of complete combat semantics.
    pub fn export(&self, doc: &Document) -> Result<Vec<u8>, String> {
        let mut output = doc.clone();
        for field in &mut output.fields {
            let Some(known) = self.known.get(&field.path) else {
                continue;
            };
            if known.kind != known.value.kind() {
                return Err("无法预测: native typed value/kind disagree".into());
            }
            let payload = match &known.value {
                Value::Bool(value) => vec![u8::from(*value)],
                Value::Byte(value) => vec![*value],
                Value::Bytes4(value) => value.to_vec(),
                Value::Bytes16(value) => value.to_vec(),
                Value::Bits64(value) => value.to_le_bytes().to_vec(),
                Value::Blob(value) => {
                    let mut bytes = (value.len() as u32).to_le_bytes().to_vec();
                    bytes.extend(value);
                    bytes
                }
                Value::Strings { values, padding } => {
                    if values.len() != padding.len() {
                        return Err("无法预测: string vector padding count differs".into());
                    }
                    let mut bytes = (values.len() as u32).to_le_bytes().to_vec();
                    for (value, pad) in values.iter().zip(padding) {
                        if pad.len() != (4 - bytes.len() % 4) % 4 {
                            return Err("无法预测: internal string padding differs".into());
                        }
                        bytes.extend(pad);
                        bytes.extend(((value.len() + 1) as u32).to_le_bytes());
                        bytes.extend(value.as_bytes());
                        bytes.push(0);
                    }
                    bytes
                }
                Value::Int32(value) => value.to_le_bytes().to_vec(),
                Value::Uint32(value) => value.to_le_bytes().to_vec(),
                Value::Float32 { bits, value } => {
                    if (*value as f32).to_bits() != *bits {
                        return Err("无法预测: edited native float bits/value disagree".into());
                    }
                    bits.to_le_bytes().to_vec()
                }
                Value::String(value) => {
                    let mut data = ((value.len() + 1) as u32).to_le_bytes().to_vec();
                    data.extend(value.as_bytes());
                    data.push(0);
                    data
                }
                Value::Words(value) => {
                    let mut data = (value.len() as u32).to_le_bytes().to_vec();
                    for word in value {
                        data.extend(word.to_le_bytes());
                    }
                    data
                }
            };
            let skip = if matches!(known.kind, Kind::Bool | Kind::Byte) {
                0
            } else {
                (4 - field.offset % 4) % 4
            };
            let prefix = field
                .raw_hex
                .get(..skip * 2)
                .ok_or("truncated typed alignment")?;
            let mut encoded = String::with_capacity(prefix.len() + 2 * payload.len());
            encoded.push_str(prefix);
            encoded.push_str(&crate::native_dson::hex(&payload));
            field.raw_hex = encoded;
        }
        output.rebuild()
    }
    /// Scalar-type coverage only: callers still need the object/runtime and
    /// mechanism import gates. Empty unknown objects cannot pass by this alone.
    pub fn require_all_scalar_types(&self) -> Result<(), Vec<Issue>> {
        let errors = self
            .unknown
            .iter()
            .chain(&self.invalid)
            .cloned()
            .collect::<Vec<_>>();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
    pub fn float(&self, path: &str) -> Result<f32, String> {
        match self.known.get(path).map(|row| &row.value) {
            Some(Value::Float32 { bits, .. }) => Ok(f32::from_bits(*bits)),
            _ => Err(format!(
                "无法预测: missing/unknown native float field {path}"
            )),
        }
    }
}
