//! Expansion of ordinary Steam skill effects at a native TargetData boundary.
use crate::{
    action::EffectRoll,
    battle_state::{ActorKey, BattleState, Side},
    effects::{Applied, Pending, flag},
};
use dd_data::combat::{EffectTarget, GameData, Skill, text};
use dd_rng_exact::trace::Call;
use std::collections::BTreeSet;

fn hero_result_effect(
    state: &BattleState, skill: &Skill, source: ActorKey, raw: &dd_data::darkest::Record,
) -> Result<bool, String> {
    if raw.param("apply_with_result").is_none()
        || !flag(raw, "apply_with_result")?
        || !state.actors.iter().any(|actor| actor.key == source && actor.hero.is_some())
    {
        return Ok(false);
    }
    Ok(match text(raw, "target")? {
        "target" if raw.param("tag").is_some() => true,
        "target" if raw.param("kill").is_some() && !skill.target.friendly && !flag(raw, "queue")? => true,
        "performer" if raw.param("clear_rank_target").is_some() => true,
        scope => actor_scope(scope) && scope != "global" && raw.param("health_damage_blocks").is_some(),
    })
}

#[derive(Default)]
pub(crate) struct HeroResults {
    pub effects: Vec<Applied>,
    pub kills: Vec<ActorKey>,
    pub deferred: Vec<Pending>,
}

pub(crate) fn apply_hero_results(
    state: &mut BattleState, game: &GameData, skill: &Skill, source: ActorKey, rolls: &[EffectRoll],
    does_damage: bool, equipment: &mut crate::trinket_events::SkillEffects<'_>, counter: bool,
) -> Result<HeroResults, String> {
    let mut staged = HeroResults::default();
    if state.steam_qualification.is_none() {
        return Ok(staged);
    }
    let mut result_effects = Vec::new();
    for effect in &skill.effects {
        let raw = game.effect_source(&effect.name)?;
        if hero_result_effect(state, skill, source, raw)? {
            result_effects.push((effect, raw));
        }
    }
    let mut dispatched = BTreeSet::new();
    for roll in rolls {
        let attached = if skill.target.friendly { Vec::new() } else {
            crate::effects::skill_buff_entries(state, game, skill, source, roll, true, counter)?
        };
        for &(effect, raw) in &result_effects {
            let enabled = if roll.hit { effect.on_hit } else { effect.on_miss };
            if !enabled || effect.apply_once && !dispatched.insert(effect.name.clone()) {
                continue;
            }
            let kill = raw.param("kill").is_some();
            let pending = Pending {
                name: effect.name.clone(), performer: source, target: roll.target, roll: roll.roll,
                critical: roll.critical, critical_multiplier: roll.critical_multiplier,
                resolved_chance: None, individual_roll: false,
            };
            if flag(raw, "queue")? {
                staged.deferred.push(pending);
                continue;
            }
            for pending in expand(state, game, &pending)? {
                let target = pending.target;
                let victim = if kill {
                    state.actors.iter().find(|actor| actor.key == target).cloned()
                } else {
                    None
                };
                let result = crate::effects::apply_selected(state, game, skill, &pending, "Battle", true)?;
                if let Some(victim) = victim.filter(|_| result.accepted) {
                    if victim.hero.is_none() {
                        clear_hero_effect_kill(state, game, &victim)?;
                        if !state.actors.iter().any(|actor| actor.key == target) {
                            crate::lifecycle::killing_blow_against(state, game, skill, source, &victim)?;
                        }
                        if does_damage && state.actors.iter().any(|actor| actor.key == target && actor.is_corpse())
                            && !crate::victory::all_enemies_dead(state)?
                        {
                            return Err("无法预测: scripted result kill and direct damage on a retained corpse".into());
                        }
                    } else {
                        crate::lifecycle::killing_blow_relief(state, game, skill, source)?;
                    }
                    staged.kills.push(target);
                }
                staged.effects.push(result);
            }
        }
        // The same collector appends equipment *after* the current
        // target's declared effects, before walking the next TargetData.
        for pending in equipment.plan_phase(source, roll.target, roll, true, &mut dispatched)? {
            if flag(game.effect_source(&pending.name)?, "queue")? {
                staged.deferred.push(pending);
            } else {
                staged.effects.extend(equipment.settle(state, game, skill, &pending)?);
            }
        }
        for pending in attached {
            let raw = game.effect_source(&pending.name)?;
            if flag(raw, "apply_once")? && !dispatched.insert(pending.name.clone()) { continue; }
            if flag(raw, "queue")? {
                staged.deferred.push(pending);
            } else {
                staged.effects.extend(dispatch(state, game, skill, &pending, "Battle", true)?);
            }
        }
    }
    Ok(staged)
}

