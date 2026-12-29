use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    action::EffectRoll,
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::{combat::{GameData, Skill}, darkest::Record};
use dd_rng_exact::trace::{Call, TracedStreams};
use serde_json::Value as Json;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

const QUEST_COMPLETE: &str = "on_quest_complete_additional_effects";
const WAS_KILLED: &str = "was_killed_additional_effects";
const TIMEKEEPER: &str = "crumbling_timekeeper";
/// Source and provider are part of the original Buff's identity. Two
/// items can grant the same Buff ID, and growth can repeat within a provider.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct EquippedBuff {
    pub(crate) source: u8,
    pub(crate) provider: u32,
    pub(crate) id: String,
}

pub(crate) type EquippedBuffs = std::sync::Arc<[EquippedBuff]>;

const ATTACK: &str = "attack_skill_additional_effects";
const MELEE_ATTACK: &str = "melee_attack_skill_additional_effects";
const RANGED_ATTACK: &str = "ranged_attack_skill_additional_effects";
const ATTACK_CRIT: &str = "attack_crit_additional_effects";
const FRIENDLY: &str = "friendly_skill_additional_effects";
const RIPOSTE: &str = "riposte_skill_additional_effects";
const RIPOSTE_KILL: &str = "riposte_kill_additional_effects";
const PHANTOM_WIT: &str = "duelist_phantom_wit";
const RIPOSTE_CRIT: &str = "riposte_crit_additional_effects";
const KILL: &str = "kill_performer_additional_effects";
const KILL_MONSTERS: &str = "kill_all_monsters_additional_effects";
const DEATH_HEROES: &str = "was_killed_all_heroes_additional_effects";
const FARM_COAT: &str = "com_coat_many_colours";
const MILLER_PIPE: &str = "com_millers_pipe";
pub(crate) const MILLER_KILL_HEAL: &str = "Miller Pipe Stress Heal";
const TURN: &str = "turn_end_additional_effects";
const WAS_HIT: &str = "was_hit_additional_effects";
const HIT_HEROES: &str = "was_hit_all_heroes_additional_effects";
const HIT_MONSTERS: &str = "was_hit_all_monsters_additional_effects";
const ON_DODGE: &str = "on_dodge_additional_effects";
const SCARF: &str = "rw_warm_scarf";
const EFFIGY: &str = "rw_charcoal_effigy";
const ROUND: &str = "round_end_additional_effects";
const ASH: &str = "pile_of_ash";
const VICTORY: &str = "battle_finished_successfully_additional_effects";

fn entry(game: &GameData, id: &str) -> Result<Json, String> {
    let library = dd_data::library::json_library_arc(
        &game.overlay, "trinkets/", ".entries.trinkets.json", "entries",
    )?;
    Ok(dd_data::library::unique_json(&library.0, id, "Steam trinket")?.clone())
}

pub(crate) fn set_definition(game: &GameData, id: &str) -> Result<Json, String> {
    let library = dd_data::library::json_library_arc(
        &game.overlay, "trinkets/", ".sets.trinkets.json", "sets",
    )?;
    let definition = dd_data::library::unique_json(&library.0, id, "Steam trinket set")?;
    if !definition.as_object().is_some_and(|row| {
        row.keys().all(|field| matches!(field.as_str(), "id" | "buffs"))
    }) {
        return Err(format!("无法预测: unknown trinket set definition fields ({id})"));
    }
    Ok(definition.clone())
}

fn records<'a>(game: &'a GameData, entry: &Json, event: &str) -> Result<Vec<&'a Record>, String> {
    let Some(list) = entry.get(event) else { return Ok(vec![]); };
    list.as_array().ok_or("invalid trinket event list")?.iter().map(|name| {
        game.effect_source(name.as_str().ok_or("invalid trinket effect identifier")?)
    }).collect()
}

fn shape(raw: &Record, effect_fields: &[&str], target: &str) -> Result<(), String> {
    let common = ["name", "target", "curio_result_type", "chance", "on_hit", "on_miss", "queue",
        "is_trigger_effect"];
    if dd_data::combat::text(raw, "target")? != target
        || dd_data::combat::text(raw, "curio_result_type")? != "positive"
        || !["on_hit", "on_miss", "queue", "is_trigger_effect"].iter()
            .all(|flag| crate::effects::flag(raw, flag) == Ok(true))
        || raw.params.iter().any(|field| !common.contains(&field.name.as_str())
            && !effect_fields.contains(&field.name.as_str()))
    {
        return Err("无法预测: 未支持的饰品战斗事件形状".into());
    }
    Ok(())
}

pub(crate) fn qualify(game: &GameData, item: &Json) -> Result<(), String> {
    for (key, value) in item.as_object().ok_or("原版饰品定义无效。")? {
        match key.as_str() {
            "id" | "buffs" | "hero_class_requirements" | "rarity" | "visual_rarity"
            | "price" | "shard" | "limit" | "origin_dungeon" => (),
            "set_id" if value.as_str().is_some_and(str::is_empty) => (),
            "set_id" => {
                set_definition(game, value.as_str().ok_or("invalid original trinket set")?)?;
            }
            "transform_on_quest_complete" | "transform_on_wearer_killed" => {
                entry(game, value.as_str().ok_or("invalid original trinket transformation")?)?;
            }
            "transform_on_quest_complete_chance" if value.as_f64().is_some_and(|chance|
                (0.0..=1.0).contains(&chance)) => (),
            "blocks_other_slot_trigger_expend" | "blocks_other_slot_quest_uses_expend"
            | "trigger_progressive_art" | "quest_progressive_art" if value.is_boolean() => (),
            "trigger_limit" | "quest_uses" if value.as_u64().is_some_and(|value| value <= i32::MAX as u64) => (),
            QUEST_COMPLETE => (),
            WAS_KILLED if item["id"] == TIMEKEEPER && item.get("trigger_limit").is_none()
                && value.as_array().is_some_and(|effects| effects.len() == 1) => (),
            "destroy_on_triggers_exhausted" if item["id"] == ASH && value == true => (),
            "transform_on_trigger_limit_exhausted"
                if matches!(item["id"].as_str(), Some(EFFIGY | SCARF)) && value == ASH => {
                entry(game, ASH)?;
            }
            WAS_HIT | HIT_HEROES | HIT_MONSTERS | ON_DODGE => (),
            ROUND if item["id"] == ASH => (),
            ATTACK | MELEE_ATTACK | RANGED_ATTACK | ATTACK_CRIT | RIPOSTE | RIPOSTE_CRIT => (),
            FRIENDLY | KILL if item.get("trigger_limit").is_none() => (),
            KILL_MONSTERS if item["id"] == MILLER_PIPE && item.get("trigger_limit").is_none() => (),
            DEATH_HEROES if matches!(item["id"].as_str(), Some(FARM_COAT | MILLER_PIPE))
                && item.get("trigger_limit").is_none() => (),
            RIPOSTE_KILL
                if item["id"] == PHANTOM_WIT && item.get("trigger_limit").is_none() => (),
            TURN | VICTORY if item.get("trigger_limit").is_some() => (),
            _ => return Err("无法预测: 尚未支持的饰品事件或套装".into()),
        }
    }
    // Category 19 is handled by Hero's remote-quest completion caller
    // 61255a -> 5d38f0, separately from battle-success category 16.
    records(game, item, QUEST_COMPLETE)?;
    for raw in records(game, item, WAS_KILLED)? {
        qualify_death_destruction(raw)?;
    }
    for event in [ATTACK, MELEE_ATTACK, RANGED_ATTACK, ATTACK_CRIT, RIPOSTE, RIPOSTE_CRIT] {
        for raw in records(game, item, event)? {
            if event == RIPOSTE_CRIT && item["id"] == PHANTOM_WIT && raw.param("heal_percent").is_some() {
                qualify_riposte_heal(raw, "Duelist Phantom Wit On Riposte Crit", "10%")?;
            } else if !matches!(event, RIPOSTE | RIPOSTE_CRIT) || qualify_riposte(raw).is_err() {
                qualify_attack(raw)?;
            }
            if is_trigger(raw)? && item.get("trigger_limit").is_none() {
                return Err("无法预测: limited attack effect without a native trinket counter".into());
            }
        }
    }
    for raw in records(game, item, FRIENDLY)? {
        if !skill_named_buff(raw, true)? && !crate::restoration011::equipment_attachment(raw)? {
            return Err("无法预测: unsupported friendly equipment effect".into());
        }
    }
    for raw in records(game, item, RIPOSTE_KILL)? {
        qualify_riposte_heal(raw, "Duelist Phantom Wit On Riposte Kill", "25%")?;
    }
    for event in [KILL, KILL_MONSTERS, DEATH_HEROES] {
        for raw in records(game, item, event)? {
            if !(event == KILL && kill_named_buff(raw)? || farm_equipment_effect(raw, event)?) {
                return Err(format!("无法预测: unsupported equipment event {event}"));
            }
        }
    }
    for event in [WAS_HIT, HIT_HEROES, HIT_MONSTERS, ON_DODGE] {
        for raw in records(game, item, event)? {
            if is_trigger(raw)? && item.get("trigger_limit").is_none() {
                return Err(format!("无法预测: {event} trigger without a physical counter"));
            }
            let scope = dd_data::combat::text(raw, "target")?;
            if !crate::effect_dispatch::actor_scope(scope) {
                return Err(format!("无法预测: {event} effect target {scope}"));
            }
            if raw.param("heal").is_some() && scope == "performer" {
                qualify_hit_heal(raw)?;
            }
            if raw.param("shuffletarget").is_some() && is_trigger(raw)? {
                qualify_dodge_shuffle(raw)?;
            }
        }
    }
    for raw in records(game, item, ROUND)? {
        qualify_round_burn(raw)?;
    }
    for raw in records(game, item, TURN)? {
        shape(raw, &["heal", "source_heal_type", "buff_duration_type", "can_crit_heal"], "performer")?;
        if dd_data::combat::text(raw, "source_heal_type")? != "hero_skill"
            || dd_data::combat::text(raw, "heal")?.parse::<i32>().ok().is_none_or(|n| n <= 0)
        {
            return Err("无法预测: 未支持的回合末饰品治疗".into());
        }
    }
    for raw in records(game, item, VICTORY)? {
        if raw.param("gain_trinket").is_some() {
            shape(raw, &["gain_trinket"], "this_trinket")?;
            entry(game, dd_data::combat::text(raw, "gain_trinket")?)?;
        } else {
            shape(raw, &["trigger_limit_minimum_increase", "trigger_limit_maximum_increase",
                "trigger_limit_minimum_decrease", "trigger_limit_maximum_decrease", "set_trigger_limit"],
                "this_trinket")?;
            counter_change(raw)?;
        }
    }
    Ok(())
}

