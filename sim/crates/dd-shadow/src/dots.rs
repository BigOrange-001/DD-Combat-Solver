//! Original4660e0 aggregates poison/bleed in native Buff order, then applies
//! health damage. Restoration precedes damage in Linux d56970; unsupported
//! critical/recovery or modified no-performer healing still explicitly refuses.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    combat_stats::Resolver,
    native_schema::Value,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;
use serde::Serialize;
#[derive(Debug, Clone, Serialize)]
pub struct Tick {
    #[serde(skip)]
    pub(crate) route_order: (u32, u32),
    pub actor: ActorKey,
    pub raw_amount: f32,
    pub received_amount: f32,
    pub hp_before: f32,
    pub hp_after: f32,
    pub damage_type: u32,
    pub source_type: u32,
    pub source_data: u32,
}
fn u32_value(state: &BattleState, doc: &str, path: &str) -> Result<u32, String> {
    match state.properties.value(doc, path)? {
        Value::Uint32(n) => Ok(*n),
        _ => Err(format!("无法预测: invalid native DOT integer {path}")),
    }
}
pub fn before_turn(state: &mut BattleState, game: &GameData) -> Result<Vec<Tick>, String> {
    if state.steam_qualification.is_some() && state.context.phase == 17 {
        crate::daze::prepare_turn(state)?;
    }
    // Phase17 calls58c330 at746e2c again, before DOT/duration processing.
    // GUID changes come from a second native reconstruction, not renumbering.
    crate::skill_buffs::refresh_retained(state, game)?;
    crate::skill_buffs::invalidate_retained_at_start(state, game)?;
    let actor = state.current_actor()?.clone();
    let slot = &state.queue[state.context.cursor as usize];
    let monster_bonus = (state.input_context.boss_rules()
        || crate::initiative::supports_corpse_bonus(state, &actor) || crate::initiative::registered_bonus_slot(state, &actor))
        && slot.is_bonus == 1 && actor.key.side == Side::Monsters && actor.hero.is_none();
    if !monster_bonus && (slot.is_bonus != 0 || slot.skill_override != 0) {
        return Err("无法预测: bonus/overridden next turn is not implemented".into());
    }
    for field in ["controlling_actor_guid", "controlling_duration"] {
        if !(state.input_context.steam_boss_rules && actor.hero.is_some() && actor.key.side == Side::Monsters)
            && u32_value(
            state,
            &actor.document,
            &format!("{}/{field}", actor.actor_path),
        )? != 0
        {
            return Err("无法预测: next actor controlled turn not implemented".into());
        }
    }
    if state.steam_qualification.is_some() && state.context.phase == 17 {
        crate::effects::turn::start(state, game, &actor)?;
    }
    if monster_bonus {
        // Native phase 18 jumps directly to phase 24 for a bonus initiative.
        // HP/stress ticks and before-turn durations belong to normal turns.
        state.context.phase = 24;
        return Ok(Vec::new());
    }
    let ticks=hp_ticks(state,game,&actor,false)?;
    state.context.phase=19;
    if actor.hero.is_some() && state.hp(actor.key)? < 0.0 {
        shuffle_before_turn(state, game, &actor)?;
        return Ok(ticks);
    }
    if actor.hero.is_some() && state.steam_qualification.is_some() && state.route_loot.is_some() {
        let path = format!("{}/buff_group", actor.actor_path);
        let mut horror = 0.0;
        let mut source = 0;
        for row in state.properties.subtree(&actor.document, &path)?.children()? {
            if row.at("stat_type")?.value()? == &Value::Uint32(34) {
                let Value::Float32 { bits, .. } = row.at("amount")?.value()? else {
                    return Err("无法预测: invalid Horror amount type".into());
                };
                let amount = f32::from_bits(*bits);
                if !amount.is_finite() {
                    return Err("无法预测: nonfinite Horror amount".into());
                }
                let guid = row.name.parse::<u32>().map_err(|_| "invalid Horror Buff GUID")?;
                let row_source = *state.input_context.horror_stress_sources
                    .get(&(actor.key, guid)).ok_or("无法预测: missing live Horror StressSource")?;
                horror += amount;
                source = source.max(row_source as i32);
            }
        }
        if horror > 0.0 {
            // 60a350 uses the greatest StressSource across Horror rows and
            // no dealing actor. Source 0 bypasses general Stress modifiers,
            // difficulty and darkness. Source 7 applies the stress modifiers.
            let pressure = match source {
                0 => horror.round(),
                7 => Resolver::new(game)?.contextless_received_stress(state, &actor, horror, 0.0)?,
                _ => return Err(format!("无法预测: unsupported Horror StressSource {source}")),
            };
            crate::resolve::add_contextless_pressure(state, game, &actor, pressure)?;
            if crate::lifecycle::hero_is_dead(state, &actor)? {
                shuffle_before_turn(state, game, &actor)?;
                return Ok(ticks);
            }
            let pending = crate::resolve::prepare_timeline(state, game)?;
            crate::resolve::finish_timeline_with(state, game, None, pending)?;
        }
    }
    shuffle_before_turn(state, game, &actor)?;
    let actor = state.current_actor()?.clone();
    crate::controlled_burn::before_turn(state, &actor)?;
    // A dead Monster goes19->20->34 without its own21 duration event.
    if actor.key.side == Side::Monsters && state.hp(actor.key)? <= 0.0
        && !crate::monster_life::awaits_death_skill(state, &actor)
    {
        return Ok(ticks);
    }
    // Phase19 follows damage with current-Hero quirk clocks, before phase21.
    Resolver::new(game)?.advance_quirk_clocks(state,game,&actor)?;
    state.context.phase=21;
    Ok(ticks)
}

