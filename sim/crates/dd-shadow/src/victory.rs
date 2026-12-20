//! Ordinary victory components and their bounded action-lifecycle entry.
//! Full acceptance still requires independent RNG and native-state comparison.
use crate::{
    battle_state::{ActorKey, BattleState, Side},
    native_schema::Value,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;
use std::sync::Arc;

pub fn all_enemies_dead(state: &BattleState) -> Result<bool, String> {
    let mut seen = false;
    for actor in state.actors.iter().filter(|a| a.key.side == Side::Monsters) {
        if state.input_context.steam_boss_rules && actor.hero.is_some() {
            if !crate::lifecycle::hero_is_dead(state, actor)? {
                let path = format!("{}/controlling_actor_guid", actor.actor_path);
                let Value::Uint32(guid) = *state.properties.value(&actor.document, &path)? else {
                    return Err("invalid controlled Hero provider at victory gate".into());
                };
                if let Some(controller) = state.actors.iter().find(|source| {
                    source.key.side == Side::Monsters && source.hero.is_none() && source.key.guid == guid
                }) {
                    if !crate::monster_life::is_dead_for_death_reaction(state, controller)? {
                        return Ok(false);
                    }
                }
            }
            continue;
        }
        seen = true;
        let counts_as_enemy = if state.steam_qualification.is_some() && actor.hero.is_none() {
            !actor.definition.mechanics.lifecycle.is_temporary()
        } else {
            !actor.is_corpse()
        };
        if counts_as_enemy && (state.hp(actor.key)? > 0.0
            || crate::monster_life::awaits_death_skill(state, actor))
            && !defeated_master(state, actor)?
        {
            return Ok(false);
        }
    }
    Ok(seen || !state.input_context.settled_result_deaths.is_empty())
}

fn defeated_master(state: &BattleState, actor: &crate::battle_state::Actor) -> Result<bool, String> {
    if (!state.input_context.boss_rules() && !crate::reinforcements::collector_head(state, actor))
        || actor.hero.is_some() { return Ok(false); }
    let Some(family) = actor.definition.mechanics.life_link.as_ref() else { return Ok(false); };
    let mut found = false;
    for master in state.actors.iter().filter(|candidate| candidate.key.side == Side::Monsters
        && candidate.definition.mechanics.family == *family)
    {
        if state.hp(master.key)? > 0.0 || crate::monster_life::awaits_death_skill(state, master) {
            return Ok(false);
        }
        found = true;
    }
    Ok(found)
}

/// Do not run the ordinary corpse-transform/next-turn path after the last
/// living enemy dies. Raid's native saver omits Battle when inbattle=false;
/// the separate Battle/Hero document remains available as an endpoint record.
pub fn try_finish(
    state: &mut BattleState,
    game: &GameData,
    dead: &[ActorKey],
) -> Result<bool, String> {
    try_finish_with_uncredited(state, game, dead, &[])
}

pub(crate) fn try_finish_with_uncredited(
    state: &mut BattleState,
    game: &GameData,
    dead: &[ActorKey],
    uncredited: &[ActorKey],
) -> Result<bool, String> {
    if dead.is_empty() || !all_enemies_dead(state)? {
        return Ok(false);
    }
    if state.input_context.farm_wave.as_ref().is_some_and(|wave| !wave.complete) {
        return Ok(false);
    }
    if state.input_context.farm_wave.is_none() && crate::raid_modifier011::ongoing_wave(state) {
        return Err("无法预测: original wave refills or advances after the last enemy".into());
    }
    // One attack can kill an ordinary target and also finish a separate
    // group through reflection. Drain those candidates before closing battle.
    let mut roots = std::borrow::Cow::Borrowed(dead);
    let mut no_credit = std::borrow::Cow::Borrowed(uncredited);
    if !state.input_context.shared_death_candidates.is_empty() {
        crate::shared_health::synchronize(state)?;
        if !all_enemies_dead(state)? {
            return Ok(false);
        }
        // A pending class replacement keeps the battle alive. Leave the
        // deferred list intact for the regular after-turn death scan.
        if state.input_context.boss_rules() {
            for actor in state.actors.iter().filter(|a| a.key.side == Side::Monsters && a.hero.is_none()) {
                if state.hp(actor.key)? <= 0.0 && crate::monster_spawn::pending_death_class(state, game, actor)? {
                    return Ok(false);
                }
            }
        }
        for key in crate::shared_health::take_deferred(state, game, dead)? {
            roots.to_mut().push(key);
            if !no_credit.contains(&key) {
                no_credit.to_mut().push(key);
            }
        }
    }
    let (all, exempt) = crate::shared_health::complete_deaths(state, &roots, &no_credit)?;
    let (dead, uncredited) = (all.as_ref(), exempt.as_ref());
    if state.input_context.boss_rules() {
        for actor in state.actors.iter().filter(|actor| dead.contains(&actor.key)) {
            if crate::monster_spawn::pending_death_class(state, game, actor)? {
                return Ok(false);
            }
        }
    }
    let generated = finish_battle(state, game, dead, uncredited, false, None)?;
    apply_rewards(state, game, &generated)?;
    Ok(true)
}

fn apply_rewards(state: &mut BattleState, game: &GameData, generated: &crate::loot::Generated) -> Result<(), String> {
    if let Some(preview) = state.route_loot {
        if preview && state.route_loot_error.is_none()
            && let Err(reason) = crate::loot_inventory::apply(state, game, generated)
        {
            state.route_loot_error = Some(reason);
        }
        // A route ends at combat resolution. Campaign tile/town writes are
        // outside the state projected for advice and outside its continuation.
        return Ok(());
    }
    crate::loot_inventory::apply(state, game, generated)?;
    crate::victory_world::clear_tile(state)?;
    crate::town_goals::battle_completed(state, game)?;
    state.properties.set(
        "persist.raid.json",
        "/base_root/inbattle",
        Value::Bool(false),
    )?;
    let mut raid = state
        .properties
        .subtree("persist.raid.json", "/base_root")?;
    raid.children_mut()?.retain(|n| n.name != "battle");
    state
        .properties
        .replace_subtree("persist.raid.json", "/base_root", raid)?;
    state.context.original_saved_cursor = state.context.cursor;
    Ok(())
}

/// Native58bf00 marks every remaining enemy dead before its death_class
/// predicate. Native74cb30,5b0640 and589e90 then reset ordinary Hero state.
/// This intentionally returns generated loot separately: serializing the
/// loot system's two inventories is not yet an aligned component.
pub fn finish_components(
    state: &mut BattleState,
    game: &GameData,
    dead: &[ActorKey],
) -> Result<crate::loot::Generated, String> {
    finish_battle(state, game, dead, &[], false, None)
}

pub(crate) fn finish_crow_escape(state: &mut BattleState, game: &GameData, crow: ActorKey) -> Result<(), String> {
    let performer = state.actors.iter().find(|actor| actor.key == crow).ok_or("escaping Crow absent")?;
    if !state.input_context.boss_rules() || performer.definition.mechanics.family != "crow"
        || !state.actors.iter().any(|actor| actor.key.side == Side::Monsters
            && actor.definition.mechanics.family == "nest" && defeated_master(state, actor) == Ok(true))
    {
        return Err("无法预测: alternate Crow escape termination".into());
    }
    finish_battle(state, game, &[crow], &[], true, None)?;
    Ok(())
}

pub(crate) fn finish_farm_goal(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let generated = finish_battle(state, game, &[], &[], false, None)?;
    apply_rewards(state, game, &generated)
}

pub(crate) fn finish_farm_room(
    state: &mut BattleState, game: &GameData, group_ended: bool, entered_starting_room: bool,
) -> Result<(), String> {
    finish_battle(state, game, &[], &[], false, Some((group_ended, entered_starting_room)))?;
    Ok(())
}

fn finish_battle(
    state: &mut BattleState,
    game: &GameData,
    dead: &[ActorKey],
    uncredited: &[ActorKey],
    escaped: bool,
    farm_room: Option<(bool, bool)>,
) -> Result<crate::loot::Generated, String> {
    let farm_goal_complete = state.input_context.farm_wave.as_ref().is_some_and(|wave| wave.complete);
    if farm_room.is_none() && !farm_goal_complete && (dead.is_empty() || !all_enemies_dead(state)?)
    {
        return Err("无法预测: victory component requires all living enemies dead".into());
    }
    if state.loot_rolls.is_some() {
        state.safe_final_blow = crate::route_search::safe_at_final_blow(state, game);
    }
    if state.input_context.steam_boss_rules {
        let captor = state.actors.iter().find(|actor| {
            crate::captor011::steam_death_release_captor(state, actor)
                && defeated_master(state, actor) == Ok(true)
        }).cloned();
        if let Some(captor) = captor {
            if state.steam_qualification.is_some() {
                let returned = crate::captor011::release_prisoner_on_linked_death(state, game, &captor)?;
                let hero = state.actors.iter().find(|hero| hero.key == returned)
                    .ok_or("released Hero missing before terminal death scan")?;
                if crate::lifecycle::hero_is_dead(state, hero)? {
                    // The captor callbacks have drained. The regular death
                    // scan now sees the restored party before the win gate.
                    crate::lifecycle::settle_steam_hero_deaths(state, game, None)?;
                    if state.party.heroes.is_empty() {
                        return Err("无法预测: simultaneous battle termination with no surviving Heroes".into());
                    }
                }
            } else {
                crate::captor011::release_prisoner_on_captor_death(state, game, &captor)?;
            }
        }
    }
    crate::controlled011::release_after_death(state, game, dead)?;
    let mut released_attached_captors = Vec::new();
    if state.steam_qualification.is_some() {
        let enemies = state.actors.clone();
        for actor in enemies.iter().filter(|actor| crate::captor011::releases_attached_on_death(actor)) {
            if (crate::monster_life::is_dead_for_death_reaction(state, actor)? || defeated_master(state, actor)?)
                && crate::captor011::release_on_death(state, game, actor)?
            {
                released_attached_captors.push(actor.key);
            }
        }
    }
    for actor in state.actors.iter().filter(|a| a.key.side == Side::Monsters) {
        if actor.hero.is_some() { return Err("无法预测: controlled Hero at battle end".into()); }
        let doc = game.monster_document_ref(&actor.class)?;
        let unoccupied_controller = state.input_context.boss_rules()
            && state.actors.iter().all(|a| a.key.side != Side::Monsters || a.hero.is_none());
        let linked_death = defeated_master(state, actor)?;
        let empty_companion = state.input_context.boss_rules()
            && actor.definition.mechanics.boss.companion.as_ref().is_some_and(|companion| {
                state.actors.iter().filter(|candidate| {
                    candidate.definition.mechanics.family == companion.family
                }).all(|candidate| candidate.definition.mechanics.boss.full.is_none()
                    || released_attached_captors.contains(&candidate.key))
            });
        let additional = doc.records_keyed("additional_effect").collect::<Vec<_>>();
        let inert_corpse_flags = actor.class.starts_with("corpse_")
            && additional.len() == 1
            && additional[0].params.len() == 2
            && additional[0].params.iter().all(|p| {
                ["is_valid_trinket_target", "is_valid_trinket_attacker"].contains(&p.name.as_str())
                    && p.values.len() == 1
                    && p.values[0].text.eq_ignore_ascii_case("false")
            });
        if [
            "death_damage",
            "shared_health",
            "controller",
            "companion",
            "captor_empty",
            "captor_full",
            "shape_shifter",
        ]
        .iter()
        .any(|name| doc.records_keyed(name).next().is_some()
                && !((state.input_context.steam_boss_rules || state.steam_qualification.is_some())
                    && matches!(*name, "shared_health" | "shape_shifter"))
            && !(*name == "controller" && unoccupied_controller)
            && !(*name == "companion" && empty_companion)
            && !(*name == "captor_full" && released_attached_captors.contains(&actor.key))
            && !(linked_death && ["captor_empty", "companion"].contains(name)))
            || (!additional.is_empty() && !inert_corpse_flags)
            || actor
                .definition
                .mechanics
                .life_link
                .as_ref()
                .is_some_and(|master| {
                    state
                        .actors
                        .iter()
                        .any(|a| a.definition.mechanics.family == *master)
                }) && !linked_death
        {
            return Err(format!(
                "无法预测: special victory death/linked actor mechanism {}",
                actor.class
            ));
        }
        for field in ["controlling_actor_guid", "controlling_duration"] {
            if state
                .properties
                .value(&actor.document, &format!("{}/{field}", actor.actor_path))?
                != &Value::Uint32(0)
            {
                return Err("无法预测: controlled actor at battle end".into());
            }
        }
    }
    let heroes = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .cloned()
        .collect::<Vec<_>>();
    // Native5b0640 queries event16 on each equipped trinket. Refuse special
    // definitions rather than assuming an empty event list.
    let library = dd_data::library::json_library_arc(
        &game.overlay,
        "trinkets/",
        ".entries.trinkets.json",
        "entries",
    )?;
    let trinkets = &library.0;
    for actor in &heroes {
        // 74cb80/74cbf0 and 589f50 traverse the current Hero vector without
        // an HP>0 gate. Original47 ends with Hero1 at HP0, still alive. Reuse
        // the already-aligned native death predicate; actual deaths and
        // nonordinary class lifecycles remain unsupported here.
        if crate::lifecycle::hero_is_dead(state, actor)?
            || actor.definition.mechanics.lifecycle.turns != 1
        {
            return Err("无法预测: nonordinary Hero at battle end".into());
        }
        let doc = game.hero_document(&actor.class)?;
        if doc.records_keyed("mode").next().is_some() {
            let mode = state.properties.value(
                &actor.document, &format!("{}/current_mode_id", actor.actor_path),
            )?;
            let supported = match mode {
                Value::Uint32(id) => crate::turns::plain_hero_input_mode(game, &actor.class, *id).is_ok()
                    || crate::mode_effect::duelist_stance(game, &actor.class, *id)?
                    || state.steam_qualification.is_some()
                        && (crate::mode_effect::abomination_form(game, &actor.class, *id)
                            || game.overlay.estimate_unmodeled
                                && crate::mode_effect::ordinary_hero_round_mode(game, &actor.class, *id).is_ok()),
                _ => false,
            };
            if !supported {
                return Err("无法预测: Hero mode follow-up at battle end".into());
            }
        }
        for item in state
            .properties
            .children(&actor.document, &format!("{}/trinkets/items", actor.path))?
        {
            let id = match state.properties.value(
                &actor.document,
                &format!("{}/trinkets/items/{item}/id", actor.path),
            )? {
                Value::String(s) => s,
                _ => return Err("invalid battle-end trinket ID".into()),
            };
            let row = dd_data::library::unique_json(&trinkets, id, "battle-end trinket")?;
            if state.steam_qualification.is_some() {
                crate::trinket_events::qualify(game, row)?;
            } else if row
                .as_object()
                .ok_or("invalid trinket definition")?
                .keys()
                .any(|k| k.contains("effect") || k.contains("set_id"))
            {
                return Err("无法预测: battle-end trinket effects/set not aligned".into());
            }
        }
    }
    if !escaped && farm_room.is_none() {
        crate::lifecycle::credit_monster_deaths(state, game, dead, uncredited)?;
    }
    if state.steam_qualification.is_some() && !escaped && farm_room.is_none() && all_enemies_dead(state)? {
        // Monster after-turn cleanup ends remaining temporary bodies directly
        // once no counted enemy is alive, without another damage or kill event.
        let actors = state.actors.clone();
        for actor in actors.iter().filter(|actor| actor.key.side == Side::Monsters
            && actor.hero.is_none() && actor.definition.mechanics.lifecycle.is_temporary())
        {
            if state.hp(actor.key)? > 0.0 && !crate::monster_life::awaits_death_skill(state, actor) {
                crate::monster_life::start_death_without_damage(state, game, actor, 0.0)?;
            }
        }
    }
    let mut mode_skills = Vec::new();
    for actor in &heroes {
        if state.steam_qualification.is_some() {
            if let Some(skill) = crate::mode_effect::ForcedModeSkill::queue(
                state, game, actor, crate::mode_effect::ModeSkillEvent::BattleVictory,
            )? {
                mode_skills.push(skill);
            }
            state.set_immobilized(actor.key, false)?;
            crate::health_damage_block::clear_at_battle_end(state, actor)?;
            crate::daze::clear(state, actor)?;
            // 76d449/76d497 clear all ActorDot instances at battle end.
            state.properties.replace_subtree(&actor.document, &format!("{}/actor_dot", actor.actor_path),
                crate::native_tree::Node::object("actor_dot", vec![]))?;
            // 76d435 and 76d483 clear the cooldown and survival count
            // with the same qword write, independent of victory.
            state.properties.set(
                &actor.document, &format!("{}/deaths_door_enter_effect_round_cooldown", actor.path),
                Value::Uint32(0),
            )?;
        }
        // Ordinary OnBattleFinish clears the entire per-battle use map
        // (Windows74cb8d..74cb9d). Actor467ac9 omits the empty container;
        // keeping an empty object would also invent serialized structure.
        if farm_room.is_some_and(|(group_ended, _)| !group_ended) {
            crate::action_context::refresh_wave_uses(state, actor)?;
        } else {
            let mut root = state.properties.subtree(&actor.document, &actor.actor_path)?;
            root.children_mut()?.retain(|n| n.name != "battle_limited_combat_skill_uses");
            state.properties.replace_subtree(&actor.document, &actor.actor_path, root)?;
        }
        // Linux eea899 clears Hero+12d0 unconditionally in OnBattleFinish.
        // Hero::Save ef189e/ef18a8 names this Uint32 dd_test_survived;
        // zero-HP survivors keep HP/visit flags while this battle count resets.
        crate::lifecycle::hero_deathblows_survived(state,actor.key)?;
        state.properties.set(&actor.document,&format!("{}/dd_test_survived",actor.path),Value::Uint32(0))?;
        for field in ["performing_turn", "rounds_in_ranks", "check_round_ranks"] {
            state.properties.set(
                &actor.document,
                &format!("{}/{field}", actor.actor_path),
                Value::Uint32(0),
            )?;
        }
        state.properties.set(
            &actor.document,
            &format!("{}/provisions_consumed", actor.path),
            Value::Uint32(0),
        )?;
        let path = format!("{}/actor_dot", actor.actor_path);
        let mut dots = state.properties.subtree(&actor.document, &path)?;
        dots.children_mut()?.clear();
        state
            .properties
            .replace_subtree(&actor.document, &path, dots)?;
        let path = format!("{}/buff_group", actor.actor_path);
        let mut group = state.properties.subtree(&actor.document, &path)?;
        let mut kept = vec![];
        let prior_stealth = crate::conditional_buffs::prior_stealth(state, actor)?;
        for row in group.children()? {
            let mut row = row.clone();
            if row.at("duration_type")?.value()? == &Value::String("combat_end".into()) {
                let duration = match row.at("duration")?.value()? {
                    Value::Int32(n) => *n,
                    _ => return Err("invalid combat-end Buff duration".into()),
                };
                if duration > 0 {
                    row.at_mut("duration")?.set(Value::Int32(duration - 1))?;
                }
            }
            // 464970's expiry predicate removes exactly duration==0.
            if row.at("duration")?.value()? != &Value::Int32(0) {
                kept.push(row);
            }
        }
        let expired = kept.len() != group.children()?.len();
        *group.children_mut()? = kept;
        state
            .properties
            .replace_subtree(&actor.document, &path, group)?;
        if expired {
            crate::conditional_buffs::refresh(state, actor, prior_stealth)?;
        }
    }
    // The physical current actor was removed before phase43 for a lethal
    // Riposte. Its null slot prevents an after_turn event on that Monster.
    let turn = state
        .queue
        .get(state.context.cursor as usize)
        .and_then(|q| q.actor);
    if let Some(key) = turn.filter(|key| !dead.contains(key)) {
        crate::turns::durations(state, key, "after_turn")?;
    }
    // OverlayLoot::UpdateScreen completes hero events before processing queued loot.
    if farm_room.is_none_or(|(_, entered)| entered) {
        crate::trinket_events::victory(state, game, &heroes)?;
    }
    // A victory move builds its heal result before loot. The move's
    // effect timeline runs after loot, unlike ordinary forced combat skills.
    let mut victory_moves = Vec::new();
    for skill in mode_skills {
        if skill.is_victory_move() {
            crate::mode_effect::ForcedModeSkill::roll_healing(state)?;
            victory_moves.push(skill);
        } else {
            skill.settle(state, game)?;
        }
    }
    if state.safe_final_blow {
        state.safe_final_blow = crate::route_search::safe_at_final_blow(state, game);
    }
    let loot = match state.route_loot {
        _ if farm_room.is_some() => crate::loot::Generated { codes: vec![], items: vec![], darkness_bonus: false },
        None => crate::loot::generate(state, game, dead)?,
        Some(true) if state.route_loot_error.is_none() => {
            let mut trial = state.clone();
            match crate::loot::generate(&mut trial, game, dead) {
                Ok(items) => {
                    *state = trial;
                    items
                }
                Err(reason) => {
                    state.route_loot_error = Some(reason);
                    crate::loot::Generated { codes: vec![], items: vec![], darkness_bonus: false }
                }
            }
        }
        Some(_) => crate::loot::Generated { codes: vec![], items: vec![], darkness_bonus: false },
    };
    for skill in victory_moves {
        skill.settle(state, game)?;
    }
    for actor in &heroes {
        state.properties.set(
            &actor.document,
            &format!("{}/combat_ready", actor.actor_path),
            Value::Bool(false),
        )?;
        let path = format!("{}/buff_group", actor.actor_path);
        let mut group = state.properties.subtree(&actor.document, &path)?;
        let mut kept = vec![];
        let prior_stealth = crate::conditional_buffs::prior_stealth(state, actor)?;
        for row in group.children()? {
            // Exact ordinary predicate5bdb50: combat_end entries survive;
            // otherwise source13/14/25, stat1/26/27/35, or the explicit
            // remove_on_battle_complete flag causes removal. Source2 is
            // retained and must not be cleared as a generic combat Buff.
            let remove = row.at("duration_type")?.value()? != &Value::String("combat_end".into())
                && (row.at("remove_on_battle_complete")?.value()? == &Value::Bool(true)
                    || matches!(row.at("source")?.value()?, Value::Uint32(13 | 14 | 25))
                    || matches!(
                        row.at("stat_type")?.value()?,
                        Value::Uint32(1 | 26 | 27 | 35)
                    ));
            if !remove {
                kept.push(row.clone());
            }
        }
        let removed = kept.len() != group.children()?.len();
        *group.children_mut()? = kept;
        state
            .properties
            .replace_subtree(&actor.document, &path, group)?;
        if removed {
            crate::conditional_buffs::refresh(state, actor, prior_stealth)?;
        }
    }
    for path in [
        "/base_root/battle/enemies",
        "/base_root/battle/initiative/heroes",
        "/base_root/battle/initiative/monsters",
        // Battle::Destroy clears both native count maps, independently of
        // the actor whose turn delivered the final blow. Windows589e90.
        "/base_root/battle/consecutive_hero_stun_counts",
        "/base_root/battle/consecutive_monster_stun_counts",
    ] {
        let mut group = state.properties.subtree("battle-heroes", path)?;
        group.children_mut()?.clear();
        state
            .properties
            .replace_subtree("battle-heroes", path, group)?;
    }
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/currentturn",
        Value::Uint32(state.context.cursor),
    )?;
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/before_turn_save",
        Value::Bool(false),
    )?;
    let seed = state
        .rng
        .draw(
            "Battle",
            "terminal post-turn native save (74a4be/590326)",
            Call::GetSeed,
        )?
        .parse::<i32>()
        .map_err(|e| e.to_string())?;
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/seed",
        Value::Int32(seed),
    )?;
    state.actors = Arc::new(heroes);
    state.queue.clear();
    crate::controlled_burn::clear(state)?;
    state.context.phase = 0;
    if let Some(uses)=&mut state.input_context.hero_skill_uses {uses.clear();}
    Ok(loot)
}
