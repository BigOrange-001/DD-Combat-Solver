//! Original ordinary zero-HP damage survival and healing recovery.
//! Entry commits HP/Buffs before skill effects; its pressure callback is
//! queued separately. Steam shares the same state across attack, DOT,
//! reflection, and captive-damage callbacks.
use crate::{
    battle_state::{Actor, BattleState, Side},
    native_schema::Value,
};
use dd_data::combat::{GameData, Skill};
use dd_rng_exact::trace::Call;

#[derive(Debug, Clone)]
pub struct PendingEntry {
    target: crate::battle_state::ActorKey,
    hp_bits: u32,
    previously_visited: bool,
    survived: u32,
    guid: u32,
    next_guid: u32,
}
#[derive(Debug, Clone)]
pub(crate) struct Entered {
    target: crate::battle_state::ActorKey,
}

impl Entered {
    pub(crate) fn source_is_dead(&self, state: &BattleState) -> Result<bool, String> {
        let actor = state.actors.iter().find(|actor| actor.key == self.target)
            .ok_or("Death-door pressure source disappeared during the attack timeline")?;
        crate::lifecycle::hero_is_dead(state, actor)
    }
}
fn hero_bool(state: &BattleState, actor: &Actor, name: &str) -> Result<bool, String> {
    match state
        .properties
        .value(&actor.document, &format!("{}/{name}", actor.path))?
    {
        Value::Bool(v) => Ok(*v),
        _ => Err(format!("无法预测: Death-door flag {name}")),
    }
}
fn enter_effect_cooldown(state: &BattleState, game: &GameData, actor: &Actor) -> Result<u32, String> {
    let policy = crate::prepared_data::deathdoor_class(game, &actor.class)?;
    let Value::Uint32(cooldown) = *state.properties.value(
        &actor.document, &format!("{}/deaths_door_enter_effect_round_cooldown", actor.path),
    )? else {
        return Err("无法预测: invalid Death-door enter-effect cooldown".into());
    };
    let flagellant = steam_route(state) && actor.class == "flagellant" && policy.cooldown == 1
        && policy.enter_effects.iter().map(String::as_str).eq(["flagellant_death_door_enter"]);
    if !(policy.cooldown == 0 && policy.enter_effects.is_empty() || flagellant) || cooldown > policy.cooldown {
        return Err("无法预测: Death-door enter effects/cooldown lifecycle not aligned".into());
    }
    Ok(cooldown)
}

pub(crate) fn start_round(state: &mut BattleState, game: &GameData, actor: &Actor) -> Result<(), String> {
    if steam_route(state) && actor.hero.is_some() && actor.class == "flagellant" {
        let cooldown = enter_effect_cooldown(state, game, actor)?;
        if cooldown > 0 {
            state.properties.set(&actor.document, &format!("{}/deaths_door_enter_effect_round_cooldown", actor.path),
                Value::Uint32(cooldown - 1))?;
        }
    }
    Ok(())
}
/// Original round hooks still include an alive zero-HP Hero. Nonordinary
/// class enter/cooldown/heart lifecycles remain separate, unaligned hooks.
pub(crate) fn require_active(
    state: &BattleState,
    game: &GameData,
    actor: &Actor,
) -> Result<(), String> {
    if (actor.key.side != Side::Heroes && !(steam_route(state) && actor.hero.is_some()))
        || actor.hero_skill_rank_override != Some(0)
        || state.hp(actor.key)? != 0.0
        || crate::lifecycle::hero_is_dead(state, actor)?
        || !hero_bool(state, actor, "visited_deaths_door")?
        || hero_bool(state, actor, "has_had_heart_attack")? && !steam_route(state)
    {
        return Err("无法预测: nonordinary active Death-door round hook".into());
    }
    enter_effect_cooldown(state, game, actor).map(|_| ())
}

pub(crate) const RECOVERY_DEBUFFS_OPTION: &str = "/base_root/profile_options/values/deaths_door_recovery_debuffs";

pub(crate) fn recovery_debuffs_enabled(value: &Value) -> Result<bool, String> {
    match value {
        Value::Words(words) if words.as_slice() == [0] => Ok(false),
        Value::Words(words) if words.as_slice() == [1] => Ok(true),
        _ => Err("无法预测: death-door recovery option encoding".into()),
    }
}

