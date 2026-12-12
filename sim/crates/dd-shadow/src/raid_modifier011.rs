//! Steam quest modifiers are live, unsaved Buff source 32.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::{combat::GameData, dson013::hash};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::sync::Arc;

pub(crate) const SOURCE: u32 = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Context {
    selected: Option<Arc<Modifier>>,
    active: bool,
    wave: Option<Wave>,
}

#[derive(Debug, PartialEq, Eq)]
struct Modifier {
    hash: u32,
    threshold: Option<u32>,
    heroes: Vec<String>,
    monsters: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Wave {
    kills: u32,
    area_kills: u32,
    boss_only: bool,
    finished: bool,
    excluded_classes: Vec<u32>,
}

#[derive(Deserialize)]
struct Observed {
    selected: Option<u32>,
    active: Option<u32>,
    dirty: bool,
    wave: Option<Wave>,
}

impl Context {
    fn active_ids(&self, side: Side) -> &[String] {
        match self.selected.as_deref().filter(|_| self.active) {
            Some(modifier) => match side {
                Side::Heroes => &modifier.heroes,
                Side::Monsters => &modifier.monsters,
            },
            None => &[],
        }
    }

    fn should_activate(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|modifier| match modifier.threshold {
                None => true,
                Some(threshold) => self
                    .wave
                    .as_ref()
                    .is_some_and(|wave| wave.kills >= threshold),
            })
    }

    fn accepts_active_modifier(&self, active: Option<u32>) -> bool {
        let expected = self.selected.as_ref()
            .filter(|_| self.should_activate()).map(|modifier| modifier.hash);
        if active == expected {
            return true;
        }
        // Changing area schedules reevaluation. A kill
        // only advances the counters, so reaching the threshold in this
        // area can leave its previous modifier in effect until travel.
        active.is_none() && expected.is_some()
            && self.selected.as_ref().and_then(|modifier| modifier.threshold)
                .zip(self.wave.as_ref()).is_some_and(|(threshold, wave)| {
                    wave.kills.checked_sub(wave.area_kills).is_some_and(|entry| entry < threshold)
                })
    }
}

fn load_modifier(game: &GameData, wanted: u32) -> Result<Arc<Modifier>, String> {
    let definitions = dd_data::library::json_library_arc(
        &game.overlay,
        "campaign/quest/",
        ".quest.modifiers.json",
        "modifiers",
    )?;
    let mut rows = definitions.0.iter().filter(|(id, _)| hash(id) == wanted);
    let (_, row) = rows
        .next()
        .ok_or("无法预测: selected Steam quest modifier definition is unavailable")?;
    if rows.next().is_some() || !row.is_object() {
        return Err("无法预测: ambiguous Steam quest modifier definition".into());
    }
    let threshold = match row["condition_type"].as_str() {
        None | Some("always") => None,
        Some("wave_kill_count") => Some(
            row["condition_number_data"]
                .as_u64()
                .and_then(|number| u32::try_from(number).ok())
                .ok_or("invalid quest modifier kill threshold")?,
        ),
        _ => return Err("无法预测: unknown Steam quest modifier condition".into()),
    };
    let ids = |key: &str| -> Result<Vec<String>, String> {
        row[key]
            .as_array()
            .ok_or("missing quest modifier Buff list")?
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "invalid quest modifier Buff id".into())
            })
            .collect()
    };
    Ok(Arc::new(Modifier {
        hash: wanted,
        threshold,
        heroes: ids("hero_buffs")?,
        monsters: ids("monster_buffs")?,
    }))
}

