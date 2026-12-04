//! Expansion of ordinary Steam skill effects at a native TargetData boundary.
use crate::{
    action::EffectRoll,
    battle_state::{ActorKey, BattleState},
    effects::{Pending, flag},
};
use dd_data::combat::{EffectTarget, GameData, Skill, text};
use std::collections::BTreeSet;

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
        let scope = if effect.target == EffectTarget::Performer
            && game.stock_effect_choice(&effect.name) == Some("performer") {
            "performer"
        } else {
            text(raw, "target")?
        };
        if raw.param("apply_with_result").is_some() && flag(raw, "apply_with_result")?
            || !effect.conditions.is_empty() && !crate::skill_buffs::instant(raw)?
            || !matches!(scope, "target" | "performer" | "performer_group" | "performer_group_other" |
                "target_group" | "target_enemy_group" | "global")
            || effect.name == "clear_corpses"
            || scope == "global" && raw.param("torch_increase").is_none() && raw.param("torch_decrease").is_none()
            || skill.target.multi && raw.param("requires_kill_target").is_some()
        {
            return Ok(None);
        }
        let enabled = if roll.hit { effect.on_hit } else { effect.on_miss };
        if enabled && (roll.hit || effect.name != "TentacleBuffSelf") {
            effects.push((effect, scope));
        }
    }
    if roll.critical != roll.critical_multiplier.is_some() {
        return Err("Missing original critical effect duration multiplier".into());
    }
    let mut result = Vec::new();
    for (effect, scope) in effects {
        if effect.apply_once && !dispatched.insert(effect.name.clone()) {
            continue;
        }
        let raw = game.effect_source(&effect.name)?;
        let individual = raw.param("individual_target_actor_rolls").is_some() && flag(raw, "individual_target_actor_rolls")?;
        let mut index = 0;
        let mut append = |target| {
            let individual_roll = individual && index > 0;
            index += 1;
            result.push(Pending {
                resolved_chance: None, individual_roll, name: effect.name.clone(), performer, target, roll: roll.roll,
                critical: roll.critical, critical_multiplier: roll.critical_multiplier,
            });
        };
        match scope {
            "target" => append(roll.target),
            "performer" | "global" => append(performer),
            "performer_group" | "performer_group_other" => {
                for actor in state.actors.iter().filter(|a| a.key.side == performer.side) {
                    if scope == "performer_group" || actor.key != performer {
                        append(actor.key);
                    }
                }
            }
            "target_group" | "target_enemy_group" => {
                for actor in state.actors.iter() {
                    if (actor.key.side == roll.target.side) == (scope == "target_group") {
                        append(actor.key);
                    }
                }
            }
            _ => unreachable!(),
        }
    }
    Ok(Some(result))
}
