//! Candidate build28063 stat resolution. No expected trace/result is an input.
//! Every unsupported condition is an error, including on a nonzero Buff.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    combat_rolls::AttackStats,
    native_schema::Value,
};
use dd_data::{
    combat::{GameData, Skill},
    darkest::Record,
};
use serde_json::Value as Json;
use std::{cell::RefCell, collections::BTreeMap, sync::{Arc, Weak}};
use crate::memory_state::Node;

// Weak references identify persistent object versions without retaining battle states.
// Arc::make_mut changes the identity on every write while a weak reference exists.
struct BuffEntry {
    rules: Weak<ResolverData>,
    actor: Weak<Vec<Node>>,
    options: Weak<Vec<Node>>,
    runtime: Box<[Node]>,
    fallen_at_door: bool,
    recovery_rows: bool,
    equipment: Option<Weak<[crate::trinket_events::EquippedBuff]>>,
    class: String,
    hero: bool,
    settlement: bool,
    value: Arc<[Buff]>,
}
// HP, stress and position writes replace the actor block but normally leave
// its serialized Buff rows untouched. Weak handles prevent address reuse
// without pinning any battle state. A collision is always a cache miss.
struct SerializedBuff {
    rules: Weak<ResolverData>,
    row: Weak<crate::memory_state::NodeData>,
    value: Buff,
}
const BUFF_SLOTS: usize = 128;
thread_local! {
    static BUFF_CACHE: RefCell<Vec<BuffEntry>> = const { RefCell::new(Vec::new()) };
    static BUFF_ROWS: RefCell<[Option<SerializedBuff>; BUFF_SLOTS]> =
        const { RefCell::new([const { None }; BUFF_SLOTS]) };
}

fn runtime_stat_buff(row: &Node) -> bool {
    crate::raid_modifier011::is_modifier_row(row) || crate::captor011::is_companion_row(row)
        || matches!(row.at("source").and_then(Node::value), Ok(Value::Uint32(18 | 19)))
}

fn area_rule(state: &BattleState, rule: &str) -> Result<bool, String> {
    let kind = state.input_context.combat_area_kind
        .ok_or_else(|| format!("无法预测: current combat area missing for {rule}"))?;
    Ok(kind == u32::from(rule == "in_corridor"))
}

fn walking_backwards(state: &BattleState) -> Result<bool, String> {
    state.input_context.combat_party_walking_backwards
        .ok_or_else(|| "无法预测: walking_backwards requires native party motion".into())
}

fn camp_rule(state: &BattleState) -> Result<bool, String> {
    // The original predicate reads Camp::phase for a valid raid area.
    match state.properties.value("persist.raid.json", "/base_root/camp/phase") {
        Ok(Value::Uint32(0)) => Ok(false),
        Ok(Value::Uint32(_)) if state.steam_qualification.is_some()
            && state.input_context.combat_area_kind.is_some() => Ok(true),
        _ => Err("无法预测: in_camp requires the captured raid area and camp phase".into()),
    }
}

fn string<'a>(state: &'a BattleState, actor: &Actor, path: &str) -> Result<&'a str, String> {
    match state.properties.value_under(&actor.document, &actor.path, path)? {
        Value::String(s) => Ok(s),
        _ => Err(format!("无法预测: expected native string {path}")),
    }
}
fn uint(state: &BattleState, actor: &Actor, path: &str) -> Result<u32, String> {
    match state.properties.value_under(&actor.document, &actor.path, path)? {
        Value::Uint32(n) => Ok(*n),
        _ => Err(format!("无法预测: expected native uint32 {path}")),
    }
}
fn boolean(state: &BattleState, actor: &Actor, path: &str) -> Result<bool, String> {
    match state.properties.value_under(&actor.document, &actor.path, path)? {
        Value::Bool(b) => Ok(*b),
        _ => Err(format!("无法预测: expected native bool {path}")),
    }
}
fn float(state: &BattleState, actor: &Actor, path: &str) -> Result<f32, String> {
    state.properties.float_under(&actor.document, &actor.path, path)
}
fn json_string<'a>(v: &'a Json, key: &str) -> Result<&'a str, String> {
    v[key]
        .as_str()
        .ok_or_else(|| format!("无法预测: missing original Buff {key}"))
}
fn json_float(v: &Json, key: &str) -> Result<f32, String> {
    let n = v[key]
        .as_f64()
        .ok_or_else(|| format!("无法预测: missing original numeric {key}"))? as f32;
    if !n.is_finite() {
        return Err("无法预测: non-finite original data".into());
    }
    Ok(n)
}
fn number(r: &Record, name: &str, index: usize) -> Result<f32, String> {
    let text = &r
        .param(name)
        .and_then(|p| p.values.get(index))
        .ok_or_else(|| format!("无法预测: original .{name} missing"))?
        .text;
    crate::native_number::darkest(text)
}

// Start with zero resistance in all eight class slots and
// overwrite only present .<kind>_resist values, including explicit zero.
fn monster_base_resistance(stats: &Record, kind: &str, steam: bool) -> Result<f32, String> {
    let field = format!("{kind}_resist");
    if steam && stats.param(&field).is_none() {
        return Ok(0.0);
    }
    number(stats, &field, 0)
}

// Check the outgoing target before applying is_false_rule.
// Rules 1/14 have the same prerequisite in the Hero/Monster virtuals
// for outgoing effects. Rule 45 reads the incoming actor.
fn needs_outgoing_target(rule: &str) -> bool {
    matches!(rule, "monsterSize" | "monsterType" | "actorStatus" | "target_in_rank" | "actor_base_class" | "target_is_vampire"
        | "target_is_guarded" | "target_is_stealthed" | "target_is_guarding"
        | "target_hpbelow" | "target_hpabove" | "target_is_burning" | "is_target_corpse")
}

#[cfg(test)]
mod resistance_cases {
    use super::{monster_base_resistance, needs_outgoing_target};

    #[test]
    fn omitted_monster_slots_and_explicit_values() {
        let row = dd_data::darkest::parse_str("stats: .stun_resist 0.5 .trap_resist 0").records.remove(0);
        assert_eq!(monster_base_resistance(&row, "stun", true).unwrap(), 0.5);
        for kind in ["trap", "disease", "death_blow"] {
            assert_eq!(monster_base_resistance(&row, kind, true).unwrap(), 0.0);
        }
        assert!(monster_base_resistance(&row, "disease", false).is_err());
    }

