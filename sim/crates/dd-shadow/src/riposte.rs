//! Acquiring a normal performer Riposte, including repeated acquisition.
//! Original5b1bc0 appends another set; it does not replace earlier Buffs.
//! Isolated counterattack construction is separate from HP/Timeline application.
use crate::{
    battle_state::{Actor, BattleState},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
    skill_buffs::stat_buff_node,
};
use dd_data::combat::{GameData, HeroRiposte, Skill};
use serde::Serialize;
#[derive(Debug, Serialize)]
pub struct Counterattack {
    pub performer: crate::battle_state::ActorKey,
    pub skill: String,
    pub incoming_hit: bool,
    pub chance: f32,
    pub roll: f32,
    pub accepted: bool,
    pub target: Option<crate::action::TargetResult>,
    pub complete_decision: bool,
}
// Steam 28385 (5bb47a..5bb644) looks up the defender's class riposte
// before rolling Battle, even when the resulting chance is zero.
pub(crate) fn steam_monster_counter(state: &BattleState, actor: &Actor) -> bool {
    state.steam_qualification.is_some() && actor.hero.is_none()
        && class_skill(actor).is_some()
}

pub(crate) fn class_skill(actor: &Actor) -> Option<&Skill> {
    match actor.hero.as_ref().and_then(|hero| hero.native_riposte.as_ref()) {
        Some(HeroRiposte::Combat(skill)) => Some(skill),
        _ => actor.definition.mechanics.riposte.as_deref(),
    }
}

pub(crate) fn has_class_entry(actor: &Actor) -> bool {
    actor.hero.as_ref().is_some_and(|hero| hero.native_riposte.is_some())
        || actor.definition.mechanics.riposte.is_some()
}

/// The incoming Hero hit can break Siren control before 59ecb0 reaches the
/// former target. The original still evaluates its Hero Riposte gate.
/// Native59ecb0 after incoming Timeline damage. This only constructs
/// counterattack results, without
/// resolving their later effects, barks, deaths or next-decision scheduling.
pub fn build_counterattacks(
    state: &mut BattleState,
    game: &GameData,
    incoming: &crate::monster_combat::Results,
) -> Result<Vec<Counterattack>, String> {
    let enemy = state
        .actors
        .iter()
        .find(|a| a.key == incoming.choice.actor)
        .ok_or("missing original incoming attacker")?
        .clone();
    let incoming_skill = enemy
        .definition
        .skills
        .iter()
        .find(|s| s.id == incoming.choice.skill)
        .ok_or("missing original incoming skill")?;
    build_for_attack(state, game, &enemy, incoming_skill, incoming.does_damage, &incoming.targets)
}