pub(crate) fn clear_hero_effect_kill(
    state: &mut BattleState, game: &GameData, victim: &crate::battle_state::Actor,
) -> Result<(), String> {
    crate::lifecycle::clear_monster_effect_kills(state, game, &[victim.key])?;
    crate::monster_life::remove_result_linked_deaths(state)?;
    state.input_context.settled_result_deaths.insert(victim.key);
    Ok(())
}

pub(crate) fn result_target_removed(state: &BattleState, target: ActorKey) -> bool {
    (state.input_context.settled_result_deaths.contains(&target)
        || !state.input_context.settled_result_deaths.is_empty() && state.input_context.linked_deaths.contains(&target))
        && !state.actors.iter().any(|actor| actor.key == target)
}

pub(crate) fn for_each_recipient(
    state: &BattleState, scope: &str, performer: ActorKey, target: ActorKey, visit: impl FnMut(ActorKey),
) {
    let mut visit = visit;
    match scope {
        "target" => visit(target),
        "performer" | "global" => visit(performer),
        "performer_group" | "performer_group_other" => state.actors.iter()
            .filter(|actor| actor.key.side == performer.side
                && (scope == "performer_group" || actor.key != performer))
            .map(|actor| actor.key).for_each(visit),
        "target_group" | "target_enemy_group" | "target_group_other" => state.actors.iter()
            .filter(|actor| (actor.key.side == target.side) == (scope != "target_enemy_group")
                && (scope != "target_group_other" || actor.key != target))
            .map(|actor| actor.key).for_each(visit),
        scope if dd_data::combat::steam_adjacent_target(scope) =>
            adjacent_targets(state, scope, performer, target).into_iter().for_each(visit),
        _ => unreachable!(),
    }
}

pub(crate) fn party_scope(scope: &str) -> bool {
    matches!(scope, "performer_group" | "performer_group_other" | "target_group" | "target_group_other" | "target_enemy_group")
}

pub(crate) fn actor_scope(scope: &str) -> bool {
    matches!(scope, "target" | "performer" | "global" | "target_enemy_rank") || party_scope(scope)
        || dd_data::combat::steam_adjacent_target(scope) || dd_data::combat::steam_random_effect_target(scope)
}

fn adjacent_targets(
    state: &BattleState, scope: &str, performer: ActorKey, target: ActorKey,
) -> Vec<ActorKey> {
    let anchor = if scope.starts_with("performer_") { performer } else { target };
    let Some(actor) = state.actors.iter().find(|actor| actor.key == anchor) else { return Vec::new(); };
    let neighbors = adjacent_mask(actor.formation_mask, scope);
    // Unlike the party selector, adjacency asks for the Hero interface
    // even during control. Use the anchor's current mask in that vector.
    let side = if actor.hero.is_some() { Side::Heroes } else { Side::Monsters };
    state.actors.iter().filter(|candidate| candidate.key.side == side
            && candidate.key != anchor && candidate.formation_mask & neighbors != 0)
        .map(|candidate| candidate.key).collect()
}

fn adjacent_mask(mask: u32, scope: &str) -> u32 {
    let mask = mask & 0xF;
    if mask == 0 { return 0; }
    let front = (mask & mask.wrapping_neg()) >> 1;
    let behind = (1 << (u32::BITS - mask.leading_zeros())) & 0xF;
    if scope.ends_with("_front") { front }
    else if scope.ends_with("_behind") { behind }
    else { front | behind }
}

