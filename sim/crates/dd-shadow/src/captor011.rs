//! Captor class switch, held-Hero upkeep, and companion healing.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::combat::{Blueprint, GameData};
use dd_rng_exact::trace::Call;
use std::sync::Arc;

pub(crate) const COMPANION_SOURCE: u32 = 17;

pub(crate) fn is_companion_row(row: &Node) -> bool {
    row.at("source").and_then(Node::value) == Ok(&Value::Uint32(COMPANION_SOURCE))
}

fn float(value: f32) -> Value {
    Value::Float32 {
        bits: value.to_bits(),
        value: f64::from(value),
    }
}

pub fn capture(
    state: &mut BattleState,
    game: &GameData,
    pending: &Pending,
    captor: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    let def = captor
        .definition
        .mechanics
        .boss
        .empty
        .as_ref()
        .ok_or("capture performer class absent")?;
    let raw = game.effect_source(&pending.name)?;
    let number = |key| dd_data::combat::text(raw, key).and_then(crate::native_number::darkest);
    if captor.key.side != Side::Monsters
        || target.key.side != Side::Heroes
        || pending.critical
        || def.performer != captor.definition.mechanics.family
        || def.effects.len() != 1
        || def.effects[0].name != "immobilize"
        || number("capture")? != 1.0
        || if state.steam_qualification.is_some() {
            crate::lifecycle::hero_is_dead(state, target)?
        } else {
            state.hp(target.key)? <= 0.0
        }
        || state.hp(captor.key)? <= 0.0
    {
        return Err("无法预测: nonordinary captor transition".into());
    }
    let threshold = number("chance")?;
    let accepted = threshold > pending.roll;
    if accepted {
        // 60403a/604078 uses the Battle object and dispatches the class
        // capture effect with the captor as source and no selected Skill.
        let roll = state.rng.draw("Battle", "captor class switch effect", Call::Uniform)?
            .parse::<f32>()?;
        if state.steam_qualification.is_some() {
            captor_immobilization(state, game, &def.effects[0].name, captor, target, roll)?;
        }
        let next = crate::prepared_data::monster(game, &def.full)?;
        if next.size != captor.definition.size || next.mechanics.boss.full.is_none() {
            return Err("无法预测: invalid full captor class".into());
        }
        let old_hp = state.hp(captor.key)?;
        if state.steam_qualification.is_some() {
            let hp = switched_hp(state, game, captor, &next, def.reset_hp, false, false)?;
            install_captor_class(state, game, captor, next.clone(), hp)?;
        }
        let mut row = state.properties.subtree(&captor.document, &captor.path)?;
        row.at_mut("monster_class")?
            .set(Value::String(def.full.clone()))?;
        row.at_mut("actor/performing_turn")?.set(Value::Uint32(0))?;
        let children = row.children_mut()?;
        let brain = children
            .iter()
            .position(|field| field.name == "monster_brain")
            .ok_or("captor class switch lacks MonsterBrain")?;
        let captor_position = children.iter().position(|field| field.name == "previous_monster_class_hp")
            .unwrap_or(brain);
        children.insert(
            captor_position,
            Node::object(
                "captor_full",
                vec![
                    Node::primitive("did_remove_hero_from_party", Value::Bool(false)),
                    Node::primitive("prisoner_hero_roster_guid", Value::Uint32(target.key.guid)),
                    Node::primitive(
                        "was_prisoner_overstressed_when_captured",
                        Value::Bool(prisoner_overstressed_at_capture(state, game, target)?),
                    ),
                ],
            ),
        );
        if state.steam_qualification.is_none() {
            children.insert(
                brain + 1,
                Node::primitive("previous_monster_class_hp", float(old_hp)),
            );
        }
        state
            .properties
            .replace_subtree(&captor.document, &captor.path, row)?;
        if state.steam_qualification.is_some() {
            // Steam attaches companion rows in phase 38 against the then
            // current classes. Capture changes the class before that pass.
            return Ok(Applied {
                name: pending.name.clone(), target: target.key, cached_roll: pending.roll,
                threshold, accepted, stress_before: None, stress_after: None, buff: None,
            });
        }
        let actor = Arc::make_mut(&mut state.actors)
            .iter_mut()
            .find(|actor| actor.key == captor.key)
            .ok_or("captor disappeared during class switch")?;
        actor.class = def.full.clone();
        actor.definition = next;
        state.live_runtime_buffs.remove(&captor.key);
        let owner = state
            .actors
            .iter()
            .find(|actor| {
                actor
                    .definition
                    .mechanics
                    .boss
                    .companion
                    .as_ref()
                    .is_some_and(|companion| companion.family == actor_family(&def.full))
            })
            .ok_or("full captor has no companion owner")?
            .clone();
        let authored = game.monster_document_ref(&owner.class)?;
        let companion = authored
            .records_keyed("companion")
            .next()
            .ok_or("captor companion source absent")?;
        let ids = &companion
            .param("buffs")
            .ok_or("captor companion buffs absent")?
            .values;
        let count = format!("{}/buff_group_next_guid", owner.actor_path);
        let Value::Uint32(first) = state.properties.value(&owner.document, &count)? else {
            return Err("companion Buff GUID type".into());
        };
        let first = *first;
        let next_guid = first
            .checked_add(ids.len() as u32)
            .ok_or("companion Buff GUID overflow")?;
        let rows = ids
            .iter()
            .zip(first..next_guid)
            .map(|(id, guid)| {
                crate::skill_buffs::permanent_runtime_node(
                    game,
                    &id.text,
                    guid,
                    17,
                    captor.key.guid,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        state
            .properties
            .set(&owner.document, &count, Value::Uint32(next_guid))?;
        state
            .live_runtime_buffs
            .entry(owner.key)
            .or_default()
            .extend(rows);
    }
    Ok(Applied {
        name: pending.name.clone(),
        target: target.key,
        cached_roll: pending.roll,
        threshold,
        accepted,
        stress_before: None,
        stress_after: None,
        buff: None,
    })
}

pub(crate) fn capture_detached(
    state: &mut BattleState, game: &GameData, pending: &Pending, source: &Actor, target: &Actor,
) -> Result<Applied, String> {
    use dd_data::combat::text;
    let raw = game.effect_source(&pending.name)?;
    let threshold = crate::native_number::darkest(text(raw, "chance")?)?;
    let accepted = threshold > pending.roll;
    if accepted {
        if source.key.side != Side::Monsters || target.key.side != Side::Heroes
            || target.hero.is_none() || pending.critical || state.input_context.newly_detached_prisoner.is_some()
            || text(raw, "target")? != "target" || text(raw, "capture")? != "1"
            || text(raw, "capture_remove_from_party")? != "1"
        {
            return Err("无法预测: alternate detached capture operation".into());
        }
        let mut candidates = state.actors.iter().filter(|actor| actor.key.side == Side::Monsters
            && actor.definition.mechanics.boss.empty.as_ref().is_some_and(|capture| {
                capture.performer == source.definition.mechanics.family
            }));
        let actor = candidates.next().ok_or("no empty captor for performer")?.clone();
        if candidates.next().is_some() { return Err("ambiguous empty captor for performer".into()); }
        let empty = actor.definition.mechanics.boss.empty.as_ref().unwrap();
        let next = crate::prepared_data::monster(game, &empty.full)?;
        let full = next.mechanics.boss.full.as_ref().ok_or("new class is missing full captor definition")?;
        let stress = state.properties.float(&target.document, &format!("{}/m_Stress", target.path))?;
        let max_hp = Resolver::new(game)?.hp_reaction_maximum(state, target)?;
        let hp = state.hp(target.key)?;
        let steam = state.steam_qualification.is_some();
        let legacy_steam_hag = state.input_context.steam_boss_rules && source.definition.mechanics.family == "hag";
        if !empty.effects.is_empty() || !full.effects.is_empty()
            || full.damage <= 0.0 || full.stress != 0
            || next.size != actor.definition.size || hp <= 0.0
            || !steam && ((!legacy_steam_hag && hp <= (max_hp * full.damage as f32).ceil()) || stress >= 100.0)
            || state.hp(actor.key)? <= 0.0
        {
            return Err("无法预测: detached capture with immediate release or extra effects".into());
        }
        let old_hp = state.hp(actor.key)?;
        let max_captor_hp = class_hp(state, game, &next)?;
        let new_hp = if empty.reset_hp { max_captor_hp } else { old_hp.min(max_captor_hp) };
        if steam {
            install_captor_class(state, game, &actor, next.clone(), new_hp)?;
        }
        let mut row = state.properties.subtree(&actor.document, &actor.path)?;
        if !steam {
            let name = crate::native_localization::monster_name(state, game, &empty.full)?;
            row.at_mut("monster_class")?.set(Value::String(empty.full.clone()))?;
            row.at_mut("actor/name")?.set(Value::String(name))?;
            row.at_mut("actor/current_hp")?.set(float(new_hp))?;
            row.at_mut("actor/performing_turn")?.set(Value::Uint32(0))?;
        }
        let children = row.children_mut()?;
        children.retain(|child| child.name != "previous_monster_class_hp");
        let brain = children.iter().position(|child| child.name == "monster_brain")
            .ok_or("captor class switch lacks MonsterBrain")?;
        children.insert(brain, Node::object("captor_full", vec![
            Node::primitive("did_remove_hero_from_party", Value::Bool(true)),
            Node::primitive("prisoner_hero_roster_guid", Value::Uint32(target.key.guid)),
            Node::primitive("was_prisoner_overstressed_when_captured",
                Value::Bool(prisoner_overstressed_at_capture(state, game, target)?)),
        ]));
        let stored_hp = if empty.count_damage {
            let remaining = old_hp - new_hp;
            // The live class switch retains at least 1 HP for the empty form
            // even when the occupied form received all of its current HP.
            if steam { remaining.max(1.0) } else { remaining }
        } else {
            old_hp
        };
        children.insert(brain + 1, Node::primitive("previous_monster_class_hp", float(stored_hp)));
        state.properties.replace_subtree(&actor.document, &actor.path, row)?;
        if !steam {
            let actor = Arc::make_mut(&mut state.actors).iter_mut().find(|entry| entry.key == actor.key)
                .ok_or("captor disappeared during class switch")?;
            actor.class = empty.full.clone();
            actor.definition = next;
        }
        if state.input_context.steam_boss_rules {
            preserve_prisoner(state, game, target, &empty.full, max_hp, hp, stress)?;
        }
        crate::lifecycle::detach_hero(state, target.key)?;
        state.input_context.newly_detached_prisoner = Some(target.key);
    }
    Ok(Applied { name: pending.name.clone(), target: target.key, cached_roll: pending.roll,
        threshold, accepted, stress_before: None, stress_after: None, buff: None })
}

fn preserve_prisoner(
    state: &mut BattleState, game: &GameData, target: &Actor, captor_class: &str,
    max_hp: f32, hp: f32, stress: f32,
) -> Result<(), String> {
    if !state.detached_actors.is_empty() {
        return Err("无法预测: 存在多名被关押英雄。".into());
    }
    if state.steam_qualification.is_none()
        && Resolver::new(game)?.has_buff_stat(state, target, "damage_received_percent")?
    {
        return Err(format!("无法预测: 被关押英雄 {} 带有承伤倍率。", target.class));
    }
    if !state.properties.children(&target.document, &format!("{}/actor_dot", target.actor_path))?.is_empty() {
        return Err(format!("无法预测: 被关押英雄 {} 带有持续伤害。", target.class));
    }
    let (resolve_result, affliction) = prisoner_traits(state, game, target)?;
    let mut snapshot = state.properties.subtree(&target.document, &target.path)?;
    snapshot.name = "0".into();
    if state.steam_qualification.is_none() {
        for (field, value) in captive_damage_fields(captor_class) {
            snapshot.at_mut(&format!("actor/{field}"))?.set(Value::Uint32(value))?;
        }
    }
    let mut root = state.properties.subtree("battle-heroes", "/base_root")?;
    let children = root.children_mut()?;
    children.retain(|node| node.name != "detached_hero_snapshots");
    children.push(Node::object("detached_hero_snapshots", vec![snapshot]));
    state.properties.replace_subtree("battle-heroes", "/base_root", root)?;
    let mut actor = target.clone();
    actor.path = format!("{DETACHED}/0");
    actor.actor_path = format!("{}/actor", actor.path);
    state.detached_actors.push(actor);
    state.input_context.detached_heroes = Some(vec![DetachedHero {
        guid: target.key.guid, roster_guid: target.key.guid, current_hp_bits: hp.to_bits(),
        max_hp_bits: max_hp.to_bits(), damage_received_percent_bits: None,
        stress_bits: stress.to_bits(), mask: target.formation_mask,
        release_death_flag: 0, resolve_result, affliction,
        runtime_buff_stride: STEAM_BUFF_STRIDE, runtime_buffs_hex: String::new(), runtime_dot_hex: String::new(),
    }]);
    Ok(())
}

fn prisoner_traits(state: &BattleState, game: &GameData, hero: &Actor) -> Result<(u32, u32), String> {
    let read = |field, supported: fn(&BattleState, &GameData, &str) -> bool| {
        let Value::String(id) = state.properties.value(&hero.document, &format!("{}/{field}", hero.path))? else {
            return Err(format!("invalid prisoner {field}"));
        };
        if id.is_empty() {
            return Ok(0);
        }
        if state.input_context.steam_boss_rules && supported(state, game, id) {
            return Ok(dd_data::dson013::hash(id));
        }
        Err(format!("无法预测: 被关押英雄 {} 带有未对齐的决心状态 {id}。", hero.class))
    };
    Ok((
        read("virtue_type_id", crate::resolve::supports_virtue)?,
        read("affliction_type_id", crate::resolve::steam_affliction)?,
    ))
}

fn prisoner_overstressed_at_capture(state: &BattleState, game: &GameData, hero: &Actor) -> Result<bool, String> {
    if state.steam_qualification.is_none() {
        return Ok(false);
    }
    // Capture tests the captive's recorded virtue and affliction IDs.
    let (virtue, affliction) = prisoner_traits(state, game, hero)?;
    Ok(virtue != 0 || affliction != 0)
}

fn actor_family(class: &str) -> &str {
    class.rsplit_once('_').map_or(class, |(family, _)| family)
}

fn class_hp(state: &BattleState, game: &GameData, class: &Blueprint) -> Result<f32, String> {
    if state.input_context.steam_boss_rules && game.overlay.is_new_game_plus {
        let doc = game.monster_document_ref(&class.id)?;
        let stats = doc.records_keyed("stats").next().ok_or("missing captor stats")?;
        let hp = crate::native_number::darkest(dd_data::combat::text(stats, "hp")?)?;
        crate::monster_spawn::steam_scaled_hp(game, &doc, hp)
    } else {
        Ok(class.stats.hp as f32)
    }
}

fn switched_hp(
    state: &BattleState, game: &GameData, captor: &Actor, next: &Blueprint,
    reset: bool, restore_previous: bool, add_current: bool,
) -> Result<f32, String> {
    let old = state.hp(captor.key)?;
    let maximum = class_hp(state, game, next)?;
    let mut hp = if reset { maximum } else { maximum.min(old) };
    if restore_previous {
        hp = state.properties.float(&captor.document, &format!("{}/previous_monster_class_hp", captor.path))?;
    }
    if add_current && old > 0.0 {
        hp += old;
    }
    Ok(hp)
}

fn install_captor_class(
    state: &mut BattleState, game: &GameData, captor: &Actor, next: Arc<Blueprint>, hp: f32,
) -> Result<(), String> {
    let old_hp = state.hp(captor.key)?;
    let prior_stealth = crate::conditional_buffs::prior_stealth(state, captor)?;
    crate::buffs::remove_matching(state, captor, |row| {
        let Value::Uint32(stat) = *row.at("stat_type")?.value()? else {
            return Err("invalid captor Buff stat type".into());
        };
        // 4849f0 uses the original 75820 registration's status bit.
        // Both captor flags also clear stress DOT and stealth.
        if stat >= 102 {
            return Err("无法预测: unregistered captor Buff stat during class switch".into());
        }
        let status = matches!(stat, 0 | 1 | 4 | 5 | 31 | 34..=36 | 38 | 43 | 88);
        Ok(!status || matches!(stat, 34 | 43))
    })?;
    let mut body = state.properties.subtree(&captor.document, &captor.path)?;
    body.at_mut("monster_class")?.set(Value::String(next.id.clone()))?;
    body.at_mut("actor/name")?.set(Value::String(crate::native_localization::monster_name(state, game, &next.id)?))?;
    body.at_mut("actor/current_hp")?.set(float(hp))?;
    body.at_mut("actor/performing_turn")?.set(Value::Uint32(0))?;
    body.at_mut("actor/current_mode_id")?.set(Value::Uint32(0))?;
    let brain = body.at_mut("monster_brain")?;
    crate::monster_spawn::initialize_cooldowns(brain, &next.skills)?;
    let children = body.children_mut()?;
    children.retain(|node| node.name != "captor_full" && node.name != "previous_monster_class_hp");
    let brain = children.iter().position(|field| field.name == "monster_brain")
        .ok_or("captor class switch lacks MonsterBrain")?;
    children.insert(brain, Node::primitive("previous_monster_class_hp", float(old_hp)));
    state.properties.replace_subtree(&captor.document, &captor.path, body)?;
    let actor = Arc::make_mut(&mut state.actors).iter_mut().find(|actor| actor.key == captor.key)
        .ok_or("captor missing during class switch")?;
    actor.class = next.id.clone();
    actor.definition = next;
    actor.death_wildfire_spread = Some(false);
    let actor = actor.clone();
    state.input_context.changed_monster_classes.insert(captor.key);
    crate::hp_reaction011::cleanup_actor_with_prior_stealth(state, game, &actor, prior_stealth)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct DetachedHero {
    pub(crate) guid: u32,
    pub(crate) roster_guid: u32,
    pub(crate) current_hp_bits: u32,
    pub(crate) max_hp_bits: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) damage_received_percent_bits: Option<u32>,
    pub(crate) stress_bits: u32,
    pub(crate) mask: u32,
    pub(crate) release_death_flag: u8,
    pub(crate) resolve_result: u32,
    pub(crate) affliction: u32,
    #[serde(default = "development_buff_stride", skip_serializing_if = "is_development_buff_stride")]
    pub(crate) runtime_buff_stride: usize,
    pub(crate) runtime_buffs_hex: String,
    pub(crate) runtime_dot_hex: String,
}

const DEVELOPMENT_BUFF_STRIDE: usize = 0x1d8;
pub(crate) const STEAM_BUFF_STRIDE: usize = 0x418;

fn development_buff_stride() -> usize {
    DEVELOPMENT_BUFF_STRIDE
}

fn is_development_buff_stride(stride: &usize) -> bool {
    *stride == DEVELOPMENT_BUFF_STRIDE
}

const DETACHED: &str = "/base_root/detached_hero_snapshots";

pub(crate) fn attach_detached(state: &mut BattleState, rows: Vec<DetachedHero>, definitions: Vec<crate::profile_support::Hero>) -> Result<(), String> {
    if rows.len() > 4 || state.properties.children("battle-heroes", DETACHED).unwrap_or_default().len() != rows.len() {
        return Err("detached hero runtime and serializer count differ".into());
    }
    for (index, row) in rows.iter().enumerate() {
        let path = format!("{DETACHED}/{index}");
        if row.guid != row.roster_guid || row.guid == 0
            || rows[..index].iter().any(|previous| previous.guid == row.guid)
            || state.actors.iter().any(|actor| actor.key.guid == row.guid)
            || !f32::from_bits(row.max_hp_bits).is_finite() || f32::from_bits(row.max_hp_bits) <= 0.0
            || row.damage_received_percent_bits.is_some_and(|bits| !f32::from_bits(bits).is_finite())
            || !f32::from_bits(row.current_hp_bits).is_finite() || !f32::from_bits(row.stress_bits).is_finite()
            || state.properties.float("battle-heroes", &format!("{path}/actor/current_hp"))?.to_bits() != row.current_hp_bits
            || state.properties.float("battle-heroes", &format!("{path}/m_Stress"))?.to_bits() != row.stress_bits
            || !row.runtime_buffs_hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !row.runtime_dot_hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !matches!(row.runtime_buff_stride, DEVELOPMENT_BUFF_STRIDE | STEAM_BUFF_STRIDE)
            || row.runtime_buffs_hex.len() % (row.runtime_buff_stride * 2) != 0
            || row.runtime_dot_hex.len() % (40 * 2) != 0
        {
            return Err("detached hero runtime and serializer data differ".into());
        }
    }
    if rows.len() != definitions.len() {
        return Err("detached hero definitions and runtime count differ".into());
    }
    state.detached_actors = rows.iter().zip(definitions).enumerate().map(|(index, (row, hero))| {
        let path = format!("{DETACHED}/{index}");
        Actor {
            key: ActorKey { side: Side::Heroes, guid: row.guid },
            class: hero.class.clone(), formation_mask: row.mask, immobilized: None,
            skip_combined_burn: None,
            death_wildfire_spread: None,
            actor_path: format!("{path}/actor"), path, document: "battle-heroes".into(),
            hero_skill_rank_override: Some(0), definition: Arc::new(hero.definition.clone()),
            hero: Some(Arc::new(hero)),
        }
    }).collect();
    state.input_context.detached_heroes = Some(rows);
    Ok(())
}

fn damage_detached(
    state: &mut BattleState, game: &GameData, captor: &Actor, guid: u32, fraction: f32,
    door_entries: &mut Vec<crate::death_door::Entered>,
) -> Result<bool, String> {
    let Some(rows) = &state.input_context.detached_heroes else { return Ok(false) };
    let (index, row) = rows.iter().enumerate().find(|(_, row)| row.roster_guid == guid)
        .ok_or("full captor lacks its detached hero input")?;
    let hero = state.detached_actors.get(index).filter(|hero| hero.key.guid == guid)
        .ok_or("full captor lacks its detached hero")?;
    if state.steam_qualification.is_some() {
        let raw = f32::from_bits(row.max_hp_bits) * fraction;
        door_entries.extend(apply_steam_detached_damage(state, game, captor, guid, raw, false)?);
        return Ok(true);
    }
    let path = format!("{DETACHED}/{index}/actor");
    // The native +190 callback uses the aggregated stat 28 multiplier before
    // rounding. The captured ordered runtime vector proves its absence here.
    let has_damage_multiplier = row.runtime_buffs_hex.as_bytes().chunks_exact(row.runtime_buff_stride * 2)
        .any(|buff| buff[16..24].eq_ignore_ascii_case(b"1c000000"));
    if !fraction.is_finite() || fraction <= 0.0 || !row.runtime_dot_hex.is_empty()
        || row.release_death_flag != 0 || has_damage_multiplier
        || prisoner_traits(state, game, hero)? != (row.resolve_result, row.affliction)
        || state.properties.value("battle-heroes", &format!("{path}/health_damage_blocks"))? != &Value::Uint32(0)
    {
        return Err("无法预测: alternate detached prisoner damage callback".into());
    }
    for (field, expected) in captive_damage_fields(&captor.class) {
        if state.properties.value("battle-heroes", &format!("{path}/{field}"))? != &Value::Uint32(expected) {
            return Err("无法预测: detached prisoner damage source transition".into());
        }
    }
    let after = f32::from_bits(row.current_hp_bits) - (f32::from_bits(row.max_hp_bits) * fraction).round();
    if after <= 0.0 {
        release_detached_from_living_captor(state, game, captor, guid)?;
        return Ok(true);
    }
    state.rng.draw("Rules", "detached captor per-turn damage chance", Call::Uniform)?;
    state.properties.set("battle-heroes", &format!("{path}/current_hp"), float(after))?;
    if let Some(rows) = &mut state.input_context.detached_heroes {
        rows[index].current_hp_bits = after.to_bits();
    }
    Ok(true)
}

fn captive_damage_fields(class: &str) -> [(&str, u32); 3] {
    [
        ("damage_source_data", dd_data::dson013::hash(class)),
        ("damage_source_type", 5),
        ("damage_type", 8),
    ]
}

/// 5fc477 intercepts native damage kind 19 in the two occupied classes.
/// 60a758 passes the pre-decay burn count; 483743 multiplies on the Hero.
pub(crate) fn redirect_captor_burn(
    state: &mut BattleState, game: &GameData, captor: &Actor, stacks: i32,
) -> Result<bool, String> {
    if !matches!(captor.definition.mechanics.family.as_str(), "cauldron_full" | "pyre_full") {
        return Ok(false);
    }
    let path = |field| format!("{}/captor_full/{field}", captor.path);
    let Value::Uint32(guid) = *state.properties.value(&captor.document, &path("prisoner_hero_roster_guid"))? else {
        return Err("captor prisoner identity type".into());
    };
    if state.properties.value(&captor.document, &path("did_remove_hero_from_party"))? != &Value::Bool(true) {
        return Err("无法预测: redirected captor burn without a detached prisoner".into());
    }
    if let Some(entry) = apply_steam_detached_damage(state, game, captor, guid, stacks as f32, true)? {
        crate::death_door::apply_pressure_in_party(state, game, None, &entry, false)?;
    }
    let hero = state.detached_actors.iter().find(|hero| hero.key.guid == guid)
        .ok_or("full captor lacks its detached Hero")?;
    // The special burn receipt schedules 602402 after ApplyHealthDamage.
    if crate::lifecycle::hero_is_dead(state, hero)? || state.hp(hero.key)? == 0.0 {
        release_detached_from_living_captor(state, game, captor, guid)?;
    }
    Ok(true)
}

fn apply_steam_detached_damage(
    state: &mut BattleState, game: &GameData, captor: &Actor, guid: u32, raw: f32,
    redirected_burn: bool,
) -> Result<Option<crate::death_door::Entered>, String> {
    let rows = state.input_context.detached_heroes.as_ref().ok_or("missing detached prisoner damage inputs")?;
    let (index, row) = rows.iter().enumerate().find(|(_, row)| row.roster_guid == guid)
        .ok_or("full captor lacks its detached Hero input")?;
    let hero = state.detached_actors.get(index).filter(|hero| hero.key.guid == guid)
        .ok_or("full captor lacks its detached Hero")?.clone();
    let before = state.hp(hero.key)?;
    let dead = crate::lifecycle::hero_is_dead(state, &hero)?;
    if !raw.is_finite() || raw < 0.0 || before.to_bits() != row.current_hp_bits
        || row.release_death_flag != 0
        || !dead && prisoner_traits(state, game, &hero)? != (row.resolve_result, row.affliction)
    {
        return Err("无法预测: detached Hero damage input differs from the current battle".into());
    }
    // Both captor damage callers skip an existing zero-HP Hero. The
    // release check runs later, on the phase 38 or redirected-burn queue.
    if before == 0.0 || raw == 0.0 {
        return Ok(None);
    }
    let live_factor = row.damage_received_percent_bits.map(|bits| 1.0 + f32::from_bits(bits));
    let factor = if dead {
        // 483805 records positive incoming captive damage even for a dead
        // recipient, before 483835 checks death and skips the HP change.
        live_factor.ok_or("无法预测: dead captive lacks the native damage factor")?
    } else {
        let factor = Resolver::new(game)?.dot_damage_factor(state, &hero)?;
        if let Some(native) = live_factor {
            if native.to_bits() != factor.to_bits() {
                return Err("无法预测: detached Hero damage factor differs from Steam cache".into());
            }
        } else if row.runtime_buffs_hex.as_bytes().chunks_exact(row.runtime_buff_stride * 2)
            .any(|buff| buff[16..24].eq_ignore_ascii_case(b"1c000000"))
        {
            return Err("无法预测: archived detached Hero lacks the native damage factor".into());
        }
        factor
    };
    if row.runtime_buff_stride == STEAM_BUFF_STRIDE
        && row.runtime_buffs_hex.as_bytes().chunks_exact(STEAM_BUFF_STRIDE * 2).any(|buff| {
            buff[0x3b8 * 2..0x3c0 * 2] != buff[0x3c0 * 2..0x3c8 * 2]
        })
    {
        return Err("无法预测: detached Hero has an unaligned damage effect callback".into());
    }
    let damage = (raw * factor).round();
    if !damage.is_finite() {
        return Err("无法预测: nonfinite detached Hero damage".into());
    }
    let mut entry = None;
    if damage > 0.0 {
        for (field, value) in captive_damage_fields(&captor.class) {
            state.properties.set(&hero.document, &format!("{}/{field}", hero.actor_path), Value::Uint32(value))?;
        }
    }
    if damage > 0.0 && !dead {
        let after = before - damage;
        if after <= 0.0 {
            let plan = crate::death_door::plan_entry(state, game, &hero)?;
            entry = Some(crate::death_door::commit_entry(state, game, &plan)?);
        } else {
            state.properties.set(&hero.document, &format!("{}/current_hp", hero.actor_path), float(after))?;
        }
        crate::hp_reaction011::after_damage(state, game, &hero, before, true)?;
        let hp = state.hp(hero.key)?;
        state.input_context.detached_heroes.as_mut().ok_or("missing detached prisoner after damage")?[index]
            .current_hp_bits = hp.to_bits();
    }
    if redirected_burn && raw > 0.0 {
        // 5fc7bc samples after the HP callbacks and before the release
        // check. Per-turn upkeep has a separate bark pass in phase 38.
        state.rng.draw("Rules", "captor prisoner bark after redirected burn", Call::Uniform)?;
    }
    Ok(entry)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetachedRelease {
    PrisonerState,
    CaptorDeath,
    LinkedDeath,
}

fn release_detached_from_living_captor(state: &mut BattleState, game: &GameData, captor: &Actor, guid: u32) -> Result<(), String> {
    release_detached(state, game, captor, guid, DetachedRelease::PrisonerState)
}

fn release_detached(
    state: &mut BattleState, game: &GameData, captor: &Actor, guid: u32, cause: DetachedRelease,
) -> Result<(), String> {
    let full = captor.definition.mechanics.boss.full.as_ref().ok_or("detached captor definition absent")?;
    let [hero] = state.detached_actors.as_slice() else {
        return Err("无法预测: simultaneous captor release".into());
    };
    let steam = state.steam_qualification.is_some();
    let dead = steam && crate::lifecycle::hero_is_dead(state, hero)?;
    let living_captor = cause == DetachedRelease::PrisonerState;
    let enabled = if living_captor {
        dead || full.release_on_door
    } else {
        full.release_on_death && full.switch_on_death
    };
    if !enabled
        || !full.effects.is_empty() || hero.key.guid != guid
        || state.party.heroes.len() >= 4
        || (!captor.class.starts_with("cauldron_full_")
            && !(state.input_context.steam_boss_rules && captor.class.starts_with("pyre_full_")))
        || state.queue.iter().any(|slot| slot.actor == Some(hero.key))
    {
        return Err("无法预测: alternate detached prisoner release".into());
    }
    let hero = hero.clone();
    let mut order = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes)
        .map(|actor| actor.key).collect::<Vec<_>>();
    // Reinsert the original Actor identity before remapping the party's
    // serializer paths and ranks.
    Arc::make_mut(&mut state.actors).insert(order.len(), hero.clone());
    if living_captor && !steam {
        // Old replay boundaries carry the original Hero skill context.
        let skill = hero.definition.skills.first().ok_or("detached Hero skill context absent")?;
        let entry = crate::death_door::plan_entry(state, game, &hero)?;
        let entered = crate::death_door::commit_entry(state, game, &entry)?;
        crate::death_door::apply_pressure_in_party(state, game, Some(skill), &entered, false)?;
    }

    let mut root = state.properties.subtree("battle-heroes", "/base_root")?;
    let mut snapshot = root.at("detached_hero_snapshots/0")?.clone();
    snapshot.name = order.len().to_string();
    root.at_mut("hero_snapshots")?.children_mut()?.push(snapshot);
    root.children_mut()?.retain(|node| node.name != "detached_hero_snapshots");
    state.properties.replace_subtree("battle-heroes", "/base_root", root)?;
    order.insert(0, hero.key);
    crate::movement::restore_released_hero_order(state, &order, hero.key, dead)?;
    state.detached_actors.clear();
    state.input_context.detached_heroes = Some(Vec::new());

    let next = crate::prepared_data::monster(game, &full.empty)?;
    if next.size != captor.definition.size || next.mechanics.boss.empty.is_none() {
        return Err("invalid empty captor for return from Death's Door".into());
    }
    if steam {
        match cause {
            DetachedRelease::LinkedDeath => {
                // The native life-link marker makes SetClass preserve the
                // captor's occupied-class HP. 5a7896/5b6b94 then zero it.
                let hp = state.hp(captor.key)?;
                install_captor_class(state, game, captor, next, hp)?;
                state.properties.set(
                    &captor.document, &format!("{}/current_hp", captor.actor_path), float(0.0),
                )?;
                return Ok(());
            }
            DetachedRelease::PrisonerState => {
                let hp = switched_hp(state, game, captor, &next, full.reset_hp, full.previous_hp, full.add_hp)?;
                install_captor_class(state, game, captor, next, hp)?;
                if crate::resolve::has_pending_resolves(state) {
                    let effects = crate::resolve::prepare_timeline(state, game)?;
                    crate::resolve::finish_timeline_with(state, game, None, effects)?;
                }
                return Ok(());
            }
            DetachedRelease::CaptorDeath => {}
        }
    }
    let previous_hp = state.properties.float(&captor.document, &format!("{}/previous_monster_class_hp", captor.path))?;
    let full_hp = state.hp(captor.key)?;
    let mut body = state.properties.subtree(&captor.document, &captor.path)?;
    body.at_mut("monster_class")?.set(Value::String(full.empty.clone()))?;
    body.at_mut("actor/name")?.set(Value::String(crate::native_localization::monster_name(state, game, &full.empty)?))?;
    let maximum = class_hp(state, game, &next)?;
    let restored_hp = if state.input_context.steam_boss_rules && full.add_hp && full.previous_hp {
        // The saved previous form retains overkill. Only its positive HP
        // can be credited back to the empty form.
        (previous_hp + full_hp.max(0.0)).min(maximum)
    } else if state.input_context.steam_boss_rules && full.reset_hp && !full.previous_hp {
        maximum
    } else {
        previous_hp
    };
    body.at_mut("actor/current_hp")?.set(float(restored_hp))?;
    body.at_mut("previous_monster_class_hp")?.set(float(full_hp))?;
    body.children_mut()?.retain(|node| node.name != "captor_full");
    state.properties.replace_subtree(&captor.document, &captor.path, body)?;
    let actor = Arc::make_mut(&mut state.actors).iter_mut().find(|row| row.key == captor.key)
        .ok_or("captor missing after prisoner release")?;
    actor.class = full.empty.clone();
    actor.definition = next;
    if living_captor && state.input_context.steam_boss_rules && crate::resolve::has_pending_resolves(state) {
        let effects = crate::resolve::prepare_timeline(state, game)?;
        crate::resolve::finish_timeline_with(state, game, None, effects)?;
    }
    Ok(())
}

/// The Hag cauldron and the Fanatic pyre share one captor_full record shape:
/// release_on_death with a class switch, life-linked to their master. Only
/// their HP restoration differs, and release_detached reads that per class.
pub(crate) fn steam_death_release_captor(state: &BattleState, actor: &Actor) -> bool {
    state.input_context.steam_boss_rules
        && matches!(actor.definition.mechanics.family.as_str(), "cauldron_full" | "pyre_full")
        && actor.definition.mechanics.boss.full.as_ref()
            .is_some_and(|full| full.release_on_death && full.switch_on_death)
}

/// These original captors keep the same Actor identity when changing class.
pub(crate) fn steam_switching_captor(state: &BattleState, actor: &Actor) -> bool {
    state.input_context.steam_boss_rules
        && matches!(actor.definition.mechanics.family.as_str(),
            "cauldron_empty" | "cauldron_full" | "pyre_empty" | "pyre_full"
                | "drowned_anchor" | "drowned_anchored")
}

pub(crate) fn has_native_class_switch(state: &BattleState, captor: &Actor, monster: &serde_json::Value) -> bool {
    if !steam_switching_captor(state, captor) {
        return false;
    }
    let boss = &captor.definition.mechanics.boss;
    // Occupied classes record their captive. A released captor retains
    // the old form's HP; a newly spawned empty captor initializes it to zero.
    boss.full.is_some()
        && monster["prisoner_hero_roster_guid"].as_u64().is_some_and(|guid| guid != 0)
        || boss.empty.is_some()
            && monster["previous_monster_class_hp"].as_f64().is_some_and(|hp| hp != 0.0)
}

pub(crate) fn release_prisoner_on_captor_death(state: &mut BattleState, game: &GameData, captor: &Actor) -> Result<(), String> {
    let guid = detached_prisoner_id(state, captor)?;
    release_detached(state, game, captor, guid, DetachedRelease::CaptorDeath)
}

pub(crate) fn release_prisoner_on_linked_death(
    state: &mut BattleState, game: &GameData, captor: &Actor,
) -> Result<ActorKey, String> {
    let guid = detached_prisoner_id(state, captor)?;
    release_detached(state, game, captor, guid, DetachedRelease::LinkedDeath)?;
    Ok(ActorKey { side: Side::Heroes, guid })
}

fn detached_prisoner_id(state: &BattleState, captor: &Actor) -> Result<u32, String> {
    let Value::Uint32(guid) = *state.properties.value(
        &captor.document, &format!("{}/captor_full/prisoner_hero_roster_guid", captor.path),
    )? else {
        return Err("captor prisoner identity type".into());
    };
    Ok(guid)
}

pub fn upkeep(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    if state.steam_qualification.is_some() {
        let actors = state.actors.clone();
        let mut door_entries = Vec::new();
        for captor in actors.iter().filter(|actor| actor.definition.mechanics.boss.full.is_some()) {
            upkeep_captor(state, game, captor, &mut door_entries)?;
        }
        for entry in door_entries {
            crate::death_door::apply_pressure_in_party(state, game, None, &entry, false)?;
        }
        if crate::resolve::has_pending_resolves(state) {
            let effects = crate::resolve::prepare_timeline(state, game)?;
            crate::resolve::finish_timeline_with(state, game, None, effects)?;
        }
        return Ok(());
    }
    let Some(captor) = state
        .actors
        .iter()
        .find(|actor| actor.definition.mechanics.boss.full.is_some())
        .cloned()
    else {
        return Ok(());
    };
    upkeep_captor(state, game, &captor, &mut Vec::new())
}

fn upkeep_captor(
    state: &mut BattleState, game: &GameData, captor: &Actor,
    door_entries: &mut Vec<crate::death_door::Entered>,
) -> Result<(), String> {
    if state.hp(captor.key)? <= 0.0 {
        return Ok(());
    }
    let full = captor.definition.mechanics.boss.full.as_ref().unwrap();
    let Value::Uint32(guid) = *state.properties.value(
        &captor.document,
        &format!("{}/captor_full/prisoner_hero_roster_guid", captor.path),
    )?
    else {
        return Err("captor prisoner identity type".into());
    };
    if state.steam_qualification.is_some() && guid == 0 {
        return Err("无法预测: living full captor has no prisoner".into());
    }
    if state.input_context.newly_detached_prisoner.is_some_and(|key| key.guid == guid) {
        if state.input_context.steam_boss_rules {
            state.input_context.newly_detached_prisoner = None;
            if damage_detached(state, game, captor, guid, full.damage as f32, door_entries)? {
                return Ok(());
            }
            return Err("被关押英雄缺少本次行动的运行状态。".into());
        }
        // The prisoner was captured during this action and the pre-hit HP
        // bound confirms that the immediate damaging upkeep cannot release it.
        state.rng.draw("Rules", "detached captor per-turn damage chance", Call::Uniform)?;
        state.input_context.newly_detached_prisoner = None;
        return Ok(());
    }
    if state.input_context.detached_heroes.as_ref().is_some_and(|rows| rows.iter().any(|row| row.guid == guid))
        && full.stress == 0 && damage_detached(state, game, captor, guid, full.damage as f32, door_entries)? {
        return Ok(());
    }
    let target = state.actors.iter().find(|actor| actor.hero.is_some() && actor.key.guid == guid).cloned();
    if state.steam_qualification.is_some() && target.is_none()
        && state.input_context.fallen_attached_prisoners.contains(&guid)
        && attached_prisoner(state, captor)? == Some(guid)
    {
        // Phase 37 still finds this dead Hero in the Campaign roster.
        // ApplyStressDamage and the release effect both skip a dead target.
        return release_attached_alive_captor(state, game, captor, None);
    }
    let target = target.ok_or_else(|| format!("无法预测: missing original captive Hero {guid}"))?;
    if state.steam_qualification.is_some() {
        if full.damage != 0.0 {
            return Err("无法预测: attached prisoner damage callback".into());
        }
        let dead = crate::lifecycle::hero_is_dead(state, &target)?;
        if !dead && full.stress > 0 {
            let amount = Resolver::new(game)?.contextless_stress_from(state, captor, &target, full.stress as f32, "capture")?;
            crate::resolve::add_contextless_pressure(state, game, &target, amount)?;
        }
        if dead || full.release_on_door && crate::monster_life::at_deaths_door(state, &target)? {
            release_attached_alive_captor(state, game, captor, Some(&target))?;
        }
        return Ok(());
    }
    let owner = state
        .actors
        .iter()
        .find(|actor| {
            actor
                .definition
                .mechanics
                .boss
                .companion
                .as_ref()
                .is_some_and(|companion| companion.family == captor.definition.mechanics.family)
        })
        .ok_or("captor companion owner absent")?
        .clone();
    let companion = owner.definition.mechanics.boss.companion.as_ref().unwrap();
    let neutral = owner
        .definition
        .skills
        .first()
        .ok_or("companion context skill absent")?;
    if full.damage != 0.0 || full.stress <= 0 || companion.heal <= 0.0 {
        return Err("无法预测: alternate captor upkeep".into());
    }
    state
        .rng
        .draw("Rules", "captor per-turn stress effect", Call::Uniform)?;
    let resolver = Resolver::new(game)?;
    let amount =
        resolver.skill_stress_from(state, captor, &target, neutral, full.stress as f32, "capture")?;
    let path = format!("{}/m_Stress", target.path);
    let stress = state.properties.float(&target.document, &path)? + amount;
    if !stress.is_finite() || stress >= 100.0 {
        return Err("无法预测: captive stress reaches resolve".into());
    }
    state
        .properties
        .set(&target.document, &path, float(stress))?;
    let stats = resolver.monster_effect_healing(state, &owner, &owner, neutral, true, "companion")?;
    // Companion recovery still tests the native critical gate, using
    // HealSource 10 (zero critical chance).
    let amount = (stats.maximum_hp * companion.heal as f32).ceil() as i32;
    crate::healing::apply_monster_amount(
        state,
        game,
        &owner,
        stats,
        amount as f32,
        "captor companion healing",
    )?;
    Ok(())
}

enum CaptorRelease {
    Attached(Actor),
    Detached(u32),
}

/// Phase 38 walks the team's physical order, draws its bark chances, and
/// schedules the release and companion callbacks before the timeline drains.
pub(crate) fn settle_companions(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let actors = state.actors.clone();
    let mut pending = Vec::new();
    for actor in actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none()) {
        let boss = &actor.definition.mechanics.boss;
        if (boss.full.is_none() && boss.companion.is_none())
            || crate::monster_life::is_dead_for_death_reaction(state, actor)?
        {
            continue;
        }
        let release = if let Some(full) = &boss.full {
            let path = |field| format!("{}/captor_full/{field}", actor.path);
            let Value::Uint32(guid) = *state.properties.value(&actor.document, &path("prisoner_hero_roster_guid"))? else {
                return Err("captor prisoner identity type".into());
            };
            match state.properties.value(&actor.document, &path("did_remove_hero_from_party"))? {
                Value::Bool(true) => {
                    let target = state.detached_actors.iter().find(|hero| hero.key.guid == guid)
                        .ok_or("无法预测: missing detached prisoner for phase 38")?;
                    // 5ff520 schedules the release after the damage/pressure
                    // timeline from phase 37. A dead captive also returns to
                    // the party, where the next normal death scan removes it.
                    if crate::lifecycle::hero_is_dead(state, target)?
                        || full.release_on_door && state.hp(target.key)? == 0.0
                    {
                        Some(CaptorRelease::Detached(guid))
                    } else {
                        state.rng.draw("Rules", "captor prisoner per-turn bark", Call::Uniform)?;
                        None
                    }
                }
                Value::Bool(false) => {
                    let target = actors.iter().find(|hero| hero.hero.is_some() && hero.key.guid == guid)
                        .ok_or("无法预测: missing attached prisoner for captor release check")?;
                    let (virtue, affliction) = prisoner_traits(state, game, target)?;
                    let Value::Bool(was_overstressed) = *state.properties.value(
                        &actor.document, &path("was_prisoner_overstressed_when_captured"),
                    )? else {
                        return Err("captor prisoner decision flag type".into());
                    };
                    if full.stress > 0 && (virtue != 0 || full.release_on_affliction && !was_overstressed && affliction != 0) {
                        Some(CaptorRelease::Attached(target.clone()))
                    } else {
                        if !crate::lifecycle::hero_is_dead(state, target)? {
                            state.rng.draw("Rules", "captor prisoner per-turn bark", Call::Uniform)?;
                        }
                        None
                    }
                }
                _ => return Err("captor prisoner attachment flag type".into()),
            }
        } else {
            None
        };
        pending.push((actor, release));
    }
    for (actor, release) in pending {
        match release {
            Some(CaptorRelease::Attached(target)) => release_attached_alive_captor(state, game, actor, Some(&target))?,
            Some(CaptorRelease::Detached(guid)) => release_detached_from_living_captor(state, game, actor, guid)?,
            None => {}
        }
        if let Some(companion) = &actor.definition.mechanics.boss.companion {
            settle_companion(state, game, actor, companion)?;
        }
    }
    Ok(())
}

/// Companion healing removes Buffs from missing providers, then checks the first living
/// match in party order and heals the recipient once for that family.
fn settle_companion(
    state: &mut BattleState, game: &GameData, owner: &Actor, companion: &dd_data::special::Companion,
) -> Result<(), String> {
    let mut providers = Vec::new();
    for member in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters
        && actor.key != owner.key && actor.hero.is_none()
        && crate::monster_ai::matches_base_class(state, actor, &companion.family))
    {
        if !crate::monster_life::is_dead_for_death_reaction(state, member)? {
            providers.push(Value::Uint32(member.key.guid));
        }
    }
    crate::buffs::remove_status(state, game, owner, |row| {
        Ok(is_companion_row(row)
            && !providers.contains(row.at("sourcedata_number")?.value()?))
    })?;
    let Some(&Value::Uint32(provider)) = providers.first() else {
        return Ok(());
    };
    let existing = state.live_runtime_buffs.get(&owner.key)
        .is_some_and(|rows| rows.iter().any(|row| is_companion_row(row)
            && row.at("sourcedata_number").and_then(Node::value) == Ok(&Value::Uint32(provider))));
    if !existing && !companion.buffs.is_empty() {
        let count = format!("{}/buff_group_next_guid", owner.actor_path);
        let Value::Uint32(mut guid) = *state.properties.value(&owner.document, &count)? else {
            return Err("invalid companion Buff allocator".into());
        };
        let mut rows = Vec::new();
        for buff in &companion.buffs {
            rows.push(crate::skill_buffs::permanent_runtime_node(game, &buff.id, guid, COMPANION_SOURCE, provider)?);
            guid = guid.wrapping_add(1);
        }
        state.properties.set(&owner.document, &count, Value::Uint32(guid))?;
        state.live_runtime_buffs.entry(owner.key).or_default().extend(rows);
        crate::buffs::refresh_after_status_change(state, game, owner, false)?;
    }
    if companion.heal > 0.0 {
        let resolver = Resolver::new(game)?;
        let stats = resolver.companion_healing(state, owner)?;
        let amount = stats.maximum_hp * companion.heal as f32;
        crate::healing::apply_monster_amount(state, game, owner, stats, amount, "captor companion healing")?;
    }
    Ok(())
}

fn release_attached_alive_captor(
    state: &mut BattleState, game: &GameData, captor: &Actor, target: Option<&Actor>,
) -> Result<(), String> {
    let full = captor.definition.mechanics.boss.full.as_ref().ok_or("attached captor definition absent")?;
    let empty = crate::prepared_data::monster(game, &full.empty)?;
    if empty.size != captor.definition.size || empty.mechanics.boss.empty.is_none() {
        return Err("无法预测: invalid empty captor class for attached release".into());
    }
    if let Some(target) = target {
        attached_release_effects(state, game, full, target)?;
    }
    let hp = switched_hp(state, game, captor, &empty, full.reset_hp, full.previous_hp, full.add_hp)?;
    // The release flags leave the current initiative records alone.
    install_captor_class(state, game, captor, empty, hp)
}

fn attached_release_effects(
    state: &mut BattleState, game: &GameData, full: &dd_data::special::CaptorFull, target: &Actor,
) -> Result<(), String> {
    // 604326 skips released Heroes already dead. Each authored effect
    // uses the prisoner in both Actor slots, without a selected Skill.
    if crate::lifecycle::hero_is_dead(state, target)? {
        return Ok(());
    }
    for effect in &full.effects {
        if effect.name != "unimmobilize" {
            return Err("无法预测: unaligned attached prisoner release effect".into());
        }
        let roll = state.rng.draw("Rules", "captor release effect", Call::Uniform)?.parse::<f32>()?;
        captor_immobilization(state, game, &effect.name, target, target, roll)?;
    }
    Ok(())
}

fn captor_immobilization(
    state: &mut BattleState, game: &GameData, name: &str, source: &Actor, target: &Actor, roll: f32,
) -> Result<(), String> {
    let raw = game.effect_source(name)?;
    // The configured capture/release effect enters the ordinary Effect
    // callback. A captive with a resolved trait takes the Battle block check.
    crate::effects::trait_acceptance(state, game, raw, target, "Battle")?;
    let pending = Pending {
        resolved_chance: None, individual_roll: false,
        name: name.to_owned(), performer: source.key, target: target.key,
        roll, critical: false, critical_multiplier: None,
    };
    crate::effects::apply_immobilization(state, game, raw, None, &pending, source, target)?;
    Ok(())
}

pub(crate) fn attached_prisoner(state: &BattleState, captor: &Actor) -> Result<Option<u32>, String> {
    if captor.definition.mechanics.boss.full.is_none() {
        return Ok(None);
    }
    let path = |field| format!("{}/captor_full/{field}", captor.path);
    match state.properties.value(&captor.document, &path("did_remove_hero_from_party"))? {
        Value::Bool(true) => Ok(None),
        Value::Bool(false) => match state.properties.value(&captor.document, &path("prisoner_hero_roster_guid"))? {
            Value::Uint32(0) => Ok(None),
            Value::Uint32(guid) => Ok(Some(*guid)),
            _ => Err("invalid attached prisoner roster identity".into()),
        },
        _ => Err("invalid attached prisoner party flag".into()),
    }
}

pub(crate) fn remember_attached_prisoner_death(state: &mut BattleState, guid: u32) -> Result<(), String> {
    for captor in state.actors.iter() {
        if attached_prisoner(state, captor)? == Some(guid) {
            state.input_context.fallen_attached_prisoners.insert(guid);
            break;
        }
    }
    Ok(())
}

pub(crate) fn releases_attached_on_death(actor: &Actor) -> bool {
    actor.definition.mechanics.boss.full.as_ref().is_some_and(|full| {
        full.release_on_death && !full.switch_on_death
            && matches!(full.effects.as_slice(), [effect] if effect.name == "unimmobilize")
    })
}

pub fn release_on_death(state: &mut BattleState, game: &GameData, actor: &Actor) -> Result<bool, String> {
    let Some(full) = actor.definition.mechanics.boss.full.as_ref() else {
        return Ok(false);
    };
    if !releases_attached_on_death(actor) {
        return Err("无法预测: alternate captor death release".into());
    }
    if state.steam_qualification.is_some() {
        let prisoner = format!("{}/captor_full/prisoner_hero_roster_guid", actor.path);
        let Value::Uint32(guid) = *state.properties.value(&actor.document, &prisoner)? else {
            return Err("captor prisoner identity type".into());
        };
        if guid == 0 {
            return Ok(true);
        }
        if let Some(target) = state.actors.iter().find(|hero| hero.hero.is_some() && hero.key.guid == guid).cloned() {
            attached_release_effects(state, game, full, &target)?;
        } else if !state.input_context.fallen_attached_prisoners.contains(&guid)
            || attached_prisoner(state, actor)? != Some(guid)
        {
            return Err("无法预测: missing prisoner for attached captor release".into());
        }
        // 5febbd clears the occupied fields even when no effect landed.
        state.properties.set(&actor.document, &prisoner, Value::Uint32(0))?;
    } else {
        state.rng.draw("Rules", "captor release effect", Call::Uniform)?;
    }
    Ok(true)
}
