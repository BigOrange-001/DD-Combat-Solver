//! Limited ordinary mark, poison and stun effects, including the
//! original accepted-stun timer and consecutive-count transition.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    skill_buffs::stat_buff_node,
};
use dd_data::{combat::{GameData, Skill}, darkest::Record};
pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    actor: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    apply_record(state, game, skill, p, actor, target, game.effect_source(&p.name)?)
}

pub(crate) fn apply_record(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    actor: &Actor, target: &Actor, raw: &Record,
) -> Result<Applied, String> {
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "tag",
        "stun",
        "duration",
        "on_hit",
        "on_miss",
        "queue",
        "dotPoison",
        "dot_irresistible",
        "dotShuffle",
        "can_apply_on_death",
        "apply_once",
        "buff_duration_type",
        "has_description",
        "crit_doesnt_apply_to_roll",
    ];
    let poisoning = raw.param("dotPoison").is_some();
    let shuffling = raw.param("dotShuffle").is_some();
    let steam_self_mark = state.steam_qualification.is_some() && actor.key.side == Side::Heroes
        && actor.key == target.key && raw.param("tag").is_some()
        && dd_data::combat::text(raw, "target")? == "performer"
        && crate::effects::flag(raw, "queue")?;
    // The combat-stat handler validates every inline stat before invoking the
    // tag suboperation with the same cached roll.
    let steam_hostile_mark = state.steam_qualification.is_some() && actor.key.side != target.key.side;
    let compound_tag = (steam_self_mark || steam_hostile_mark || state.input_context.stop_at_settlement
        || crate::stat_effect::steam_monster_ally_buff(state, actor, target))
        && raw.param("combat_stat_buff").is_some() && raw.param("tag").is_some();
    let ordinary_hero_attack = actor.key.side == Side::Heroes && target.key.side == Side::Monsters
        && (raw.param("tag").is_some() || raw.param("stun").is_some() || poisoning);
    // Native d8753f..d876d8 has no party-side branch. Keep the existing
    // ordinary status shapes; add only a friendly Hero's noncritical tag.
    let friendly_hero_mark = actor.hero.is_some() && actor.key.side == target.key.side
        && skill.target.friendly && raw.param("tag").is_some();
    let friendly_monster_mark = compound_tag && actor.key.side == Side::Monsters
        && target.key.side == Side::Monsters;
    let bulwark_self_mark = actor.class == "crusader"
        && actor.hero.is_some() && actor.key == target.key
        && skill.id == "bulwark_of_faith" && p.name == "Crusader Bulwark Mark"
        && dd_data::combat::text(raw, "target")? == "performer"
        && crate::effects::flag(raw, "queue")?;
    // Intimidate queues a separate mark on the performer after a hit.
    // The native tag check and Buff constructor operate on that resolved actor.
    let intimidate_self_mark = actor.hero.is_some()
        && actor.key == target.key && actor.class == "leper" && skill.id == "intimidate"
        && p.name == "Leper Intimidate Mark" && !skill.target.friendly
        && !skill.target.multi && !skill.target.random && raw.param("tag").is_some()
        && dd_data::combat::text(raw, "target")? == "performer"
        && crate::effects::flag(raw, "on_hit")? && !crate::effects::flag(raw, "on_miss")?
        && crate::effects::flag(raw, "queue")?;
    // The registered tag stat (1) does not scale duration on a critical hit.
    // EffectApply still adjusts its cached roll before the strict tag check.
    let hostile_single_mark = p.critical && raw.param("tag").is_some()
        && actor.key.side != target.key.side
        && !skill.target.friendly && (!skill.target.multi || state.input_context.stop_at_settlement)
        && !skill.target.random
        && raw.param("target").is_some_and(|v| v.values.len() == 1 && v.values[0].text == "target");
    let steam_target = state.steam_qualification.is_some();
    if !steam_target && ((!ordinary_hero_attack && !friendly_hero_mark && !friendly_monster_mark && !intimidate_self_mark && !bulwark_self_mark
        && !steam_self_mark
        && (actor.key.side != Side::Monsters || target.key.side != Side::Heroes))
        || (p.critical && !poisoning && raw.param("stun").is_none()
            && !hostile_single_mark && !intimidate_self_mark)
        || !steam_self_mark && raw.param("apply_once").is_some()
            && crate::effects::flag(raw, "apply_once")?)
        || raw
            .params
            .iter()
            .any(|v| !allowed.contains(&v.name.as_str()) &&
                !(steam_target && raw.param("tag").is_some() && v.name == "apply_with_result") &&
                !(compound_tag && (v.name == "combat_stat_buff"
                    || crate::stat_effect::inline_combat_stat_field(&v.name))))
        || [
            raw.param("tag").is_some(),
            raw.param("stun").is_some(),
            poisoning,
            shuffling,
        ]
        .into_iter()
        .filter(|b| *b)
        .count()
            != 1
    {
        return Err("无法预测: nonordinary Monster mark/stun effect".into());
    }
    let number = |key: &str| crate::native_number::darkest(dd_data::combat::text(raw, key)?);
    let resolver = Resolver::new(game)?;
    if shuffling {
        let steam = state.steam_qualification.is_some();
        if !steam && (!state.input_context.stop_at_settlement || actor.hero.is_some() || target.hero.is_none()) {
            return Err("无法预测: alternate shuffle DOT".into());
        }
        let resistance = if steam && raw.param("dot_irresistible").is_some() && crate::effects::flag(raw, "dot_irresistible")? {
            0.0
        } else { resolver.effect_resistance(state, actor, target, skill, "move")? };
        let threshold = (resolver.effect_modifier(state, actor, target, skill, "move_chance", "")?
            + p.base_chance(raw)?) - resistance;
        let roll = crate::effects::adjusted_roll(game, raw, p)?;
        let accepted = threshold >= roll;
        let buff = if accepted {
            // Steam 4c5ddc/4ca310 use the shuffle-specific duration cache,
            // the attack's critical multiplier and the normal attachment modifier.
            let amount = number("dotShuffle")?;
            let base_duration = number("duration")?;
            let multiplier = p.critical_multiplier.unwrap_or(1.0);
            let given = resolver.effect_modifier(state, actor, target, skill, "shuffle_dot_duration_percent", "")?;
            let received = resolver.effect_modifier(state, target, actor, skill, "shuffle_dot_duration_received_percent", "")?;
            let attachment = resolver.attachment_duration_modifier(state, actor, target, Some(skill), 0)?;
            let duration = (base_duration * ((multiplier + (given + received)) + attachment)).round();
            if !amount.is_finite() || amount.fract() != 0.0 || !base_duration.is_finite()
                || base_duration.fract() != 0.0 || !duration.is_finite() || duration >= i32::MAX as f32
            {
                return Err("invalid shuffle DOT duration".into());
            }
            if amount > 0.0 && duration > 0.0 {
                use crate::native_schema::Value;
                let mut row = stat_buff_node(35, "", amount, duration as i32, 1, 0, "");
                row.at_mut("duration_type")?.set(Value::String(crate::buffs::dot_clock(raw)?.into()))?;
                row.at_mut("source_guid")?.set(Value::Uint32(actor.key.guid))?;
                row.at_mut("source_class_id")?.set(Value::Uint32(dd_data::dson013::hash(&actor.class)))?;
                crate::buffs::append_rows(state, target, vec![row])?.into_iter().next()
            } else {
                None
            }
        } else { None };
        return Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: roll, threshold,
            accepted: buff.is_some(), stress_before: None, stress_after: None, buff });
    }
    if poisoning {
        return apply_poison(state, game, Some(skill), p, actor, target, raw);
    }
    if raw.param("stun").is_some() {
        return apply_stun(state, game, Some(skill), p, actor, target, raw);
    }
    let threshold = p.base_chance(raw)?;
    // Linux d8753f..d876d8 uses the same actor operation for either side:
    // chance > cached roll, GetCanBeTagged (d56f10: tag_blocked<=0), then
    // stat kind1/value1 with Effect+1cc duration through d8b280. There is
    // no Hero/Monster side branch or resistance/random draw in this path.
    // Native4ac453 marking is strict >.
    let roll = crate::effects::adjusted_roll(game, raw, p)?;
    let accepted = threshold > roll
        && resolver.effect_modifier(state, target, actor, skill, "tag_blocked", "")? <= 0.0;
    let mut buff = None;
    if accepted {
        let duration = if state.steam_qualification.is_some() {
            let bonus = resolver.attachment_duration_modifier(state, actor, target, Some(skill), 0)?;
            (number("duration")? * (1.0 + bonus)).round()
        } else {
            resolver.require_unmodified_buff_duration(state, target)?;
            resolver.require_unmodified_buff_duration(state, actor)?;
            number("duration")?
        };
        if number("tag")? != 1.0
            || duration < 1.0
            || duration.fract() != 0.0
            || duration >= i32::MAX as f32
        {
            return Err("无法预测: nonordinary mark amount/duration".into());
        }
        let mut row = stat_buff_node(1, "", 1.0, duration as i32, 1, 0, "");
        if raw.param("buff_duration_type").is_some() {
            let clock = dd_data::combat::text(raw, "buff_duration_type")?;
            let clock = crate::named_buffs::named_clock(Some(clock), 0, None);
            if !matches!(clock, "combat_end" | "after_turn" | "before_turn" | "quest_end")
                && !(steam_target && clock == "after_round") {
                return Err("无法预测: mark duration event".into());
            }
            row.at_mut("duration_type")?.set(crate::native_schema::Value::String(clock.into()))?;
        }
        buff = crate::buffs::append_rows(
            state,
            target,
            vec![row],
        )?
        .into_iter()
        .next();
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted,
        stress_before: None,
        stress_after: None,
        buff,
    })
}

