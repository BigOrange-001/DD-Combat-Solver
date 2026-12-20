//! Native predicate-based Buff transfers and defender on-hit callbacks.
use crate::{
    battle_state::{Actor, BattleState},
    buffs,
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::combat::{GameData, Skill, text};
use dd_rng_exact::trace::Call;

pub(crate) fn on_hit(
    state: &mut BattleState,
    game: &GameData,
    resolver: &Resolver<'_>,
    attacker: &Actor,
    defender: &Actor,
    skill: &Skill,
) -> Result<(), String> {
    if state.steam_qualification.is_none() {
        return Ok(());
    }
    if defender.hero.is_some() && crate::lifecycle::hero_is_dead(state, defender)?
        || defender.hero.is_none()
            && state.hp(defender.key)? <= 0.0
            && !crate::monster_life::awaits_death_skill(state, defender)
    {
        return Ok(());
    }
    // Steam 5bac44 checks the positive transfer first. A positive chance
    // draws even with no transferable rows. The second check sees the
    // defender cache again after the first transfer's named Buff refresh.
    for (positive, stat, site) in [
        (true, "transfer_buff_from_attacker_chance", "5bac61"),
        (false, "transfer_debuff_from_attacker_chance", "5bacb0"),
    ] {
        let chance = resolver.effect_modifier(state, defender, attacker, skill, stat, "")?;
        if chance > 0.0 {
            let roll = state
                .rng
                .draw("Battle", format!("defender {stat} ({site})"), Call::Uniform)?
                .parse::<f32>()?;
            if chance > roll {
                transfer(state, game, attacker, defender, |row| {
                    buffs::transferable(row, &game.buffs, positive)
                })?;
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_effect(
    state: &mut BattleState, game: &GameData, skill: &Skill, pending: &Pending,
    performer: &Actor, target: &Actor,
) -> Result<Applied, String> {
    let raw = game.effect_source(&pending.name)?;
    let allowed = ["name", "target", "curio_result_type", "chance", "on_hit", "on_miss",
        "queue", "steal_buff_stat_type", "steal_buff_source_type", "swap_source_and_target",
        "has_description", "apply_once", "spawn_target_actor_base_class_id"];
    if !matches!(text(raw, "target")?, "target" | "performer_group_other" | "target_group" | "target_group_other")
        || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
    {
        return Err("无法预测: native effect Buff transfer shape".into());
    }
    let resolver = Resolver::new(game)?;
    let base = crate::native_number::darkest(text(raw, "chance")?)?;
    let threshold = resolver.effect_chance(state, performer, target, skill, &pending.name, base)?;
    let roll = pending.roll + if pending.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let accepted = threshold > roll;
    if accepted {
        // EffectApplyInternal calls the stat predicate before the source
        // predicate. Neither one applies the on-hit beneficial filter.
        if raw.param("steal_buff_stat_type").is_some() {
            let stat = match text(raw, "steal_buff_stat_type")? {
                "hp_dot_poison" => 4,
                "hp_dot_bleed" => 5,
            "hp_dot_heal" => 36,
                other => return Err(format!("无法预测: native stolen Buff stat {other}")),
            };
            transfer(state, game, target, performer, |row| {
                Ok(row.at("stat_type")?.value()? == &Value::Uint32(stat))
            })?;
        }
        if raw.param("steal_buff_source_type").is_some() {
            let source = crate::steam_buff_registry::index(
                crate::steam_buff_registry::SOURCES, text(raw, "steal_buff_source_type")?,
            )?;
            transfer(state, game, target, performer, |row| {
                Ok(row.at("source")?.value()? == &Value::Uint32(source))
            })?;
        }
    }
    Ok(Applied {
        name: pending.name.clone(), target: pending.target, cached_roll: pending.roll,
        threshold, accepted, stress_before: None, stress_after: None, buff: None,
    })
}

fn transfer(
    state: &mut BattleState, game: &GameData, donor: &Actor, recipient: &Actor,
    matches: impl Fn(&Node) -> Result<bool, String>,
) -> Result<(), String> {
    let path = format!("{}/buff_group", donor.actor_path);
    let group = state.properties.subtree(&donor.document, &path)?;
    let mut selected = Vec::new();
    for row in group.children()? {
        if matches(row)? {
            selected.push((row.clone(), false));
        }
    }
    if state.input_context.steam_recovery_rows_observed
        && let Some(rows) = state.live_runtime_buffs.get(&donor.key)
    {
        for row in rows {
            if matches!(row.at("source")?.value()?, Value::Uint32(18 | 19)) && matches(row)? {
                selected.push((row.clone(), true));
            }
        }
    }
    if selected.is_empty() {
        return Ok(());
    }
    if donor.key == recipient.key {
        return Err("无法预测: transferable Buffs with the same donor and recipient".into());
    }
    // 47a980 visits all selected rows in source order, attaches each one
    // through the recipient's virtual append, then runs source removal.
    // This carries the native duration, source data and origin unchanged,
    // while the new owner allocates its next Buff GUID.
    selected.sort_by_key(|(row, _)| row.name.parse::<u32>().unwrap_or(u32::MAX));
    for (mut row, runtime) in selected {
        let affects_party = row.at("target")?.value()? == &Value::Uint32(1);
        if runtime {
            let counter = format!("{}/buff_group_next_guid", recipient.actor_path);
            let Value::Uint32(guid) = *state.properties.value(&recipient.document, &counter)? else {
                return Err("invalid recovery Buff allocator".into());
            };
            row.name = guid.to_string();
            state.properties.set(&recipient.document, &counter,
                Value::Uint32(guid.checked_add(1).ok_or("recovery Buff GUID overflow")?))?;
            state.live_runtime_buffs.entry(recipient.key).or_default().push(row);
        } else {
            buffs::append_rows(state, recipient, vec![row])?;
        }
        buffs::refresh_after_status_change(state, game, recipient, affects_party)?;
    }
    buffs::remove_status(state, game, donor, matches)?;
    Ok(())
}