pub(crate) fn build_for_attack(
    state: &mut BattleState,
    game: &GameData,
    enemy: &Actor,
    incoming_skill: &Skill,
    does_damage: bool,
    incoming_results: &[crate::action::TargetResult],
) -> Result<Vec<Counterattack>, String> {
    use crate::{battle_state::Side, combat_rolls::RollBatch, native_schema::Value};
    use dd_rng_exact::trace::Call;
    // Original eda936/59ecef checks Attack::DoesDamage before clearing the
    // counterattack vector or testing the separate can_be_riposted flag.
    if !does_damage || !incoming_skill.tactical.can_be_riposted {
        return Ok(vec![]);
    }
    let controlled_battle = state.steam_qualification.is_some() && state.route_loot.is_some()
        && state.actors.iter().any(|actor| actor.key.side == Side::Monsters && actor.hero.is_some());
    if controlled_battle && actor_is_dead(state, enemy)? {
        return Ok(vec![]);
    }
    let config = crate::combat_config::Config::registered()?;
    let mut out = vec![];
    for result in incoming_results {
        let actor = state
            .actors
            .iter()
            .find(|a| a.key == result.target)
            .ok_or("missing original counterattacker")?
            .clone();
        let skill = class_skill(&actor);
        let skill_id = match skill {
            Some(skill) => &skill.id,
            None => match actor.hero.as_ref().and_then(|hero| hero.native_riposte.as_ref()) {
                Some(HeroRiposte::ArtOnly(id)) => id,
                _ => continue,
            },
        };
        let monster = actor.hero.is_none();
        let steam_monster = steam_monster_counter(state, &actor);
        if actor.key.side == enemy.key.side
            || !controlled_battle && (monster && (!(state.input_context.stop_at_settlement || steam_monster) || enemy.hero.is_none())
                || !monster && (actor.key.side != Side::Heroes || enemy.key.side != Side::Monsters))
        {
            return Err("无法预测: counterattack outside ordinary Hero vs Monster".into());
        }
        // Steam looks up the class's reaction directly. The normal skill
        // selection mode filter does not run before the counterattack roll.
        if state.steam_qualification.is_none() && let Some(skill) = skill
            && !skill.tactical.valid_modes.is_empty()
        {
            let mode = state.properties.value(&actor.document,
                &format!("{}/current_mode_id", actor.actor_path))?;
            if !skill.tactical.valid_modes.iter().any(|id| {
                *mode == Value::Uint32(dd_data::dson013::hash(id))
            }) {
                continue;
            }
        }
        let actor_hp = state
            .properties
            .float(&actor.document, &format!("{}/current_hp", actor.actor_path))?;
        if steam_monster && actor_hp <= 0.0 {
            continue;
        }
        if state.steam_qualification.is_some() && actor.hero.is_some()
            && crate::lifecycle::hero_is_dead(state, &actor)?
        {
            continue;
        }
        let living_at_door = (state.input_context.stop_at_settlement || state.steam_qualification.is_some())
            && actor.hero.is_some()
            && actor_hp == 0.0 && !crate::lifecycle::hero_is_dead(state, &actor)?;
        // Steam 5bb45f checks the original attacker's IsDead before each
        // counter. An attacking Hero can still be hit at Death's Door.
        if steam_monster && crate::lifecycle::hero_is_dead(state, enemy)? {
            continue;
        }
        if actor_hp <= 0.0 && !living_at_door
            || !steam_monster && state.hp(enemy.key)? <= 0.0
        {
            return Err("无法预测: counterattack death/death-door eligibility not aligned".into());
        }
        if state
            .properties
            .float(&actor.document, &format!("{}/stunned", actor.actor_path))?
            > 0.0
        {
            continue;
        }
        let resolver = Resolver::for_riposte(game, actor.key)?;
        let name = if result.result.hit {
            "riposte_on_hit_chance"
        } else {
            "riposte_on_miss_chance"
        };
        let bounds = config
            .riposte_gate
            .get(name)
            .ok_or("missing Riposte bounds")?;
        let modifier = |stat| match skill {
            Some(skill) => resolver.effect_modifier(state, &actor, &enemy, skill, stat, name),
            // With no combat definition there is no Riposte skill context to
            // supply. The native stat cache supplies the gate's base of zero.
            None => resolver.contextless_stat(state, &actor, stat, name),
        };
        let add = modifier("combat_stat_add")?;
        let multiply = modifier("combat_stat_multiply")?;
        let chance =
            (add + multiply * add).clamp(f32::from_bits(bounds[0]), f32::from_bits(bounds[1]));
        // A class with a Riposte skill still tests the gate when its amount
        // is zero. Do not filter eligibility by an active status Buff here.
        let roll = state
            .rng
            .draw("Battle", "Riposte trigger (59ef3e)", Call::Uniform)?
            .parse::<f32>()
            .map_err(|e| e.to_string())?;
        let accepted = chance >= roll;
        let target = if accepted {
            let skill = skill.ok_or_else(|| format!(
                "无法预测: accepted Riposte {skill_id} has only a class art definition"
            ))?;
            // The Monster's temporary reaction skill is absent from the next
            // Steam Hero decision. Hero reactions retain their selected skill.
            if !steam_monster {
                crate::action_context::selected(state, actor.key, skill);
            }
            crate::skill_buffs::refresh_for_actor(state, game, skill, &actor)?;
            let stats = resolver.attack(state, actor.key, enemy.key, skill)?;
            let batch = RollBatch::begin_riposte(&mut state.rng, "Riposte")?;
            let result = batch.target(&mut state.rng, &game.rules, &stats, !monster, "Riposte")?;
            Some(crate::action::TargetResult {
                target: enemy.key,
                stats,
                result,
            })
        } else {
            None
        };
        out.push(Counterattack {
            performer: actor.key,
            skill: skill_id.clone(),
            incoming_hit: result.result.hit,
            chance,
            roll,
            accepted,
            target,
            complete_decision: false,
        });
    }
    Ok(out)
}

