//! Optional atomic qualification facts. Native reference returns never enter
//! this representation. A present malformed/stale sidecar refuses prediction.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Context, Properties, QueueSlot, Side},
    legal_actions::{RankOverrides, StatusCache, Verdict},
    native_party::Party,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
fn fields(v: &Value, allowed: &[&str]) -> Result<(), String> {
    let object = v
        .as_object()
        .ok_or("无法预测: qualification object missing")?;
    if let Some(key) = object.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("无法预测: unrecognized qualification field {key}"));
    }
    Ok(())
}

fn check_visible_equipment(training:&crate::profile_support::Hero,mode:u32,actual:&BTreeSet<String>)->Result<(),String>{
    let trained=training.skills.iter().map(|s|s.id.clone()).collect::<BTreeSet<_>>();
    let defined=training.definition.skills.iter().map(|s|s.id.clone()).collect::<BTreeSet<_>>();
    if trained.len()!=training.skills.len() || defined.len()!=training.definition.skills.len() || trained!=defined {
        return Err("无法预测: qualification selected skill definitions incomplete".into());
    }
    let mut expected=training.definition.skills.iter()
        .filter(|s|crate::legal_actions::mode_selects_skill(mode,&s.tactical.valid_modes))
        .map(|s|s.id.clone()).collect::<BTreeSet<_>>();
    expected.insert("move".into());
    if actual!=&expected{return Err("无法预测: qualification equipped skill set incomplete for current mode".into())}
    Ok(())
}

fn uint(v: &Value, key: &str) -> Result<u32, String> {
    v[key]
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .ok_or_else(|| format!("无法预测: qualification uint missing/invalid {key}"))
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key]
        .as_str()
        .ok_or_else(|| format!("无法预测: qualification string missing {key}"))
}
fn array<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a [Value], String> {
    let a = v[key]
        .as_array()
        .ok_or_else(|| format!("无法预测: qualification array missing {key}"))?;
    if a.len() > max {
        return Err(format!("无法预测: qualification array overflow {key}"));
    }
    Ok(a)
}
fn address(s: &str) -> Result<u64, String> {
    let raw = s
        .strip_prefix("0x")
        .ok_or("无法预测: qualification address prefix")?;
    u64::from_str_radix(raw, 16).map_err(|_| "无法预测: qualification address encoding".into())
}
fn hex(s: &str, bytes: usize) -> Result<Vec<u8>, String> {
    if !s.is_ascii() || s.len() != bytes * 2 {
        return Err("无法预测: qualification hex length".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|_| "无法预测: qualification hex encoding".into())
        })
        .collect()
}
fn word(raw: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(raw[at..at + 4].try_into().unwrap())
}
fn ptr(raw: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(raw[at..at + 8].try_into().unwrap())
}
fn map(v: &Value) -> Result<BTreeMap<u32, u32>, String> {
    fields(v, &["head", "size", "entries"])?;
    let entries = array(v, "entries", 64)?;
    if v["size"].as_u64() != Some(entries.len() as u64) || address(text(v, "head")?)? == 0 {
        return Err("无法预测: qualification complete map size/head differs".into());
    }
    let mut result = BTreeMap::new();
    let mut last = None;
    for row in entries {
        fields(row, &["key", "value"])?;
        let key = uint(row, "key")?;
        if last.is_some_and(|n| n >= key) {
            return Err("无法预测: qualification unsorted/duplicate map".into());
        }
        result.insert(key, uint(row, "value")?);
        last = Some(key);
    }
    Ok(result)
}

