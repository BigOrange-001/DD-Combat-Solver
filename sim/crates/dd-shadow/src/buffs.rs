//! Typed native DOT Buff construction. Field order/types and defaults come
//! from original4ab6c4/4930e0; attachment GUID comes from5b1bc0.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    native_schema::Value,
    native_tree::Node,
};
use serde::Serialize;
use std::collections::BTreeMap;
#[derive(Debug, Clone, Serialize)]
pub struct Attached {
    pub guid: u32,
    pub amount: f32,
    pub duration: i32,
}
fn f32_value(n: f32) -> Value {
    Value::Float32 {
        bits: n.to_bits(),
        value: f64::from(n),
    }
}

pub(crate) fn clearable_debuff(
    row: &Node, definitions: &BTreeMap<String, serde_json::Value>,
) -> Result<bool, String> {
    let Value::Uint32(stat) = *row.at("stat_type")?.value()? else {
        return Err("invalid native Buff stat".into());
    };
    // Steam 4cd020 checks the per-row flag, whether the modifier is
    // beneficial, the source registration, and the stat's exclusion flag.
    if row.at("is_clear_debuff_valid")?.value()? != &Value::Bool(true)
        || !matches!(row.at("source")?.value()?, Value::Uint32(1 | 8 | 11 | 15 | 30))
        || excludes_removal(stat)
    {
        return Ok(false);
    }
    Ok(!beneficial(row, stat, definitions)?)
}

fn excludes_removal(stat: u32) -> bool {
    matches!(stat, 0 | 1 | 4 | 5 | 31 | 34 | 35 | 36 | 38 | 43 | 88)
}

pub(crate) fn transferable(
    row: &Node, definitions: &BTreeMap<String, serde_json::Value>, positive: bool,
) -> Result<bool, String> {
    let Value::Uint32(stat) = *row.at("stat_type")?.value()? else {
        return Err("invalid native Buff stat".into());
    };
    // 5c4130/5c40d0 share the stat exclusion bit with cleansing,
    // and require skill source 1. The per-row cleanse flag is independent.
    Ok(row.at("source")?.value()? == &Value::Uint32(1)
        && !excludes_removal(stat) && beneficial(row, stat, definitions)? == positive)
}

fn beneficial(row: &Node, stat: u32, definitions: &BTreeMap<String, serde_json::Value>) -> Result<bool, String> {
    let Value::Float32 { value, .. } = *row.at("amount")?.value()? else {
        return Err("invalid native Buff modifier".into());
    };
    if stat >= 102 || !value.is_finite() {
        return Err("无法预测: unregistered or nonfinite debuff modifier".into());
    }
    let Value::String(id) = row.at("id")?.value()? else {
        return Err("invalid native Buff identifier".into());
    };
    if let Some(definition) = definitions.get(id) {
        // Steam 4a9c80 checks explicit polarity before using the stat and
        // amount. Duelist's all-rank attack Buffs are positive with amount 0.
        if definition["force_positive"] == true {
            return Ok(true);
        }
        if definition["force_negative"] == true {
            return Ok(false);
        }
        if value == 0.0 && definition.as_object().is_some_and(|fields| {
            fields.iter().any(|(key, ids)| (key.ends_with("_additional_effect_ids") || key == "clear_buffs_on_rule_active")
                && ids.as_array().is_some_and(|ids| !ids.is_empty()))
        }) {
            return Ok(true);
        }
    }
    // Direction bit at Steam stat-registration entry +0x50.
    let positive_is_beneficial = matches!(stat, 2 | 3 | 6..=23 | 25 | 29 | 32 | 36..=39
        | 41..=43 | 46 | 48..=53 | 55 | 57 | 59 | 61 | 63 | 65 | 67..=71 | 73 | 78
        | 82..=87 | 89 | 91 | 93..=100);
    Ok(if positive_is_beneficial { value > 0.0 } else { value < 0.0 })
}

pub(crate) fn clear_debuffs(
    state: &mut BattleState, game: &dd_data::combat::GameData, actor: &Actor,
) -> Result<bool, String> {
    remove_matching(state, actor, |row| clearable_debuff(row, &game.buffs))
}