pub(crate) fn random_target(
    state: &mut BattleState, game: &GameData, raw: &dd_data::darkest::Record, scope: &str,
    performer: ActorKey, target: ActorKey,
) -> Result<Option<ActorKey>, String> {
    let candidates = match scope {
        "target_hero_random" | "target_enemy_random" => {
            let side = if scope == "target_hero_random" { Side::Heroes } else { Side::Monsters };
            // Full-party selection draws before it checks target eligibility.
            state.actors.iter().filter(|actor| actor.key.side == side).map(|actor| actor.key).collect()
        }
        _ => {
            let neighbors = adjacent_targets(state, scope, performer, target);
            let mut eligible = Vec::new();
            for key in neighbors {
                let actor = state.actors.iter().find(|actor| actor.key == key)
                    .ok_or("Adjacent effect recipient is absent")?;
                if crate::effects::target_eligible(state, game, actor, raw)? {
                    eligible.push(key);
                }
            }
            if eligible.len() <= 1 { return Ok(eligible.first().copied()); }
            eligible
        }
    };
    if candidates.is_empty() { return Ok(None); }
    let draw = Call::IntRange(0, candidates.len() as i32 - 1);
    let roll = state.rng.draw("Rules", "random effect recipient", draw)?;
    let index = roll.parse::<u32>()? as usize;
    candidates.get(index).copied().map(Some).ok_or_else(|| "Random effect index outside target party".into())
}

/// Resolve both actor identities before selecting a random target. A queued
/// entry with a missing reference is discarded without consuming any RNG.
/// The roster GUID of a controlled Hero remains stable across a side change.
fn reference(state: &BattleState, key: ActorKey) -> Option<ActorKey> {
    state.actors.iter().find(|a| a.key == key).or_else(|| {
        state.actors.iter().find(|a| a.hero.is_some() && a.key.guid == key.guid)
    }).map(|a| a.key)
}

/// Native expansion takes one snapshot before processing any recipient.
/// Only death permissions compact the list. Later trigger and payload gates
/// may skip an entry, but do not give its ordinal to the next actor.
pub(crate) fn expand(
    state: &mut BattleState, game: &GameData, pending: &Pending,
) -> Result<Vec<Pending>, String> {
    let raw = game.effect_source(&pending.name)?;
    let scope = if game.stock_effect_choice(&pending.name) == Some("performer") {
        "performer"
    } else {
        text(raw, "target")?
    };
    let Some(performer) = reference(state, pending.performer) else { return Ok(Vec::new()); };
    let Some(original) = reference(state, pending.target) else { return Ok(Vec::new()); };
    let mut candidates = Vec::new();
    if dd_data::combat::steam_random_effect_target(scope) {
        candidates.extend(random_target(state, game, raw, scope, performer, original)?);
    } else if scope == "target_enemy_rank" {
        let ranks = text(raw, "clear_rank_target")?;
        if ranks.is_empty() || !ranks.bytes().all(|b| (b'1'..=b'4').contains(&b)) {
            return Err("无法预测: invalid target_enemy_rank mask".into());
        }
        let mask = ranks.bytes().fold(0u32, |m, rank| m | 1 << (rank - b'1'));
        if state.actors.iter().any(|a| a.key == original && a.formation_mask & mask != 0) {
            candidates.push(original);
        }
    } else if actor_scope(scope) {
        for_each_recipient(state, scope, performer, original, |key| candidates.push(key));
    } else {
        return Err(format!("无法预测: non-actor effect target {scope}"));
    }
    let individual = raw.param("individual_target_actor_rolls").is_some()
        && flag(raw, "individual_target_actor_rolls")?;
    let mut recipients = Vec::with_capacity(candidates.len());
    let mut first = true;
    for target in candidates {
        let actor = state.actors.iter().find(|a| a.key == target).ok_or("Effect recipient missing")?;
        if !crate::effects::target_eligible(state, game, actor, raw)? {
            continue;
        }
        let individual_roll = individual && !first;
        first = false;
        // The later recipient gate checks the current class. A corpse
        // cannot receive positive stress or healing, but keeps its ordinal.
        if crate::effects::target_excludes_buffs(state, actor) {
            let mut blocked = false;
            for field in ["stress", "heal", "heal_percent"] {
                if raw.param(field).is_some() && crate::native_number::darkest(text(raw, field)?)? > 0.0 {
                    blocked = true;
                    break;
                }
            }
            if blocked { continue; }
        }
        recipients.push(Pending { performer, target, individual_roll, ..pending.clone() });
    }
    Ok(recipients)
}