fn qualify_death_destruction(raw: &Record) -> Result<(), String> {
    let fields = ["name", "target", "curio_result_type", "chance", "destroy_trinket",
        "on_hit", "on_miss", "queue", "can_apply_on_death"];
    if dd_data::combat::text(raw, "name")? != "Hero Killed Destroy this Trinket"
        || dd_data::combat::text(raw, "target")? != "this_trinket"
        || dd_data::combat::text(raw, "curio_result_type")? != "positive"
        || !["on_hit", "on_miss", "queue", "can_apply_on_death", "destroy_trinket"].iter()
            .all(|flag| crate::effects::flag(raw, flag) == Ok(true))
        || raw.params.iter().any(|param| !fields.contains(&param.name.as_str()))
    {
        return Err("无法预测: unsupported death-triggered equipment destruction".into());
    }
    Ok(())
}

pub(crate) fn quest_growth_catalog<'a>(
    game: &'a GameData, definition: &Json,
) -> Result<BTreeMap<u32, &'a str>, String> {
    let mut by_hash = BTreeMap::new();
    for raw in records(game, definition, QUEST_COMPLETE)? {
        if dd_data::combat::text(raw, "target")? != "this_trinket" {
            continue;
        }
        for id in raw.param("buff_ids").into_iter().flat_map(|param| &param.values) {
            let id = id.text.as_str();
            let hash = dd_data::dson013::hash(id);
            if !game.buffs.contains_key(id)
                || by_hash.insert(hash, id).is_some_and(|old| old != id)
            {
                return Err("无法预测: ambiguous original equipment growth Buff ID".into());
            }
        }
    }
    Ok(by_hash)
}

/// One growth attachment per hash in each physical Item's vector.
pub(crate) fn quest_growth_buff(by_hash: &BTreeMap<u32, &str>, hash: u32) -> Result<String, String> {
    by_hash.get(&hash).map(|id| (*id).to_owned())
        .ok_or_else(|| format!("无法预测: equipment growth Buff {hash:#x} has no original provider"))
}

pub(crate) fn import_quest_state(item: &mut Node, live: &Json) -> Result<(), String> {
    let remaining = live["remaining"].as_i64().and_then(|n| i32::try_from(n).ok())
        .filter(|count| *count >= -1).ok_or("实机饰品远征次数无效。")?;
    match (item.at("quest_uses_remaining"), item.at("used_during_quest")) {
        (Ok(_), Ok(_)) if remaining >= 0 => {
            item.at_mut("quest_uses_remaining")?.set(Value::Int32(remaining))?;
            let used = live["used"].as_bool().ok_or("实机饰品远征使用标记无效。")?;
            item.at_mut("used_during_quest")?.set(Value::Bool(used))?;
        }
        (Err(_), Err(_)) if remaining == -1 && live["used"] == false => (),
        _ => return Err("实机饰品远征次数类型与存档不一致。".into()),
    }
    let added = live["added_buffs"].as_array().ok_or("实机饰品成长效果列表无效。")?.iter()
        .map(|value| value.as_u64().and_then(|n| u32::try_from(n).ok())
            .ok_or("实机饰品成长效果编号无效。"))
        .collect::<Result<Vec<_>, _>>()?;
    item.at_mut("added_buffs")?.set(Value::Words(added))?;
    let gained = live["gained"].as_u64().and_then(|n| u32::try_from(n).ok())
        .ok_or("实机饰品获取次数无效。")?;
    item.at_mut("trinkets_gained_count")?.set(Value::Uint32(gained))?;
    Ok(())
}

fn qualify_attack(raw: &Record) -> Result<(), String> {
    let common = ["name", "target", "curio_result_type", "chance", "on_hit", "on_miss",
        "queue", "apply_once", "has_description", "apply_with_result", "is_trigger_effect",
        "individual_target_actor_rolls"];
    let target = dd_data::combat::text(raw, "target")?;
    if target == "target_enemy_rank" {
        crate::force_effect::enemy_rank_mask(raw)?;
        if !crate::effects::flag(raw, "on_hit")? || crate::effects::flag(raw, "on_miss")? {
            return Err("无法预测: unsupported rank-targeted attack equipment timing".into());
        }
        return Ok(());
    }
    let blight = target == "target" && raw.param("dotPoison").is_some();
    let bleed = target == "target" && raw.param("dotBleed").is_some();
    let payload: &[&str] = match target {
        "performer" | "target" | "target_group" | "performer_group" | "performer_group_other"
            if raw.param("buff_ids").is_some() => &["buff_ids", "duration", "buff_duration_type"],
        "performer" | "target" | "target_group" | "performer_group" | "performer_group_other"
            if raw.param("health_damage_blocks").is_some() => &["health_damage_blocks", "duration"],
        "target" if raw.param("tag").is_some() => &["tag", "duration"],
        "performer" if raw.param("stress").is_some() => &["stress", "crit_doesnt_apply_to_roll"],
        "performer" if raw.param("riposte").is_some() => &["riposte", "duration",
            "riposte_on_hit_chance_add", "riposte_on_miss_chance_add"],
        "performer" if raw.param("dotBurn").is_some() => &["dotBurn", "dot_irresistible", "is_trigger_effect"],
        "target" if blight => &["dotPoison", "duration", "can_apply_on_death"],
        "target" if bleed => &["dotBleed", "duration", "can_apply_on_death"],
        "target" if raw.param("health_damage").is_some() || raw.param("health_damage_percent").is_some() =>
            &["health_damage", "health_damage_percent", "crit_doesnt_apply_to_roll"],
        "target" if raw.param("dotBurn").is_some() => &["dotBurn", "dot_irresistible",
            "is_trigger_effect", "can_apply_on_death", "can_apply_on_corpse"],
        _ => return Err("无法预测: 尚未支持的攻击饰品效果".into()),
    };
    for key in ["on_hit", "on_miss", "queue", "apply_once", "apply_with_result", "individual_target_actor_rolls"] {
        if raw.param(key).is_some() { crate::effects::flag(raw, key)?; }
    }
    if raw.params.iter().any(|param| {
            !common.contains(&param.name.as_str()) && !payload.contains(&param.name.as_str())
        })
    {
        return Err("无法预测: 尚未支持的攻击饰品效果时序或目标".into());
    }
    Ok(())
}

fn qualify_riposte(raw: &Record) -> Result<(), String> {
    let allowed = ["name", "target", "curio_result_type", "chance", "duration",
        "on_hit", "on_miss", "queue", "apply_once", "dotBleed", "buff_ids"];
    if dd_data::combat::text(raw, "target")? != "target"
        || dd_data::combat::text(raw, "curio_result_type")? != "negative"
        || !["on_hit", "queue", "apply_once"].iter()
            .all(|flag| crate::effects::flag(raw, flag) == Ok(true))
        || crate::effects::flag(raw, "on_miss")?
        || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        || dd_data::combat::text(raw, "duration")?.parse::<i32>().ok().is_none_or(|duration| duration <= 0)
    {
        return Err("无法预测: unsupported Riposte equipment effect".into());
    }
    let bleed = raw.param("dotBleed").is_some_and(|param| {
        param.values.len() == 1 && param.values[0].text.parse::<i32>().is_ok_and(|amount| amount > 0)
    });
    if (bleed && raw.param("buff_ids").is_none())
        || (raw.param("dotBleed").is_none() && riposte_crit_received(raw))
    {
        return Ok(());
    }
    Err("无法预测: unsupported Riposte equipment payload".into())
}

fn qualify_riposte_heal(raw: &Record, name: &str, percent: &str) -> Result<(), String> {
    let fields = ["name", "target", "curio_result_type", "chance", "heal_percent",
        "on_hit", "on_miss", "queue", "apply_once"];
    if dd_data::combat::text(raw, "name")? != name
        || dd_data::combat::text(raw, "target")? != "performer"
        || dd_data::combat::text(raw, "curio_result_type")? != "positive"
        || dd_data::combat::text(raw, "heal_percent")? != percent
        || !["on_hit", "queue", "apply_once"].iter()
            .all(|flag| crate::effects::flag(raw, flag) == Ok(true))
        || crate::effects::flag(raw, "on_miss")?
        || raw.params.iter().any(|param| !fields.contains(&param.name.as_str()))
    {
        return Err("无法预测: unsupported Riposte healing equipment effect".into());
    }
    Ok(())
}

pub(crate) fn riposte_crit_received(raw: &Record) -> bool {
    raw.param("buff_ids").is_some_and(|ids| {
        ids.values.iter().map(|id| id.text.as_str()).eq(["TRINKET_DUELIST_RAZOR_HILT_CRITS_RECEIVED_D1"])
    })
}

pub(crate) fn skill_named_buff(raw: &Record, friendly: bool) -> Result<bool, String> {
    let id = if friendly {
        "TRINKET_DUELIST_ACADEMIE_RING_FRIENDLY_ACC_B10"
    } else {
        "TRINKET_DUELIST_ACADEMIE_RING_MISS_DODGE_D10"
    };
    if !raw.param("buff_ids").is_some_and(|ids| ids.values.iter().map(|id| id.text.as_str()).eq([id])) {
        return Ok(false);
    }
    let fields = ["name", "target", "curio_result_type", "chance", "buff_ids",
        "duration", "on_hit", "on_miss", "queue", "apply_once"];
    Ok(dd_data::combat::text(raw, "target")? == "performer"
        && dd_data::combat::text(raw, "duration")?.parse::<i32>().is_ok_and(|duration| duration > 0)
        && (if friendly { dd_data::combat::text(raw, "curio_result_type")? == "positive" }
            else { raw.param("curio_result_type").is_none() })
        && crate::effects::flag(raw, "on_hit")? == friendly
        && ["on_miss", "queue", "apply_once"].iter()
            .all(|flag| crate::effects::flag(raw, flag) == Ok(true))
        && raw.params.iter().all(|param| fields.contains(&param.name.as_str())))
}

fn farm_equipment_effect(raw: &Record, event: &str) -> Result<bool, String> {
    let (payload, positive, miss, queue, once, death, ids): (&[&str], bool, bool, bool, bool, bool, &[&str]) =
        match (event, dd_data::combat::text(raw, "name")?) {
            (KILL, "Coat Kill Effects") => (&["buff_ids"], true, true, true, false, false,
                &["TRINKET_coat_stress_dmg_recd_b2", "TRINKET_coat_acc_buff_b2"]),
            (KILL, MILLER_KILL_HEAL) => (&["healstress"], true, true, true, false, false, &[]),
            (KILL_MONSTERS, "Miller Pipe Kill Blight") =>
                (&["dotPoison", "duration"], false, false, false, false, true, &[]),
            (DEATH_HEROES, "Miller Death Party Effects") => (&["buff_ids"], true, true, true, true, false,
                &["TRINKET_miller_pipe_deathbuff_prot_b10", "TRINKET_miller_pipe_deathbuff_spd_b2"]),
            (DEATH_HEROES, "Miller Death Party Stress") =>
                (&["stress"], false, false, true, true, false, &[]),
            (DEATH_HEROES, "Coat Death Stun") => (&["stun"], false, true, true, true, false, &[]),
            (DEATH_HEROES, "Coat Death Stress") => (&["stress"], false, true, true, true, false, &[]),
            _ => return Ok(false),
        };
    let common = ["name", "target", "curio_result_type", "chance", "on_hit", "on_miss",
        "queue", "apply_once", "can_apply_on_death"];
    Ok(dd_data::combat::text(raw, "target")? == "target"
        && dd_data::combat::text(raw, "curio_result_type")? == if positive { "positive" } else { "negative" }
        && [("on_hit", true), ("on_miss", miss), ("queue", queue),
            ("can_apply_on_death", death)].iter().all(|&(flag, expected)|
                crate::effects::flag(raw, flag) == Ok(expected))
        && (if raw.param("apply_once").is_some() {
            crate::effects::flag(raw, "apply_once")? == once
        } else {
            !once
        })
        && raw.params.iter().all(|field| common.contains(&field.name.as_str())
            || payload.contains(&field.name.as_str()))
        && payload.iter().all(|&key| raw.param(key).is_some())
        && (ids.is_empty() || raw.param("buff_ids").is_some_and(|ids_row|
            ids_row.values.iter().map(|id| id.text.as_str()).eq(ids.iter().copied()))))
}