#[derive(Debug, Clone, Serialize)]
pub struct Skill {
    pub id: String,
    pub level: u32,
    pub raw: Vec<u8>,
    pub blocking_masks: BTreeMap<u32, u32>,
    pub target_requirements: BTreeMap<u32, Vec<u32>>,
    pub base_effects_158: Option<Vec<i32>>,
}
impl Skill {
    pub fn check_rule(&self, rule: &crate::legal_actions::Rule) -> Result<(), String> {
        let raw = &self.raw;
        if raw.len() != 0x4b0
            || rule.skill != self.id
            || raw[0x90] > 1
            || raw[0x91] > 1
            || raw[0x3ac] > 1
            || raw[0x3ae] > 1
            || raw[0x3af] > 1
            || raw[0x43e] > 1
            || rule.non_attack != (raw[0x90] != 0)
            || rule.random != (raw[0x91] != 0)
            || rule.self_only != (raw[0x3ae] != 0)
            || rule.self_target_valid != (raw[0x3af] != 0)
            || rule.ignore_stealth != (raw[0x43e] != 0)
            || rule.per_turn_limit.unwrap_or(0) != word(raw, 0x94)
            || rule.per_battle_limit.unwrap_or(0) != word(raw, 0x98)
            || rule.required_hp_range_bits.is_some() != (raw[0x431] != 0)
            || rule
                .required_hp_range_bits
                .is_some_and(|v| v != [word(raw, 0x434), word(raw, 0x438)])
            || rule.group != (word(raw, 0x3a8) & 0x100 != 0)
            || rule.target_mask != (word(raw, 0x3a8) & 0xf)
            || word(raw, 0x3a8) & !0x10f != 0
            || rule.movement.is_some() != (raw[0x3ac] != 0)
            || rule.launch_mask.is_some_and(|m| m != word(raw, 0x3a4))
            || rule
                .movement
                .is_some_and(|(b, f)| b != word(raw, 0x35c) || f != word(raw, 0x360))
        {
            return Err("无法预测: compiled qualification rule differs from source rule".into());
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct Hero {
    pub guid: u32,
    pub mode: u32,
    pub formation: u32,
    pub immobilized: bool,
    pub override_raw: u32,
    pub status: StatusCache,
    pub buff_ids: Vec<String>,
    pub buff_stats: Vec<u32>,
    pub battle_uses: BTreeMap<u32, u32>,
    pub maximum_hp_stat: Option<crate::hp_gate::Stat>,
    pub skills: BTreeMap<String, Skill>,
}
impl Hero {
    pub fn rank_overrides(&self) -> RankOverrides {
        RankOverrides::from_complete_buff_ids(Some(&self.buff_ids))
    }
    pub fn ignores_stealth(&self) -> Verdict {
        // Original466880 reads every native Buff's stat+8, enum73, not amount.
        Verdict::observed(self.buff_stats.contains(&73))
    }
}
#[derive(Debug, Clone)]
pub struct Input {
    pub parent_pid: u32,
    pub process_birth: String,
    pub probe_sequence: u32,
    pub source_sha256: String,
    pub heroes: BTreeMap<ActorKey, Hero>,
    pub skill_use_raw: Vec<u8>,
    /// Q1 schema1 did not capture this complete signed-key map.
    pub targets: Option<BTreeMap<ActorKey, BTreeSet<i32>>>,
    pub target_any_bits: Option<BTreeMap<ActorKey, u32>>,
    pub target_classes: Option<BTreeMap<ActorKey, crate::class_qualification::Class>>,
    pub ui: Option<crate::ui_qualification::Input>,
    pub pass_dispatch: Option<crate::pass_dispatch::Input>,
}
impl Input {
    pub fn describe(&self) -> Value {
        let mut result = serde_json::json!({"parent_pid":self.parent_pid,"process_birth":self.process_birth,
            "probe_sequence":self.probe_sequence,"source_sha256":self.source_sha256,
            "heroes":self.heroes.values().collect::<Vec<_>>(),"skill_use_raw":self.skill_use_raw});
        if let Some(targets) = &self.targets {
            result["targets"] = serde_json::json!(
                targets
                    .iter()
                    .map(|(key, keys)| serde_json::json!({"actor":key,"status_keys":keys}))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(values) = &self.target_any_bits {
            result["target_any_bits"] = serde_json::json!(
                values
                    .iter()
                    .map(|(key, bits)| serde_json::json!({"actor":key,"bits":bits}))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(values) = &self.target_classes {
            result["target_classes"] = serde_json::json!(
                values
                    .iter()
                    .map(|(actor, class)| serde_json::json!({"actor":actor,"class":class}))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(ui) = &self.ui {
            result["ui"] = serde_json::to_value(ui).unwrap();
        }
        if let Some(pass) = &self.pass_dispatch {
            result["pass_dispatch"] = serde_json::to_value(pass).unwrap();
        }
        result
    }
}
pub struct Identity<'a> {
    pub parent_pid: u32,
    pub process_birth: &'a str,
    pub sequence: u32,
    pub runtime_sha256: &'a str,
    pub battle_sha256: &'a str,
    pub source_sha256: &'a str,
}
#[derive(Debug, Clone)]
pub struct Bound {
    input: Input,
    properties: Properties,
    actors: Arc<Vec<Actor>>,
    party: Arc<Party>,
    queue: Vec<QueueSlot>,
    context: Context,
    seeds: BTreeMap<String, u32>,
    messages: u64,
    sources: Arc<dd_data::prepared004::Sources>,
    input_context: crate::action_context::InputContext,
    runtime: Arc<crate::native_runtime::RuntimeInput>,
    upgrades: Arc<crate::upgrade_source::Source>,
}
impl Bound {
    pub fn import(v: &Value, state: &BattleState, id: Identity<'_>) -> Result<Self, String> {
        fields(
            v,
            &[
                "schema",
                "root_address",
                "rules_before_hex",
                "rules_after_hex",
                "battle_seed_before",
                "battle_seed_after",
                "scope",
                "probe_sequence",
                "captured",
                "error",
                "exception",
                "rng_unchanged",
                "phase",
                "battle_round_raw_a8",
                "battle_turn_raw_a0",
                "heroes",
                "synthetic_reference_controls",
                "skill_use_count",
                "skill_use_stride",
                "skill_use_raw_hex",
                "binding",
                "targets",
                "target_status_controls",
                "has_any_controls",
                "has_any_root_restored",
                "target_status_change_index",
                "target_status_change_mask",
                "target_status_change_byte",
                "use_limit_controls",
                "hp_gate_controls",
                "class_mode_controls",
                "ui_candidate",
                "pass_dispatch_candidate",
            ],
        )?;
        for key in ["captured", "rng_unchanged"] {
            if v[key] != true {
                return Err(format!("无法预测: qualification proof {key} absent"));
            }
        }
        let runtime = &state.source_runtime;
        let schema = uint(v, "schema")?;
        if !matches!(schema, 1 | 2 | 3 | 4 | 5 | 6 | 7)
            || (schema < 7 && v.get("pass_dispatch_candidate").is_some())
            || (schema < 6 && v.get("ui_candidate").is_some())
            || (schema < 5 && v.get("class_mode_controls").is_some())
            || (schema < 4 && v.get("hp_gate_controls").is_some())
            || (schema == 1
                && (v.get("targets").is_some() || v.get("target_status_controls").is_some()))
            || (schema < 3
                && (v.get("has_any_controls").is_some()
                    || v.get("has_any_root_restored").is_some()))
            || (schema >= 3
                && (v["has_any_root_restored"] != true
                    || uint(v, "target_status_change_mask")? != 0))
            || uint(v, "error")? != 0
            || uint(v, "exception")? != 0
            || uint(v, "phase")? != 29
            || state.context.phase != 29
            || runtime.phase != 29
            || uint(v, "probe_sequence")? != id.sequence
            || address(text(v, "root_address")?)? != runtime.root
            || hex(text(v, "rules_before_hex")?, 64)? != runtime.rules_object
            || text(v, "rules_before_hex")? != text(v, "rules_after_hex")?
            || uint(v, "battle_seed_before")? != runtime.battle_seed
            || uint(v, "battle_seed_after")? != runtime.battle_seed
            || uint(v, "battle_round_raw_a8")? != runtime.round
            || uint(v, "battle_turn_raw_a0")? != runtime.cursor
        {
            return Err("无法预测: qualification phase/origin/random state differs".into());
        }
        let binding = &v["binding"];
        fields(
            binding,
            &[
                "parent_pid",
                "process_birth",
                "runtime_sha256",
                "dson_before_sha256",
                "parent_runtime_unchanged",
                "matches_parent_origin",
            ],
        )?;
        if uint(binding, "parent_pid")? != id.parent_pid
            || id.parent_pid == 0
            || text(binding, "process_birth")? != id.process_birth
            || id.process_birth.len() != 16
            || u64::from_str_radix(id.process_birth, 16)
                .ok()
                .is_none_or(|n| n == 0)
            || text(binding, "runtime_sha256")? != id.runtime_sha256
            || text(binding, "dson_before_sha256")? != id.battle_sha256
            || binding["parent_runtime_unchanged"] != true
            || binding["matches_parent_origin"] != true
            || [id.runtime_sha256, id.battle_sha256, id.source_sha256]
                .iter()
                .any(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("无法预测: qualification atomic binding differs".into());
        }
        let rows = array(v, "heroes", 4)?;
        if rows.len() != runtime.parties[0].slots.len() {
            return Err("无法预测: qualification Hero count differs".into());
        }
        let mut heroes = BTreeMap::new();
        for (row, origin) in rows.iter().zip(&runtime.parties[0].slots) {
            fields(
                row,
                &[
                    "address",
                    "guid",
                    "class",
                    "mode",
                    "formation",
                    "immobilized_raw",
                    "override_raw",
                    "status_bits",
                    "status_reasons",
                    "buff_ids",
                    "buff_stats",
                    "battle_uses",
                    "maximum_hp_stat",
                    "references",
                    "skills",
                ],
            )?;
            let maximum_hp_stat = if schema >= 4 {
                let stat = &row["maximum_hp_stat"];
                fields(stat, &["raw_hex", "add_bits", "multiply_bits"])?;
                let components = |name| -> Result<Vec<u32>, String> {
                    array(stat, name, 64)?
                        .iter()
                        .map(|v| {
                            v.as_u64()
                                .and_then(|n| n.try_into().ok())
                                .ok_or_else(|| "无法预测: HP stat component bits type".into())
                        })
                        .collect()
                };
                Some(crate::hp_gate::Stat::from_raw(
                    hex(text(stat, "raw_hex")?, 0x68)?,
                    components("add_bits")?,
                    components("multiply_bits")?,
                )?)
            } else {
                if row.get("maximum_hp_stat").is_some() {
                    return Err("无法预测: HP stat in older qualification schema".into());
                }
                None
            };
            let origin = origin
                .as_ref()
                .ok_or("无法预测: qualification absent original Hero")?;
            let key = ActorKey {
                side: Side::Heroes,
                guid: uint(row, "guid")?,
            };
            let actor = state
                .actors
                .iter()
                .find(|a| a.key == key)
                .ok_or("无法预测: qualification Hero identity missing")?;
            let training = actor
                .hero
                .as_ref()
                .ok_or("无法预测: qualification Hero training missing")?;
            let mode = uint(row, "mode")?;
            if address(text(row, "address")?)? != origin.address
                || key.guid != origin.guid
                || text(row, "class")? != actor.class
                || uint(row, "formation")? != actor.formation_mask
                || uint(row, "formation")? != origin.formation_mask
                || uint(row, "override_raw")?
                    != origin
                        .skill_rank_override
                        .ok_or("qualification rank override missing")?
                || state.properties.value(
                    &actor.document,
                    &format!("{}/current_mode_id", actor.actor_path),
                )? != &crate::native_schema::Value::Uint32(mode)
                || uint(row, "immobilized_raw")? > 1
            {
                return Err("无法预测: qualification Hero metadata differs".into());
            }
            let buff_ids = array(row, "buff_ids", 256)?
                .iter()
                .map(|s| {
                    s.as_str()
                        .map(String::from)
                        .ok_or("无法预测: qualification Buff ID type".into())
                })
                .collect::<Result<Vec<_>, String>>()?;
            if buff_ids.iter().any(|s| s.len() > 256 || s.contains('\0')) {
                return Err("无法预测: qualification Buff ID encoding".into());
            }
            let buff_stats = array(row, "buff_stats", 256)?
                .iter()
                .map(|s| {
                    s.as_u64()
                        .and_then(|n| n.try_into().ok())
                        .ok_or("无法预测: qualification Buff stat type".into())
                })
                .collect::<Result<Vec<u32>, String>>()?;
            if buff_ids.len() != buff_stats.len() {
                return Err("无法预测: qualification Buff inputs incomplete".into());
            }
            let status = StatusCache {
                value_bits: serde_json::from_value(row["status_bits"].clone())
                    .map_err(|_| "无法预测: qualification status cache length/type")?,
                reasons: serde_json::from_value(row["status_reasons"].clone())
                    .map_err(|_| "无法预测: qualification status reasons length/type")?,
            };
            let mut skills = BTreeMap::new();
            for skill in array(row, "skills", 16)? {
                fields(
                    skill,
                    &[
                        "id",
                        "address",
                        "raw_hex",
                        "blocking_masks",
                        "target_requirements",
                        "base_effects_158",
                        "references",
                    ],
                )?;
                let raw = hex(text(skill, "raw_hex")?, 0x4b0)?;
                let name = raw[8..0x48].split(|b| *b == 0).next().unwrap();
                if std::str::from_utf8(name).ok() != Some(text(skill, "id")?)
                    || address(text(skill, "address")?)? == 0
                {
                    return Err("无法预测: qualification raw skill identity differs".into());
                }
                let id = text(skill, "id")?.to_owned();
                let level = word(&raw, 0x48);
                let trained = i32::try_from(level)
                    .map_err(|_| "无法预测: qualification skill level overflow")?;
                if id == "move" {
                    if level != 0 {
                        return Err("无法预测: qualification Move level differs".into());
                    }
                } else if training
                    .skills
                    .iter()
                    .filter(|s| s.id == id && s.trained_rank == trained)
                    .count()
                    != 1
                {
                    return Err("无法预测: qualification trained skill differs".into());
                }
                let blocking_masks = map(&skill["blocking_masks"])?;
                if ptr(&raw, 0x400) != address(text(&skill["blocking_masks"], "head")?)?
                    || ptr(&raw, 0x408) != blocking_masks.len() as u64
                {
                    return Err("无法预测: qualification blocking map/raw prefix differs".into());
                }
                let mut target_requirements = BTreeMap::new();
                let mut last = None;
                for target in array(skill, "target_requirements", 32)? {
                    fields(target, &["mode", "statuses"])?;
                    let mode = uint(target, "mode")?;
                    if last.is_some_and(|n| n >= mode) {
                        return Err(
                            "无法预测: qualification target modes duplicated/unsorted".into()
                        );
                    }
                    let values = array(target, "statuses", 64)?
                        .iter()
                        .map(|n| {
                            n.as_u64()
                                .and_then(|n| n.try_into().ok())
                                .ok_or("无法预测: qualification target status type".into())
                        })
                        .collect::<Result<Vec<u32>, String>>()?;
                    target_requirements.insert(mode, values);
                    last = Some(mode);
                }
                if ptr(&raw, 0x3f0) == 0 || ptr(&raw, 0x3f8) != target_requirements.len() as u64 {
                    return Err("无法预测: qualification target table/raw prefix differs".into());
                }
                let base_effects_158 = if schema >= 3 {
                    let rows = array(skill, "base_effects_158", 256)?;
                    let begin = ptr(&raw, 0x3c8);
                    let end = ptr(&raw, 0x3d0);
                    if end.checked_sub(begin) != Some(rows.len() as u64 * 8)
                        || (begin == 0 && end != 0)
                    {
                        return Err("无法预测: complete base effects/raw vector differs".into());
                    }
                    let mut values = Vec::new();
                    for item in rows {
                        fields(item, &["address", "value"])?;
                        if address(text(item, "address")?)? == 0 {
                            return Err("无法预测: null base effect source".into());
                        }
                        values.push(
                            item["value"]
                                .as_i64()
                                .and_then(|n| i32::try_from(n).ok())
                                .ok_or("无法预测: base effect158 signed type")?,
                        );
                    }
                    Some(values)
                } else {
                    if skill.get("base_effects_158").is_some() {
                        return Err("无法预测: base effects in older qualification schema".into());
                    }
                    None
                };
                let value = Skill {
                    id: id.clone(),
                    level,
                    raw,
                    blocking_masks,
                    target_requirements,
                    base_effects_158,
                };
                if skills.insert(id, value).is_some() {
                    return Err("无法预测: qualification duplicate equipped skill".into());
                }
            }
            check_visible_equipment(training,mode,&skills.keys().cloned().collect())?;
            let hero = Hero {
                guid: key.guid,
                mode,
                formation: actor.formation_mask,
                immobilized: uint(row, "immobilized_raw")? != 0,
                override_raw: uint(row, "override_raw")?,
                status,
                buff_ids,
                buff_stats,
                battle_uses: map(&row["battle_uses"])?,
                maximum_hp_stat,
                skills,
            };
            if heroes.insert(key, hero).is_some() {
                return Err("无法预测: qualification duplicate Hero".into());
            }
        }
        let count = uint(v, "skill_use_count")? as usize;
        if count > 1024 || uint(v, "skill_use_stride")? != 0x90 {
            return Err("无法预测: qualification skill-use shape".into());
        }
        let skill_use_raw = hex(text(v, "skill_use_raw_hex")?, count * 0x90)?;
        let mut target_any_bits = if schema >= 3 {
            Some(BTreeMap::new())
        } else {
            None
        };
        let mut target_classes = if schema >= 5 {
            Some(BTreeMap::new())
        } else {
            None
        };
        let targets = if schema >= 2 {
            let rows = array(v, "targets", 36)?;
            let originals = runtime
                .parties
                .iter()
                .enumerate()
                .flat_map(|(party, p)| p.slots.iter().map(move |a| (party, a)))
                .collect::<Vec<_>>();
            if rows.len() != originals.len() || rows.len() != state.actors.len() {
                return Err("无法预测: qualification target status set incomplete".into());
            }
            let mut targets = BTreeMap::new();
            for (row, (party, original)) in rows.iter().zip(originals) {
                fields(
                    row,
                    &[
                        "address",
                        "party",
                        "guid",
                        "formation",
                        "mode",
                        "status_head",
                        "status_size",
                        "status_keys",
                        "has_any_stat_bits",
                        "class_qualification",
                        "class_references",
                    ],
                )?;
                let original = original
                    .as_ref()
                    .ok_or("无法预测: qualification null target status actor")?;
                let key = ActorKey {
                    side: if party == 0 {
                        Side::Heroes
                    } else {
                        Side::Monsters
                    },
                    guid: uint(row, "guid")?,
                };
                let actor = state
                    .actors
                    .iter()
                    .find(|a| a.key == key)
                    .ok_or("无法预测: qualification target identity absent")?;
                let values = array(row, "status_keys", 64)?;
                if let Some(classes) = &mut target_classes {
                    let value = &row["class_qualification"];
                    fields(
                        value,
                        &[
                            "address",
                            "kind",
                            "prefix_hex",
                            "mode_vector_hex",
                            "mode_rows_hex",
                            "monster_friendly_raw",
                        ],
                    )?;
                    if uint(value, "kind")? != if original.is_hero { 1 } else { 2 } {
                        return Err("无法预测: class qualification actor kind differs".into());
                    }
                    let friendly = if original.is_hero {
                        if !value
                            .get("monster_friendly_raw")
                            .is_some_and(Value::is_null)
                        {
                            return Err("无法预测: Hero class friendship input differs".into());
                        }
                        None
                    } else {
                        Some(
                            u8::try_from(uint(value, "monster_friendly_raw")?)
                                .map_err(|_| "无法预测: class friendship byte type")?,
                        )
                    };
                    let rows = array(value, "mode_rows_hex", 64)?
                        .iter()
                        .map(|r| hex(r.as_str().ok_or("无法预测: class mode raw row type")?, 0x90))
                        .collect::<Result<Vec<_>, String>>()?;
                    let class = crate::class_qualification::Class::from_raw(
                        address(text(value, "address")?)?,
                        original.is_hero,
                        hex(text(value, "prefix_hex")?, 0x88)?,
                        hex(text(value, "mode_vector_hex")?, 24)?,
                        rows,
                        friendly,
                    )?;
                    if class.id()? != actor.class {
                        return Err("无法预测: class qualification source identity differs".into());
                    }
                    classes.insert(key, class);
                } else if row.get("class_qualification").is_some()
                    || row.get("class_references").is_some()
                {
                    return Err("无法预测: class input in older qualification schema".into());
                }
                if let Some(bits) = &mut target_any_bits {
                    bits.insert(key, uint(row, "has_any_stat_bits")?);
                } else if row.get("has_any_stat_bits").is_some() {
                    return Err("无法预测: HasAny stat in older qualification schema".into());
                }
                if uint(row, "party")? as usize != party
                    || original.guid != key.guid
                    || address(text(row, "address")?)? != original.address
                    || uint(row, "formation")? != original.formation_mask
                    || uint(row, "formation")? != actor.formation_mask
                    || state.properties.value(
                        &actor.document,
                        &format!("{}/current_mode_id", actor.actor_path),
                    )? != &crate::native_schema::Value::Uint32(uint(row, "mode")?)
                    || address(text(row, "status_head")?)? == 0
                    || uint(row, "status_size")? as usize != values.len()
                {
                    return Err(
                        "无法预测: qualification target status identity/complete size differs"
                            .into(),
                    );
                }
                let mut keys = BTreeSet::new();
                let mut last = None;
                for value in values {
                    let key: i32 = value
                        .as_i64()
                        .and_then(|n| n.try_into().ok())
                        .ok_or("无法预测: qualification target status key type")?;
                    if last.is_some_and(|n| n >= key) {
                        return Err(
                            "无法预测: qualification target status signed order/duplicate".into(),
                        );
                    }
                    keys.insert(key);
                    last = Some(key);
                }
                if targets.insert(key, keys).is_some() {
                    return Err("无法预测: qualification duplicate target status actor".into());
                }
            }
            Some(targets)
        } else {
            None
        };
        let ui = if schema >= 6 {
            let value = &v["ui_candidate"];
            fields(
                value,
                &[
                    "input_schema",
                    "input_bytes",
                    "captured",
                    "private_root_restored",
                    "private_code_prepared",
                    "parent_code_unchanged",
                    "prepared_before_boundary",
                    "preparation_error",
                    "owner_pid",
                    "parent_pid",
                    "patch_lifetime",
                    "exception",
                    "input_hex",
                    "after_hex",
                    "references",
                    "controls",
                ],
            )?;
            if uint(value, "input_schema")? != 1
                || uint(value, "input_bytes")? as usize != crate::ui_qualification::INPUT_BYTES
                || uint(value, "preparation_error")? != 0
                || uint(value, "exception")? != 0
                || uint(value, "parent_pid")? != id.parent_pid
                || uint(value, "owner_pid")? == 0
                || uint(value, "owner_pid")? == id.parent_pid
            {
                return Err("无法预测: UI capture identity/schema differs".into());
            }
            for name in [
                "captured",
                "private_root_restored",
                "private_code_prepared",
                "parent_code_unchanged",
                "prepared_before_boundary",
            ] {
                if value[name] != true {
                    return Err(format!("无法预测: UI capture proof {name} absent"));
                }
            }
            let raw = hex(
                text(value, "input_hex")?,
                crate::ui_qualification::INPUT_BYTES,
            )?;
            if raw
                != hex(
                    text(value, "after_hex")?,
                    crate::ui_qualification::INPUT_BYTES,
                )?
            {
                return Err("无法预测: UI input changed during native query".into());
            }
            let ui = crate::ui_qualification::Input::decode(raw)?;
            let current = runtime
                .queue
                .get(runtime.cursor as usize)
                .and_then(|q| q.actor.as_ref())
                .ok_or("无法预测: UI decision actor absent")?;
            let originals = runtime
                .parties
                .iter()
                .enumerate()
                .flat_map(|(party, p)| p.slots.iter().map(move |a| (party, a)))
                .collect::<Vec<_>>();
            if ui.root() != runtime.root
                || ui.phase() != state.context.phase
                || ui.quest_name() != state.context.quest_id
                || ui.current() != current.address
                || ui.actors().count() != originals.len()
            {
                return Err("无法预测: UI root/phase/quest/decision origin differs".into());
            }
            let classes = target_classes
                .as_ref()
                .ok_or("无法预测: UI class inputs absent")?;
            for (row, (party, original)) in ui.actors().zip(originals) {
                let original = original
                    .as_ref()
                    .ok_or("无法预测: UI null original actor")?;
                let key = row.key();
                let actor = state
                    .actors
                    .iter()
                    .find(|a| a.key == key)
                    .ok_or("无法预测: UI actor identity absent")?;
                let property = |name: &str| {
                    state
                        .properties
                        .value(&actor.document, &format!("{}/{name}", actor.actor_path))
                };
                if key.side
                    != (if party == 0 {
                        Side::Heroes
                    } else {
                        Side::Monsters
                    })
                    || key.guid != original.guid
                    || row.address() != original.address
                    || row.is_hero() != original.is_hero
                    || row.hp_bits() != original.hp.bits
                    || classes
                        .get(&key)
                        .is_none_or(|c| c.address() != row.definition())
                    || !matches!(property("current_hp")?,crate::native_schema::Value::Float32{bits,..} if *bits==row.hp_bits())
                    || property("controlling_actor_guid")?
                        != &crate::native_schema::Value::Uint32(row.control_guid())
                    || property("controlling_duration")?
                        != &crate::native_schema::Value::Uint32(row.control_duration())
                    || (original.is_hero
                        && (original.skill_rank_override != Some(u32::from(row.override_raw()))
                            || heroes
                                .get(&key)
                                .is_none_or(|h| h.override_raw != u32::from(row.override_raw()))))
                {
                    return Err("无法预测: UI actor/HP/control/class fields differ".into());
                }
            }
            Some(ui)
        } else {
            None
        };
        let pass_dispatch = if schema >= 7 {
            let proof = &v["pass_dispatch_candidate"];
            fields(
                proof,
                &[
                    "scope", "attempted", "prepared_before_boundary", "captured",
                    "root_restored", "parent_code_unchanged", "input_unchanged",
                    "owner_pid", "parent_pid", "error", "unexpected_calls",
                    "inherited_move_thunk", "callback_slot", "widget_begin", "widget_end",
                    "actual", "controls",
                ],
            )?;
            for name in [
                "attempted", "prepared_before_boundary", "captured", "root_restored",
                "parent_code_unchanged", "input_unchanged",
            ] {
                if proof[name] != true {
                    return Err(format!("无法预测: pass dispatch capture proof {name} absent"));
                }
            }
            if uint(proof, "parent_pid")? != id.parent_pid
                || uint(proof, "owner_pid")? != uint(&v["ui_candidate"], "owner_pid")?
                || uint(proof, "error")? != 0
                || uint(proof, "unexpected_calls")? != 0
                || address(text(proof, "inherited_move_thunk")?)? == 0
            {
                return Err("无法预测: pass dispatch capture identity differs".into());
            }
            let (begin, end, slot) = (
                address(text(proof, "widget_begin")?)?,
                address(text(proof, "widget_end")?)?,
                address(text(proof, "callback_slot")?)?,
            );
            let bytes = end.checked_sub(begin)
                .ok_or("无法预测: pass dispatch widget vector inverted")?;
            if begin == 0 || bytes == 0 || bytes % 0x108 != 0 || bytes / 0x108 > 4096
                || slot < begin || slot >= end || (slot - begin) % 0x108 != 0
            {
                return Err("无法预测: pass dispatch widget source differs".into());
            }
            let row = &proof["actual"];
            fields(
                row,
                &[
                    "name", "callback_raw_hex", "selected_before", "formation", "selected_after",
                    "root", "selected", "display", "moves", "resets", "battle_argument",
                    "actor_argument", "reset_argument", "destination", "reset_flag", "exception",
                ],
            )?;
            // Only direct pre-call fields enter the model. The callback bytes
            // contain the ORIGINAL cached gate, so they and every observed
            // dispatch/after-index field are deliberately comparator-only.
            let context = crate::pass_dispatch::Context {
                root: address(text(row, "root")?)?,
                selected: address(text(row, "selected")?)?,
                display: address(text(row, "display")?)?,
                selected_index: uint(row, "selected_before")?,
                formation_mask: uint(row, "formation")?,
            };
            let ui = ui.as_ref().ok_or("无法预测: pass dispatch UI inputs absent")?;
            let (party, original) = runtime.parties.iter().enumerate()
                .flat_map(|(party, p)| p.slots.iter().filter_map(move |a| a.as_ref().map(|a| (party, a))))
                .find(|(_, a)| a.address == context.selected)
                .ok_or("无法预测: pass dispatch selected actor absent from original party")?;
            let key = ActorKey {
                side: if party == 0 { Side::Heroes } else { Side::Monsters },
                guid: original.guid,
            };
            if context.root != ui.root() || context.root != runtime.root
                || context.selected != ui.selected() || context.display != ui.display()
                || context.selected_index != ui.selected_index()
                || context.formation_mask != original.formation_mask
                || state.actors.iter().find(|a| a.key == key)
                    .is_none_or(|a| a.formation_mask != context.formation_mask)
            {
                return Err("无法预测: pass dispatch/UI/formation origin differs".into());
            }
            Some(crate::pass_dispatch::Input::new(context, key))
        } else {
            None
        };
        let input = Input {
            parent_pid: id.parent_pid,
            process_birth: id.process_birth.into(),
            probe_sequence: id.sequence,
            source_sha256: id.source_sha256.into(),
            heroes,
            skill_use_raw,
            targets,
            target_any_bits,
            target_classes,
            ui,
            pass_dispatch,
        };
        Self::snapshot(input, state)
    }
    fn snapshot(input: Input, state: &BattleState) -> Result<Self, String> {
        Ok(Self {
            input,
            properties: state.properties.clone(),
            actors: state.actors.clone(),
            party: state.party.clone(),
            queue: state.queue.clone(),
            context: state.context.clone(),
            seeds: state.rng.snapshot(),
            messages: state.rng.message_count(),
            sources: state
                .game_sources
                .clone()
                .ok_or("无法预测: qualification source generation absent")?,
            input_context: state.input_context.clone(),
            runtime: state.source_runtime.clone(),
            upgrades: state.source_upgrades.clone(),
        })
    }
    pub fn input(&self) -> &Input {
        &self.input
    }
    /// A deliberately narrow immutable-definition witness, not a fresh
    /// qualification and not a rebind. Native Skill HP range is class/rank/
    /// mode data. Dynamic HP/status/limit/UI/target facts stay inaccessible
    /// after mutation and at_state retains every existing freshness check.
    pub(crate) fn original_zero_heal_range(&self,state:&BattleState,key:ActorKey,skill:&str)->Result<bool,String>{
        let old=self.actors.iter().find(|a|a.key==key).ok_or("无法预测: static Skill original actor absent")?;
        let now=state.actors.iter().find(|a|a.key==key).ok_or("无法预测: static Skill actor absent")?;
        // Legitimate Party movement changes only snapshot_index and its Arc.
        // Compare every training/definition field; this does not rebind any
        // dynamic qualification, rank position, HP or target predicate.
        let same_hero=match (&old.hero,&now.hero){(Some(a),Some(b))=>a.guid==b.guid&&a.class==b.class&&a.name==b.name
            &&a.weapon_rank==b.weapon_rank&&a.armour_rank==b.armour_rank&&a.definition==b.definition&&a.native_riposte==b.native_riposte
            &&a.skills.len()==b.skills.len()&&a.skills.iter().zip(&b.skills).all(|(x,y)|x.id==y.id&&x.serialized_placeholder==y.serialized_placeholder&&x.trained_rank==y.trained_rank),_=>false};
        if key.side!=Side::Heroes||old.class!=now.class||!Arc::ptr_eq(&old.definition,&now.definition)||!same_hero
            ||old.hero_skill_rank_override!=now.hero_skill_rank_override||!Arc::ptr_eq(&self.runtime,&state.source_runtime)
            ||!Arc::ptr_eq(&self.upgrades,&state.source_upgrades)
            ||state.game_sources.as_ref().is_none_or(|s|!Arc::ptr_eq(&self.sources,s))
            ||self.context.game_mode!=state.context.game_mode||self.context.loaded_singleplayer_content!=state.context.loaded_singleplayer_content
            ||self.properties.value(&old.document,&format!("{}/current_mode_id",old.actor_path))?
                !=state.properties.value(&now.document,&format!("{}/current_mode_id",now.actor_path))? {
            return Err("无法预测: static Skill definition/rank/mode/source changed".into());
        }
        let row=self.input.heroes.get(&key).and_then(|h|h.skills.get(skill)).ok_or("无法预测: original static Skill range absent")?;
        Ok(row.raw.get(0x364..0x36c)==Some(&[0u8;8]))
    }
    /// DECISIONS3.10 development input only. Original qualification queries
    /// were proved RNG-free. Validate their entire original binding first,
    /// then replace exactly these two stream states on a clone. No outcome,
    /// expected trace, native afterstate or stale mutated state is accepted.
    pub fn development_seeded_state(
        &self,
        state: &BattleState,
        rules: u32,
        battle: u32,
    ) -> Result<BattleState, String> {
        self.at_state(state)?;
        if !(1..=2_147_483_646).contains(&rules)
            || !(1..=2_147_483_646).contains(&battle)
            || state.rng.message_count() != 0
        {
            return Err("无法预测: development seeds require an untouched original before-state".into());
        }
        let mut states = state.rng.snapshot();
        if !states.contains_key("Rules") || !states.contains_key("Battle") {
            return Err("无法预测: development seed streams absent".into());
        }
        states.insert("Rules".into(), rules);
        states.insert("Battle".into(), battle);
        let mut next = state.clone();
        next.rng = dd_rng_exact::trace::TracedStreams::from_states(states)?;
        next.qualification = Some(Arc::new(Self::snapshot(self.input.clone(), &next)?));
        Ok(next)
    }
    pub(crate) fn with_private_before(
        &self,state:&BattleState,private:crate::private010::State,
    )->Result<BattleState,String>{
        self.at_state(state)?;
        if state.rng.message_count()!=0{return Err("无法预测: private before requires untouched input".into())}
        let mut next=state.clone();next.input_context.private010=Some(private);
        next.qualification=Some(Arc::new(Self::snapshot(self.input.clone(),&next)?));
        Ok(next)
    }
    pub(crate) fn route_definitions(&self, state: &BattleState) -> Result<&Input, String> {
        if !Arc::ptr_eq(&self.runtime, &state.source_runtime)
            || !Arc::ptr_eq(&self.upgrades, &state.source_upgrades)
            || state.game_sources.as_ref().is_none_or(|s| !Arc::ptr_eq(&self.sources, s))
            || self.context.game_mode != state.context.game_mode
            || self.context.loaded_singleplayer_content != state.context.loaded_singleplayer_content
            || state.actors.iter().filter(|a| a.key.side == Side::Heroes).any(|a| {
                !self.actors.iter().any(|old| old.key == a.key && Arc::ptr_eq(&old.definition, &a.definition))
            })
        {
            return Err("预测路线的原版定义来源发生变化".into());
        }
        Ok(&self.input)
    }

    pub(crate) fn route_class(&self, actor: &Actor) -> Option<&crate::class_qualification::Class> {
        self.actors.iter().any(|a| a.key == actor.key && a.class == actor.class)
            .then(|| self.input.target_classes.as_ref()?.get(&actor.key)).flatten()
    }

    pub fn at_state(&self, state: &BattleState) -> Result<&Input, String> {
        if !self.properties.same_storage(&state.properties)
            || !Arc::ptr_eq(&self.actors, &state.actors)
            || !Arc::ptr_eq(&self.party, &state.party)
            || self.queue != state.queue
            || self.context != state.context
            || self.messages != state.rng.message_count()
            || self.seeds != state.rng.snapshot()
            || self.input_context != state.input_context
            || !Arc::ptr_eq(&self.runtime, &state.source_runtime)
            || !Arc::ptr_eq(&self.upgrades, &state.source_upgrades)
            || state
                .game_sources
                .as_ref()
                .is_none_or(|s| !Arc::ptr_eq(&self.sources, s))
        {
            return Err(
                "无法预测: stale qualification inputs after state/context/random mutation".into(),
            );
        }
        Ok(&self.input)
    }
}
