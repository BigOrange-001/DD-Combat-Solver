//! Expansion of ordinary Steam skill effects at a native TargetData boundary.
use crate::{
    action::EffectRoll,
    battle_state::{ActorKey, BattleState, Side},
    effects::{Applied, Pending, flag},
};
use dd_data::combat::{EffectTarget, GameData, Skill, text};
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
                        crate::lifecycle::clear_monster_effect_kills(state, game, &[target])?;
                        crate::monster_life::remove_result_linked_deaths(state)?;
                        if !state.actors.iter().any(|actor| actor.key == target) {
                            crate::lifecycle::killing_blow_against(state, game, skill, source, &victim)?;
                        }
                        if does_damage && state.actors.iter().any(|actor| actor.key == target && actor.is_corpse())
                            && !crate::victory::all_enemies_dead(state)?
                        {
                            return Err("无法预测: scripted result kill and direct damage on a retained corpse".into());
                        }
                        state.input_context.settled_result_deaths.insert(target);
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

pub(crate) fn result_target_removed(state: &BattleState, target: ActorKey) -> bool {
    (state.input_context.settled_result_deaths.contains(&target)
        || !state.input_context.settled_result_deaths.is_empty() && state.input_context.linked_deaths.contains(&target))
        && !state.actors.iter().any(|actor| actor.key == target)
}

fn for_each_recipient(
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
        _ => unreachable!(),
    }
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
        for_each_recipient(state, scope, performer, roll.target, |target| {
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
        });
    }
    Ok(Some(result))
}
