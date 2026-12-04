//! Original actor scheduling to the next ordinary Hero decision.
use crate::{
    battle_state::{BattleState, Side},
    dots::Tick,
    monster_combat::Turn,
    turns::DurationChange,
};
use dd_data::combat::GameData;

const DOT_VICTORY_UNALIGNED: &str = "无法预测: lethal Monster DOT victory lifecycle not aligned";

enum TurnEffects {
    NeedsAction,
    Settled,
    HeroDied(String),
    IncompleteDotVictory(String),
}

/// Apply the native start-of-turn effects. True means the actor's turn
/// settled entirely during these effects, with no ability selection.
pub fn turn_effects(
    state: &mut BattleState,
    game: &GameData,
    durations: &mut Vec<DurationChange>,
    dots: &mut Vec<Tick>,
) -> Result<bool, String> {
    match turn_effects_boundary(state, game, durations, dots)? {
        TurnEffects::NeedsAction => Ok(false),
        TurnEffects::Settled => Ok(true),
        TurnEffects::HeroDied(reason) => Err(reason),
        TurnEffects::IncompleteDotVictory(reason) => Err(reason),
    }
}

fn turn_effects_boundary(
    state: &mut BattleState,
    game: &GameData,
    durations: &mut Vec<DurationChange>,
    dots: &mut Vec<Tick>,
) -> Result<TurnEffects, String> {
    let ticks = crate::dots::before_turn(state, game)?;
    let actor = state.current_actor()?.key;
    let lethal_dot = ticks
        .iter()
        .any(|tick| tick.actor == actor && tick.hp_before > 0.0 && tick.hp_after <= 0.0);
    dots.extend(ticks);
    if state.steam_qualification.is_some() && state.route_loot.is_some()
        && crate::lifecycle::has_fallen_heroes(state)?
    {
        let mut settled = state.clone();
        match crate::lifecycle::settle_steam_hero_deaths(&mut settled, game, None) {
            Ok(fallen) => {
                if fallen.contains(&actor) || settled.context.phase == 0 {
                    durations.extend(crate::turns::finish_actor(&mut settled, game, actor)?);
                    *state = settled;
                    return Ok(TurnEffects::Settled);
                }
                *state = settled;
            }
            Err(reason) => return Ok(TurnEffects::HeroDied(reason)),
        }
    }
    if actor.side == Side::Heroes && crate::lifecycle::hero_is_dead(state, state.current_actor()?)? {
        let mut settled = state.clone();
        let result = crate::lifecycle::finish_hero_death(&mut settled, game, None, actor)
            .and_then(|()| crate::turns::finish_actor(&mut settled, game, actor));
        return match result {
            Ok(changes) => {
                *state = settled;
                durations.extend(changes);
                Ok(TurnEffects::Settled)
            }
            Err(reason) => Ok(TurnEffects::HeroDied(reason)),
        };
    }
    if state.current_actor()?.hero.is_none() && actor.side == Side::Monsters && state.hp(actor)? <= 0.0
        && !crate::monster_life::awaits_death_skill(state, state.current_actor()?)
    {
        // Phase20 removes a dead actor. Its empty physical slot takes the
        // post-turn save path without the living actor's duration event.
        if state.input_context.farm_wave.as_ref().is_none_or(|wave| wave.complete)
            && crate::victory::all_enemies_dead(state)?
            && !crate::monster_spawn::pending_death_class(state, game, state.current_actor()?)?
        {
            if !lethal_dot {
                return Err(DOT_VICTORY_UNALIGNED.into());
            }
            // Keep the already-modeled tick when one of the victory steps
            // requires an unsupported effect. The dead actor remains the
            // kill-credit and loot source for ordinary victory cleanup.
            let mut trial = state.clone();
            return match crate::victory::try_finish(&mut trial, game, &[actor]) {
                Ok(true) => {
                    *state = trial;
                    Ok(TurnEffects::Settled)
                }
                Ok(false) => Err(DOT_VICTORY_UNALIGNED.into()),
                Err(reason) => Ok(TurnEffects::IncompleteDotVictory(reason)),
            };
        }
        state.context.phase = 20;
        crate::lifecycle::clear_corpses(state, game, &[actor])?;
        if state.context.phase != 0 {
            state.context.phase = 34;
            durations.extend(crate::turns::finish_actor(state, game, actor)?);
        }
        return Ok(TurnEffects::Settled);
    }
    if state.context.phase == 24 {
        return Ok(TurnEffects::NeedsAction);
    }
    durations.extend(crate::turns::durations(state, actor, "before_turn")?);
    crate::hp_reaction011::cleanup_before_turn(state, game)?;
    state.context.phase = 22;
    if let Some(changes) = crate::turns::skip_stunned(state, game)? {
        durations.extend(changes);
        return Ok(TurnEffects::Settled);
    }
    crate::turns::stun_counter(state, actor, false)?;
    Ok(TurnEffects::NeedsAction)
}

