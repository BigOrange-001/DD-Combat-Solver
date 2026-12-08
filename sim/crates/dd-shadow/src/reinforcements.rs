//! Original stall formation selection (59986f -> 4bb730).
//! Selection is a component, not a spawned battle or a complete action.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, QueueSlot, Side},
    native_number,
    native_schema::Value,
    native_tree::Node,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Formation {
    pub source: String,
    pub source_sha256: String,
    pub source_line: u32,
    pub classes: Vec<String>,
    pub weight: f32,
    pub total_weight: f32,
    pub sample: f32,
    pub quest_length: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct GuidAllocation {
    pub guid: u32,
    pub roster_base: u32,
    pub offset_before: u32,
    pub offset_after: u32,
}

///589688 increments the battle offset, then5896af adds Campaign+58.
///56a71e saves that same Campaign member as roster/base_root/nextGuid.
/// The campaign base itself does not advance when a Monster is spawned.
pub fn allocate_monster_guid(state: &mut BattleState) -> Result<GuidAllocation, String> {
    if state.input_context.uncertain_resumed_monster_guid_base {
        return Err("无法预测: live Campaign GUID base after resuming battle was not captured".into());
    }
    let uint = |doc, path| match state.properties.value(doc, path)? {
        Value::Uint32(n) => Ok(*n),
        _ => Err("无法预测: original Monster GUID source type".to_string()),
    };
    let roster_base = uint("persist.roster.json", "/base_root/nextGuid")?;
    let path = "/base_root/battle/monster_actor_guid_offset";
    let offset_before = uint("battle-heroes", path)?;
    let offset_after = offset_before
        .checked_add(1)
        .ok_or("native Monster GUID offset overflow")?;
    let guid = roster_base
        .checked_add(offset_after)
        .ok_or("native Monster GUID overflow")?;
    if state
        .actors
        .iter()
        .any(|a| a.key.side == crate::battle_state::Side::Monsters && a.key.guid == guid)
    {
        return Err("无法预测: duplicate original Monster GUID allocation".into());
    }
    state
        .properties
        .set("battle-heroes", path, Value::Uint32(offset_after))?;
    Ok(GuidAllocation {
        guid,
        roster_base,
        offset_before,
        offset_after,
    })
}

pub(crate) fn store_enemies(state: &mut BattleState, enemies: Vec<(Actor, Node)>) -> Result<(), String> {
    store_enemy_rows(state, enemies, true)
}

pub(crate) fn store_enemies_at_current_ranks(
    state: &mut BattleState, enemies: Vec<(Actor, Node)>,
) -> Result<(), String> {
    store_enemy_rows(state, enemies, false)
}

fn store_enemy_rows(state: &mut BattleState, mut enemies: Vec<(Actor, Node)>, rerank: bool) -> Result<(), String> {
    if enemies.iter().map(|(a, _)| usize::from(a.definition.size)).sum::<usize>() > 4
        || state.steam_qualification.is_none()
            && enemies.iter().any(|(a, _)| a.definition.size == 0
                || !state.input_context.stop_at_settlement && a.definition.size != 1)
    {
        return Err("无法预测: ordinary summon party width/layout".into());
    }
    let path = "/base_root/battle/enemies";
    let mut group = state.properties.subtree("battle-heroes", path)?;
    group.children_mut()?.clear();
    let mut preceding = 0;
    for (index, (actor, row)) in enemies.iter_mut().enumerate() {
        row.name = index.to_string();
        let rank = ((1 << actor.definition.size) - 1) << preceding;
        preceding += actor.definition.size;
        if rerank && actor.formation_mask != rank && actor.hero.is_none() {
            for field in ["rounds_in_ranks", "check_round_ranks"] {
                row.at_mut(&format!("data/actor/{field}"))?
                    .set(Value::Uint32(0))?;
            }
        }
        if rerank {
            actor.formation_mask = rank;
        }
        if actor.hero.is_none() {
            if state.steam_qualification.is_some()
                && state.actors.iter().any(|before| before.key == actor.key && before.class != actor.class)
            {
                actor.death_wildfire_spread = Some(false);
            }
            actor.path = format!("{path}/{index}/data");
            actor.actor_path = format!("{}/actor", actor.path);
        }
        group.children_mut()?.push(row.clone());
    }
    state
        .properties
        .replace_subtree("battle-heroes", path, group)?;
    let mut actors = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .cloned()
        .collect::<Vec<_>>();
    actors.extend(enemies.into_iter().map(|(a, _)| a));
    let before = std::mem::replace(&mut state.actors, std::sync::Arc::new(actors));
    // SetClass replaces the skill table even when the battle GUID survives.
    // Let post-turn callbacks see the old action only while its class lives.
    if let Some((key, _)) = &state.input_context.active_monster_skill
        && let Some(prior) = before.iter().find(|actor| actor.key == *key)
        && state.actors.iter().any(|actor| actor.key == *key && actor.class != prior.class)
    {
        state.input_context.active_monster_skill = None;
    }
    if rerank {
        crate::movement::after_rerank(state, &before, Side::Monsters)?;
    }
    Ok(())
}

pub(crate) fn steam_spawn_row(state: &mut BattleState, game: &GameData, class: &str) -> Result<(Actor, Node), String> {
    let guid = allocate_monster_guid(state)?.guid;
    let row = crate::monster_spawn::steam_ordinary_spawn_node(state, game, class, guid)?;
    let definition = crate::prepared_data::monster(game, class)?;
    Ok((Actor {
        key: ActorKey { side: Side::Monsters, guid },
        class: class.into(),
        formation_mask: 0,
        document: "battle-heroes".into(),
        actor_path: String::new(),
        path: String::new(),
        hero_skill_rank_override: None,
        immobilized: Some(false),
        death_wildfire_spread: Some(false),
        skip_combined_burn: Some(false),
        hero: None,
        definition,
    }, row))
}

/// Construct the ranked wave before scheduling its settlement callback.
pub(crate) fn prepare_ranked_summon(
    state: &mut BattleState,
    game: &GameData,
    pending: &crate::effects::Pending,
) -> Result<(), String> {
    let effect = game.effect_source(&pending.name)?;
    let field = |name| dd_data::combat::text(effect, name);
    let count = field("summon_count")?.parse::<usize>().map_err(|error| error.to_string())?;
    let classes = &effect.param("summon_monsters").ok_or("summon class table absent")?.values;
    if !(2..=4).contains(&count) || field("summon_ranks")? != "1"
        || field("summon_chances")? != "1.0" || classes.len() != count
        || !classes.iter().all(|class| class.text == classes[0].text)
    {
        return Err("无法预测: ranked wave construction outside repeated front-rank summon".into());
    }
    if crate::native_number::darkest(field("chance")?)? > pending.roll {
        // Every candidate has the same class. Preserve the native draw for each slot.
        for _ in 0..count {
            state.rng.draw("Battle", "ranked wave candidate class", Call::Uniform)?;
        }
    }
    Ok(())
}

/// Add the skill's summoned class at the front of the enemy formation.
pub(crate) fn collector_call(state: &BattleState, actor: &Actor, skill: &dd_data::combat::Skill) -> bool {
    state.steam_qualification.is_some()
        && matches!(actor.class.as_str(), "collector_A" | "collector_B" | "collector_C")
        && matches!(skill.id.as_str(), "collect_call" | "collect_call_battle")
}

pub(crate) fn collector_head(state: &BattleState, actor: &Actor) -> bool {
    state.steam_qualification.is_some()
        && actor.definition.mechanics.life_link.as_deref() == Some("collector")
        && actor.class.rsplit_once('_').is_some_and(|(class, grade)|
            matches!(class, "collector_battle" | "collector_protect" | "collector_shaman")
                && matches!(grade, "A" | "B" | "C"))
}

pub(crate) fn steam_ectoplasm(state: &BattleState, actor: &Actor) -> bool {
    state.steam_qualification.is_some()
        && actor.class.rsplit_once('_').is_some_and(|(family, grade)| {
            matches!(grade, "A" | "B" | "C") && matches!(family, "ectoplasm" | "ectoplasm_large")
        })
}

pub(crate) fn ectoplasm_summon(state: &BattleState, actor: &Actor, skill: &dd_data::combat::Skill) -> bool {
    steam_ectoplasm(state, actor)
        && matches!((actor.definition.mechanics.family.as_str(), skill.id.as_str()),
            ("ectoplasm", "summon_slime" | "summon_big_slime")
            | ("ectoplasm_large", "summon_little_slime"))
}

pub(crate) fn corpse_bonus_summon(
    state: &BattleState, game: &GameData, actor: &Actor, skill: &dd_data::combat::Skill,
) -> Result<bool, String> {
    if !crate::initiative::supports_corpse_bonus(state, actor) { return Ok(false); }
    let Some(brain) = &actor.definition.mechanics.brain else { return Ok(false); };
    let [effect] = skill.effects.as_slice() else { return Ok(false); };
    if !brain.bonus_initiative_desires.iter().any(|d| d["data"]["combat_skill_id_override"] == skill.id) {
        return Ok(false);
    }
    let raw = game.effect_source(&effect.name)?;
    // Both values replace a corpse. True also prefers its previous class.
    if raw.param("summon_monsters").is_none()
        || raw.param("summon_rank_is_previous_monster_class").is_none()
    {
        return Ok(false);
    }
    crate::effects::flag(raw, "summon_rank_is_previous_monster_class")?;
    Ok(true)
}

/// A skill with no initiative roll leaves the actor out of this round's queue.
pub(crate) fn skill_summon(
    state: &mut BattleState, game: &GameData, skill: &dd_data::combat::Skill,
    pending: &crate::effects::Pending,
    spawn_effects: &mut Vec<crate::effects::Pending>,
) -> Result<crate::effects::Applied, String> {
    let effect = game.effect_source(&pending.name)?;
    let allowed = ["name", "target", "chance", "summon_count", "summon_can_spawn_loot",
        "summon_monsters", "summon_chances", "on_hit", "on_miss", "apply_once", "summon_does_roll_initiatives",
        "curio_result_type", "summon_ranks", "summon_rank_is_previous_monster_class"];
    let text = |field| dd_data::combat::text(effect, field);
    let summon_count = text("summon_count")?.parse::<usize>().map_err(|error| error.to_string())?;
    let cocoon_refill = state.input_context.boss_rules() && matches!(pending.name.as_str(),
        "Baron Refill Cocoons 1-3" | "Baron Refill Cocoons 2-3");
    let repeated_front = summon_count > 1 && summon_count <= 4
        && effect.param("summon_ranks").is_some() && text("summon_ranks")? == "1";
    let tentacle_wave = state.steam_qualification.is_some() && summon_count == 2
        && matches!(pending.name.as_str(), "SummonTentacle A" | "SummonTentacle B" | "SummonTentacle C" | "SummonTentacle E")
        && effect.param("summon_ranks").is_none()
        && effect.param("summon_rank_is_previous_monster_class").is_none()
        && effect.param("summon_does_roll_initiatives").is_none();
    let collector = state.actors.iter().find(|actor| actor.key == pending.performer)
        .and_then(|actor| actor.definition.skills.iter()
            .find(|skill| collector_call(state, actor, skill) && skill.effects.iter().any(|e| e.name == pending.name))
            .and_then(|_| actor.class.strip_prefix("collector_").map(str::to_owned)));
    let ectoplasm = state.actors.iter().find(|actor| actor.key == pending.performer)
        .is_some_and(|actor| ectoplasm_summon(state, actor, skill));
    let steam_hero = state.steam_qualification.is_some()
        && pending.performer.side == Side::Heroes;
    let general_summon = steam_hero || state.input_context.boss_rules()
        && (effect.param("summon_limits").is_some()
            || (summon_count > 1 && effect.param("summon_ranks").is_none())
            || effect.param("summon_ranks").is_some_and(|rank| rank.values.iter().any(|value| value.text.len() > 1)));
    if pending.performer != pending.target || (!steam_hero && pending.target.side != Side::Monsters)
        || text("target")? != "performer" || !(1..=4).contains(&summon_count)
        || (summon_count != 1 && !repeated_front && !tentacle_wave && !general_summon && !cocoon_refill)
        || effect.params.iter().any(|param| !allowed.contains(&param.name.as_str())
            && !((collector.is_some() || general_summon) && param.name == "summon_limits")
            && !(steam_hero && param.name == "queue")
            && !(cocoon_refill && ["set_monster_class_reset_scale", "queue"].contains(&param.name.as_str())))
    {
        return Err("无法预测: special skill summon flags or initiative".into());
    }
    let chance = crate::native_number::darkest(text("chance")?)?;
    let accepted = chance > pending.roll;
    if accepted && cocoon_refill {
        let class = if pending.name == "Baron Refill Cocoons 1-3" { "curtain_G" } else { "curtain_F" };
        let classes = &effect.param("summon_monsters").ok_or("Baron summon class table absent")?.values;
        if summon_count != 3 || classes.len() != summon_count || classes.iter().any(|entry| entry.text != class)
            || text("summon_ranks")? != "0" || text("summon_chances")? != "1.0"
            || crate::effects::flag(effect, "summon_can_spawn_loot")?
        {
            return Err("无法预测: alternate Baron cocoon refill".into());
        }
        for _ in 0..summon_count {
            state.rng.draw("Battle", "Baron cocoon refill selection", Call::Uniform)?;
            let mut actors = enemy_rows(state)?;
            if actors.iter().any(|(actor, _)| actor.hero.is_some() || actor.definition.size != 1) {
                return Err("无法预测: Baron refill party layout".into());
            }
            if actors.len() < 4 {
                actors.insert(0, skill_spawn(state, game, pending.performer, class, false)?);
                store_enemies(state, actors)?;
            }
        }
    } else if accepted && general_summon && !tentacle_wave {
        summon_many(state, game, pending.performer, effect, summon_count, spawn_effects)?;
    } else if accepted && tentacle_wave {
        let classes = &effect.param("summon_monsters").ok_or("summon class table absent")?.values;
        let [class] = classes.as_slice() else {
            return Err("无法预测: alternate Shambler tentacle class table".into());
        };
        let performer = state.actors.iter().find(|actor| actor.key == pending.performer)
            .ok_or("summon performer is absent")?;
        if performer.definition.mechanics.family != "shambler"
            || performer.class.strip_prefix("shambler_") != class.text.strip_prefix("shambler_tentacle_")
            || !class.text.starts_with("shambler_tentacle_")
            || native_number::darkest(text("summon_chances")?)? != 1.0
        {
            return Err("无法预测: alternate Shambler tentacle summon".into());
        }
        let definition = crate::prepared_data::monster(game, &class.text)?;
        if definition.size != 1 || definition.mechanics.life_link.is_some() {
            return Err("无法预测: alternate Shambler tentacle birth".into());
        }
        let loot = crate::effects::flag(effect, "summon_can_spawn_loot")?;
        for _ in 0..summon_count {
            let mut actors = enemy_rows(state)?;
            let width: usize = actors.iter().map(|(actor, _)| usize::from(actor.definition.size)).sum();
            // Native makes a class draw for the slot even when the party is full.
            state.rng.draw("Battle", "skill summon class selection", Call::Uniform)?;
            if !remove_one_summon_rank(state, game, &mut actors, false)? && width == 4 {
                continue;
            }
            let allocation = allocate_monster_guid(state)?;
            let mut row = crate::monster_spawn::steam_ordinary_spawn_node(state, game, &class.text, allocation.guid)?;
            row.at_mut("data/can_spawn_loot")?.set(Value::Bool(loot))?;
            actors.insert(0, (Actor {
                key: ActorKey { side: Side::Monsters, guid: allocation.guid },
                class: class.text.clone(), formation_mask: 0, immobilized: Some(false),
                skip_combined_burn: Some(false), death_wildfire_spread: Some(false),
                document: "persist.raid.json".into(),
                actor_path: String::new(), path: String::new(), hero_skill_rank_override: None,
                hero: None, definition: definition.clone(),
            }, row));
            store_enemies(state, actors)?;
        }
    } else if accepted {
        let classes = &effect.param("summon_monsters").ok_or("summon class table absent")?.values;
        let weights = &effect.param("summon_chances").ok_or("summon class weights absent")?.values;
        let repeated_class = repeated_front && weights.len() == 1 && !classes.is_empty()
            && classes.iter().all(|class| class.text == classes[0].text);
        if classes.is_empty() || (classes.len() != weights.len() && !repeated_class) {
            return Err("invalid summon class distribution".into());
        }
        let mut actors = enemy_rows(state)?;
        let limits = if let Some(grade) = collector.as_deref() {
            let limits = &effect.param("summon_limits").ok_or("missing Collector summon limits")?.values;
            if summon_count != 1 || limits.len() != classes.len()
                || effect.param("summon_ranks").is_some()
                || effect.param("summon_rank_is_previous_monster_class").is_some()
                || effect.param("summon_does_roll_initiatives").is_some()
                || classes.iter().any(|class| !class.text.rsplit_once('_').is_some_and(|(name, level)|
                    matches!(name, "collector_battle" | "collector_protect" | "collector_shaman") && level == grade))
            {
                return Err("无法预测: alternate Collector summon definition".into());
            }
            Some(limits.iter().map(|limit| limit.text.parse::<usize>().map_err(|err| err.to_string()))
                .collect::<Result<Vec<_>, _>>()?)
        } else {
            None
        };
        let mut cumulative = Vec::new();
        let mut total = 0.0;
        for (index, (class, weight)) in classes.iter().zip(weights).enumerate() {
            if let Some(limits) = &limits {
                let mut count = 0;
                for (member, _) in &actors {
                    if member.class == class.text && state.hp(member.key)? > 0.0 { count += 1; }
                }
                if count >= limits[index] { continue; }
            }
            let weight = crate::native_number::darkest(&weight.text)?;
            if weight <= 0.0 { return Err("invalid summon class weight".into()); }
            total += weight;
            cumulative.push((total, &class.text));
        }
        if collector.is_some() && cumulative.is_empty() {
            return Ok(crate::effects::Applied { name: pending.name.clone(), target: pending.target,
                cached_roll: pending.roll, threshold: chance, accepted: false,
                stress_before: None, stress_after: None, buff: None });
        }
        let explicit_rank = effect.param("summon_ranks");
        let previous_rank = effect.param("summon_rank_is_previous_monster_class");
        let prior_class = if previous_rank.is_some() {
            actors.iter().find(|(actor, _)| actor.class.starts_with("corpse_"))
                .map(|(_, row)| row.at("data/previous_monster_class").and_then(|node| node.value()).cloned())
                .transpose()?
        } else { None };
        let replaced_rank = if previous_rank.is_some() {
            actors.iter().position(|(actor, _)| actor.class.starts_with("corpse_"))
        } else { None };
        let insertion = if repeated_front {
            0
        } else if explicit_rank.is_some() || previous_rank.is_some() {
            let rank = if let Some(ranks) = explicit_rank {
                let [rank] = ranks.values.as_slice() else {
                    return Err("无法预测: multiple explicit summon ranks".into());
                };
                let rank = rank.text.parse::<usize>().map_err(|error| error.to_string())?;
                let occupied: usize = actors.iter().map(|(a, _)| usize::from(a.definition.size)).sum();
                if rank != occupied + 1 {
                    return Err("无法预测: explicit summon rank is not at party end".into());
                }
                actors.len()
            } else {
                replaced_rank.unwrap_or(0)
            };
            rank
        } else { 0 };
        let roll = state.rng.draw("Battle", "skill summon class selection", Call::Uniform)?
            .parse::<f32>().map_err(|error| error.to_string())? * total;
        let previous = if previous_rank.is_some()
            && crate::effects::flag(effect, "summon_rank_is_previous_monster_class")? {
            // The weighted draw still runs. When the replaced Corpse remembers
            // its class, the native summon restores it independently of the
            // fallback summon table (including its original difficulty).
            match prior_class {
                Some(Value::Uint32(hash)) if hash != 0 => game.monster_ids()
                    .find(|class| dd_data::dson013::hash(class) == hash),
                _ => None,
            }
        } else { None };
        let class = previous.or_else(|| cumulative.into_iter().find(|(bound, _)| *bound > roll).map(|(_, class)| class))
            .ok_or("summon draw outside class distribution")?;
        if repeated_front {
            let width: usize = actors.iter().map(|(actor, _)| usize::from(actor.definition.size)).sum();
            let size = usize::from(crate::prepared_data::monster(game, class)?.size);
            let room = (4usize.saturating_sub(width)) / size.max(1);
            if room > 1 {
                return Err("无法预测: more than one available slot for ranked wave summon".into());
            }
            if room == 0 {
                return Ok(crate::effects::Applied { name: pending.name.clone(), target: pending.target,
                    cached_roll: pending.roll, threshold: chance, accepted: false,
                    stress_before: None, stress_after: None, buff: None });
            }
        }
        let mut removed = false;
        if explicit_rank.is_none() {
            removed = remove_one_summon_rank(state, game, &mut actors, previous_rank.is_some())?;
            if collector.is_some() && !removed
                && actors.iter().map(|(actor, _)| usize::from(actor.definition.size)).sum::<usize>() >= 4
            {
                return Ok(crate::effects::Applied { name: pending.name.clone(), target: pending.target,
                    cached_roll: pending.roll, threshold: chance, accepted: false,
                    stress_before: None, stress_after: None, buff: None });
            }
        }
        let definition = crate::prepared_data::monster(game, class)?;
        if (ectoplasm || state.steam_qualification.is_some() && !removed)
            && actors.iter().map(|(actor, _)| usize::from(actor.definition.size)).sum::<usize>()
            + usize::from(definition.size) > 4
        {
            // The native no-room branch keeps the class draw and exits before
            // actor creation. Preserve any earlier Ectoplasm corpse removal.
            if ectoplasm { store_enemies(state, actors)?; }
            return Ok(crate::effects::Applied { name: pending.name.clone(), target: pending.target,
                cached_roll: pending.roll, threshold: chance, accepted: false,
                stress_before: None, stress_after: None, buff: None });
        }
        let allocation = allocate_monster_guid(state)?;
        let mut row = crate::monster_spawn::steam_ordinary_spawn_node(state, game, class, allocation.guid)?;
        let loot = effect.param("summon_can_spawn_loot").is_some()
            && crate::effects::flag(effect, "summon_can_spawn_loot")?;
        row.at_mut("data/can_spawn_loot")?.set(Value::Bool(loot))?;
        let key = ActorKey { side: Side::Monsters, guid: allocation.guid };
        let controller = state.actors.iter().find(|actor| actor.key == pending.performer)
            .ok_or("summon performer is absent")?;
        let class_doc = game.monster_document(class)?;
        if let Some(companion) = class_doc.records_keyed("companion").next() {
            if dd_data::combat::text(companion, "monster_class")? != controller.definition.mechanics.family
                || crate::native_number::darkest(dd_data::combat::text(companion, "heal_per_turn_percent")?)? != 0.0
            {
                return Err("无法预测: nonordinary summon companion relation".into());
            }
        }
        let turns = definition.mechanics.lifecycle.turns;
        actors.insert(insertion, (Actor {
            key, class: class.clone(), formation_mask: 0, immobilized: state.steam_qualification.is_some().then_some(false),
            skip_combined_burn: state.steam_qualification.is_some().then_some(false),
            death_wildfire_spread: state.steam_qualification.is_some().then_some(false), document: "persist.raid.json".into(),
            actor_path: String::new(), path: String::new(), hero_skill_rank_override: None,
            hero: None, definition,
        }, row));
        store_enemies(state, actors)?;
        if effect.param("summon_does_roll_initiatives").is_some() {
            if text("summon_does_roll_initiatives")? != "1" {
                return Err("无法预测: invalid summon initiative flag".into());
            }
            if turns == 0 && state.steam_qualification.is_some() {
                crate::initiative::sort_after_summon(state)?;
            } else {
                let roll = roll_summon_initiative(state, game)?;
                add_summon_initiative_for(state, game, key, roll)?;
            }
        }
    }
    Ok(crate::effects::Applied { name: pending.name.clone(), target: pending.target,
        cached_roll: pending.roll, threshold: chance, accepted,
        stress_before: None, stress_after: None, buff: None })
}

fn skill_spawn(
    state: &mut BattleState, game: &GameData, performer: ActorKey, class: &str, loot: bool,
) -> Result<(Actor, Node), String> {
    let allocation = allocate_monster_guid(state)?;
    let mut row = crate::monster_spawn::steam_ordinary_spawn_node(state, game, class, allocation.guid)?;
    if matches!(class, "curtain_F" | "curtain_G") && let Some(rng) = state.input_context.auxiliary_rng.as_mut() {
        // New cocoons resolve their hatch class before initializing the
        // presentation object. Existing-body replacements do this in reverse.
        rng.uniform();
    }
    row.at_mut("data/can_spawn_loot")?.set(Value::Bool(loot))?;
    let definition = crate::prepared_data::monster(game, class)?;
    let key = ActorKey { side: Side::Monsters, guid: allocation.guid };
    let controller = state.actors.iter().find(|actor| actor.key == performer)
        .ok_or("summon performer is absent")?;
    let class_doc = game.monster_document(class)?;
    if let Some(companion) = class_doc.records_keyed("companion").next() {
        if dd_data::combat::text(companion, "monster_class")? != controller.definition.mechanics.family
            || native_number::darkest(dd_data::combat::text(companion, "heal_per_turn_percent")?)? != 0.0
        {
            return Err("无法预测: nonordinary summon companion relation".into());
        }
        let ids = &companion.param("buffs").ok_or("companion Buff list missing")?.values;
        let provider = controller.key.guid;
        let next_guid = row.at_mut("data/actor/buff_group_next_guid")?;
        let Value::Uint32(first) = *next_guid.value()? else { return Err("invalid companion Buff allocator".into()); };
        let end = first.checked_add(u32::try_from(ids.len()).map_err(|_| "companion Buff count overflow")?)
            .ok_or("companion Buff GUID overflow")?;
        let rows = ids.iter().enumerate()
            .map(|(i, id)| crate::skill_buffs::permanent_runtime_node(
                game, &id.text, first + i as u32, crate::captor011::COMPANION_SOURCE, provider,
            ))
            .collect::<Result<Vec<_>, _>>()?;
        next_guid.set(Value::Uint32(end))?;
        state.live_runtime_buffs.entry(key).or_default().extend(rows);
    }
    Ok((Actor {
        key, class: class.into(), formation_mask: 0, immobilized: Some(false),
        skip_combined_burn: Some(false), death_wildfire_spread: Some(false),
        document: "persist.raid.json".into(),
        actor_path: String::new(), path: String::new(), hero_skill_rank_override: None,
        hero: None, definition,
    }, row))
}

pub(crate) fn summon_many(
    state: &mut BattleState, game: &GameData, performer: ActorKey,
    raw: &dd_data::darkest::Record, count: usize,
    spawn_effects: &mut Vec<crate::effects::Pending>,
) -> Result<(), String> {
    let column = |name| raw.param(name).map(|param| param.values.as_slice());
    let classes = column("summon_monsters").ok_or("summon class table missing")?;
    let weights = column("summon_chances").ok_or("summon chance table missing")?;
    // The native effect keeps the weighted entries from each loaded source
    // in order, even when the ordinary effect fields resolve to one record.
    let copies = game.summon_table_copies(dd_data::combat::text(raw, "name")?)?;
    let limits = column("summon_limits");
    let ranks = column("summon_ranks");
    let initiatives = column("summon_does_roll_initiatives");
    if classes.is_empty() || classes.len() != weights.len()
        || [limits, ranks, initiatives].into_iter().flatten()
            .any(|list| list.len() != 1 && list.len() != classes.len())
        || raw.param("summon_rank_is_previous_monster_class").is_some()
    {
        return Err("无法预测: unmatched summon table columns".into());
    }
    let loot = raw.param("summon_can_spawn_loot").is_some() && crate::effects::flag(raw, "summon_can_spawn_loot")?;
    for _ in 0..count {
        let mut actors = enemy_rows(state)?;
        let width: usize = actors.iter().map(|(actor, _)| usize::from(actor.definition.size)).sum();
        let mut options = Vec::new();
        let mut total = 0.0;
        for (index, (class, weight)) in classes.iter().zip(weights).enumerate().cycle().take(classes.len() * copies) {
            let class = &class.text;
            let size = usize::from(crate::prepared_data::monster(game, class)?.size);
            if let Some(limits) = limits {
                let limit = limits[index.min(limits.len() - 1)].text.parse::<usize>().map_err(|error| error.to_string())?;
                if actors.iter().filter(|(actor, _)| actor.class == *class).count() >= limit {
                    continue;
                }
            }
            let explicit = ranks.map(|list| list[index.min(list.len() - 1)].text.as_str());
            let mut insertion = 0;
            let mut replace = false;
            let mut offset = 0;
            let mut available = false;
            for (at, (actor, _)) in actors.iter().enumerate() {
                let accepts_rank = explicit.is_none_or(|ranks| ranks.bytes()
                    .any(|rank| usize::from(rank.saturating_sub(b'0')) == offset + 1));
                let replaceable = actor.is_corpse()
                    || state.steam_qualification.is_some()
                        && actor.hero.is_none() && actor.definition.mechanics.lifecycle.can_be_summon_rank;
                if accepts_rank && size > 0 && replaceable
                    && width - usize::from(actor.definition.size) + size <= 4
                {
                    insertion = if explicit.is_some() { at } else { 0 };
                    replace = true;
                    available = true;
                    break;
                }
                if accepts_rank && explicit.is_some() && width + size <= 4 {
                    insertion = at;
                    available = true;
                    break;
                }
                offset += usize::from(actor.definition.size);
            }
            if !available && width + size <= 4 {
                available = explicit.is_none_or(|ranks| ranks.bytes()
                    .any(|rank| usize::from(rank.saturating_sub(b'0')) >= width + 1));
                insertion = if explicit.is_some() { actors.len() } else { 0 };
            }
            let weight = native_number::darkest(&weight.text)?;
            if weight <= 0.0 { return Err("invalid summon weight".into()); }
            total += weight;
            let roll_initiative = match initiatives.map(|list| list[index.min(list.len() - 1)].text.as_str()) {
                None | Some("0") => false,
                Some("1") => true,
                _ => return Err("invalid summon initiative flag".into()),
            };
            options.push((total, class, insertion, replace, roll_initiative, available));
        }
        if options.is_empty() { break; }
        let roll = state.rng.draw("Battle", "skill summon class selection", Call::Uniform)?
            .parse::<f32>()? * total;
        let (_, class, mut insertion, replace, roll_requested, available) = options.into_iter()
            .find(|(bound, ..)| *bound > roll).ok_or("summon draw outside class table")?;
        if !available {
            // The native no-room branch joins the per-slot loop increment
            // (d888c6 -> d8852b). Remaining attempts still select a class.
            continue;
        }
        if replace {
            if let Some(ranks) = ranks {
                let index = classes.iter().position(|entry| &entry.text == class)
                    .ok_or("summon class lost its accepted ranks")?;
                let allowed = &ranks[index.min(ranks.len() - 1)].text;
                let corpse = &actors[insertion].1;
                if !corpse.at("data/actor/buff_group")?.children()?.is_empty()
                    || !corpse.at("data/actor/actor_dot")?.children()?.is_empty()
                {
                    return Err("无法预测: special ranked summon corpse effects".into());
                }
                remove_summon_body(state, &mut actors, insertion);
                // Native removes the chosen corpse and requalifies the
                // first empty insertion position in the compacted party.
                let mut rank = 1usize;
                insertion = 0;
                while !allowed.bytes().any(|value| usize::from(value.saturating_sub(b'0')) == rank) {
                    rank += usize::from(actors.get(insertion).ok_or("ranked summon has no legal compacted rank")?.0.definition.size);
                    insertion += 1;
                }
            } else if state.steam_qualification.is_some() {
                let index = actors.iter().position(|(actor, _)| {
                    actor.is_corpse() || actor.hero.is_none() && actor.definition.mechanics.lifecycle.can_be_summon_rank
                }).ok_or("summon replacement candidate disappeared")?;
                remove_summon_body(state, &mut actors, index);
            } else {
                remove_one_summon_rank(state, game, &mut actors, false)?;
            }
        }
        // The summon flag requests the class's normal initiative count.
        // A zero-turn actor (such as a Focus Point) does not roll.
        let turns = crate::prepared_data::monster(game, class)?.mechanics.lifecycle.turns;
        let initiative = match (roll_requested, turns) {
            (false, _) | (true, 0) => None,
            (true, 1) => Some(roll_summon_initiative(state, game)?),
            (true, _) => return Err("无法预测: summoned class with multiple initiatives".into()),
        };
        let mut spawned = skill_spawn(state, game, performer, class, loot)?;
        let key = spawned.0.key;
        let deferred_ranks = state.steam_qualification.is_some() && performer.side == Side::Heroes;
        if deferred_ranks {
            let prefix: usize = actors[..insertion].iter().map(|(actor, _)| usize::from(actor.definition.size)).sum();
            spawned.0.formation_mask = ((1 << spawned.0.definition.size) - 1) << prefix;
        }
        actors.insert(insertion, spawned);
        if deferred_ranks {
            store_enemies_at_current_ranks(state, actors)?;
            state.input_context.replacement_ranks_dirty = true;
        } else {
            store_enemies(state, actors)?;
        }
        if state.steam_qualification.is_some() {
            crate::monster_spawn::plan_spawn_effects(state, game, key, spawn_effects)?;
        }
        if let Some(roll) = initiative {
            add_summon_initiative_for(state, game, key, roll)?;
        } else if roll_requested && state.steam_qualification.is_some() {
            // Steam 5a5275–5a52f1 uses the summon flag to run both
            // initiative generation and queue sorting. Zero turns skip
            // the draws and slot creation, but still run the sort.
            crate::initiative::sort_after_summon(state)?;
        }
    }
    Ok(())
}

fn roll_summon_initiative(state: &mut BattleState, game: &GameData) -> Result<u32, String> {
    if state.actors.iter().any(|a| a.key.side == Side::Monsters && a.hero.is_some()) {
        return Err("无法预测: summon initiative with controlled Hero".into());
    }
    state.rng.draw("Battle", "skill summon initiative", Call::IntN(game.rules.initiative_base
        .try_into().map_err(|_| "invalid initiative base")?))?.parse::<u32>().map_err(|e| e.to_string())
}

fn add_summon_initiative_for(state: &mut BattleState, game: &GameData, key: ActorKey, roll: u32) -> Result<(), String> {
    if state.steam_qualification.is_some() {
        crate::initiative::append_steam_rolled_turn(state, game, key, true, roll)?;
        return crate::initiative::sort_after_summon(state);
    }
    let actor = state.actors.iter().find(|actor| actor.key == key).ok_or("summoned initiative actor absent")?;
    let speed = crate::combat_stats::Resolver::new(game)?.initiative_speed(state, actor)?;
    add_summon_initiative(state, key, roll as f32 + speed * f32::from_bits(0x3f8020c5))
}

fn add_summon_initiative(state: &mut BattleState, actor: ActorKey, priority: f32) -> Result<(), String> {
    let bits = priority.to_bits();
    let mut raw = vec![0; 24];
    raw[8..12].copy_from_slice(&bits.to_le_bytes());
    state.queue.push(QueueSlot { actor: Some(actor), priority_bits: bits, is_bonus: 0, skill_override: 0, raw });
    if state.steam_qualification.is_some() {
        return crate::initiative::sort_after_summon(state);
    }
    let cursor = state.context.cursor as usize;
    let (acted, remaining) = state.queue.split_at_mut(cursor + 1);
    remaining.sort_by(|a, b| f32::from_bits(b.priority_bits).total_cmp(&f32::from_bits(a.priority_bits)));
    // Spread consecutive turns using the first later different actor. The
    // current turn participates in this test, but stays in its existing slot.
    let mut previous = acted[cursor].actor;
    for index in 0..remaining.len() {
        let actor = remaining[index].actor;
        if actor == previous && actor.is_some_and(|key| key.side == Side::Monsters)
            && let Some(next) = remaining[index + 1..].iter().position(|slot| slot.actor.is_some() && slot.actor != actor)
        {
            remaining.swap(index, index + 1 + next);
        }
        previous = remaining[index].actor;
    }
    crate::initiative::save_queue_side(state, Side::Monsters)
}
pub(crate) fn enemy_rows(state: &BattleState) -> Result<Vec<(Actor, Node)>, String> {
    state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Monsters)
        .enumerate()
        .map(|(index, a)| {
            if a.hero.is_some() {
                return Ok((a.clone(), state.properties.subtree(
                    "battle-heroes", &format!("/base_root/battle/enemies/{index}"),
                )?));
            }
            Ok((
                a.clone(),
                state.properties.subtree(
                    &a.document,
                    a.path
                        .strip_suffix("/data")
                        .ok_or("invalid enemy wrapper path")?,
                )?,
            ))
        })
        .collect()
}

