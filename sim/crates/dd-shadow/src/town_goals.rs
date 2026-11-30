//! Deterministic native quest-goal listeners. Stat-entry clocks stay unknown;
//! no timestamp or event record is synthesized to make a full audit pass.
use crate::{battle_state::BattleState, native_schema::Value};
use dd_data::combat::GameData;
use std::{collections::BTreeMap, sync::Arc};

const SOURCE: &str = "campaign/quest/quest.types.json";
const ROOT: &str = "/base_root/raid_instance/town_progression_goals";
#[derive(Debug, Clone, PartialEq)]
enum Definition {
    Battle,
    DeathsDoor,
    Trait { affliction: bool, virtue: bool },
}

fn definitions(game: &GameData) -> Result<Arc<BTreeMap<String, Definition>>, String> {
    game.overlay
        .cached("shadow006:town_goals", &[SOURCE.into()], || {
            let mut out = BTreeMap::new();
            for raw in game.overlay.read_shadow_quest_goals()? {
                let document: serde_json::Value =
                    serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
                for row in document["goals"]
                    .as_array()
                    .ok_or("无法预测: quest goal definitions missing")?
                {
                    let id = row["id"]
                        .as_str()
                        .ok_or("无法预测: quest goal definition ID")?;
                    if ![
                        "town_progression_trait",
                        "town_progression_deaths_door",
                        "town_progression_battle",
                    ]
                    .contains(&id)
                    {
                        continue;
                    }
                    let data = row["data"]
                        .as_object()
                        .ok_or("无法预测: town goal definition data")?;
                    data.get("amount")
                        .and_then(|v| v.as_u64())
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or("无法预测: town goal target amount")?;
                    let definition = match (id, row["type"].as_str()) {
                        ("town_progression_battle", Some("battle")) if data.len() == 2 => {
                            data.get("percentage")
                                .and_then(|v| v.as_f64())
                                .filter(|n| n.is_finite())
                                .ok_or("无法预测: town battle target percentage")?;
                            //5686c0 computes the target at raid start. The exact
                            //saved target is imported; completion never recomputes it.
                            Definition::Battle
                        }
                        ("town_progression_trait", Some("trait_applied")) if data.len() == 3 => {
                            Definition::Trait {
                                affliction: data
                                    .get("is_affliction")
                                    .and_then(|v| v.as_bool())
                                    .ok_or("无法预测: town goal affliction flag")?,
                                virtue: data
                                    .get("is_virtue")
                                    .and_then(|v| v.as_bool())
                                    .ok_or("无法预测: town goal virtue flag")?,
                            }
                        }
                        ("town_progression_deaths_door", Some("deaths_door"))
                            if data.len() == 1 =>
                        {
                            Definition::DeathsDoor
                        }
                        _ => return Err("无法预测: unaligned town goal definition".into()),
                    };
                    if out.get(id).is_some_and(|old| old != &definition) {
                        return Err("无法预测: conflicting enabled town goal definitions".into());
                    }
                    out.insert(id.to_string(), definition);
                }
            }
            Ok(out)
        })
}
pub(crate) fn prepare(game: &GameData) -> Result<(), String> {
    definitions(game).map(|_| ())
}

fn no_registered_listeners(state: &BattleState) -> Result<bool, String> {
    const RAID: &str = "persist.raid.json";
    const DEFAULT_GOALS: &str = "/base_root/raid_instance/use_default_progression_goals";
    // Steam 57c000 builds the town listener vector only when the quest
    // opts into default progression goals. The writer emits its members
    // under town_progression_goals (60d9b5-60da10).
    if state.steam_qualification.is_none()
        || !matches!(state.properties.value(RAID, DEFAULT_GOALS), Ok(Value::Bool(false)))
    {
        return Ok(false);
    }
    Ok(state.properties.subtree(RAID, ROOT)?.children()?.is_empty())
}

fn increment(state: &mut BattleState, id: &str, current: &str, target: &str) -> Result<(), String> {
    let path = format!("{ROOT}/{id}");
    let goal = state.properties.subtree("persist.raid.json", &path)?;
    if goal
        .children()?
        .iter()
        .map(|n| n.name.as_str())
        .collect::<Vec<_>>()
        != [current, target]
        || !matches!(goal.at(target)?.value()?, Value::Uint32(_))
    {
        return Err("无法预测: town goal saved structure/type".into());
    }
    let Value::Uint32(count) = goal.at(current)?.value()? else {
        return Err("无法预测: town goal counter type".into());
    };
    //5688cb/568c0a/5694bf use a32-bit inc: no target clamp.
    state.properties.set(
        "persist.raid.json",
        &format!("{path}/{current}"),
        Value::Uint32(count.wrapping_add(1)),
    )
}

pub(crate) fn battle_completed(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let id = "town_progression_battle";
    if no_registered_listeners(state)? { return Ok(()); }
    if definitions(game)?.get(id) != Some(&Definition::Battle) {
        return Err("无法预测: town battle listener definition missing".into());
    }
    //Factory5666ec selects Battle, not BattleRoom. Its predicate26b460
    //always returns true;5688b0 increments current after the event dispatch.
    increment(state, id, "current_battle_count", "target_battle_count")
}

pub(crate) fn trait_applied(
    state: &mut BattleState,
    game: &GameData,
    affliction: bool,
) -> Result<(), String> {
    let id = "town_progression_trait";
    if no_registered_listeners(state)? { return Ok(()); }
    //The original data registers this listener. Its saved object is required;
    //missing input cannot establish that the listener is unregistered.
    state
        .properties
        .subtree("persist.raid.json", &format!("{ROOT}/{id}"))?
        .children()?;
    let data = definitions(game)?;
    let Some(Definition::Trait {
        affliction: a,
        virtue: v,
    }) = data.get(id)
    else {
        return Err("无法预测: town trait listener definition missing".into());
    };
    //5693f0 requires a positive event, parameter type100 and its original
    //overstress kind. The two callers here both commit native value+1.
    if if affliction { *a } else { *v } {
        increment(state, id, "current_trait_count", "target_trait_count")?;
    }
    Ok(())
}

pub(crate) fn deaths_door(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let id = "town_progression_deaths_door";
    if no_registered_listeners(state)? { return Ok(()); }
    state
        .properties
        .subtree("persist.raid.json", &format!("{ROOT}/{id}"))?
        .children()?;
    if definitions(game)?.get(id) != Some(&Definition::DeathsDoor) {
        return Err("无法预测: town Death-door listener definition missing".into());
    }
    increment(
        state,
        id,
        "current_deaths_door_count",
        "target_deaths_door_count",
    )
}