pub(crate) fn farm_death_effect(raw: &Record) -> Result<bool, String> {
    farm_equipment_effect(raw, DEATH_HEROES)
}

pub(crate) fn farm_equipment_named_buff(raw: &Record) -> Result<bool, String> {
    if raw.param("buff_ids").is_none() {
        return Ok(false);
    }
    Ok(farm_equipment_effect(raw, KILL)? || farm_equipment_effect(raw, DEATH_HEROES)?)
}

pub(crate) fn kill_named_buff(raw: &Record) -> Result<bool, String> {
    let fields = ["name", "target", "curio_result_type", "chance", "buff_ids",
        "duration", "buff_duration_type", "buff_is_clear_debuff_valid", "on_hit",
        "on_miss", "queue", "apply_once", "has_description"];
    // The kill listener supplies its own recipient and roll. The
    // presentation label and the attack hit/miss flags do not select it.
    Ok(matches!(dd_data::combat::text(raw, "target")?, "performer" | "performer_group_other")
        && raw.param("buff_ids").is_some_and(|row| !row.values.is_empty()
            && row.values.iter().all(|id| !id.text.is_empty()))
        && raw.params.iter().all(|param| fields.contains(&param.name.as_str())))
}

/// The death listener draws equipment effects by physical slot, then
/// event category, then target order. Direct effects share this Rules FIFO.
pub(crate) fn queue_kill(
    state: &mut BattleState, game: &GameData, guid: u32, victim: &Actor, queued: &mut Vec<Pending>,
) -> Result<(), String> {
    if state.steam_qualification.is_none() || victim.definition.mechanics.boss.restrictions.no_trinket_target {
        return Ok(());
    }
    let Some(hero) = state.actors.iter().chain(&state.detached_actors)
        .find(|actor| actor.key.guid == guid && actor.hero.is_some()).cloned()
    else { return Ok(()); };
    let items = equipped(state, game, &hero)?;
    if !items.iter().any(|item| [KILL, KILL_MONSTERS, RIPOSTE_KILL].iter()
        .any(|event| item.definition.get(event).is_some()))
    {
        return Ok(());
    }
    if hero.hero_skill_rank_override.ok_or("original kill equipment eligibility absent")? != 0 {
        return Ok(()); // 613e38 checks the original Hero +1306 predicate.
    }
    let riposte = state.properties.value(&victim.document, &format!("{}/damage_type", victim.actor_path))?
        == &Value::Uint32(17);
    let mut targets = Vec::new();
    if items.iter().any(|item| item.definition.get(KILL_MONSTERS).is_some()) {
        for actor in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters) {
            if actor.key == victim.key {
                continue;
            }
            let dead = if actor.hero.is_some() {
                crate::lifecycle::hero_is_dead(state, actor)?
            } else {
                state.hp(actor.key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, actor)
            };
            if !dead {
                targets.push(actor.key);
            }
        }
    }
    for item in &items {
        queue_death_equipment(state, game, item, KILL, hero.key, hero.key, queued)?;
        for &target in &targets {
            queue_death_equipment(state, game, item, KILL_MONSTERS, hero.key, target, queued)?;
        }
        if riposte {
            queue_death_equipment(state, game, item, RIPOSTE_KILL, hero.key, hero.key, queued)?;
        }
    }
    Ok(())
}

fn queue_death_equipment(
    state: &mut BattleState, game: &GameData, item: &Equipped, event: &str,
    performer: ActorKey, target: ActorKey, queued: &mut Vec<Pending>,
) -> Result<(), String> {
    for raw in records(game, &item.definition, event)? {
        let roll = state.rng.draw("Rules", format_args!("{event} chance (60b336)"), Call::Uniform)?
            .parse::<f32>()?;
        queued.push(Pending {
            resolved_chance: None, individual_roll: false,
            name: dd_data::combat::text(raw, "name")?.into(),
            performer, target, roll, critical: false, critical_multiplier: None,
        });
    }
    Ok(())
}

pub(crate) fn settle_death_effects(
    state: &mut BattleState, game: &GameData, effects: Vec<Pending>,
) -> Result<(), String> {
    enum Queued {
        Effect(Pending),
        CriticalRelief(ActorKey, f32),
    }
    let mut queue = effects.into_iter().map(Queued::Effect).collect::<VecDeque<_>>();
    let mut after_nested_drain = Vec::new();
    while let Some(event) = queue.pop_front() {
        let pending = match event {
            Queued::Effect(pending) => pending,
            Queued::CriticalRelief(target, roll) => {
                if let Some(actor) = state.actors.iter().find(|actor| actor.key == target)
                    && !crate::lifecycle::hero_is_dead(state, actor)?
                {
                    crate::effects::self_stress_heal_without_skill(state, game, target, "crit_heal_stress_heal", roll)?;
                }
                continue;
            }
        };
        // 60bd90 resolves both GUIDs in the same roster-first vectors.
        let Some(source) = state.actors.iter().find(|actor| actor.key.guid == pending.performer.guid).cloned()
        else { continue; };
        let Some(primary) = state.actors.iter().find(|actor| actor.key.guid == pending.target.guid).cloned()
        else { continue; };
        let raw = game.effect_source(&pending.name)?;
        let class_heal = pending.name == "Flag Last Gift";
        let class_stun = pending.name == "Flag Last Insult";
        if class_heal || class_stun {
            qualify_class_death_effect(raw, class_heal)?;
        }
        let recipients = match dd_data::combat::text(raw, "target")? {
            "performer" => vec![source.clone()],
            "target" => vec![primary],
            "performer_group_other" => state.actors.iter().filter(|actor|
                actor.key.side == source.key.side && actor.key != source.key).cloned().collect(),
            _ => return Err("无法预测: unknown target expansion for death effect".into()),
        };
        for target in &recipients {
            if !crate::effects::target_eligible(state, game, target, raw)? {
                continue;
            }
            let expanded = Pending { performer: source.key, target: target.key, ..pending.clone() };
            if class_heal || raw.param("heal_percent").is_some() {
                if target.hero.is_none() {
                    return Err("无法预测: death-reaction heal on a non-Hero target".into());
                }
                let heal_source = if class_heal { "hero_skill" } else { "effect" };
                if let Some(heal) = begin_contextless_self_heal(state, game, target, raw, &expanded, heal_source)? {
                    if let Some(roll) = heal.critical_stress_roll {
                        queue.push_back(Queued::CriticalRelief(target.key, roll));
                        // 483e2a: source effect drains the same queue before
                        // resuming the current heal's HP transition tail.
                        // Hero skill only appends its relief to the queue.
                        if crate::combat_config::Config::registered()?.heal(heal_source)?.flag_0x60 != 0 {
                            after_nested_drain.push((target.clone(), heal));
                            continue;
                        }
                    }
                    finish_contextless_heal(state, game, target, &heal)?;
                }
            } else if raw.param("healstress").is_some() {
                crate::effects::stress_heal_without_skill(state, game, source.key, target.key,
                    &pending.name, pending.roll)?;
            } else {
                crate::effects::trait_acceptance(state, game, raw, target, "Battle")?;
                if raw.param("dotPoison").is_some() {
                    crate::status_effect::apply_poison(state, game, None, &expanded, &source, target, raw)?;
                } else if class_stun || raw.param("stun").is_some() && farm_death_effect(raw)? {
                    crate::status_effect::apply_stun(state, game, None, &expanded, &source, target, raw)?;
                } else if raw.param("stress").is_some() && farm_death_effect(raw)? {
                    crate::stress_effect::apply_with_skill(state, game, None, &expanded, &source, target)?;
                } else {
                    crate::named_buffs::apply_kill_equipment(state, game, &expanded, &source, target)?;
                }
            }
        }
    }
    for (target, heal) in after_nested_drain.into_iter().rev() {
        finish_contextless_heal(state, game, &target, &heal)?;
    }
    Ok(())
}

fn qualify_class_death_effect(raw: &Record, healing: bool) -> Result<(), String> {
    let text = |key| dd_data::combat::text(raw, key);
    let fields = ["name", "target", "curio_result_type", "chance", "on_hit", "on_miss", "queue"];
    let shape = if healing {
        text("curio_result_type")? == "positive" && text("source_heal_type")? == "hero_skill"
            && text("heal")?.parse::<i32>().is_ok_and(|amount| amount > 0)
    } else {
        text("curio_result_type")? == "negative" && text("stun")? == "1"
    };
    if !shape || text("target")? != "target" || !crate::effects::flag(raw, "queue")?
        || !crate::effects::flag(raw, "on_hit")? || crate::effects::flag(raw, "on_miss")?
        || raw.params.iter().any(|field| !fields.contains(&field.name.as_str())
            && !(healing && matches!(field.name.as_str(), "heal" | "source_heal_type"))
            && !(!healing && field.name == "stun"))
    {
        return Err("无法预测: unverified class death effect payload".into());
    }
    Ok(())
}

pub(crate) fn is_trigger(raw: &Record) -> Result<bool, String> {
    raw.param("is_trigger_effect")
        .map(|_| crate::effects::flag(raw, "is_trigger_effect"))
        .transpose()
        .map(|flag| flag.unwrap_or(false))
}

#[derive(Debug, PartialEq)]
enum CounterChange {
    Set(i32),
    Delta { low: i32, high: i32, decrease: bool },
    Unchanged,
}