pub(crate) fn remove_matching(
    state: &mut BattleState, actor: &Actor, mut matches: impl FnMut(&Node) -> Result<bool, String>,
) -> Result<bool, String> {
    let path = format!("{}/buff_group", actor.actor_path);
    let mut group = state.properties.subtree(&actor.document, &path)?;
    let mut remove = group.children()?.iter().map(&mut matches)
        .collect::<Result<Vec<_>, _>>()?.into_iter();
    let rows = group.children_mut()?;
    let before = rows.len();
    rows.retain(|_| !remove.next().unwrap());
    let saved_removed = rows.len() != before;
    let live_removed = if let Some(live) = state.live_runtime_buffs.get_mut(&actor.key) {
        let mut remove = live.iter().map(matches).collect::<Result<Vec<_>, _>>()?.into_iter();
        let before = live.len();
        live.retain(|_| !remove.next().unwrap());
        live.len() != before
    } else {
        false
    };
    if saved_removed {
        state.properties.replace_subtree(&actor.document, &path, group)?;
    }
    Ok(saved_removed || live_removed)
}

pub(crate) fn remove_status(
    state: &mut BattleState, game: &dd_data::combat::GameData, actor: &Actor,
    matches: impl Fn(&Node) -> Result<bool, String>,
) -> Result<bool, String> {
    let prior_stealth = crate::conditional_buffs::prior_stealth(state, actor)?;
    let mut affects_party = false;
    let removed = remove_matching(state, actor, |row| {
        let remove = matches(row)?;
        if remove && row.at("target")?.value()? == &Value::Uint32(1) {
            affects_party = true;
        }
        Ok(remove)
    })?;
    if removed && state.steam_qualification.is_some() {
        // Hero's virtual removal (5ce600) refreshes the raid party when
        // a removed row targets the party (5db416). Monster 5fd280 only
        // refreshes its owner. Refresh has a real inactive-row cleanup.
        refresh_status_change(state, game, actor, affects_party, prior_stealth)?;
    }
    Ok(removed)
}

pub(crate) fn refresh_after_status_change(
    state: &mut BattleState, game: &dd_data::combat::GameData, actor: &Actor, affects_party: bool,
) -> Result<(), String> {
    refresh_status_change(state, game, actor, affects_party, None)
}

fn refresh_status_change(
    state: &mut BattleState, game: &dd_data::combat::GameData, actor: &Actor, affects_party: bool,
    prior_stealth: Option<bool>,
) -> Result<(), String> {
    if affects_party && actor.hero.is_some() {
        let actors = state.actors.clone();
        for hero in actors.iter().filter(|member| member.key.side == Side::Heroes) {
            let prior = if hero.key == actor.key { prior_stealth } else { None };
            crate::hp_reaction011::cleanup_actor_with_prior_stealth(state, game, hero, prior)?;
        }
        Ok(())
    } else {
        crate::hp_reaction011::cleanup_actor_with_prior_stealth(state, game, actor, prior_stealth)
    }
}

pub(crate) fn append_rows(
    state: &mut BattleState,
    target: &Actor,
    rows: Vec<Node>,
) -> Result<Vec<Attached>, String> {
    let counter = format!("{}/buff_group_next_guid", target.actor_path);
    let mut guid = match state.properties.value(&target.document, &counter)? {
        Value::Uint32(n) => *n,
        _ => return Err("invalid native Buff GUID".into()),
    };
    let path = format!("{}/buff_group", target.actor_path);
    let mut group = state.properties.subtree(&target.document, &path)?;
    let mut attached = Vec::with_capacity(rows.len());
    for mut row in rows {
        let name = guid.to_string();
        if group.children()?.iter().any(|n| n.name == name) {
            return Err("无法预测: duplicate Buff GUID".into());
        }
        let amount = match row.at("amount")?.value()? {
            Value::Float32 { bits, .. } => f32::from_bits(*bits),
            _ => return Err("invalid native Buff amount".into()),
        };
        let duration = match row.at("duration")?.value()? {
            Value::Int32(n) => *n,
            _ => return Err("invalid native Buff duration".into()),
        };
        row.name = name;
        attached.push(Attached {
            guid,
            amount,
            duration,
        });
        guid = guid.checked_add(1).ok_or("native Buff GUID overflow")?;
        group.children_mut()?.push(row);
    }
    let mut properties = state.properties.clone();
    properties.replace_subtree(&target.document, &path, group)?;
    properties.set(&target.document, &counter, Value::Uint32(guid))?;
    state.properties = properties;
    Ok(attached)
}