pub(crate) fn consume_buffs(
    state: &mut BattleState, game: &GameData, counter: &Counterattack,
) -> Result<(), String> {
    if state.steam_qualification.is_none() || counter.target.is_none() {
        return Ok(());
    }
    let actor = state.actors.iter().find(|actor| actor.key == counter.performer)
        .ok_or("original Riposte Buff owner absent")?.clone();
    // 5bb99a runs after the accepted counter's target effects. 486f80
    // matches the rule ID and the consume bit, regardless of hit or crit.
    crate::conditional_buffs::consume_on_rule(state, game, &actor, 25)
}

pub(crate) fn actor_is_dead(state: &BattleState, actor: &Actor) -> Result<bool, String> {
    if actor.hero.is_some() {
        crate::lifecycle::hero_is_dead(state, actor)
    } else {
        crate::monster_life::is_dead_for_death_reaction(state, actor)
    }
}

/// Apply a constructed counterattack against the Hero interface, regardless
/// of its current faction. Its pressure callback remains in the caller FIFO.
pub(crate) fn apply_to_hero(
    state: &mut BattleState, game: &GameData, reaction: &Counterattack, effects: &mut Vec<Applied>,
) -> Result<Option<crate::death_door::Entered>, String> {
    let Some(result) = &reaction.target else { return Ok(None); };
    if !result.result.hit { return Ok(None); }
    let actor = state.actors.iter().find(|actor| actor.key == reaction.performer)
        .ok_or("counterattacker no longer present")?.clone();
    let target = state.actors.iter().find(|actor| actor.key == result.target)
        .ok_or("counterattack recipient no longer present")?.clone();
    let skill = class_skill(&actor).ok_or("counterattack skill missing")?;
    let resolver = Resolver::for_riposte(game, actor.key)?;
    let received = (result.result.damage * resolver.damage_received(state, &actor, &target, skill)?).round();
    let mut entered = None;
    if received > 0.0 && !crate::health_damage_block::consume(state, &target, received, 17)? {
        let before = state.hp(target.key)?;
        let dead = crate::lifecycle::hero_is_dead(state, &target)?;
        entered = crate::death_door::apply_native_hit(state, game, &actor, &target, skill, received, 17)?;
        if !dead && !crate::lifecycle::hero_is_dead(state, &target)? {
            effects.extend(crate::hp_reaction011::after_damage(state, game, &target, before, true)?);
        }
        if !dead {
            crate::hit_feedback::accumulate(state, &resolver, &actor, &target, skill, result.result.damage, before)?;
        }
    }
    Ok(entered)
}