/// 4c57c9 uses the same stun probability and timer for skill and queued
/// equipment effects, including a Hero as their own stun source.
pub(crate) fn apply_stun(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, p: &Pending,
    actor: &Actor, target: &Actor, raw: &Record,
) -> Result<Applied, String> {
    let number = |key| crate::native_number::darkest(dd_data::combat::text(raw, key)?);
    if number("stun")? != 1.0 {
        return Err("无法预测: nonordinary stun amount".into());
    }
    let mut chance = number("chance")?;
    let steam = state.steam_qualification.is_some();
    // 4c57b6 exits the single-player stun branch before resistance
    // evaluation and Actor::ApplyStun when the timer is already positive.
    if steam && state.properties.float(&target.document, &format!("{}/stunned", target.actor_path))? > 0.0 {
        return Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: p.roll,
            threshold: chance, accepted: false, stress_before: None, stress_after: None, buff: None });
    }
    let resolver = Resolver::new(game)?;
    let modifier = |stat, sub| match skill {
        Some(skill) => resolver.effect_modifier(state, actor, target, skill, stat, sub),
        None => resolver.stat_without_skill(state, actor, Some(target), stat, sub),
    };
    let resistance = match skill {
        Some(skill) => resolver.effect_resistance(state, actor, target, skill, "stun")?,
        None => resolver.effect_resistance_without_skill(state, actor, target, "stun")?,
    };
    if steam {
        chance = p.chance_in_context(&resolver, state, actor, target, skill, raw)?;
    }
    let threshold = (chance + modifier("stun_chance", "")?) - resistance;
    let roll = crate::effects::adjusted_roll(game, raw, p)?;
    let accepted = threshold >= roll;
    if accepted {
        crate::turns::apply_ordinary_stun(state, game, target)?;
    }
    Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: p.roll,
        threshold, accepted, stress_before: None, stress_after: None, buff: None })
}