///596eb0 collects replaceable actors in party order, stopping after the
/// requested width is met. It removes a corpse even if a free rank exists.
fn clear_one_summon_rank(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let mut rows = enemy_rows(state)?;
    if remove_one_summon_rank(state, game, &mut rows, false)? {
        store_enemies(state, rows)?;
    }
    Ok(())
}
fn remove_one_summon_rank(
    state: &mut BattleState, game: &GameData, rows: &mut Vec<(Actor, Node)>, replace_corpse: bool,
) -> Result<bool, String> {
    let mut remove = None;
    for (index, (actor, row)) in rows.iter().enumerate() {
        if actor.hero.is_some() { continue; }
        let doc = game.monster_document(&actor.class)?;
        let replaceable = doc.records_keyed("battle_modifier").any(|r| {
            r.param("can_be_summon_rank").is_some_and(|p| {
                p.values.len() == 1 && p.values[0].text.eq_ignore_ascii_case("true")
            })
        });
        if actor.class.starts_with("corpse_") || replaceable {
            let steam_corpse = state.steam_qualification.is_some()
                && state.route_loot.is_some()
                && actor.definition.mechanics.lifecycle.turns == 0
                && actor.definition.mechanics.enemy_types.iter().any(|kind| kind == "corpse");
            // Rank replacement erases the corpse object, including its ordinary
            // timed Buff rows, before it can take a later round callback.
            if !actor.class.starts_with("corpse_")
                || !replace_corpse && !steam_corpse && !row.at("data/actor/buff_group")?.children()?.is_empty()
                || !row.at("data/actor/actor_dot")?.children()?.is_empty()
            {
                return Err("无法预测: special summon replacement/corpse effects".into());
            }
            remove = Some(index);
            break;
        }
    }
    if let Some(index) = remove {
        remove_summon_body(state, rows, index);
    }
    Ok(remove.is_some())
}