pub(crate) fn import(
    state: &mut BattleState,
    game: &GameData,
    observed: &Json,
) -> Result<(), String> {
    let is_wave = state
        .properties
        .value("persist.raid.json", "/base_root/raid_instance/type")?
        == &Value::String("wave".into());
    let raw = observed.get("raid_modifier");
    if raw.is_none() && is_wave {
        return Err(
            "无法预测: wave battle capture lacks the native kill counter and modifier".into(),
        );
    }
    if let Some(raw) = raw {
        let capture: Observed =
            serde_json::from_value(raw.clone()).map_err(|error| error.to_string())?;
        if capture.dirty || is_wave != capture.wave.is_some() {
            return Err(
                "无法预测: Steam quest modifier capture is outside stable raid state".into(),
            );
        }
        if capture.selected.is_some() || capture.wave.is_some() {
            let context = Context {
                selected: capture
                    .selected
                    .map(|id| load_modifier(game, id))
                    .transpose()?,
                active: capture.active.is_some(),
                wave: capture.wave,
            };
            if !context.accepts_active_modifier(capture.active) {
                return Err("无法预测: active quest modifier differs from the original activation condition".into());
            }
            state.input_context.raid_modifier = Some(context);
        } else if capture.active.is_some() {
            return Err("无法预测: active quest modifier has no native selection".into());
        }
    }
    let actors = observed["actors"]
        .as_array()
        .ok_or("missing Steam actors")?
        .iter();
    let detached = observed["detached_heroes"].as_array().into_iter().flatten();
    let hag_captor = state.input_context.farm_wave.is_some() && state.actors.iter().any(|body| {
        body.key.side == Side::Monsters
            && matches!(body.definition.mechanics.family.as_str(), "cauldron_empty" | "cauldron_full")
    });
    for actor in actors.chain(detached) {
        let side = match actor["side"].as_u64() {
            Some(0) => Side::Heroes,
            Some(1) => Side::Monsters,
            _ => return Err("invalid quest modifier owner side".into()),
        };
        let guid = actor["guid"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("invalid quest modifier owner")?;
        let key = ActorKey { side, guid };
        let native_hero = actor["native_hero"] == true;
        // Native control moves the same Hero to the opposing party with its
        // existing quest Buffs. The ActorKey still follows its combat side.
        let modifier_side = if native_hero { Side::Heroes } else { Side::Monsters };
        let ids = state
            .input_context
            .raid_modifier
            .as_ref()
            .map_or(&[][..], |context| context.active_ids(modifier_side));
        let buffs = actor["buffs"]
            .as_array()
            .ok_or("missing Steam Buff rows")?;
        let rows = buffs.iter().filter(|row| row["source"] == SOURCE).collect::<Vec<_>>();
        // Some SetClass calls discard previous_monster_class after clearing
        // Buffs. Use the captured transition state for those bodies.
        if rows.len() != ids.len() {
            let monster = &actor["monster"];
            let replaced_class = side == Side::Monsters
                && (monster["previous_monster_class"].as_u64().is_some_and(|previous| previous != 0)
                    || state.actors.iter().any(|body| {
                        body.key == key && (crate::farm_wave::is_crystal(state, body)
                            || crate::captor011::has_native_class_switch(state, body, monster))
                    }));
            // Steam snapshots show both area-owned sources missing on the
            // prisoner and still absent after return to the party.
            let hag_prisoner = hag_captor && side == Side::Heroes && native_hero
                && !buffs.iter().any(|row| row["source"] == crate::farm_wave::LIGHT_SOURCE);
            if !rows.is_empty() || !(replaced_class || hag_prisoner) {
                return Err("无法预测: quest modifier needs all native owner Buffs".into());
            }
        }
        for (row, id) in rows.into_iter().zip(ids) {
            let guid = row["guid"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("invalid quest modifier Buff GUID")?;
            let node = build(game, id, guid)?;
            verify_live(row, &node)?;
            state.live_runtime_buffs.entry(key).or_default().push(node);
        }
    }
    Ok(())
}

fn build(game: &GameData, id: &str, guid: u32) -> Result<Node, String> {
    // 614b30 copies the original library entry and overwrites only source.
    let definition = game
        .buffs
        .get(id)
        .ok_or("quest modifier Buff definition absent")?;
    if !definition.is_object()
        || definition["rule_data"]["float"] != 0
        || definition["rule_data"]["string"] != ""
        || definition.as_object().unwrap().keys().any(|key| {
            ![
                "id",
                "stat_type",
                "stat_sub_type",
                "amount",
                "remove_if_not_active",
                "rule_type",
                "is_false_rule",
                "rule_data",
            ]
            .contains(&key.as_str())
        })
    {
        return Err("无法预测: alternate quest modifier Buff definition".into());
    }
    crate::skill_buffs::permanent_runtime_node(game, id, guid, SOURCE, 0)
}

fn verify_live(raw: &Json, node: &Node) -> Result<(), String> {
    if raw["saved"] != false {
        return Err("无法预测: quest modifier source unexpectedly serialized".into());
    }
    for field in node.children()? {
        let name = if field.name == "damageSourceType" {
            "damage_source_type"
        } else {
            &field.name
        };
        let value = &raw[name];
        let equal = match field.value()? {
            Value::Bool(flag) => value.as_bool() == Some(*flag),
            Value::Uint32(n) => value.as_u64() == Some(u64::from(*n)),
            Value::Int32(n) => value.as_i64() == Some(i64::from(*n)),
            Value::Float32 { bits, .. } => value
                .as_f64()
                .is_some_and(|n| (n as f32).to_bits() == *bits),
            Value::String(text) => value.as_str() == Some(text),
            _ => false,
        };
        if !equal {
            return Err(format!(
                "无法预测: original quest modifier Buff field differs ({name})"
            ));
        }
    }
    Ok(())
}

pub(crate) fn is_modifier_row(row: &Node) -> bool {
    row.at("source").and_then(Node::value) == Ok(&Value::Uint32(SOURCE))
}

pub(crate) fn clear_from_replaced_body(state: &mut BattleState, key: ActorKey) {
    if let Some(rows) = state.live_runtime_buffs.get_mut(&key) {
        // Death-class installation selects the non-status clear flag at
        // 5fec02. The predicate at 485d30 classifies every stock source32
        // stat here as non-status, without filtering by its source.
        rows.retain(|row| !is_modifier_row(row));
        if rows.is_empty() {
            state.live_runtime_buffs.remove(&key);
        }
    }
}

pub(crate) fn add_spawned(
    state: &mut BattleState,
    game: &GameData,
    key: ActorKey,
    actor: &mut Node,
) -> Result<(), String> {
    let Some(context) = state.input_context.raid_modifier.as_ref() else {
        return Ok(());
    };
    let rows = allocate(
        game,
        context.active_ids(key.side),
        actor.at_mut("buff_group_next_guid")?,
    )?;
    if !rows.is_empty() {
        state
            .live_runtime_buffs
            .entry(key)
            .or_default()
            .extend(rows);
    }
    Ok(())
}

fn allocate(game: &GameData, ids: &[String], counter: &mut Node) -> Result<Vec<Node>, String> {
    let Value::Uint32(first) = *counter.value()? else {
        return Err("invalid quest modifier Buff allocator".into());
    };
    let mut next = first;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.push(build(game, id, next)?);
        next = next
            .checked_add(1)
            .ok_or("quest modifier Buff GUID overflow")?;
    }
    if next != first {
        counter.set(Value::Uint32(next))?;
    }
    Ok(rows)
}

pub(crate) fn record_deaths(
    state: &mut BattleState,
    game: &GameData,
    actors: &[Actor],
    dead: &[ActorKey],
) -> Result<(), String> {
    let Some(context) = state.input_context.raid_modifier.as_mut() else {
        return Ok(());
    };
    let Some(wave) = context.wave.as_mut() else {
        return Ok(());
    };
    // 515770 checks the class's boss tag (intro only), summon-rank flag,
    // and the manager's excluded class list before incrementing both counts.
    for actor in actors
        .iter()
        .filter(|actor| dead.contains(&actor.key) && actor.hero.is_none())
    {
        if wave.excluded_classes.contains(&hash(&actor.class)) {
            continue;
        }
        let doc = game.monster_document_ref(&actor.class)?;
        let mut flags = doc
            .records_keyed("battle_modifier")
            .filter(|row| row.param("can_be_summon_rank").is_some());
        let summon_rank = match flags
            .next()
            .map(|row| dd_data::combat::text(row, "can_be_summon_rank"))
            .transpose()?
        {
            None | Some("False" | "false") => false,
            Some("True" | "true") => true,
            _ => return Err("invalid original summon-rank flag".into()),
        };
        if flags.next().is_some() {
            return Err("ambiguous original summon-rank flag".into());
        }
        if summon_rank {
            continue;
        }
        if wave.boss_only {
            if !doc
                .records_keyed("tag")
                .any(|row| dd_data::combat::text(row, "id") == Ok("boss"))
            {
                continue;
            }
        }
        wave.kills = wave.kills.wrapping_add(1);
        wave.area_kills = wave.area_kills.wrapping_add(1);
    }
    Ok(())
}

pub(crate) fn sync_farm_deaths(state: &mut BattleState, _game: &GameData) -> Result<(), String> {
    // Native 515770 updates WaveLogic once, including deaths followed by
    // a class change. The modifier reads those same counters (616320).
    let (kills, area_kills) = crate::farm_wave::death_counts(state)?;
    if let Some(wave) = state.input_context.raid_modifier.as_mut().and_then(|context| context.wave.as_mut()) {
        wave.kills = kills;
        wave.area_kills = area_kills;
    }
    Ok(())
}

pub(crate) fn ongoing_wave(state: &BattleState) -> bool {
    state
        .input_context
        .raid_modifier
        .as_ref()
        .and_then(|context| context.wave.as_ref())
        .is_some_and(|wave| !wave.finished)
}

pub(crate) fn checkpoint(state: &BattleState) -> Json {
    state
        .input_context
        .raid_modifier
        .as_ref()
        .map_or(Json::Null, |context| {
            json!({
                "selected": context.selected.as_ref().map(|modifier| modifier.hash),
                "active": context.active, "wave": context.wave,
            })
        })
}