pub(crate) fn apply_monster_damage(
    state: &mut BattleState,
    game: &GameData,
    reaction: &Counterattack,
    effects: &mut Vec<Applied>,
) -> Result<Option<(crate::death_door::Entered, Skill)>, String> {
    use crate::native_schema::Value;
    let Some(result) = &reaction.target else { return Ok(None); };
    if !result.result.hit {
        return Ok(None);
    }
    let actor = state.actors.iter().find(|actor| actor.key == reaction.performer)
        .ok_or("counterattacker no longer present")?.clone();
    let target = state.actors.iter().find(|actor| actor.key == result.target)
        .ok_or("counterattack recipient no longer present")?.clone();
    if actor.hero.is_some() || target.hero.is_none() {
        return Err("无法预测: Monster counterattack requires a Hero recipient".into());
    }
    let skill = class_skill(&actor).ok_or("Monster counterattack missing")?;
    let resolver = Resolver::for_riposte(game, actor.key)?;
    let received = (result.result.damage * resolver.damage_received(state, &actor, &target, skill)?)
        .round();
    if received <= 0.0 || crate::health_damage_block::consume(state, &target, received, 17)? {
        return Ok(None);
    }
    let before = state.hp(target.key)?;
    let after = before - received;
    let entered = if after > 0.0 {
        state.properties.set(&target.document, &format!("{}/current_hp", target.actor_path),
            Value::Float32 { bits: after.to_bits(), value: f64::from(after) })?;
        None
    } else if before > 0.0 {
        let pending = crate::death_door::plan_entry(state, game, &target)?;
        Some((crate::death_door::commit_entry(state, game, &pending)?, skill.clone()))
    } else {
        crate::death_door::survive_hit(state, game, &actor, &target, skill)?;
        None
    };
    for (name, value) in [
        ("damage_source_data", dd_data::dson013::hash(&actor.class)),
        ("damage_source_type", 5),
        ("damage_type", 17),
    ] {
        state.properties.set(
            &target.document, &format!("{}/{name}", target.actor_path), Value::Uint32(value),
        )?;
    }
    crate::hit_feedback::accumulate(state, &resolver, &actor, &target, skill, result.result.damage, before)?;
    if entered.is_none() {
        effects.extend(crate::hp_reaction011::after_damage(state, game, &target, before, true)?);
    }
    Ok(entered)
}

const RIPOSTE_STATS: [&str; 10] = [
    "damage_low", "damage_high", "defense_rating", "protection_rating", "speed_rating", "attack_rating",
    "crit_chance", "max_hp", "riposte_on_hit_chance", "riposte_on_miss_chance",
];

pub(crate) fn buff_rows(record: &dd_data::darkest::Record, duration: i32) -> Result<Vec<crate::native_tree::Node>, String> {
    // Original4acc06 constructs status26 first, then4aa967 constructs the
    // stat rows with rule25, regardless of source or finite duration.
    let effect = record.param("riposte_effect").and_then(|p| p.values.first())
        .map_or("", |value| value.text.as_str());
    let mut rows = vec![stat_buff_node(26, effect, 1.0, duration, 14, 0, "")];
    for stat in RIPOSTE_STATS {
        for (suffix, kind) in [("add", 2), ("multiply", 3)] {
            let name = format!("{stat}_{suffix}");
            if record.param(&name).is_some() {
                let amount = crate::native_number::darkest(dd_data::combat::text(record, &name)?)?;
                if amount != 0.0 {
                    rows.push(stat_buff_node(kind, stat, amount, duration, 14, 25, ""));
                }
            }
        }
    }
    if record.param("buff_duration_type").is_some() {
        let timing = dd_data::combat::text(record, "buff_duration_type")?;
        if !matches!(timing, "after_turn" | "before_turn" | "combat_end" | "quest_end") {
            return Err("无法预测: unsupported Riposte duration event".into());
        }
        for row in &mut rows {
            row.at_mut("duration_type")?.set(crate::native_schema::Value::String(timing.into()))?;
        }
    }
    Ok(rows)
}

pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    let r = game.effect_source(&p.name)?;
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "riposte",
        "duration",
        "on_hit",
        "on_miss",
        "apply_once",
        "riposte_validate",
        "combat_stat_buff",
        "riposte_effect",
        "queue",
        "has_description",
        "buff_duration_type",
    ];
    let friendly_grant = performer.hero.is_none() && target.hero.is_none()
        && performer.key.side == target.key.side
        && r.param("riposte_validate").is_some()
        && !crate::effects::flag(r, "riposte_validate")?;
    if performer.key != target.key && !friendly_grant
        || r.params.iter().any(|v| {
            !allowed.contains(&v.name.as_str())
                && !RIPOSTE_STATS
                    .iter()
                    .any(|s| v.name == format!("{s}_add") || v.name == format!("{s}_multiply"))
        })
    {
        return Err("无法预测: nonordinary Riposte acquisition not aligned".into());
    }
    let number = |name: &str| crate::native_number::darkest(dd_data::combat::text(r, name)?);
    if number("riposte")? != 1.0 {
        return Err("无法预测: unsupported Riposte operation".into());
    }
    // Stat26's immutable registration byte+54 is zero in build28063
    // (7308c ->2a80524).4acc96 therefore uses1, even on a critical.
    // This is build configuration, not a missing live runtime field.
    let config = crate::combat_config::Config::registered()?;
    let multiplier = if config.riposte_duration_critical_multiplier {
        p.critical_multiplier.unwrap_or(1.0)
    } else {
        1.0
    };
    if !multiplier.is_finite() || multiplier < 1.0 {
        return Err("无法预测: invalid critical Riposte duration multiplier".into());
    }
    let base_duration = number("duration")?;
    if base_duration.fract() != 0.0 || base_duration < 1.0 || base_duration >= i32::MAX as f32 {
        return Err("无法预测: unsupported Riposte duration".into());
    }
    let steam = state.steam_qualification.is_some();
    let resolver = Resolver::new(game)?;
    if !steam {
        resolver.require_unmodified_buff_duration(state, target)?;
    }
    let threshold = p.base_chance(r)?;
    let roll = crate::effects::adjusted_roll(game, r, p)?;
    let accepted = threshold > roll;
    let buff = if accepted {
        let mut status_multiplier = multiplier;
        let mut stat_multiplier = multiplier;
        if steam {
            // 4c7248 combines the Riposte-specific and ordinary duration
            // slots for stat26. Its auxiliary stat Buffs use rule25, so
            // 4ca361 chooses only the Riposte-specific slot for them.
            let riposte = resolver.attachment_duration_modifier(state, performer, target, Some(skill), 25)?;
            let ordinary = resolver.attachment_duration_modifier(state, performer, target, Some(skill), 0)?;
            status_multiplier = (riposte + multiplier) + ordinary;
            stat_multiplier = 1.0 + riposte;
        }
        let status_duration = (base_duration * status_multiplier).round();
        let stat_duration = (base_duration * stat_multiplier).round();
        if [status_duration, stat_duration].iter().any(|duration|
            !duration.is_finite() || *duration < i32::MIN as f32 || *duration >= i32::MAX as f32)
        {
            return Err("无法预测: Riposte duration outside native range".into());
        }
        let mut rows = buff_rows(r, stat_duration as i32)?;
    // A combat-stat payload constructs its ordinary stat entries separately
    // from the counterattack status. They also affect the next normal turn.
    if steam && r.param("combat_stat_buff").is_some() && number("combat_stat_buff")? > 0.0 {
        for row in rows.iter_mut().skip(1) {
            row.at_mut("source")?.set(Value::Uint32(1))?;
            row.at_mut("rule")?.set(Value::Uint32(0))?;
            row.at_mut("duration")?.set(Value::Int32((base_duration * (1.0 +
                resolver.attachment_duration_modifier(state, performer, target, Some(skill), 0)?)).round() as i32))?;
        }
    }
        rows[0].at_mut("duration")?.set(Value::Int32(status_duration as i32))?;
        let attached = crate::buffs::append_rows(state, target, rows)?;
        crate::conditional_buffs::refresh(state, target, None)?;
        attached.into_iter().next()
    } else {
        None
    };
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

