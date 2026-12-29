//! Native464650 removes source2, then constructs the selected skill's instant
//! Buffs in original combat-stat order. Retained selection is recovered only
//! when its complete saved Buff signature identifies one exact output.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    native_schema::Value,
    native_tree::Node,
};
use dd_data::{
    combat::{GameData, Skill},
    darkest::Record,
};

fn text<'a>(raw: &'a Record, name: &str) -> Result<&'a str, String> {
    dd_data::combat::text(raw, name)
}
fn number(raw: &Record, name: &str) -> Result<f32, String> {
    let s = text(raw, name)?;
    crate::native_number::darkest(s)
}
/// Prove one narrow disabled-selector case from its prestate. A false result
/// does not certify acceptance: other eligibility/pointer cases stay unknown.
/// At phase29 the free-selection override74db10 is false.472c00->472db0
/// rejects every hostile single target in range if all are stealthed and
/// neither the skill nor the actor has the original ignore-stealth flag.
pub fn selection_disabled_by_stealth(
    state: &BattleState,
    game: &GameData,
    skill: &Skill,
) -> Result<bool, String> {
    let actor = state.current_actor()?;
    if state.context.phase != 29
        || actor.key.side != Side::Heroes
        || skill.target.friendly
        || skill.target.multi
        || skill.target.random
        || skill.ignore_stealth
        || skill.tactical.extra_targets_count != 0
        || skill.target.ranks.iter().any(|r| !(1..=4).contains(r))
    {
        return Ok(false);
    }
    for field in ["affliction_type_id", "virtue_type_id"] {
        if state
            .properties
            .value(&actor.document, &format!("{}/{field}", actor.path))?
            != &Value::String(String::new())
        {
            return Ok(false);
        }
    }
    for field in [
        "current_mode_id",
        "controlling_actor_guid",
        "controlling_duration",
    ] {
        if state
            .properties
            .value(&actor.document, &format!("{}/{field}", actor.actor_path))?
            != &Value::Uint32(0)
        {
            return Ok(false);
        }
    }
    let resolver = Resolver::new(game)?;
    if resolver.has_ignore_stealth_buff(state, actor)? {
        return Ok(false);
    }
    let mut seen = false;
    for target in state.actors.iter().filter(|a| {
        a.key.side == Side::Monsters
            && skill
                .target
                .ranks
                .iter()
                .any(|r| a.formation_mask & (1 << (*r - 1)) != 0)
    }) {
        if target.definition.size != 1
            || state.hp(target.key)? <= 0.0
            || !resolver.status(state, target, "stealthed")?
        {
            return Ok(false);
        }
        seen = true;
    }
    Ok(seen)
}
/// Original parser4d7c21: monsterType/keyStatus imply skill-instant; an
/// explicit .skill_instant overrides it. .combat_stat_buff alone does not.
pub fn instant(raw: &Record) -> Result<bool, String> {
    if raw.param("skill_instant").is_some() {
        return match text(raw, "skill_instant")?.to_ascii_lowercase().as_str() {
            "true" | "1" => Ok(true),
            "false" | "0" => Ok(false),
            _ => Err("无法预测: invalid skill_instant flag".into()),
        };
    }
    Ok(["monsterType", "keyStatus"].iter().any(|name| {
        raw.param(name)
            .and_then(|p| p.values.first())
            .is_some_and(|v| !v.text.is_empty())
    }))
}
fn float(n: f32) -> Value {
    Value::Float32 {
        bits: n.to_bits(),
        value: f64::from(n),
    }
}
// All fields of an unattached row are a pure function of these inputs. The
// caller writes GUID and duration through Node's copy-on-write interface.
// Bound both the number of cached rows and retained mod-provided strings.
struct StatTemplate {
    numbers: (u32, u32, i32, u32, u32),
    sub: String,
    ruletext: String,
    row: Node,
}