fn steam_route(state: &BattleState) -> bool {
    state.steam_qualification.is_some() && state.route_loot.is_some()
}
/// Validate entry from positive HP before committing the native zero-HP state.
/// Critical, Riposte and unsupported effect interleavings remain caller guards.
pub fn plan_entry(
    state: &BattleState,
    game: &GameData,
    target: &Actor,
) -> Result<PendingEntry, String> {
    let hp = state.hp(target.key)?;
    let previously_visited = hero_bool(state, target, "visited_deaths_door")?;
    let survived = crate::lifecycle::hero_deathblows_survived(state, target.key)?;
    let controlled = steam_route(state) && target.key.side == Side::Monsters && target.hero.is_some();
    if (target.key.side != Side::Heroes && !controlled)
        || target.hero_skill_rank_override != Some(0)
        || hp <= 0.0
        || crate::lifecycle::hero_is_dead(state, target)?
        || (previously_visited && !state.input_context.stop_at_settlement && state.steam_qualification.is_none())
        || hero_bool(state, target, "has_had_heart_attack")? && !steam_route(state)
        || survived != 0 && state.steam_qualification.is_none()
    {
        return Err("无法预测: unsupported Death-door entry state".into());
    }
    enter_effect_cooldown(state, game, target)?;
    for field in ["controlling_actor_guid", "controlling_duration"] {
        if !controlled && state
            .properties
            .value(&target.document, &format!("{}/{field}", target.actor_path))?
            != &Value::Uint32(0)
        {
            return Err("无法预测: controlled Hero Death-door entry hook".into());
        }
    }
    // The Steam damage gate runs before this hook. Bleed and blight can
    // reach it without consuming Aegis, and entry keeps those charges.
    if state.steam_qualification.is_none()
        && state.properties.value(&target.document, &format!("{}/health_damage_blocks", target.actor_path))?
            != &Value::Uint32(0)
    {
        return Err("无法预测: Death-door block entry outside Steam state".into());
    }
    let Value::Uint32(mode) = *state.properties.value(
        &target.document, &format!("{}/current_mode_id", target.actor_path),
    )? else {
        return Err("无法预测: invalid Death-door mode identifier".into());
    };
    if mode != 0 {
        // 482b90/483120 load the Hero class list without replacing the
        // current mode. Mode-specific turn callbacks still run separately.
        if steam_route(state) {
            crate::mode_effect::ordinary_hero_round_mode(game, &target.class, mode)?;
        } else if !state.input_context.stop_at_settlement
            || crate::turns::plain_hero_input_mode(game, &target.class, mode).is_err()
        {
            return Err("无法预测: Death-door mode entry hook".into());
        }
    }
    for id in state.properties.children(
        &target.document,
        &format!("{}/buff_group", target.actor_path),
    )? {
        if matches!(
            state.properties.value(
                &target.document,
                &format!("{}/buff_group/{id}/source", target.actor_path)
            )?,
            Value::Uint32(9 | 18 | 19)
        ) {
            return Err("无法预测: serialized permanent Death-door Buff source".into());
        }
    }
    let data = crate::prepared_data::deathdoor_class(game, &target.class)?;
    for id in &data.buffs {
        if !game.buffs.contains_key(id) {
            return Err("无法预测: Death-door class Buff absent".into());
        }
    }
    let guid = match state.properties.value(
        &target.document,
        &format!("{}/buff_group_next_guid", target.actor_path),
    )? {
        Value::Uint32(n) => *n,
        _ => return Err("无法预测: Death-door Buff GUID type".into()),
    };
    let count =
        u32::try_from(data.buffs.len()).map_err(|_| "无法预测: Death-door Buff count overflow")?;
    let next_guid = guid
        .checked_add(count)
        .ok_or("无法预测: Death-door Buff GUID overflow")?;
    Ok(PendingEntry {
        target: target.key,
        hp_bits: hp.to_bits(),
        previously_visited,
        survived,
        guid,
        next_guid,
    })
}
///46d272 passes true to46c1b0:46c420 commits HP/visited/source9 immediately,
/// whereas46c2e2 appends the separate46c610 pressure callback to the Timeline.
pub(crate) fn commit_entry(
    state: &mut BattleState,
    game: &GameData,
    pending: &PendingEntry,
) -> Result<Entered, String> {
    let source = state
        .actors
        .iter()
        .chain(&state.detached_actors)
        .find(|a| a.key == pending.target)
        .ok_or("无法预测: pending Death-door Hero absent")?
        .clone();
    if state.hp(source.key)?.to_bits() != pending.hp_bits
        || hero_bool(state, &source, "visited_deaths_door")? != pending.previously_visited
        || crate::lifecycle::hero_deathblows_survived(state, source.key)? != pending.survived
        || state.properties.value(
            &source.document,
            &format!("{}/buff_group_next_guid", source.actor_path),
        )? != &Value::Uint32(pending.guid)
    {
        return Err("无法预测: pending Death-door callback state changed".into());
    }
    crate::town_goals::deaths_door(state, game)?;
    state.input_context.loot_harm_seen |= state.loot_rolls.is_some();
    state.properties.set(
        &source.document,
        &format!("{}/current_hp", source.actor_path),
        Value::Float32 {
            bits: 0,
            value: 0.0,
        },
    )?;
    state.properties.set(
        &source.document,
        &format!("{}/visited_deaths_door", source.path),
        Value::Bool(true),
    )?;
    // The recovery penalty is transient and yields to the zero-HP rows.
    state.properties.set(
        &source.document,
        &format!("{}/buff_group_next_guid", source.actor_path),
        Value::Uint32(pending.next_guid),
    )?;
    if state.input_context.stop_at_settlement {
        let data = crate::prepared_data::deathdoor_class(game, &source.class)?;
        let rows = data.buffs.iter().zip(pending.guid..pending.next_guid)
            .map(|(id, guid)| crate::skill_buffs::permanent_runtime_node(game, id, guid, 9, 0))
            .collect::<Result<Vec<_>, _>>()?;
        let runtime = state.live_runtime_buffs.entry(source.key).or_default();
        // Steam 482c0e/482c3a clear both recovery sources on entry.
        if state.steam_qualification.is_some() {
            runtime.retain(|row| !matches!(row.at("source").and_then(|node| node.value()), Ok(Value::Uint32(18 | 19))));
        } else if pending.previously_visited {
            runtime.retain(|row| row.at("source").and_then(|node| node.value()) != Ok(&Value::Uint32(18)));
        }
        runtime.extend(rows);
    }
    if steam_route(state) && source.class == "flagellant" && enter_effect_cooldown(state, game, &source)? == 0 {
        let previous = state.input_context.deaths_door_entry_actor.replace(source.key);
        let outcome = flagellant_entry_heal(state, game, &source);
        state.input_context.deaths_door_entry_actor = previous;
        outcome?;
        state.properties.set(&source.document, &format!("{}/deaths_door_enter_effect_round_cooldown", source.path),
            Value::Uint32(1))?;
    }
    Ok(Entered { target: source.key })
}

