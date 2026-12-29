//! Buff callbacks run without an attack result. Equipment and Buffs enqueue
//! in that order, before any callback can change the set of active Buffs.
use super::*;
use crate::healing::HealResult;
use dd_data::mechanics::Activation;

pub(crate) fn start(
    state: &mut BattleState, game: &GameData, owner: &Actor,
) -> Result<(), String> {
    let pending = collect(state, game, owner, Activation::TURN_START)?;
    if pending.is_empty() { return Ok(()); }
    settle(state, game, pending, &mut Vec::new(), 0)?;
    if !crate::initiative::retains_turn(state, owner.key) {
        return Err("无法预测: turn-start callback replaced the current initiative".into());
    }
    Ok(())
}

pub(crate) fn end(
    state: &mut BattleState, game: &GameData, owner: &Actor,
    targets: &[ActorKey], heals: &mut Vec<HealResult>,
) -> Result<(), String> {
    // ActorDot can erase the initiative. Finish the phase with its captured
    // owner, including a carrier marked dead by the preceding burn tick.
    crate::actor_dot::finish_turn(state, game, owner)?;
    if state.steam_qualification.is_none() || state.context.phase == 0 { return Ok(()); }
    let equipment = crate::trinket_events::queue_turn_end(state, game, owner, targets)?;
    let pending = collect(state, game, owner, Activation::TURN_END)?;
    let first = heals.len();
    crate::trinket_events::settle_turn_end(state, game, owner, equipment, heals)?;
    settle(state, game, pending, heals, first)
}

fn collect(
    state: &mut BattleState, game: &GameData, owner: &Actor, field: &str,
) -> Result<Vec<Pending>, String> {
    let names = Resolver::new(game)?.turn_buff_effects(state, owner, field)?;
    // Each occurrence gets an independent Rules draw, even duplicate IDs.
    // Neither skill apply_once nor on_hit/on_miss participates in this queue.
    names.into_iter().map(|name| {
        game.effect_source(&name)?;
        let roll = state.rng.draw("Rules", format_args!("{field} {name}"), Call::Uniform)?
            .parse::<f32>()?;
        Ok(Pending {
            name, performer: owner.key, target: owner.key, roll, individual_roll: false,
            resolved_chance: None, critical: false, critical_multiplier: None,
        })
    }).collect()
}

fn settle(
    state: &mut BattleState, game: &GameData, pending: Vec<Pending>,
    heals: &mut Vec<HealResult>, first: usize,
) -> Result<(), String> {
    for entry in pending {
        for recipient in crate::effect_dispatch::expand(state, game, &entry)? {
            apply(state, game, recipient, heals)?;
        }
    }
    // Critical heal callbacks join the tail of the same FIFO.
    for heal in &heals[first..] {
        if let Some(roll) = heal.critical_stress_roll {
            self_stress_heal_without_skill(state, game, heal.target, "crit_heal_stress_heal", roll)?;
        }
    }
    Ok(())
}