/// Resolve effects attached to active Riposte rows using the counter's own
/// TargetData. The incoming attack's effect roll belongs to a different list.
pub(crate) fn attached_effects(
    state: &BattleState,
    game: &GameData,
    actor: &Actor,
    skill: &Skill,
    roll: &crate::action::EffectRoll,
) -> Result<Vec<Pending>, String> {
    if state.steam_qualification.is_none() {
        return Ok(Vec::new());
    }
    let path = format!("{}/buff_group", actor.actor_path);
    let group;
    let rows = match state.properties.object_block(&actor.document, &path) {
        Some(rows) => rows.as_ref(),
        None => {
            group = state.properties.subtree(&actor.document, &path)?;
            group.children()?
        }
    };
    let mut effects = Vec::new();
    for row in rows {
        if row.at("stat_type")?.value()? != &Value::Uint32(26)
            || row.at("source")?.value()? != &Value::Uint32(14)
            || row.at("duration")?.value()? == &Value::Int32(0)
        {
            continue;
        }
        let Value::String(name) = row.at("stat_sub_type")?.value()? else {
            return Err("Invalid Riposte effect name".into());
        };
        if !name.is_empty() {
            effects.push(game.effect(name)?);
        }
    }
    if effects.is_empty() {
        return Ok(Vec::new());
    }
    let mut attached = skill.clone();
    attached.effects = effects;
    crate::effects::plan_vector(state, game, &attached, actor.key, std::slice::from_ref(roll))
}

pub(crate) enum HeroCounterEffect {
    Skill(Pending),
    Equipment(Pending),
}

pub(crate) struct HeroCounterEffects<'a> {
    skill: Skill,
    equipment: crate::trinket_events::SkillEffects<'a>,
}

impl<'a> HeroCounterEffects<'a> {
    pub(crate) fn settle(
        &mut self, state: &mut BattleState, game: &GameData, pending: &HeroCounterEffect,
        effects: &mut Vec<Applied>, healing: &mut Vec<crate::healing::HealResult>,
    ) -> Result<(), String> {
        match pending {
            HeroCounterEffect::Skill(pending) => {
                effects.extend(crate::effect_dispatch::dispatch(state, game, &self.skill, pending, "Battle", false)?);
                Ok(())
            }
            HeroCounterEffect::Equipment(pending) => {
                self.equipment.settle_riposte(state, game, &self.skill, pending, effects, healing)
            }
        }
    }
}

/// The result-stage collector uses the original attack skill
/// even when handling the separate counter result. The source, hit,
/// critical and cached chance roll are all from the counter. The next
/// counter starts a fresh result-phase ledger.
pub(crate) fn result_effects<'a>(
    state: &mut BattleState, game: &'a GameData, incoming: &Skill, reaction: &Counterattack,
    effects: &mut Vec<Applied>,
) -> Result<Option<(HeroCounterEffects<'a>, Vec<HeroCounterEffect>)>, String> {
    let Some(result) = &reaction.target else { return Ok(None) };
    if state.steam_qualification.is_none() { return Ok(None); }
    let Some(actor) = state.actors.iter().find(|a| a.key == reaction.performer && a.hero.is_some())
        else { return Ok(None); };
    let skill = class_skill(actor).ok_or("counterattack skill missing")?.clone();
    let roll = crate::action::EffectRoll::attack(result.target, &result.result);
    let mut equipment = crate::trinket_events::SkillEffects::collect(state, game, actor.key, incoming)?;
    let staged = crate::effect_dispatch::apply_hero_results(
        state, game, incoming, reaction.performer, &[roll], false, &mut equipment, true,
    )?;
    if !staged.kills.is_empty() {
        return Err("无法预测: incoming result effect killed the counterattack target".into());
    }
    effects.extend(staged.effects);
    if staged.deferred.is_empty() { return Ok(None); }
    let queued = staged.deferred.into_iter().map(|p| {
        if equipment.includes(&p.name) { HeroCounterEffect::Equipment(p) } else { HeroCounterEffect::Skill(p) }
    }).collect();
    Ok(Some((HeroCounterEffects { skill, equipment }, queued)))
}

