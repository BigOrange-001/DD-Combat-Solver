//! Original hash-bound build configuration; no action outcome is an input.
use serde::Deserialize;
use std::collections::BTreeMap;

fn history_modifier(rows: &[dd_data::combat::HistoryRow], crit: bool, count: u32) -> f32 {
    let mut result = 0.0;
    for row in rows {
        let threshold = if crit { row.crit_count } else { row.dodge_count };
        if count < threshold.unwrap_or(0) { break; }
        result = row.modifier;
    }
    result
}

#[test]
fn history_tables_keep_source_order_and_empty_overrides() {
    let rows: Vec<dd_data::combat::HistoryRow> = serde_json::from_str(r#"[
        {"m_ConsecutiveMonsterCritCount":1,"m_Modifier":-0.03},
        {"m_ConsecutiveMonsterCritCount":4,"m_Modifier":-0.08},
        {"m_ConsecutiveMonsterCritCount":2,"m_Modifier":-0.05}
    ]"#).unwrap();
    assert_eq!(history_modifier(&[], true, 5), 0.0);
    assert_eq!(history_modifier(&rows, true, 2), -0.03);
    assert_eq!(history_modifier(&rows, true, 4), -0.05);
}
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeStressPolicy {
    exe_sha256:String,index:u32,name:String,flags:u32,stress_initializer_sha256:String,
    writer_rva:u32,writer_bytes:String,
}
pub(crate) fn require_mode_stress_policy()->Result<(),String>{
    let p:ModeStressPolicy=serde_json::from_str(include_str!("../schema/mode-stress-28063.json"))
        .map_err(|e|e.to_string())?;
    if p.exe_sha256!=crate::native_schema::Schema::registered()?.exe_sha256
        || p.index!=12 || p.name!="mode" || p.flags!=0x01010101 || p.writer_rva!=0xab981
        || p.writer_bytes!="c705e913a00201010101"
        || p.stress_initializer_sha256!="24903e9c6e38af130ac50c49af2568b6dd60a12b8eb19da70cd5656a994896b4" {
        return Err("无法预测: original mode stress source policy differs".into());
    }
    Ok(())
}
#[derive(Debug, Clone, Deserialize)]
pub struct HealSource {
    pub index: usize,
    pub name: String,
    pub critical_chance_bits: u32,
    pub critical_multiplier_bits: Vec<u32>,
    pub flag_0x60: u8,
}
#[derive(Debug, Deserialize)]
pub struct Threshold {
    pub threshold: u32,
    pub amount_bits: u32,
}
#[derive(Debug, Deserialize)]
pub struct Resistance {
    pub index: usize,
    pub name: String,
    pub minimum_bits: u32,
    pub maximum_bits: u32,
    pub override_minimum_bits: u32,
    pub override_maximum_bits: u32,
    pub per_resolve_bits: u32,
    pub resolve_bonus_bits: Vec<u32>,
}
#[derive(Debug, Deserialize)]
pub struct DeathblowPolicy {
    pub exe_sha256: String,
    pub force_hero_deathblow: bool,
    pub ignore_deathsdoor_default: bool,
    pub unmodified_deathblow_chance_bits: u32,
}
#[derive(Debug, Deserialize)]
pub struct DeathdoorEntryPolicy {
    pub exe_sha256: String,
    pub enter_effects_default_len: u32,
    pub enter_effect_round_cooldown_default: u32,
    pub stress_source_flags: BTreeMap<String, u32>,
}
#[derive(Debug, Deserialize)]
pub struct Config {
    pub exe_sha256: String,
    pub healing: Vec<HealSource>,
    pub history: BTreeMap<String, Vec<Threshold>>,
    pub resistance: Vec<Resistance>,
    pub riposte_gate: BTreeMap<String, [u32; 2]>,
    pub riposte_duration_critical_multiplier: bool,
    pub deathblow_policy: DeathblowPolicy,
    pub deathdoor_entry_policy: DeathdoorEntryPolicy,
}
impl Config {
    pub fn registered() -> Result<&'static Self, String> {
        static DATA: std::sync::OnceLock<Result<Config, String>> = std::sync::OnceLock::new();
        DATA.get_or_init(Self::load).as_ref().map_err(Clone::clone)
    }
    fn load() -> Result<Self, String> {
        let c: Self = serde_json::from_str(include_str!("../schema/combat-config-28063.json"))
            .map_err(|e| e.to_string())?;
        if c.exe_sha256 != crate::native_schema::Schema::registered()?.exe_sha256
            || c.healing.len() != 13
            || c.resistance.len() != 8
            || c.riposte_gate.len() != 2
        {
            return Err("无法预测: native combat configuration build mismatch".into());
        }
        if c.deathblow_policy.exe_sha256 != c.exe_sha256
            || c.deathblow_policy.force_hero_deathblow
            || c.deathblow_policy.ignore_deathsdoor_default
            || c.deathblow_policy.unmodified_deathblow_chance_bits != 0
        {
            return Err("无法预测: original Death-blow compiled policy not registered".into());
        }
        let entry = &c.deathdoor_entry_policy;
        if entry.exe_sha256 != c.exe_sha256
            || entry.enter_effects_default_len != 0
            || entry.enter_effect_round_cooldown_default != 0
            || entry.stress_source_flags.len() != 3
            || ["effect", "monster_crit", "deaths_door"]
                .iter()
                .any(|n| entry.stress_source_flags.get(*n) != Some(&0x01010101))
        {
            return Err("无法预测: original Death-door entry policy not registered".into());
        }
        for name in ["riposte_on_hit_chance", "riposte_on_miss_chance"] {
            let bounds = c
                .riposte_gate
                .get(name)
                .ok_or("missing original Riposte stat bounds")?;
            if bounds.iter().any(|b| !f32::from_bits(*b).is_finite())
                || f32::from_bits(bounds[0]) > f32::from_bits(bounds[1])
            {
                return Err("invalid original Riposte stat bounds".into());
            }
        }
        for (i, h) in c.healing.iter().enumerate() {
            let chance = f32::from_bits(h.critical_chance_bits);
            if h.index != i
                || h.flag_0x60 > 1
                || !(0.0..=1.0).contains(&chance)
                || h.critical_multiplier_bits
                    .iter()
                    .any(|b| !f32::from_bits(*b).is_finite() || f32::from_bits(*b) < 1.0)
            {
                return Err("无法预测: invalid native heal configuration".into());
            }
        }
        for rows in c.history.values() {
            if rows.windows(2).any(|r| r[0].threshold >= r[1].threshold)
                || rows
                    .iter()
                    .any(|r| !f32::from_bits(r.amount_bits).is_finite())
            {
                return Err("无法预测: invalid native history threshold table".into());
            }
        }
        for (i, r) in c.resistance.iter().enumerate() {
            if r.index != i
                || [
                    r.minimum_bits,
                    r.maximum_bits,
                    r.override_minimum_bits,
                    r.override_maximum_bits,
                    r.per_resolve_bits,
                ]
                .iter()
                .chain(&r.resolve_bonus_bits)
                .any(|b| !f32::from_bits(*b).is_finite())
                || f32::from_bits(r.minimum_bits) > f32::from_bits(r.maximum_bits)
                || f32::from_bits(r.override_minimum_bits) > f32::from_bits(r.override_maximum_bits)
            {
                return Err("无法预测: invalid original resistance table".into());
            }
        }
        Ok(c)
    }
    pub fn combat_history(&self, rules: &dd_data::combat::Rules, name: &str, count: u32) -> Result<f32, String> {
        let crit = name == "consecutive_monster_crits";
        let custom = match name {
            "consecutive_monster_crits" => &rules.monster_crit_history,
            "consecutive_monster_dodges" => &rules.monster_dodge_history,
            _ => return Err("invalid combat history counter".into()),
        };
        // Missing keeps the executable defaults. An explicit [] clears the table.
        if let Some(rows) = custom {
            return Ok(history_modifier(rows, crit, count));
        }
        self.history(name, count)
    }
    pub fn history(&self, name: &str, count: u32) -> Result<f32, String> {
        let mut result = 0.0f32;
        for row in self
            .history
            .get(name)
            .ok_or("无法预测: missing native history table")?
        {
            if count >= row.threshold {
                result = f32::from_bits(row.amount_bits);
            }
        }
        Ok(result)
    }
    pub fn heal(&self, name: &str) -> Result<&HealSource, String> {
        self.healing
            .iter()
            .find(|h| h.name == name)
            .ok_or("无法预测: unknown native healing source".into())
    }
    pub(crate) fn steam_heal(&self, name: &str) -> Result<&HealSource, String> {
        // Steam 28385 appends two single-player sources to the original thirteen.
        static EXTRA: std::sync::OnceLock<[HealSource; 2]> = std::sync::OnceLock::new();
        let extra = EXTRA.get_or_init(|| [(13, "flashback"), (14, "damage_heal")].map(|(index, name)| HealSource {
            index, name: name.into(), critical_chance_bits: 0, critical_multiplier_bits: Vec::new(), flag_0x60: 1,
        }));
        extra.iter().find(|row| row.name == name).map_or_else(|| self.heal(name), Ok)
    }

    pub fn resistance(&self, name: &str) -> Result<&Resistance, String> {
        self.resistance
            .iter()
            .find(|r| r.name == name)
            .ok_or("无法预测: unknown native resistance".into())
    }
}