fn shuffle_before_turn(state: &mut BattleState, game: &GameData, actor: &Actor) -> Result<(), String> {
    // Steam 47d110 tests for any positive stat 35 row. 60a4b8 dispatches
    // once per actor after HP DOT and Horror and before duration advancement.
    let path = format!("{}/buff_group", actor.actor_path);
    let active = state.properties.subtree(&actor.document, &path)?.children()?.iter()
        .any(|row| row.at("stat_type").and_then(|field| field.value()) == Ok(&Value::Uint32(35))
            && matches!(row.at("amount").and_then(|field| field.value()),
                Ok(Value::Float32 { value, .. }) if *value > 0.0));
    if !active {
        return Ok(());
    }
    if state.steam_qualification.is_none() {
        return Err("无法预测: shuffle DOT needs Steam party movement evidence".into());
    }
    let party: Vec<_> = state.actors.iter().filter(|member| member.key.side == actor.key.side).collect();
    let Some(from) = party.iter().position(|member| member.key == actor.key) else {
        return Err("shuffle DOT actor absent from party".into());
    };
    let candidates = party.len() - 1;
    if candidates == 0 {
        return Ok(());
    }
    for member in &party {
        if member.definition.size != 1 || member.immobilized.is_none()
            || u32_value(state, &member.document, &format!("{}/controlling_actor_guid", member.actor_path))? != 0
        {
            return Err("无法预测: shuffle DOT with special formation movement".into());
        }
        let group = state.properties.subtree(&member.document, &format!("{}/buff_group", member.actor_path))?;
        if group.children()?.iter().any(|row|
            row.at("remove_if_not_active").and_then(|field| field.value()) == Ok(&Value::Bool(true)))
        {
            return Err("无法预测: shuffle DOT with conditional Buff removal".into());
        }
    }
    // 5b0320 draws one Battle uniform from the ranks of every other party
    // member with equal weight; the last entry is the upper-edge fallback.
    let roll = state.rng.draw("Battle", "shuffle DOT destination (5b04fd)", Call::Uniform)?
        .parse::<f32>().map_err(|error| error.to_string())?;
    let index = ((roll * candidates as f32) as usize).min(candidates - 1);
    let to = index + usize::from(index >= from);
    if actor.hero.is_some() && crate::lifecycle::hero_is_dead(state, actor)? {
        return Ok(());
    }
    // 60a506 sweeps the requested path before the ordinary Party reranker
    // restores any immobilized members to their original physical indices.
    crate::movement::steam_immediate_reposition(state, game, actor, to)
}