pub(crate) fn remove_summon_body(state: &mut BattleState, rows: &mut Vec<(Actor, Node)>, index: usize) {
    let (actor, _) = rows.remove(index);
    for slot in state.queue.iter_mut().filter(|slot| slot.actor == Some(actor.key)) {
        slot.actor = None;
        slot.raw[..8].fill(0);
    }
}

/// The caller owns a transactional state copy. Raid-rule overrides, linked
/// masters, special initiatives and unaligned spawn effects refuse.
pub fn apply_ordinary_stall(state: &mut BattleState, game: &GameData) -> Result<Formation, String> {
    let override_value = state.properties.value(
        "persist.raid.json", "/base_root/raid_instance/raid_rules_override",
    )?;
    let Value::String(override_id) = override_value else {
        return Err("无法预测: stall raid override identity".into());
    };
    if !override_id.is_empty() {
        let mut found = false;
        for bytes in game.overlay.read_versions("scripts/raid_settings.json")? {
            let rules: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            for row in rules["raid_rules_override_data_table"].as_array().into_iter().flatten() {
                if row["key"].as_str() == Some(override_id) {
                    if found || !row["data"].as_object().is_some_and(|data| {
                        data.keys().all(|key| matches!(key.as_str(), "hallway_stress" | "darkness"))
                    }) {
                        return Err("无法预测: stall rules changed by original raid override".into());
                    }
                    found = true;
                }
            }
        }
        if !found {
            return Err("无法预测: original stall raid override definition absent".into());
        }
    }
    let formation = select_stall(state, game)?;
    for class in &formation.classes {
        let definition = crate::prepared_data::monster(game, class)?;
        let steam_two_rank = state.steam_qualification.is_some() && definition.size == 2;
        if (definition.size != 1 && !steam_two_rank)
            || definition.mechanics.lifecycle.turns != 1
            || definition
                .mechanics
                .brain
                .as_ref()
                .is_none_or(|b| !b.bonus_initiative_desires.is_empty()
                    && !crate::initiative::has_corpse_bonus(b))
            || definition
                .mechanics
                .life_link
                .as_ref()
                .is_some_and(|master| {
                    state
                        .actors
                        .iter()
                        .any(|a| a.definition.mechanics.family == *master)
                })
        {
            return Err(format!("无法预测: special summoned actor initiative/master ({class})"));
        }
        clear_one_summon_rank(state, game)?;
        let mut rows = enemy_rows(state)?;
        let occupied: u8 = rows.iter().map(|(actor, _)| actor.definition.size).sum();
        if occupied + definition.size > 4 {
            return Err("无法预测: no ordinary rank for a stall summon".into());
        }
        let allocation = allocate_monster_guid(state)?;
        let row =
            crate::monster_spawn::steam_ordinary_spawn_node(state, game, class, allocation.guid)?;
        let key = ActorKey {
            side: Side::Monsters,
            guid: allocation.guid,
        };
        let path = format!("/base_root/battle/enemies/{}/data", rows.len());
        rows.push((
            Actor {
                key,
                class: class.clone(),
                formation_mask: ((1 << definition.size) - 1) << occupied,
                immobilized: state.steam_qualification.is_some().then_some(false),
                skip_combined_burn: state.steam_qualification.is_some().then_some(false),
                death_wildfire_spread: state.steam_qualification.is_some().then_some(false),
                document: "persist.raid.json".into(),
                actor_path: format!("{path}/actor"),
                path,
                hero_skill_rank_override: None,
                hero: None,
                definition,
            },
            row,
        ));
        store_enemies(state, rows)?;
        // A shadow-owned actor has no native address/padding witness. The
        // zero storage is opaque and is never interpreted as a game address;
        // the actor key and subsequent original speed roll carry its meaning.
        state.queue.push(QueueSlot {
            actor: Some(key),
            priority_bits: 0,
            is_bonus: 0,
            skill_override: 0,
            raw: vec![0; 24],
        });
    }
    Ok(formation)
}