pub(crate) fn post_skill_effects<'a>(
    state: &mut BattleState, game: &'a GameData, reaction: &Counterattack,
    effects: &mut Vec<Applied>, healing: &mut Vec<crate::healing::HealResult>,
    dispatched_once: &mut std::collections::BTreeSet<String>,
) -> Result<(HeroCounterEffects<'a>, Vec<HeroCounterEffect>), String> {
    let result = reaction.target.as_ref().ok_or("counterattack result absent")?;
    let actor = state.actors.iter().find(|actor| actor.key == reaction.performer)
        .ok_or("counterattacker no longer present")?;
    let hero = actor.hero.is_some();
    let skill = class_skill(actor).ok_or("counterattack skill missing")?.clone();
    let hit = &result.result;
    let roll = crate::action::EffectRoll::attack(result.target, hit);
    let attached = attached_effects(state, game, actor, &skill, &roll)?;
    let against_hero = state.actors.iter().any(|a| a.key == result.target && a.hero.is_some());
    if against_hero {
        effects.extend(crate::critical::monster_stress_for_actor(state, game, &skill, result, reaction.performer)?);
    }
    let declared = if state.steam_qualification.is_some() {
        crate::effects::plan_vector(state, game, &skill, reaction.performer, std::slice::from_ref(&roll))?
    } else if against_hero {
        crate::effects::plan(game, &skill, reaction.performer, result.target, hit.target_roll,
            hit.hit, hit.critical, hit.critical_multiplier)?
    } else {
        Vec::new()
    };
    let mut equipment = crate::trinket_events::SkillEffects::collect_riposte(state, game, reaction.performer, hit.critical)?;
    let equipped = equipment.plan(reaction.performer, result.target, &roll)?;
    let buffs = crate::effects::skill_buff_entries(state, game, &skill, reaction.performer, &roll, false, true)?;
    let mut queued = Vec::new();
    for (equipment_effect, pending) in declared.into_iter().map(|entry| (false, entry))
        .chain(equipped.into_iter().map(|entry| (true, entry))).chain(buffs.into_iter().map(|entry| (false, entry)))
    {
        let raw = game.effect_source(&pending.name)?;
        if raw.param("apply_once").is_some() && crate::effects::flag(raw, "apply_once")?
            && !dispatched_once.insert(pending.name.clone())
        {
            continue;
        }
        if crate::effects::flag(raw, "queue")? {
            queued.push(if equipment_effect { HeroCounterEffect::Equipment(pending) }
                else { HeroCounterEffect::Skill(pending) });
        } else if equipment_effect {
            equipment.settle_riposte(state, game, &skill, &pending, effects, healing)?;
        } else {
            effects.extend(crate::effect_dispatch::dispatch(state, game, &skill, &pending, "Battle", true)?);
        }
    }
    if hero && state.steam_qualification.is_some() {
        let (now, later) = crate::critical::steam_class_events(state, game, &skill, reaction.performer, result, dispatched_once)?;
        effects.extend(now);
        queued.extend(later.into_iter().map(HeroCounterEffect::Skill));
    } else if hero {
        effects.extend(crate::critical::class_effects_for_result(state, game, reaction.performer, result)?);
    }
    // Complete the skill/equipment/Buff/class vector first.
    // The separate Riposte status rows follow it.
    for pending in attached {
        let raw = game.effect_source(&pending.name)?;
        if crate::effects::flag(raw, "apply_once")? && !dispatched_once.insert(pending.name.clone()) {
            continue;
        }
        if crate::effects::flag(raw, "queue")? {
            queued.push(HeroCounterEffect::Skill(pending));
        } else {
            effects.extend(crate::effect_dispatch::dispatch(state, game, &skill, &pending, "Battle", true)?);
        }
    }
    Ok((HeroCounterEffects { skill, equipment }, queued))
}