/// Execute a single unexpanded actor entry. Keep the RNG stream and torch
/// callback behavior of the source (ordinary skill, queue, ActorDot, etc.).
pub(crate) fn dispatch(
    state: &mut BattleState, game: &GameData, skill: &Skill, pending: &Pending,
    stream: &str, settle_torch_barks: bool,
) -> Result<Vec<Applied>, String> {
    if state.steam_qualification.is_none() {
        let applied = if !settle_torch_barks && stream == "Battle" {
            crate::effects::apply_in_battle_queue(state, game, skill, pending)?
        } else {
            crate::effects::apply_with_stream(state, game, skill, pending, stream)?
        };
        return Ok(vec![applied]);
    }
    expand(state, game, pending)?.into_iter().map(|recipient| {
        crate::effects::apply_selected(state, game, skill, &recipient, stream, settle_torch_barks)
    }).collect()
}

/// Special callbacks keep their existing dispatchers. Ordinary effects are
/// independent of effect/class names and share the roll already in TargetData.
pub(crate) fn ordinary(
    state: &BattleState, game: &GameData, skill: &Skill, performer: ActorKey,
    roll: &EffectRoll, dispatched: &mut BTreeSet<String>,
) -> Result<Option<Vec<Pending>>, String> {
    if state.steam_qualification.is_none() {
        return Ok(None);
    }
    let mut effects = Vec::with_capacity(skill.effects.len());
    for effect in &skill.effects {
        let raw = game.effect_source(&effect.name)?;
        if raw.param("apply_with_result").is_some() && flag(raw, "apply_with_result")? {
            if hero_result_effect(state, skill, performer, raw)? {
                continue;
            }
            return Ok(None);
        }
        let scope = if effect.target == EffectTarget::Performer
            && game.stock_effect_choice(&effect.name) == Some("performer") {
            "performer"
        } else {
            text(raw, "target")?
        };
        let kill_gate = raw.param("requires_kill_target").is_some() && flag(raw, "requires_kill_target")?;
        let defer_once = skill.target.multi && kill_gate
            && performer.side == Side::Heroes && !skill.target.friendly && scope == "performer";
        if !effect.conditions.is_empty() && !crate::skill_buffs::instant(raw)?
            || !actor_scope(scope)
            || effect.name == "clear_corpses"
            || scope == "global" && raw.param("torch_increase").is_none() && raw.param("torch_decrease").is_none()
            || skill.target.multi && kill_gate && !defer_once
        {
            return Ok(None);
        }
        let enabled = if roll.hit { effect.on_hit } else { effect.on_miss };
        if enabled && (roll.hit || effect.name != "TentacleBuffSelf") {
            effects.push((effect, defer_once));
        }
    }
    if roll.critical != roll.critical_multiplier.is_some() {
        return Err("Missing original critical effect duration multiplier".into());
    }
    let mut result = Vec::new();
    for (effect, defer_once) in effects {
        // Only the first TargetData that passes the kill condition owns the
        // once slot. The Hero attack loop has the original damage outcomes.
        if effect.apply_once && !defer_once && !dispatched.insert(effect.name.clone()) {
            continue;
        }
        // A queue entry holds both original actors. The recipient list is
        // built only when the entry reaches its execution point.
        result.push(Pending {
            resolved_chance: None, individual_roll: false,
            name: effect.name.clone(), performer, target: roll.target, roll: roll.roll,
            critical: roll.critical, critical_multiplier: roll.critical_multiplier,
        });
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::adjacent_mask;

    #[test]
    fn adjacent_scopes_use_the_outside_edges_of_the_entire_body() {
        assert_eq!(adjacent_mask(0b0110, "target_adjacents"), 0b1001);
        assert_eq!(adjacent_mask(0b0110, "target_adjacent_front"), 0b0001);
        assert_eq!(adjacent_mask(0b0110, "target_adjacent_behind"), 0b1000);
        assert_eq!(adjacent_mask(0b0011, "performer_adjacent_random"), 0b0100);
        assert_eq!(adjacent_mask(0b1100, "performer_adjacent_random"), 0b0010);
        assert_eq!(adjacent_mask(0b1111, "target_adjacents"), 0);
        assert_eq!(adjacent_mask(0, "target_adjacents"), 0);
    }
}