fn flagellant_entry_heal(state: &mut BattleState, game: &GameData, source: &Actor) -> Result<(), String> {
    let raw = game.effect_source("flagellant_death_door_enter")?;
    let text = |field| dd_data::combat::text(raw, field);
    if text("target")? != "performer_group_other" || text("chance")? != "100%"
        || text("heal_percent")? != "0.10"
        || raw.params.iter().any(|p| !matches!(p.name.as_str(),
            "name" | "target" | "chance" | "heal_percent" | "on_hit" | "on_miss" | "queue"))
    {
        return Err("无法预测: alternate Flagellant Death-door recovery effect".into());
    }
    // ApplyDeathsDoor supplies one cached Rules roll to the party effect.
    let roll = state.rng.draw("Rules", "Flagellant Death-door heal chance", Call::Uniform)?.parse::<f32>()?;
    if roll >= 1.0 { return Ok(()); }
    let party = state.actors.clone();
    let resolver = crate::combat_stats::Resolver::new(game)?;
    for target in party.iter().filter(|a| a.key.side == source.key.side && a.key != source.key) {
        let dead = if target.hero.is_some() {
            crate::lifecycle::hero_is_dead(state, target)?
        } else {
            crate::monster_life::is_dead_for_death_reaction(state, target)?
        };
        if dead { continue; }
        // 482cba applies the class effect with Rules, including each
        // recipient's trait gate before its heal roll.
        crate::effects::trait_acceptance(state, game, raw, target, "Rules")?;
        let stats = resolver.death_door_effect_healing(state, source, target)?;
        let amount = stats.maximum_hp * 0.10;
        let heal = crate::healing::apply_amount_with_stream(
            state, &game.rules, target, stats, amount, "Rules", "Flagellant Death-door heal",
        )?;
        if let Some(roll) = heal.critical_stress_roll {
            crate::effects::self_stress_heal_without_skill(state, game, target.key, "crit_heal_stress_heal", roll)?;
        }
        if target.hero.is_some() && heal.recovery_unavailable {
            recover_with_stream(state, game, target, "Rules", false)?;
        }
        crate::hp_reaction011::cleanup_actor(state, game, target)?;
    }
    Ok(())
}
///46c610 runs after the incoming queued effects (original40 calls22/23),
/// then46c940 samples Rules once per Hero. It does not run Effect's trait gate.
pub(crate) fn apply_pressure(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    entered: &Entered,
) -> Result<Vec<crate::effects::Applied>, String> {
    pressure(state, game, Some(skill), entered, true)
}

pub(crate) fn apply_dot_pressure(
    state: &mut BattleState,
    game: &GameData,
    entered: &Entered,
) -> Result<(), String> {
    pressure(state, game, None, entered, true)?;
    if crate::resolve::has_pending_resolves(state) {
        let pending = crate::resolve::prepare_timeline(state, game)?;
        crate::resolve::finish_timeline_with(state, game, None, pending)?;
    }
    Ok(())
}