// Source 25 marks class-authored auras on other living enemies. The provider
// GUID and class identify each independent instance even with two providers.
pub(crate) fn is_living_monster_aura(row: &Node) -> bool {
    let value = |name| row.at(name).and_then(Node::value);
    value("source") == Ok(&Value::Uint32(25))
        && matches!(value("stat_type"), Ok(Value::Uint32(2 | 3 | 33)))
        && value("rule") == Ok(&Value::Uint32(0))
        && value("duration") == Ok(&Value::Int32(-1))
        && matches!(value("duration_type"), Ok(Value::String(kind)) if kind == "none")
        && value("remove_if_not_active") == Ok(&Value::Bool(false))
        && value("is_false_rule") == Ok(&Value::Bool(false))
}

/// Steam 767e83..768072 clears source 25 from both parties after the
/// turn's duration event, then reapplies the current Monster class lists.
/// 76c390 copies each template with a new Buff GUID and no duration event.
pub(crate) fn refresh_monster_auras(state: &mut BattleState) -> Result<(), String> {
    if state.steam_qualification.is_none() { return Ok(()); }
    let actors = state.actors.clone();
    let is_aura = |row: &Node| row.at("source").and_then(Node::value) == Ok(&Value::Uint32(25));
    for target in actors.iter() {
        let path = format!("{}/buff_group", target.actor_path);
        if state.properties.object_block(&target.document, &path)
            .is_some_and(|rows| !rows.iter().any(is_aura))
        {
            continue;
        }
        let mut group = state.properties.subtree(&target.document, &path)?;
        let rows = group.children_mut()?;
        let count = rows.len();
        rows.retain(|row| !is_aura(row));
        if rows.len() != count {
            state.properties.replace_subtree(&target.document, &path, group)?;
        }
    }
    apply_monster_auras(state, &actors, None)
}

pub(crate) fn apply_spawned_monster_auras(state: &mut BattleState, key: ActorKey) -> Result<(), String> {
    if state.steam_qualification.is_none() { return Ok(()); }
    let actors = state.actors.clone();
    apply_monster_auras(state, &actors, Some(key))
}

fn apply_monster_auras(state: &mut BattleState, actors: &[Actor], spawned: Option<ActorKey>) -> Result<(), String> {
    for provider in actors.iter().filter(|actor| actor.key.side == Side::Monsters
        && actor.hero.is_none())
    {
        let lifecycle = &provider.definition.mechanics.lifecycle;
        for (side, buffs) in [(Side::Heroes, &lifecycle.aura_heroes), (Side::Monsters, &lifecycle.aura_allies)] {
            if buffs.is_empty() { continue; }
            let mut rows = Vec::new();
            for buff in buffs {
                let stat = match buff.stat_type.as_str() {
                    "combat_stat_add" => 2,
                    "combat_stat_multiply" => 3,
                    "disable_combat_skill_attribute" => 33,
                    stat => crate::steam_buff_registry::index(crate::steam_buff_registry::STATS, stat)?,
                };
                if buff.rule_type != "always" || buff.is_false_rule || buff.duration.is_some()
                    || buff.duration_type.is_some() || buff.activation.remove_if_not_active
                    || buff.activation.consume_on_rule_active || buff.activation.additional_effect_ids().next().is_some()
                    || !buff.activation.clear_buffs_on_rule_active.is_empty()
                {
                    return Err("无法预测: Monster class aura activation".into());
                }
                let mut row = crate::skill_buffs::stat_buff_node(stat, &buff.stat_sub_type, buff.amount as f32, -1, 25, 0, "");
                row.at_mut("id")?.set(Value::String(buff.id.clone()))?;
                row.at_mut("duration_type")?.set(Value::String("none".into()))?;
                row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(buff.clearable))?;
                row.at_mut("source_guid")?.set(Value::Uint32(provider.key.guid))?;
                row.at_mut("source_class_id")?.set(Value::Uint32(dd_data::dson013::hash(&provider.class)))?;
                rows.push(row);
            }
            for target in actors.iter().filter(|target| target.key.side == side && target.key != provider.key
                && spawned.is_none_or(|key| target.key == key || provider.key == key))
            {
                append_rows(state, target, rows.clone())?;
            }
        }
    }
    Ok(())
}
pub fn bleed(
    state: &mut BattleState,
    performer: &Actor,
    target: &Actor,
    amount: f32,
    duration: i32,
) -> Result<Attached, String> {
    // EffectApplyInternal chooses the performer kind independently of DOT
    // kind: Hero -> source6/GUID, Monster -> source5/class hash. Both still
    // retain the performer's GUID and class in the Buff itself.
    let source = damage_dot_source(state, performer);
    dot(state, performer, target, amount, duration, 5, source, "before_turn")
}
pub fn poison(
    state: &mut BattleState,
    performer: &Actor,
    target: &Actor,
    amount: f32,
    duration: i32,
) -> Result<Attached, String> {
    let source = damage_dot_source(state, performer);
    dot(state, performer, target, amount, duration, 4, source, "before_turn")
}