// Choose exactly one operation. Even a fixed nonzero
// interval goes through Rules. Only the stored result is floored at zero.
fn counter_change(raw: &Record) -> Result<CounterChange, String> {
    let read = |field: &str, default| {
        if raw.param(field).is_none() { return Ok(default); }
        dd_data::combat::text(raw, field)?.parse::<i32>().map_err(|e| e.to_string())
    };
    let set = read("set_trigger_limit", -1)?;
    if set != -1 { return Ok(CounterChange::Set(set.max(0))); }
    for (min, max, decrease) in [
        ("trigger_limit_minimum_decrease", "trigger_limit_maximum_decrease", true),
        ("trigger_limit_minimum_increase", "trigger_limit_maximum_increase", false),
    ] {
        let (low, high) = (read(min, 0)?, read(max, 0)?);
        if low <= 0 && high <= 0 { continue; }
        if low < 0 || low > high || high - low == i32::MAX {
            return Err("unsupported trinket counter interval".into());
        }
        return Ok(CounterChange::Delta { low, high, decrease });
    }
    Ok(CounterChange::Unchanged)
}

#[test]
fn counter_set_precedes_decrease_and_increase() {
    let read = |fields: &str| {
        let d = dd_data::darkest::parse_str(&format!("effect: .name a {fields}"));
        counter_change(&d.records[0]).unwrap()
    };
    assert_eq!(read(".set_trigger_limit 0 .trigger_limit_maximum_decrease 3"), CounterChange::Set(0));
    assert_eq!(read(".set_trigger_limit -1 .trigger_limit_maximum_decrease 3 .trigger_limit_maximum_increase 5"),
               CounterChange::Delta {low: 0, high: 3, decrease: true});
    assert_eq!(read(".trigger_limit_maximum_decrease 0"), CounterChange::Unchanged);
}

struct Equipped {
    slot: usize,
    path: String,
    count: Option<i32>,
    definition: Json,
}

impl Equipped {
    fn count(&self, state: &BattleState, hero: &Actor) -> Result<i32, String> {
        match state.properties.value(&hero.document, &format!("{}/triggers_remaining", self.path))? {
            Value::Int32(n) if *n >= 0 => Ok(*n),
            _ => Err("invalid original trinket trigger counter".into()),
        }
    }

    fn set_count(&self, state: &mut BattleState, hero: &Actor, count: i32) -> Result<(), String> {
        state.properties.set(&hero.document,
            &format!("{}/triggers_remaining", self.path), Value::Int32(count))
    }

    fn has_effect(&self, event: &str, name: &str) -> bool {
        self.definition[event].as_array().is_some_and(|effects|
            effects.iter().any(|effect| effect.as_str() == Some(name)))
    }
}

fn equipped(state: &BattleState, game: &GameData, hero: &Actor) -> Result<Vec<Equipped>, String> {
    let root = format!("{}/trinkets/items", hero.path);
    state.properties.children(&hero.document, &root)?.into_iter().enumerate().map(|(slot, index)| {
        let path = format!("{root}/{index}");
        let Value::String(id) = state.properties.value(&hero.document, &format!("{path}/id"))? else {
            return Err("invalid original trinket ID".into());
        };
        let count = match state.properties.value(&hero.document, &format!("{path}/triggers_remaining")) {
            Ok(Value::Int32(n)) if *n >= 0 => Some(*n),
            Ok(_) => return Err("invalid original trinket trigger counter".into()),
            Err(_) => None,
        };
        let definition = entry(game, id)?;
        if count.is_some() != definition.get("trigger_limit").is_some() {
            return Err(format!("无法预测: native trinket counter presence differs ({id})"));
        }
        Ok(Equipped { slot, path, count, definition })
    }).collect()
}

/// 5dd530 initializes a new trinket from the authored counters, for both
/// a replacement (5d3590) and a gain effect (4cb38f).
fn fresh_trinket(
    slot: &str, definition: &Json, transform: Option<(&str, &str)>,
) -> Result<Node, String> {
    let id = definition["id"].as_str().ok_or("trinket replacement ID absent")?;
    let mut rows = vec![
        Node::primitive("id", Value::String(id.into())),
        Node::primitive("type", Value::String("trinket".into())),
        Node::primitive("amount", Value::Int32(1)),
    ];
    for (field, property) in [
        ("trigger_limit", "triggers_remaining"), ("quest_uses", "quest_uses_remaining"),
    ] {
        if let Some(value) = definition.get(field) {
            let count = value.as_i64().and_then(|n| i32::try_from(n).ok()).filter(|n| *n >= 0)
                .ok_or("invalid trinket replacement counter")?;
            rows.push(Node::primitive(property, Value::Int32(count)));
            if field == "quest_uses" {
                rows.push(Node::primitive("used_during_quest", Value::Bool(false)));
            }
        }
    }
    let (hero_name, previous) = transform.unwrap_or_default();
    rows.extend([
        Node::primitive("added_buffs", Value::Words(Vec::new())),
        Node::primitive("hero_name", Value::String(hero_name.into())),
        Node::primitive("previous_trinket_id", Value::String(previous.into())),
        Node::primitive("did_transform", Value::Bool(transform.is_some())),
        Node::primitive("trinkets_gained_count", Value::Uint32(0)),
    ]);
    Ok(Node::object(slot, rows))
}

pub(crate) fn on_wearer_killed(
    state: &mut BattleState, game: &GameData, key: ActorKey, queued: &mut Vec<Pending>,
) -> Result<(), String> {
    let hero = state.actors.iter().find(|actor| actor.key == key)
        .ok_or("fallen Hero equipment absent")?.clone();
    let mut items = equipped(state, game, &hero)?;
    if !items.iter().any(|item| item.definition.get(WAS_KILLED).is_some()
        || item.definition.get(DEATH_HEROES).is_some()
        || item.definition.get("transform_on_wearer_killed").is_some())
    {
        return Ok(());
    }
    let resolver = Resolver::new(game)?;
    let mut index = 0;
    // 614401..614480 applies category 20 synchronously by slot. The
    // positive-slot count is read again at 614621 after each callback.
    while index < items.len() {
        let party_effects = items[index].definition.get(DEATH_HEROES).is_some();
        for raw in records(game, &items[index].definition, WAS_KILLED)? {
            qualify_death_destruction(raw)?;
            let name = dd_data::combat::text(raw, "name")?;
            let roll = state.rng.draw("Rules", "wearer death equipment chance (61443a)", Call::Uniform)?
                .parse::<f32>()?;
            let chance = crate::native_number::darkest(dd_data::combat::text(raw, "chance")?)?
                + resolver.stat_without_skill(state, &hero, None, "effect_chance", name)?;
            if chance > roll {
                // 4cbb70 visits physical slots and 5e15d0 clears the first
                // matching positive quantity without shifting later slots.
                // Each remaining copy gets the singleton 4caa80 range draw.
                let id = items[index].definition["id"].as_str().ok_or("native death equipment ID missing")?;
                let mut destroyed = Vec::new();
                for _ in items.iter().filter(|item| item.definition["id"] == id) {
                    state.rng.draw("Rules", "wearer death equipment destroy range (4caa80)", Call::IntN(1))?;
                    destroyed.push(id.to_owned());
                }
                destroy_equipment(state, game, &hero, &mut items, &destroyed)?;
            } else {
                // Even a failed Item effect reaches the 4cbcf6 refresh.
                refresh_worn(state, game, &hero, &items)?;
            }
        }
        if party_effects {
            let item = &items[index];
            let id = item.definition["id"].as_str().ok_or("native death equipment ID missing")?;
            let recipients = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes
                && actor.key != key).cloned().collect::<Vec<_>>();
            for recipient in recipients {
                if !crate::lifecycle::hero_is_dead(state, &recipient)?
                    && equipped(state, game, &recipient)?.iter().any(|worn| worn.definition["id"] == id)
                {
                    // 614564 passes the living recipient as both Actors.
                    // 60b140 looks for the same item in that Hero's slots.
                    queue_death_equipment(state, game, item, DEATH_HEROES,
                        recipient.key, recipient.key, queued)?;
                }
            }
        }
        index += 1;
    }
    let path = format!("{}/trinkets/items", hero.path);
    let mut equipment = state.properties.subtree(&hero.document, &path)?;
    let rows = equipment.children_mut()?;
    let Value::String(name) = state.properties.value(&hero.document, &format!("{}/name", hero.actor_path))?
        else { return Err("invalid fallen Hero name".into()); };
    for (index, (row, item)) in rows.iter_mut().zip(items).enumerate() {
        row.name = index.to_string();
        if let Some(id) = item.definition.get("transform_on_wearer_killed") {
            let id = id.as_str().ok_or("invalid original death transformation")?;
            let previous = item.definition["id"].as_str().ok_or("source trinket ID absent")?;
            // 6147ef replaces the item before 60bcc0 transfers the gear.
            // 6148ec..614a12 annotate the new item with its death origin.
            *row = fresh_trinket(&row.name, &entry(game, id)?, Some((name, previous)))?;
        }
    }
    state.properties.replace_subtree(&hero.document, &path, equipment)
}

fn set_origin(item: &mut Node, origin: Option<(&str, &str)>) -> Result<(), String> {
    let (wearer, previous) = origin.unwrap_or_default();
    item.at_mut("hero_name")?.set(Value::String(wearer.into()))?;
    item.at_mut("previous_trinket_id")?.set(Value::String(previous.into()))?;
    item.at_mut("did_transform")?.set(Value::Bool(origin.is_some()))
}