/// This queries only the original stall bucket.4bb730's other buckets and
/// named/conditional qualifications must not be substituted for it.
pub fn select_stall(state: &mut BattleState, game: &GameData) -> Result<Formation, String> {
    let dungeon = &state.context.dungeon;
    if dungeon.is_empty()
        || !dungeon.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        || ["arena", "arena_mp", "circus", "butchers_circus"].contains(&dungeon.as_str())
    {
        return Err("无法预测: stall formation requires a single-player dungeon identifier".into());
    }
    let quest_length = match state
        .properties
        .value("persist.raid.json", "/base_root/raid_instance/length")?
    {
        Value::Uint32(n) => *n,
        Value::Int32(n) if *n >= 0 => *n as u32,
        _ => return Err("无法预测: native stall quest length encoding".into()),
    };
    // Battle::PerformStallEffects constructs a type-4 MashEntry from the
    // generated quest's difficulty. Length is receipt data only.
    let prefix = format!("dungeons/{dungeon}/");
    let suffix = format!(".{}.mash.darkest", state.context.difficulty);
    let source = format!("{prefix}{dungeon}{suffix}");
    // Do not guess whether a conditional or additional package bucket is
    // active. Ordinary files with no extra stall entries are unambiguous.
    for path in game.overlay.combat_files(&prefix, &suffix) {
        if path != source {
            let doc = crate::prepared_data::mash(game, &path)?;
            if doc.records_keyed("stall").next().is_some() {
                return Err(
                    "无法预测: conditional/additional original stall bucket selection".into(),
                );
            }
        }
    }
    let doc = crate::prepared_data::mash(game, &source)
        .map_err(|e| format!("无法预测: original stall mash source: {e}"))?;
    let mut rows = vec![];
    let mut total = 0.0f32;
    for row in doc.records_keyed("stall") {
        if row
            .params
            .iter()
            .any(|p| !["chance", "types"].contains(&p.name.as_str()))
        {
            return Err("无法预测: qualified original stall formation".into());
        }
        let weight = native_number::darkest(dd_data::combat::text(row, "chance")?)?;
        let classes = row
            .param("types")
            .ok_or("missing original stall types")?
            .values
            .iter()
            .map(|v| v.text.clone())
            .collect::<Vec<_>>();
        if !weight.is_finite() || weight < 0.0 || classes.is_empty() {
            return Err("无法预测: invalid original stall formation/weight".into());
        }
        for class in &classes {
            game.monster_document(class)?;
        }
        total += weight;
        rows.push((row.line, weight, classes));
    }
    if rows.is_empty() || !total.is_finite() || total <= 0.0 {
        return Err("无法预测: empty or nonpositive original stall bucket".into());
    }
    //4bb8aa uses Rules uniform, even for a single eligible formation.
    //4bb8ce accumulates f32 in source order and compares strictly greater.
    let sample = state
        .rng
        .draw(
            "Rules",
            "stall formation weight (59986f/4bb8aa)",
            Call::Uniform,
        )?
        .parse::<f32>()
        .map_err(|e| e.to_string())?;
    let position = total * sample;
    let mut cumulative = 0.0f32;
    let mut chosen = rows.len() - 1; // Original last-entry rounding fallback.
    for (index, (_, weight, _)) in rows.iter().enumerate() {
        cumulative += *weight;
        if cumulative > position {
            chosen = index;
            break;
        }
    }
    let (source_line, weight, classes) = rows.swap_remove(chosen);
    Ok(Formation {
        source_sha256: crate::prepared_data::source_hash(game, &source)?,
        source,
        source_line,
        classes,
        weight,
        total_weight: total,
        sample,
        quest_length,
    })
}