pub(crate) fn heart_attack(
    state: &mut BattleState,
    game: &GameData,
    hero: &Actor,
) -> Result<(), String> {
    let virtue = state.properties.value(&hero.document, &format!("{}/virtue_type_id", hero.path))?;
    let affliction = state.properties.value(&hero.document, &format!("{}/affliction_type_id", hero.path))?;
    if virtue != &Value::String(String::new())
        || !matches!(affliction, Value::String(id) if crate::resolve::steam_affliction(state, game, id))
        || hero.hero_skill_rank_override != Some(0)
        || crate::lifecycle::hero_is_dead(state, hero)?
    {
        return Err("无法预测: unsupported heart-attack lifecycle".into());
    }
    let enters = state.hp(hero.key)? > 0.0;
    let entry = if enters { Some(plan_entry(state, game, hero)?) } else { None };
    if !enters {
        require_active(state, game, hero)?;
    }
    let stress_path = format!("{}/m_Stress", hero.path);
    // QueueHeartAttack only schedules callbacks. If already at Death's Door,
    // the death callback completes without a Death Blow resistance roll.
    if enters {
        let stress = crate::combat_stats::Resolver::new(game)?.heart_attack_stress_after(state, hero)?;
        state.properties.set(&hero.document, &stress_path, Value::Float32 {
            bits: stress.to_bits(), value: f64::from(stress),
        })?;
    } else {
        state.properties.set(&hero.document, &stress_path, Value::Float32 {
            bits: 200.0f32.to_bits(), value: 200.0,
        })?;
        for (field, value) in [("damage_source_data", 0), ("damage_source_type", 0), ("damage_type", 12)] {
            state.properties.set(&hero.document, &format!("{}/{field}", hero.actor_path), Value::Uint32(value))?;
        }
        state.properties.set(&hero.document, &format!("{}/is_death_heart_attack_completed", hero.path), Value::Bool(true))?;
    }
    state.properties.set(&hero.document, &format!("{}/has_had_heart_attack", hero.path), Value::Bool(true))?;
    if let Some(entry) = entry {
        let entered = commit_entry(state, game, &entry)?;
        apply_dot_pressure(state, game, &entered)?;
    }
    Ok(())
}

pub(crate) fn apply_pressure_in_party(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, entered: &Entered, include_source: bool,
) -> Result<Vec<crate::effects::Applied>, String> {
    pressure(state, game, skill, entered, include_source)
}

fn pressure(
    state: &mut BattleState,
    game: &GameData,
    skill: Option<&Skill>,
    entered: &Entered,
    include_source: bool,
) -> Result<Vec<crate::effects::Applied>, String> {
    let source = state
        .actors
        .iter()
        .chain(&state.detached_actors)
        .find(|a| a.key == entered.target)
        .ok_or("无法预测: entered Death-door Hero absent")?
        .clone();
    // The queued callback reads the entry's visited flag and iterates the
    // current party. Its source can recover or die before the callback runs.
    if steam_route(state) && hero_bool(state, &source, "visited_deaths_door")? {
        enter_effect_cooldown(state, game, &source)?;
    } else {
        require_active(state, game, &source)?;
    }
    let side = if steam_route(state) { source.key.side } else { Side::Heroes };
    let heroes = state
        .actors
        .iter()
        .filter(|a| a.key.side == side && (include_source || a.key != source.key))
        .cloned()
        .collect::<Vec<_>>();
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let light = resolver
        .critical_stress_light(state)?
        .stress_chance_increase as f32
        / 100.0;
    let rules = &game.rules.stress;
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    let mut out = vec![];
    for target in heroes {
        if target.hero.is_none() {
            state.rng.draw("Rules", "Death-door pressure against a Monster", Call::Uniform)?;
            continue;
        }
        let dead = crate::lifecycle::hero_is_dead(state, &target)?;
        if target.hero_skill_rank_override != Some(0) || dead && !steam && !state.input_context.stop_at_settlement {
            return Err("无法预测: Death-door pressure death/affliction reaction".into());
        }
        let affliction = state.properties.value(
            &target.document,
            &format!("{}/affliction_type_id", target.path),
        )?;
        let virtue = state
            .properties
            .value(&target.document, &format!("{}/virtue_type_id", target.path))?;
        let afflicted = (affliction == &Value::String("depressed".into())
            || matches!(affliction, Value::String(id) if crate::resolve::steam_affliction(state, game, id))
            || state.input_context.stop_at_settlement && matches!(affliction,
                Value::String(id) if matches!(id.as_str(), "masochistic" | "irrational")))
            && virtue == &Value::String(String::new());
        if affliction != &Value::String(String::new()) && !afflicted {
            return Err("无法预测: Death-door pressure death/affliction reaction".into());
        }
        if !matches!(virtue, Value::String(id) if id.is_empty() || crate::resolve::supports_virtue(state, game, id)) {
            return Err("无法预测: Death-door pressure virtue reaction".into());
        }
        let own = target.key == source.key;
        // The previous callback has set visited=true.46c7a6 therefore
        // takes the repeat table even on this first actual entry.
        let chance = if own {
            rules.deaths_door_self_stress_chance_repeat
        } else {
            rules.deaths_door_companion_stress_chance_repeat
        } as f32
            + light;
        let raw = if own {
            rules.deaths_door_self_stress_dmg_repeat
        } else {
            rules.deaths_door_companion_stress_dmg_repeat
        } as f32;
        let roll = state
            .rng
            .draw(
                "Rules",
                format_args!("Death-door pressure {:?} (46c940)", target.key),
                Call::Uniform,
            )?
            .parse::<f32>()?;
        let accepted = chance > roll && !dead;
        let path = format!("{}/m_Stress", target.path);
        let before = state.properties.float(&target.document, &path)?;
        let mut after = before;
        if accepted {
            let amount = if steam && source.key.side == Side::Monsters {
                resolver.contextless_stress_from(state, &source, &target, raw, "deaths_door")?
            } else if let Some(skill) = skill {
                resolver.deathdoor_stress_amount(state, &source, &target, skill, raw)?
            } else {
                resolver.contextless_stress_from(state, &source, &target, raw, "deaths_door")?
            };
            if steam {
                crate::resolve::add_pressure(state, game, skill, &target, amount)?;
                after = state.properties.float(&target.document, &path)?;
            } else {
                after += amount;
                // Retain the original single-step qualification boundary.
                let onset = after >= 100.0 && !afflicted && virtue == &Value::String(String::new())
                    && !crate::resolve::has_pending(state, target.key);
                if !after.is_finite() || after >= 200.0 || onset
                    && !(state.steam_qualification.is_some() && before < 100.0) {
                    return Err("无法预测: Death-door pressure resolve/heart transition".into());
                }
                state.properties.set(
                    &target.document,
                    &path,
                    Value::Float32 {
                        bits: after.to_bits(),
                        value: f64::from(after),
                    },
                )?;
                if onset {
                    crate::resolve::begin_pending_with(state, game, skill, &target)?;
                    after = state.properties.float(&target.document, &path)?;
                }
            }
        }
        out.push(crate::effects::Applied {
            name: "death_door_pressure".into(),
            target: target.key,
            cached_roll: roll,
            threshold: chance,
            accepted,
            stress_before: Some(before),
            stress_after: Some(after),
            buff: None,
        });
    }
    if steam && source.key.side == Side::Monsters {
        advance_bark_rng(state)?;
    }
    Ok(out)
}