pub(crate) fn reconcile_equipment(
    game: &GameData, equipment: &mut Node, live: &[Json], transformations: Option<&[Json]>,
) -> Result<(), String> {
    let saved = equipment.children()?;
    let saved_ids = saved.iter().map(|item| match item.at("id")?.value()? {
        Value::String(id) => Ok(id.as_str()),
        _ => Err("invalid previously saved equipment identity".to_string()),
    }).collect::<Result<Vec<_>, _>>()?;
    let live_ids = live.iter().map(|value| value.as_str().ok_or("invalid live equipped item ID"))
        .collect::<Result<Vec<_>, _>>()?;
    let origins = transformations.map(|rows| rows.iter().map(|row| {
        if row.is_null() {
            return Ok(None);
        }
        let name = row["hero_name"].as_str().ok_or("transformed equipment lacks recorded wearer")?;
        let previous = row["previous"].as_str().filter(|id| !id.is_empty())
            .ok_or("transformed equipment lacks recorded original item")?;
        Ok::<_, String>(Some((name, previous)))
    }).collect::<Result<Vec<_>, _>>()).transpose()?;
    if let Some(origins) = &origins && origins.len() != live_ids.len() {
        return Err("原版饰品变形记录与装备栏不一致。".into());
    }

    if saved_ids == live_ids {
        if let Some(origins) = origins {
            for (row, origin) in equipment.children_mut()?.iter_mut().zip(origins) {
                set_origin(row, origin)?;
            }
        }
        return Ok(());
    }
    let Some(origins) = origins else { return Ok(()); };
    let mut to_ash = Vec::with_capacity(saved.len());
    let mut may_disappear = Vec::with_capacity(saved.len());
    for (row, &id) in saved.iter().zip(&saved_ids) {
        let eligible = matches!(row.at("triggers_remaining").and_then(Node::value),
            Ok(Value::Int32(n)) if *n >= 0);
        let becomes_ash = eligible && entry(game, id)?["transform_on_trigger_limit_exhausted"] == ASH;
        to_ash.push(becomes_ash);
        may_disappear.push(eligible && (id == ASH || becomes_ash));
    }
    if !may_disappear.iter().any(|&may_disappear| may_disappear) {
        return Ok(());
    }
    let ash = entry(game, ASH)?;
    let destroys_ash = ash["destroy_on_triggers_exhausted"] == true;
    let matches = |old: usize, new: usize| {
        let previous = saved_ids[old];
        if previous == live_ids[new] {
            return true;
        }
        to_ash[old] && live_ids[new] == ASH && match origins[new] {
            Some((_, origin)) => origin == previous,
            // 5d3590 replaces the first same-ID slot. 4cc0c1 writes
            // provenance to the later slot that triggered the transform.
            None => saved_ids[old + 1..].contains(&previous),
        }
    };

    // Align the ordered positive slots. An earlier Ash can have been
    // destroyed while a later item transformed, or vice versa.
    let mut aligns = vec![vec![false; live_ids.len() + 1]; saved.len() + 1];
    aligns[saved.len()][live_ids.len()] = true;
    for old in (0..saved.len()).rev() {
        for new in (0..=live_ids.len()).rev() {
            aligns[old][new] = destroys_ash && may_disappear[old] && aligns[old + 1][new]
                || new < live_ids.len() && matches(old, new) && aligns[old + 1][new + 1];
        }
    }
    if !aligns[0][0] {
        return Ok(());
    }
    let mut reconstructed = Vec::new();
    for (old, row) in saved.iter().enumerate() {
        let new = reconstructed.len();
        if new == live_ids.len() || !matches(old, new) || !aligns[old + 1][new + 1] {
            continue;
        }
        let index = new.to_string();
        let mut item = if saved_ids[old] == live_ids[new] {
            row.clone()
        } else {
            fresh_trinket(&index, &ash, None)?
        };
        item.name = index;
        set_origin(&mut item, origins[new])?;
        reconstructed.push(item);
    }
    *equipment.children_mut()? = reconstructed;
    Ok(())
}

pub(crate) fn tracks_round_targets(id: &str) -> bool {
    matches!(id, ASH | EFFIGY | SCARF)
}

pub(crate) fn track_round_targets(state: &mut BattleState, key: ActorKey, targets: &[ActorKey]) {
    if let Some(original) = state.input_context.round_trinket_targets.get_mut(&key.guid) {
        original.clear();
        original.extend(targets.iter().copied().map(Some));
    }
}

pub(crate) fn passive_equipment(state: &BattleState, guid: u32) -> Option<&EquippedBuffs> {
    state.input_context.passive_trinket_changes.get(&guid)
        .or_else(|| state.steam_qualification.as_ref().and_then(|bound| bound.passive_trinkets(guid)))
}

/// 481a40 refreshes source 6 and 7 from the physical equipment vector.
fn refresh_worn(
    state: &mut BattleState, game: &GameData, hero: &Actor, items: &[Equipped],
) -> Result<(), String> {
    let mut worn = BTreeMap::new();
    let mut sets = BTreeMap::new();
    for item in items {
        let id = item.definition["id"].as_str().ok_or("invalid original equipped item identifier")?;
        let provider = dd_data::dson013::hash(id);
        if worn.insert(provider, &item.definition).is_none()
            && let Some(set) = item.definition["set_id"].as_str().filter(|id| !id.is_empty())
        {
            *sets.entry(set).or_insert(0) += 1;
        }
    }
    let health = state.hp(hero.key)?;
    let resolver = Resolver::new(game)?;
    let mut buffs = passive_equipment(state, hero.key.guid)
        .ok_or("无法预测: original equipment refresh lacks passive provenance")?.to_vec();
    let count = buffs.len();
    // 486690 preserves an existing source-6 row while its provider is
    // still worn. 4867a0 clears source 7 even if the set is still active.
    buffs.retain(|buff| buff.source != 6 || worn.contains_key(&buff.provider));
    if buffs.len() != count {
        apply_worn_refresh(state, game, hero, &resolver, &buffs, false)?;
    }
    let count = buffs.len();
    buffs.retain(|buff| buff.source != 7);
    if buffs.len() != count {
        apply_worn_refresh(state, game, hero, &resolver, &buffs, false)?;
    }

    // The definitions for new providers and sets are walked by their
    // unsigned native hashes. Existing source-6 order stays intact.
    let existing = buffs.iter().filter(|buff| buff.source == 6)
        .map(|buff| buff.provider).collect::<BTreeSet<_>>();
    for (provider, definition) in worn.into_iter().filter(|(provider, _)| !existing.contains(provider)) {
        append_worn_definition(state, game, hero, &resolver, &mut buffs, 6, provider, definition)?;
    }
    let active_sets = sets.into_iter().filter(|&(_, pieces)| pieces >= 2)
        .map(|(id, _)| (dd_data::dson013::hash(id), id)).collect::<BTreeMap<_, _>>();
    for (provider, id) in active_sets {
        let definition = set_definition(game, id)?;
        append_worn_definition(state, game, hero, &resolver, &mut buffs, 7, provider, &definition)?;
    }
    // 48224e attaches every hash from each worn Item again, including
    // copies of growth already present from a previous refresh.
    for item in items {
        let Value::Words(growth) = state.properties.value(&hero.document, &format!("{}/added_buffs", item.path))?
            else { return Err("invalid original item growth list".into()); };
        if growth.is_empty() {
            continue;
        }
        let provider = dd_data::dson013::hash(item.definition["id"].as_str().ok_or("invalid growth provider")?);
        let catalog = quest_growth_catalog(game, &item.definition)?;
        let ids = growth.iter().map(|&hash| quest_growth_buff(&catalog, hash)).collect::<Result<Vec<_>, _>>()?;
        for id in ids {
            buffs.push(EquippedBuff { source: 6, provider, id });
            apply_worn_refresh(state, game, hero, &resolver, &buffs, true)?;
        }
    }
    // Max HP is clamped on each cache rebuild. 4822ee then restores the
    // previous positive HP up to the final maximum when it had been cut.
    if health > 0.0 && state.hp(hero.key)? < health {
        let restored = health.min(resolver.hp_reaction_maximum(state, hero)?);
        state.properties.set(&hero.document, &format!("{}/current_hp", hero.actor_path),
            Value::Float32 { bits: restored.to_bits(), value: f64::from(restored) })?;
    }
    Ok(())
}

fn append_worn_definition(
    state: &mut BattleState, game: &GameData, hero: &Actor, resolver: &Resolver<'_>,
    buffs: &mut Vec<EquippedBuff>, source: u8, provider: u32, definition: &Json,
) -> Result<(), String> {
    for id in definition["buffs"].as_array().ok_or("original equipped Buff list absent")? {
        let id = id.as_str().filter(|id| game.buffs.contains_key(*id))
            .ok_or("invalid original equipped Buff identifier")?;
        buffs.push(EquippedBuff { source, provider, id: id.into() });
        apply_worn_refresh(state, game, hero, resolver, buffs, true)?;
    }
    Ok(())
}

fn apply_worn_refresh(
    state: &mut BattleState, game: &GameData, hero: &Actor, resolver: &Resolver<'_>,
    buffs: &[EquippedBuff], attached: bool,
) -> Result<(), String> {
    state.input_context.passive_trinket_changes.insert(hero.key.guid, buffs.into());
    if attached {
        // Hero +68 calls 5ce3f1 for every appended row, even unsaved ones.
        let path = format!("{}/buff_group_next_guid", hero.actor_path);
        let Value::Uint32(next) = *state.properties.value(&hero.document, &path)?
            else { return Err("invalid passive equipment Buff allocator".into()); };
        state.properties.set(&hero.document, &path,
            Value::Uint32(next.checked_add(1).ok_or("passive equipment Buff GUID overflow")?))?;
    }
    let health = state.hp(hero.key)?;
    if health > 0.0 {
        let max = resolver.hp_reaction_maximum(state, hero)?;
        if health > max {
            state.properties.set(&hero.document, &format!("{}/current_hp", hero.actor_path),
                Value::Float32 { bits: max.to_bits(), value: f64::from(max) })?;
        }
        crate::hp_reaction011::cleanup_actor(state, game, hero)?;
    }
    Ok(())
}

/// 4cc4f9 passes type/ID to 5e15d0. It removes the first matching quantity
/// and refreshes the worn list after processing its destruction list.
fn destroy_equipment(
    state: &mut BattleState, game: &GameData, hero: &Actor, items: &mut Vec<Equipped>, ids: &[String],
) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let path = format!("{}/trinkets/items", hero.path);
    let mut equipment = state.properties.subtree(&hero.document, &path)?;
    let rows = equipment.children_mut()?;
    for id in ids {
        let index = items.iter().position(|item| item.definition["id"] == id.as_str())
            .ok_or("original exhausted equipment missing")?;
        items.remove(index);
        rows.remove(index);
    }
    for (index, (row, item)) in rows.iter_mut().zip(items.iter_mut()).enumerate() {
        row.name = index.to_string();
        item.path = format!("{path}/{index}");
    }
    state.properties.replace_subtree(&hero.document, &path, equipment)?;
    refresh_worn(state, game, hero, items)?;
    if !items.iter().any(|item| item.definition["id"].as_str().is_some_and(tracks_round_targets)) {
        state.input_context.round_trinket_targets.remove(&hero.key.guid);
    }
    Ok(())
}

/// 4cbce1 charges each equipped item once per event category after
/// dispatch to an eligible target, even when the numeric effect failed.
fn expend(
    state: &mut BattleState, hero: &Actor, items: &[Equipped], event: &str,
    effect: &str, expended: &mut BTreeSet<usize>,
) -> Result<Vec<String>, String> {
    let mut exhausted = Vec::new();
    for item in items {
        if item.count.is_none() || !item.has_effect(event, effect) {
            continue;
        }
        let mut count = item.count(state, hero)?;
        let blocked = items.iter().any(|other| other.slot != item.slot
            && other.definition["blocks_other_slot_trigger_expend"] == true);
        if !blocked && expended.insert(item.slot) && count > 0 {
            count -= 1;
            item.set_count(state, hero, count)?;
        }
        if count == 0 && item.definition["destroy_on_triggers_exhausted"] == true {
            exhausted.push(item.definition["id"].as_str().ok_or("exhausted equipment ID absent")?.into());
        }
    }
    Ok(exhausted)
}

fn qualify_hit_heal(raw: &Record) -> Result<(), String> {
    let fields = ["name", "target", "curio_result_type", "chance", "on_hit", "on_miss",
        "queue", "apply_once", "apply_with_result", "is_trigger_effect", "heal", "buff_duration_type"];
    if dd_data::combat::text(raw, "target")? != "performer"
        || dd_data::combat::text(raw, "curio_result_type")? != "positive"
        || dd_data::combat::text(raw, "buff_duration_type")? != "combat_end"
        || raw.params.iter().any(|field| !fields.contains(&field.name.as_str()))
        || dd_data::combat::text(raw, "heal")?.parse::<i32>().ok().is_none_or(|n| n <= 0)
    {
        return Err("无法预测: alternate on-hit equipment healing".into());
    }
    Ok(())
}