thread_local! {
    static STAT_TEMPLATES: std::cell::RefCell<Vec<StatTemplate>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn stat_buff_node(
    stat: u32,
    sub: &str,
    amount: f32,
    duration: i32,
    source: u32,
    rule: u32,
    ruletext: &str,
) -> Node {
    let numbers = (stat, amount.to_bits(), duration, source, rule);
    if let Some(row) = STAT_TEMPLATES.with_borrow(|cache| {
        cache.iter().rev().find(|e| {
            e.numbers == numbers && e.sub == sub && e.ruletext == ruletext
        }).map(|e| e.row.clone())
    }) {
        return row;
    }
    let row = build_stat_buff(stat, sub, amount, duration, source, rule, ruletext);
    if sub.len() <= 128 && ruletext.len() <= 128 {
        STAT_TEMPLATES.with_borrow_mut(|cache| {
            if cache.len() == 32 {
                cache.remove(0);
            }
            cache.push(StatTemplate {
                numbers, sub: sub.into(), ruletext: ruletext.into(), row: row.clone(),
            });
        });
    }
    row
}

#[test]
fn stat_template_keys_keep_float_bits_and_detach_writes() {
    let make = || stat_buff_node(2, "speed", -0.0, 3, 4, 5, "text");
    let original = make();
    let mut fork = make();
    assert!(original.shares_storage(&fork));
    fork.name = "12".into();
    fork.at_mut("duration").unwrap().set(Value::Int32(1)).unwrap();
    assert_eq!(make().name, "unattached");
    assert_eq!(make().field("duration"), Some(&Value::Int32(3)));
    for row in [
        stat_buff_node(2, "speed", 0.0, 3, 4, 5, "text"),
        stat_buff_node(2, "other", -0.0, 3, 4, 5, "text"),
        stat_buff_node(2, "speed", -0.0, 3, 4, 5, ""),
        stat_buff_node(2, "speed", -0.0, 3, 4, 6, "text"),
        stat_buff_node(2, "speed", -0.0, 3, 6, 5, "text"),
    ] {
        assert!(!original.same_values(&row));
    }
}

fn build_stat_buff(
    stat: u32,
    sub: &str,
    amount: f32,
    duration: i32,
    source: u32,
    rule: u32,
    ruletext: &str,
) -> Node {
    // Native4aa700/4afcc0, then the native Buff serializer. Skill Buffs have
    // no damage source; copying a DOT's caster fields would be incorrect.
    let rows = [
        ("stat_type", Value::Uint32(stat)),
        ("stat_sub_type", Value::String(sub.into())),
        ("amount", float(amount)),
        ("duration", Value::Int32(duration)),
        ("duration_type", Value::String("after_turn".into())),
        ("source", Value::Uint32(source)),
        ("sourcedata_number", Value::Uint32(0)),
        ("rule", Value::Uint32(rule)),
        ("is_false_rule", Value::Bool(false)),
        ("id", Value::String(String::new())),
        ("target", Value::Uint32(0)),
        ("remove_if_not_active", Value::Bool(false)),
        ("remove_on_battle_complete", Value::Bool(false)),
        ("ruledata_number", float(0.0)),
        ("ruledata_string", Value::String(ruletext.into())),
        ("fx", Value::String(String::new())),
        ("is_clear_debuff_valid", Value::Bool(true)),
        ("has_description", Value::Bool(true)),
        ("source_guid", Value::Uint32(0)),
        ("source_class_id", Value::Uint32(0)),
        ("damageSourceType", Value::Uint32(0)),
        ("guarded_guid", Value::Uint32(0)),
    ];
    Node::object(
        "unattached",
        rows.into_iter()
            .map(|(name, value)| Node::primitive(name, value))
            .collect(),
    )
}

pub(crate) fn permanent_runtime_node(
    game: &GameData, id: &str, guid: u32, source: u32, provider: u32,
) -> Result<Node, String> {
    let buff = game.buffs.get(id).ok_or("runtime Buff definition absent")?;
    let rule = match buff["rule_type"].as_str() {
        Some("always") => 0,
        Some("actorStatus") if source == 27 && buff["rule_data"]["string"] == "tagged" => 13,
        Some("virtued") if source == 4 => 9,
        Some("stress_above") if source == 16 => 7,
        Some("in_camp") if source == 16 => 19,
        Some(rule) if game.overlay.steam_28385 && matches!(source, 3 | 4) =>
            crate::steam_buff_registry::permanent_trait_rule(rule, buff["is_false_rule"] == true)?,
        Some(rule) if game.overlay.steam_28385 => crate::steam_buff_registry::index(crate::steam_buff_registry::RULES, rule)?,
        _ => return Err(format!("无法预测: conditional runtime-only Buff ({id}, source {source})")),
    };
    let remove_inactive = buff["remove_if_not_active"].as_bool()
        .ok_or("invalid runtime Buff removal flag")?;
    if (!game.overlay.steam_28385 && buff["is_false_rule"] != false) || remove_inactive && (source != 9 || rule != 0) {
        return Err(format!("无法预测: conditional runtime-only Buff ({id}, source {source})"));
    }
    let stat = match buff["stat_type"].as_str() {
        Some("combat_stat_add") => 2,
        Some("combat_stat_multiply") => 3,
        Some("resistance") => 11,
        Some("stress_dmg_received_percent") => 30,
        Some("disable_combat_skill_attribute") if source == 25 => 33,
        Some("poison_chance") if matches!(source, 3 | 27) => 12,
        Some("bleed_chance") if matches!(source, 3 | 27) => 13,
        Some("ignore_stealth") if source == 3 => 73,
        Some("debuff_chance") if source == 27 => 16,
        Some("hp_heal_percent") if matches!(source, 16 | 27 | 32) => 7,
        Some("hp_heal_received_percent") if source == 27 => 8,
        Some("stress_heal_percent") if matches!(source, 27 | 32) => 10,
        Some("resolve_check_percent") if matches!(source, 16 | 27) => 17,
        Some("food_consumption_percent") if source == 16 => 21,
        Some(stat) if game.overlay.steam_28385 => crate::steam_buff_registry::index(crate::steam_buff_registry::STATS, stat)?,
        _ => return Err("无法预测: special runtime-only Buff stat".into()),
    };
    let amount = buff["amount"].as_f64().map(|value| value as f32)
        .filter(|value| value.is_finite()).ok_or("runtime Buff amount missing or nonfinite")?;
    let subtype = buff["stat_sub_type"].as_str().ok_or("runtime Buff subtype missing")?;
    let (threshold, rule_text) = if game.overlay.steam_28385 || matches!(source, 16 | 27) {
        // Compare the authored rule parameters as well as the stat and amount.
        let data = &buff["rule_data"];
        let threshold = data["float"].as_f64().map(|value| value as f32)
            .filter(|value| value.is_finite()).ok_or("runtime Buff rule number missing or nonfinite")?;
        let rule_text = data["string"].as_str().ok_or("runtime Buff rule text missing")?;
        (threshold, rule_text)
    } else {
        (0.0, "")
    };
    let mut node = stat_buff_node(stat, subtype, amount, -1, source, rule, rule_text);
    node.at_mut("ruledata_number")?.set(float(threshold))?;
    // Death's Door sources own these rows' lifetime even for authored always rules.
    node.at_mut("remove_if_not_active")?.set(Value::Bool(remove_inactive))?;
    node.at_mut("is_false_rule")?.set(Value::Bool(buff["is_false_rule"] == true))?;
    node.name = guid.to_string();
    node.at_mut("id")?.set(Value::String(id.into()))?;
    node.at_mut("sourcedata_number")?.set(Value::Uint32(provider))?;
    Ok(node)
}
pub(crate) fn conditional_group_once(game: &GameData, skill: &Skill) -> Result<bool, String> {
    let [effect] = skill.effects.as_slice() else { return Ok(false) };
    if !skill.target.multi || !effect.apply_once || effect.target != dd_data::combat::EffectTarget::Performer
        || !matches!(effect.conditions.as_slice(), [dd_data::combat::Condition::MonsterType(_) | dd_data::combat::Condition::Status(_)]) {
        return Ok(false);
    }
    instant(game.effect_source(&effect.name)?)
}

fn instant_source(effect: &Record) -> Result<u32, String> {
    // Selection passes no caller override. This
    // replaces template source 2 with the authored registered source.
    if effect.param("buff_source_type").is_none() {
        return Ok(2);
    }
    crate::steam_buff_registry::index(
        crate::steam_buff_registry::SOURCES, text(effect, "buff_source_type")?,
    )
}

fn named_instant_templates(game: &GameData, effect: &Record) -> Result<Vec<Node>, String> {
    let allowed = ["name", "target", "skill_instant", "chance", "buff_ids", "on_hit", "on_miss",
        "queue", "duration", "buff_duration_type", "buff_is_clear_debuff_valid",
        "apply_once", "curio_result_type", "has_description", "buff_source_type",
        "keyStatus", "monsterType"];
    if effect.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        || text(effect, "target")? != "performer"
    {
        return Err("无法预测: alternate named instant Buff effect".into());
    }
    // These fields belong to result dispatch and presentation. The instant
    // selection callback builds the templates once before resolving targets.
    for key in ["apply_once", "has_description"] {
        if effect.param(key).is_some() {
            crate::effects::flag(effect, key)?;
        }
    }
    let ids = effect.param("buff_ids").ok_or("missing instant Buff IDs")?;
    let source = instant_source(effect)?;
    let duration = effect.param("duration").map(|_| number(effect, "duration")).transpose()?;
    let effect_clock = effect.param("buff_duration_type").map(|_| text(effect, "buff_duration_type")).transpose()?;
    let effect_clear = if effect.param("buff_is_clear_debuff_valid").is_some() {
        crate::effects::flag(effect, "buff_is_clear_debuff_valid")?
    } else { true };
    let mut rows = Vec::with_capacity(ids.values.len());
    for id in &ids.values {
        let buff = game.buffs.get(&id.text).and_then(|row| row.as_object())
            .ok_or_else(|| format!("无法预测: missing named instant Buff {}", id.text))?;
        let keys = ["id", "stat_type", "stat_sub_type", "amount", "duration", "duration_type",
            "rule_type", "is_false_rule", "remove_if_not_active", "rule_data",
            "is_clear_debuff_valid", "has_description", "description_tooltip_id",
            "remove_on_battle_complete"];
        let stat = match (buff["stat_type"].as_str(), buff["stat_sub_type"].as_str()) {
            (Some("combat_stat_add"), Some("attack_rating" | "crit_chance")) => 2,
            (Some("combat_stat_multiply"), Some("damage_low" | "damage_high")) => 3,
            (Some(stat), Some(_)) if game.overlay.steam_28385 => crate::steam_buff_registry::index(crate::steam_buff_registry::STATS, stat)?,
            _ => return Err("无法预测: named instant Buff stat".into()),
        };
        let rule = match buff["rule_type"].as_str() {
            Some("always") => 0,
            Some("target_is_vampire") => 30,
            Some("target_is_guarded") => 34,
            Some("is_stealthed") => 35,
            Some(rule) if game.overlay.steam_28385 => crate::steam_buff_registry::index(crate::steam_buff_registry::RULES, rule)?,
            _ => return Err("无法预测: named instant Buff condition".into()),
        };
        let bool_field = |key, fallback| buff.get(key)
            .map(|value| value.as_bool().ok_or("invalid named instant Buff flag"))
            .transpose().map(|value| value.unwrap_or(fallback));
        let invert = bool_field("is_false_rule", false)?;
        let remove_inactive = bool_field("remove_if_not_active", false)?;
        let rule_data = &buff["rule_data"];
        if buff.keys().any(|key| !keys.contains(&key.as_str())
            && !(game.overlay.steam_28385
                && dd_data::mechanics::Activation::additional_effect_fields().any(|field| field == key.as_str())
                && buff[key].as_array().is_some_and(|ids| ids.iter().all(|id| id.as_str().is_some_and(|s| !s.is_empty()))))
            && !(game.overlay.steam_28385 && key == "clear_buffs_on_rule_active"
                && matches!(rule, 0 | 16) && buff.get(key).is_some_and(|ids| ids.is_array())))
            || rule_data.as_object().is_none_or(|fields| fields.len() != 2)
            || !game.overlay.steam_28385 && (rule_data["float"].as_f64() != Some(0.0) || rule_data["string"] != "")
            || remove_inactive && rule != 35
        {
            return Err("无法预测: alternate named instant Buff rule data".into());
        }
        let amount = buff["amount"].as_f64().map(|value| value as f32)
            .filter(|value| value.is_finite()).ok_or("invalid named instant Buff amount")?;
        // 4c4b9f uses source2, while 4c4bb3 keeps a positive named base
        // duration. Otherwise it copies the instant template's -1.
        let base = buff.get("duration").map(|value| value.as_i64().ok_or("invalid named duration"))
            .transpose()?.filter(|value| *value > 0).map_or(-1.0, |value| value as f32);
        let effective = duration.filter(|value| *value != 0.0 && stat != 88).unwrap_or(base);
        if game.overlay.steam_28385 && effective.is_finite() && crate::named_buffs::skip_dot(stat, amount, effective) {
            continue;
        }
        if !effective.is_finite() || effective.fract() != 0.0 || effective < -1.0 || effective >= i32::MAX as f32 {
            return Err("无法预测: named instant Buff duration".into());
        }
        let base_clock = buff.get("duration_type")
            .map(|value| value.as_str().ok_or("invalid named Buff clock")).transpose()?;
        let clock = crate::named_buffs::named_clock(effect_clock, base as i64, base_clock);
        if !matches!(clock, "after_turn" | "before_turn" | "combat_end" | "quest_end" | "none") {
            return Err("无法预测: named instant Buff clock".into());
        }
        let subtype = buff["stat_sub_type"].as_str().ok_or("invalid named instant subtype")?;
        let text = rule_data["string"].as_str().ok_or("invalid named instant Buff rule text")?;
        let number = rule_data["float"].as_f64().map(|n| n as f32)
            .filter(|n| n.is_finite()).ok_or("invalid named instant Buff rule number")?;
        let mut row = stat_buff_node(stat, subtype, amount, effective as i32, source, rule, text);
        row.at_mut("ruledata_number")?.set(float(number))?;
        row.at_mut("id")?.set(Value::String(id.text.clone()))?;
        row.at_mut("duration_type")?.set(Value::String(clock.into()))?;
        row.at_mut("is_false_rule")?.set(Value::Bool(invert))?;
        row.at_mut("remove_if_not_active")?.set(Value::Bool(remove_inactive))?;
        row.at_mut("remove_on_battle_complete")?.set(Value::Bool(bool_field("remove_on_battle_complete", false)?))?;
        row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(effect_clear && bool_field("is_clear_debuff_valid", true)?))?;
        row.at_mut("has_description")?.set(Value::Bool(bool_field("has_description", true)?))?;
        rows.push(row);
    }
    Ok(rows)
}

