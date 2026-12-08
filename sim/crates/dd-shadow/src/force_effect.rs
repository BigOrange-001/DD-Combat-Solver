//! Original Steam 4c7632 (legacy 4ad078) chooses a shuffled destination before the move resistance
//! test. Direct push/pull uses the signed parsed distance and no extra draw.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
};
use dd_data::{combat::{GameData, Skill, Target, text}, darkest::Record};
use dd_rng_exact::trace::Call;

/// Target enum 7 and Effect+330. The dispatcher tests the hit
/// recipient's complete formation mask before considering death permissions.
pub(crate) fn enemy_rank_mask(raw: &Record) -> Result<u32, String> {
    let allowed = ["name", "target", "clear_rank_target", "chance", "push", "pull",
        "on_hit", "on_miss", "apply_once", "can_apply_on_death", "queue"];
    if text(raw, "target")? != "target_enemy_rank"
        || raw.param("push").is_some() == raw.param("pull").is_some()
        || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
    {
        return Err("无法预测: unsupported rank-targeted forced movement".into());
    }
    let operand = text(raw, "clear_rank_target")?;
    let ranks = Target::parse(operand)?;
    if !operand.bytes().all(|byte| (b'1'..=b'4').contains(&byte)) || ranks.ranks.is_empty() {
        return Err("无法预测: invalid enemy rank mask for forced movement".into());
    }
    Ok(ranks.ranks.into_iter().fold(0, |mask, rank| mask | 1 << (rank - 1)))
}

pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
    stream: &str,
) -> Result<Applied, String> {
    let raw = game.effect_source(&p.name)?;
    let allowed = [
        "name",
        "target",
        "chance",
        "curio_result_type",
        "push",
        "pull",
        "shuffletarget",
        "shuffleparty",
        "instant_shuffle",
        "on_hit",
        "on_miss",
        "can_apply_on_death",
        "apply_once",
        "queue",
        "is_trigger_effect",
        "has_description",
    ];
    let target_kind = text(raw, "target")?;
    let steam = state.steam_qualification.is_some();
    let rank_target = if steam && target_kind == "target_enemy_rank" {
        Some(enemy_rank_mask(raw)?)
    } else {
        None
    };
    let party_shuffle = raw.param("shuffleparty");
    // The parser sets the same target-shuffle enum as .shuffletarget,
    // plus +224 for immediate physical reranking without move resistance.
    let instant_shuffle = raw.param("instant_shuffle").is_some();
    if instant_shuffle && !steam {
        return Err("无法预测: unaligned immediate shuffle definition".into());
    }
    let equipment_shuffle = raw.param("is_trigger_effect").is_some();
    if equipment_shuffle {
        crate::trinket_events::qualify_dodge_shuffle(raw)?;
        if state.steam_qualification.is_none() {
            return Err("无法预测: dodge equipment shuffle outside Steam battle".into());
        }
    }
    let own_shuffle = (state.input_context.boss_rules() || state.steam_qualification.is_some())
        && party_shuffle.is_some()
        && performer.key.side == Side::Monsters && performer.key == target.key
        && dd_data::combat::text(raw, "target")? == "performer";
    let own_shuffle_target = state.input_context.boss_rules() && raw.param("shuffletarget").is_some()
        && performer.key == target.key && dd_data::combat::text(raw, "target")? == "performer";
    let grouped_target_shuffle = steam && raw.param("shuffletarget").is_some()
        && crate::effect_dispatch::party_scope(target_kind);
    // Hostile party shuffle is an Effect operation shared by all skills.
    let hostile_shuffle = performer.key.side != target.key.side
        && (steam || performer.key.side == Side::Monsters)
        && dd_data::combat::text(raw, "target")? == "target";
    if !own_shuffle && !own_shuffle_target
        && (performer.key.side == target.key.side && !instant_shuffle
            || target_kind != "target" && rank_target.is_none() && !grouped_target_shuffle)
        || raw.params.iter().any(|v| !allowed.contains(&v.name.as_str())
            && !(rank_target.is_some() && v.name == "clear_rank_target"))
        || ["push", "pull", "shuffletarget", "shuffleparty", "instant_shuffle"]
            .iter()
            .filter(|k| raw.param(k).is_some())
            .count()
            != 1
    {
        return Err("无法预测: nonordinary forced move effect".into());
    }
    let actors = state.actors.clone();
    let party = actors.iter()
        .filter(|a| a.key.side == target.key.side)
        .collect::<Vec<_>>();
    let steam_monsters = steam && (state.route_loot.is_some() || party_shuffle.is_some())
        && target.key.side == Side::Monsters;
    let pending_ranks = steam && instant_shuffle && target.key.side == Side::Monsters
        && state.input_context.replacement_ranks_dirty;
    let mut width = 0u32;
    let contiguous = party.iter().all(|actor| {
        let size = u32::from(actor.definition.size);
        if steam_monsters && size == 0 {
            return actor.formation_mask == 0;
        }
        let valid = size > 0 && width + size <= 4 && (size == 1 || steam_monsters)
            && if steam && party_shuffle.is_some() || pending_ranks {
                let rank = actor.formation_mask.trailing_zeros();
                rank + size <= 4 && actor.formation_mask == ((1 << size) - 1) << rank
            } else {
                actor.formation_mask == ((1 << size) - 1) << width
            };
        width += size;
        valid
    });
    if party.is_empty() || party.len() > if steam_monsters { 32 } else { 4 }
        || !state.input_context.boss_rules() && target.key.side == Side::Heroes && party.len() != 4
            && state.steam_qualification.is_none()
        || !contiguous
        || !steam && !own_shuffle && !state.input_context.boss_rules() && state.actors.iter().any(|a| {
            a.definition
                .skills
                .iter()
                .any(|s| s.tactical.boss.rank_damage.iter().any(|n| *n != 0.0))
        })
    {
        return Err(format!("无法预测: forced movement outside supported formation ({}/{})", skill.id, p.name));
    }
    for a in party.iter().filter(|a| a.key.side == Side::Heroes) {
        if (!(steam && party_shuffle.is_some()) && crate::lifecycle::hero_is_dead(state, a)?)
            || (!steam && !state.input_context.boss_rules() && state
                .properties
                .value(&a.document, &format!("{}/current_mode_id", a.actor_path))?
                != &Value::Uint32(0))
            || state.properties.value(
                &a.document,
                &format!("{}/controlling_actor_guid", a.actor_path),
            )? != &Value::Uint32(0)
        {
            return Err("无法预测: forced movement death-door/mode/control context".into());
        }
        for id in state
            .properties
            .children(&a.document, &format!("{}/buff_group", a.actor_path))?
        {
            let path = format!("{}/buff_group/{id}", a.actor_path);
            let property = |name| state.properties.value(&a.document, &format!("{path}/{name}"));
            // Moving ranks leaves a self HP threshold unchanged.
            if property("remove_if_not_active")? != &Value::Bool(false)
                && !(state.input_context.boss_rules()
                    && property("source")? == &Value::Uint32(1)
                    && property("rule")? == &Value::Uint32(4))
                && !(steam && crate::conditional_buffs::stealth_gated(
                    &state.properties.subtree(&a.document, &path)?,
                )?)
            {
                return Err("无法预测: forced movement conditional Buff removal".into());
            }
        }
    }
    let from = party
        .iter()
        .position(|a| a.key == target.key)
        .ok_or("forced move target absent")?;
    let number = |key| crate::native_number::darkest(dd_data::combat::text(raw, key)?);
    if let Some(flag) = party_shuffle {
        if !flag.values.is_empty()
            || !(own_shuffle || hostile_shuffle && (state.input_context.boss_rules()
                || state.steam_qualification.is_some()))
        {
            return Err("无法预测: nonordinary party shuffle".into());
        }
        let mut threshold = number("chance")?;
        if steam {
            threshold += Resolver::new(game)?.effect_modifier(
                state, performer, target, skill, "effect_chance", &p.name,
            )?;
        }
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        let accepted = threshold > roll;
        if accepted && steam {
            crate::movement::steam_party_shuffle(state, game, target.key.side, &party)?;
        } else if accepted {
            let old = party.iter().map(|actor| actor.key).collect::<Vec<_>>();
            let mut requested = Vec::with_capacity(old.len());
            for _ in &old {
                let roll = state.rng.draw("Battle", "party shuffle target rank", Call::Uniform)?
                    .parse::<f32>()?;
                requested.push(((roll * old.len() as f32) as usize).min(old.len() - 1));
            }
            if requested.iter().copied().eq(0..old.len()) {
                requested[0] = old.len() - 1;
                requested[old.len() - 1] = 0;
            }
            // Native ProcessTargetRanks retains stationary actors, then
            // inserts the movers in ascending requested rank order.
            let (stationary, mut moving): (Vec<_>, Vec<_>) = requested.into_iter().enumerate()
                .partition(|(current, requested)| current == requested);
            moving.sort_by_key(|(_, requested)| *requested);
            let mut order = stationary.iter().map(|(current, _)| old[*current]).collect::<Vec<_>>();
            let movers = moving.iter().map(|(current, _)| old[*current]).collect::<Vec<_>>();
            for (current, requested) in moving {
                order.insert(requested.min(order.len()), old[current]);
            }
            if own_shuffle {
                let mut rows = crate::reinforcements::enemy_rows(state)?;
                rows.sort_by_key(|(actor, _)| order.iter().position(|key| key == &actor.key));
                crate::reinforcements::store_enemies(state, rows)?;
            } else {
                crate::movement::reorder_shuffled_heroes(state, &order, &movers)?;
            }
        }
        return Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: p.roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    let start = target.formation_mask.trailing_zeros() as usize;
    let distance = if instant_shuffle || raw.param("shuffletarget").is_some() {
        if raw.param("shuffletarget").is_some_and(|param| {
            !param.values.is_empty() && !(steam && param.values.len() == 1 && param.values[0].text == "1")
        }) {
            return Err("无法预测: nonordinary shuffle-target flag".into());
        }
        // 4c7649..4c77ec samples other Party actor indices with equal weights,
        // then subtracts the current actor index to get a physical rank distance.
        if party.len() == 1 {
            0
        } else {
            let roll = state.rng.draw(stream, format_args!("shuffle destination {:?} (4c778f)", target.key),
                Call::Uniform)?.parse::<f32>()?;
            let count = party.len() - 1;
            let choice = ((count as f32 * roll) as usize).min(count - 1);
            let chosen = choice + usize::from(choice >= from);
            chosen as i64 - from as i64
        }
    } else {
        let push = raw.param("push").is_some();
        let n = number(if push { "push" } else { "pull" })?;
        if n < 1.0 || n.fract() != 0.0 || n >= i32::MAX as f32 {
            return Err("无法预测: forced move distance outside native integer bounds".into());
        }
        let distance = i64::from(n as i32);
        if push { distance } else { -distance }
    };
    let desired = (start as i64 + distance).clamp(0, i64::from(width - u32::from(target.definition.size))) as usize;
    let mut base = number("chance")?;
    if steam {
        // 4c5390 adds matching outgoing effect-chance entries to the base.
        base = Resolver::new(game)?.effect_chance(state, performer, target, skill, &p.name, base)?;
    }
    let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let (threshold, accepted) = if target.definition.size == 0 || start == desired {
        (base, false)
    } else if instant_shuffle {
        (base, base >= roll)
    } else {
        let resolver = Resolver::new(game)?;
        let threshold = (base
            + resolver.effect_modifier(state, performer, target, skill, "move_chance", "")?)
            - resolver.effect_resistance(state, performer, target, skill, "move")?;
        (threshold, threshold >= roll)
    };
    if accepted && instant_shuffle {
        crate::movement::immediate_forced_move(state, game, &party, target, desired)?;
    } else if accepted && !crate::movement::queue_forced_move(state, target, desired)? {
        if target.key.side == Side::Heroes {
            crate::movement::hero_to_rank(state, target.key, desired)?;
        } else {
            // ProcessTargetRanks walks the remaining widths. A desired rank
            // inside another actor goes before it when pulled, after it when pushed.
            let mut rank = 0;
            let mut index = 0;
            for actor in party.into_iter().filter(|actor| actor.key != target.key) {
                let end = rank + usize::from(actor.definition.size);
                if desired <= rank || (desired < end && desired < start) {
                    break;
                }
                rank = end;
                index += 1;
            }
            crate::movement::monster_to_rank(state, game, target.key, index)?;
        }
    }
    // 4c863c separately tests the base chance, even when the recipient
    // resisted the move or never had an available destination.
    let cleared_ranks = rank_target.filter(|_| base > roll);
    if let Some(mask) = cleared_ranks {
        crate::support_effect::write_enemy_rank_targets(state, target.key, mask, false)?;
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted: accepted || cleared_ranks.is_some(),
        stress_before: None,
        stress_after: None,
        buff: None,
    })
}