pub(crate) fn qualify_dodge_shuffle(raw: &Record) -> Result<(), String> {
    let fields = ["name", "target", "chance", "shuffletarget", "on_hit", "on_miss",
        "queue", "apply_once", "can_apply_on_death", "is_trigger_effect"];
    if dd_data::combat::text(raw, "target")? != "target"
        || raw.param("shuffletarget").is_none_or(|field| !field.values.is_empty())
        || !is_trigger(raw)?
        || raw.params.iter().any(|field| !fields.contains(&field.name.as_str()))
    {
        return Err("无法预测: unsupported dodge equipment shuffle".into());
    }
    Ok(())
}

fn transform_exhausted(
    state: &mut BattleState, game: &GameData, hero: &Actor, items: &mut [Equipped],
    event: &str, effect: &str,
) -> Result<(), String> {
    for trigger in 0..items.len() {
        let item = &items[trigger];
        let Some(to) = item.definition["transform_on_trigger_limit_exhausted"].as_str()
            else { continue; };
        if !item.has_effect(event, effect) || item.count(state, hero)? != 0 {
            continue;
        }
        let id = item.definition["id"].as_str().ok_or("exhausted item ID absent")?.to_owned();
        let definition = entry(game, to)?;
        let slot = items.iter().position(|item| item.definition["id"] == id.as_str())
            .ok_or("original transform provider absent from worn slots")?;
        let index = items[slot].path.rsplit('/').next().ok_or("invalid equipment slot path")?;
        let replacement = fresh_trinket(index, &definition, None)?;
        if !state.input_context.round_trinket_targets.contains_key(&hero.key.guid) {
            return Err("无法预测: transformed equipment lacks native round-end target history".into());
        }
        let item = &mut items[slot];
        state.properties.replace_subtree(&hero.document, &item.path, replacement)?;
        item.count = definition["trigger_limit"].as_i64().and_then(|n| i32::try_from(n).ok());
        item.definition = definition;
        // 5d387b refreshes the equipment before 4cc0c1 writes origin to
        // the triggering physical slot, which may still hold the old item.
        refresh_worn(state, game, hero, items)?;
        let path = &items[trigger].path;
        let mut origin = state.properties.subtree(&hero.document, path)?;
        let Value::String(name) = state.properties.value(&hero.document, &format!("{}/name", hero.actor_path))?
            else { return Err("invalid Hero name for exhausted equipment".into()); };
        set_origin(&mut origin, Some((name, &id)))?;
        state.properties.replace_subtree(&hero.document, path, origin)?;
    }
    Ok(())
}

pub(crate) struct ReactiveEffect {
    equipment_event: Option<&'static str>,
    pending: Pending,
    counter_skill: Option<Box<Skill>>,
}

#[derive(Default)]
pub(crate) struct ReactiveEquipment {
    paid: BTreeMap<(u32, &'static str), BTreeSet<usize>>,
}

impl ReactiveEquipment {
    /// Call the same result callback for a counter. Keep that skill's
    /// context through the later FIFO drain, including when the counter missed.
    pub(crate) fn after_counter(
        state: &mut BattleState, game: &GameData, counter: &crate::riposte::Counterattack,
    ) -> Result<Vec<ReactiveEffect>, String> {
        let Some(result) = &counter.target else { return Ok(Vec::new()); };
        if state.steam_qualification.is_none() {
            return Ok(Vec::new());
        }
        let skill = state.actors.iter().find(|a| a.key == counter.performer)
            .and_then(crate::riposte::class_skill).ok_or("counterattack reaction skill absent")?.clone();
        let resolver = Resolver::for_riposte(game, counter.performer)?;
        let mut entries = Self::after_primary_target(
            state, game, &resolver, &skill, counter.performer, result.target, result.result.hit, result.stats.dodge,
        )?;
        for entry in &mut entries {
            entry.counter_skill = Some(Box::new(skill.clone()));
        }
        Ok(entries)
    }

    /// This pass processes only apply_with_result. The hit/miss callback
    /// rolls and enqueues before ordinary effects are dispatched.
    pub(crate) fn after_primary_target(
        state: &mut BattleState, game: &GameData, resolver: &Resolver<'_>, skill: &Skill,
        attacker: ActorKey, target: ActorKey, hit: bool, defense: f32,
    ) -> Result<Vec<ReactiveEffect>, String> {
        if state.steam_qualification.is_none()
            || state.input_context.newly_detached_prisoner == Some(target)
        {
            return Ok(Vec::new());
        }
        let defender = state.actors.iter().find(|actor| actor.key == target)
            .ok_or("reaction defender absent")?.clone();
        // Select the popup and remove Touche before both paths
        // converge. MISS and DODGE both use the on_dodge category.
        if !hit && defense > 0.0 {
            crate::effects::consume_duelist_dodge(state, resolver, &defender)?;
        }
        let mut pending = Vec::new();
        if defender.hero.is_some() {
            let items = equipped(state, game, &defender)?;
            for item in &items {
                let first = items.iter().find(|other| other.definition["id"] == item.definition["id"])
                    .ok_or("original reactive equipment absent")?;
                let events: &[&'static str] = if hit {
                    &[WAS_HIT, HIT_HEROES, HIT_MONSTERS]
                } else {
                    &[ON_DODGE]
                };
                for &event in events {
                    let records = records(game, &item.definition, event)?;
                    if records.is_empty() {
                        continue;
                    }
                    let mut recipients = Vec::new();
                    if matches!(event, WAS_HIT | ON_DODGE) {
                        recipients.push(attacker);
                    } else {
                        // Swap the two party
                        // vectors for a controlled Hero. The wearer stays source.
                        let side = if event == HIT_HEROES { target.side }
                            else if target.side == Side::Heroes { Side::Monsters } else { Side::Heroes };
                        for actor in state.actors.iter().filter(|actor| actor.key.side == side) {
                            if !crate::riposte::actor_is_dead(state, actor)?
                                && state.input_context.newly_detached_prisoner != Some(actor.key)
                            {
                                recipients.push(actor.key);
                            }
                        }
                    }
                    for recipient in recipients {
                        for raw in &records {
                            // Filter individual trigger rows on exhaustion.
                            if first.count == Some(0) && is_trigger(raw)? {
                                continue;
                            }
                            let roll = state.rng.draw("Rules", format_args!("{event} chance (60b336)"), Call::Uniform)?
                                .parse::<f32>()?;
                            pending.push(ReactiveEffect {
                                equipment_event: Some(event), counter_skill: None,
                                pending: Pending {
                                    resolved_chance: None, individual_roll: false,
                                    name: dd_data::combat::text(raw, "name")?.into(),
                                    performer: target, target: recipient, roll, critical: false, critical_multiplier: None,
                                },
                            });
                        }
                    }
                }
            }
        } else if hit {
            // Always append
            // both lists in file order with the struck monster as performer.
            let reactions = &defender.definition.mechanics.boss.reactions;
            for (list, recipient) in [(&reactions.hit_performer, attacker), (&reactions.hit_target, target)] {
                for effect in list {
                    let roll = state.rng.draw("Rules", "defender hit reaction", Call::Uniform)?.parse::<f32>()?;
                    pending.push(ReactiveEffect {
                        equipment_event: None, counter_skill: None,
                        pending: Pending {
                            name: effect.name.clone(), performer: target, target: recipient,
                            resolved_chance: None, individual_roll: false, roll, critical: false, critical_multiplier: None,
                        },
                    });
                }
            }
        }
        if hit {
            let performer = state.actors.iter().find(|actor| actor.key == attacker)
                .ok_or("reaction attacker absent")?.clone();
            crate::buff_transfer::on_hit(state, game, resolver, &performer, &defender, skill)?;
        }
        Ok(pending)
    }

    pub(crate) fn settle(
        &mut self, state: &mut BattleState, game: &GameData, skill: &Skill,
        effect: ReactiveEffect, applied: &mut Vec<Applied>,
    ) -> Result<Option<crate::healing::HealResult>, String> {
        let ReactiveEffect { equipment_event, pending, counter_skill } = effect;
        let skill = counter_skill.as_deref().unwrap_or(skill);
        let Some(event) = equipment_event else {
            applied.extend(crate::effect_dispatch::dispatch(state, game, skill, &pending, "Battle", false)?);
            return Ok(None);
        };
        // Expand exactly once, at dequeue. This also resolves a wearer whose
        // side changed while ordinary immediate effects were running.
        let selected = crate::effect_dispatch::expand(state, game, &pending)?;
        let Some(first) = selected.first() else { return Ok(None); };
        let owner = first.performer;
        let raw = game.effect_source(&pending.name)?;
        let heal = if raw.param("heal").is_some() && dd_data::combat::text(raw, "target")? == "performer" {
            let hero = state.actors.iter().find(|actor| actor.key == owner)
                .ok_or("reactive equipment owner absent")?.clone();
            apply_equipment_heal(state, game, &hero, raw, first)?
        } else {
            for target in &selected {
                applied.push(crate::effects::apply_selected(state, game, skill, target, "Battle", false)?);
            }
            None
        };
        if is_trigger(raw)? {
            let hero = state.actors.iter().find(|actor| actor.key == owner)
                .ok_or("reactive equipment owner absent after effect")?.clone();
            let mut items = equipped(state, game, &hero)?;
            let paid = self.paid.entry((hero.key.guid, event)).or_default();
            let exhausted = expend(state, &hero, &items, event, &pending.name, paid)?;
            transform_exhausted(state, game, &hero, &mut items, event, &pending.name)?;
            destroy_equipment(state, game, &hero, &mut items, &exhausted)?;
        }
        Ok(heal)
    }
}

fn apply_equipment_heal(
    state: &mut BattleState, game: &GameData, hero: &Actor, raw: &Record, pending: &Pending,
) -> Result<Option<crate::healing::HealResult>, String> {
    let heal = begin_contextless_self_heal(state, game, hero, raw, pending, "effect")?;
    if let Some(heal) = &heal {
        finish_contextless_heal(state, game, hero, heal)?;
    }
    Ok(heal)
}

fn begin_contextless_self_heal(
    state: &mut BattleState, game: &GameData, hero: &Actor, raw: &Record, pending: &Pending,
    heal_source: &str,
) -> Result<Option<crate::healing::HealResult>, String> {
    crate::effects::trait_acceptance(state, game, raw, hero, "Battle")?;
    let resolver = Resolver::new(game)?;
    let threshold = crate::native_number::darkest(dd_data::combat::text(raw, "chance")?)?
        + resolver.stat_without_skill(state, hero, Some(hero), "effect_chance", &pending.name)?;
    let roll = pending.roll + if pending.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    if threshold <= roll {
        return Ok(None);
    }
    // 4c81fe reads the target's maximum HP and multiplies in f32 before
    // invoking the same heal as 4c81ad. Source 6 and the can-crit flag are
    // native defaults. The incoming Riposte critical only affects the gate.
    let stats = resolver.context_healing(state, hero, hero, heal_source)?;
    let amount = if raw.param("heal_percent").is_some() {
        let fraction = crate::native_number::darkest(dd_data::combat::text(raw, "heal_percent")?)?;
        stats.maximum_hp * fraction
    } else {
        dd_data::combat::text(raw, "heal")?.parse::<i32>().map_err(|e| e.to_string())? as f32
    };
    crate::healing::apply_amount(state, &game.rules, hero, stats, amount, &pending.name).map(Some)
}

fn finish_contextless_heal(
    state: &mut BattleState, game: &GameData, hero: &Actor, heal: &crate::healing::HealResult,
) -> Result<(), String> {
    if heal.recovery_unavailable {
        crate::death_door::recover(state, game, hero)?;
    }
    crate::hp_reaction011::after_heal(state, game, hero, heal)?;
    crate::hp_reaction011::cleanup_actor(state, game, hero)
}

pub(crate) fn settle_equipment_heal_relief(
    state: &mut BattleState, game: &GameData, heals: &[crate::healing::HealResult],
) -> Result<Vec<Applied>, String> {
    let mut effects = Vec::new();
    for heal in heals {
        if let Some(roll) = heal.critical_stress_roll {
            effects.push(crate::effects::self_stress_heal_without_skill(
                state, game, heal.target, "crit_heal_stress_heal", roll,
            )?);
        }
    }
    Ok(effects)
}

pub(crate) struct SkillEffects<'a> {
    items: Vec<Equipped>,
    effects: Vec<(usize, &'static str, &'a str, &'a Record)>,
    dispatched: BTreeSet<String>,
    expended: BTreeMap<&'static str, BTreeSet<usize>>,
}

impl<'a> SkillEffects<'a> {
    /// 484792 selects category 0 for a friendly skill and 1 for an attack.
    pub(crate) fn collect(
        state: &BattleState, game: &'a GameData, performer: ActorKey, skill: &Skill,
    ) -> Result<Self, String> {
        // Select the categories *inside* each occupied
        // inventory slot. A miss still gets the type-specific list.
        let events: &[&str] = if skill.target.friendly {
            &[FRIENDLY]
        } else {
            match skill.tactical.attack_type.as_str() {
                "melee" => &[ATTACK, MELEE_ATTACK, ATTACK_CRIT],
                "ranged" => &[ATTACK, RANGED_ATTACK, ATTACK_CRIT],
                _ => &[ATTACK, ATTACK_CRIT],
            }
        };
        Self::collect_events(state, game, performer, events)
    }