fn advance_bark_rng(state: &mut BattleState) -> Result<(), String> {
    let Some(rng) = state.input_context.auxiliary_rng.as_mut() else {
        return Ok(());
    };
    if rng.uniform() >= 0.25 || rng.uniform() >= 0.25 {
        return Ok(());
    }
    let mut candidates = 0;
    for actor in state.actors.iter().filter(|actor| actor.key.side == Side::Heroes && actor.hero.is_some()) {
        if !actor.is_corpse() && state.hp(actor.key)? >= 0.0 {
            candidates += 1;
        }
    }
    if candidates > 0 && let Some(rng) = state.input_context.auxiliary_rng.as_mut() {
        rng.int_n(candidates);
    }
    Ok(())
}

/// Combined component entry retained for existing callers and stale-plan tests.
/// Monster execution uses the two original boundaries independently.
pub fn apply_entry(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    pending: &PendingEntry,
) -> Result<Vec<crate::effects::Applied>, String> {
    let entered = commit_entry(state, game, pending)?;
    apply_pressure(state, game, skill, &entered)
}

#[cfg(test)]
mod entry_timeline_tests {
    use super::*;
    use crate::capture004::Capture;
    use dd_rng_exact::trace::{Recording, TracedStreams};
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires original40 and read-only development data"]
    fn entry_commit_precedes_effects_without_rng_and_pressure_keeps_unknown_boundaries() {
        let root = PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root.join("t4-continuous-200-v1/attempts/0044");
        let capture = Capture::load(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let hero = capture
            .state
            .actors
            .iter()
            .find(|a| a.key.side == Side::Heroes && a.key.guid == 1)
            .unwrap();
        let courtier = capture
            .state
            .actors
            .iter()
            .find(|a| a.class == "skeleton_courtier_B")
            .unwrap();
        let skill = courtier
            .definition
            .skills
            .iter()
            .find(|s| s.id == "tempting_goblet")
            .unwrap();
        let f = |n: f32| Value::Float32 {
            bits: n.to_bits(),
            value: f64::from(n),
        };
        let violations = dd_data::execution004::violations();
        let plan = plan_entry(&capture.state, &capture.game, hero).unwrap();
        let mut committed = capture.state.clone();
        let seeds = committed.rng.snapshot();
        let entered = commit_entry(&mut committed, &capture.game, &plan).unwrap();
        assert_eq!(committed.hp(hero.key).unwrap(), 0.0);
        assert_eq!(committed.rng.snapshot(), seeds);
        assert_eq!(committed.rng.message_count(), 0);
        assert_eq!(
            committed
                .properties
                .value(
                    &hero.document,
                    &format!("{}/buff_group_next_guid", hero.actor_path)
                )
                .unwrap(),
            &Value::Uint32(3327)
        );
        assert_eq!(
            committed
                .properties
                .float(&hero.document, &format!("{}/m_Stress", hero.path))
                .unwrap(),
            121.0
        );

        // Isolate46c610 with its original callback-start stream. No Goblet
        //effect is run in this component control; full original40 is separate.
        let mut seeds = committed.rng.snapshot();
        seeds.insert("Rules".into(), 2026315154);
        committed.rng = TracedStreams::from_states(seeds).unwrap();
        let mut recorded = committed.clone();
        let effects = apply_pressure(&mut recorded, &capture.game, skill, &entered).unwrap();
        assert_eq!(effects.len(), 4);
        assert_eq!(recorded.rng.message_count(), 4);
        assert_eq!(recorded.rng.state("Rules").unwrap(), 1504493668);
        assert_eq!(
            recorded.rng.state("Battle").unwrap(),
            committed.rng.state("Battle").unwrap()
        );
        let mut fast = committed.clone();
        fast.rng.set_recording(Recording::Search);
        apply_pressure(&mut fast, &capture.game, skill, &entered).unwrap();
        assert_eq!(fast.rng.snapshot(), recorded.rng.snapshot());
        assert_eq!(fast.rng.message_count(), 4);
        assert!(fast.rng.records().is_empty());
        for name in recorded.properties.coverage().keys() {
            assert!(
                fast.properties.export(name).unwrap() == recorded.properties.export(name).unwrap(),
                "recorders differ: {name}"
            );
        }
        for variant in 0..6 {
            let mut state = committed.clone();
            let (field, value, expected_count, message) = match variant {
                0 => (
                    format!("{}/affliction_type_id", hero.path),
                    Value::String("paranoid".into()),
                    1,
                    "affliction reaction",
                ),
                1 => (
                    format!("{}/virtue_type_id", hero.path),
                    Value::String("stalwart".into()),
                    1,
                    "affliction reaction",
                ),
                2 => (
                    format!("{}/m_Stress", hero.path),
                    f(199.0),
                    2,
                    "resolve/heart transition",
                ),
                3 => {
                    state
                        .properties
                        .set(
                            &hero.document,
                            &format!("{}/affliction_type_id", hero.path),
                            Value::String(String::new()),
                        )
                        .unwrap();
                    (
                        format!("{}/m_Stress", hero.path),
                        f(99.0),
                        2,
                        "resolve/heart transition",
                    )
                }
                4 => (
                    format!("{}/current_hp", hero.actor_path),
                    f(1.0),
                    0,
                    "nonordinary active",
                ),
                _ => (
                    format!("{}/has_had_heart_attack", hero.path),
                    Value::Bool(true),
                    0,
                    "nonordinary active",
                ),
            };
            state.properties.set(&hero.document, &field, value).unwrap();
            let before = state.clone();
            let reason = apply_pressure(&mut state, &capture.game, skill, &entered).unwrap_err();
            assert!(reason.contains(message), "control{variant}: {reason}");
            assert_eq!(state.rng.message_count(), expected_count);
            for name in before.properties.coverage().keys() {
                assert!(
                    state.properties.export(name) == before.properties.export(name),
                    "control{variant}: {name}"
                );
            }
        }
        assert_eq!(capture.state.hp(hero.key).unwrap(), 2.0);
        assert_eq!(capture.state.rng.message_count(), 0);
        assert_eq!(dd_data::execution004::violations(), violations);
    }
}

/// Positive ordinary Monster damage against an already-zero-HP Hero.
/// Reuse the saved survival count and cached resistance for repeat checks.
pub(crate) fn apply_native_hit(
    state: &mut BattleState, game: &GameData, attacker: &Actor, target: &Actor,
    skill: &Skill, received: f32, kind: u32,
) -> Result<Option<Entered>, String> {
    if received <= 0.0 {
        return Ok(None);
    }
    let (source, source_type) = if attacker.hero.is_some() {
        (attacker.key.guid, 6)
    } else {
        (dd_data::dson013::hash(&attacker.class), 5)
    };
    for (field, value) in [("damage_source_data", source), ("damage_source_type", source_type), ("damage_type", kind)] {
        state.properties.set(
            &target.document, &format!("{}/{field}", target.actor_path), Value::Uint32(value),
        )?;
    }
    if crate::lifecycle::hero_is_dead(state, target)? {
        return Ok(None);
    }
    let before = state.hp(target.key)?;
    let after = before - received;
    if after > 0.0 {
        state.properties.set(&target.document, &format!("{}/current_hp", target.actor_path),
            Value::Float32 { bits: after.to_bits(), value: f64::from(after) })?;
        Ok(None)
    } else if before > 0.0 {
        let entry = plan_entry(state, game, target)?;
        commit_entry(state, game, &entry).map(Some)
    } else {
        survive_hit(state, game, attacker, target, skill)?;
        Ok(None)
    }
}

pub fn survive_hit(
    state: &mut BattleState,
    game: &GameData,
    attacker: &Actor,
    target: &Actor,
    skill: &Skill,
) -> Result<bool, String> {
    let native_hero = steam_route(state) && target.hero.is_some();
    if (native_hero && attacker.key.side == target.key.side)
        || (!native_hero && (attacker.key.side != Side::Monsters || target.key.side != Side::Heroes))
        || target.hero_skill_rank_override != Some(0)
        || state.hp(target.key)? != 0.0
        || crate::lifecycle::hero_is_dead(state, target)?
    {
        return Err("无法预测: nonordinary zero-HP incoming damage".into());
    }
    if !hero_bool(state, target, "visited_deaths_door")?
        || hero_bool(state, target, "has_had_heart_attack")? && !steam_route(state)
    {
        return Err("无法预测: zero-HP damage lifecycle flags not aligned".into());
    }
    let count = crate::lifecycle::hero_deathblows_survived(state, target.key)?;
    let steam_route = state.steam_qualification.is_some() && state.route_loot.is_some();
    if count != 0 && !state.input_context.stop_at_settlement && !steam_route {
        return Err("无法预测: later survived Death-blow event lifecycle not aligned".into());
    }
    let ignore_door = if native_hero && attacker.hero.is_some() {
        let hero = attacker.hero.as_ref().unwrap();
        let rank = hero.skills.iter().find(|entry| entry.id == skill.id).map(|entry| entry.trained_rank.to_string());
        let doc = game.hero_document(&attacker.class)?;
        let mut ignores = false;
        for row in doc.records_keyed("combat_skill").filter(|row| {
            dd_data::combat::text(row, "id") == Ok(skill.id.as_str())
                && rank.as_deref().is_none_or(|rank| dd_data::combat::text(row, "level") == Ok(rank))
        }) {
            if row.param("ignore_deathsdoor").is_some() {
                ignores |= crate::effects::flag(row, "ignore_deathsdoor")?;
            }
        }
        ignores
    } else {
        crate::prepared_data::deathblow_ignores_door(game, &attacker.class, &skill.id)?
    };
    if ignore_door {
        return Err("无法预测: skill ignores Death-door resistance".into());
    }
    let chance = crate::combat_stats::Resolver::new(game)?
        .deathblow_threshold(state, attacker, target, skill)?;
    roll_survival(state, target, count, chance, state.input_context.stop_at_settlement || steam_route, "Battle")
}

pub(crate) fn survive_dot(
    state: &mut BattleState, game: &GameData, target: &Actor,
) -> Result<bool, String> {
    survive_contextless(state, game, target, "Battle")
}

pub(crate) fn survive_reflection(
    state: &mut BattleState, game: &GameData, target: &Actor,
) -> Result<bool, String> {
    survive_contextless(state, game, target, "Rules")
}

pub(crate) fn survive_contextless(
    state: &mut BattleState, game: &GameData, target: &Actor, stream: &str,
) -> Result<bool, String> {
    require_active(state, game, target)?;
    let count = crate::lifecycle::hero_deathblows_survived(state, target.key)?;
    let chance = crate::combat_stats::Resolver::new(game)?.contextless_deathblow_threshold(state, target)?;
    roll_survival(state, target, count, chance, true, stream)
}

pub(crate) fn survive_effect_damage(
    state: &mut BattleState, game: &GameData, performer: &Actor, target: &Actor,
    skill: &Skill, stream: &str,
) -> Result<bool, String> {
    require_active(state, game, target)?;
    let count = crate::lifecycle::hero_deathblows_survived(state, target.key)?;
    let chance = crate::combat_stats::Resolver::new(game)?
        .deathblow_threshold(state, performer, target, skill)?;
    roll_survival(state, target, count, chance, true, stream)
}

pub(crate) fn survive_actout_attack(
    state: &mut BattleState,
    game: &GameData,
    attacker: &Actor,
    target: &Actor,
) -> Result<bool, String> {
    // The act-out damage callback has a dealing actor and no skill argument.
    // Only the unmodified attacker cache agrees with the contextless DOT gate.
    if crate::combat_stats::Resolver::new(game)?.has_buff_stat(state, attacker, "deathblow_chance")? {
        return Err("无法预测: act-out attacker Death-blow modifier".into());
    }
    survive_dot(state, game, target)
}

fn roll_survival(
    state: &mut BattleState, target: &Actor, count: u32, chance: f32, allow_death: bool, stream: &str,
) -> Result<bool, String> {
    let roll = state
        .rng
        .draw(stream, "Death-blow survival test (46d160)", Call::Uniform)?
        .parse::<f32>()?;
    state.input_context.deathblow_checks += 1;
    if chance > roll
        || crate::combat_config::Config::registered()?
            .deathblow_policy
            .force_hero_deathblow
    {
        if !allow_death {
            return Err("无法预测: lethal Death-blow aftermath not aligned".into());
        }
        state.properties.set(
            &target.document,
            &format!("{}/current_hp", target.actor_path),
            Value::Float32 { bits: (-1.0f32).to_bits(), value: -1.0 },
        )?;
        if state.steam_qualification.is_some() {
            state.set_immobilized(target.key, false)?;
        }
        state.input_context.fallen_at_deaths_door.insert(target.key);
        return Ok(false);
    }
    // Steam 4839a6 increments the serialized counter before notifying the
    // survived event. 483921's lethal path does not increment it.
    let next = if state.steam_qualification.is_some() {
        count.wrapping_add(1)
    } else {
        count.checked_add(1).ok_or("Death-blow survival count overflow")?
    };
    state.properties.set(
        &target.document,
        &format!("{}/dd_test_survived", target.path),
        Value::Uint32(next),
    )?;
    Ok(true)
}

pub fn recover(state: &mut BattleState, game: &GameData, target: &Actor) -> Result<(), String> {
    recover_with_stream(state, game, target, "Battle", false)
}

pub(crate) fn recover_from_queued_critical_heal(
    state: &mut BattleState, game: &GameData, target: &Actor,
) -> Result<(), String> {
    recover_with_stream(state, game, target, "Battle", true)
}

pub(crate) fn settle_queued_critical_recoveries(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    for (key, heart) in state.input_context.queued_critical_recoveries.take().unwrap_or_default() {
        if let Some(target) = state.actors.iter().find(|actor| actor.key == key).cloned() {
            attach_recovery_buffs(state, game, &target, heart)?;
        }
    }
    Ok(())
}

fn recover_with_stream(
    state: &mut BattleState, game: &GameData, target: &Actor, stream: &str, queued_critical: bool,
) -> Result<(), String> {
    if (target.key.side != Side::Heroes && !(steam_route(state) && target.hero.is_some()))
        || target.hero_skill_rank_override != Some(0)
        || crate::lifecycle::hero_is_dead(state, target)?
        || state.hp(target.key)? <= 0.0
    {
        return Err("无法预测: nonordinary death-door recovery".into());
    }
    let flag = |name: &str| -> Result<bool, String> {
        match state
            .properties
            .value(&target.document, &format!("{}/{name}", target.path))?
        {
            Value::Bool(value) => Ok(*value),
            _ => Err(format!("无法预测: recovery Hero flag {name}")),
        }
    };
    let heart = flag("has_had_heart_attack")?;
    if !flag("visited_deaths_door")? || heart && !steam_route(state) {
        return Err(
            "无法预测: recovery without ordinary visited death door or after heart attack".into(),
        );
    }
    crate::lifecycle::hero_deathblows_survived(state, target.key)?;
    state.properties.set(
        &target.document,
        &format!("{}/dd_test_survived", target.path),
        Value::Uint32(0),
    )?;
    if queued_critical && state.input_context.steam_recovery_rows_observed
        && let Some(recoveries) = state.input_context.queued_critical_recoveries.as_mut()
    {
        recoveries.push((target.key, heart));
    } else {
        attach_recovery_buffs(state, game, target, heart)?;
    }
    // The recovery bark gate runs at healing time, including when a
    // queued critical heal attaches the recovery Buffs after the FIFO.
    state.rng.draw(stream, "death-door recovery bark gate", Call::Uniform)?.parse::<f32>()?;
    Ok(())
}

fn attach_recovery_buffs(
    state: &mut BattleState, game: &GameData, target: &Actor, heart: bool,
) -> Result<(), String> {
    let enabled = recovery_debuffs_enabled(state.properties.value("persist.game.json", RECOVERY_DEBUFFS_OPTION)?)?;
    let mut count = 0u32;
    if enabled {
        let doc = game.hero_document(&target.class)?;
        let records = doc.records_keyed("deaths_door").collect::<Vec<_>>();
        if records.len() != 1 {
            return Err("无法预测: unique recovery class record absent".into());
        }
        let ids = &records[0]
            .param(if heart { "recovery_heart_attack_buffs" } else { "recovery_buffs" })
            .ok_or("无法预测: recovery Buff list absent")?
            .values;
        for id in ids {
            if !game.buffs.contains_key(&id.text) {
                return Err("无法预测: recovery library Buff absent".into());
            }
            count = count
                .checked_add(1)
                .ok_or("无法预测: recovery Buff count overflow")?;
        }
    }
    let guid_path = format!("{}/buff_group_next_guid", target.actor_path);
    let next = match state.properties.value(&target.document, &guid_path)? {
        Value::Uint32(value) => value
            .checked_add(count)
            .ok_or("无法预测: recovery Buff GUID overflow")?,
        _ => return Err("无法预测: recovery Buff GUID type".into()),
    };
    //46cab0 appends permanent source18 rows with duration-1; these rows are
    //not serialized. The existing positive-HP Resolver reconstructs the same
    //class list. Their GUID allocations are still saved and must advance.
    state
        .properties
        .set(&target.document, &guid_path, Value::Uint32(next))?;
    if state.input_context.steam_recovery_rows_observed {
        let mut added = Vec::new();
        if enabled {
            let doc = game.hero_document(&target.class)?;
            let field = if heart { "recovery_heart_attack_buffs" } else { "recovery_buffs" };
            let ids = &doc.records_keyed("deaths_door").next()
                .and_then(|record| record.param(field)).ok_or("missing original recovery Buff list")?.values;
            for (id, guid) in ids.iter().zip(next - count..next) {
                added.push(crate::skill_buffs::permanent_runtime_node(game, &id.text, guid, if heart { 19 } else { 18 }, 0)?);
            }
        }
        let buffs = state.live_runtime_buffs.entry(target.key).or_default();
        buffs.retain(|row| row.at("source").and_then(|source| source.value()) != Ok(&Value::Uint32(9)));
        buffs.extend(added);
    }
    Ok(())
}