pub fn to_hero(
    state: &mut BattleState,
    game: &GameData,
    durations: &mut Vec<DurationChange>,
    dots: &mut Vec<Tick>,
    monsters: &mut Vec<Turn>,
) -> Result<(), String> {
    to_hero_with_policy(state, game, durations, dots, monsters, false).map(|_| ())
}

pub(crate) fn to_hero_with_policy(
    state: &mut BattleState,
    game: &GameData,
    durations: &mut Vec<DurationChange>,
    dots: &mut Vec<Tick>,
    monsters: &mut Vec<Turn>,
    stop_on_death: bool,
) -> Result<Option<String>, String> {
    let original_party_size = state.party.heroes.len();
    let continue_after_death = state.steam_qualification.is_some() && state.route_loot.is_some();
    let mut visited = std::collections::BTreeSet::new();
    loop {
        if state.context.phase == 0 || crate::farm_wave::boss_search_defeated(state)
            || (stop_on_death && !continue_after_death && state.party.heroes.len() < original_party_size)
        {
            return Ok(None);
        }
        if !visited.insert((state.context.round, state.context.cursor)) {
            return Err("无法预测: actor scheduler revisited the same turn".into());
        }
        match turn_effects_boundary(state, game, durations, dots)? {
            TurnEffects::NeedsAction => {}
            TurnEffects::Settled => continue,
            TurnEffects::HeroDied(reason) if stop_on_death => return Ok(Some(reason)),
            TurnEffects::HeroDied(reason) => return Err(reason),
            TurnEffects::IncompleteDotVictory(reason) if stop_on_death => {
                return Ok(Some(format!("最后一名敌人死于持续伤害，{reason}")));
            }
            TurnEffects::IncompleteDotVictory(reason) => return Err(reason),
        }
        let actor = state.current_actor()?.key;
        if actor.side == Side::Heroes {
            let skip = crate::turns::ready_ordinary_hero(state, game)?;
            let removed = if continue_after_death && crate::lifecycle::has_fallen_heroes(state)? {
                crate::lifecycle::settle_steam_hero_deaths(state, game, None)?
            } else {
                Vec::new()
            };
            if skip || removed.contains(&actor) {
                durations.extend(crate::turns::finish_actor(state, game, actor)?);
                continue;
            }
            if std::mem::take(&mut state.input_context.random_command) {
                crate::trait_turns::execute_forced_random(state, game, durations, monsters)?;
                if matches!(state.context.phase, 29 | 30) {
                    // A refused forced move returned to selection on this turn.
                    return Ok(None);
                }
                continue;
            }
            crate::skill_buffs::settle_automatic_selection(state, game)?;
            return Ok(None);
        }
        crate::turns::ready_ordinary_monster(state, game)?;
        if continue_after_death && crate::lifecycle::has_fallen_heroes(state)? {
            let removed = crate::lifecycle::settle_steam_hero_deaths(state, game, None)?;
            if removed.contains(&actor) || state.context.phase == 0 {
                durations.extend(crate::turns::finish_actor(state, game, actor)?);
                continue;
            }
        }
        let order = (state.context.round, state.context.cursor);
        loop {
            let mut turn = crate::monster_combat::execute(state, game)?;
            turn.route_order = order;
            let death_stop = turn.death_stop.take();
            durations.extend(turn.durations.iter().cloned());
            monsters.push(turn);
            if let Some(reason) = death_stop {
                return if stop_on_death { Ok(Some(reason)) } else { Err(reason) };
            }
            // A continuing controlled skill returns to selection on the
            // same slot, after turn-open DOT and control pressure have run.
            if state.context.phase != 29 || (state.context.round, state.context.cursor) != order
                || state.current_actor()?.key != actor {
                break;
            }
        }
    }
}