    pub(crate) fn collect_riposte(
        state: &BattleState, game: &'a GameData, performer: ActorKey, critical: bool,
    ) -> Result<Self, String> {
        // 484686 separates Riposte skills from all ordinary attack categories.
        // 48472a appends the critical category after the ordinary Riposte
        // category of each physical slot.
        let events: &[&str] = if critical { &[RIPOSTE, RIPOSTE_CRIT] } else { &[RIPOSTE] };
        Self::collect_events(state, game, performer, events)
    }

    fn collect_events(
        state: &BattleState, game: &'a GameData, performer: ActorKey, events: &[&'static str],
    ) -> Result<Self, String> {
        let items = if state.steam_qualification.is_some() {
            let actor = state.actors.iter().find(|actor| actor.key == performer)
                .ok_or("original skill equipment performer absent")?;
            if actor.hero.is_some() { equipped(state, game, actor)? } else { Vec::new() }
        } else {
            Vec::new()
        };
        let mut effects = Vec::new();
        for item in &items {
            for &event in events {
                for raw in records(game, &item.definition, event)? {
                    if item.count != Some(0) || !is_trigger(raw)? {
                        effects.push((item.slot, event, dd_data::combat::text(raw, "name")?, raw));
                    }
                }
            }
        }
        Ok(Self { items, effects, dispatched: BTreeSet::new(), expended: BTreeMap::new() })
    }

    pub(crate) fn includes(&self, name: &str) -> bool {
        self.effects.iter().any(|(_, _, effect, _)| *effect == name)
    }

    pub(crate) fn raw_effects(&self, critical: bool) -> impl Iterator<Item = &'a Record> + '_ {
        self.effects.iter().filter_map(move |&(_, event, _, effect)| {
            (critical || !matches!(event, ATTACK_CRIT | RIPOSTE_CRIT)).then_some(effect)
        })
    }

    /// 5bffd0 records the effect pointer after its hit/miss gate and before
    /// evaluating the roll. The original ledger is shared across TargetData.
    pub(crate) fn plan(
        &mut self, performer: ActorKey, target: ActorKey, result: &EffectRoll,
    ) -> Result<Vec<Pending>, String> {
        let mut seen = std::mem::take(&mut self.dispatched);
        let planned = self.plan_phase(performer, target, result, false, &mut seen);
        self.dispatched = seen;
        planned
    }

    /// Use the caller's ledger for all sources in the same native pass.
    /// Select the pass before deciding between immediate and queued execution.
    pub(crate) fn plan_phase(
        &self, performer: ActorKey, target: ActorKey, result: &EffectRoll,
        with_result: bool, seen: &mut BTreeSet<String>,
    ) -> Result<Vec<Pending>, String> {
        let mut pending = Vec::new();
        for &(slot, event, name, raw) in &self.effects {
            // A previous result/target may already have exhausted or
            // destroyed this slot. Existing FIFO entries stay intact.
            let Some(item) = self.items.iter().find(|item| item.slot == slot) else { continue };
            if item.count == Some(0) && is_trigger(raw)? { continue; }
            if matches!(event, ATTACK_CRIT | RIPOSTE_CRIT) && !result.critical {
                continue;
            }
            let early = raw.param("apply_with_result").is_some()
                && crate::effects::flag(raw, "apply_with_result")?;
            if early != with_result {
                continue;
            }
            if !crate::effects::flag(raw, if result.hit { "on_hit" } else { "on_miss" })? {
                continue;
            }
            let once = raw.param("apply_once").is_some() && crate::effects::flag(raw, "apply_once")?;
            if !once || seen.insert(name.to_owned()) {
                // The FIFO keeps the original TargetData identity even
                // for a performer effect. Target expansion happens on drain.
                pending.push(Pending {
                    resolved_chance: None, individual_roll: false,
                    name: name.to_owned(),
                    performer,
                    target,
                    roll: result.roll,
                    critical: result.critical,
                    critical_multiplier: result.critical_multiplier,
                });
            }
        }
        Ok(pending)
    }

    pub(crate) fn settle_riposte(
        &mut self, state: &mut BattleState, game: &GameData, skill: &Skill,
        pending: &Pending, effects: &mut Vec<Applied>, healing: &mut Vec<crate::healing::HealResult>,
    ) -> Result<(), String> {
        let raw = game.effect_source(&pending.name)?;
        if raw.param("heal_percent").is_none() {
            effects.extend(self.settle(state, game, skill, pending)?);
        } else if state.actors.iter().any(|actor| actor.key == pending.target) {
            // Resolve the original target reference before expanding
            // target=performer to the counterattacking wearer.
            let wearer = state.actors.iter().find(|actor| actor.key == pending.performer)
                .ok_or("Riposte healing equipment wearer absent")?.clone();
            if crate::effects::target_eligible(state, game, &wearer, raw)? {
                healing.extend(apply_equipment_heal(state, game, &wearer, raw, pending)?);
            }
        }
        Ok(())
    }

    pub(crate) fn settle(
        &mut self, state: &mut BattleState, game: &GameData, skill: &Skill,
        p: &Pending,
    ) -> Result<Vec<Applied>, String> {
        let raw = game.effect_source(&p.name)?;
        let hero = state.actors.iter().find(|actor| actor.key == p.performer)
            .ok_or("attack trinket performer absent")?.clone();
        let applied = crate::effect_dispatch::dispatch(state, game, skill, p, "Battle", true)?;
        if !applied.is_empty() && is_trigger(raw)? {
            // Scan the authored categories for EACH slot, not
            // just the category in which this occurrence was dispatched.
            let mut exhausted = Vec::new();
            for index in 0..self.items.len() {
                let item = &self.items[index];
                if item.count.is_none() { continue; }
                let Some(event) = [FRIENDLY, ATTACK, MELEE_ATTACK, RANGED_ATTACK,
                    ATTACK_CRIT, RIPOSTE, RIPOSTE_KILL, RIPOSTE_CRIT].into_iter()
                    .find(|event| item.has_effect(event, &p.name)) else { continue; };
                let blocked = self.items.iter().any(|other| other.slot != item.slot
                    && other.definition["blocks_other_slot_trigger_expend"] == true);
                if blocked || !self.expended.entry(event).or_default().insert(item.slot) {
                    continue;
                }
                let count = item.count(state, &hero)?;
                if count > 0 {
                    item.set_count(state, &hero, count - 1)?;
                    if count == 1 && item.definition["destroy_on_triggers_exhausted"] == true {
                        exhausted.push(item.definition["id"].as_str().ok_or("exhausted equipment ID absent")?.to_owned());
                    }
                    self.items[index].count = Some(count - 1);
                }
            }
            destroy_equipment(state, game, &hero, &mut self.items, &exhausted)?;
        }
        Ok(applied)
    }
}

/// The installed single-player catalog has one inventory-triggered
/// consumable trinket. This predicate also lets the DSON importer match its
/// disappearance against an authoritative live Bag capture.
pub(crate) fn depletes_in_bag(kind: &str, id: &str) -> bool {
    kind == "trinket" && id == ASH
}

fn bag_count(item: &crate::native_party::Item) -> Result<i32, String> {
    match item.fields.get("triggers_remaining") {
        Some(Value::Int32(count)) if *count >= 0 && item.amount == 1 => Ok(*count),
        _ => Err("无法预测: invalid bag trinket instance".into()),
    }
}

fn qualify_round_burn(raw: &Record) -> Result<(), String> {
    shape(raw, &["dotBurn", "dot_irresistible", "is_in_inventory", "can_apply_on_death"],
        "target_enemy_random")?;
    if !crate::effects::flag(raw, "is_in_inventory")?
        || !crate::effects::flag(raw, "dot_irresistible")? || raw.param("dotBurn").is_none()
    {
        return Err("无法预测: alternate inventory trinket Burn operation".into());
    }
    Ok(())
}