fn templates(game: &GameData, skill: &Skill) -> Result<Vec<Node>, String> {
    // Original66c00 registers these ten fields;4aac30 iterates that order,
    // inserting add before multiply for each one, skipping zero amounts.
    macro_rules! stat_fields {
        ($($id:literal),+ $(,)?) => {
            [$(($id, concat!($id, "_add"), concat!($id, "_multiply"))),+]
        };
    }
    const STATS: [(&str, &str, &str); 10] = stat_fields![
        "damage_low",
        "damage_high",
        "defense_rating",
        "protection_rating",
        "speed_rating",
        "attack_rating",
        "crit_chance",
        "max_hp",
        "riposte_on_hit_chance",
        "riposte_on_miss_chance",
    ];
    let mut out = vec![];
    for effect in &skill.effects {
        let r = game.effect_source(&effect.name)?;
        if !instant(r)? {
            continue;
        }
        if r.param("buff_ids").is_some() {
            out.extend(named_instant_templates(game, r)?);
            continue;
        }
        let allowed = [
            "name",
            "target",
            "chance",
            "curio_result_type",
            "monsterType",
            "keyStatus",
            "duration",
            "combat_stat_buff",
            "on_hit",
            "on_miss",
            "apply_once",
            "skill_instant",
            "buff_source_type",
            "buff_duration_type",
            "buff_is_clear_debuff_valid",
        ];
        for p in &r.params {
            if !allowed.contains(&p.name.as_str())
                && !STATS
                    .iter()
                    .any(|&(_, add, multiply)| p.name == add || p.name == multiply)
            {
                return Err(format!(
                    "无法预测: instant effect {} .{} not implemented",
                    effect.name, p.name
                ));
            }
        }
        if text(r, "target")? != "performer"
            || number(r, "chance")? < 1.0
            || number(r, "combat_stat_buff")? != 1.0
        {
            return Err("无法预测: instant effect target/chance/Buff source not aligned".into());
        }
        if r.param("apply_once").is_some()
            && !["false", "0"].contains(&text(r, "apply_once")?.to_ascii_lowercase().as_str())
        {
            // Actor::ApplySkillInstantBuffs iterates the skill's effect
            // definitions once when refreshing source 2. The attack's
            // per-target result dispatch has its own apply_once gate.
            let conditional_group = conditional_group_once(game, skill)?;
            let group_mark = effect.name == "Damage Marked Target"
                && matches!(effect.conditions.as_slice(), [dd_data::combat::Condition::Status(status)] if status == "tagged");
            if (skill.target.multi && !conditional_group && !group_mark && !game.overlay.steam_28385)
                || !["true", "1"].contains(&text(r, "apply_once")?.to_ascii_lowercase().as_str())
            {
                return Err("无法预测: once-only group instant Buff behavior not aligned".into());
            }
        }
        // Effect constructor4d84bd clears150..157, including duration154.
        // Source2 starts with -1 at4aa812;4afce9 retains it when the
        // effect's explicit duration is absent/zero. It is indefinite.
        let supplied = if r.param("duration").is_some() {
            number(r, "duration")?
        } else {
            0.0
        };
        let n = if supplied == 0.0 { -1.0 } else { supplied };
        if n.fract() != 0.0 || n < -1.0 || n >= i32::MAX as f32 {
            return Err("无法预测: unsupported instant Buff duration".into());
        }
        let (rule, ruletext) = if r.param("monsterType").is_some() {
            (14, text(r, "monsterType")?)
        } else if r.param("keyStatus").is_some() {
            (13, text(r, "keyStatus")?)
        } else {
            (0, "")
        };
        let source = instant_source(r)?;
        let clock = crate::named_buffs::named_clock(
            r.param("buff_duration_type").map(|_| text(r, "buff_duration_type")).transpose()?,
            -1, None,
        );
        if !matches!(clock, "after_turn" | "before_turn" | "combat_end" | "quest_end") {
            return Err("无法预测: inline instant Buff clock".into());
        }
        let clearable = r.param("buff_is_clear_debuff_valid").is_none()
            || crate::effects::flag(r, "buff_is_clear_debuff_valid")?;
        for (stat, add, multiply) in STATS {
            for (name, kind) in [(add, 2), (multiply, 3)] {
                if r.param(name).is_none() {
                    continue;
                }
                let amount = number(r, name)?;
                if amount != 0.0 {
                    let mut row = stat_buff_node(kind, stat, amount, n as i32, source, rule, ruletext);
                    if clock != "after_turn" {
                        row.at_mut("duration_type")?.set(Value::String(clock.into()))?;
                    }
                    if !clearable {
                        row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(false))?;
                    }
                    out.push(row);
                }
            }
        }
    }
    Ok(out)
}
pub(crate) fn has_instant_templates(game: &GameData, skill: &Skill) -> Result<bool, String> {
    Ok(!templates(game, skill)?.is_empty())
}
fn same_signature(a: &Node, b: &Node) -> Result<bool, String> {
    let aa = a.children()?;
    let bb = b.children()?;
    if aa.len() != bb.len() {
        return Ok(false);
    }
    for (a, b) in aa.iter().zip(bb) {
        if a.name != b.name {
            return Ok(false);
        }
        if a.name != "duration" && a.value() != b.value() {
            return Ok(false);
        }
    }
    Ok(true)
}
fn matches_retained(
    state: &BattleState, actor: &Actor, observed: &[Node], templates: &[Node],
) -> Result<bool, String> {
    // A source override persists across source-2 removal. Never infer which
    // skill was selected from an unrelated persistent Buff alone.
    if templates.iter().any(|row| row.field("source") != Some(&Value::Uint32(2)))
        && !state.input_context.retained_skills.contains_key(&actor.key)
    {
        return Ok(false);
    }
    if state.steam_qualification.is_some() && needs_separate_refresh(state, actor, templates)? {
        // Recover the surviving source-2 rows, including self-clearing A -> B.
        // Keep the original templates (and their GUID costs) for execution.
        let mut projected = state.clone();
        attach_refresh(&mut projected, actor, templates.to_vec())?;
        let expected = source_two(projected.properties.buff_group(actor)?)?;
        if observed.len() != expected.len() {
            return Ok(false);
        }
        for (saved, row) in observed.iter().zip(&expected) {
            if !same_signature(saved, row)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let mut observed = observed.iter().peekable();
    let mut stealth = None;
    for row in templates {
        if let Some(saved) = observed.peek()
            && same_signature(saved, row)?
        {
            observed.next();
            continue;
        }
        // A conditional instant row can consume a GUID and disappear in
        // the same refresh. The surviving source2 vector may omit it.
        if state.steam_qualification.is_some() && crate::conditional_buffs::stealth_gated(row)? {
            let active = match stealth {
                Some(value) => value,
                None => {
                    let value = crate::conditional_buffs::stealthed(state, actor)?;
                    stealth = Some(value);
                    value
                }
            };
            if row.at("is_false_rule")?.value()? == &Value::Bool(active) {
                continue;
            }
        }
        return Ok(false);
    }
    Ok(observed.next().is_none())
}

fn apply_instant_duration(
    state: &BattleState, game: &GameData, actor: &Actor, skill: &Skill, rows: &mut [Node],
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let resolver = Resolver::new(game)?;
    if state.steam_qualification.is_none() {
        return resolver.require_unmodified_buff_duration(state, actor);
    }
    for row in rows {
        let Value::Uint32(rule) = *row.at("rule")?.value()? else {
            return Err("invalid instant Buff rule".into());
        };
        let Value::Int32(duration) = *row.at("duration")?.value()? else {
            return Err("invalid instant Buff duration".into());
        };
        let amount = resolver.attachment_duration_modifier(state, actor, actor, Some(skill), rule)?;
        let adjusted = (duration as f32 * (1.0 + amount)).round();
        if !adjusted.is_finite() || adjusted < i32::MIN as f32 || adjusted >= i32::MAX as f32 {
            return Err("无法预测: instant Buff duration outside native range".into());
        }
        row.at_mut("duration")?.set(Value::Int32(adjusted as i32))?;
    }
    Ok(())
}

fn source_two(group: &Node) -> Result<Vec<Node>, String> {
    group
        .children()?
        .iter()
        .filter_map(|n| match n.at("source").and_then(Node::value) {
            Ok(Value::Uint32(2)) => Some(Ok(n.clone())),
            Ok(Value::Uint32(_)) => None,
            _ => Some(Err("无法预测: invalid native Buff source".into())),
        })
        .collect()
}
fn needs_separate_refresh(
    state: &BattleState, actor: &Actor, rows: &[Node],
) -> Result<bool, String> {
    if rows.is_empty() {
        return Ok(false);
    }
    Ok(rows.iter().any(|row| row.field("source") != Some(&Value::Uint32(2))
        || state.clear_on_activation.has_list(row))
        || state.properties.buff_rows(actor)?.iter()
            .chain(state.live_runtime_buffs.get(&actor.key).into_iter().flatten())
            .any(|row| state.clear_on_activation.has_list(row)))
}

fn attach_refresh(state: &mut BattleState, actor: &Actor, rows: Vec<Node>) -> Result<(), String> {
    if state.steam_qualification.is_some() && needs_separate_refresh(state, actor, &rows)? {
        // Remove source 2 before the first Effect. Insert
        // each instance with refresh enabled, even if it removes itself.
        attach_refresh(state, actor, Vec::new())?;
        for row in rows {
            let prior = crate::conditional_buffs::prior_stealth(state, actor)?;
            crate::buffs::append_rows(state, actor, vec![row])?;
            crate::conditional_buffs::refresh(state, actor, prior)?;
        }
        return Ok(());
    }
    let path = format!("{}/buff_group", actor.actor_path);
    let mut group = state.properties.subtree(&actor.document, &path)?;
    if rows.is_empty() && source_two(&group)?.is_empty() {
        return Ok(());
    }
    group
        .children_mut()?
        .retain(|n| n.at("source").and_then(Node::value) != Ok(&Value::Uint32(2)));
    let counter = format!("{}/buff_group_next_guid", actor.actor_path);
    let mut guid = match state.properties.value(&actor.document, &counter)? {
        Value::Uint32(n) => *n,
        _ => return Err("无法预测: invalid Buff GUID".into()),
    };
    for mut row in rows {
        if group.children()?.iter().any(|n| n.name == guid.to_string()) {
            return Err("无法预测: duplicate Buff GUID".into());
        }
        row.name = guid.to_string();
        guid = guid.checked_add(1).ok_or("native Buff GUID overflow")?;
        group.children_mut()?.push(row);
    }
    let mut properties = state.properties.clone();
    properties.replace_subtree(&actor.document, &path, group)?;
    properties.set(&actor.document, &counter, Value::Uint32(guid))?;
    state.properties = properties;
    crate::conditional_buffs::refresh(state, actor, None)
}
/// UI selection/phase29 uses the Rules generator. The fixed instant-effect
/// result roll does not suppress4aae10's independent trait block gate.
pub fn refresh_selected(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    refresh_for_actor(state, game, skill, &actor)
}

/// At the Steam decision boundary, the UI can immediately reselect the
/// retained skill. Even a skill with no instant effects changes the next
/// gesture to a phase-30 switch when the player chooses a different skill.
pub(crate) fn settle_automatic_selection(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    if state.steam_qualification.is_none() || state.route_loot.is_none() || state.context.phase != 29 {
        return Ok(());
    }
    let actor = state.current_actor()?.clone();
    let Some(retained) = state.input_context.retained_skills.get(&actor.key) else {
        return Ok(());
    };
    let Some(skill) = actor.definition.skills.iter().find(|skill| &skill.id == retained) else {
        return Ok(());
    };
    let matrix = crate::route_qualification::for_route_state(state, game)?;
    let Some(row) = matrix.skills.iter().find(|row| &row.skill == retained) else {
        return Ok(());
    };
    match row.usable.known() {
        Some(true) => {
            refresh_for_actor(state, game, skill, &actor)?;
            state.context.phase = 30;
        }
        Some(false) => {}
        None => return Err(format!("无法预测: retained skill {retained} automatic targeting not aligned")),
    }
    Ok(())
}
/// ActorDoSkill59d603 uses Rules, then59d6a2 uses Battle. Both reconstruct
/// source2; neither generator can be substituted for the fixed effect roll.
pub(crate) fn refresh_execution(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    refresh_execution_for(state, game, skill, &actor)
}
pub(crate) fn refresh_execution_for(
    state: &mut BattleState, game: &GameData, skill: &Skill, actor: &Actor,
) -> Result<(), String> {
    refresh_with_stream(state, game, skill, actor, "Rules")?;
    refresh_with_stream(state, game, skill, actor, "Battle")
}
pub(crate) fn refresh_for_actor(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    actor: &Actor,
) -> Result<(), String> {
    refresh_with_stream(state, game, skill, actor, "Rules")
}
fn refresh_with_stream(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    actor: &Actor,
    stream: &str,
) -> Result<(), String> {
    let mut rows = templates(game, skill)?;
    apply_instant_duration(state, game, actor, skill, &mut rows)?;
    //464650 supplies a fixed effect roll, but4ab041 separately samples the
    // provided generator for every instant effect on a virtuous Hero, even
    // with the constructor-default zero block chance. T4 ordinal6 proves
    // Rules,Rules / hostile retarget / Rules,Battle before the attack cache.
    // Unknown/triggered trait reactions still refuse the entire prediction.
    for effect in &skill.effects {
        let raw = game.effect_source(&effect.name)?;
        if instant(raw)? {
            crate::effects::trait_acceptance(state, game, raw, actor, stream)?;
        }
    }
    attach_refresh(state, actor, rows)
}
/// Original5a2a76 clears a Hero's source2 after building the hostile result,
/// before Timeline damage/effects. Ordinary Monsters bypass this call.
/// This removal never advances the Buff GUID.
pub fn clear_selected(state: &mut BattleState) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    attach_refresh(state, &actor, vec![])
}
/// A target-only input must not silently substitute another saved Buff
/// context. This signature check does not infer a gesture from an afterstate.
pub fn require_retained_signature(
    state: &BattleState,
    game: &GameData,
    skill: &Skill,
) -> Result<(), String> {
    let actor = state.current_actor()?;
    let group = state
        .properties
        .subtree(&actor.document, &format!("{}/buff_group", actor.actor_path))?;
    let old = source_two(&group)?;
    let rows = templates(game, skill)?;
    if !matches_retained(state, actor, &old, &rows)? {
        return Err("无法预测: retained skill input disagrees with saved Buff signature".into());
    }
    Ok(())
}
/// An instant effect also follows its ordinary on-hit/on-miss Timeline path
/// (5a3a42 -> 4b0d00). Unlike464650, that path appends its own rows without
/// clearing other effects. The result builder has already cleared source2.
pub fn apply_result_effect(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    effect_name: &str,
) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    let mut selected = skill.clone();
    selected.effects.retain(|effect| effect.name == effect_name);
    if selected.effects.len() != 1 {
        return Err("无法预测: ambiguous instant result effect".into());
    }
    let mut rows = templates(game, &selected)?;
    apply_instant_duration(state, game, &actor, skill, &mut rows)?;
    if rows.is_empty() {
        return Ok(());
    }
    // The Timeline reuses the same named rows but preserves earlier
    // source2 attachments. Their GUIDs are allocated before cleanup.
    for row in rows {
        crate::buffs::append_rows(state, &actor, vec![row])?;
        crate::conditional_buffs::refresh(state, &actor, None)?;
    }
    Ok(())
}
/// Hero+8e0 survives other actors' turns: the +10 interface at58c461 is
/// null for Hero (233570), whereas +18/+20 return self (48a6f0).
/// Do not guess a skill index from an absent runtime pointer. Reconstruct
/// only when every matching saved signature yields the same new Buffs.
pub fn refresh_retained(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    //58c461 calls the OLD actor's Monster interface;58c470 clears its8e0
    // when the actor changes. A returning ordinary Monster therefore clears
    // source2 with a null selection, including nonempty prior skill Buffs.
    if state
        .input_context
        .active_monster_skill
        .as_ref()
        .is_some_and(|(key, _)| *key != actor.key)
    {
        state.input_context.active_monster_skill = None;
    }
    if actor.hero.is_none() {
        if let Some((_, id)) = state.input_context.active_monster_skill.clone() {
            let skill = actor
                .definition
                .skills
                .iter()
                .find(|s| s.id == id)
                .ok_or("无法预测: active Monster selected skill absent")?;
            return refresh_with_stream(state, game, skill, &actor, "Battle");
        }
        return attach_refresh(state, &actor, vec![]);
    }
    if state
        .input_context
        .known_empty_selections
        .contains(&actor.key)
    {
        // The direct turn-transition refresh clears source2 for a null
        // pointer too. This is distinct from SelectCombatAbility(-1), which
        // runs later in phase17 and skips the instant-Buff function entirely.
        return attach_refresh(state, &actor, vec![]);
    }
    if let Some(id) = state.input_context.retained_skills.get(&actor.key) {
        let matches = actor
            .definition
            .skills
            .iter()
            .chain(crate::riposte::class_skill(&actor))
            .filter(|s| &s.id == id)
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err(
                "无法预测: retained equipped/class-riposte skill is absent or ambiguous".into(),
            );
        }
        let skill = matches[0];
        // A miss can clear all source2 rows without clearing8e0. A proved
        // earlier selector/accepted action identifies that pointer even when
        // the saved signature is empty;58c330 must still recreate its Buffs.
        //58c781/58c7fd passes Battle+2f0 when restoring a retained pointer.
        return refresh_with_stream(state, game, skill, &actor, "Battle");
    }
    if actor.key.side == Side::Heroes {
        for field in ["affliction_type_id", "virtue_type_id"] {
            if state
                .properties
                .value(&actor.document, &format!("{}/{field}", actor.path))?
                != &Value::String(String::new())
            {
                return Err(
                    "无法预测: retained trait skill needs original selected pointer".into(),
                );
            }
        }
    }
    let group = state
        .properties
        .subtree(&actor.document, &format!("{}/buff_group", actor.actor_path))?;
    let old = source_two(&group)?;
    if old.is_empty() {
        return Ok(());
    }
    let mut matched: Option<Vec<Node>> = None;
    for skill in &actor.definition.skills {
        let mut candidate = templates(game, skill)?;
        if !matches_retained(state, &actor, &old, &candidate)? {
            continue;
        }
        apply_instant_duration(state, game, &actor, skill, &mut candidate)?;
        if let Some(previous) = &matched {
            if previous.len() != candidate.len()
                || previous.iter().zip(&candidate).any(|(a, b)| !a.same_values(b))
            {
                return Err("无法预测: ambiguous retained skill Buff construction".into());
            }
        } else {
            matched = Some(candidate);
        }
    }
    attach_refresh(
        state,
        &actor,
        matched
            .ok_or("无法预测: retained skill not identified by complete native Buff signature")?,
    )
}

