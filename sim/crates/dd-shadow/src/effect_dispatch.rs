//! Expansion of ordinary Steam skill effects at a native TargetData boundary.
use crate::{
    action::EffectRoll,
    battle_state::{ActorKey, BattleState, Side},
    effects::{Applied, Pending, flag},
};
use dd_data::combat::{EffectTarget, GameData, Skill, text};
use dd_rng_exact::trace::Call;
use std::collections::BTreeSet;

fn hero_result_scope(
    state: &BattleState, skill: &Skill, source: ActorKey, raw: &dd_data::darkest::Record,
) -> Result<Option<&'static str>, String> {
    if raw.param("apply_with_result").is_none()
        || !flag(raw, "apply_with_result")?
        || !state.actors.iter().any(|actor| actor.key == source && actor.hero.is_some())
    {
        return Ok(None);
    }
    Ok(match text(raw, "target")? {
        "target" if raw.param("health_damage_blocks").is_some() || raw.param("tag").is_some() =>
            Some("target"),
        "target" if raw.param("kill").is_some() && !skill.target.friendly && !flag(raw, "queue")? =>
            Some("target"),
        "performer" if raw.param("clear_rank_target").is_some()
            || raw.param("health_damage_blocks").is_some() => Some("performer"),
        "performer_group" if raw.param("health_damage_blocks").is_some() => Some("performer_group"),
        _ => None,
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
    does_damage: bool,
) -> Result<HeroResults, String> {
    let mut staged = HeroResults::default();
    if state.steam_qualification.is_none() {
        return Ok(staged);
    }
    let mut result_effects = Vec::new();
    for effect in &skill.effects {
        let raw = game.effect_source(&effect.name)?;
        if let Some(scope) = hero_result_scope(state, skill, source, raw)? {
            result_effects.push((effect, raw, scope));
        }
    }
    if result_effects.is_empty() {
        return Ok(staged);
    }
    let mut dispatched = BTreeSet::new();
    for roll in rolls {
        for &(effect, raw, scope) in &result_effects {
            let enabled = if roll.hit { effect.on_hit } else { effect.on_miss };
            if !enabled || effect.apply_once && !dispatched.insert(&effect.name) {
                continue;
            }
            let kill = raw.param("kill").is_some();
            let mut targets = Vec::new();
            for_each_recipient(state, scope, source, roll.target, |target| targets.push(target));
            for target in targets {
                if result_target_removed(state, target) {
                    continue;
                }
                let pending = Pending {
                    name: effect.name.clone(), performer: source, target, roll: roll.roll,
                    critical: roll.critical, critical_multiplier: roll.critical_multiplier,
                    resolved_chance: None, individual_roll: false,
                };
                if flag(raw, "queue")? {
                    staged.deferred.push(pending);
                    continue;
                }
                let victim = if kill {
                    state.actors.iter().find(|actor| actor.key == target).cloned()
                } else {
                    None
                };
                let result = crate::effects::apply(state, game, skill, &pending)?;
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
        "target_group" | "target_enemy_group" => state.actors.iter()
            .filter(|actor| (actor.key.side == target.side) == (scope == "target_group"))
            .map(|actor| actor.key).for_each(visit),
        scope if dd_data::combat::steam_adjacent_target(scope) =>
            adjacent_targets(state, scope, performer, target).into_iter().for_each(visit),
        // Random selection belongs to effect execution, including queued
        // effects. Carry the reference forward without advancing Rules here.
        "target_adjacent_random" => visit(target),
        "performer_adjacent_random" | "target_hero_random" | "target_enemy_random" => visit(performer),
        _ => unreachable!(),
    }
}

pub(crate) fn skill_reenumerates_party(state: &BattleState, game: &GameData, skill: &Skill, performer: ActorKey) -> bool {
    state.steam_qualification.is_some() && performer.side == Side::Heroes && !skill.target.friendly
        && skill.effects.iter().any(|effect| {
            game.effect_source(&effect.name).is_ok_and(|raw| raw.param("summon_monsters").is_some())
        })
}

pub(crate) fn party_scope(scope: &str) -> bool {
    matches!(scope, "performer_group" | "performer_group_other" | "target_group" | "target_enemy_group")
}

fn adjacent_targets(
    state: &BattleState, scope: &str, performer: ActorKey, target: ActorKey,
) -> Vec<ActorKey> {
    let anchor = if scope.starts_with("performer_") { performer } else { target };
    let Some(actor) = state.actors.iter().find(|actor| actor.key == anchor) else { return Vec::new(); };
    let neighbors = adjacent_mask(actor.formation_mask, scope);
    state.actors.iter().filter(|candidate| candidate.key.side == anchor.side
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
    let draw = if matches!(scope, "target_hero_random" | "target_enemy_random") {
        Call::IntRange(0, candidates.len() as i32 - 1)
    } else {
        Call::IntN(candidates.len() as u32)
    };
    let roll = state.rng.draw("Rules", "random effect recipient", draw)?;
    let index = roll.parse::<u32>()? as usize;
    candidates.get(index).copied().map(Some).ok_or_else(|| "Random effect index outside target party".into())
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
            if hero_result_scope(state, skill, performer, raw)?.is_some() {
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
            || !matches!(scope, "target" | "performer" | "performer_group" | "performer_group_other" |
                "target_group" | "target_enemy_group" | "global")
                && !dd_data::combat::steam_adjacent_target(scope)
                && !dd_data::combat::steam_random_effect_target(scope)
            || effect.name == "clear_corpses"
            || scope == "global" && raw.param("torch_increase").is_none() && raw.param("torch_decrease").is_none()
            || skill.target.multi && kill_gate && !defer_once
        {
            return Ok(None);
        }
        let enabled = if roll.hit { effect.on_hit } else { effect.on_miss };
        if enabled && (roll.hit || effect.name != "TentacleBuffSelf") {
            effects.push((effect, scope, defer_once));
        }
    }
    if roll.critical != roll.critical_multiplier.is_some() {
        return Err("Missing original critical effect duration multiplier".into());
    }
    let mut result = Vec::new();
    for (effect, scope, defer_once) in effects {
        // Only the first TargetData that passes the kill condition owns the
        // once slot. The Hero attack loop has the original damage outcomes.
        if effect.apply_once && !defer_once && !dispatched.insert(effect.name.clone()) {
            continue;
        }
        let raw = game.effect_source(&effect.name)?;
        let individual = raw.param("individual_target_actor_rolls").is_some() && flag(raw, "individual_target_actor_rolls")?;
        let mut index = 0;
        let mut append = |target| {
            let individual_roll = individual && index > 0;
            index += 1;
            if result_target_removed(state, target) {
                return;
            }
            result.push(Pending {
                resolved_chance: None, individual_roll,
                name: effect.name.clone(), performer, target, roll: roll.roll,
                critical: roll.critical, critical_multiplier: roll.critical_multiplier,
            });
        };
        if party_scope(scope) && skill_reenumerates_party(state, game, skill, performer) {
            append(roll.target);
        } else {
            for_each_recipient(state, scope, performer, roll.target, append);
        }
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
