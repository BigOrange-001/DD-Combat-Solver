//! Hit feedback uses the defender's local HP loss. Accumulate per hit,
//! then settle damage-based healing before reflection at the end of the skill.
use crate::{
    battle_state::{Actor, ActorKey, BattleState},
    combat_stats::Resolver,
    native_schema::Value,
};
use dd_data::combat::{GameData, Skill};

const DAMAGE_TYPE: u32 = 16;
const DAMAGE_SOURCE: u32 = 12;

pub(crate) fn accumulate(
    state: &mut BattleState,
    resolver: &Resolver<'_>,
    attacker: &Actor,
    defender: &Actor,
    skill: &Skill,
    raw_damage: f32,
    hp_before: f32,
) -> Result<(), String> {
    if raw_damage <= 0.0
        || (state.steam_qualification.is_none() && skill.tactical.boss.damage_heal.is_empty())
    {
        return Ok(());
    }
    let lost = hp_before - state.hp(defender.key)?;
    if lost <= 0.0 {
        return Ok(());
    }
    for family in &skill.tactical.boss.damage_heal {
        for recipient in state.actors.iter() {
            if !crate::monster_ai::matches_base_class(state, recipient, family) {
                continue;
            }
            if recipient.hero.is_some() {
                if state.steam_qualification.is_none()
                    || crate::lifecycle::hero_is_dead(state, recipient)?
                {
                    continue;
                }
            } else if state.hp(recipient.key)? <= 0.0 {
                continue;
            }
            let bits = state
                .input_context
                .pending_damage_healing
                .entry(recipient.key)
                .or_default();
            let total = f32::from_bits(*bits) + lost;
            if !total.is_finite() {
                return Err("invalid accumulated damage healing".into());
            }
            *bits = total.to_bits();
        }
    }
    if state.steam_qualification.is_none() {
        return Ok(());
    }
    // Steam 5ba636..5ba667 uses the defender's actual HP loss and its
    // flat stat-46 cache. The minimum is applied to each hit separately.
    let reflected = lost
        * resolver.effect_modifier(
            state,
            defender,
            attacker,
            skill,
            "damage_reflect_percent",
            "",
        )?;
    if reflected > 0.0 {
        let bits = state
            .input_context
            .pending_reflection
            .entry(attacker.key)
            .or_insert(0);
        let sum = f32::from_bits(*bits) + reflected.max(1.0);
        if !sum.is_finite() {
            return Err("无法预测: invalid accumulated reflected damage".into());
        }
        *bits = sum.to_bits();
    }
    Ok(())
}