/// 4c5bce applies poison with the same cached roll for skill and equipment effects.
pub(crate) fn apply_poison(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, p: &Pending,
    actor: &Actor, target: &Actor, raw: &Record,
) -> Result<Applied, String> {
    let steam = state.steam_qualification.is_some();
    let number = |key| crate::native_number::darkest(dd_data::combat::text(raw, key)?);
    let resolver = Resolver::new(game)?;
    let modifier = |owner, other, stat, sub| match skill {
        Some(skill) => resolver.effect_modifier(state, owner, other, skill, stat, sub),
        None => resolver.stat_without_skill(state, owner, Some(other), stat, sub),
    };
    let resistance = if steam && raw.param("dot_irresistible").is_some() && crate::effects::flag(raw, "dot_irresistible")? {
        0.0
    } else {
        match skill {
            Some(skill) => resolver.effect_resistance(state, actor, target, skill, "poison")?,
            None => resolver.effect_resistance_without_skill(state, actor, target, "poison")?,
        }
    };
    let mut chance = number("chance")?;
    if steam {
        chance = p.chance_in_context(&resolver, state, actor, target, skill, raw)?;
    }
    let threshold = (modifier(actor, target, "poison_chance", "")? + chance) - resistance;
    let roll = crate::effects::adjusted_roll(game, raw, p)?;
    let accepted = threshold >= roll;
    let mut buff = None;
    if accepted {
        if !steam {
            resolver.require_unmodified_buff_duration(state, actor)?;
            resolver.require_unmodified_buff_duration(state, target)?;
        }
        let given = |stat| modifier(actor, target, stat, "");
        let received = |stat| modifier(target, actor, stat, "");
        let base = number("dotPoison")?;
        let amount = (base * (given("hp_dot_poison_amount_percent")?
            + received("hp_dot_poison_amount_received_percent")?) + base).round();
        let multiplier = p.critical_multiplier.unwrap_or(1.0);
        if !multiplier.is_finite() || multiplier < 1.0 {
            return Err("无法预测: invalid critical DOT duration multiplier".into());
        }
        let given = given("hp_dot_poison_duration_percent")?;
        let received = received("hp_dot_poison_duration_received_percent")?;
        let duration_factor = if steam {
            // The original sums poison-specific duration slots first, then
            // adds the cached crit factor and the source's general duration.
            (multiplier + (given + received))
                + resolver.attachment_duration_modifier(state, actor, target, skill, 0)?
        } else {
            (multiplier + given) + received
        };
        let duration = (number("duration")? * duration_factor).round();
        if !amount.is_finite() || !duration.is_finite() || duration >= i32::MAX as f32
            || !steam && duration < 0.0
        {
            return Err("无法预测: poison amount/duration outside native range".into());
        }
        if (amount > 0.0 || steam && amount < 0.0) && duration > 0.0 {
            // Living corpses remain legal targets of this native HP DOT.
            buff = Some(crate::buffs::hp_dot_record(state, actor, target, amount, duration as i32, 4, raw)?);
        }
    }
    Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: p.roll,
        threshold, accepted, stress_before: None, stress_after: None, buff })
}