fn damage_dot_source(state: &BattleState, performer: &Actor) -> u32 {
    // Steam4c600d asks the Hero virtual. Changing sides under control
    // does not change a physical Hero's source code for either damage DOT.
    let hero = if state.steam_qualification.is_some() {
        performer.hero.is_some()
    } else {
        performer.key.side == Side::Heroes
    };
    if hero { 6 } else { 5 }
}

pub(crate) fn dot_clock(raw: &dd_data::darkest::Record) -> Result<&str, String> {
    // Select before_turn for an authored DOT. An explicit none
    // instead preserves the instance's default after_turn.
    if raw.param("buff_duration_type").is_none() {
        return Ok("before_turn");
    }
    match dd_data::combat::text(raw, "buff_duration_type")? {
        "none" | "round" | "after_turn" => Ok("after_turn"),
        clock @ ("before_turn" | "combat_end" | "quest_end") => Ok(clock),
        _ => Err("无法预测: unsupported DOT clock".into()),
    }
}

pub(crate) fn hp_dot_record(
    state: &mut BattleState, performer: &Actor, target: &Actor, amount: f32, duration: i32,
    stat: u32, raw: &dd_data::darkest::Record,
) -> Result<Attached, String> {
    // Only assign a damage source to damaging DOTs.
    let source = if stat == 36 { 0 } else { damage_dot_source(state, performer) };
    dot(state, performer, target, amount, duration, stat, source, dot_clock(raw)?)
}
pub(crate) fn apply_burn_amount(
    state: &mut BattleState, performer: &Actor, target: &Actor, base: f32, modifier: f32,
) -> Result<bool, String> {
    let stacks = burn_stacks(base, modifier)?;
    add_burn(state, target, stacks, Some(performer))?;
    Ok(stacks > 0)
}

pub(crate) fn burn_stacks(base: f32, modifier: f32) -> Result<i32, String> {
    let stacks = (base * modifier + base).round();
    if !stacks.is_finite() || stacks >= i32::MAX as f32 || stacks < i32::MIN as f32 {
        return Err("invalid native Burn amount".into());
    }
    Ok(stacks as i32)
}

pub(crate) fn add_burn(
    state: &mut BattleState,
    target: &Actor,
    stacks: i32,
    performer: Option<&Actor>,
) -> Result<(), String> {
    if stacks <= 0 { return Ok(()); }
    if let Some((name, before)) = burn_row(state, target)? {
        let after = before.checked_add(stacks).ok_or("burn stacks overflow")?;
        return state.properties.set(&target.document,
            &format!("{}/buff_group/{name}/amount", target.actor_path), f32_value(after as f32));
    }
    if let Some(performer) = performer {
        let source = if performer.key.side == Side::Heroes { 6 } else { 5 };
        dot(state, performer, target, stacks as f32, 9999, 88, source, "before_turn")?;
    } else {
        let mut row = crate::skill_buffs::stat_buff_node(88, "", stacks as f32, 9999, 1, 0, "");
        row.at_mut("duration_type")?.set(Value::String("before_turn".into()))?;
        append_rows(state, target, vec![row])?;
    }
    Ok(())
}

pub(crate) fn burn_row(state: &BattleState, target: &Actor) -> Result<Option<(String, i32)>, String> {
    let path = format!("{}/buff_group", target.actor_path);
    let mut found = None;
    for id in state.properties.children(&target.document, &path)? {
        let field = |name| state.properties.value(&target.document, &format!("{path}/{id}/{name}"));
        if field("stat_type")? != &Value::Uint32(88) { continue; }
        let amount = state.properties.float(&target.document, &format!("{path}/{id}/amount"))?;
        if amount <= 0.0 { continue; }
        if !amount.is_finite() || amount.fract() != 0.0 || amount >= i32::MAX as f32
            || field("rule")? != &Value::Uint32(0)
            || field("is_false_rule")? != &Value::Bool(false)
            || found.is_some()
        {
            return Err("无法预测: nonordinary burn stack row".into());
        }
        found = Some((id, amount as i32));
    }
    Ok(found)
}