/// Phase17 validates the retained pointer after the ordinary instant-Buff
/// refresh. Selecting -1 clears the pointer/index, while retaining those Buffs.
pub(crate) fn clear_retained_skill(state: &mut BattleState, actor: crate::battle_state::ActorKey) {
    state.input_context.retained_skills.remove(&actor);
    state.input_context.known_empty_selections.insert(actor);
    crate::private010::cleared_selection(state, actor);
}

pub(crate) fn invalidate_retained_at_start(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let actor=state.current_actor()?.clone();
    if actor.key.side!=Side::Heroes{return Ok(())}
    let Some(id)=state.input_context.retained_skills.get(&actor.key) else{return Ok(())};
    // Linux phase17 d6b5b0 tests the current ability's native riposte flag
    // before launch/target validity and takes the same select(-1) branch.
    // Automatic counterattacks replace8e0 without selecting a Hero slot;
    // refresh its source2 above, then clear only pointer/current slot here.
    if crate::riposte::class_skill(&actor).is_some_and(|r|&r.id==id){
        clear_retained_skill(state, actor.key);
        return Ok(());
    }
    let skill=actor.definition.skills.iter().find(|s|&s.id==id).ok_or("无法预测: retained start-turn skill absent")?;
    // Steam's turn-start scan walks the opponent array in order. At each
    // entry it clears the retained selection on stealth before testing
    // that entry's target predicate. It stops on the first valid target.
    if state.steam_qualification.is_some() && actor.hero.is_some()
        && !skill.target.friendly && !skill.target.ranks.is_empty()
        && state.properties.value(&actor.document, &format!("{}/controlling_actor_guid", actor.actor_path))?
            == &Value::Uint32(0)
    {
        let mut before_stealth = Vec::new();
        for target in state.actors.iter().filter(|target| target.key.side == Side::Monsters) {
            if crate::conditional_buffs::stealthed(state, target)? {
                let earlier_valid = if before_stealth.is_empty() {
                    false
                } else {
                    // Reuse the native target facts at this turn's formation;
                    // qualify the predicate only, before phase 29 chooses a skill.
                    let mut input = state.clone();
                    input.context.phase = 29;
                    let matrix = crate::route_qualification::for_route_state(&input, game)?;
                    let mut valid = false;
                    if let Some(row) = matrix.skills.iter().find(|row| row.skill == skill.id) {
                        for key in before_stealth {
                            let fact = row.targets.iter().find(|fact| fact.target == key)
                                .ok_or("retained target absent from qualification")?;
                            valid |= fact.raw_predicate.known()
                                .ok_or("无法预测: retained skill target predicate not aligned")?;
                            if valid { break; }
                        }
                    }
                    valid
                };
                if !earlier_valid {
                    clear_retained_skill(state, actor.key);
                    return Ok(());
                }
                break;
            }
            before_stealth.push(target.key);
        }
    }
        let ordinary=!skill.target.multi && !skill.target.random
            && skill.tactical.extra_targets_count==0;
        // Original self-only skills have an empty target-rank mask. Their
        // 3ae branch tests the performer instead of searching target ranks;
        // absence of rank bits does not invalidate a retained self selection.
        let abyssal_group = actor.class == "occultist" && skill.id == "abyssal_artillery"
            && skill.target.multi && !skill.target.random && !skill.target.friendly
            && skill.target.ranks == [3, 4] && skill.tactical.extra_targets_count == 0;
        let no_rank_target=(ordinary || abyssal_group) && !skill.target.ranks.is_empty() && !state.actors.iter().any(|target|
            (target.key.side==actor.key.side)==skill.target.friendly
            && skill.target.ranks.iter().any(|r|(1..=4).contains(r)&&target.formation_mask&(1<<(*r-1))!=0));
        if abyssal_group && no_rank_target {
            // HasValidTargets asks GetIsTargetable for each opponent. A
            // target-rank override can reach actors outside the skill mask.
            let target_override = state.qualification.as_ref()
                .and_then(|proof| proof.at_state(state).ok())
                .and_then(|facts| facts.heroes.get(&actor.key))
                .and_then(|hero| hero.rank_overrides().target.known());
            if target_override != Some(false) {
                return Err("无法预测: retained Abyssal Artillery needs current target-rank override qualification".into());
            }
        }
        let exhausted=if let Some(limit)=skill.per_battle_limit {
            let group=format!("{}/battle_limited_combat_skill_uses",actor.actor_path);
            if state.properties.children(&actor.document,&actor.actor_path)?.iter().any(|n|n=="battle_limited_combat_skill_uses") {
                let key=crate::action_context::limited_use_key(&skill.id);
                if state.properties.children(&actor.document,&group)?.iter().any(|n|n==&key) {
                    let Value::Uint32(count)=state.properties.value(&actor.document,&format!("{group}/{key}"))? else{return Err("无法预测: retained skill-use counter type".into())};
                    *count>=u32::from(limit)
                }else{false}
            }else{false}
        }else{false};
    let cannot_launch=!skill.launch.contains(&((actor.formation_mask.trailing_zeros()+1) as u8));
    if no_rank_target||exhausted||cannot_launch {
        clear_retained_skill(state, actor.key);
    }
    Ok(())
}