pub(crate) fn round_end(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    if state.steam_qualification.is_none() {
        return Ok(());
    }
    let matching = |slot: &crate::native_party::Slot| {
        slot.item.as_ref().filter(|item| depletes_in_bag(&item.item_type, &item.id)).is_some()
    };
    let slots = state.party.slots.iter().filter(|slot| matching(slot)).collect::<Vec<_>>();
    if slots.is_empty() && state.input_context.round_trinket_targets.is_empty() {
        return Ok(());
    }
    let definition = entry(game, ASH)?;
    if definition["destroy_on_triggers_exhausted"] != true
        || definition.get("transform_on_trigger_limit_exhausted").is_some()
    {
        return Err("无法预测: alternate inventory trinket exhaustion rule".into());
    }
    let authored = records(game, &definition, ROUND)?;
    for raw in &authored {
        qualify_round_burn(raw)?;
    }

    // Both worn and bag dispatch use 60b140's first item of that ID.
    // Every chance roll is drawn before any queued callback is resolved.
    let mut pending = Vec::new();
    let actors = state.actors.clone();
    let mut enqueue = |source, targets: &[Option<ActorKey>], copies, rng: &mut TracedStreams|
        -> Result<(), String>
    {
        for _ in 0..copies {
            for &target in targets {
                for &raw in &authored {
                    let roll = rng.draw("Rules", "round-end trinket effect chance (60b336)", Call::Uniform)?
                        .parse::<f32>()?;
                    pending.push((source, target, raw, roll));
                }
            }
        }
        Ok(())
    };
    // 47f9d0 visits each wearer before Raid's shared bag pass. With
    // an empty target vector it uses the wearing Hero as the reference.
    for actor in actors.iter() {
        let Some(targets) = state.input_context.round_trinket_targets.get(&actor.key.guid) else { continue; };
        let gear = equipped(state, game, actor)?;
        let mut matching = gear.iter().filter(|item| item.definition["id"] == ASH);
        let Some(first) = matching.next() else { continue; };
        if first.count != Some(0) {
            let fallback = [Some(actor.key)];
            let targets = if targets.is_empty() { &fallback[..] } else { targets.as_slice() };
            enqueue(actor.key, targets, 1 + matching.count(), &mut state.rng)?;
        }
    }
    if let Some(first) = slots.first()
        && bag_count(first.item.as_ref().unwrap())? > 0
    {
        let source = actors.iter().find(|actor| actor.key.side == Side::Heroes)
            .ok_or("round-end bag effect source Hero absent")?;
        enqueue(source.key, &[Some(source.key)], slots.len(), &mut state.rng)?;
    }
    let mut expended = BTreeSet::new();
    for (source, reference, raw, roll) in pending {
        let Some(reference) = reference else { continue; };
        if !actors.iter().any(|actor| actor.key == reference) {
            continue;
        }
        let source = actors.iter().find(|actor| actor.key == source)
            .ok_or("round-end trinket source Hero absent")?;
        let enemies = state.actors.iter().filter(|actor| actor.key.side == Side::Monsters)
            .cloned().collect::<Vec<_>>();
        if enemies.is_empty() {
            continue;
        }
        // 4c4384 rolls over the full enemy vector, then checks eligibility.
        let index = state.rng.draw("Rules", "round-end bag effect target (4c43b7)",
            Call::IntN(enemies.len().try_into().map_err(|_| "enemy vector count exceeds native range")?))?
            .parse::<u32>()? as usize;
        let target = enemies.get(index).ok_or("native round-end target index exceeds enemy vector")?;
        if !crate::effects::target_eligible(state, game, target, raw)? {
            continue;
        }
        let eligible = state.party.slots.iter().filter(|slot| matching(slot))
            .map(|slot| Ok((slot.index, bag_count(slot.item.as_ref().unwrap())?)))
            .collect::<Result<Vec<_>, String>>()?;
        if !eligible.iter().any(|(_, count)| *count > 0) {
            continue; // 480a50 checks the trigger is still active in the bag.
        }
        let effect = Pending { resolved_chance: None, individual_roll: false, name: dd_data::combat::text(raw, "name")?.into(), performer: source.key,
            target: target.key, roll, critical: false, critical_multiplier: None };
        crate::effects::trait_acceptance(state, game, raw, target, "Battle")?;
        crate::effects::burn(state, game, None, raw, source, target, &effect)?;
        let mut exhausted = 0;
        for (slot, count) in eligible {
            // 4cbf2f records one payment per item/category. After processing
            // all items 4cc4f9 removes exhausted quantities by type and ID.
            let next = if count > 0 && expended.insert(slot) {
                crate::native_party::set_bag_trigger_count(state, slot, count - 1)?;
                count - 1
            } else {
                count
            };
            exhausted += usize::from(next == 0);
        }
        for _ in 0..exhausted {
            crate::native_party::remove_bag_item(state, "trinket", ASH, None)?;
        }
    }
    Ok(())
}

fn chance(raw: &Record, roll: f32) -> Result<bool, String> {
    Ok(crate::native_number::darkest(dd_data::combat::text(raw, "chance")?)? > roll)
}

#[derive(Default)]
pub(crate) struct TurnEnd<'a> {
    items: Vec<Equipped>,
    pending: Vec<(ActorKey, &'a Record, f32)>,
}

pub(crate) fn queue_turn_end<'a>(
    state: &mut BattleState, game: &'a GameData, hero: &Actor, targets: &[ActorKey],
) -> Result<TurnEnd<'a>, String> {
    if state.steam_qualification.is_none() || hero.hero.is_none() || targets.is_empty() {
        return Ok(TurnEnd::default());
    }
    if crate::lifecycle::hero_is_dead(state, hero)? {
        return Ok(TurnEnd::default());
    }
    let items = equipped(state, game, hero)?;
    if !items.iter().any(|item| item.count.is_some()) {
        return Ok(TurnEnd::default());
    }
    let mut pending = vec![];
    for item in &items {
        if item.count == Some(0) {
            continue;
        }
        for &target in targets {
            for raw in records(game, &item.definition, TURN)? {
                let roll = state.rng.draw("Rules", "queue trinket turn-end effect", Call::Uniform)?
                    .parse::<f32>()?;
                pending.push((target, raw, roll));
            }
        }
    }
    Ok(TurnEnd { items, pending })
}

pub(crate) fn settle_turn_end(
    state: &mut BattleState, game: &GameData, hero: &Actor, turn: TurnEnd<'_>,
    heals: &mut Vec<crate::healing::HealResult>,
) -> Result<(), String> {
    let TurnEnd { items, pending } = turn;
    let mut expended = BTreeSet::new();
    for (target, raw, roll) in pending {
        if !state.actors.iter().any(|actor| actor.key == target) {
            continue;
        }
        crate::effects::trait_acceptance(state, game, raw, hero, "Battle")?;
        if chance(raw, roll)? {
            let resolver = Resolver::new(game)?;
            let mut stats = resolver.context_healing(state, hero, hero, "hero_skill")?;
            stats.can_crit = raw.param("can_crit_heal").is_none()
                || crate::effects::flag(raw, "can_crit_heal")?;
            let amount = dd_data::combat::text(raw, "heal")?.parse::<i32>().map_err(|e| e.to_string())?;
            let heal = crate::healing::apply(state, &game.rules, hero, stats, amount, "turn-end trinket heal")?;
            if heal.recovery_unavailable {
                crate::death_door::recover(state, game, hero)?;
            }
            crate::hp_reaction011::after_heal(state, game, hero, &heal)?;
            crate::hp_reaction011::cleanup_actor(state, game, hero)?;
            heals.push(heal);
        }
        let exhausted = expend(state, hero, &items, TURN, dd_data::combat::text(raw, "name")?, &mut expended)?;
        if !exhausted.is_empty() {
            return Err("无法预测: exhausted turn-end equipment lifecycle".into());
        }
    }
    Ok(())
}

pub(crate) fn victory(state: &mut BattleState, game: &GameData, heroes: &[Actor]) -> Result<(), String> {
    if state.steam_qualification.is_none() {
        return Ok(());
    }
    for hero in heroes {
        let items = equipped(state, game, hero)?;
        let mut expended = BTreeSet::new();
        for item in &items {
            if item.count.is_none() || item.count(state, hero)? == 0 {
                continue;
            }
            for raw in records(game, &item.definition, VICTORY)? {
                let roll = state.rng.draw("Rules", "battle-complete trinket chance", Call::Uniform)?
                    .parse::<f32>()?;
                let name = dd_data::combat::text(raw, "name")?;
                let mut dispatched = false;
                for target in &items {
                    if !target.has_effect(VICTORY, name) || target.count(state, hero)? == 0 {
                        continue;
                    }
                    dispatched = true;
                    if !chance(raw, roll)? {
                        continue;
                    }
                    if raw.param("gain_trinket").is_some() {
                        let id = dd_data::combat::text(raw, "gain_trinket")?;
                        let definition = entry(game, id)?;
                        // 4cb3b9 appends the complete fresh Item to the
                        // native loot queue (queue_items, not owned_items).
                        let document = "persist.raid.json";
                        let path = "/base_root/loot/queue_items/items";
                        let mut queue = state.properties.subtree(document, path)?;
                        let rows = queue.children_mut()?;
                        rows.push(fresh_trinket(&rows.len().to_string(), &definition, None)?);
                        state.properties.replace_subtree(document, path, queue)?;
                    } else {
                        let n = match counter_change(raw)? {
                            CounterChange::Set(n) => n,
                            CounterChange::Unchanged => continue,
                            CounterChange::Delta { low, high, decrease } => {
                                let amount = state.rng.draw("Rules", "battle-complete trinket recharge",
                                    Call::IntRange(low, high))?.parse::<i32>()?;
                                let count = target.count(state, hero)?;
                                if decrease { (count - amount).max(0) }
                                else { count.checked_add(amount).ok_or("trinket trigger counter overflow")? }
                            }
                        };
                        target.set_count(state, hero, n)?;
                    }
                }
                // This Item target runs 4cbcf6 before its trigger charge,
                // including an effect whose cached chance did not pass.
                refresh_worn(state, game, hero, &items)?;
                if dispatched {
                    let exhausted = expend(state, hero, &items, VICTORY, name, &mut expended)?;
                    if !exhausted.is_empty() {
                        return Err("无法预测: exhausted victory equipment lifecycle".into());
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn matching_slots(state: &BattleState, owner: &Actor, id: &str) -> Result<Vec<usize>, String> {
    if owner.hero.is_none() {
        return Ok(Vec::new());
    }
    let root = format!("{}/trinkets/items", owner.path);
    let mut occupied = 0;
    let mut matches = Vec::new();
    for item in state.properties.children(&owner.document, &root)? {
        let field = |name| state.properties.value(&owner.document, &format!("{root}/{item}/{name}"));
        let Value::Int32(amount) = *field("amount")? else {
            return Err("invalid equipped trinket amount".into());
        };
        if amount <= 0 {
            continue;
        }
        let Value::String(actual) = field("id")? else {
            return Err("invalid equipped trinket identifier".into());
        };
        if dd_data::dson013::hash(actual) == dd_data::dson013::hash(id) {
            matches.push(occupied);
        }
        occupied += 1;
    }
    Ok(matches)
}