fn apply(
    state: &mut BattleState, game: &GameData, mut p: Pending, heals: &mut Vec<HealResult>,
) -> Result<(), String> {
    let raw = game.effect_source(&p.name)?;
    let source = actor(state, p.performer)?;
    let target = actor(state, p.target)?;
    if p.individual_roll {
        p.roll = state.rng.draw("Battle", format_args!("{} separate recipient effect roll", p.name),
            Call::Uniform)?.parse::<f32>()?;
        p.individual_roll = false;
    }
    if raw.param("requires_kill_target").is_some() && flag(raw, "requires_kill_target")? {
        return Err(format!("无法预测: kill condition outside a skill ({})", p.name));
    }
    if trait_block_gate(state, game, raw, &target, "Battle")?.is_some()
        && crate::trait_turns::blocks_skill_effect(state, game, &target)?
    {
        return Ok(());
    }
    let resolver = Resolver::new(game)?;
    let chance = p.chance_in_context(&resolver, state, &source, &target, None, raw)?;
    p.resolved_chance = Some(chance);
    let only = |fields: &[&str]| raw.params.iter().all(|param| {
        matches!(param.name.as_str(), "name" | "target" | "chance" | "on_hit" | "on_miss"
            | "queue" | "apply_once" | "has_description" | "curio_result_type"
            | "individual_target_actor_rolls" | "crit_doesnt_apply_to_roll")
            || fields.contains(&param.name.as_str())
    });
    if raw.param("initiative_change").is_some() {
        apply_initiative(state, game, &target, &p, raw)?;
    } else if simple_cure(raw) {
        apply_simple_cure(state, game, None, &p, &source, &target, raw)?;
    } else if raw.param("immobilize").is_some() || raw.param("unimmobilize").is_some() {
        apply_immobilization(state, game, raw, None, &p, &source, &target)?;
    } else if raw.param("health_damage_blocks").is_some() {
        apply_health_damage_blocks(state, game, &target, raw, p.roll, chance)?;
    } else if raw.param("dotBurn").is_some() && only(&["dotBurn", "dot_irresistible"]) {
        burn(state, game, None, raw, &source, &target, &p)?;
    } else if raw.param("buff_ids").is_some() && raw.param("dotBurn").is_none() {
        crate::named_buffs::apply_turn_buff(state, game, &source, &target, &p, raw)?;
    } else if raw.param("healstress").is_some() && target.hero.is_some() && only(&["healstress"]) {
        if chance > p.roll {
            let amount = (resolver.stress_heal_factor_without_skill(state, &source, &target)?
                * number(raw, "healstress")?).round();
            finish_stress_heal(state, game, &target, &p.name, amount, Applied {
                name: p.name.clone(), target: p.target, cached_roll: p.roll, threshold: chance,
                accepted: true, stress_before: None, stress_after: None, buff: None,
            })?;
        }
    } else if raw.param("heal").is_some() != raw.param("heal_percent").is_some()
        && only(&["heal", "heal_percent", "source_heal_type", "can_crit_heal", "buff_duration_type"])
    {
        if chance > p.roll {
            heal(state, game, &source, &target, raw, heals)?;
        }
    } else {
        return Err(format!("无法预测: unsupported turn Buff effect ({})", p.name));
    }
    Ok(())
}

fn heal(
    state: &mut BattleState, game: &GameData, source: &Actor, target: &Actor,
    raw: &Record, heals: &mut Vec<HealResult>,
) -> Result<(), String> {
    let kind = raw.param("source_heal_type").map(|_| dd_data::combat::text(raw, "source_heal_type"))
        .transpose()?.unwrap_or("effect");
    crate::combat_config::Config::registered()?.steam_heal(kind)?;
    let percent = raw.param("heal_percent").is_some();
    let amount = number(raw, if percent { "heal_percent" } else { "heal" })?;
    if !amount.is_finite() { return Err("invalid turn effect heal amount".into()); }
    if amount <= 0.0 { return Ok(()); }
    let can_crit = raw.param("can_crit_heal").is_none() || flag(raw, "can_crit_heal")?;
    let resolver = Resolver::new(game)?;
    let stats = if target.hero.is_some() {
        let mut stats = resolver.context_healing(state, source, target, kind)?;
        stats.can_crit = can_crit;
        stats
    } else if source.key == target.key {
        resolver.monster_effect_healing_context(state, target, None, can_crit, kind)?
    } else {
        return Err("无法预测: turn Buff healing another Monster".into());
    };
    let amount = if percent { stats.maximum_hp * amount } else { amount };
    let healed = crate::healing::apply_with_game(state, game, target, stats, amount, "Battle", "turn Buff heal")?;
    if target.hero.is_some() {
        if healed.recovery_unavailable { crate::death_door::recover(state, game, target)?; }
        crate::hp_reaction011::after_heal(state, game, target, &healed)?;
        crate::hp_reaction011::cleanup_actor(state, game, target)?;
    }
    heals.push(healed);
    Ok(())
}
