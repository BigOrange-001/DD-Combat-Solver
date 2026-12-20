//! Original effect healing and the historical empty Buff-transfer scope.
//! Steam Buff transfers use the shared native predicate and append path.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
};
use dd_data::combat::{GameData, Skill};
fn result(p: &Pending, threshold: f32, accepted: bool) -> Applied {
    Applied {
        name: p.name.clone(),
        target: p.target,
        cached_roll: p.roll,
        threshold,
        accepted,
        stress_before: None,
        stress_after: None,
        buff: None,
    }
}
pub fn heal(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
    raw: &dd_data::darkest::Record,
    stream: &str,
) -> Result<Applied, String> {
    let hero_self=target.key.side==Side::Heroes;
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    let percent_heal = steam && raw.param("heal_percent").is_some() && raw.param("heal").is_none();
    let simple_hero_heal = steam && performer.hero.is_some() && target.hero.is_some()
        && crate::effect_dispatch::actor_scope(dd_data::combat::text(raw, "target")?);
    let default_hero_source = (simple_hero_heal || (state.input_context.boss_rules()
        || steam && performer.class == "abomination" && skill.id == "transform") && skill.tactical.continue_turn)
        && raw.param("source_heal_type").is_none();
    let monster_source = state.input_context.boss_rules() && !hero_self
        && dd_data::combat::text(raw, "source_heal_type").ok() == Some("monster_skill");
    let ordinary_monster_self = steam && performer.key == target.key
        && performer.hero.is_none() && target.key.side == Side::Monsters;
    let shared_monster_heal = steam && crate::shared_health::member(target)
        && crate::effect_dispatch::actor_scope(dd_data::combat::text(raw, "target")?);
    let hero_monster_heal = steam && performer.key.side == Side::Heroes && performer.hero.is_some()
        && target.key.side == Side::Monsters && target.hero.is_none()
        && dd_data::combat::text(raw, "target")? == "target";
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "heal",
        "can_crit_heal",
        "on_hit",
        "on_miss",
        "queue",
        "has_description",
    ];
    let pod_heal = state.input_context.boss_rules() && p.name == "Egg Heal Hero"
        && performer.class == "ancestor_pod_D" && target.hero.is_some() && !p.critical;
    let omitted_monster_curio_label = steam && !hero_self && raw.param("curio_result_type").is_none();
    if !pod_heal && ((!simple_hero_heal && !hero_monster_heal && !shared_monster_heal && performer.key != target.key)
        || (if steam && hero_self { crate::lifecycle::hero_is_dead(state, target)? }
            else { state.hp(target.key)? <= 0.0 })
        || (p.critical && !hero_self && !ordinary_monster_self && !hero_monster_heal && !shared_monster_heal
            && !state.input_context.boss_rules())
        || !simple_hero_heal && !shared_monster_heal && dd_data::combat::text(raw, "target")? != if performer.key == target.key { "performer" } else { "target" }
        || (!simple_hero_heal && !omitted_monster_curio_label && dd_data::combat::text(raw, "curio_result_type")? != "positive")
        || raw
            .params
            .iter()
            .any(|v| !allowed.contains(&v.name.as_str())
                && !((hero_self || monster_source || steam) && v.name == "source_heal_type")
                && !(percent_heal && v.name == "heal_percent")
                && !(steam && matches!(v.name.as_str(), "apply_once" | "crit_doesnt_apply_to_roll" |
                    "can_apply_on_death" | "can_apply_on_corpse")))
        || (hero_self && !simple_hero_heal && (skill.target.multi
            || !default_hero_source && dd_data::combat::text(raw,"source_heal_type")? != "hero_skill")))
        || pod_heal && (dd_data::combat::text(raw, "target")? != "target"
            || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str())))
    {
        return Err("无法预测: nonordinary self actor effect heal".into());
    }
    let chance = p.base_chance(raw)?;
    let roll = if simple_hero_heal || ordinary_monster_self || hero_monster_heal || shared_monster_heal {
        crate::effects::adjusted_roll(game, raw, p)?
    } else {
        p.roll
    };
    if !chance.is_finite() || !roll.is_finite() {
        return Err("无法预测: nonfinite effect heal chance/roll".into());
    }
    if chance <= roll {
        return Ok(result(p, chance, false));
    }
    // Initialize this effect flag, independently of the parent skill.
    let can_crit = raw.param("can_crit_heal").is_none() || crate::effects::flag(raw, "can_crit_heal")?;
    let key = if percent_heal { "heal_percent" } else { "heal" };
    let amount = crate::native_number::darkest(dd_data::combat::text(raw, key)?)?;
    if !amount.is_finite() || !steam && (amount <= 0.0 || amount.fract() != 0.0 || amount >= i32::MAX as f32) {
        return Err("无法预测: invalid effect healing amount".into());
    }
    // Gate on a strictly positive float, before
    // receiving bonuses or a critical roll. Rounding is in the receiver.
    if amount <= 0.0 { return Ok(result(p, chance, false)); }
    //4adc08->469520->Monster virtual198 (5de6c0). Source defaults to6,
    //`effect`, at4d8678; it is independent of the incoming attack's crit.
    let resolver=Resolver::new(game)?;
    let source = raw.param("source_heal_type").map(|_| dd_data::combat::text(raw, "source_heal_type"))
        .transpose()?.unwrap_or("effect");
    if steam { crate::combat_config::Config::registered()?.steam_heal(source)?; }
    let stats = if pod_heal {
        let received = resolver.effect_modifier(state, target, target, skill, "hp_heal_received_percent", source)?;
        crate::combat_stats::HealingStats {
            maximum_hp: resolver.hp_reaction_maximum(state, target)?,
            percent: 1.0 + received, flat: 0.0, can_crit, source: source.into(),
            received_flat: resolver.effect_modifier(state, target, target, skill, "hp_heal_amount_received", source)?,
            critical_add: 0.0, critical_multiplier: 0.0,
        }
    } else if hero_self {
        // Linuxd88a7a..d88aa1 forwards Effect source/can-crit to the same
        // Actor heal for hostile Judgement too; no friendly/self-only skill
        // classification is an argument to this native effect operation.
        // The effect owns the critical-heal flag. The enclosing skill
        // can belong to a different actor, for example in an on-hit callback.
        resolver.healing_for_source(state, performer, target, skill, source, can_crit)?
    } else {
        resolver.monster_effect_healing(state, performer, target, skill, can_crit, source)?
    };
    // The original passes the floating-point percent of the recipient's
    // maximum into the same heal routine, before applying heal modifiers.
    let raw_amount = if percent_heal { stats.maximum_hp * amount } else { amount };
    if !raw_amount.is_finite() { return Err("无法预测: nonfinite scaled effect heal".into()); }
    let healed=crate::healing::apply_with_game(
        state,
        game,
        target,
        stats,
        raw_amount,
        stream,
        format_args!("{}: original self actor effect heal", p.name),
    )?;
    if hero_self && healed.recovery_unavailable {
        if !steam {
            return Err("无法预测: self Hero effect heal recovery/critical stress not aligned".into());
        }
        let queued_critical = simple_hero_heal && healed.critical_stress_roll.is_some()
            && crate::effects::flag(raw, "queue")?;
        crate::death_door::recover_with_stream(state, game, target, stream, queued_critical)?;
    }
    if steam && target.hero.is_none() && healed.hp_before > 0.0 && healed.hp_after <= 0.0
        && !crate::monster_life::awaits_death_skill(state, target)
    {
        state.input_context.monster_effect_deaths.push(target.key);
    }
    if steam && hero_self {
        crate::hp_reaction011::after_heal(state, game, target, &healed)?;
        crate::hp_reaction011::cleanup_actor(state, game, target)?;
    }
    let mut applied = result(p, chance, true);
    if let Some(roll) = healed.critical_stress_roll {
        // The native heal callback enqueues relief at the back of the FIFO.
        if steam && (pod_heal || simple_hero_heal)
            && let Some(rows) = state.input_context.effect_heal_relief.as_mut()
        {
            rows.push((target.key, roll.to_bits()));
            return Ok(applied);
        }
        // Judgement has one queued effect. Its named self stress relief
        // enters the same FIFO through 5eda80 without a Skill argument.
        let ordinary_judgement = skill.id == "judgement" && skill.effects.len() == 1
            && crate::effects::flag(raw, "queue")?;
        let immediate_self_heal = steam && hero_self && skill.target.friendly
            && !crate::effects::flag(raw, "queue")?
            && skill.effects.first().is_some_and(|effect| effect.name == p.name)
            && skill.effects.iter().skip(1).all(|effect| game.effect_source(&effect.name)
                .and_then(|raw| crate::effects::flag(raw, "queue")) == Ok(true));
        if !(ordinary_judgement || immediate_self_heal || percent_heal
            || simple_hero_heal && crate::effects::flag(raw, "queue")?) {
            return Err(format!("无法预测: {} {} critical effect heal stress not aligned", skill.id, p.name));
        }
        let stress = crate::effects::self_stress_heal_without_skill(
            state, game, target.key, "crit_heal_stress_heal", roll,
        )?;
        applied.stress_before = stress.stress_before;
        applied.stress_after = stress.stress_after;
    }
    Ok(applied)
}
pub fn empty_blight_transfer(
    state: &mut BattleState,
    game: &GameData,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    let raw = game.effect_source(&p.name)?;
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "steal_buff_stat_type",
        "on_hit",
        "on_miss",
        "queue",
    ];
    let kind=dd_data::combat::text(raw,"steal_buff_stat_type")?;
    let legacy=performer.key.side==Side::Monsters && target.key.side==Side::Heroes && kind=="hp_dot_poison";
    let friendly=performer.key.side==Side::Heroes && target.key.side==Side::Heroes && performer.key!=target.key
        && ((p.name=="Flag Steal Bleed" && kind=="hp_dot_bleed")
            ||(p.name=="Flag Steal Blight" && kind=="hp_dot_poison"))
        && crate::effects::flag(raw,"queue")? && crate::effects::flag(raw,"on_hit")? && !crate::effects::flag(raw,"on_miss")?;
    if (!legacy && !friendly)
        || p.critical && !(legacy && state.input_context.boss_rules())
        || dd_data::combat::text(raw, "target")? != "target"
        || dd_data::combat::text(raw, "curio_result_type")? != "positive"
        || raw
            .params
            .iter()
            .any(|v| !allowed.contains(&v.name.as_str()))
    {
        return Err("无法预测: nonordinary blight transfer effect".into());
    }
    let chance = crate::native_number::darkest(dd_data::combat::text(raw, "chance")?)?;
    if !chance.is_finite() || !p.roll.is_finite() {
        return Err("无法预测: nonfinite transfer chance/roll".into());
    }
    let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let accepted = chance > roll; //4ae857 strict cached roll.
    if accepted && Resolver::new(game)?.has_buff_stat(state, target, kind)? {
        return Err("无法预测: nonempty blight transfer attachment/removal not aligned".into());
    }
    //4b2570 filters only the stat enum;464820 attaches/removes nothing when
    //the selected vector is empty. No RNG or GUID is consumed by this path.
    Ok(result(p, chance, accepted))
}