    #[test]
    fn receiving_a_hit_does_not_supply_an_outgoing_target() {
        for rule in ["actor_base_class", "target_hpbelow", "monsterType", "actorStatus"] {
            assert!(needs_outgoing_target(rule));
        }
        for rule in ["attacking_monster_type", "skill", "hpbelow", "is_actor_status"] {
            assert!(!needs_outgoing_target(rule));
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Buff(Arc<BuffData>);
impl std::ops::Deref for Buff {
    type Target = BuffData;
    fn deref(&self) -> &BuffData {
        &self.0
    }
}
#[derive(Debug, PartialEq)]
struct BuffData {
    id: String,
    stat: String,
    sub: String,
    riposte_source: bool,
    additional_effects: Option<Arc<[(&'static str, Vec<String>)]>>,
    amount: f32,
    rule: String,
    invert: bool,
    text: String,
    threshold: f32,
}
// Buff trigger categories. The slots between 5 and 7 are
// not part of this dispatcher (6 belongs to the on-kill callback).
use dd_data::mechanics::Activation;

impl Buff {
    fn original(raw: &Json) -> Result<Self, String> {
        if !raw.is_object() {
            return Err("无法预测: ambiguous original Buff definition".into());
        }
        let mut additional_effects = Vec::new();
        for key in Activation::additional_effect_fields() {
            let Some(value) = raw.get(key) else { continue };
            let ids = value.as_array().ok_or("invalid Buff effect list")?
                .iter().map(|id| id.as_str().filter(|id| !id.is_empty()).map(str::to_owned).ok_or("invalid Buff effect ID"))
                .collect::<Result<Vec<_>, _>>()?;
            if !ids.is_empty() { additional_effects.push((key, ids)); }
        }
        Ok(Self(Arc::new(BuffData {
            id: json_string(raw, "id")?.into(),
            stat: json_string(raw, "stat_type")?.into(),
            sub: json_string(raw, "stat_sub_type")?.into(),
            riposte_source: false,
            additional_effects: (!additional_effects.is_empty()).then(|| Arc::from(additional_effects)),
            amount: json_float(raw, "amount")?,
            rule: json_string(raw, "rule_type")?.into(),
            invert: raw
                .get("is_false_rule")
                .map(|v| v.as_bool().ok_or("invalid original false-rule flag"))
                .transpose()?
                .unwrap_or(false),
            text: raw
                .get("rule_data")
                .and_then(|v| v.get("string"))
                .map(|v| v.as_str().ok_or("invalid Buff rule string"))
                .transpose()?
                .unwrap_or("")
                .into(),
            threshold: raw
                .get("rule_data")
                .and_then(|v| v.get("float"))
                .map(|v| v.as_f64().ok_or("invalid Buff rule number"))
                .transpose()?
                .unwrap_or(0.0) as f32,
        })))
    }
}
pub struct Resolver<'a> {
    pub game: &'a GameData,
    riposte_actor: Option<ActorKey>,
    data: std::sync::Arc<ResolverData>,
}

// Bound the combined Buff multiplier, before light
// and the level penalty. Round only the final pressure for this call.
fn pressure_amount(raw: f32, factor: f32, low: f32, high: f32, penalty: f32, light: f32) -> f32 {
    let first = factor.clamp(low, high) * raw;
    (first * ((penalty + 1.0) + light)).round()
}

fn deathblow_gate(global: f32, attacker: f32, resistance: f32) -> Result<f32, String> {
    // The negative-value diagnostic rejoins the comparison.
    // Even a threshold outside [0,1] still consumes a uniform sample.
    let chance = (global + attacker) - resistance;
    if !chance.is_finite() {
        return Err("无法预测: non-finite Death-blow threshold".into());
    }
    Ok(chance)
}

#[cfg(test)]
#[test]
fn deathblow_preserves_extreme_thresholds_and_native_cancellation() {
    assert_eq!(deathblow_gate(1.0, -2.0, 0.75).unwrap(), -1.75);
    assert_eq!(deathblow_gate(1.0, 1.0, 0.75).unwrap(), 1.25);
    assert_eq!(deathblow_gate(0.1, 0.67, 0.67).unwrap(), (0.1_f32 + 0.67) - 0.67);
}

#[cfg(test)]
#[test]
fn pressure_limits_the_buffs_before_environment_and_rounding() {
    assert_eq!(pressure_amount(2.0, 5.0, 0.2, 2.0, 0.5, 0.25), 7.0);
    assert_eq!(pressure_amount(10.0, -1.0, 0.2, 3.0, 0.0, 0.25), 3.0);
    assert_eq!(pressure_amount(0.5, 1.0, 0.2, 3.0, 0.0, 0.0), 1.0);
}
thread_local! {
    static LAST_RESOLVER: std::cell::RefCell<Option<(std::sync::Weak<GameData>, std::sync::Weak<ResolverData>)>> = const { std::cell::RefCell::new(None) };
}
struct ResolverData {
    has_turn_effects: bool,
    darkness: std::sync::OnceLock<Result<dd_data::lighting::Darkness, String>>,
    quirks: BTreeMap<String, Json>,
    quirk_buffs: BTreeMap<String, Result<Vec<Buff>, String>>,
    trinket_buffs: BTreeMap<String, Result<Vec<Buff>, String>>,
    set_trinkets: std::collections::BTreeSet<String>,
    enums: Json,
    buffs: BTreeMap<String, Result<Buff, String>>,
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct HealingStats {
    pub maximum_hp: f32,
    pub percent: f32,
    pub flat: f32,
    pub can_crit: bool,
    #[serde(skip)]
    pub(crate) received_flat: f32,
    #[serde(skip)]
    pub(crate) critical_add: f32,
    #[serde(skip)]
    pub(crate) critical_multiplier: f32,
    pub source: String,
}
impl<'a> Resolver<'a> {
    pub(crate) fn quirk_definition(&self, id: &str) -> Result<&Json, String> {
        dd_data::library::unique_json(&self.data.quirks, id, "native Hero quirk")
    }
    pub(crate) fn route_rank_overrides(
        &self,
        state: &BattleState,
        actor: &Actor,
    ) -> Result<crate::legal_actions::RankOverrides, String> {
        let mut ranks = crate::legal_actions::RankOverrides::from_complete_buff_ids(Some(&[]));
        for buff in self.buffs(state, actor)?.iter() {
            // The resolver adds native:<guid>: to serialized Buff IDs.
            let id = buff.id.strip_prefix("native:").and_then(|id| id.split_once(':'))
                .map_or(buff.id.as_str(), |(_, id)| id);
            ranks.observe_id(id);
        }
        if let Some(rows) = state.live_runtime_buffs.get(&actor.key) {
            for row in rows {
                let Value::String(id) = row.at("id")?.value()? else {
                    return Err("无法预测: runtime Buff id is not a string".into());
                };
                ranks.observe_id(id);
            }
        }
        Ok(ranks)
    }
    pub(crate) fn has_buff_stat(
        &self,
        state: &BattleState,
        actor: &Actor,
        stat: &str,
    ) -> Result<bool, String> {
        //4b2570 tests only the registered stat type, even for amount0 or an
        //inactive condition. This must not use status("poisoned")'s amount>0.
        Ok(self.buffs(state, actor)?.iter().any(|b| b.stat == stat))
    }
    pub(crate) fn monster_effect_healing(
        &self,
        state: &BattleState,
        performer: &Actor,
        target: &Actor,
        skill: &Skill,
        can_crit: bool,
        source: &str,
    ) -> Result<HealingStats, String> {
        self.monster_effect_healing_context(state, target, Some((performer, skill)), can_crit, source)
    }

    pub(crate) fn damage_healing(&self, state: &BattleState, actor: &Actor) -> Result<HealingStats, String> {
        self.monster_effect_healing_context(state, actor, None, false, "damage_heal")
    }

    pub(crate) fn companion_healing(&self, state: &BattleState, actor: &Actor) -> Result<HealingStats, String> {
        self.monster_effect_healing_context(state, actor, None, true, "companion")
    }

    pub(crate) fn monster_effect_healing_context(
        &self, state: &BattleState, actor: &Actor, context: Option<(&Actor, &Skill)>, can_crit: bool, source: &str,
    ) -> Result<HealingStats, String> {
        if actor.key.side != Side::Monsters
            || actor.definition.hero
            || state.steam_qualification.is_none() && crate::shared_health::member(actor)
            || state.hp(actor.key)? <= 0.0
        {
            return Err("无法预测: effect healing outside ordinary living Monster context".into());
        }
        let buffs = self.buffs(state, actor)?;
        if !self.game.overlay.steam_28385 && buffs.iter().any(|b| {
            [
                "hp_heal_received_percent",
                "hp_heal_percent",
                "hp_heal_amount",
            ]
            .contains(&b.stat.as_str())
                && !b.sub.is_empty()
        }) {
            return Err("无法预测: source-scoped Monster healing modifier not aligned".into());
        }
        if buffs.iter().any(|b| {
            b.sub == "max_hp"
                && ["combat_stat_add", "combat_stat_multiply"].contains(&b.stat.as_str())
                && ["hpbelow", "hpabove", "target_hpbelow", "target_hpabove"]
                    .contains(&b.rule.as_str())
        }) {
            return Err("无法预测: recursive Monster healing maximum HP".into());
        }
        let received = |stat, sub| match context {
            Some((performer, skill)) => self.modifier(state, actor, performer, skill, &buffs, stat, sub),
            None => self.contextless_stat(state, actor, stat, sub),
        };
        let outgoing = |stat, sub| match context {
            Some((performer, skill)) if performer.key != actor.key =>
                self.effect_modifier(state, performer, actor, skill, stat, sub),
            _ => received(stat, sub),
        };
        let base = self.base_maximum_hp(state, actor)? + received("combat_stat_add", "max_hp")?;
        let maximum_hp = base + received("combat_stat_multiply", "max_hp")? * base;
        // A transient non-occupying summon may lower its maximum below
        // zero before a heal. Preserve the signed capacity in that case.
        if !maximum_hp.is_finite() || maximum_hp < 1.0
            && !(state.steam_qualification.is_some() && actor.definition.size == 0) {
            return Err("无法预测: Monster healing maximum HP out of range".into());
        }
        Ok(HealingStats {
            maximum_hp,
            percent: (1.0 + received("hp_heal_received_percent", source)?)
                + outgoing("hp_heal_percent", source)?,
            flat: outgoing("hp_heal_amount", source)?,
            received_flat: received("hp_heal_amount_received", source)?,
            critical_add: outgoing("heal_crit_chance_add", "")?,
            critical_multiplier: outgoing("heal_crit_chance_multiply", "")?,
            can_crit,
            source: source.into(),
        })
    }
    fn base_maximum_hp(&self, state: &BattleState, actor: &Actor) -> Result<f32, String> {
        if state.steam_qualification.is_none() || !self.game.overlay.is_new_game_plus
            || actor.key.side != Side::Monsters || actor.hero.is_some()
        {
            return Ok(actor.definition.stats.hp as f32);
        }
        let doc = self.game.monster_document_ref(&actor.class)?;
        crate::monster_spawn::steam_scaled_class_hp(self.game, doc)
    }

    /// NPC-to-NPC skill healing uses the same result construction for
    /// single recipients and Steam shared-health groups.
    pub(crate) fn monster_skill_healing(
        &self,state:&BattleState,actor:&Actor,target:&Actor,skill:&Skill,
    )->Result<HealingStats,String>{
        for unit in [actor,target] {
            if unit.key.side!=Side::Monsters || unit.definition.hero || state.hp(unit.key)?<=0.0
                || (state.steam_qualification.is_none() && !state.input_context.boss_rules()
                    && unit.definition.mechanics.boss.shared_health.is_some())
                || self.game.monster_document_ref(&unit.class)?.records_keyed("hp_reaction").next().is_some() {
                return Err("无法预测: Monster skill healing shared health/life/HP reaction".into());
            }
            if !self.game.overlay.steam_28385 && self.buffs(state,unit)?.iter().any(|b|
                ["hp_heal_received_percent","hp_heal_percent","hp_heal_amount"].contains(&b.stat.as_str())
                || b.sub=="max_hp") {
                return Err("无法预测: modified Monster skill healing not aligned".into());
            }
        }
        let doc=self.game.monster_document_ref(&actor.class)?;
        let records=doc.records_keyed("skill").filter(|r|dd_data::combat::text(r,"id").is_ok_and(|id|id==skill.id)).collect::<Vec<_>>();
        if records.len()!=1{return Err("无法预测: Monster heal source skill ambiguous".into())}
        // Common ActorCombatSkill ctor initializes36c=true; LoadSkill scans
        // .can_crit_heal there, independently of .is_crit_valid at3b0.
        let can_crit=if records[0].param("can_crit_heal").is_some(){
            match dd_data::combat::text(records[0],"can_crit_heal")?.to_ascii_lowercase().as_str(){
                "true"=>true,"false"=>false,_=>return Err("无法预测: Monster heal critical flag".into()),
            }
        }else{true};
        let modifier = |owner, other, stat, sub| self.effect_modifier(state, owner, other, skill, stat, sub);
        let source = if skill.target.multi { "monster_skill_multi_target" } else { "monster_skill" };
        let base = self.base_maximum_hp(state, target)? + modifier(target, actor, "combat_stat_add", "max_hp")?;
        let maximum_hp = base + base * modifier(target, actor, "combat_stat_multiply", "max_hp")?;
        if !maximum_hp.is_finite() || maximum_hp < 1.0 {
            return Err("invalid Monster heal maximum HP".into());
        }
        Ok(HealingStats {
            maximum_hp,
            percent: (1.0 + modifier(target, actor, "hp_heal_received_percent", source)?)
                + modifier(actor, target, "hp_heal_percent", source)?,
            flat: modifier(actor, target, "hp_heal_amount", source)?,
            received_flat: modifier(target, actor, "hp_heal_amount_received", source)?,
            critical_add: modifier(actor, target, "heal_crit_chance_add", "")?,
            critical_multiplier: modifier(actor, target, "heal_crit_chance_multiply", "")?,
            can_crit, source: source.into(),
        })
    }
    ///48da09..48daa6: fractional native resolve, interpolated quest penalty,
    /// then base onset minus resolve_check_percent, in f32 source order.
    pub(crate) fn affliction_chance(
        &self,
        state: &BattleState,
        hero: &Actor,
        skill: Option<&Skill>,
    ) -> Result<f32, String> {
        let roster = crate::prepared_data::roster(self.game)?;
        let thresholds = roster["resolve_level_thresholds"]
            .as_array()
            .ok_or("resolve thresholds absent")?
            .iter()
            .map(|n| {
                n.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or("invalid resolve threshold")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if thresholds.first() != Some(&0) || thresholds.windows(2).any(|v| v[0] >= v[1]) {
            return Err("无法预测: resolve thresholds invalid".into());
        }
        let xp = uint(state, hero, "resolveXp")?;
        let level = thresholds
            .iter()
            .rposition(|n| *n <= xp)
            .ok_or("resolve floor missing")?;
        let resolve = if level + 1 == thresholds.len() {
            level as f32
        } else {
            ((xp as f32 - thresholds[level] as f32)
                / (thresholds[level + 1] as f32 - thresholds[level] as f32))
                + level as f32
        };
        let raw = self.game.overlay.json("shared/rules.json")?;
        let get = |key: &str| -> Result<f32, String> {
            raw[key]
                .as_f64()
                .map(|v| v as f32)
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("missing native rule {key}"))
        };
        let (min, max) = (
            get("effectiveDifficultyMin")?,
            get("effectiveDifficultyMax")?,
        );
        if min < 0.0 || max < min || max.fract() != 0.0 {
            return Err("无法预测: resolve difficulty bounds".into());
        }
        let diff = (state.context.difficulty as f32 - resolve).clamp(min, max);
        let table = raw["effectiveDifficultyAfflictionOnsetModifiers"]
            .as_array()
            .ok_or("affliction difficulty table absent")?;
        if table.len() != max as usize + 1 {
            return Err("无法预测: affliction difficulty table size".into());
        }
        let index = diff.floor() as usize;
        let low = table[index].as_f64().ok_or("affliction table row")? as f32;
        let penalty = if index + 1 < table.len() {
            let high = table[index + 1].as_f64().ok_or("affliction table row")? as f32;
            low + (high - low) * (diff - index as f32)
        } else {
            low
        };
        let modifier = if let Some(skill) = skill {
            self.effect_modifier(state, hero, hero, skill, "resolve_check_percent", "")?
        } else {
            self.contextless_modifier(state, hero, "resolve_check_percent")?
        };
        let value = (get("affliction_base_onset_chance")? - modifier) + penalty;
        let (lower, upper) = (get("affliction_min_chance")?, get("affliction_max_chance")?);
        if lower < 0.0 || upper > 1.0 || upper < lower || !value.is_finite() {
            return Err("无法预测: affliction chance range".into());
        }
        Ok(value.clamp(lower, upper))
    }
    pub fn critical_stress_light(
        &self,
        state: &BattleState,
    ) -> Result<dd_data::lighting::LightValue, String> {
        let table = crate::district_light011::table(state, self.game, &self.data.darkness)?;
        let light = f32::from_bits(state.context.torch_bits);
        table
            .range_table
            .iter()
            .find(|b| {
                if table.lowest_excluded {
                    light > b.range.lower as f32 && light <= b.range.upper as f32
                } else {
                    light >= b.range.lower as f32 && light < b.range.upper as f32
                }
            })
            .map(|b| b.value.clone())
            .ok_or_else(|| "无法预测: stress light band missing".into())
    }
    /// The original fractional-resolve/difficulty factor, shared without
    /// supplying a selected skill to a contextless mode call.
    fn stress_difficulty_penalty(&self,state:&BattleState,target:&Actor)->Result<f32,String>{
        if target.hero.is_none(){return Err("无法预测: stress difficulty target".into());}
        let roster = crate::prepared_data::roster(self.game)?;
        let thresholds = roster["resolve_level_thresholds"]
            .as_array()
            .ok_or("missing resolve thresholds")?
            .iter()
            .map(|n| {
                n.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or("invalid resolve threshold")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if thresholds.first() != Some(&0) || thresholds.windows(2).any(|r| r[0] >= r[1]) {
            return Err("invalid resolve threshold sequence".into());
        }
        let xp = uint(state, target, "resolveXp")?;
        let level = thresholds
            .iter()
            .rposition(|n| *n <= xp)
            .ok_or("invalid resolve floor")?;
        // Native5bb1e0 returns fractional resolve; resistance floors it,
        // whereas stress46ae00 interpolates the difficulty modifier table.
        let resolve = if level + 1 == thresholds.len() {
            level as f32
        } else {
            ((xp as f32 - thresholds[level] as f32)
                / (thresholds[level + 1] as f32 - thresholds[level] as f32))
                + level as f32
        };
        let rules = self.game.overlay.json("shared/rules.json")?;
        let min = rules["effectiveDifficultyMin"]
            .as_f64()
            .ok_or("missing difficulty min")? as f32;
        let max = rules["effectiveDifficultyMax"]
            .as_f64()
            .ok_or("missing difficulty max")? as f32;
        if !min.is_finite() || !max.is_finite() || min < 0.0 || max < min || max.fract() != 0.0 {
            return Err("invalid difficulty bounds".into());
        }
        let difference = (state.context.difficulty as f32 - resolve).clamp(min, max);
        let table = rules["effectiveDifficultyStressDmgModifiers"]
            .as_array()
            .ok_or("missing stress difficulty table")?;
        if table.len() != max as usize + 1 {
            return Err("invalid stress difficulty table size".into());
        }
        let index = difference.floor() as usize;
        let low = table[index]
            .as_f64()
            .ok_or("invalid stress difficulty row")? as f32;
        let penalty = if index + 1 < table.len() {
            let high = table[index + 1]
                .as_f64()
                .ok_or("invalid stress difficulty row")? as f32;
            low + (high - low) * (difference - index as f32)
        } else {
            low
        };
        Ok(penalty)
    }
    pub(crate) fn contextless_mode_stress_amount(
        &self,state:&BattleState,actor:&Actor,raw:f32,
    )->Result<f32,String>{
        crate::combat_config::require_mode_stress_policy()?;
        if state.context.phase!=26 || actor.key.side!=Side::Heroes || actor.class!="abomination" || raw!=6.0 {
            return Err("无法预测: mode stress source/phase outside exact ordinary beast".into());
        }
        self.contextless_stress_from(state, actor, actor, raw, "mode")
    }

    pub(crate) fn contextless_self_stress_amount(
        &self, state: &BattleState, actor: &Actor, raw: f32,
    ) -> Result<f32, String> {
        self.contextless_stress_amount(state, actor, actor, raw)
    }

    pub(crate) fn contextless_stress_amount(
        &self, state: &BattleState, source: &Actor, target: &Actor, raw: f32,
    ) -> Result<f32, String> {
        self.contextless_stress_from(state, source, target, raw, "effect")
    }

    pub(crate) fn contextless_stress_from(&self, state: &BattleState, source: &Actor, target: &Actor, raw: f32, kind: &str) -> Result<f32, String> {
        // Accumulate each side in native Buff order before (1+dealer)+receiver.
        let dealer = self.contextless_stat(state, source, "stress_dmg_percent", kind)?;
        self.received_stress_from(state, target, raw, dealer, kind)
    }

    pub(crate) fn contextless_received_stress(
        &self, state: &BattleState, target: &Actor, raw: f32, dealer: f32,
    ) -> Result<f32, String> {
        self.received_stress_from(state, target, raw, dealer, "effect")
    }

    pub(crate) fn received_stress_from(&self, state: &BattleState, target: &Actor, raw: f32, dealer: f32, kind: &str) -> Result<f32, String> {
        let receiver = self.contextless_stat(state, target, "stress_dmg_received_percent", kind)?;
        let penalty=self.stress_difficulty_penalty(state,target)?;
        let light=self.critical_stress_light(state)?;
        let rules = &self.game.rules.stress;
        Ok(pressure_amount(raw, (1.0 + dealer) + receiver,
            rules.stress_dmg_buff_min as f32, rules.stress_dmg_buff_max as f32,
            penalty, light.stress_damage_increase as f32 / 100.0))
    }

    pub(crate) fn heart_attack_stress_after(&self, state: &BattleState, hero: &Actor) -> Result<f32, String> {
        let modifier = self.contextless_modifier(state, hero, "heartattack_stress_heal_percent")?;
        Ok((200.0 - (1.0 + modifier) * 30.0).max(0.0))
    }

    pub(crate) fn contextless_modifier(&self, state: &BattleState, owner: &Actor, stat: &str) -> Result<f32, String> {
        self.contextless_stat(state, owner, stat, "")
    }

    pub(crate) fn contextless_hero_resistance(&self, state: &BattleState, hero: &Actor, kind: &str) -> Result<f32, String> {
        self.hero_resistance_with(state, hero, kind, || self.contextless_stat(state, hero, "resistance", kind))
    }

    pub(crate) fn contextless_stat(&self, state: &BattleState, owner: &Actor, stat: &str, sub: &str) -> Result<f32, String> {
        self.stat_without_skill(state, owner, None, stat, sub)
    }

    pub(crate) fn stat_without_skill(
        &self, state: &BattleState, owner: &Actor, target: Option<&Actor>, stat: &str, sub: &str,
    ) -> Result<f32, String> {
        self.stat_without_skill_from(state, owner, target, stat, sub, 0.0)
    }

    pub(crate) fn effect_chance_without_skill(
        &self, state: &BattleState, owner: &Actor, target: &Actor, name: &str, base: f32,
    ) -> Result<f32, String> {
        self.stat_without_skill_from(state, owner, Some(target), "effect_chance", name, base)
    }

    fn stat_without_skill_from(
        &self, state: &BattleState, owner: &Actor, target: Option<&Actor>,
        stat: &str, sub: &str, mut amount: f32,
    ) -> Result<f32, String> {
        for buff in self.buffs(state, owner)?.iter().filter(|b| self.matches_stat(owner, b, stat, sub)) {
            if !buff.amount.is_finite() {
                return Err(format!("无法预测: contextless {stat} modifier {}", buff.id));
            }
            // Runaway reuses tag_blocked with amount zero for conditional
            // cleanup Buffs. Those contribute nothing to this numeric query.
            if stat == "tag_blocked" && buff.amount == 0.0 {
                continue;
            }
            if self.active_without_skill(state, owner, target, buff, stat, sub)? {
                amount += buff.amount;
            }
        }
        Ok(amount)
    }

    fn active_without_skill(
        &self, state: &BattleState, owner: &Actor, target: Option<&Actor>,
        buff: &Buff, stat: &str, sub: &str,
    ) -> Result<bool, String> {
        let torch = f32::from_bits(state.context.torch_bits);
        let active = match buff.rule.as_str() {
            "always" => true,
            "never" | "always_false" => false,
            "is_vampire" => self.hero_vampire(state, owner)?,
            "no_trinkets" => self.no_trinkets(state, owner)?,
            "has_item_id" | "has_item_type" if state.steam_qualification.is_some() && owner.hero.is_some() =>
                Self::has_inventory_item(state, buff),
            "quest_uses_remaining_above" if owner.hero.is_some() =>
                self.quest_uses_at_threshold(state, owner, buff)?,
            "monster_type_count_min" => {
                self.monster_type_minimum(state, owner, buff, stat == "stress_dmg_received_percent")?
            }
            "monsterType" | "monsterSize" if state.steam_qualification.is_some() => {
                let Some(target) = target else { return Ok(false); };
                if owner.hero.is_none() || target.hero.is_some() { return Ok(false); }
                if buff.rule == "monsterType" {
                    target.definition.mechanics.enemy_types.contains(&buff.text)
                } else {
                    target.definition.size as f32 == buff.threshold
                }
            }
            "in_dungeon" => state.context.dungeon == buff.text,
            "in_room" | "in_corridor" => area_rule(state, &buff.rule)?,
            "walking_backwards" if state.steam_qualification.is_some() => walking_backwards(state)?,
            "in_activity" if owner.key.side == Side::Heroes =>
                state.town_activity011.rule(owner.key.guid)?,
            "in_camp" if owner.key.side == Side::Heroes && !buff.invert => camp_rule(state)?,
            "stress_above" if owner.hero.is_some() =>
                float(state, owner, "m_Stress")? >= buff.threshold,
            "stress_below" if owner.hero.is_some() =>
                float(state, owner, "m_Stress")? <= buff.threshold,
            "virtued" if owner.hero.is_some() =>
                !string(state, owner, "virtue_type_id")?.is_empty(),
            "afflicted" if owner.hero.is_some() =>
                !string(state, owner, "affliction_type_id")?.is_empty(),
            "lightabove" => torch > buff.threshold,
            "lightbelow" => torch < buff.threshold,
            "hpbelow" | "hpabove" if sub != "max_hp" => {
                let ratio = state.hp(owner.key)? / self.hp_reaction_maximum(state, owner)?;
                if buff.rule == "hpbelow" { ratio <= buff.threshold } else { ratio >= buff.threshold }
            }
            // Steam 479dc8 rejects a missing skill before rule inversion.
            "skill" => return Ok(false),
            // The original checks the target pointer before applying rule inversion.
            "actor_base_class" | "actorStatus" | "target_in_rank" | "target_hpbelow" | "target_hpabove"
                | "target_is_burning" | "target_is_stealthed" | "target_is_guarded" | "target_is_vampire"
                | "target_is_guarding" | "is_target_corpse" if state.steam_qualification.is_some() => {
                let Some(other) = target else { return Ok(false) };
                match buff.rule.as_str() {
                    "actor_base_class" => crate::monster_ai::matches_base_class(state, other, &buff.text),
                    "actorStatus" => self.status(state, other, &buff.text)?,
                    "target_in_rank" => other.formation_mask.trailing_zeros() as f32 == buff.threshold,
                    "target_is_burning" => self.status(state, other, "burning")?,
                    "target_is_stealthed" => self.status(state, other, "stealthed")?,
                    "target_is_guarded" => crate::guarding::is_guarded(state, other)?,
                    "target_is_guarding" => crate::guarding::is_guarding(state, other.key)?,
                    "target_is_vampire" => other.hero.is_some() && self.hero_vampire(state, other)?,
                    "is_target_corpse" => other.is_corpse(),
                    _ => {
                        if sub == "max_hp" { return Err("recursive target maximum HP condition".into()); }
                        let ratio = state.hp(other.key)? / self.hp_reaction_maximum(state, other)?;
                        if buff.rule == "target_hpbelow" { ratio <= buff.threshold } else { ratio >= buff.threshold }
                    }
                }
            }
            "is_stealthed" if state.steam_qualification.is_some() =>
                crate::conditional_buffs::stealthed(state, owner)?,
            "is_actor_status" if state.steam_qualification.is_some() => self.status(state, owner, &buff.text)?,
            "has_buff" if state.steam_qualification.is_some() => self.has_registered_buff(state, owner, &buff.text)?,
            "in_rank" if owner.formation_mask != 0 => owner.formation_mask.trailing_zeros() as f32 == buff.threshold,
            "in_mode" => uint(state, owner, "actor/current_mode_id")? == dd_data::dson013::hash(&buff.text),
            "firstroundonly" => state.context.round == 1,
            "riposte" => self.riposte_actor == Some(owner.key),
            "at_deaths_door" if owner.hero.is_some() => state.hp(owner.key)? == 0.0,
            "ondeathsdoorenter" if state.steam_qualification.is_some() && owner.hero.is_some() =>
                state.input_context.deaths_door_entry_actor == Some(owner.key),
            "activated_first" | "activated_last" if state.steam_qualification.is_some() && owner.hero.is_some() =>
                self.initiative_edge(state, owner, buff.rule == "activated_last"),
            "is_guarded" if state.steam_qualification.is_some() => crate::guarding::is_guarded(state, owner)?,
            "is_guarding" if state.steam_qualification.is_some() => crate::guarding::is_guarding(state, owner.key)?,
            "torch_setting" if state.steam_qualification.is_some() =>
                matches!(state.properties.value("persist.raid.json", "/base_root/raid_instance/torch_setting")?,
                         Value::String(name) if name == &buff.text),
            "any_is_burning" if state.steam_qualification.is_some() =>
                crate::buffs::any_burning(state)?,
            _ => return Err(format!("无法预测: contextless {stat} modifier {} rule {}", buff.id, buff.rule)),
        };
        Ok(active ^ buff.invert)
    }
    /// Native46ae00 uses identical difficulty/light flags for source7
    /// (effect), source9 (Monster critical), and source18 (Death's Door),
    /// initialized at0ab7f1/0ab891/0abb61.
    pub fn monster_stress_amount(
        &self,
        state: &BattleState,
        performer: &Actor,
        target: &Actor,
        skill: &Skill,
        raw: f32,
    ) -> Result<f32, String> {
        self.skill_stress_from(state, performer, target, skill, raw, "effect")
    }

    pub(crate) fn skill_stress_from(&self, state: &BattleState, performer: &Actor, target: &Actor, skill: &Skill, raw: f32, kind: &str) -> Result<f32, String> {
        if target.hero.is_none() {
            return Err("无法预测: Monster stress target".into());
        }
        let penalty=self.stress_difficulty_penalty(state,target)?;
        let buffs = self.buffs(state, performer)?;
        let received = self.buffs(state, target)?;
        if !self.game.overlay.steam_28385 && buffs.iter().chain(received.iter()).any(|b| {
            ["stress_dmg_percent", "stress_dmg_received_percent"].contains(&b.stat.as_str())
                && !b.sub.is_empty()
        }) {
            return Err("无法预测: scoped stress source modifier".into());
        }
        let base =
            (1.0 + self.modifier(
                state,
                performer,
                target,
                skill,
                &buffs,
                "stress_dmg_percent",
                kind,
            )?) + self.modifier(
                state,
                target,
                performer,
                skill,
                &received,
                "stress_dmg_received_percent",
                kind,
            )?;
        let light = self.critical_stress_light(state)?;
        let rules = &self.game.rules.stress;
        Ok(pressure_amount(raw, base, rules.stress_dmg_buff_min as f32,
            rules.stress_dmg_buff_max as f32, penalty, light.stress_damage_increase as f32 / 100.0))
    }
    /// A queued entry does not expose its transient damage HP to the result
    /// builder. Refuse the two effect-cache paths which would observe it:
    /// receiver-local HP resistance and dealer target-HP chance rules.
    pub(crate) fn require_entry_effect_hp_stability(
        &self,
        state: &BattleState,
        dealer: &Actor,
        receiver: &Actor,
    ) -> Result<(), String> {
        for (owner, stat, sub, rules) in [
            (receiver, "resistance", "debuff", ["hpbelow", "hpabove"]),
            (
                dealer,
                "debuff_chance",
                "",
                ["target_hpbelow", "target_hpabove"],
            ),
        ] {
            if self
                .buffs(state, owner)?
                .iter()
                .any(|b| b.stat == stat && b.sub == sub && rules.contains(&b.rule.as_str()))
            {
                return Err("无法预测: HP-sensitive Death-door entry effect cache".into());
            }
        }
        Ok(())
    }
    ///46c940 passes the Death-door Hero as source to46ae00, not the Monster.
    /// The source18 cache has no incoming skill/target context. Keep those
    /// conditional modifiers unknown rather than supply a made-up context.
    pub(crate) fn deathdoor_stress_amount(
        &self,
        state: &BattleState,
        source: &Actor,
        target: &Actor,
        skill: &Skill,
        raw: f32,
    ) -> Result<f32, String> {
        if state.context.phase==0 {
            return Err("无法预测: Death-door stress cache outside active battle".into());
        }
        for actor in [source, target] {
            if let Some(b) = self.buffs(state, actor)?.iter().find(|b| {
                ["stress_dmg_percent", "stress_dmg_received_percent"].contains(&b.stat.as_str())
                    && ![
                        "always",
                        "never",
                        "always_false",
                        "is_vampire",
                        "lightabove",
                        "lightbelow",
                        "in_dungeon",
                        "firstroundonly",
                        "actor_base_class",
                        // Hero rule32 requires an active battle and counts
                        // opposing class-type entries, with no skill/target.
                        "monster_type_count_min",
                    ]
                    .contains(&b.rule.as_str())
                    && !(state.steam_qualification.is_some()
                        && actor.hero.is_some()
                        && b.rule == "virtued")
                    // Room/corridor rules read the raid area, without a
                    // skill or target in the Death's Door pressure context.
                    && !(matches!(b.rule.as_str(), "in_room" | "in_corridor")
                        && state.input_context.combat_area_kind.is_some())
                    && !(b.rule == "walking_backwards"
                        && state.input_context.combat_party_walking_backwards.is_some())
                    && !(state.steam_qualification.is_some()
                        && matches!(b.rule.as_str(), "hpbelow" | "hpabove"))
                    && !(state.input_context.stop_at_settlement
                        && matches!(b.rule.as_str(), "walking_backwards" | "hpbelow" | "hpabove"))
            }) {
                return Err(format!(
                    "无法预测: contextual Death-door stress cache modifier: {} rule {}",
                    b.id, b.rule
                ));
            }
        }
        self.skill_stress_from(state, source, target, skill, raw, "deaths_door")
    }
    pub fn torch_increase_modifier(
        &self,
        state: &BattleState,
        actor: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        if self
            .buffs(state, actor)?
            .iter()
            .any(|b| b.stat == "torch_increase_percent" && !b.sub.is_empty())
        {
            return Err("无法预测: scoped torch modifier".into());
        }
        self.effect_modifier(state, actor, actor, skill, "torch_increase_percent", "")
    }
    pub fn torch_decrease_modifier(
        &self,
        state: &BattleState,
        actor: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        if self
            .buffs(state, actor)?
            .iter()
            .any(|b| b.stat == "torch_decrease_percent" && !b.sub.is_empty())
        {
            return Err("无法预测: scoped torch decrease modifier".into());
        }
        self.effect_modifier(state, actor, actor, skill, "torch_decrease_percent", "")
    }
    /// Original 466880 checks presence. Steam 47cba0 also checks the
    /// condition against the skill and target, independently of amount.
    /// Every stock single-player stat-73 definition is unconditional.
    pub fn has_ignore_stealth_buff(
        &self,
        state: &BattleState,
        actor: &Actor,
    ) -> Result<bool, String> {
        let buffs = self.buffs(state, actor)?;
        let mut ignores = false;
        for buff in buffs.iter().filter(|buff| buff.stat == "ignore_stealth") {
            if state.steam_qualification.is_none() {
                return Ok(true);
            }
            let active = match buff.rule.as_str() {
                "always" => !buff.invert,
                "never" | "always_false" => buff.invert,
                _ => return Err("无法预测: context-dependent ignore-stealth Buff".into()),
            };
            ignores |= active;
        }
        Ok(ignores)
    }
    /// A turn callback has a real target (the owner) but no skill. Collect
    /// first, as an earlier effect can remove or add a Buff during dispatch.
    pub(crate) fn turn_buff_effects(
        &self, state: &BattleState, actor: &Actor, field: &str,
    ) -> Result<Vec<String>, String> {
        let mut effects = Vec::new();
        if !self.data.has_turn_effects || state.steam_qualification.is_none() {
            return Ok(effects);
        }
        for row in self.buffs(state, actor)?.iter() {
            let Some(lists) = &row.additional_effects else { continue };
            let Some((_, ids)) = lists.iter().find(|(key, _)| *key == field) else { continue };
            if self.active_without_skill(state, actor, Some(actor), row, field, "")? {
                effects.extend(ids.iter().cloned());
            }
        }
        Ok(effects)
    }

    pub(crate) fn attack_buff_effects(
        &self, state: &BattleState, performer: ActorKey, recipient: ActorKey, skill: &Skill,
        critical: bool, riposte: bool,
    ) -> Result<Vec<String>, String> {
        if state.steam_qualification.is_none() {
            return Ok(Vec::new());
        }
        let actor = state.actors.iter().find(|actor| actor.key == performer)
            .ok_or("attack effect performer absent")?;
        let buffs = self.buffs(state, actor)?;
        let sources = buffs.iter().filter_map(|row| row.additional_effects.as_ref().map(|ids| (row, ids)));
        let mut effects = Vec::new();
        for (row, lists) in sources {
            if !lists.iter().any(|(key, _)| Activation::SKILL_EFFECT_FIELDS.contains(key)) {
                continue;
            }
            let target = state.actors.iter().find(|actor| actor.key == recipient)
                .ok_or("无法预测: attack Buff effect has no live target identity")?;
            // 479640 traverses the performer Buff vector in order and
            // checks each row against this resolved attack recipient.
            if self.active(state, actor, target, skill, row)? {
                for (key, ids) in lists.iter() {
                    // Add ordinary attack IDs even for Riposte.
                    // Then select 5/7 *instead* of 2/3/4.
                    let enabled = match *key {
                        "friendly_additional_effect_ids" => skill.target.friendly,
                        _ if skill.target.friendly => false,
                        "attack_additional_effect_ids" => true,
                        "riposte_additional_effect_ids" => riposte,
                        "riposte_crit_additional_effect_ids" => riposte && critical,
                        "melee_attack_additional_effect_ids" => !riposte && skill.tactical.attack_type == "melee",
                        "ranged_attack_additional_effect_ids" => !riposte && skill.tactical.attack_type == "ranged",
                        "attack_crit_additional_effect_ids" => !riposte && critical,
                        _ => false,
                    };
                    if enabled { effects.extend(ids.iter().cloned()); }
                }
            }
        }
        Ok(effects)
    }

    pub(crate) fn ignores_guard_for(
        &self, state: &BattleState, actor: &Actor, target: &Actor, skill: &Skill,
    ) -> Result<bool, String> {
        // 5bc987 scans present stat87 rows and evaluates their rule with
        // the intended target. The amount is not consulted.
        for buff in self.buffs(state, actor)?.iter().filter(|buff| buff.stat == "ignore_guard") {
            if self.active(state, actor, target, skill, buff)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn hero_vampire(&self, state: &BattleState, actor: &Actor) -> Result<bool, String> {
        if actor.hero.is_none() {
            return Err("无法预测: Monster vampire predicate".into());
        }
        // Native5b9a10 walks every saved Hero quirk's tag vector (+110)
        // looking for the registered vampire hash, rather than the class ID.
        for id in state
            .properties
            .children(&actor.document, &format!("{}/quirks", actor.path))?
        {
            if self.quirk_has_tag(&id, "vampire")? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn quirk_has_tag(&self, id: &str, wanted: &str) -> Result<bool, String> {
        let q = dd_data::library::unique_json(&self.data.quirks, id, "native Hero quirk")?;
        if let Some(tags) = q.get("tags") {
            for tag in tags.as_array().ok_or("invalid original quirk tags")? {
                if tag.as_str().ok_or("invalid original quirk tag")? == wanted {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub fn advance_quirk_clocks(
        &self,
        state: &mut BattleState,
        game: &GameData,
        actor: &Actor,
    ) -> Result<(), String> {
        if actor.hero.is_none() {
            return Ok(());
        }
        let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
        let mut transition = None;
        for id in state.properties.children(&actor.document, &format!("{}/quirks", actor.path))? {
            let quirk = self.quirk_definition(&id)?;
            let next = quirk.get("evolution_class_id").map(|v| {
                v.as_str().ok_or("invalid quirk evolution class")
            }).transpose()?.filter(|id| !id.is_empty());
            let dies = quirk.get("evolution_causes_death").map(|v| {
                v.as_bool().ok_or("invalid quirk evolution death flag")
            }).transpose()?.unwrap_or(false);
            if next.is_none() && !dies {
                continue;
            }
            let curse = steam && quirk["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t == "vampire"));
            let mut bonus = 0.0f32;
            let mut immunity = 0.0f32;
            for buff in self.buffs(state, actor)?.iter() {
                match buff.stat.as_str() {
                    "vampire_evolution_duration" | "quirk_evolution_death_immune" if curse => {
                        let active = match buff.rule.as_str() {
                            "always" | "is_vampire" => true,
                            "never" | "always_false" => false,
                            _ => return Err("无法预测: conditional curse evolution modifier".into()),
                        };
                        if active ^ buff.invert {
                            if buff.stat == "vampire_evolution_duration" {
                                bonus += buff.amount;
                            } else {
                                immunity += buff.amount;
                            }
                        }
                    }
                    "vampire_evolution_duration" | "quirk_tag_evolution_duration" =>
                        return Err("无法预测: modified quirk evolution clock not aligned".into()),
                    _ => {}
                }
            }
            let path = format!("{}/quirks/{id}/evolution_duration_remaining", actor.path);
            let remaining = match state.properties.value(&actor.document, &path)? {
                Value::Int32(n) => n.checked_sub(1).ok_or("quirk clock underflow")?,
                _ => return Err("无法预测: native quirk clock type".into()),
            };
            state.properties.set(&actor.document, &path, Value::Int32(remaining))?;
            // Hero::UpdateQuirkEvolutionDurations adds the truncated vampire
            // cache to the countdown for expiry, without changing the saved clock.
            if remaining.saturating_add(bonus as i32) > 0 {
                continue;
            }
            if !curse {
                return Err("无法预测: quirk evolution expiry/death not aligned".into());
            }
            if dies {
                if immunity == 0.0 {
                    // Native eeb30e and efb7b0 record quirk damage and set HP
                    // to -1. The battle scheduler settles party death next.
                    let reset = quirk["evolution_duration_max"].as_i64().and_then(|n| i32::try_from(n).ok())
                        .ok_or("invalid wasting curse clock reset")?;
                    state.properties.set(&actor.document, &path, Value::Int32(reset))?;
                    for (field, value) in [
                        ("damage_type", 15), ("damage_source_type", 11),
                        ("damage_source_data", dd_data::dson013::hash(&id)),
                    ] {
                        state.properties.set(&actor.document, &format!("{}/{field}", actor.actor_path), Value::Uint32(value))?;
                    }
                    state.properties.set(&actor.document, &format!("{}/current_hp", actor.actor_path),
                        Value::Float32 { bits: (-1.0f32).to_bits(), value: -1.0 })?;
                    break;
                }
            } else if let Some(next) = next {
                if transition.replace((id, next)).is_some() {
                    return Err("无法预测: multiple curse stage transitions on one Hero".into());
                }
            }
        }
        if let Some((old, next)) = transition {
            crate::disease_effect::evolve_steam_curse(state, game, self, actor, &old, next)?;
        }
        Ok(())
    }
    /// Original DOT processing has no skill/opponent. The native skill rule
    /// is ineligible in this context, independently of its polarity.
    pub fn dot_damage_factor(&self, state: &BattleState, actor: &Actor) -> Result<f32, String> {
        if self.game.overlay.steam_28385 {
            return Ok(1.0 + self.contextless_stat(state, actor, "damage_received_percent", "")?);
        }
        let mut amount = 0.0f32;
        for b in self.buffs(state, actor)?.iter() {
            if b.stat != "damage_received_percent" {
                continue;
            }
            if !b.sub.is_empty() {
                return Err("无法预测: scoped DOT damage received modifier".into());
            }
            match (b.rule.as_str(), b.invert) {
                ("always", false) | ("never" | "always_false", true) => amount += b.amount,
                ("always", true) | ("never" | "always_false", false) | ("skill", _) => {}
                _ => return Err("无法预测: conditional DOT damage received modifier".into()),
            }
        }
        Ok(1.0 + amount)
    }
    pub fn stress_heal_factor(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        self.stress_relief_from(state, actor, target, skill, "effect")
    }

    pub(crate) fn stress_relief_from(&self, state: &BattleState, actor: &Actor, target: &Actor, skill: &Skill, kind: &str) -> Result<f32, String> {
        let buffs = self.buffs(state, actor)?;
        let recipient = self.buffs(state, target)?;
        for b in buffs.iter().chain(recipient.iter()) {
            if !self.game.overlay.steam_28385 && ["stress_heal_percent", "stress_heal_received_percent"].contains(&b.stat.as_str())
                && !b.sub.is_empty()
            {
                return Err("无法预测: scoped stress-heal source not aligned".into());
            }
        }
        Ok((1.0
            + self.modifier(
                state,
                actor,
                target,
                skill,
                &buffs,
                "stress_heal_percent",
                kind,
            )?)
            + self.modifier(
                state,
                target,
                actor,
                skill,
                &recipient,
                "stress_heal_received_percent",
                kind,
            )?)
    }
    /// Start-turn and critical-heal stress relief read the ordinary
    /// no-skill source and recipient caches separately.
    pub(crate) fn stress_heal_factor_without_skill(
        &self,
        state: &BattleState,
        source: &Actor,
        target: &Actor,
    ) -> Result<f32, String> {
        Ok((1.0 + self.contextless_stat(state, source, "stress_heal_percent", "effect")?)
            + self.contextless_stat(state, target, "stress_heal_received_percent", "effect")?)
    }

    pub(crate) fn actout_healing(&self, state: &BattleState, hero: &Actor) -> Result<HealingStats, String> {
        Ok(HealingStats {
            maximum_hp: self.hp_reaction_maximum(state, hero)?,
            percent: (1.0 + self.contextless_stat(state, hero, "hp_heal_received_percent", "act_out")?)
                + self.contextless_stat(state, hero, "hp_heal_percent", "act_out")?,
            flat: self.contextless_stat(state, hero, "hp_heal_amount", "act_out")?,
            received_flat: self.contextless_stat(state, hero, "hp_heal_amount_received", "act_out")?,
            critical_add: self.contextless_modifier(state, hero, "heal_crit_chance_add")?,
            critical_multiplier: self.contextless_modifier(state, hero, "heal_crit_chance_multiply")?,
            source: "act_out".into(),
            can_crit: true,
        })
    }

    pub(crate) fn death_door_effect_healing(
        &self, state: &BattleState, source: &Actor, target: &Actor,
    ) -> Result<HealingStats, String> {
        self.context_healing(state, source, target, "effect")
    }

    pub(crate) fn context_healing(&self, state: &BattleState, source: &Actor, target: &Actor, kind: &str) -> Result<HealingStats, String> {
        Ok(HealingStats {
            maximum_hp: self.hp_reaction_maximum(state, target)?,
            percent: (1.0 + self.contextless_stat(state, target, "hp_heal_received_percent", kind)?)
                + self.contextless_stat(state, source, "hp_heal_percent", kind)?,
            flat: self.contextless_stat(state, source, "hp_heal_amount", kind)?,
            received_flat: self.contextless_stat(state, target, "hp_heal_amount_received", kind)?,
            critical_add: self.contextless_modifier(state, source, "heal_crit_chance_add")?,
            critical_multiplier: self.contextless_modifier(state, source, "heal_crit_chance_multiply")?,
            source: kind.into(),
            can_crit: true,
        })
    }
    /// Restoration supplies a null performer and uses heal source 12.
    /// The Hero receives their own modifier and HP cap, with zero outgoing
    /// percentage and flat healing bonuses (46d4ff..46d539).
    pub(crate) fn restoration_healing(
        &self,state:&BattleState,actor:&Actor,
    )->Result<HealingStats,String>{
        let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
        if actor.key.side != Side::Heroes {
            if !steam || actor.hero.is_some() || state.hp(actor.key)? <= 0.0 {
                return Err("无法预测: unaligned Monster restoration modifiers or health context".into());
            }
            // The DoT caller supplies source 12 and a null performer, and
            // Monster's Heal virtual applies the same source-specific crit rule.
            let base = self.base_maximum_hp(state, actor)? + self.contextless_stat(state, actor, "combat_stat_add", "max_hp")?;
            let maximum_hp = base + base * self.contextless_stat(state, actor, "combat_stat_multiply", "max_hp")?;
            return Ok(HealingStats {
                maximum_hp,
                percent: 1.0 + self.contextless_stat(state, actor, "hp_heal_received_percent", "dot")?,
                flat: 0.0,
                received_flat: self.contextless_stat(state, actor, "hp_heal_amount_received", "dot")?,
                critical_add: 0.0, critical_multiplier: 0.0,
                can_crit: true,
                source: "dot".into(),
            });
        }
        if !steam && self.buffs(state,actor)?.iter().any(|b|
            ["hp_heal_received_percent","hp_heal_percent","hp_heal_amount"].contains(&b.stat.as_str())
                && b.amount!=0.0
            || b.sub=="max_hp" && b.amount!=0.0
                && ["combat_stat_add","combat_stat_multiply"].contains(&b.stat.as_str())) {
            return Err("无法预测: modified restoration without performer/Skill not aligned".into());
        }
        let base = actor.definition.stats.hp as f32
            + self.contextless_stat(state, actor, "combat_stat_add", "max_hp")?;
        let maximum_hp = base + self.contextless_stat(state, actor, "combat_stat_multiply", "max_hp")? * base;
        if !maximum_hp.is_finite() || maximum_hp<1.0 {
            return Err("无法预测: restoration maximum HP outside native range".into());
        }
        let percent = 1.0 + self.contextless_stat(state, actor, "hp_heal_received_percent", "dot")?;
        Ok(HealingStats { maximum_hp, percent, flat: 0.0, can_crit: true, source: "dot".into(),
            received_flat: self.contextless_stat(state, actor, "hp_heal_amount_received", "dot")?,
            critical_add: 0.0, critical_multiplier: 0.0 })
    }
    ///492440 supplies no incoming Skill for Mark Self. Do not substitute the
    ///last equipped skill when evaluating the native Actor+c14 mark block.
    pub(crate) fn require_unmodified_self_mark(
        &self,
        state: &BattleState,
        actor: &Actor,
    ) -> Result<(), String> {
        if self
            .buffs(state, actor)?
            .iter()
            .any(|b| b.stat == "tag_blocked" && b.amount != 0.0)
        {
            return Err("无法预测: mark-block modifier without incoming Skill not aligned".into());
        }
        self.require_unmodified_buff_duration(state, actor)
    }
    pub fn bleed_resistance(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        self.effect_resistance(state, actor, target, skill, "bleed")
    }
    pub(crate) fn effect_resistance(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
        kind: &str,
    ) -> Result<f32, String> {
        // Resolve the physical class even if control moved a Hero.
        if target.hero.is_some() {
            return self.hero_resistance(state, actor, target, skill, kind);
        }
        self.monster_resistance(state, target, kind,
            || self.effect_modifier(state, target, actor, skill, "resistance", kind))
    }

    pub(crate) fn effect_resistance_without_skill(
        &self, state: &BattleState, actor: &Actor, target: &Actor, kind: &str,
    ) -> Result<f32, String> {
        let other = (!self.game.overlay.steam_28385).then_some(actor);
        let modifier = || self.stat_without_skill(state, target, other, "resistance", kind);
        if target.hero.is_some() {
            self.hero_resistance_with(state, target, kind, modifier)
        } else {
            self.monster_resistance(state, target, kind, modifier)
        }
    }

    fn monster_resistance(
        &self, state: &BattleState, target: &Actor, kind: &str,
        modifier: impl FnOnce() -> Result<f32, String>,
    ) -> Result<f32, String> {
        let raw = self.game.monster_document_ref(&target.class)?;
        let steam = self.game.overlay.steam_28385;
        if !steam && !["stun", "bleed", "poison", "debuff", "move"].contains(&kind) {
            return Err("无法预测: Monster resistance kind/mode not aligned".into());
        }
        let rule = crate::combat_config::Config::registered()?.resistance(kind)?;
        let modes=raw.records_keyed("mode").collect::<Vec<_>>();
        if !modes.is_empty() {
            let current=state.properties.value(&target.document,&format!("{}/current_mode_id",target.actor_path))?;
            // Linux b2e9b0 always returns the same ActorClass pointer;
            // 958410 reads base + additional + cached Buff resistance. Plain
            // modes carry no additional stat/Buff hooks. Unknown hooks stay
            // unavailable, even if an unrelated mode happens to look plain.
            if modes.iter().any(|mode| {
                if state.steam_qualification.is_some() {
                    !crate::mode_effect::plain_monster_mode_record(mode)
                        && !mode.params.iter().all(|p| matches!(p.name.as_str(), "id" | "is_raid_default" | "is_targetable"))
                } else {
                    mode.params.iter().any(|p| !["id", "is_raid_default"].contains(&p.name.as_str()))
                }
            }) || modes.iter().filter(|m| crate::mode_effect::monster_mode_id(m)
                    .is_some_and(|id| current == &Value::Uint32(id))).count() != 1 {
                return Err("无法预测: Monster resistance mode hooks/identity not aligned".into());
            }
        }
        let stats = raw.records_keyed("stats").collect::<Vec<_>>();
        if stats.len() != 1 {
            return Err("无法预测: ambiguous Monster base resistance".into());
        }
        // Return zero additional resistance for ordinary Monsters.
        let base = monster_base_resistance(stats[0], kind, steam)?;
        let buff = modifier()?;
        Ok((0.0 + (buff + base)).clamp(
            f32::from_bits(rule.minimum_bits), f32::from_bits(rule.maximum_bits)))
    }
    pub fn hero_resistance(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
        kind: &str,
    ) -> Result<f32, String> {
        self.hero_resistance_with(state, target, kind, || {
            self.effect_modifier(state, target, actor, skill, "resistance", kind)
        })
    }

    /// Steam Hero::AddQuirk reads the disease cache with no incoming skill.
    pub(crate) fn disease_resistance(&self, state: &BattleState, target: &Actor) -> Result<f32, String> {
        self.contextless_hero_resistance(state, target, "disease")
    }

    fn hero_resistance_with(
        &self, state: &BattleState, target: &Actor, kind: &str,
        buff: impl FnOnce() -> Result<f32, String>,
    ) -> Result<f32, String> {
        if target.hero.is_none() || target.hero_skill_rank_override != Some(0) {
            return Err("无法预测: resistance outside normal Hero context".into());
        }
        let config = crate::combat_config::Config::registered()?;
        let r = config.resistance(kind)?;
        let xp = uint(state, target, "resolveXp")?;
        let roster = crate::prepared_data::roster(self.game)?;
        let thresholds = roster["resolve_level_thresholds"]
            .as_array()
            .ok_or("无法预测: resolve level thresholds absent")?
            .iter()
            .map(|v| {
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or("无法预测: invalid resolve threshold")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if thresholds.first() != Some(&0) || thresholds.windows(2).any(|v| v[0] >= v[1]) {
            return Err("无法预测: unresolved original resolve thresholds".into());
        }
        // 5bb1e0 interpolates the displayed level; 46e1b0 floors it before
        // 500190 adds the per-level rate and indexed bonus. Integer XP and
        // the selected last threshold give the same floor without f64.
        let level = thresholds
            .iter()
            .rposition(|n| xp >= *n)
            .ok_or("resolve floor missing")?;
        let bonus = f32::from_bits(*r.resolve_bonus_bits.get(level).unwrap_or(&0));
        let resolve = bonus + level as f32 * f32::from_bits(r.per_resolve_bits);
        let doc = self.game.hero_document(&target.class)?;
        let base = number(
            doc.records_keyed("resistances")
                .next()
                .ok_or("native resistances missing")?,
            kind,
            0,
        )?;
        let buff = buff()?;
        let mut resistance = resolve + (buff + base);
        if kind == "death_blow" && state.steam_qualification.is_some()
            && state.hp(target.key)? == 0.0
        {
            // Steam 47d4b0 subtracts the survived-check modifier before
            // applying the resistance floor and ceiling.
            let survived = crate::lifecycle::hero_deathblows_survived(state, target.key)?;
            resistance -= survived as f32 * self.game.rules.stress.deaths_door_test_survived_resistance_chance as f32;
        }
        Ok(resistance.clamp(
            f32::from_bits(r.minimum_bits),
            f32::from_bits(r.maximum_bits),
        ))
    }
    // Read the victim's resistance, then the current
    // attacker's skill flag or its deathblow stat. Never read the latter
    // on the ignore branch. Keep the two f32 operations in native order.
    pub(crate) fn deathblow_threshold(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        if state.steam_qualification.is_some() && state.route_loot.is_some() {
            let resistance = self.contextless_hero_resistance(state, target, "death_blow")?;
            let attacker = if skill.tactical.ignore_deathsdoor {
                resistance
            } else {
                self.effect_modifier(state, actor, target, skill, "deathblow_chance", "")?
            };
            return deathblow_gate(self.game.rules.deathblow_chance as f32, attacker, resistance);
        }
        if self.has_buff_stat(state, actor, "deathblow_chance")? {
            return Err("无法预测: attacker deathblow_chance cache modifier not aligned".into());
        }
        if self.buffs(state, target)?.iter().any(|b| {
            b.stat == "resistance"
                && (b.sub.is_empty() || b.sub == "death_blow")
                && !["always", "never", "always_false", "is_vampire", "virtued"].contains(&b.rule.as_str())
        }) {
            return Err(
                "无法预测: context-dependent Death-blow resistance cache not aligned".into(),
            );
        }
        let resistance = self.hero_resistance(state, actor, target, skill, "death_blow")?;
        self.deathblow_chance(resistance)
    }

    pub(crate) fn contextless_deathblow_threshold(&self, state: &BattleState, target: &Actor) -> Result<f32, String> {
        if state.steam_qualification.is_some() && state.route_loot.is_some() {
            let resistance = self.contextless_hero_resistance(state, target, "death_blow")?;
            return deathblow_gate(self.game.rules.deathblow_chance as f32, 0.0, resistance);
        }
        let resistance = self.hero_resistance_with(state, target, "death_blow", || {
            let mut value = 0.0;
            for buff in self.buffs(state, target)?.iter().filter(|b| b.stat == "resistance" && b.sub == "death_blow") {
                let torch = f32::from_bits(state.context.torch_bits);
                let active = match buff.rule.as_str() {
                    "always" => true,
                    "never" | "always_false" => false,
                    "is_vampire" => self.hero_vampire(state, target)?,
                    "virtued" => !string(state, target, "virtue_type_id")?.is_empty(),
                    "at_deaths_door" => state.hp(target.key)? == 0.0,
                    "hpbelow" => 0.0 <= buff.threshold,
                    "lightabove" => torch > buff.threshold,
                    "lightbelow" => torch < buff.threshold,
                    "firstroundonly" => state.context.round == 1,
                    "in_rank" if target.formation_mask != 0 =>
                        target.formation_mask.trailing_zeros() as f32 == buff.threshold,
                    _ => return Err(format!("无法预测: Death-blow resistance {} rule {}", buff.id, buff.rule)),
                };
                if active ^ buff.invert {
                    value += buff.amount;
                }
            }
            Ok(value)
        })?;
        self.deathblow_chance(resistance)
    }

    fn deathblow_chance(&self, resistance: f32) -> Result<f32, String> {
        let original = crate::combat_config::Config::registered()?;
        let attacker = f32::from_bits(original.deathblow_policy.unmodified_deathblow_chance_bits);
        let chance = (self.game.rules.deathblow_chance as f32 + attacker) - resistance;
        if !chance.is_finite() || !(0.0..=1.0).contains(&chance) {
            return Err("无法预测: original Death-blow chance assertion boundary".into());
        }
        Ok(chance)
    }
    pub(crate) fn actout_deathblow_threshold(
        &self, state: &BattleState, actor: &Actor, target: &Actor,
    ) -> Result<f32, String> {
        let resistance = self.contextless_hero_resistance(state, target, "death_blow")?;
        let attacker = self.stat_without_skill(state, actor, Some(target), "deathblow_chance", "")?;
        deathblow_gate(self.game.rules.deathblow_chance as f32, attacker, resistance)
    }
    /// Native489c50 ->5000b0 ->466f80 reads the target's resistance cache
    /// without an incoming effect context. Only context-independent modifier
    /// rules are certified here; do not substitute effect-specific conditions.
    pub(crate) fn ai_hero_resistance(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
        kind: &str,
    ) -> Result<f32, String> {
        // Linux e07820 maps the authored resistance ID via d24060, then
        // tail-calls the same Actor::GetResistance d58410 cache read. Bleed
        // has no effect-context or extra RNG branch; keep the cache-rule
        // restrictions below before reusing the ordinary Hero arithmetic.
        let kind = if kind == "blight" { "poison" } else { kind };
        if !["stun","disease","bleed","poison","debuff","move"].contains(&kind) {
            return Err("无法预测: AI resistance metric type not aligned".into());
        }
        if let Some(b) = self.buffs(state, target)?.iter().find(|b| {
            b.stat == "resistance"
                && (b.sub.is_empty() || b.sub == kind)
                //463b90/46e3d0 ->Hero5b9a10 is a self-only quirk tag
                //predicate already aligned by ordinary initiative samples.
                && !["always", "never", "always_false", "is_vampire"].contains(&b.rule.as_str())
        }) {
            return Err(format!(
                "无法预测: context-dependent AI resistance cache not aligned: {} rule {}",
                b.id, b.rule
            ));
        }
        self.hero_resistance(state, actor, target, skill, kind)
    }
    /// Preserve original sub-type scoping for effect contexts. Unknown Buff
    /// conditions still fail instead of silently dropping a modifier.
    pub fn effect_modifier(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
        stat: &str,
        sub: &str,
    ) -> Result<f32, String> {
        self.modifier(
            state,
            actor,
            target,
            skill,
            &self.buffs(state, actor)?,
            stat,
            sub,
        )
    }

    pub(crate) fn effect_chance(
        &self, state: &BattleState, performer: &Actor, target: &Actor, skill: &Skill,
        effect: &str, base: f32,
    ) -> Result<f32, String> {
        // 4c5356 seeds the threshold with the effect's chance. 4c538d
        // to 4c53ae adds each active type-95 row for this effect in order.
        let mut chance = base;
        for buff in self.buffs(state, performer)?.iter() {
            if self.matches_stat(performer, buff, "effect_chance", effect)
                && self.active(state, performer, target, skill, buff)?
            {
                chance += buff.amount;
            }
        }
        Ok(chance)
    }

    pub(crate) fn attachment_duration_modifier(
        &self,
        state: &BattleState,
        performer: &Actor,
        target: &Actor,
        skill: Option<&Skill>,
        new_buff_rule: u32,
    ) -> Result<f32, String> {
        // Steam 4ca361 selects Actor+cc4 for rule 25 and Actor+cc8
        // otherwise. Registration 77d57/77dc7 names these slots 85/86.
        let stat = if new_buff_rule == 25 { "riposte_duration_percent" } else { "buff_duration_percent" };
        match skill {
            Some(skill) => self.effect_modifier(state, performer, target, skill, stat, ""),
            None => self.contextless_modifier(state, performer, stat),
        }
    }
    /// Duration-scope routing in Actor+cc4/cc8 is not yet aligned. Reject
    /// every nonzero modifier, including an unrecognized sub-type, instead
    /// of accidentally treating an unmatched sub-type as zero.
    pub fn require_unmodified_buff_duration(
        &self,
        state: &BattleState,
        actor: &Actor,
    ) -> Result<(), String> {
        if self
            .buffs(state, actor)?
            .iter()
            .any(|b| b.stat == "buff_duration_percent" && b.amount != 0.0)
        {
            return Err("无法预测: scoped Buff duration modifier not aligned".into());
        }
        Ok(())
    }
    pub fn damage_received(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        let buffs = self.buffs(state, target)?;
        if state.steam_qualification.is_none() && self.modifier(
            state,
            target,
            actor,
            skill,
            &buffs,
            "damage_reflect_percent",
            "",
        )? != 0.0
        {
            return Err("无法预测: reflected damage application not implemented yet".into());
        }
        Ok(1.0
            + self.modifier(
                state,
                target,
                actor,
                skill,
                &buffs,
                "damage_received_percent",
                "",
            )?)
    }
    pub fn healing(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
    ) -> Result<HealingStats, String> {
        let source = if skill.target.multi { "hero_skill_multi_target" } else { "hero_skill" };
        let hero = actor.hero.as_ref().ok_or("native healing Hero definition absent")?;
        let rank = hero.skills.iter().find(|entry| entry.id == skill.id)
            .ok_or("native healing skill rank absent")?.trained_rank;
        let doc = self.game.hero_document(&actor.class)?;
        let record = doc.records_keyed("combat_skill").find(|row| {
            dd_data::combat::text(row, "id").ok() == Some(skill.id.as_str())
                && number(row, "level", 0).ok() == Some(rank as f32)
        }).ok_or("original healing skill record absent")?;
        let can_crit = match record.param("can_crit_heal") {
            None => true, // The native CombatSkill constructor initializes this flag.
            Some(flag) => match flag.values.first().map(|value| value.text.as_str()) {
                Some(value) if value.eq_ignore_ascii_case("true") => true,
                Some(value) if value.eq_ignore_ascii_case("false") => false,
                _ => return Err("无法预测: invalid original .can_crit_heal".into()),
            },
        };
        self.healing_for_source(state, actor, target, skill, source, can_crit)
    }

    pub(crate) fn healing_for_source(
        &self, state: &BattleState, actor: &Actor, target: &Actor, skill: &Skill, source: &str, can_crit: bool,
    ) -> Result<HealingStats, String> {
        let controlled = state.input_context.steam_boss_rules && actor.key.side == Side::Monsters
            && actor.hero.is_some() && target.key.side == actor.key.side;
        if !controlled && (actor.key.side != Side::Heroes || target.key.side != Side::Heroes) {
            return Err("无法预测: non-Hero healing execution not implemented yet".into());
        }
        for hero in [actor, target].into_iter().filter(|actor| actor.hero.is_some()) {
            for field in ["affliction_type_id","virtue_type_id"] {
                let id=string(state,hero,field)?;
                if !matches!(id,""|"depressed") && !crate::resolve::supports_virtue(state, self.game, id)
                    && !crate::resolve::steam_affliction(state, self.game, id) {
                    return Err(format!("无法预测: healing trait {id} is outside the development-validated candidate"));
                }
            }
        }
        if state.steam_qualification.is_none() {
            crate::trait_turns::require_empty_healing_reactions(state,self.game,actor,target,skill)?;
        }
        let buffs = self.buffs(state, actor)?;
        let recipient = self.buffs(state, target)?;
        let modifier = |a: &Actor, t: &Actor, bs: &[Buff], stat: &str, sub: &str| {
            self.modifier(state, a, t, skill, bs, stat, sub)
        };
        let base = target.definition.stats.hp as f32
            + modifier(target, actor, &recipient, "combat_stat_add", "max_hp")?;
        let maximum_hp =
            base + modifier(target, actor, &recipient, "combat_stat_multiply", "max_hp")? * base;
        let percent = 1.0
            + modifier(target, actor, &recipient, "hp_heal_received_percent", source)?
            + modifier(actor, target, &buffs, "hp_heal_percent", source)?;
        let flat = modifier(actor, target, &buffs, "hp_heal_amount", source)?;
        Ok(HealingStats {
            maximum_hp,
            percent,
            flat,
            received_flat: modifier(target, actor, &recipient, "hp_heal_amount_received", source)?,
            critical_add: modifier(actor, target, &buffs, "heal_crit_chance_add", "")?,
            critical_multiplier: modifier(actor, target, &buffs, "heal_crit_chance_multiply", "")?,
            can_crit,
            source: source.into(),
        })
    }
    pub(crate) fn live_retarget_impossible(
        &self,
        state: &BattleState,
        actor: &Actor,
        friendly: bool,
    ) -> Result<bool, String> {
        let stat = if friendly { "random_target_friendly_chance" } else { "random_target_attack_chance" };
        Ok(self.buffs(state, actor)?.iter()
            .filter(|buff| buff.stat == stat && buff.sub.is_empty())
            .all(|buff| buff.amount.is_finite() && buff.amount <= 0.0))
    }

    pub(crate) fn live_self_skill_unblocked(&self, state: &BattleState, actor: &Actor) -> Result<bool, String> {
        Ok(self.buffs(state, actor)?.iter().all(|buff| {
            buff.stat != "disable_combat_skill_attribute" || buff.amount == 0.0
        }))
    }

    pub(crate) fn individually_disabled(
        &self, state: &BattleState, actor: &Actor, skill_id: &str,
    ) -> Result<bool, String> {
        let buffs = self.buffs(state, actor)?;
        let matching = buffs.iter().filter(|buff| buff.stat == "disable_combat_skill" && buff.sub == skill_id);
        let Some(skill) = actor.definition.skills.iter().find(|skill| skill.id == skill_id) else { return Ok(false) };
        let mut total = None;
        for buff in matching {
            if self.active(state, actor, actor, skill, buff)? {
                *total.get_or_insert(0.0f32) += buff.amount;
            }
        }
        Ok(total.is_some_and(|amount| amount >= 0.0))
    }

    pub(crate) fn disabled_skill_attributes(&self, state: &BattleState, actor: &Actor) -> Result<Option<u32>, String> {
        let buffs = self.buffs(state, actor)?;
        let mut mask = 0;
        for buff in buffs.iter().filter(|buff| buff.stat == "disable_combat_skill_attribute" && buff.amount != 0.0) {
            let bit = match buff.sub.as_str() {
                "stress" => 1,
                "heal" => 1 << 2,
                "guard" => 1 << 6,
                _ => return Ok(None),
            };
            if mask & bit == 0 && self.contextless_stat(state, actor, &buff.stat, &buff.sub)? > 0.0 {
                mask |= bit;
            }
        }
        Ok(Some(mask))
    }

    pub fn random_attack_chance(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        self.modifier(
            state,
            actor,
            target,
            skill,
            &self.buffs(state, actor)?,
            "random_target_attack_chance",
            "",
        )
    }
    pub fn random_friendly_chance(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        self.modifier(
            state,
            actor,
            target,
            skill,
            &self.buffs(state, actor)?,
            "random_target_friendly_chance",
            "",
        )
    }
    pub fn new(game: &'a GameData) -> Result<Self, String> {
        #[cfg(feature = "timing-profile")]
        let _timing = dd_data::telemetry024c::scope("shadow_resolver_new");
        let owner = game.shared_owner().filter(|_| game.overlay.prepared_valid004());
        if let Some(owner) = owner
            && let Some(data) = LAST_RESOLVER.with_borrow(|last| {
                let (generation, data) = last.as_ref()?;
                generation.ptr_eq(owner).then(|| data.upgrade()).flatten()
            })
        {
            return Ok(Self { game, riposte_actor: None, data });
        }
        let data = game.overlay.cached("shadow004:resolver", &[], || {
            let quirks = game.quirks()?;
            let trinkets = dd_data::library::json_library_arc(
                &game.overlay,
                "trinkets/",
                ".entries.trinkets.json",
                "entries",
            )?;
            let buffs: BTreeMap<_, _> = game
                .buffs
                .iter()
                .map(|(id, raw)| (id.clone(), Buff::original(raw)))
                .collect();
            let prepare = |library: &BTreeMap<String, Json>, trinket: bool| {
                library
                    .keys()
                    .map(|id| {
                        let kind = if trinket { "trinket" } else { "quirk" };
                        let result = (|| {
                            let source = dd_data::library::unique_json(
                                library,
                                id,
                                if trinket {
                                    "native Hero trinket"
                                } else {
                                    "native Hero quirk"
                                },
                            )?;
                            source["buffs"]
                                .as_array()
                                .ok_or_else(|| {
                                    format!("无法预测: original {kind} Buff list absent")
                                })?
                                .iter()
                                .map(|v| {
                                    let name = v.as_str().ok_or_else(|| {
                                        format!("invalid original {kind} Buff ID")
                                    })?;
                                    buffs
                                        .get(name)
                                        .ok_or_else(|| {
                                            format!("无法预测: missing original Buff {name}")
                                        })?
                                        .clone()
                                })
                                .collect()
                        })();
                        (id.clone(), result)
                    })
                    .collect()
            };
            Ok(ResolverData {
                darkness: Default::default(),
                enums: serde_json::from_str(include_str!("../schema/combat-enums-28063.json"))
                    .map_err(|e| e.to_string())?,
                has_turn_effects: game.buffs.values().any(|raw| {
                    raw.get(Activation::TURN_START).is_some() || raw.get(Activation::TURN_END).is_some()
                }),
                quirk_buffs: prepare(&quirks, false),
                trinket_buffs: prepare(&trinkets.0, true),
                set_trinkets: trinkets.0.iter()
                    .filter(|(_, item)| item.get("set_id").is_some_and(|value| {
                        value.as_str().is_none_or(|id| !id.is_empty())
                    }))
                    .map(|(id, _)| id.clone())
                    .collect(),
                quirks,
                buffs,
            })
        })?;
        if let Some(owner) = owner {
            LAST_RESOLVER.set(Some((owner.clone(), Arc::downgrade(&data))));
        }
        Ok(Self {
            game,
            riposte_actor: None,
            data,
        })
    }
    pub fn for_riposte(game: &'a GameData, actor: ActorKey) -> Result<Self, String> {
        let mut resolver = Self::new(game)?;
        resolver.riposte_actor = Some(actor);
        Ok(resolver)
    }
    fn enum_name(&self, category: &str, index: u32) -> Result<&str, String> {
        if self.game.overlay.steam_28385 {
            let table = match category {
                "stat_type" => crate::steam_buff_registry::STATS,
                "rule_type" => crate::steam_buff_registry::RULES,
                "buff_source" => crate::steam_buff_registry::SOURCES,
                _ => return Err(format!("Unknown Steam Buff registry {category}")),
            };
            return table.get(index as usize).copied()
                .ok_or_else(|| format!("无法预测: native {category} {index} unrecognized"));
        }
        self.data.enums["enums"][category]["values"]
            .get(index as usize)
            .and_then(|v| v["name"].as_str())
            .ok_or_else(|| format!("无法预测: native {category} {index} unrecognized"))
    }
    pub(crate) fn steam_passive_trinkets(
        &self, equipped: &[(&str, &[u32])], live: &[Json],
        assumptions: &mut std::collections::BTreeSet<String>,
    ) -> Result<Vec<crate::trinket_events::EquippedBuff>, String> {
        let library = dd_data::library::json_library_arc(
            &self.game.overlay, "trinkets/", ".entries.trinkets.json", "entries",
        )?;
        let mut expected = Vec::new();
        let mut grown = BTreeMap::new();
        let mut sets = BTreeMap::new();
        let mut items = std::collections::BTreeSet::new();
        for &(item, growth) in equipped {
            let entry = dd_data::library::unique_json(&library.0, item, "Steam trinket")?;
            let provider = dd_data::dson013::hash(item);
            if items.insert(item) {
                if let Err(reason) = crate::trinket_events::qualify(self.game, entry) {
                    if !self.game.overlay.estimate_unmodeled {
                        return Err(format!("{reason}（{item}）"));
                    }
                    assumptions.insert(format!("饰品 {item} 的部分触发条件尚待确认，已载入常驻属性（{reason}）"));
                }
                let buffs = self.data.trinket_buffs.get(item).ok_or("缺少原版饰品加成。")?;
                expected.extend(buffs.as_ref().map_err(Clone::clone)?.iter().map(|buff| (6, provider, buff)));
                if let Some(set) = entry["set_id"].as_str().filter(|id| !id.is_empty()) {
                    *sets.entry(set).or_insert(0) += 1;
                }
            }
            // 48224e appends the growth vector on every refresh while
            // 486690 preserves earlier already-attached rows of worn IDs.
            let catalog = crate::trinket_events::quest_growth_catalog(self.game, entry)?;
            for &id in catalog.values() {
                let buff = self.data.buffs.get(id).ok_or("missing original equipment growth Buff")?
                    .as_ref().map_err(Clone::clone)?;
                grown.insert((provider, id), buff);
            }
            for &hash in growth {
                let id = catalog.get(&hash).copied().ok_or("unknown original equipment growth Buff hash")?;
                expected.push((6, provider, grown[&(provider, id)]));
            }
        }
        for (set, _) in sets.into_iter().filter(|&(_, pieces)| pieces >= 2) {
            // 481c95 excludes identical pieces. 482151 attaches the active
            // set's rows as source 7, with the set hash as the provider.
            let definition = crate::trinket_events::set_definition(self.game, set)?;
            let provider = dd_data::dson013::hash(set);
            for id in definition["buffs"].as_array().ok_or("missing trinket set Buff list")? {
                let id = id.as_str().ok_or("invalid trinket set Buff ID")?;
                let buff = self.data.buffs.get(id).ok_or("missing native trinket set Buff")?
                    .as_ref().map_err(Clone::clone)?;
                expected.push((7, provider, buff));
            }
        }
        let mut ordered = Vec::new();
        for row in live.iter().filter(|row| matches!(row["source"].as_u64(), Some(6 | 7))) {
            let id = row["id"].as_str().ok_or("实机饰品效果编号无效。")?;
            let mismatch = || format!("实机饰品效果与已装备饰品的常驻定义不同（{id}）。");
            let source = row["source"].as_u64().and_then(|n| u8::try_from(n).ok()).ok_or_else(mismatch)?;
            let provider = row["sourcedata_number"].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(mismatch)?;
            let buff = if let Some(index) = expected.iter().position(|&(kind, owner, buff)| {
                source == kind && provider == owner && buff.id == id
            }) {
                expected.remove(index).2
            } else if source == 6 {
                *grown.get(&(provider, id)).ok_or_else(mismatch)?
            } else {
                return Err(mismatch());
            };
            let definition = &self.game.buffs[id];
            if !matches!(buff.stat.as_str(),
                "combat_stat_add" | "combat_stat_multiply" | "resistance"
                | "bleed_chance" | "poison_chance" | "stun_chance" | "move_chance" | "debuff_chance"
                | "effect_chance" | "deathblow_chance" | "crit_dmg_add" | "crit_dmg_multiply"
                | "hp_heal_percent" | "hp_heal_received_percent" | "resolve_check_percent"
                | "damage_received_percent" | "damage_reflect_percent"
                | "transfer_buff_from_attacker_chance" | "transfer_debuff_from_attacker_chance"
                | "stress_dmg_percent" | "stress_dmg_received_percent" | "stress_heal_percent"
                | "stress_heal_received_percent" | "scouting_chance" | "party_surprise_chance"
                | "monsters_surprise_chance" | "food_consumption_percent" | "starving_damage_percent"
                | "remove_negative_quirk_chance" | "resolve_xp_bonus_percent"
                | "hp_dot_burn_amount_percent" | "guard_blocked" | "ignore_protection"
                | "guard_duration_percent" | "guard_duration_received_percent"
                | "hp_dot_poison_duration_percent" | "hp_heal_dot_duration_received_percent"
                | "ignore_stealth" | "crit_received_chance" | "random_target_attack_chance"
                | "wildfire_apply_adjacent_targets"
            ) {
                if !self.game.overlay.estimate_unmodeled {
                    return Err(format!("尚未支持饰品效果的属性类型（{id}）。"));
                }
                assumptions.insert(format!("饰品效果 {id} 已按实机属性 {} 载入，触发结果待确认", buff.stat));
            }
            let enum_field = |field: &str, category| {
                row[field].as_u64().and_then(|n| u32::try_from(n).ok())
                    .and_then(|n| self.enum_name(category, n).ok())
            };
            let float_field = |field: &str| row[field].as_f64().map(|n| (n as f32).to_bits());
            if row["saved"] != false || row["duration"] != -1 || row["duration_type"] != "after_turn"
                || definition["remove_if_not_active"] == true || row["remove_if_not_active"] != false
                || row["remove_on_battle_complete"] != false || row["target"] != 0
                || row["source_guid"] != 0 || row["source_class_id"] != 0
                || row["guarded_guid"] != 0 || row["damage_source_type"] != 0
                || enum_field("stat_type", "stat_type") != Some(buff.stat.as_str())
                || row["stat_sub_type"] != buff.sub || float_field("amount") != Some(buff.amount.to_bits())
                || enum_field("rule", "rule_type") != Some(buff.rule.as_str())
                || row["is_false_rule"] != buff.invert || row["ruledata_string"] != buff.text
                || float_field("ruledata_number") != Some(buff.threshold.to_bits())
            {
                return Err(mismatch());
            }
            ordered.push(crate::trinket_events::EquippedBuff { source, provider, id: id.to_owned() });
        }
        if let Some((_, _, buff)) = expected.first() {
            return Err(format!("实机缺少已装备饰品的常驻效果（{}）。", buff.id));
        }
        Ok(ordered)
    }

    fn buffs(&self, state: &BattleState, actor: &Actor) -> Result<Arc<[Buff]>, String> {
        let blocks = || {
            if state.steam_qualification.is_none() || state.route_loot.is_none() {
                return None;
            }
            let canonical = state.actors.iter().find(|a| a.key == actor.key)?;
            if canonical.document != actor.document
                || canonical.actor_path != actor.actor_path
                || actor.actor_path.strip_suffix("/actor") != Some(actor.path.as_str())
            {
                return None;
            }
            Some((
                state
                    .properties
                    .object_block(&actor.document, &actor.path)?,
                state
                    .properties
                    .object_block("persist.game.json", "/base_root")?,
            ))
        };
        let Some((block, options)) = blocks() else {
            return self.collect_buffs(state, actor).map(Arc::from);
        };
        let settlement = state.input_context.stop_at_settlement;
        // Runtime effects and death-door flags can change without a write to
        // the persistent actor. Keep immutable row handles in their actual
        // order: a subsequent edit detaches the changed node via Arc::make_mut.
        let runtime = state.live_runtime_buffs.get(&actor.key).map_or(&[][..], Vec::as_slice);
        let fallen_at_door = state.input_context.fallen_at_deaths_door.contains(&actor.key);
        let recovery_rows = state.input_context.steam_recovery_rows_observed;
        let equipment = crate::trinket_events::passive_equipment(state, actor.key.guid);
        let hit = BUFF_CACHE.with_borrow(|cache| {
            cache
                .iter()
                .rev()
                .find(|e| {
                    e.actor.as_ptr() == Arc::as_ptr(block)
                        && e.options.as_ptr() == Arc::as_ptr(options)
                        && match (&e.equipment, equipment) {
                            (None, None) => true,
                            (Some(cached), Some(current)) =>
                                std::ptr::addr_eq(cached.as_ptr(), Arc::as_ptr(current)),
                            _ => false,
                        }
                        && e.rules.as_ptr() == Arc::as_ptr(&self.data)
                        && e.class == actor.class
                        && e.hero == actor.hero.is_some()
                        && e.settlement == settlement
                        && e.fallen_at_door == fallen_at_door
                        && e.recovery_rows == recovery_rows
                        && e.runtime.len() == runtime.len()
                        && e.runtime.iter().zip(runtime).all(|(a, b)| a.shares_storage(b))
                })
                .map(|e| e.value.clone())
        });
        if let Some(buffs) = hit {
            return Ok(buffs);
        }
        let value: Arc<[Buff]> = self.collect_buffs(state, actor)?.into();
        BUFF_CACHE.with_borrow_mut(|cache| {
            if cache.len() >= 32 {
                cache.retain(|e| e.actor.strong_count() > 0 && e.options.strong_count() > 0
                    && e.equipment.as_ref().is_none_or(|rows| rows.strong_count() > 0));
                if cache.len() >= 32 {
                    cache.remove(0);
                }
            }
            cache.push(BuffEntry {
                rules: Arc::downgrade(&self.data),
                actor: Arc::downgrade(block),
                options: Arc::downgrade(options),
                runtime: runtime.into(),
                fallen_at_door,
                recovery_rows,
                equipment: equipment.map(Arc::downgrade),
                class: actor.class.clone(),
                hero: actor.hero.is_some(),
                settlement,
                value: value.clone(),
            });
        });
        Ok(value)
    }
    fn collect_buffs(&self, state: &BattleState, actor: &Actor) -> Result<Vec<Buff>, String> {
        #[cfg(feature = "timing-profile")]
        let _timing = dd_data::telemetry024c::scope("shadow_resolve_buffs");
        let mut out = vec![];
        let add_library = |out: &mut Vec<Buff>, id: &str| -> Result<(), String> {
            out.push(
                self.data
                    .buffs
                    .get(id)
                    .ok_or_else(|| format!("无法预测: missing original Buff {id}"))?
                    .clone()?,
            );
            Ok(())
        };
        let add_trait_buff = |out: &mut Vec<Buff>, id: &str| -> Result<(), String> {
            if self.game.overlay.steam_28385 {
                let raw = dd_data::library::unique_json(&self.game.buffs, id, "permanent Resolve Buff")?;
                let rule = json_string(raw, "rule_type")?;
                let native = crate::steam_buff_registry::permanent_trait_rule(rule, raw["is_false_rule"] == true)?;
                if native as usize == crate::steam_buff_registry::RULES.len() {
                    return Ok(());
                }
            }
            add_library(out, id)
        };
        if actor.hero.is_some() {
            //Load5b5cde ->46cbf0 rebuilds source3/duration-1 Buffs in
            //trait-list order before the virtue list. They are absent from
            //actor/buff_group. Original39 proves depressed's next-round
            //SPD-3; native95e8b0 uses the same ordered list for abusive.
            // Positive reactions retain their separate refusal gates.
            let affliction = string(state, actor, "affliction_type_id")?;
            let virtue = string(state, actor, "virtue_type_id")?;
            if !affliction.is_empty() && !virtue.is_empty() {
                return Err("无法预测: conflicting permanent trait Buffs".into());
            }
            if !affliction.is_empty() {
                if !state.input_context.stop_at_settlement && !matches!(affliction, "depressed" | "abusive")
                    && !crate::resolve::steam_affliction(state, self.game, &affliction)
                {
                    return Err("无法预测: permanent Buffs for this affliction not aligned".into());
                }
                let definition =
                    dd_data::library::unique_json(&self.game.traits, affliction, "affliction")?;
                if definition["overstress_type"] != "affliction" {
                    return Err("无法预测: affliction definition kind differs".into());
                }
                for id in definition["buff_ids"]
                    .as_array()
                    .ok_or("affliction Buff IDs absent")?
                {
                    add_trait_buff(&mut out, id.as_str().ok_or("affliction Buff ID invalid")?)?;
                }
            }
            if !virtue.is_empty() {
                if !state.input_context.stop_at_settlement && !crate::resolve::supports_virtue(state, self.game, &virtue) {
                    return Err("无法预测: permanent Buffs for this virtue not aligned".into());
                }
                let definition =
                    dd_data::library::unique_json(&self.game.traits, virtue, "virtue")?;
                if definition["overstress_type"] != "virtue" {
                    return Err("无法预测: virtue definition kind differs".into());
                }
                for id in definition["buff_ids"]
                    .as_array()
                    .ok_or("virtue Buff IDs absent")?
                {
                    add_trait_buff(&mut out, id.as_str().ok_or("virtue Buff ID invalid")?)?;
                }
            }
            // Hero::Load5b5dd1..5b5dfc reconstructs permanent death-door
            // Buffs before loading quirks. These source9 rows are absent
            // from the serialized actor/buff_group, not absent at runtime.
            // The imported runtime already rejects +1296 rank overrides.
            // ApplyStressDamage can use a fallen source's cached modifiers
            // until the party death pass detaches it. It guards the recipient only.
            let attached_steam_actor = state.steam_qualification.is_some() && state.route_loot.is_some()
                && state.actors.iter().any(|member| member.key == actor.key);
            if !attached_steam_actor && crate::lifecycle::hero_is_dead(state, actor)? {
                return Err("无法预测: permanent Buffs of a dead Hero not aligned".into());
            }
            let visited = boolean(state, actor, "visited_deaths_door")?;
            let heart = boolean(state, actor, "has_had_heart_attack")?;
            if state.hp(actor.key)? == 0.0 || state.input_context.fallen_at_deaths_door.contains(&actor.key) {
                //46c9b0 copies class+260..268 as permanent source9.
                //It is independent of the optional recovery-debuff switch.
                let doc = self.game.hero_document(&actor.class)?;
                let records = doc.records_keyed("deaths_door").collect::<Vec<_>>();
                if records.len() != 1 {
                    return Err("无法预测: unique native death-door class data unavailable".into());
                }
                for id in &records[0]
                    .param("buffs")
                    .ok_or("无法预测: native active death-door Buff list absent")?
                    .values
                {
                    add_library(&mut out, &id.text)?;
                }
            } else if (visited || heart) && !state.input_context.steam_recovery_rows_observed {
                let enabled = crate::death_door::recovery_debuffs_enabled(state.properties.value(
                    "persist.game.json", crate::death_door::RECOVERY_DEBUFFS_OPTION,
                )?)?;
                if enabled {
                    if heart && !(state.steam_qualification.is_some() && state.route_loot.is_some()) {
                        return Err(
                            "无法预测: heart-attack permanent recovery Buffs not aligned".into(),
                        );
                    }
                    let doc = self.game.hero_document(&actor.class)?;
                    let record = doc
                        .records_keyed("deaths_door")
                        .next()
                        .ok_or("无法预测: original death-door class data missing")?;
                    for id in &record
                        .param(if heart { "recovery_heart_attack_buffs" } else { "recovery_buffs" })
                        .ok_or("无法预测: original recovery Buff list missing")?
                        .values
                    {
                        add_library(&mut out, &id.text)?;
                    }
                }
            }
            let quirks_path = format!("{}/quirks", actor.path);
            for quirk in state.properties.child_nodes(&actor.document, &quirks_path)? {
                let id = &quirk.name;
                let buffs = self.data.quirk_buffs.get(id)
                    .ok_or_else(|| format!("missing native Hero quirk {id}"))?;
                out.extend_from_slice(buffs.as_ref().map_err(Clone::clone)?);
            }
            if let Some(buffs) = crate::trinket_events::passive_equipment(state, actor.key.guid) {
                for buff in buffs.iter() {
                    add_library(&mut out, &buff.id)?;
                }
            } else {
                let item_path = format!("{}/trinkets/items", actor.path);
                for index in state.properties.children(&actor.document, &item_path)? {
                    let item = format!("trinkets/items/{index}");
                    if string(state, actor, &format!("{item}/type"))? != "trinket" {
                        return Err("无法预测: unexpected Hero trinket item type".into());
                    }
                    let id = string(state, actor, &format!("{item}/id"))?;
                    if self.data.set_trinkets.contains(id) {
                        return Err(format!("无法预测: trinket set without live Buff qualification ({id})"));
                    }
                    let buffs = self.data.trinket_buffs.get(id)
                        .ok_or_else(|| format!("missing native Hero trinket {id}"))?;
                    out.extend_from_slice(buffs.as_ref().map_err(Clone::clone)?);
                    match state.properties.value(
                        &actor.document,
                        &format!("{}/{item}/added_buffs", actor.path),
                    )? {
                        Value::Words(values) if values.is_empty() => {}
                        _ => {
                            return Err(format!(
                                "无法预测: grown native trinket Buffs for {id} not modeled"
                            ));
                        }
                    }
                }
            }
        }
        // The native stat refresh visits active Buffs in group order,
        // including runtime-only companion and raid modifier rows.
        let mut runtime = state.live_runtime_buffs.get(&actor.key).into_iter().flatten()
            .filter(|row| runtime_stat_buff(row))
            .map(|row| {
                let guid = row.name.parse::<u32>().map_err(|_| "invalid runtime stat Buff GUID")?;
                let Value::String(id) = row.at("id")?.value()? else {
                    return Err("invalid runtime stat Buff identifier".into());
                };
                Ok((guid, id.as_str()))
            })
            .collect::<Result<Vec<_>, String>>()?;
        runtime.sort_unstable_by_key(|(guid, _)| *guid);
        let mut runtime = runtime.into_iter().peekable();
        let local = actor.actor_path.strip_suffix("/actor") == Some(actor.path.as_str());
        let cache_rows = local && state.route_loot.is_some() && state.steam_qualification.is_some();
        for row in state.properties.buff_rows(actor)? {
            let id = &row.name;
            if runtime.peek().is_some() {
                let guid = id.parse::<u32>().map_err(|_| "invalid serialized Buff GUID")?;
                while let Some((_, runtime_id)) = runtime.next_if(|(runtime_guid, _)| *runtime_guid < guid) {
                    add_library(&mut out, runtime_id)?;
                }
                if runtime.peek().is_some_and(|(runtime_guid, _)| *runtime_guid == guid) {
                    return Err("无法预测: duplicate runtime stat Buff GUID".into());
                }
            }
            let address = Arc::as_ptr(row.storage());
            let slot = (address.addr() >> 4) % BUFF_SLOTS;
            if cache_rows && let Some(buff) = BUFF_ROWS.with_borrow(|cache| {
                let entry = cache[slot].as_ref()?;
                (entry.row.as_ptr() == address && entry.rules.as_ptr() == Arc::as_ptr(&self.data))
                    .then(|| entry.value.clone())
            }) {
                out.push(buff);
                continue;
            }
            // A group has a fixed parent for all nine columns. Fall back to
            // the full lookup for noncanonical layouts and native diagnostics.
            let column = |name: &str| if local { row.field(name) } else { None };
            let path = |name: &str| format!("actor/buff_group/{id}/{name}");
            let text = |name: &str| match column(name) {
                Some(Value::String(s)) => Ok(s.as_str()),
                _ => string(state, actor, &path(name)),
            };
            let number = |name: &str| match column(name) {
                Some(Value::Uint32(n)) => Ok(*n),
                _ => uint(state, actor, &path(name)),
            };
            let amount = |name: &str| match column(name) {
                Some(Value::Float32 { bits, .. }) => Ok(f32::from_bits(*bits)),
                _ => float(state, actor, &path(name)),
            };
            let definition_id = text("id")?;
            let additional_effects = match self.data.buffs.get(definition_id) {
                Some(Ok(entry)) => entry.additional_effects.clone(),
                Some(Err(reason)) if self.game.buffs.get(definition_id)
                    .is_some_and(|value| Activation::additional_effect_fields().any(|key| value.get(key).is_some())) => {
                    return Err(reason.clone());
                }
                _ => None,
            };
            let b = Buff(Arc::new(BuffData {
                id: format!("native:{id}:{definition_id}"),
                stat: self.enum_name("stat_type", number("stat_type")?)?.into(),
                sub: text("stat_sub_type")?.into(),
                riposte_source: number("source")? == 14,
                additional_effects,
                amount: amount("amount")?,
                rule: self.enum_name("rule_type", number("rule")?)?.into(),
                invert: match column("is_false_rule") {
                    Some(Value::Bool(b)) => *b,
                    _ => boolean(state, actor, &path("is_false_rule"))?,
                },
                text: text("ruledata_string")?.into(),
                threshold: amount("ruledata_number")?,
            }));
            if cache_rows {
                BUFF_ROWS.with_borrow_mut(|cache| {
                    cache[slot] = Some(SerializedBuff {
                        rules: Arc::downgrade(&self.data),
                        row: Arc::downgrade(row.storage()),
                        value: b.clone(),
                    });
                });
            }
            out.push(b);
        }
        for (_, id) in runtime { add_library(&mut out, id)?; }
        Ok(out)
    }
    ///AI487d6e reads the actor's current maximum-HP statistic before choosing
    ///a skill. Do not evaluate skill/target-dependent maximum-HP Buffs using
    ///a guessed selection context. Unconditional stats share the existing
    ///native f32 maximum-HP calculation, without rounding its denominator.
    pub(crate) fn ai_hp_fraction(&self, state: &BattleState, actor: &Actor) -> Result<f32, String> {
        let fraction = if actor.key.side == Side::Heroes
            && (state.input_context.boss_rules() || state.steam_qualification.is_some())
        {
            state.hp(actor.key)? / self.hp_reaction_maximum(state, actor)?
        } else {
            self.monster_skill_hp_fraction(state, actor)?
        };
        Ok(fraction.max(0.0))
    }
    /// Battle::GetIsSkillBattleValid uses the same native HP statistic, but
    /// does not apply the AI-desire function's additional max(0) operation.
    pub(crate) fn monster_skill_hp_fraction(&self, state: &BattleState, actor: &Actor) -> Result<f32, String> {
        if actor.key.side != Side::Monsters {
            return Err("无法预测: AI health ratio outside Monster context".into());
        }
        if self.buffs(state, actor)?.iter().any(|b| {
            b.sub == "max_hp"
                && ["combat_stat_add", "combat_stat_multiply"].contains(&b.stat.as_str())
                && !["always", "never", "always_false"].contains(&b.rule.as_str())
        }) {
            return Err(
                "无法预测: conditional AI maximum HP needs original selected context".into(),
            );
        }
        if let Some(skill) = actor.definition.skills.first() {
            return self.hp_fraction(state, actor, actor, skill);
        }
        if (state.input_context.stop_at_settlement || state.steam_qualification.is_some())
            && self.buffs(state, actor)?.iter().all(|buff| buff.sub != "max_hp")
        {
            return Ok(state.hp(actor.key)? / self.base_maximum_hp(state, actor)?);
        }
        Err("无法预测: AI health ratio actor has no skill context".into())
    }
    pub(crate) fn maximum_hp(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
    ) -> Result<f32, String> {
        let buffs = self.buffs(state, actor)?;
        if buffs.iter().any(|b| {
            b.sub == "max_hp"
                && ["combat_stat_add", "combat_stat_multiply"].contains(&b.stat.as_str())
                && ["hpbelow", "hpabove", "target_hpbelow", "target_hpabove"]
                    .contains(&b.rule.as_str())
        }) {
            return Err("无法预测: recursive HP-conditional maximum HP Buff".into());
        }
        let base = self.base_maximum_hp(state, actor)?
            + self.modifier(
                state,
                actor,
                target,
                skill,
                &buffs,
                "combat_stat_add",
                "max_hp",
            )?;
        let maximum = base
            + self.modifier(
                state,
                actor,
                target,
                skill,
                &buffs,
                "combat_stat_multiply",
                "max_hp",
            )? * base;
        if !maximum.is_finite() || maximum < 1.0 {
            return Err("无法预测: maximum HP outside verified native stat bounds".into());
        }
        // Native463dad calls4aa1b0 with clamp enabled and uses the fractional
        // stat directly, without rounding the denominator to an integer.
        Ok(maximum)
    }
    fn hp_fraction(&self,state:&BattleState,actor:&Actor,target:&Actor,skill:&Skill)->Result<f32,String>{
        Ok(state.hp(actor.key)? / self.maximum_hp(state,actor,target,skill)?)
    }
    pub(crate) fn hp_reaction_maximum(&self,state:&BattleState,actor:&Actor)->Result<f32,String>{
        if self.buffs(state,actor)?.iter().any(|b| b.sub=="max_hp"
            && ["combat_stat_add","combat_stat_multiply"].contains(&b.stat.as_str())
            && !["always","never","always_false","no_trinkets","quest_uses_remaining_above"].contains(&b.rule.as_str())) {
            return Err("无法预测: HP reaction maximum has unaligned cached conditional context".into());
        }
        if let Some(skill) = actor.definition.skills.first() {
            return self.maximum_hp(state, actor, actor, skill);
        }
        // Passive bodies still contribute their modified HP cap to the group.
        if actor.hero.is_some() || state.steam_qualification.is_none() {
            return Err("无法预测: HP reaction actor skill context absent".into());
        }
        let base = self.base_maximum_hp(state, actor)?
            + self.contextless_stat(state, actor, "combat_stat_add", "max_hp")?;
        let maximum = base + base * self.contextless_stat(state, actor, "combat_stat_multiply", "max_hp")?;
        if !maximum.is_finite() || maximum < 1.0 {
            return Err("invalid passive Monster maximum HP".into());
        }
        Ok(maximum)
    }
    /// 484f5b finds the first worn Item whose base Buff list contains this
    /// Buff's hash. 485081 compares its signed counter with equality allowed.
    fn quest_uses_at_threshold(&self, state: &BattleState, hero: &Actor, buff: &Buff) -> Result<bool, String> {
        let path = format!("{}/trinkets/items", hero.path);
        for index in state.properties.children(&hero.document, &path)? {
            let item = format!("trinkets/items/{index}");
            let id = string(state, hero, &format!("{item}/id"))?;
            let providers = self.data.trinket_buffs.get(id)
                .ok_or("missing original equipment Buff providers")?.as_ref().map_err(Clone::clone)?;
            if providers.iter().any(|provider| provider.id == buff.id) {
                let Value::Int32(count) = state.properties.value(&hero.document,
                    &format!("{path}/{index}/quest_uses_remaining"))? else {
                    return Err("invalid original equipment quest counter".into());
                };
                return Ok(*count as f32 >= buff.threshold);
            }
        }
        Ok(0.0 >= buff.threshold)
    }

    /// 5ceca0 and 5cec4a scan the Raid's shared inventory by native ID
    /// or item-type hash and only count entries with positive amounts.
    fn has_inventory_item(state: &BattleState, buff: &Buff) -> bool {
        let expected = dd_data::dson013::hash(&buff.text);
        state.party.slots.iter().filter_map(|slot| slot.item.as_ref()).any(|item| {
            let key = if buff.rule == "has_item_id" { &item.id } else { &item.item_type };
            item.amount > 0 && dd_data::dson013::hash(key) == expected
        })
    }

    // Linux953c70/9543e0: no_trinkets is valid only when the Hero's
    // equipped inventory has zero items. Invalid rules stay inactive even
    // when inverted. Positive ordinary entries suffice to prove nonempty;
    // zero/unknown entry amounts are not silently treated as an empty slot.
    fn no_trinkets(&self, state: &BattleState, actor: &Actor) -> Result<bool, String> {
        if actor.key.side != Side::Heroes {
            return Err("无法预测: no_trinkets on a non-Hero".into());
        }
        let entries = state.properties.children(
            &actor.document, &format!("{}/trinkets/items", actor.path),
        )?;
        for index in &entries {
            // Inventory::Item::Save uses the signed writer (5c10b7/5c10bd,
            // slot90). Keep that registered type; never reinterpret it asu32.
            let path = format!("{}/trinkets/items/{index}/amount", actor.path);
            let Value::Int32(amount) = state.properties.value(&actor.document, &path)? else {
                return Err("无法预测: expected native int32 equipped item amount".into());
            };
            if *amount <= 0 {
                return Err("无法预测: no_trinkets needs positive native item amounts".into());
            }
        }
        Ok(entries.is_empty())
    }
    fn monster_type_minimum(
        &self, state: &BattleState, actor: &Actor, b: &Buff, cached: bool,
    ) -> Result<bool, String> {
        if actor.hero.is_none() || !b.threshold.is_finite() || b.threshold<0.0 || b.threshold>=u32::MAX as f32 {
            return Err("无法预测: Monster type count threshold out of range".into());
        }
        // Count the complete opposing party/type entries, including size-zero
        // actors. The validity gate here requires an active battle.
        if cached && let Some(types) = state.input_context.cached_stress_enemy_types.get(&actor.key.guid) {
            return Ok(types.get(&b.text).copied().unwrap_or_default() >= b.threshold as usize);
        }
        let count=state.actors.iter().filter(|a|a.key.side==Side::Monsters && a.hero.is_none())
            .flat_map(|a|&a.definition.mechanics.enemy_types).filter(|kind|*kind==&b.text).count();
        Ok(count>=b.threshold as usize)
    }
    // The original predicate queries the untyped stat cache. Riposte has a
    // separate source-and-duration check and subtype registrations have no flat slot.
    fn has_registered_buff(&self, state: &BattleState, actor: &Actor, name: &str) -> Result<bool, String> {
        if name == "riposte" {
            let mut active = false;
            for row in state.properties.buff_rows(actor)? {
                if row.at("source")?.value()? == &Value::Uint32(14) {
                    let Value::Int32(duration) = *row.at("duration")?.value()? else {
                        return Err("invalid native Riposte Buff duration type".into());
                    };
                    active |= duration != 0;
                }
            }
            return Ok(active);
        }
        let Some(stat) = crate::steam_buff_registry::STATS.iter().position(|&stat| stat == name) else {
            return Ok(false);
        };
        if crate::steam_buff_registry::subtyped(name) { return Ok(false); }
        // A Mod can author A depending on B and B depending on A. A private
        // call stack covers nested resolver instances within the same prediction.
        thread_local! {
            static QUERIES: std::cell::RefCell<Vec<(usize, ActorKey, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let key = (std::ptr::from_ref(state) as usize, actor.key, stat);
        QUERIES.with(|queries| {
            if queries.borrow().contains(&key) {
                return Err(format!("无法预测: recursive has_buff condition for {name}"));
            }
            queries.borrow_mut().push(key);
            let amount = self.contextless_stat(state, actor, name, "");
            queries.borrow_mut().pop();
            amount.map(|value| value > 0.0)
        })
    }

    fn initiative_edge(&self, state: &BattleState, owner: &Actor, last: bool) -> bool {
        // Scan the whole queue from the chosen end, then compare the first
        // matching slot with the cursor. Pre-filtering passed slots would
        // incorrectly grant activated_first to a second turn.
        let mut eligible = state.queue.iter().enumerate().filter_map(|(index, slot)| {
            let actor = state.actors.iter().find(|actor| Some(actor.key) == slot.actor)?;
            (actor.hero.is_some() == owner.hero.is_some() && !actor.is_corpse()).then_some((index, actor.key))
        });
        let slot = if last { eligible.next_back() } else { eligible.next() };
        slot.is_some_and(|(index, key)| index >= state.context.cursor as usize && key == owner.key)
    }

    fn active(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
        b: &Buff,
    ) -> Result<bool, String> {
        if self.game.overlay.steam_28385 {
            // Pass no skill for the separate type-95
            // scan. Matching fails before inversion, even for an exact ID.
            if b.stat == "effect_chance" && matches!(b.rule.as_str(), "skill" | "attacking_monster_type") {
                return Ok(false);
            }
            // Incoming
            // resistance has an attacker but no outgoing target.
            if matches!(b.stat.as_str(), "resistance" | "guard_blocked" | "guard_duration_received_percent"
                | "damage_received_percent")
                && needs_outgoing_target(&b.rule) {
                return Ok(false);
            }
            // These conditions require a Monster. Reject ordinary
            // Monsters as rule owners before inversion.
            if matches!(b.rule.as_str(), "monsterType" | "monsterSize" | "attacking_monster_type")
                && (actor.hero.is_none() || target.hero.is_some()) {
                return Ok(false);
            }
        }
        let rank = |a: &Actor| -> Result<u32, String> {
            if a.formation_mask == 0 {
                return Err("无法预测: empty native formation mask".into());
            }
            Ok(a.formation_mask.trailing_zeros())
        };
        if b.rule == "no_trinkets" && !self.no_trinkets(state, actor)? {
            return Ok(false);
        }
        let yes = match b.rule.as_str() {
            "always" | "no_trinkets" => true,
            "has_item_id" | "has_item_type" if state.steam_qualification.is_some() && actor.hero.is_some() =>
                Self::has_inventory_item(state, b),
            "quest_uses_remaining_above" if actor.hero.is_some() =>
                self.quest_uses_at_threshold(state, actor, b)?,
            // In battle, native rule 33 queries IsGuarded on the Buff owner.
            // Command's ordinary damage bounds carry no rule argument.
            "is_guarded" if actor.key.side == Side::Heroes && b.stat == "combat_stat_multiply"
                && matches!(b.sub.as_str(), "damage_low" | "damage_high")
                && b.text.is_empty() && b.threshold == 0.0 => crate::guarding::is_guarded(state, actor)?,
            "is_vampire" => self.hero_vampire(state, actor)?,
            "target_is_vampire" if state.steam_qualification.is_some() =>
                target.hero.is_some() && self.hero_vampire(state, target)?,
            "target_is_vampire" if state.input_context.stop_at_settlement && target.hero.is_some() =>
                self.hero_vampire(state, target)?,
            "is_guarded" if state.steam_qualification.is_some() => crate::guarding::is_guarded(state, actor)?,
            "is_guarding" if state.steam_qualification.is_some() => crate::guarding::is_guarding(state, actor.key)?,
            "target_is_guarding" if state.steam_qualification.is_some() => crate::guarding::is_guarding(state, target.key)?,
            "at_deaths_door" if actor.hero.is_some() => state.hp(actor.key)? == 0.0,
            "activated_first" | "activated_last" if state.steam_qualification.is_some() && actor.hero.is_some() =>
                self.initiative_edge(state, actor, b.rule == "activated_last"),
            "ondeathsdoorenter" if state.steam_qualification.is_some() && actor.hero.is_some() =>
                state.input_context.deaths_door_entry_actor == Some(actor.key),
            "torch_setting" if state.steam_qualification.is_some() => {
                let setting = state.properties.value("persist.raid.json", "/base_root/raid_instance/torch_setting")?;
                matches!(setting, Value::String(name) if name == &b.text)
            }
            "target_is_guarded" if state.steam_qualification.is_some() =>
                crate::guarding::is_guarded(state, target)?,
            // Original59ede9 sets only the counterattacker's +b6c flag;
            // the incoming attacker must keep its ordinary modifier context.
            "riposte" => self.riposte_actor == Some(actor.key),
            "has_buff" if state.steam_qualification.is_some() || b.text == "riposte" =>
                self.has_registered_buff(state, actor, &b.text)?,
            "actorStatus" => self.status(state, target, &b.text)?,
            "is_actor_status" if b.text == "tagged" => self.has_tag(state, actor)?,
            "is_actor_status" => self.status(state, actor, &b.text)?,
            "is_stealthed" if state.input_context.stop_at_settlement
                || state.steam_qualification.is_some() => self.status(state, actor, "stealthed")?,
            "target_is_stealthed" if state.steam_qualification.is_some() => self.status(state, target, "stealthed")?,
            "target_is_burning" if state.steam_qualification.is_some() =>
                crate::buffs::burn_row(state, target)?.is_some(),
            "any_is_burning" if state.steam_qualification.is_some() =>
                crate::buffs::any_burning(state)?,
            "never" | "always_false" => false,
            "skill" => skill.id == b.text,
            "meleeonly" => skill.tactical.attack_type == "melee",
            "rangedonly" => skill.tactical.attack_type == "ranged",
            "firstroundonly" => state.context.round == 1,
            "in_dungeon" => state.context.dungeon == b.text,
            "in_room" | "in_corridor" => area_rule(state, &b.rule)?,
            // Steam 5cea54 uses the first party member's world velocity
            // dotted with facing. Tactical rank movement uses a separate path.
            "walking_backwards" if state.steam_qualification.is_some() => walking_backwards(state)?,
            "walking_backwards" if state.input_context.stop_at_settlement => false,
            "in_activity" if actor.key.side==Side::Heroes => state.town_activity011.rule(actor.key.guid)?,
            "in_camp" if actor.key.side == Side::Heroes && !b.invert => camp_rule(state)?,
            "monsterType" | "attacking_monster_type" => {
                target.definition.mechanics.enemy_types.contains(&b.text)
            }
            "monster_type_count_min" if actor.hero.is_some() => {
                self.monster_type_minimum(state, actor, b, false)?
            }
            "monsterSize" => target.definition.size as f32 == b.threshold,
            "in_rank" => rank(actor)? as f32 == b.threshold,
            "target_in_rank" => rank(target)? as f32 == b.threshold,
            "lightabove" => f32::from_bits(state.context.torch_bits) > b.threshold,
            "lightbelow" => f32::from_bits(state.context.torch_bits) < b.threshold,
            // Native463d96..463df4: both boundaries include equality.
            "hpbelow" => self.hp_fraction(state, actor, target, skill)? <= b.threshold,
            "hpabove" => self.hp_fraction(state, actor, target, skill)? >= b.threshold,
            "target_hpbelow" => self.hp_fraction(state, target, actor, skill)? <= b.threshold,
            "target_hpabove" => self.hp_fraction(state, target, actor, skill)? >= b.threshold,
            "stress_above" if actor.hero.is_some() => {
                float(state, actor, "m_Stress")? >= b.threshold
            }
            "stress_below" if actor.hero.is_some() => {
                float(state, actor, "m_Stress")? <= b.threshold
            }
            "afflicted" if actor.hero.is_some() => {
                !string(state, actor, "affliction_type_id")?.is_empty()
            }
            "virtued" if actor.hero.is_some() => {
                !string(state, actor, "virtue_type_id")?.is_empty()
            }
            "is_target_corpse" => state.steam_qualification.as_ref()
                .map_or_else(|| target.is_corpse(), |bound| bound.has_native_corpse_class(target)),
            "actor_base_class" if state.steam_qualification.is_some() =>
                crate::monster_ai::matches_base_class(state, target, &b.text),
            "actor_base_class" => actor.class == b.text,
            "in_mode" => {
                uint(state, actor, "actor/current_mode_id")? == dd_data::dson013::hash(&b.text)
            }
            "negative_quirk_above" if actor.hero.is_some() => {
                let mut count = 0;
                for id in state.properties.children(&actor.document, &format!("{}/quirks", actor.path))? {
                    let quirk = dd_data::library::unique_json(&self.data.quirks, &id, "native Hero quirk")?;
                    if quirk["is_disease"] == false && quirk["is_positive"] == false {
                        count += 1;
                    }
                }
                count as f32 > b.threshold
            }
            "has_quirk" if actor.key.side == Side::Heroes => state
                .properties
                .children(&actor.document, &format!("{}/quirks", actor.path))?
                .contains(&b.text),
            other => {
                return Err(format!(
                    "无法预测: Buff {} condition {other} not modeled",
                    b.id
                ));
            }
        };
        Ok(yes ^ b.invert)
    }
    // Rule 42 calls the owner's HasTag. It scans Buff::Group for stat 1
    // without reading the amount, duration or a cached combat-stat value.
    fn has_tag(&self, state: &BattleState, actor: &Actor) -> Result<bool, String> {
        let root = format!("{}/buff_group", actor.actor_path);
        for id in state.properties.children(&actor.document, &root)? {
            if uint(state, actor, &format!("actor/buff_group/{id}/stat_type"))? == 1 {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(crate) fn status(
        &self,
        state: &BattleState,
        actor: &Actor,
        status: &str,
    ) -> Result<bool, String> {
        if status == "stealthed" && state.steam_qualification.is_some() {
            return crate::conditional_buffs::stealthed(state, actor);
        }
        if status == "stunned" {
            return Ok(float(state, actor, "actor/stunned")? > 0.0);
        }
        if status == "dazed" && state.steam_qualification.is_some() {
            return Ok(crate::daze::timer(state, actor)? > 0.0);
        }
        let stat = match status {
            "poisoned" => "hp_dot_poison",
            "bleeding" => "hp_dot_bleed",
            "tagged" => "tag",
            "stealthed" => "stealth",
            "burning" => "hp_dot_burn",
            other => {
                return Err(format!(
                    "无法预测: native actor status {other} is not modeled"
                ));
            }
        };
        // For ordinary actor layouts the group is exactly the parent of both
        // fields. Malformed rows still go through the original diagnostic path.
        if actor.actor_path.strip_suffix("/actor") == Some(actor.path.as_str())
            && let Ok(rows) = state.properties.buff_rows(actor)
        {
            for buff in rows.iter() {
                let index = match buff.field("stat_type") {
                    Some(Value::Uint32(n)) => *n,
                    _ => uint(state, actor, &format!("actor/buff_group/{}/stat_type", buff.name))?,
                };
                if self.enum_name("stat_type", index)? == stat {
                    let amount = match buff.field("amount") {
                        Some(Value::Float32 { bits, .. }) => f32::from_bits(*bits),
                        _ => float(state, actor, &format!("actor/buff_group/{}/amount", buff.name))?,
                    };
                    if amount > 0.0 { return Ok(true); }
                }
            }
            return Ok(false);
        }
        for id in state
            .properties
            .children(&actor.document, &format!("{}/buff_group", actor.actor_path))?
        {
            let path = format!("actor/buff_group/{id}");
            if self.enum_name(
                "stat_type",
                uint(state, actor, &format!("{path}/stat_type"))?,
            )? == stat
                && float(state, actor, &format!("{path}/amount"))? > 0.0
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// AI target-center cache, only reached from the previously unsupported
    /// positive-stealth path. Linux d55a20 resets b70..1068; d54d81 adds
    /// stat43 to b70+43*4=c1c; d54380 tests that scalar >0. Rule0's two
    /// native jump tables reach true XOR inversion without selected context.
    /// A nonnegative unconditional population with a positive member proves
    /// the sign without inventing a skill/target context or a cached value.
    pub(crate) fn ai_positive_stealth(
        &self, state: &BattleState, actor: &Actor,
    ) -> Result<bool, String> {
        let buffs=self.buffs(state,actor)?;
        let mut positive=false;
        for b in buffs.iter().filter(|b|b.stat=="stealth") {
            if b.rule!="always" || b.invert || !b.sub.is_empty() || !b.amount.is_finite() || b.amount<0.0 {
                return Err("无法预测: contextual or cancelling AI stealth cache".into());
            }
            positive|=b.amount>0.0;
        }
        if !positive {return Err("无法预测: positive AI stealth cache lacks unconditional source".into());}
        Ok(true)
    }
    fn matches_stat(&self, actor: &Actor, buff: &Buff, stat: &str, sub: &str) -> bool {
        if buff.stat != stat {
            return false;
        }
        if matches!(stat, "stress_dmg_percent" | "stress_dmg_received_percent"
            | "stress_heal_percent" | "stress_heal_received_percent") {
            if !self.game.overlay.steam_28385 || sub.is_empty() { return buff.sub.is_empty(); }
            if !buff.sub.is_empty() { return buff.sub == sub; }
            // Empty subtype is expanded according to the two native StressSource flags.
            let relief = matches!(stat, "stress_heal_percent" | "stress_heal_received_percent");
            return sub != "unkown" && (relief || !matches!(sub, "debug" | "quest_fail"));
        }
        if !self.game.overlay.steam_28385 && matches!(stat, "hp_heal_amount" | "hp_heal_percent"
            | "hp_heal_received_percent" | "hp_heal_amount_received") { return buff.sub.is_empty(); }
        if self.game.overlay.steam_28385 {
            if buff.riposte_source && self.riposte_actor != Some(actor.key) { return false; }
            if stat == "effect_chance" { return buff.sub == sub; }
            if matches!(stat, "hp_heal_amount" | "hp_heal_percent" | "hp_heal_received_percent" | "hp_heal_amount_received") {
                // Steam's empty subtype populates all registered healing sources except debug.
                return buff.sub == sub || buff.sub.is_empty() && sub != "debug";
            }
            if crate::steam_buff_registry::STATS.contains(&stat) && !crate::steam_buff_registry::subtyped(stat) {
                return true;
            }
        }
        buff.sub == sub
    }

    fn modifier(
        &self,
        state: &BattleState,
        actor: &Actor,
        target: &Actor,
        skill: &Skill,
        buffs: &[Buff],
        stat: &str,
        sub: &str,
    ) -> Result<f32, String> {
        let mut sum = 0.0f32;
        for b in buffs {
            if self.matches_stat(actor, b, stat, sub) && self.active(state, actor, target, skill, b)? {
                sum += b.amount;
            }
        }
        Ok(sum)
    }
    pub(crate) fn base_initiative_speed(&self, actor: &Actor) -> Result<f32, String> {
        let doc = if actor.hero.is_some() {
            self.game.hero_document(&actor.class)?
        } else {
            self.game.monster_document_ref(&actor.class)?
        };
        if let Some(hero) = &actor.hero {
            let id = format!("{}_weapon_{}", actor.class, hero.weapon_rank);
            let record = doc
                .records_keyed("weapon")
                .find(|r| dd_data::combat::text(r, "name").ok() == Some(id.as_str()))
                .ok_or("missing original initiative weapon")?;
            let weapon = number(record, "spd", 0)?;
            let armour = format!("{}_armour_{}", actor.class, hero.armour_rank);
            let bonus = doc.records_keyed("armour")
                .find(|row| dd_data::combat::text(row, "name").ok() == Some(armour.as_str()))
                .filter(|row| row.param("spd").is_some())
                .map(|row| number(row, "spd", 0)).transpose()?.unwrap_or(0.0);
            Ok(weapon + bonus)
        } else {
            let record = doc
                .records_keyed("stats")
                .next()
                .ok_or("missing Monster initiative stats")?;
            number(record, "spd", 0)
        }
    }

    /// Initiative reads the unrounded speed stat. Initiative has
    /// no selected skill/target context; only actor-local rules are admitted.
    pub fn initiative_speed(&self, state: &BattleState, actor: &Actor) -> Result<f32, String> {
        let base = self.base_initiative_speed(actor)?;
        let mut add = 0.0f32;
        let mut multiply = 0.0f32;
        for buff in self.buffs(state, actor)?.iter() {
            if buff.sub != "speed_rating"
                || !["combat_stat_add", "combat_stat_multiply"].contains(&buff.stat.as_str())
            {
                continue;
            }
            // No fake skill context for melee/ranged/skill/riposte or target
            // rules: those require the native no-skill routing to be aligned.
            if ![
                "always",
                "never",
                "always_false",
                "firstroundonly",
                "in_dungeon",
                "in_rank",
                "lightabove",
                "lightbelow",
                "hpabove",
                "hpbelow",
                "is_vampire",
                "no_trinkets",
                "quest_uses_remaining_above",
                "has_item_id",
                "has_item_type",
                "virtued",
                "any_is_burning",
            ]
            .contains(&buff.rule.as_str())
            {
                return Err(format!("无法预测: initiative speed rule {}", buff.rule));
            }
            if buff.rule == "no_trinkets" && !self.no_trinkets(state, actor)? {
                continue;
            }
            let active = match buff.rule.as_str() {
                "always" | "no_trinkets" => true,
                "never" | "always_false" => false,
                "firstroundonly" => state.context.round == 1,
                "in_dungeon" => state.context.dungeon == buff.text,
                "in_rank" => actor.formation_mask.trailing_zeros() as f32 == buff.threshold,
                "lightabove" => f32::from_bits(state.context.torch_bits) > buff.threshold,
                "lightbelow" => f32::from_bits(state.context.torch_bits) < buff.threshold,
                "hpbelow" => state.hp(actor.key)? / self.hp_reaction_maximum(state, actor)? <= buff.threshold,
                "hpabove" => state.hp(actor.key)? / self.hp_reaction_maximum(state, actor)? >= buff.threshold,
                "is_vampire" => self.hero_vampire(state, actor)?,
                "has_item_id" | "has_item_type" if state.steam_qualification.is_some() && actor.hero.is_some() =>
                    Self::has_inventory_item(state, buff),
                "quest_uses_remaining_above" if actor.hero.is_some() =>
                    self.quest_uses_at_threshold(state, actor, buff)?,
                "virtued" => actor.key.side == Side::Heroes && !string(state, actor, "virtue_type_id")?.is_empty(),
                "any_is_burning" if state.steam_qualification.is_some() =>
                    crate::buffs::any_burning(state)?,
                _ => return Err(format!("无法预测: initiative speed rule {}", buff.rule)),

            } ^ buff.invert;
            if active {
                if buff.stat == "combat_stat_add" {
                    add += buff.amount;
                } else {
                    multiply += buff.amount;
                }
            }
        }
        let sum = base + add;
        Ok(sum + sum * multiply)
    }
    /// Actor_GenerateAttack adc620 sets Attack::DoesDamage before choosing
    /// targets: ceil of either damage stat in the no-target context is >0.
    /// ApplyHit ad9990 checks that flag before calling ApplyHealthDamage,
    /// even though Monster's internal override accepts a zero damage value.
    pub(crate) fn attack_does_damage(
        &self, state: &BattleState, actor: &Actor, skill: &Skill,
    ) -> Result<bool, String> {
        let hero = actor.hero.as_deref();
        let doc=if hero.is_some(){self.game.hero_document(&actor.class)?}
            else{self.game.monster_document_ref(&actor.class)?};
        let riposte=self.riposte_actor==Some(actor.key);
        if riposte&&hero.is_none(){return Err("无法预测: untargeted Monster counterattack damage gate".into());}
        let level=if riposte {Some(0)} else {hero.map(|h|h.skills.iter().find(|s|s.id==skill.id)
            .map(|s|s.trained_rank).ok_or("native damage-gate skill rank absent")).transpose()?};
        let record=doc.records_keyed(if riposte {"riposte_skill"} else if hero.is_some(){"combat_skill"}else{"skill"})
            .find(|r|dd_data::combat::text(r,"id").ok()==Some(skill.id.as_str())
                && (riposte || level.is_none_or(|n|number(r,"level",0).ok()==Some(n as f32))))
            .ok_or("original damage-gate skill record absent")?;
        let (base,modifier)=if let Some(hero)=hero {
            let name=format!("{}_weapon_{}",actor.class,hero.weapon_rank);
            let weapon=doc.records_keyed("weapon")
                .find(|r|dd_data::combat::text(r,"name").ok()==Some(name.as_str()))
                .ok_or("original damage-gate weapon absent")?;
            ([number(weapon,"dmg",0)?,number(weapon,"dmg",1)?],number(record,"dmg",0)?)
        }else{
            // Ordinary Monster SetCombatSkill installs this original skill's
            // damage pair as Actor stats0/1. GenerateAttack then uses the
            // same no-target ceil/positive gate as the Hero path.
            let damage = if state.steam_qualification.is_some() {
                dd_data::combat::steam_monster_damage(record)?.map(|value| value as f32)
            } else {
                [number(record,"dmg",0)?,number(record,"dmg",1)?]
            };
            (damage, 0.0)
        };
        let all=self.buffs(state,actor)?;
        let independent=|rule:&str|matches!(rule,
            "always"|"never"|"always_false"|"skill"|"meleeonly"|"rangedonly"|
            "firstroundonly"|"in_dungeon"|"in_room"|"in_corridor"|"in_rank"|"lightabove"|"lightbelow"|
            "is_vampire"|"no_trinkets"|"riposte"|"is_actor_status"|"hpbelow"|"hpabove"|
            "quest_uses_remaining_above"|"has_item_id"|"has_item_type"|
            "stress_above"|"stress_below"|"afflicted"|"virtued"|"actor_base_class"|
            "has_quirk"|"monster_type_count_min"|"in_activity"|"is_guarded"|"any_is_burning"|
            "activated_first"|"activated_last"|"ondeathsdoorenter"|"in_mode"|"at_deaths_door"|"is_guarding"|"torch_setting");
        let mut buffs=vec![];
        for b in all.iter() {
            if !["combat_stat_add","combat_stat_multiply"].contains(&b.stat.as_str())
                || !["damage_low","damage_high"].contains(&b.sub.as_str()) {continue;}
            // Native463b90's first validity table sends rules13/17/30/
            // 34/36/40/43/44/52/54 to463c4c: a null context rejects them
            // before inversion. The Hero-specific1/14/45 class predicates
            // likewise need the absent target/incoming Monster.
            if b.rule == "actor_base_class" && state.steam_qualification.is_some() { continue; }
            if ["monsterSize","monsterType","attacking_monster_type","actorStatus",
                "target_in_rank","target_is_vampire","target_is_guarded","target_is_stealthed",
                "target_is_guarding","target_hpbelow","target_hpabove","target_is_burning",
                "is_target_corpse"].contains(&b.rule.as_str()) {continue;}
            if !independent(&b.rule) {
                return Err(format!("无法预测: untargeted damage gate Buff {} rule {}",b.id,b.rule));
            }
            if ["hpbelow","hpabove"].contains(&b.rule.as_str()) && all.iter().any(|h|
                h.sub=="max_hp" && ["combat_stat_add","combat_stat_multiply"].contains(&h.stat.as_str())
                    && !independent(&h.rule)) {
                return Err("无法预测: untargeted damage-gate maximum HP context".into());
            }
            buffs.push(b.clone());
        }
        let mut enabled=false;
        for (index,sub) in [(0,"damage_low"),(1,"damage_high")] {
            // The admitted predicates above use actor/selected-skill only;
            // the second Actor parameter is never used as a target here.
            let add=base[index]*(1.0+modifier)
                +self.modifier(state,actor,actor,skill,&buffs,"combat_stat_add",sub)?;
            let value=add+self.modifier(state,actor,actor,skill,&buffs,"combat_stat_multiply",sub)?*add;
            let rounded=value.ceil();
            if !rounded.is_finite() || rounded < i32::MIN as f32 || rounded >= 2147483648.0 {
                return Err("无法预测: untargeted damage gate outside native integer bounds".into());
            }
            enabled|=(rounded as i32)>0;
        }
        Ok(enabled)
    }
    pub fn attack(
        &self,
        state: &BattleState,
        performer: ActorKey,
        target: ActorKey,
        skill: &Skill,
    ) -> Result<AttackStats, String> {
        let actor = state
            .actors
            .iter()
            .find(|a| a.key == performer)
            .ok_or("无法预测: unknown performer")?;
        let target = state
            .actors
            .iter()
            .find(|a| a.key == target)
            .ok_or("无法预测: unknown target")?;
        let buffs = self.buffs(state, actor)?;
        let target_buffs = self.buffs(state, target)?;
        let doc = if actor.hero.is_some() {
            self.game.hero_document(&actor.class)?
        } else {
            self.game.monster_document_ref(&actor.class)?
        };
        let is_riposte = self.riposte_actor == Some(actor.key);
        let level = if is_riposte {
            actor.hero.as_ref().map(|_| 0)
        } else {
            actor
                .hero
                .as_ref()
                .map(|h| {
                    h.skills
                        .iter()
                        .find(|s| s.id == skill.id)
                        .map(|s| s.trained_rank)
                        .ok_or("无法预测: missing native trained skill")
                })
                .transpose()?
        };
        let record = doc
            .records_keyed(if is_riposte {
                "riposte_skill"
            } else if actor.hero.is_some() {
                "combat_skill"
            } else {
                "skill"
            })
            .find(|r| {
                r.param("id")
                    .and_then(|p| p.values.first())
                    .is_some_and(|v| v.text == skill.id)
                    && level.is_none_or(|n| number(r, "level", 0).ok() == Some(n as f32))
            })
            .ok_or("无法预测: original skill record missing")?;
        let (weapon_low, weapon_high, weapon_atk, weapon_crit) = if let Some(hero) = &actor.hero {
            let name = format!("{}_weapon_{}", actor.class, hero.weapon_rank);
            let w = doc
                .records_keyed("weapon")
                .find(|r| {
                    r.param("name")
                        .and_then(|p| p.values.first())
                        .is_some_and(|v| v.text == name)
                })
                .ok_or("无法预测: native weapon record missing")?;
            (
                number(w, "dmg", 0)?,
                number(w, "dmg", 1)?,
                number(w, "atk", 0)?,
                number(w, "crit", 0)?,
            )
        } else {
            let [low, high] = if state.steam_qualification.is_some() {
                dd_data::combat::steam_monster_damage(record)?.map(|value| value as f32)
            } else {
                [number(record, "dmg", 0)?, number(record, "dmg", 1)?]
            };
            (
                low,
                high,
                0.0,
                if self.game.overlay.is_new_game_plus {
                    self.game.rules.new_game_plus_monster_crit_modifier as f32
                } else {
                    0.0
                },
            )
        };
        let skill_modifier = if actor.hero.is_some() {
            number(record, "dmg", 0)?
        } else {
            0.0
        };
        let rank_modifier = if state.steam_qualification.is_some() {
            // 48a020 scans Skill+428 in ascending key order. The parser
            // omits zero rows, so a large target can match a later rank.
            skill.tactical.boss.rank_damage.iter().rev().enumerate()
                .find_map(|(rank, &value)| {
                    (value != 0.0 && target.formation_mask & (1 << rank) != 0).then_some(value as f32)
                })
                .unwrap_or(0.0)
        } else if state.input_context.stop_at_settlement
            && skill.tactical.boss.rank_damage.iter().any(|value| *value != 0.0)
        {
            let rank = target.formation_mask.trailing_zeros() as usize;
            if rank >= 4 || !target.formation_mask.is_power_of_two() {
                return Err("无法预测: rank damage modifier against a multi-rank target".into());
            }
            // The authoring array lists ranks 4, 3, 2, 1.
            skill.tactical.boss.rank_damage[3 - rank] as f32
        } else {
            0.0
        };
        let burn_damage = if actor.hero.is_some() && skill.tactical.dmg_per_burn_stack > 0.0 {
            if state.steam_qualification.is_none() {
                return Err("无法预测: Burn-scaled damage without Steam skill inputs".into());
            }
            // Steam 5ce1c1 uses each result's target, before any stacks
            // are copied, and writes the multiplier into RaidStat slot 0.
            let stacks = crate::buffs::burn_row(state, target)?.map_or(0, |(_, stacks)| stacks);
            stacks as f32 * skill.tactical.dmg_per_burn_stack as f32
        } else {
            0.0
        };
        // Attacker and defender checks populate
        // different rule arguments. Exclude invalid contexts before inversion.
        let modifier = |a: &Actor, t: &Actor, bs: &[Buff], stat: &str, sub: &str| {
            if state.steam_qualification.is_none() || actor.key == target.key {
                return self.modifier(state, a, t, skill, bs, stat, sub);
            }
            let incoming = a.key == target.key;
            let mut sum = 0.0;
            for b in bs {
                if !self.matches_stat(a, b, stat, sub)
                    || incoming && needs_outgoing_target(&b.rule)
                    || !incoming && b.rule == "attacking_monster_type" {
                    continue;
                }
                if self.active(state, a, t, skill, b)? {
                    sum += b.amount;
                }
            }
            Ok(sum)
        };
        let value =
            |base: f32, sub: &str, skill_add: f32, skill_mult: f32| -> Result<f32, String> {
                // Original469e90 installs weapon*skillFactor in additive
                // slot2. Actor Buff multipliers are a separate group.
                let damage = matches!(sub, "damage_low" | "damage_high");
                let steam = state.steam_qualification.is_some();
                let scaled_base = if damage && !steam && rank_modifier != 0.0 {
                    base + base * rank_modifier
                } else {
                    // Hero target-rank scaling belongs to the skill's
                    // weapon term, before the actor's damage modifiers.
                    let hero_rank = if damage && steam && actor.hero.is_some() {
                        rank_modifier
                    } else {
                        0.0
                    };
                    base * (1.0 + (skill_mult + hero_rank))
                };
                let add = scaled_base
                    + skill_add
                    + modifier(actor, target, &buffs, "combat_stat_add", sub)?;
                //464be0 accumulates stat45 into target+c24. Hero5b1a9e
                //and Monster5dfc3c install it in the critical additive
                //group before4aa1b0 applies the attacker's multipliers.
                let add = if sub == "crit_chance" {
                    add + modifier(target, actor, &target_buffs, "crit_received_chance", "")?
                } else { add };
                let mult = modifier(actor, target, &buffs, "combat_stat_multiply", sub)?;
                let mult = if damage {
                    // Solo Monster 5fd805/5fd828 writes the rank modifier
                    // into multiplier slot 0. 480783 puts Buffs in slot 1.
                    let skill_rank = if steam && actor.hero.is_none() { rank_modifier } else { 0.0 };
                    (skill_rank + burn_damage) + mult
                } else {
                    mult
                };
                let resolved = add + mult * add;
                // Apply the Steam damage bounds before rounding the roll interval.
                Ok(if steam && damage { resolved.clamp(0.0, f32::MAX) } else { resolved })
            };
        // Read fractional light directly; the legacy Lighting helper takes u8.
        let light = crate::district_light011::table(state, self.game, &self.data.darkness)?;
        let torch = f32::from_bits(state.context.torch_bits);
        let band = light
            .range_table
            .iter()
            .find(|b| {
                if light.lowest_excluded {
                    torch > b.range.lower as f32 && torch <= b.range.upper as f32
                } else {
                    torch >= b.range.lower as f32 && torch < b.range.upper as f32
                }
            })
            .ok_or("无法预测: no original fractional light band")?;
        let hero = actor.hero.is_some();
        let dodge_count = match state.properties.value(
            "battle-heroes",
            "/base_root/battle/consecutive_monster_dodges",
        )? {
            Value::Uint32(n) => *n,
            _ => return Err("无法预测: invalid native monster-dodge history counter".into()),
        };
        let history = crate::combat_config::Config::registered()?;
        let dodge_base = target.definition.stats.dodge as f32
            + if target.key.side == Side::Heroes {
                band.value.player_def_increase as f32 / 100.0
            } else {
                0.0
            };
        let dodge_add = dodge_base
            + modifier(
                target,
                actor,
                &target_buffs,
                "combat_stat_add",
                "defense_rating",
            )?;
        let dodge = dodge_add
            + modifier(
                target,
                actor,
                &target_buffs,
                "combat_stat_multiply",
                "defense_rating",
            )? * dodge_add;
        // Original RaidStat::GetValue(true) clamps after all additive and
        // multiplicative groups. Actor ctor462500 sets defense_rating's
        // bounds at+5c0/+5c4 to0/FLT_MAX; Linux950be0 agrees. A negative
        // raw defense must not increase the attacker's hit threshold.
        let dodge = dodge.clamp(0.0, f32::MAX);
        let protection_base = target.definition.stats.protection as f32
            + modifier(
                target,
                actor,
                &target_buffs,
                "combat_stat_add",
                "protection_rating",
            )?;
        let protection = protection_base
            + modifier(
                target,
                actor,
                &target_buffs,
                "combat_stat_multiply",
                "protection_rating",
            )? * protection_base;
        // Steam's Actor constructor bounds protection_rating to [0, 0.8]
        // before the attack applies its protection-ignore modifier.
        let protection = if state.steam_qualification.is_some() {
            protection.clamp(0.0, 0.8)
        } else {
            protection
        };
        let steam_monster = state.steam_qualification.is_some() && !hero;
        let base_crit = if steam_monster && record.param("crit").is_none() {
            0.0
        } else {
            number(record, "crit", 0)?
        };
        let base_accuracy = if steam_monster && skill.damage == Some([0, 0]) && record.param("atk").is_none() {
            0.0
        } else {
            number(record, "atk", 0)?
        };
        let crit = value(weapon_crit, "crit_chance", base_crit, 0.0)?
            + if hero {
                band.value.player_crit_increase as f32 / 100.0
            } else {
                band.value.monster_crit_increase as f32 / 100.0
            };
        Ok(AttackStats {
            target_can_be_hit: target.definition.mechanics.lifecycle.targetable,
            accuracy: value(weapon_atk, "attack_rating", base_accuracy, 0.0)?
                + if hero {
                    0.0
                } else {
                    band.value.monster_attack_increase as f32 / 100.0
                },
            dodge,
            crit,
            damage_low: value(weapon_low, "damage_low", 0.0, skill_modifier)?,
            damage_high: value(weapon_high, "damage_high", 0.0, skill_modifier)?,
            critical_damage_add: modifier(actor, target, &buffs, "crit_dmg_add", "")?,
            critical_damage_multiplier: modifier(actor, target, &buffs, "crit_dmg_multiply", "")?,
            protection,
            protection_ignore: modifier(actor, target, &buffs, "ignore_protection", "")?,
            light_damage_modifier: if hero {
                0.0
            } else {
                band.value.monster_damage_increase as f32 / 100.0
            },
            miss_streak_accuracy: if hero {
                state.properties.float(
                    "battle-heroes",
                    "/base_root/battle/current_hero_consecutive_miss_acc_buff",
                )?
            } else {
                0.0
            },
            monster_dodge_accuracy: if hero {
                history.combat_history(&self.game.rules, "consecutive_monster_dodges", dodge_count)?
            } else {
                0.0
            },
            critical_history_modifier: if hero {
                0.0
            } else {
                history.combat_history(
                    &self.game.rules,
                    "consecutive_monster_crits",
                    match state.properties.value(
                        "battle-heroes",
                        "/base_root/battle/consecutive_monster_crits",
                    )? {
                        Value::Uint32(n) => *n,
                        _ => return Err("invalid Monster critical history".into()),
                    },
                )?
            },
            can_miss: skill.tactical.boss.can_miss && !target.definition.mechanics.boss.restrictions.cannot_miss,
            can_crit: skill.tactical.crit_valid,
            ignore_protection: skill.tactical.ignore_protection,
            corpse: target.is_corpse(),
            fated: if hero {
                state
                    .properties
                    .children(&actor.document, &format!("{}/quirks", actor.path))?
                    .iter()
                    .any(|q| q == "fated")
            } else {
                false
            },
            // Steam 28385's attack result routine at 5b85cd compares against
            // an embedded 0.05f. It does not read the loaded rules.json value.
            fated_miss_chance: if state.steam_qualification.is_some() {
                0.05
            } else {
                self.game.rules.quirks_fated_miss2hitconvertchance as f32
            },
        })
    }
}

#[cfg(test)]
mod deathdoor_cache_tests {
    use super::*;
    use crate::{capture004::Capture, native_tree::Node};
    #[test]
    #[ignore = "requires the Steam journal witness and game rules"]
    fn steam_buff_cache_follows_actor_and_campaign_writes() {
        let witness =
            std::path::PathBuf::from(std::env::var_os("DD_STEAM_JOURNAL_WITNESS").unwrap());
        let game = std::path::PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
        let read = |name| std::fs::read(witness.join(name)).unwrap();
        let capture = crate::steam_battle::Importer::new(game)
            .load(
                1,
                1,
                &witness.join("profile"),
                &read("decision.i2"),
                &read("decision.h2"),
                &read("decision.json"),
            )
            .unwrap();
        let mut state = capture.state;
        state.route_loot = Some(true);
        let resolver = Resolver::new(&capture.game).unwrap();
        let actor = state
            .actors
            .iter()
            .find(|a| a.hero.is_some() && state.hp(a.key).unwrap() > 0.0)
            .unwrap()
            .clone();
        let original = resolver.buffs(&state, &actor).unwrap();
        // None of these changes rewrites the persistent actor block.
        let mut runtime = state.clone();
        let key = actor.key;
        let id = resolver.data.buffs.iter().find(|(_, b)| b.is_ok()).unwrap().0;
        let mut row = crate::skill_buffs::stat_buff_node(2, "speed", 1.0, 3, 18, 0, "");
        row.name = u32::MAX.to_string();
        row.at_mut("id").unwrap().set(Value::String(id.clone())).unwrap();
        runtime.live_runtime_buffs.entry(key).or_default().push(row);
        let with_runtime = resolver.buffs(&runtime, &actor).unwrap();
        assert_eq!(with_runtime.len(), original.len() + 1);
        assert!(Arc::ptr_eq(&with_runtime, &resolver.buffs(&runtime, &actor).unwrap()));
        let mut bad = runtime.clone();
        bad.live_runtime_buffs.get_mut(&key).unwrap().last_mut().unwrap()
            .at_mut("id").unwrap().set(Value::String("__missing_buff__".into())).unwrap();
        assert_eq!(resolver.buffs(&bad, &actor).unwrap_err(), resolver.collect_buffs(&bad, &actor).unwrap_err());
        assert!(Arc::ptr_eq(&with_runtime, &resolver.buffs(&runtime, &actor).unwrap()));
        runtime.input_context.steam_recovery_rows_observed = !runtime.input_context.steam_recovery_rows_observed;
        assert!(!Arc::ptr_eq(&with_runtime, &resolver.buffs(&runtime, &actor).unwrap()));
        let mut next = state.clone();
        assert!(Arc::ptr_eq(
            &original,
            &resolver.buffs(&next, &actor).unwrap()
        ));
        next.properties
            .set(
                &actor.document,
                &format!("{}/current_hp", actor.actor_path),
                Value::Float32 {
                    bits: 0,
                    value: 0.0,
                },
            )
            .unwrap();
        let at_door = resolver.buffs(&next, &actor).unwrap();
        assert!(!Arc::ptr_eq(&at_door, &original));
        assert!(at_door.len() > original.len());
        assert!(Arc::ptr_eq(
            &original,
            &resolver.buffs(&state, &actor).unwrap()
        ));
        let option = "/base_root/profile_options/values/deaths_door_recovery_debuffs";
        let value = state
            .properties
            .value("persist.game.json", option)
            .unwrap()
            .clone();
        state
            .properties
            .set("persist.game.json", option, value)
            .unwrap();
        assert!(!Arc::ptr_eq(
            &original,
            &resolver.buffs(&state, &actor).unwrap()
        ));
        next.properties
            .set(
                &actor.document,
                &format!("{}/is_death_heart_attack_completed", actor.path),
                Value::Bool(true),
            )
            .unwrap();
        // Steam still reads a fallen source until it is detached. Exercise
        // both paths: the cached live query and the stricter archive guard.
        let attached = resolver.buffs(&next, &actor).unwrap();
        assert!(!Arc::ptr_eq(&attached, &at_door));
        assert_eq!(attached.as_ref(), resolver.collect_buffs(&next, &actor).unwrap());
        next.route_loot = None;
        assert_eq!(
            resolver.buffs(&next, &actor).unwrap_err(),
            resolver.collect_buffs(&next, &actor).unwrap_err()
        );
    }

    #[test]
    #[ignore = "requires original fixed25 and development data"]
    fn entry_hp_sensitive_effect_caches_refuse_before_any_random_call() {
        let root = std::path::PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root.join("t4-continuous-200-v1/attempts/0025");
        let capture = Capture::load(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let dealer = capture
            .state
            .actors
            .iter()
            .find(|a| a.class == "skeleton_captain_B")
            .unwrap();
        let receiver = capture
            .state
            .actors
            .iter()
            .find(|a| a.key.side == Side::Heroes && a.key.guid == 22)
            .unwrap();
        let prototype = capture
            .state
            .actors
            .iter()
            .find_map(|actor| {
                capture
                    .state
                    .properties
                    .subtree(&actor.document, &format!("{}/buff_group", actor.actor_path))
                    .ok()
                    .and_then(|group| group.children().ok().and_then(|rows| rows.first().cloned()))
            })
            .unwrap();
        let enums: Json =
            serde_json::from_str(include_str!("../schema/combat-enums-28063.json")).unwrap();
        let enum_index = |category: &str, name: &str| {
            enums["enums"][category]["values"]
                .as_array()
                .unwrap()
                .iter()
                .position(|v| v["name"] == name)
                .unwrap() as u32
        };
        let float = |v: f32| Value::Float32 {
            bits: v.to_bits(),
            value: f64::from(v),
        };
        let resolver = Resolver::new(&capture.game).unwrap();
        resolver
            .require_entry_effect_hp_stability(&capture.state, dealer, receiver)
            .unwrap();
        for (owner, stat, sub, rule) in [
            (receiver, "resistance", "debuff", "hpbelow"),
            (dealer, "debuff_chance", "", "target_hpbelow"),
        ] {
            let mut state = capture.state.clone();
            let mut row: Node = prototype.clone();
            let counter = format!("{}/buff_group_next_guid", owner.actor_path);
            let guid = match state.properties.value(&owner.document, &counter).unwrap() {
                Value::Uint32(n) => *n,
                _ => unreachable!(),
            };
            row.name = guid.to_string();
            for (field, value) in [
                (
                    "id",
                    Value::String("synthetic HP-sensitive entry control".into()),
                ),
                ("stat_type", Value::Uint32(enum_index("stat_type", stat))),
                ("stat_sub_type", Value::String(sub.into())),
                ("rule", Value::Uint32(enum_index("rule_type", rule))),
                ("amount", float(0.25)),
                ("ruledata_number", float(0.0)),
                ("source", Value::Uint32(4)),
            ] {
                row.at_mut(field).unwrap().set(value).unwrap();
            }
            let path = format!("{}/buff_group", owner.actor_path);
            let mut group = state.properties.subtree(&owner.document, &path).unwrap();
            assert!(!group.children().unwrap().iter().any(|v| v.name == row.name));
            group.children_mut().unwrap().push(row);
            state
                .properties
                .replace_subtree(&owner.document, &path, group)
                .unwrap();
            state
                .properties
                .set(&owner.document, &counter, Value::Uint32(guid + 1))
                .unwrap();
            let before = state.clone();
            let violations = dd_data::execution004::violations();
            assert_eq!(
                resolver
                    .require_entry_effect_hp_stability(&state, dealer, receiver)
                    .unwrap_err(),
                "无法预测: HP-sensitive Death-door entry effect cache"
            );
            assert_eq!(state.rng.message_count(), 0);
            assert_eq!(state.rng.snapshot(), before.rng.snapshot());
            assert_eq!(dd_data::execution004::violations(), violations);
            for name in before.properties.coverage().keys() {
                assert_eq!(
                    before.properties.export(name),
                    state.properties.export(name)
                );
            }
        }
    }
}