pub(crate) fn settle(
    state: &mut BattleState,
    game: &GameData,
    healing: &mut Vec<crate::healing::HealResult>,
) -> Result<Vec<ActorKey>, String> {
    let amounts = std::mem::take(&mut state.input_context.pending_damage_healing);
    if !amounts.is_empty() {
        let resolver = Resolver::new(game)?;
        for recipient in state.actors.clone().iter() {
            let Some(&bits) = amounts.get(&recipient.key) else {
                continue;
            };
            let amount = f32::from_bits(bits).round();
            if amount <= 0.0 {
                continue;
            }
            let stats = if recipient.hero.is_some() {
                if crate::lifecycle::hero_is_dead(state, recipient)? {
                    continue;
                }
                let mut stats =
                    resolver.context_healing(state, recipient, recipient, "damage_heal")?;
                stats.can_crit = false;
                stats
            } else {
                if state.hp(recipient.key)? <= 0.0 {
                    continue;
                }
                resolver.damage_healing(state, recipient)?
            };
            let outcome = crate::healing::apply_with_game(
                state,
                game,
                recipient,
                stats,
                amount,
                "Rules",
                "attack damage healing",
            )?;
            if recipient.hero.is_some() {
                if outcome.recovery_unavailable {
                    crate::death_door::recover(state, game, recipient)?;
                }
                crate::hp_reaction011::after_heal(state, game, recipient, &outcome)?;
            }
            healing.push(outcome);
        }
    }
    let mut pending = std::mem::take(&mut state.input_context.pending_reflection);
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let actors = state.actors.clone();
    let resolver = Resolver::new(game)?;
    let mut dead = Vec::new();
    let mut door_entries = Vec::new();
    // Native phase 36 (76a2e5) traverses the live Hero vector followed by
    // Monsters, clears the accumulator even on a dead actor, and does not
    // reflect this damage again. Its HP callback receives the Rules RNG.
    for target in actors.iter() {
        let Some(bits) = pending.remove(&target.key) else {
            continue;
        };
        let before = state.hp(target.key)?;
        let hero = target.hero.is_some();
        if hero && crate::lifecycle::hero_is_dead(state, target)?
            || !hero && before <= 0.0 && !crate::monster_life::awaits_death_skill(state, target)
        {
            continue;
        }
        let raw = f32::from_bits(bits).round();
        let damage = (resolver.dot_damage_factor(state, target)? * raw).round();
        if crate::health_damage_block::consume(state, target, damage, DAMAGE_TYPE)? {
            continue;
        }
        if hero {
            if damage <= 0.0 {
                continue;
            }
            if before == 0.0 {
                crate::death_door::survive_reflection(state, game, target)?;
            } else if damage >= before {
                let pending = crate::death_door::plan_entry(state, game, target)?;
                door_entries.push(crate::death_door::commit_entry(state, game, &pending)?);
            } else {
                write_hp(state, target, before - damage)?;
            }
            write_source(state, target)?;
            crate::hp_reaction011::after_damage(state, game, target, before, true)?;
        } else {
            // Kind 16 is flagged as direct for the Monster damage gate.
            if target
                .definition
                .mechanics
                .boss
                .restrictions
                .no_direct_damage
            {
                continue;
            }
            let doc = game.monster_document_ref(&target.class)?;
            if [
                "controller",
                "companion",
                "captor_empty",
                "captor_full",
                "hp_reaction",
            ]
            .iter()
            .any(|name| doc.records_keyed(name).next().is_some())
            {
                return Err("无法预测: reflected damage in a special Monster HP callback".into());
            }
            let after = before - damage.max(0.0);
            crate::shared_health::write_hp(state, target, after)?;
            write_source(state, target)?;
            crate::monster_life::damage(state, target.key, DAMAGE_TYPE, false)?;
            if after <= 0.0 && !crate::monster_life::awaits_death_skill(state, target) {
                crate::monster_life::local_death_reactions(state, game, None, target)?;
                if crate::shared_health::member(target) {
                    crate::shared_health::defer_death(state, target.key);
                } else {
                    crate::monster_life::start_damage_death(state, game, target)?;
                    crate::dots::request_monster_death_wildfire(state, game, &resolver, target, 0)?;
                    dead.push(target.key);
                }
            }
        }
    }
    if !pending.is_empty() {
        return Err("无法预测: reflection pending on a removed actor".into());
    }
    for entered in door_entries {
        crate::death_door::apply_dot_pressure(state, game, &entered)?;
    }
    Ok(dead)
}

fn write_hp(state: &mut BattleState, target: &Actor, hp: f32) -> Result<(), String> {
    state.properties.set(
        &target.document,
        &format!("{}/current_hp", target.actor_path),
        Value::Float32 {
            bits: hp.to_bits(),
            value: f64::from(hp),
        },
    )
}

fn write_source(state: &mut BattleState, target: &Actor) -> Result<(), String> {
    for (field, value) in [
        ("damage_source_data", 0),
        ("damage_source_type", DAMAGE_SOURCE),
        ("damage_type", DAMAGE_TYPE),
    ] {
        state.properties.set(
            &target.document,
            &format!("{}/{field}", target.actor_path),
            Value::Uint32(value),
        )?;
    }
    Ok(())
}