/// Shared native HP-DOT body, also used for zero-initiative actors before a
/// new round. It does not move the active queue cursor or refresh its skill.
fn hp_ticks(
    state: &mut BattleState, game: &GameData, actor: &Actor, combined_burn: bool,
) -> Result<Vec<Tick>, String> {
    let mut raw_amount = 0.0f32;
    let mut restoration_amount = 0.0f32;
    let mut source_type = 0u32;
    let mut source_data = 0u32;
    let mut damage_type = 0u32;
    let steam = state.steam_qualification.is_some();
    let mut positive_hp_row = false;
    let mut signed_hp_row = false;
    for id in state
        .properties
        .children(&actor.document, &format!("{}/buff_group", actor.actor_path))?
    {
        let prefix = format!("{}/buff_group/{id}", actor.actor_path);
        let stat = u32_value(state, &actor.document, &format!("{prefix}/stat_type"))?;
        if ![4, 5, 34, 36].contains(&stat) {
            continue;
        }
        let amount = state
            .properties
            .float(&actor.document, &format!("{prefix}/amount"))?;
        if !amount.is_finite() {
            return Err("无法预测: nonfinite DOT amount".into());
        }
        if !steam && stat==36 && amount<0.0 {
            return Err("无法预测: negative restoration aggregate not aligned".into());
        }
        if amount == 0.0 || amount < 0.0 && (!steam || stat == 34) {
            continue;
        }
        if matches!(stat, 4 | 5 | 36) {
            positive_hp_row |= amount > 0.0;
            signed_hp_row |= amount < 0.0;
        }
        if stat == 34 && state.steam_qualification.is_some() && state.route_loot.is_some() {
            continue;
        }
        if stat==36 {
            let rule = u32_value(state, &actor.document, &format!("{prefix}/rule"))?;
            let invert = state.properties.value(&actor.document, &format!("{prefix}/is_false_rule"))?;
            let plain = rule == 0 && invert == &Value::Bool(false);
            let stealthed = state.steam_qualification.is_some() && rule == 35
                && crate::conditional_buffs::stealth_gated(&state.properties.subtree(&actor.document, &prefix)?)?;
            if !amount.is_finite() || !(plain || stealthed) {
                return Err("无法预测: conditional/nonfinite restoration tick not aligned".into());
            }
            // 47c0b0 sums retained stat-36 rows directly. Refresh removes
            // inactive rows at its own boundaries, before or after this tick.
            restoration_amount+=amount;
            continue;
        }
        if ![4, 5].contains(&stat) {
            return Err(
                "无法预测: next actor burn/restoration/horror processing not implemented".into(),
            );
        }
        if u32_value(state, &actor.document, &format!("{prefix}/rule"))? != 0
            || state
                .properties
                .value(&actor.document, &format!("{prefix}/is_false_rule"))?
                != &Value::Bool(false)
        {
            return Err("无法预测: conditional DOT tick not aligned".into());
        }
        raw_amount += amount;
        let source = u32_value(
            state,
            &actor.document,
            &format!("{prefix}/damageSourceType"),
        )?;
        // 47c233 and 47c4f2 keep the last row with the greatest
        // source type. The same row owns the damage kind and identity.
        if source >= source_type {
            source_type = source;
            source_data = u32_value(
                state,
                &actor.document,
                &format!(
                    "{prefix}/{}",
                    if source == 4 || source == 6 {
                        "source_guid"
                    } else {
                        "source_class_id"
                    }
                ),
            )?;
            damage_type = if stat == 4 { 7 } else { 5 };
        }
    }
    // Use signed amounts after the positive-row gate.
    // A disabled HP pass cannot cancel damage from a later Burn pass.
    if !positive_hp_row {
        raw_amount = 0.0;
        source_type = 0;
        source_data = 0;
        damage_type = 0;
        restoration_amount = 0.0;
    }
    if !raw_amount.is_finite() || !restoration_amount.is_finite()
        || signed_hp_row && !combined_burn && raw_amount != 0.0 && restoration_amount != 0.0
    {
        return Err("无法预测: signed DOT with ambiguous healing/damage callback".into());
    }
    let mut burn = None;
    if combined_burn && state.steam_qualification.is_some() {
        // 47c579 consumes the skip marker even when there are no stacks.
        let current = std::sync::Arc::make_mut(&mut state.actors).iter_mut()
            .find(|current| current.key == actor.key).ok_or("combined Burn actor absent")?;
        let skip = current.skip_combined_burn.replace(false);
        if let Some((row, stacks)) = crate::buffs::burn_row(state, actor)? {
            if !skip.ok_or("无法预测: live combined Burn skip marker absent")? {
                let retained = decay_burn(state, game, actor, &row, stacks)?;
                burn = Some((stacks, retained));
            }
        }
    }
    let ongoing_dot = raw_amount > 0.0;
    if let Some((stacks, _)) = burn {
        raw_amount += stacks as f32;
        if !ongoing_dot {
            damage_type = 19;
        }
    }
    // Both native paths sum the damage and restoration rows before
    // restoring HP. The combined path decays Burn before the heal, then
    // uses the pre-decay count in the single shared HP damage callback.
    if restoration_amount>0.0 {
        crate::restoration011::tick(state,game,actor,restoration_amount)?;
    }
    let mut ticks = vec![];
    if raw_amount > 0.0 {
        if let Some((stacks, _)) = burn
            && damage_type == 19 && crate::captor011::redirect_captor_burn(state, game, actor, stacks)?
        {
            return Ok(ticks);
        }
        if (damage_type != 19 && ![4, 5, 6].contains(&source_type))
            || (damage_type == 19 && source_type != 0)
        {
            return Err("无法预测: unaligned DOT damage source".into());
        }
        let resolver = Resolver::new(game)?;
        let received = (resolver.dot_damage_factor(state, actor)? * raw_amount).round();
        let steam_monster = state.steam_qualification.is_some()
            && actor.hero.is_none() && actor.key.side == Side::Monsters;
        let received = if steam_monster { received.max(0.0) } else { received };
        if !received.is_finite() || received < 0.0 {
            return Err("无法预测: negative or nonfinite DOT damage after modifiers".into());
        }
        let before = state.hp(actor.key)?;
        require_dot_health_callback(state, game, actor)?;
        let supported_monster_source = source_type == 6 || damage_type == 19;
        let ordinary_corpse_death=actor.hero.is_none() && actor.key.side==Side::Monsters
            && actor.class.starts_with("corpse_") && actor.definition.mechanics.lifecycle.turns==0
            && supported_monster_source;
        // CanDieFromDamage=false keeps the current class alive at zero HP.
        // Apply the damage normally and leave replacement to its phase skill.
        let awaits_phase = crate::monster_life::awaits_death_skill(state, actor)
            && !crate::monster_life::is_dead_for_death_reaction(state, actor)?;
        let ordinary_dot_death=actor.hero.is_none() && actor.key.side==Side::Monsters && supported_monster_source && before>0.0
            && received>=before && !awaits_phase
            && crate::monster_life::dot_kind_replacement_disabled(game,actor,damage_type)?;
        let hero_enters = state.steam_qualification.is_some() && actor.hero.is_some()
            && before > 0.0 && received >= before;
        let at_door = state.steam_qualification.is_some() && state.route_loot.is_some()
            && actor.hero.is_some() && before == 0.0 && !crate::lifecycle::hero_is_dead(state, actor)?;
        let shared_health = crate::shared_health::member(actor)
            && (state.input_context.boss_rules() || state.steam_qualification.is_some());
        if !at_door && !awaits_phase && (before <= 0.0
            || (received >= before && !ordinary_corpse_death && !ordinary_dot_death && !hero_enters && !shared_health))
        {
            if actor.hero.is_none() && actor.key.side == Side::Monsters {
                return Err("无法预测: lethal Monster DOT lifecycle not aligned".into());
            }
            return Err("无法预测: DOT death-door/death processing not implemented".into());
        }
        if !steam_monster && actor.hero.is_none() && actor.key.side == Side::Monsters
            && received == 0.0 && crate::monster_life::available(state)
        {
            return Err("无法预测: rounded-zero Monster DOT source private fields not aligned".into());
        }
        let mut after = if at_door {
            // Test the final damage kind, including a
            // combined tick. A skipped check does not increment survived.
            if dot_tests_death(damage_type, received, game.rules.stress.dots_can_deathblow) {
                crate::death_door::survive_dot(state, game, actor)?;
            }
            state.hp(actor.key)?
        } else if hero_enters {
            0.0
        } else {
            before - received
        };
        // The Steam Monster receiver records damage kind and source even
        // when a positive DOT was reduced to zero by the recipient.
        if received > 0.0 || steam_monster {
            crate::monster_life::damage(state,actor.key,damage_type,false)?;
            let entered = if hero_enters {
                let pending = crate::death_door::plan_entry(state, game, actor)?;
                Some(crate::death_door::commit_entry(state, game, &pending)?)
            } else if shared_health {
                crate::shared_health::write_hp(state, actor, after)?;
                None
            } else {
                state.properties.set(
                    &actor.document,
                    &format!("{}/current_hp", actor.actor_path),
                    Value::Float32 { bits: after.to_bits(), value: f64::from(after) },
                )?;
                None
            };
            for (field, value) in [
                ("damage_source_data", source_data),
                ("damage_source_type", source_type),
                ("damage_type", damage_type),
            ] {
                state.properties.set(
                    &actor.document,
                    &format!("{}/{field}", actor.actor_path),
                    Value::Uint32(value),
                )?;
            }
            let local_death = actor.hero.is_none() && actor.key.side == Side::Monsters
                && before > 0.0 && after <= 0.0 && !crate::monster_life::awaits_death_skill(state, actor);
            if local_death {
                let killer = (source_type == 6).then(|| {
                    state.actors.iter().find(|entry| entry.key.guid == source_data && entry.hero.is_some())
                        .map_or(crate::battle_state::ActorKey { side: Side::Heroes, guid: source_data }, |entry| entry.key)
                });
                crate::monster_life::local_death_reactions(state, game, killer, actor)?;
            }
            after = crate::shared_health::settle_damage(state, actor, after,
                (local_death && source_type == 6).then_some(source_data))?;
            if local_death && after <= 0.0 {
                crate::monster_life::start_damage_death(state, game, actor)?;
                let wildfire = match burn {
                    Some((stacks, retained)) => {
                        // 47c70b spreads once using the retained amount.
                        // The regular OnDeath callback sees +8a2 set.
                        (stacks > 1 && retained > 0).then(|| Wildfire::new(actor, retained))
                    }
                    None => monster_death_wildfire(state, game, &resolver, actor, 0)?,
                };
                if let Some(wildfire) = wildfire {
                    wildfire.submit(state, game)?;
                }
            }
            // Linux d56b13 runs the same old/new HP threshold hook after
            // combined DOT damage; d56b21 then removes inactive Buffs.
            if actor.hero.is_some() && after >= 0.0 {
                crate::hp_reaction011::after_damage(state,game,actor,before,true)?;
            }
            if let Some(entered) = entered {
                crate::death_door::apply_dot_pressure(state, game, &entered)?;
            }
        }
        ticks.push(Tick {
            route_order: (state.context.round, state.context.cursor),
            actor: actor.key,
            raw_amount,
            received_amount: received,
            hp_before: before,
            hp_after: after,
            damage_type,
            source_type,
            source_data,
        });
    }
    // A restoration-only tick still reaches the party pass before the next decision.
    crate::shared_health::synchronize(state)?;
    Ok(ticks)
}
fn require_dot_health_callback(state: &BattleState, game: &GameData, actor: &Actor) -> Result<(), String> {
    if actor.hero.is_none() && actor.key.side == Side::Monsters {
        let raw = game.monster_document_ref(&actor.class)?;
        if ["shared_health", "shape_shifter", "controller", "companion", "captor_empty", "captor_full", "hp_reaction"]
            .iter().any(|name| raw.records_keyed(name).next().is_some()
            && !(state.steam_qualification.is_some() && matches!(*name, "shared_health" | "shape_shifter"))
            && !(state.input_context.steam_boss_rules && match *name {
                "shared_health" | "shape_shifter" => true,
                    // The controller's death releases Heroes during cleanup.
                    "controller" => actor.definition.mechanics.boss.controller_stress.is_some(),
                    // Phase 38 companion upkeep and an empty captor's skill
                    // do not replace the Monster's damage callback.
                    "companion" => actor.definition.mechanics.boss.companion.is_some(),
                    "captor_empty" => actor.definition.mechanics.boss.empty.is_some(),
                    // A captor with an attached prisoner runs its release
                    // in death cleanup. The captor redirects Burn only for the
                    // separately handled cauldron and pyre.
                    "captor_full" => crate::captor011::releases_attached_on_death(actor),
                    _ => false,
                }))
        {
            return Err(format!("无法预测: Monster DOT special health reaction not aligned ({})", actor.class));
        }
    }
    Ok(())
}