pub(crate) fn any_burning(state: &BattleState) -> Result<bool, String> {
    // Steam 47a42d scans both current Party vectors, including this
    // actor, with no additional filter for life or targetability.
    for actor in state.actors.iter() {
        if burn_row(state, actor)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn clear_burn(
    state: &mut BattleState, game: &dd_data::combat::GameData, actor: &Actor,
) -> Result<bool, String> {
    remove_status(state, game, actor, |row| {
        Ok(row.at("stat_type")?.value()? == &Value::Uint32(88))
    })
}

fn dot(
    state: &mut BattleState,
    performer: &Actor,
    target: &Actor,
    amount: f32,
    duration: i32,
    stat: u32,
    damage_source: u32,
    clock: &str,
) -> Result<Attached, String> {
    if !amount.is_finite() || duration <= 0 || amount == 0.0
        || amount < 0.0 && (state.steam_qualification.is_none() || !matches!(stat, 4 | 5 | 36))
    {
        return Err("无法预测: invalid HP DOT amount or duration".into());
    }
    let guid_path = format!("{}/buff_group_next_guid", target.actor_path);
    let guid = match state.properties.value(&target.document, &guid_path)? {
        Value::Uint32(n) => *n,
        _ => return Err("无法预测: invalid native Buff GUID".into()),
    };
    let next_guid = guid.checked_add(1).ok_or("无法预测: Buff GUID overflow")?;
    let rows = [
        ("stat_type", Value::Uint32(stat)),
        ("stat_sub_type", Value::String(String::new())),
        ("amount", f32_value(amount)),
        ("duration", Value::Int32(duration)),
        ("duration_type", Value::String(clock.into())),
        ("source", Value::Uint32(1)),
        ("sourcedata_number", Value::Uint32(0)),
        ("rule", Value::Uint32(0)),
        ("is_false_rule", Value::Bool(false)),
        ("id", Value::String(String::new())),
        ("target", Value::Uint32(0)),
        ("remove_if_not_active", Value::Bool(false)),
        ("remove_on_battle_complete", Value::Bool(false)),
        ("ruledata_number", f32_value(0.0)),
        ("ruledata_string", Value::String(String::new())),
        ("fx", Value::String(String::new())),
        ("is_clear_debuff_valid", Value::Bool(true)),
        ("has_description", Value::Bool(true)),
        ("source_guid", Value::Uint32(performer.key.guid)),
        (
            "source_class_id",
            Value::Uint32(dd_data::dson013::hash(&performer.class)),
        ),
        ("damageSourceType", Value::Uint32(damage_source)),
        ("guarded_guid", Value::Uint32(0)),
    ];
    let path = format!("{}/buff_group", target.actor_path);
    let mut group = state.properties.subtree(&target.document, &path)?;
    if group.children()?.iter().any(|n| n.name == guid.to_string()) {
        return Err("无法预测: reused original Buff GUID".into());
    }
    group.children_mut()?.push(Node::object(
        &guid.to_string(),
        rows.into_iter()
            .map(|(name, value)| Node::primitive(name, value))
            .collect(),
    ));
    // Structural insertion is transactional across the duplicate Battle doc.
    // Set GUID first on a fork so failures never leave a half attachment.
    let mut properties = state.properties.clone();
    properties.set(&target.document, &guid_path, Value::Uint32(next_guid))?;
    properties.replace_subtree(&target.document, &path, group)?;
    state.properties = properties;
    if state.steam_qualification.is_some() {
        crate::conditional_buffs::refresh(state, target, None)?;
    }
    Ok(Attached {
        guid,
        amount,
        duration,
    })
}

pub(crate) fn retain_death_class_statuses(group: &mut Node) -> Result<(), String> {
    let rows = group.children_mut()?;
    let mut index = 0;
    while let Some(row) = rows.get(index) {
        let Value::Uint32(stat) = row.at("stat_type")?.value()? else {
            return Err("invalid Buff stat type during native death class reset".into());
        };
        if matches!(stat, 0 | 1 | 4 | 5 | 31 | 35 | 38 | 88) {
            index += 1;
        } else {
            rows.remove(index);
        }
    }
    Ok(())
}