fn dot_tests_death(kind: u32, damage: f32, enabled: bool) -> bool {
    damage > 0.0 && (enabled || !matches!(kind, 5 | 7))
}

#[cfg(test)]
#[test]
fn dot_death_switch_skips_bleed_and_blight_only() {
    for kind in [5, 7] {
        assert!(!dot_tests_death(kind, 2.0, false));
        assert!(dot_tests_death(kind, 2.0, true));
    }
    assert!(dot_tests_death(19, 2.0, false));
    assert!(!dot_tests_death(19, 0.0, true));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BurnOutcome {
    Continue,
    CarrierDied,
    BattleEnded,
}

/// Burn uses the stack count before decay for damage. A lethal tick has
/// to finish the carrier's callbacks before removing it from the formation.
pub(crate) fn finish_burn_turn(
    state: &mut BattleState, game: &GameData, actor: &Actor,
    healing: &mut Vec<crate::healing::HealResult>,
) -> Result<BurnOutcome, String> {
    let Some((row, stacks)) = crate::buffs::burn_row(state, actor)? else { return Ok(BurnOutcome::Continue); };
    let before = state.hp(actor.key)?;
    if before < 0.0 || actor.hero.is_none() && actor.key.side == Side::Monsters && before == 0.0
        || actor.hero.is_some() && crate::lifecycle::hero_is_dead(state, actor)?
    {
        return Ok(BurnOutcome::Continue);
    }
    if state.steam_qualification.is_none() || state.route_loot.is_none() {
        return Err("无法预测: burn turn-end callback outside Steam route".into());
    }
    let resolver = Resolver::new(game)?;
    let retained = decay_burn(state, game, actor, &row, stacks)?;
    if crate::captor011::redirect_captor_burn(state, game, actor, stacks)? {
        return Ok(BurnOutcome::Continue);
    }
    let damage = (stacks as f32 * resolver.dot_damage_factor(state, actor)?).round();
    if damage <= 0.0 && actor.hero.is_some() { return Ok(BurnOutcome::Continue); }
    let damage = damage.max(0.0);
    require_dot_health_callback(state, game, actor)?;
    let mut entered = None;
    if actor.hero.is_some() && before == 0.0 {
        crate::death_door::survive_dot(state, game, actor)?;
    } else if actor.hero.is_some() && damage >= before {
        let plan = crate::death_door::plan_entry(state, game, actor)?;
        entered = Some(crate::death_door::commit_entry(state, game, &plan)?);
    } else {
        let after = before - damage;
        crate::shared_health::write_hp(state, actor, after)?;
    }
    crate::monster_life::damage(state, actor.key, 19, false)?;
    for (field, value) in [("damage_type", 19), ("damage_source_data", 0), ("damage_source_type", 0)] {
        state.properties.set(&actor.document, &format!("{}/{field}", actor.actor_path), Value::Uint32(value))?;
    }
    if actor.hero.is_some() {
        crate::hp_reaction011::after_damage(state, game, actor, before, true)?;
    }
    if let Some(entered) = entered {
        crate::death_door::apply_dot_pressure(state, game, &entered)?;
    }
    let local_death = actor.hero.is_none() && state.hp(actor.key)? <= 0.0
        && !crate::monster_life::awaits_death_skill(state, actor);
    if local_death {
        crate::monster_life::local_death_reactions(state, game, None, actor)?;
    }
    crate::shared_health::synchronize(state)?;
    let dead = if actor.hero.is_some() {
        crate::lifecycle::hero_is_dead(state, actor)?
    } else {
        state.hp(actor.key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, actor)
    };
    if dead {
        if local_death {
            crate::monster_life::start_damage_death(state, game, actor)?;
        }
        // The native spread sees the current formation, before dead actors
        // are removed or corpses change neighboring ranks.
        if stacks > 1 && retained > 0 {
            Wildfire::new(actor, retained).submit(state, game)?;
        }
        // At 76a698 the carrier still exists through the ActorDot part of
        // this phase, even if the preceding Burn callback marked it dead.
        crate::effects::turn::end(state, game, actor, &[], healing)?;
        if actor.hero.is_some() {
            crate::lifecycle::finish_hero_death(state, game, None, actor.key)?;
        } else if !crate::monster_spawn::pending_death_class(state, game, actor)?
            && crate::victory::try_finish(state, game, &[actor.key])?
        {
            return Ok(BurnOutcome::BattleEnded);
        } else {
            crate::lifecycle::clear_corpses(state, game, &[actor.key])?;
        }
        return Ok(BurnOutcome::CarrierDied);
    }
    Ok(BurnOutcome::Continue)
}

fn decay_burn(
    state: &mut BattleState, game: &GameData, actor: &Actor, row: &str, stacks: i32,
) -> Result<i32, String> {
    let decay = Resolver::new(game)?.contextless_modifier(state, actor, "hp_dot_burn_decay_percent")?;
    let retained = burn_retained(stacks, decay)?;
    let group_path = format!("{}/buff_group", actor.actor_path);
    if retained == 0 {
        let mut group = state.properties.subtree(&actor.document, &group_path)?;
        group.children_mut()?.retain(|buff| buff.name != row);
        state.properties.replace_subtree(&actor.document, &group_path, group)?;
    } else {
        let amount = retained as f32;
        state.properties.set(&actor.document, &format!("{group_path}/{row}/amount"),
            Value::Float32 { bits: amount.to_bits(), value: f64::from(amount) })?;
    }
    Ok(retained)
}

fn burn_retained(stacks: i32, decay: f32) -> Result<i32, String> {
    if stacks <= 0 || !decay.is_finite() {
        return Err("无法预测: invalid burn decay inputs".into());
    }
    let half = stacks / 2;
    Ok(if decay < 0.0 {
        (half as f32 * (1.0 + decay.max(-1.0))) as i32
    } else {
        half + ((stacks - half) as f32 * decay.min(1.0)) as i32
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wildfire {
    actor: ActorKey,
    formation: u32,
    stacks: i32,
}

impl Wildfire {
    fn new(actor: &Actor, stacks: i32) -> Self {
        Self { actor: actor.key, formation: actor.formation_mask, stacks }
    }

    fn submit(self, state: &mut BattleState, game: &GameData) -> Result<(), String> {
        let source = std::sync::Arc::make_mut(&mut state.actors).iter_mut()
            .find(|actor| actor.key == self.actor).ok_or("Wildfire source absent")?;
        source.death_wildfire_spread = Some(true);
        if let Some(queue) = state.input_context.wildfire_queue.as_mut() {
            if self.stacks > 0 && self.formation != 0 {
                queue.push(self);
            }
            Ok(())
        } else {
            self.settle(state, game)
        }
    }

    fn settle(self, state: &mut BattleState, game: &GameData) -> Result<(), String> {
        spread_burn(state, game, self.actor, self.formation, self.stacks)
    }
}

pub(crate) fn begin_wildfire_queue(state: &mut BattleState) {
    if state.steam_qualification.is_some() {
        // A hostile skill sets Raid+5f80 at 5bc168.
        state.input_context.wildfire_queue = Some(Vec::new());
    }
}

pub(crate) fn drain_wildfire_queue(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    // 60a8fa disables the queue before 60a9aa dispatches each request.
    if let Some(queue) = state.input_context.wildfire_queue.take() {
        for wildfire in queue {
            wildfire.settle(state, game)?;
        }
    }
    Ok(())
}

/// The direct damage callback adds the Burn amounts from the raw effect
/// vector to the victim's existing stacks before Monster::OnDeath.
pub(crate) fn direct_damage_burn(
    state: &BattleState, game: &GameData, resolver: &Resolver,
    performer: &Actor, target: &Actor, skill: &dd_data::combat::Skill, critical: bool,
) -> Result<i32, String> {
    if state.steam_qualification.is_none() || target.hero.is_some() {
        return Ok(0);
    }
    // 479470 adds the ordinary and active mode lists before equipment and
    // Buff effects. In stock data the melee/ranged/critical equipment
    // categories and class critical lists contain no dotBurn entries.
    let equipment = crate::trinket_events::SkillEffects::collect(state, game, performer.key, skill)?;
    let mode = if skill.tactical.mode_effects.is_empty() {
        None
    } else {
        let mode = state.properties.value(&performer.document,
            &format!("{}/current_mode_id", performer.actor_path))?;
        skill.tactical.mode_effects.iter()
            .find(|(id, _)| mode == &Value::Uint32(dd_data::dson013::hash(id)))
            .map(|(_, effects)| effects)
    };
    let attached = resolver.attack_buff_effects(state, performer.key, target.key, skill, critical, false)?;
    let effects = skill.effects.iter()
        .chain(mode.into_iter().flatten())
        .map(|effect| effect.name.as_str())
        .chain(attached.iter().map(String::as_str));
    let mut bases = Vec::new();
    for raw in effects.map(|name| game.effect_source(name)).chain(equipment.raw_effects(critical).map(Ok)) {
        let raw = raw?;
        if raw.param("dotBurn").is_none()
            || raw.param("apply_with_result").is_some() && crate::effects::flag(raw, "apply_with_result")?
        {
            continue;
        }
        let base = dd_data::combat::text(raw, "dotBurn")?.parse::<i32>().map_err(|e| e.to_string())?;
        if base > 0 {
            bases.push(base);
        }
    }
    let mut pending = 0i32;
    if !bases.is_empty() {
        let given = resolver.contextless_modifier(state, performer, "hp_dot_burn_amount_percent")?;
        let received = resolver.contextless_modifier(state, target, "hp_dot_burn_amount_received_percent")?;
        for base in bases {
            let base = base as f32;
            let base = if critical { (base * 1.5).round() } else { base };
            pending = pending.checked_add(crate::buffs::burn_stacks(base, given + received)?)
                .ok_or("pending Burn stacks overflow")?;
        }
    }
    Ok(pending)
}

pub(crate) fn request_monster_death_wildfire(
    state: &mut BattleState, game: &GameData, resolver: &Resolver, actor: &Actor, pending: i32,
) -> Result<(), String> {
    if let Some(wildfire) = monster_death_wildfire(state, game, resolver, actor, pending)? {
        wildfire.submit(state, game)?;
    }
    Ok(())
}

fn monster_death_wildfire(
    state: &BattleState, game: &GameData, resolver: &Resolver, actor: &Actor, pending: i32,
) -> Result<Option<Wildfire>, String> {
    if state.steam_qualification.is_none() || actor.hero.is_some() {
        return Ok(None);
    }
    let recorded = state.actors.iter().find(|source| source.key == actor.key)
        .ok_or("Wildfire death actor absent")?.death_wildfire_spread;
    if recorded == Some(true) {
        return Ok(None);
    }
    let already_burning = crate::buffs::burn_row(state, actor)?.map_or(0, |(_, stacks)| stacks);
    let stacks = already_burning.checked_add(pending).ok_or("death Burn stacks overflow")?;
    if stacks <= 1 {
        return Ok(None);
    }
    let damage = u32_value(state, &actor.document, &format!("{}/damage_type", actor.actor_path))?;
    // 600cd1 calls 600690: a valid replacement class suppresses
    // this death spread, irrespective of the victim's current class.
    let replacement = match damage {
        4 | 5 | 7 | 13 | 14 | 16 | 17 | 18 => {
            game.monster_document_ref(&actor.class)?.records_keyed("death_class").next().is_some()
                && crate::monster_life::valid(state, game, actor)?
        },
        _ => return Ok(None),
    };
    if replacement {
        return Ok(None);
    }
    if recorded.is_none() {
        return Err("无法预测: original Monster death Wildfire marker absent".into());
    }
    let decay = resolver.contextless_modifier(state, actor, "hp_dot_burn_decay_percent")?;
    let retained = burn_retained(stacks, decay)?;
    // 600d9b marks the death even when 60aa20 has no stacks or position.
    Ok(Some(Wildfire::new(actor, retained)))
}

fn spread_burn(
    state: &mut BattleState, game: &GameData, actor: ActorKey, mask: u32, stacks: i32,
) -> Result<(), String> {
    if mask == 0 || stacks <= 0 { return Ok(()); }
    let resolver = Resolver::new(game)?;
    let low = mask & mask.wrapping_neg();
    let high = 1 << (31 - mask.leading_zeros());
    let adjacent = (low >> 1) | (high << 1);
    let party = state.actors.clone();
    let mut targets = Vec::new();
    for other in party.iter().filter(|other| other.key.side == actor.side
        && other.key != actor && other.formation_mask & adjacent != 0)
    {
        let dead = if other.hero.is_some() {
            crate::lifecycle::hero_is_dead(state, other)?
        } else {
            crate::monster_life::is_dead_for_death_reaction(state, other)?
        };
        if !dead {
            targets.push(other);
        }
    }
    if targets.is_empty() {
        return Ok(());
    }
    // 60ad19 first checks for candidates. 60ae10 then tests for the
    // presence of stat 91 on the living Hero party, independent of amount.
    let mut spread_to_all = false;
    for hero in party.iter().filter(|hero| hero.key.side == Side::Heroes && hero.hero.is_some()) {
        if !crate::lifecycle::hero_is_dead(state, hero)?
            && resolver.has_buff_stat(state, hero, "wildfire_apply_adjacent_targets")?
        {
            spread_to_all = true;
            break;
        }
    }
    if !spread_to_all {
        use dd_rng_exact::trace::Call;
        let index = state.rng.draw("Battle", "Wildfire adjacent target", Call::IntN(targets.len() as u32))?
            .parse::<u32>()?;
        let chosen = targets[index as usize];
        targets.clear();
        targets.push(chosen);
    }
    for other in targets {
        crate::buffs::add_burn(state, other, stacks, None)?;
        let current = std::sync::Arc::make_mut(&mut state.actors).iter_mut()
            .find(|current| current.key == other.key).ok_or("Wildfire recipient absent")?;
        current.skip_combined_burn = Some(true);
    }
    Ok(())
}

/// Actor::PerformPreStartRoundAction checks the authored base turn count.
/// The Steam callback at 486530 → 60a350 ticks combined DOTs and calls the
/// owner's duration events 8/9, even if the actor takes bonus initiatives.
pub(crate) fn zero_initiative_round(state:&mut BattleState,game:&GameData,key:ActorKey)->Result<bool,String>{
    let actor=state.actors.iter().find(|a|a.key==key).ok_or("zero-initiative round actor absent")?.clone();
    if key.side!=Side::Monsters || actor.hero.is_some() || actor.definition.mechanics.lifecycle.turns!=0 {
        return Err("无法预测: nonordinary zero-initiative round callback".into());
    }
    // No skill result is emitted by the zero-initiative round callback.
    if state.steam_qualification.is_none()
        && !state.properties.children(&actor.document,&format!("{}/actor_dot",actor.actor_path))?.is_empty(){
        return Err("无法预测: zero-initiative Actor DOT entries not aligned".into());
    }
    crate::controlled_burn::before_turn(state, &actor)?;
    hp_ticks(state,game,&actor,true)?;
    crate::turns::zero_initiative_durations(state,key,"before_turn")?;
    crate::turns::zero_initiative_durations(state,key,"after_turn")?;
    if state.steam_qualification.is_some()
        && actor.definition.mechanics.boss.modes.iter().any(|mode| !mode.guard_families.is_empty())
    {
        let path = format!("{}/current_mode_id", actor.actor_path);
        let crate::native_schema::Value::Uint32(mode) = *state.properties.value(&actor.document, &path)? else {
            return Err("invalid zero-initiative Monster mode".into());
        };
        let modes = crate::prepared_data::monster_modes(game, &actor.class)?;
        if let Some(row) = modes.iter().find(|row| crate::mode_effect::monster_mode_id(row) == Some(mode))
            && let Some(guards) = row.param("always_guard_actor_base_class_ids")
        {
            let families = guards.values.iter().map(|item| item.text.clone()).collect::<Vec<_>>();
            // 48657b reapplies the current mode after the zero-turn DOT and duration callbacks.
            crate::guarding::install_mode_guards(state, key, &families)?;
        }
    }
    Ok(state.hp(key)?<=0.0)
}
