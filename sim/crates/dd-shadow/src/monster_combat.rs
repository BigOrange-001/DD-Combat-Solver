//! Ordinary Monster result construction and body execution. The result-only
//! entry retains native instant Buff changes but makes no next-decision claim.
use crate::{
    action::TargetResult,
    battle_state::{ActorKey, BattleState, Side},
    combat_rolls::RollBatch,
    combat_stats::Resolver,
    monster_ai::Choice,
};
use dd_data::combat::GameData;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Results {
    pub choice: Choice,
    pub targets: Vec<TargetResult>,
    pub complete_decision: bool,
    // Attack+4d is computed before target selection, not from rolled damage
    // or the later post-effect state. It is internal, not a new gold field.
    #[serde(skip)]
    pub does_damage: bool,
}
pub fn build(state: &mut BattleState, game: &GameData) -> Result<Results, String> {
    let choice = crate::monster_ai::select(state, game)?;
    build_selected(state, game, choice)
}
fn prepare_selected(state: &mut BattleState, game: &GameData, choice: &Choice) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    let skill = actor
        .definition
        .skills
        .iter()
        .find(|s| s.id == choice.skill)
        .ok_or("NPC selected skill absent")?;
    if actor.hero.is_none() {
        state.input_context.active_monster_skill = Some((actor.key, skill.id.clone()));
        // The controlled Hero has already selected its skill for aiming.
        crate::skill_buffs::refresh_for_actor(state, game, skill, &actor)?;
    }
    crate::action_context::record_use(state, skill);
    crate::skill_buffs::refresh_execution(state, game, skill)?;
    Ok(())
}
fn build_selected(state: &mut BattleState, game: &GameData, choice: Choice) -> Result<Results, String> {
    prepare_selected(state, game, &choice)?;
    let actor = state.current_actor()?.clone();
    let skill = actor.definition.skills.iter().find(|s| s.id == choice.skill).ok_or("NPC selected skill absent")?;
    let resolver = Resolver::new(game)?;
    let does_damage=resolver.attack_does_damage(state,&actor,skill)?;
    // Hero target-commitment retargeting is not inserted into the AI path.
    // The original observer's seed interval starts directly with5a0ac7.
    let keys = if skill.target.multi {
        state
            .actors
            .iter()
            .filter(|a| {
                a.key.side == Side::Heroes
                    && skill
                        .target
                        .ranks
                        .iter()
                        .any(|r| a.formation_mask & (1 << (*r - 1)) != 0)
            })
            .map(|a| a.key)
            .collect::<Vec<_>>()
    } else {
        std::iter::once(choice.target).chain(choice.additional_targets.iter().copied()).collect()
    };
    if keys.is_empty() {
        return Err("无法预测: empty Monster result target vector".into());
    }
    let keys=crate::guarding::attack_targets(state,&resolver,actor.key,skill,&keys)?;
    let batch = RollBatch::begin(&mut state.rng, format_args!("Monster {}", skill.id))?;
    let mut targets = vec![];
    for key in keys {
        let stats = resolver.attack(state, actor.key, key, skill)?;
        let result = batch.target(
            &mut state.rng,
            &game.rules,
            &stats,
            actor.hero.is_some(),
            format_args!("Monster {} -> {:?}", skill.id, key),
        )?;
        targets.push(TargetResult {
            target: key,
            stats,
            result,
        });
    }
    // Original5a2a35 explicitly tests the Hero interface before clearing
    // source2. Ordinary Monsters retain the final constructed generation.
    if actor.hero.is_some() {
        crate::skill_buffs::clear_selected(state)?;
        crate::action::record_hero_accuracy(state, game, &targets)?;
    }
    Ok(Results {
        choice,
        targets,
        complete_decision: false,
        does_damage,
    })
}

#[derive(Debug, Serialize)]
pub struct Turn {
    #[serde(skip)]
    pub(crate) route_order: (u32, u32),
    #[serde(skip)]
    pub(crate) fallen: Vec<ActorKey>,
    #[serde(skip)]
    pub(crate) death_stop: Option<String>,
    pub results: Results,
    pub ripostes: Vec<crate::riposte::Counterattack>,
    #[serde(skip_serializing_if="Vec::is_empty")]
    pub healing: Vec<crate::healing::HealResult>,
    pub effects: Vec<crate::effects::Applied>,
    pub durations: Vec<crate::turns::DurationChange>,
}
fn float(n: f32) -> crate::native_schema::Value {
    crate::native_schema::Value::Float32 {
        bits: n.to_bits(),
        value: f64::from(n),
    }
}

fn settle_teleport(state: &mut BattleState) -> Result<(), String> {
    use crate::native_schema::Value;
    use dd_rng_exact::trace::Call;
    let destinations = state.input_context.teleport_destinations.as_ref()
        .filter(|rooms| !rooms.is_empty()).ok_or("路线触发了敌方传送，但未能确认目的地")?;
    let heroes = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes).cloned().collect::<Vec<_>>();
    if heroes.len() != state.actors.iter().filter(|actor| actor.hero.is_some()).count() {
        return Err("无法预测: combat teleport with a controlled Hero".into());
    }
    let index = state.rng.draw("Rules", "combat teleport room selection", Call::IntN(destinations.len() as u32))?
        .parse::<u32>()?;
    let destination = destinations.get(index as usize).ok_or("战斗传送抽到了目的地列表以外的索引。")?.clone();
    // Battle::Destroy unloads the enemies and calls Hero::OnBattleDestroy.
    // The teleport does not apply ordinary victory rewards.
    for hero in &heroes {
        for field in ["performing_turn", "rounds_in_ranks", "check_round_ranks"] {
            state.properties.set(&hero.document, &format!("{}/{field}", hero.actor_path), Value::Uint32(0))?;
        }
        state.properties.set(&hero.document, &format!("{}/combat_ready", hero.actor_path), Value::Bool(false))?;
    }
    for path in ["enemies", "initiative/heroes", "initiative/monsters",
                 "consecutive_hero_stun_counts", "consecutive_monster_stun_counts"] {
        let path = format!("/base_root/battle/{path}");
        let mut group = state.properties.subtree("battle-heroes", &path)?;
        group.children_mut()?.clear();
        state.properties.replace_subtree("battle-heroes", &path, group)?;
    }
    crate::controlled_burn::clear(state)?;
    state.input_context.active_monster_skill = None;
    state.context.phase = 0;
    state.context.round = 1;
    state.queue.clear();
    state.actors = std::sync::Arc::new(heroes);
    state.properties.set("battle-heroes", "/base_root/battle/round", Value::Uint32(1))?;
    state.properties.set("battle-heroes", "/base_root/battle/before_turn_save", Value::Bool(false))?;
    state.rng.draw("Battle", "combat teleport raid save", Call::GetSeed)?;
    let seed = state.rng.draw("Battle", "combat teleport Battle/Hero save", Call::GetSeed)?.parse::<i32>()?;
    state.properties.set("battle-heroes", "/base_root/battle/seed", Value::Int32(seed))?;
    state.input_context.combat_teleport_destination = Some(destination);
    Ok(())
}
fn finish_controlled_skill(
    state: &mut BattleState, game: &GameData, actor: &crate::battle_state::Actor, skill: &dd_data::combat::Skill,
    targets: Vec<ActorKey>, healing: &mut Vec<crate::healing::HealResult>,
) -> Result<Vec<crate::turns::DurationChange>, String> {
    crate::action_context::finish_limited_use(state, actor.key, skill)?;
    if skill.tactical.continue_turn && !crate::lifecycle::hero_is_dead(state, actor)? {
        crate::turns::resume_after_skill(state, actor.key, skill)?;
        Ok(Vec::new())
    } else {
        if !crate::lifecycle::hero_is_dead(state, actor)? {
            healing.extend(crate::trinket_events::turn_end(state, game, actor, &targets)?);
        }
        crate::turns::finish_actor(state, game, actor.key)
    }
}

fn execute_controlled_friendly(
    state: &mut BattleState, game: &GameData, choice: Choice, actor: &crate::battle_state::Actor,
    selected: &dd_data::combat::Skill,
) -> Result<Turn, String> {
    let mode_skill = crate::mode_effect::continuing_skill(state, actor, selected)?;
    let skill = mode_skill.as_ref().unwrap_or(selected);
    let targets = if skill.target.multi {
        crate::monster_eligibility::friendly_targets(state, game, actor, skill)?
    } else {
        vec![choice.target]
    };
    prepare_selected(state, game, &choice)?;
    let range = skill.heal.unwrap_or([0, 0]);
    let roll = state.rng.draw("Battle", "controlled friendly heal range",
        dd_rng_exact::trace::Call::IntRange(range[0], range[1]))?.parse::<i32>()?;
    let resolver = Resolver::new(game)?;
    let mut healing = Vec::new();
    let mut heal_relief = Vec::new();
    if range[0] > 0 || range[1] > 0 {
        for &key in &targets {
            let target = state.actors.iter().find(|target| target.key == key)
                .ok_or("controlled healing recipient absent")?.clone();
            let stats = resolver.healing(state, actor, &target, skill)?;
            let mut result = crate::healing::apply_monster_amount(
                state, game, &target, stats, roll as f32, "controlled Hero healing",
            )?;
            if target.hero.is_some() && result.recovery_unavailable {
                crate::death_door::recover(state, game, &target)?;
                result.recovery_unavailable = false;
            }
            crate::hp_reaction011::cleanup_actor(state, game, &target)?;
            if let Some(roll) = result.critical_stress_roll {
                heal_relief.push((key, roll));
                result.pending_critical_stress = false;
            }
            healing.push(result);
        }
    }
    let mut rolls = Vec::new();
    for &target in &targets {
        let roll = state.rng.draw("Battle", "controlled friendly effect chance",
            dd_rng_exact::trace::Call::Uniform)?.parse::<f32>()?;
        rolls.push(crate::action::EffectRoll { target, roll, hit: true, critical: false, critical_multiplier: None });
    }
    let result_phase = crate::effect_dispatch::apply_hero_results(
        state, game, skill, actor.key, &rolls, false,
    )?;
    let groups = crate::effects::plan_vector_results(state, game, skill, actor.key, &rolls)?;
    let mut equipment = crate::trinket_events::SkillEffects::collect(state, game, actor.key, skill)?;
    crate::movement::monster_skill(state, game, skill)?;
    let mut effects = result_phase.effects;
    let mut queued: Vec<_> = result_phase.deferred.into_iter().map(|effect| (false, effect)).collect();
    crate::movement::begin_forced_moves(state);
    for (roll, group) in rolls.iter().zip(groups) {
        let equipped = equipment.plan(actor.key, roll.target, roll)?;
        for (from_equipment, effect) in group.into_iter().map(|effect| (false, effect))
            .chain(equipped.into_iter().map(|effect| (true, effect)))
        {
            if crate::effects::flag(game.effect_source(&effect.name)?, "queue")? {
                queued.push((from_equipment, effect));
            } else if from_equipment {
                effects.extend(equipment.settle(state, game, skill, &effect)?);
            } else {
                effects.push(crate::effects::apply(state, game, skill, &effect)?);
            }
        }
    }
    for (key, roll) in heal_relief {
        effects.push(crate::effects::self_stress_heal_without_skill(state, game, key, "crit_heal_stress_heal", roll)?);
    }
    for (from_equipment, effect) in queued {
        if from_equipment {
            effects.extend(equipment.settle(state, game, skill, &effect)?);
        } else {
            effects.push(crate::effects::apply_in_battle_queue(state, game, skill, &effect)?);
        }
    }
    crate::movement::settle_forced_moves(state, game)?;
    let pending = crate::resolve::prepare_timeline(state, game)?;
    effects.extend(crate::resolve::finish_timeline_with(state, game, Some(skill), pending)?);
    let durations = finish_controlled_skill(state, game, actor, skill, targets, &mut healing)?;
    Ok(Turn { route_order: (0, 0), fallen: vec![], death_stop: None,
        results: Results { choice, targets: vec![], complete_decision: false, does_damage: false },
        ripostes: vec![], healing, effects, durations })
}

fn execute_friendly(state: &mut BattleState, game: &GameData, choice: Choice) -> Result<Turn, String> {
    let performer = state.current_actor()?.clone();
    let skill = performer.definition.skills.iter().find(|s| s.id == choice.skill).ok_or("NPC selected skill absent")?;
    if state.input_context.steam_boss_rules && performer.hero.is_some() {
        let skill = skill.clone();
        return execute_controlled_friendly(state, game, choice, &performer, &skill);
    }
    let range=skill.heal.unwrap_or([0,0]);
    let heals=range[0]>0||range[1]>0;
    let collector_call = crate::reinforcements::collector_call(state, &performer, skill);
    let head_guard = crate::reinforcements::collector_head(state, &performer) && skill.id == "head_guard";
    let snake_guard = crate::guarding::steam_snake_guard(state, &performer, skill);
    let controlled = state.input_context.steam_boss_rules && performer.hero.is_some();
    if controlled && (skill.target.random || skill.target.multi || !skill.tactical.mode_effects.is_empty()
            || skill.move_forward != 0 || skill.move_back != 0 || range[0] < 0 || range[1] < range[0]) {
        return Err("无法预测: alternate controlled Hero support skill".into());
    }
    let plain_guard = !controlled && crate::guarding::steam_plain_guard(state, game, skill)?;
    let steam_friendly = state.steam_qualification.is_some() && skill.target.friendly
        && !skill.target.random && !skill.target.ranks.is_empty();
    let targetless_movement = crate::monster_eligibility::steam_targetless_movement(state, &performer, skill);
    let live_support = (state.input_context.boss_rules() || collector_call || targetless_movement
        || crate::reinforcements::corpse_bonus_summon(state, game, &performer, skill)?)
        && skill.target.ranks.is_empty() && choice.target == performer.key;
    let group_heal = (steam_friendly || state.input_context.boss_rules()) && skill.target.multi && heals
        && skill.effects.is_empty();
    if !controlled && live_support {
        if !skill.target.friendly || skill.target.multi || skill.target.random
            || !choice.additional_targets.is_empty() || range[0] < 0 || range[1] < range[0]
            || skill.per_battle_limit.is_some()
        {
            return Err("无法预测: unsupported Monster self skill target".into());
        }
    } else if !controlled && (skill.id=="octo_guard" || state.input_context.boss_rules() && skill.id=="shield_defend" || head_guard || snake_guard || plain_guard) {
        crate::guarding::supported_skill(skill)?;
    } else if !controlled && heals {
        if !skill.target.friendly || skill.target.multi && !group_heal || skill.target.random
            || !choice.additional_targets.is_empty() || range[0]<0 || range[1]<range[0]
            || skill.move_forward!=0 || skill.move_back!=0 || skill.per_battle_limit.is_some()
            || !state.input_context.boss_rules() && !skill.effects.is_empty() {
            return Err("无法预测: nonordinary Monster friendly healing skill".into());
        }
    } else if !controlled && !state.input_context.boss_rules() && !steam_friendly {
        // Linux ad8880 always rolls the heal wrapper; lambda ae1440 only
        // heals when either native bound is positive. Ordinary NPCs skip
        // Hero/controlled act-out checks. Keep actual healing separate.
        if !skill.target.friendly || skill.target.multi || skill.target.random
            || !choice.additional_targets.is_empty() || skill.tactical.crit_valid
            || skill.heal.is_some_and(|h|h!=[0,0])
            || skill.move_forward!=0 || skill.move_back!=0
            || skill.per_battle_limit.is_some() || skill.effects.is_empty() {
            return Err("无法预测: nonordinary Monster friendly Buff skill".into());
        }
        for effect in &skill.effects {
            let raw=game.effect_source(&effect.name)?;
            if state.input_context.boss_rules() && skill.target.ranks.is_empty()
                && dd_data::combat::text(raw,"target")? == "performer" && raw.param("summon_monsters").is_some()
            {
                continue;
            }
            if dd_data::combat::text(raw,"target")?!="target"
                || dd_data::combat::text(raw,"curio_result_type")?!="positive"
                || raw.param("combat_stat_buff").is_none() {
                return Err("无法预测: Monster friendly effect outside positive inline stats".into());
            }
        }
    }
    prepare_selected(state, game, &choice)?;
    if state.input_context.boss_rules() && !targetless_movement {
        crate::movement::monster_skill(state, game, skill)?;
    }
    // Original octo_guard:5a3189 (heal wrapper), then5a45b5 (effects).
    let raw=state.rng.draw("Battle", "Monster guard friendly heal range (5a3189)", dd_rng_exact::trace::Call::IntRange(range[0],range[1]))?
        .parse::<i32>().map_err(|e|e.to_string())?;
    if targetless_movement {
        crate::movement::monster_skill(state, game, skill)?;
    }
    if crate::monster_life::awaits_death_skill(state, &performer) {
        let group = skill.effects.iter().find(|effect| effect.name == "kill_performer_group_other");
        let own = skill.effects.iter().find(|effect| effect.name == "kill_self_queued");
        if let (Some(group), Some(own)) = (group, own) {
            let roll = state.rng.draw("Battle", "Monster phase skill effect chance", dd_rng_exact::trace::Call::Uniform)?
                .parse::<f32>()?;
            let mut effects = Vec::new();
            if state.input_context.steam_boss_rules {
                crate::monster_spawn::validate_death_phase(&performer, skill)?;
                // Apply-with-result group kill precedes ordinary mark removal
                // and the Raid FIFO's queued self kill.
                let actors = std::sync::Arc::clone(&state.actors);
                let mut dead = Vec::new();
                let mut apply = |target, name: &str| crate::effects::apply(state, game, skill, &crate::effects::Pending {
                    resolved_chance: None, individual_roll: false,
                    name: name.into(), performer: performer.key, target, roll,
                    critical: false, critical_multiplier: None,
                });
                for target in actors.iter().filter(|actor| actor.key.side == performer.key.side && actor.key != performer.key) {
                    let result = apply(target.key, &group.name)?;
                    if result.accepted { dead.push(target.key); }
                    effects.push(result);
                }
                if let Some(mark) = skill.effects.iter().find(|effect| effect.name == "Clear Marked Target") {
                    effects.push(apply(performer.key, &mark.name)?);
                }
                let result = apply(performer.key, &own.name)?;
                let changed = result.accepted;
                effects.push(result);
                crate::lifecycle::clear_monster_effect_kills(state, game, &dead)?;
                if changed && state.context.phase != 0 {
                    crate::monster_spawn::death_phase(state, game, &performer, skill)?;
                }
            } else {
                crate::monster_spawn::death_phase(state, game, &performer, skill)?;
            }
            let durations = crate::turns::finish_actor(state, game, performer.key)?;
            return Ok(Turn { death_stop: None, fallen: vec![], route_order: (0, 0), results: Results { choice, targets: vec![], complete_decision: false, does_damage: false },
                ripostes: vec![], healing: vec![], effects, durations });
        }
        if state.hp(performer.key)? <= 0.0 {
            return Err("无法预测: alternate post-death phase action".into());
        }
    }
    let recipients = if skill.target.multi {
        crate::monster_eligibility::friendly_targets(state, game, &performer, skill)?
    } else {
        vec![choice.target]
    };
    let mut healing=vec![];
    if heals {
        let resolver = Resolver::new(game)?;
        // 5a3189 draws one base healing amount. 5a325b constructs a
        // separate result, including the critical test, for each recipient.
        for recipient in &recipients {
            let target = state.actors.iter().find(|a| a.key == *recipient)
                .ok_or("Monster heal target absent")?.clone();
            let stats = if controlled {
                resolver.healing(state, &performer, &target, skill)?
            } else {
                resolver.monster_skill_healing(state, &performer, &target, skill)?
            };
            healing.push(crate::healing::apply_monster_amount(state, game, &target, stats, raw as f32, "Monster skill healing")?);
        }
    }
    let mut effects = vec![];
    let recipients = if skill.target.multi {
        crate::monster_eligibility::friendly_targets(state, game, &performer, skill)?
    } else {
        vec![choice.target]
    };
    let mut pending = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for recipient in recipients {
        let roll = state.rng.draw("Battle", "Monster friendly effect roll (5a45b5)", dd_rng_exact::trace::Call::Uniform)?
            .parse::<f32>()?;
        let result = crate::action::EffectRoll { target: recipient, roll, hit: true,
            critical: false, critical_multiplier: None };
        if let Some(expanded) = crate::effect_dispatch::ordinary(state, game, skill, performer.key, &result, &mut seen)? {
            pending.extend(expanded);
            continue;
        }
        for effect in crate::effects::plan(game, skill, performer.key, recipient, roll, true, false, None)? {
            let raw = game.effect_source(&effect.name)?;
            if (state.input_context.boss_rules() || steam_friendly) && raw.param("apply_once").is_some()
                && crate::effects::flag(raw, "apply_once")? && !seen.insert(effect.name.clone()) {
                continue;
            }
            if dd_data::combat::text(raw, "target")? == "performer_group_other" {
                for other in state.actors.iter().filter(|a| a.key.side == performer.key.side && a.key != performer.key) {
                    pending.push(crate::effects::Pending { target: other.key, ..effect.clone() });
                }
            } else {
                pending.push(effect);
            }
        }
    }
    if state.input_context.boss_rules() || steam_friendly || head_guard || snake_guard || plain_guard {
        let mut immediate = Vec::new();
        let mut queued = Vec::new();
        for effect in pending {
            if crate::effects::flag(game.effect_source(&effect.name)?, "queue")? {
                queued.push(effect);
            } else {
                immediate.push(effect);
            }
        }
        immediate.extend(queued);
        pending = immediate;
    }
    let before_effects_hp = state.hp(performer.key)?;
    for pending in pending {
        effects.push(crate::effects::apply(state, game, skill, &pending)?);
    }
    crate::movement::settle_forced_moves(state, game)?;
    if state.input_context.boss_rules() && state.hp(performer.key)? <= 0.0
        && !crate::monster_life::awaits_death_skill(state, &performer)
    {
        if performer.definition.mechanics.boss.death.carry_min.is_none()
            || !crate::monster_spawn::carry_health_death(state, game, performer.key, Some(before_effects_hp))?
        {
            return Err("无法预测: friendly skill self-death settlement".into());
        }
    }
    let durations = crate::turns::finish_actor(state, game, performer.key)?;
    Ok(Turn { route_order: (0, 0), fallen: vec![], death_stop: None, results: Results { choice, targets: vec![], complete_decision: false, does_damage:false }, ripostes: vec![], healing, effects, durations })
}
/// Native594dfd/594e4a/594e96 with proved-empty attack-comment tables.
/// Other reactions fail before consuming this component's random calls.
pub fn post_skill_reactions(
    state: &mut BattleState,
    game: &GameData,
    results: &Results,
) -> Result<(), String> {
    let model_comments = state.input_context.boss_rules();
    post_skill_comments(state, game, results, false, &mut Vec::new(), model_comments, &[])
}

enum DeferredEffect {
    Skill(crate::effects::Pending),
    Reactive(crate::trinket_events::ReactiveEffect),
    CounterSkill { context: usize, pending: crate::riposte::HeroCounterEffect },
    HeroEquipment(crate::effects::Pending),
    Comment(crate::trait_turns::AttackComment),
    EffectRefusal { source: ActorKey },
}

fn primary_target_key(state: &BattleState, attacker: ActorKey, target: ActorKey) -> Result<ActorKey, String> {
    if state.input_context.newly_detached_prisoner == Some(target)
        || state.actors.iter().any(|actor| actor.key == target)
    {
        return Ok(target);
    }
    if state.steam_qualification.is_some() && target.side == Side::Heroes {
        // The native attack result retains its Actor pointer after the
        // control effect inserts the same Hero into the opposing party.
        let controlled = ActorKey { side: Side::Monsters, guid: target.guid };
        if let Some(hero) = state.actors.iter().find(|actor| actor.key == controlled && actor.hero.is_some())
            && state.properties.value(&hero.document, &format!("{}/controlling_actor_guid", hero.actor_path))?
                == &crate::native_schema::Value::Uint32(attacker.guid)
        {
            return Ok(controlled);
        }
    }
    Err("primary reaction defender absent".into())
}

fn post_skill_comments(
    state: &mut BattleState, game: &GameData, results: &Results,
    self_comment: bool, queued: &mut Vec<DeferredEffect>, model_comments: bool, fallen: &[ActorKey],
) -> Result<(), String> {
    use dd_rng_exact::trace::Call;
    if state.current_actor()?.key.side != Side::Monsters || results.targets.is_empty() {
        return Err("无法预测: Monster post-skill reaction context".into());
    }
    if !model_comments {
        if !fallen.is_empty() {
            crate::trait_turns::require_empty_attack_reactions_except(state, game, fallen)?;
        } else {
            crate::trait_turns::require_empty_attack_reactions(state, game)?;
        }
    }
    let selected: u32 = state.rng.draw(
        "Battle",
        "Monster post-skill reaction recipient (594dfd)",
        Call::IntN(
            results
                .targets
                .len()
                .try_into()
                .map_err(|_| "result count overflow")?,
        ),
    )?.parse()?;
    let mut ally_comment = false;
    let target = results.targets.get(selected as usize).ok_or("attack comment result index")?;
    if model_comments && target.target.side == Side::Heroes
        && state.input_context.newly_detached_prisoner != Some(target.target)
    {
        use dd_data::mechanics::ReactionKind as Kind;
        let party = state.actors.clone();
        let recipient = primary_target_key(state, results.choice.actor, target.target)?;
        let other = party.iter().find(|actor| actor.key == recipient).ok_or("ally comment recipient absent")?;
        for actor in party.iter().filter(|actor| actor.key.side == Side::Heroes
            && actor.key != target.target && !fallen.contains(&actor.key))
        {
            let kind = if target.result.hit { Kind::CommentAllyHit } else { Kind::CommentAllyMissed };
            // Steam 5b12ea dispatches the party wrapper, which writes the
            // successful Hero reaction back to Raid+434.
            if let Some(targets) = crate::trait_turns::try_attack_comment(state, game, actor, other, kind)? {
                queued.extend(targets.into_iter().map(DeferredEffect::Comment));
                ally_comment = true;
                break;
            }
        }
    }
    if self_comment || ally_comment {
        return Ok(());
    }
    let party = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .count();
    state.rng.draw(
        "Rules",
        "Monster attack bark Hero (594e96/5e7d53)",
        Call::IntN(party.try_into().map_err(|_| "party count overflow")?),
    )?;
    Ok(())
}
/// Full ordinary Monster body; start-turn readiness and the subsequent actor
/// are separate. Unsupported reactions fail with the partial state retained.
fn legacy_door_effects(skill: &dd_data::combat::Skill) -> bool {
    use dd_data::combat::{EffectKind, EffectTarget};

    skill.effects.iter().all(|effect| {
        effect.target == EffectTarget::Target
            && effect.conditions.is_empty()
            && match (&effect.kind, effect.execution.queued) {
                (EffectKind::Stress(amount), true) => *amount > 0,
                (EffectKind::Buffs(rows), true) => rows.iter().all(|buff| {
                    buff.stat_type == "combat_stat_add"
                        && buff.stat_sub_type == "crit_chance"
                        && buff.rule_type == "always"
                }),
                (EffectKind::Buffs(rows), false) => rows.iter().all(|buff| {
                    buff.stat_type == "resistance" && buff.rule_type == "always"
                }),
                _ => false,
            }
    })
}

pub fn execute(state: &mut BattleState, game: &GameData) -> Result<Turn, String> {
    use crate::native_schema::Value;
    let performer = state.current_actor()?.clone();
    let controlled_hero = state.input_context.steam_boss_rules && performer.hero.is_some();
    let choice = if controlled_hero {
        crate::controlled011::select_steam(state, game)?
    } else {
        crate::monster_ai::select_or_pass(state, game)?
    };
    let Some(choice) = choice else {
        let actor = performer.key;
        if controlled_hero {
            crate::controlled011::pass(state, game, &performer)?;
        }
        // Battle::MonsterAI sends a Pass popup and enters phase 34 on skill index -1.
        state.context.phase = 34;
        return Ok(Turn {
            route_order: (0, 0), fallen: vec![], death_stop: None,
            results: Results {
                choice: Choice {
                    actor, skill: "pass".into(), target: actor, additional_targets: vec![],
                    skill_desires_skipped: false, skill_weights: vec![], target_weights: vec![],
                    complete_decision: false,
                },
                targets: vec![], complete_decision: false, does_damage: false,
            },
            ripostes: vec![], healing: vec![], effects: vec![],
            durations: crate::turns::finish_actor(state, game, actor)?,
        });
    };
    if controlled_hero && choice.skill == "move" {
        let to = state.actors.iter().find(|actor| actor.key == choice.target)
            .ok_or("controlled Move recipient absent")?.formation_mask.trailing_zeros() as usize;
        crate::skill_buffs::clear_selected(state)?;
        crate::movement::steam_immediate_reposition(state, game, &performer, to)?;
        return Ok(Turn {
            route_order: (0, 0), fallen: Vec::new(), death_stop: None,
            results: Results { choice, targets: Vec::new(), complete_decision: false, does_damage: false },
            ripostes: Vec::new(), healing: Vec::new(), effects: Vec::new(),
            durations: crate::turns::finish_actor(state, game, performer.key)?,
        });
    }
    let skill = state.current_actor()?.definition.skills.iter().find(|s| s.id == choice.skill).ok_or("NPC selected skill absent")?;
    let friendly = skill.target.friendly;
    let assumptions = skill.tactical.assumptions.clone();
    state.input_context.prediction_assumptions.extend(assumptions);
    if friendly { return execute_friendly(state, game, choice); }
    let results = build_selected(state, game, choice)?;
    let performer = state.current_actor()?.clone();
    let skill = performer
        .definition
        .skills
        .iter()
        .find(|s| s.id == results.choice.skill)
        .ok_or("Monster skill absent")?;
    if state.input_context.boss_rules() && skill.tactical.boss.teleport {
        // Actor_DoTeleportSkill generates the attack data, then registers
        // teleport_start independently of the individual target hit flags.
        if state.input_context.farm_wave.is_some() {
            use dd_rng_exact::trace::Call;
            state.input_context.teleport_destinations.as_ref().filter(|rooms| !rooms.is_empty())
                .ok_or("农庄传送缺少原版目的地。")?;
            // The wave raid handler marks the forced transition before
            // selecting its room (76fdff, 76ff49/76ff7b). On arrival
            // 75b024 hands off to the same wave-room settlement as round-end.
            state.rng.draw("Rules", "Farm teleport room selection (76ff49)", Call::Uniform)?;
            state.rng.draw("Rules", "Farm teleport room seed log (76ff7b)", Call::GetSeed)?;
            crate::farm_wave::finish_room(state, game)?;
        } else {
            settle_teleport(state)?;
        }
        return Ok(Turn { route_order: (0, 0), fallen: vec![], death_stop: None, results, ripostes: vec![], healing: vec![], effects: vec![], durations: vec![] });
    }
    let result_phase = if controlled_hero {
        let rolls: Vec<_> = results.targets.iter()
            .map(|result| crate::action::EffectRoll::attack(result.target, &result.result)).collect();
        crate::effect_dispatch::apply_hero_results(
            state, game, skill, performer.key, &rolls, results.does_damage,
        )?
    } else {
        crate::effect_dispatch::HeroResults::default()
    };
    crate::movement::monster_skill(state, game, skill)?;
    if !controlled_hero {
        let path = "/base_root/battle/consecutive_monster_crits";
        let count = match state.properties.value("battle-heroes", path)? {
            Value::Uint32(n) => *n,
            _ => return Err("invalid Monster critical history".into()),
        };
        state.properties.set(
            "battle-heroes",
            path,
            Value::Uint32(if results.targets.iter().any(|r| r.result.critical) {
                count
                    .checked_add(1)
                    .ok_or("Monster critical history overflow")?
            } else {
                count.saturating_sub(1)
            }),
        )?;
    }
    let resolver = Resolver::new(game)?;
    let mut door_entries = Vec::new();
    let steam_deaths = state.steam_qualification.is_some() && state.route_loot.is_some();
    let mut fallen = result_phase.kills;
    let result_fallen = fallen.clone();
    let mut hp_reactions=vec![];
    let mut damage_heal = std::collections::BTreeMap::<ActorKey, f32>::new();
    let mut effects = result_phase.effects;
    for r in &results.targets {
        if state.input_context.steam_boss_rules && skill.id == "kill_pill" {
            let [effect] = skill.effects.as_slice() else {
                return Err("无法预测: alternate Heart sacrifice effect list".into());
            };
            if effect.name != "kill_target" {
                return Err("无法预测: alternate Heart sacrifice effect".into());
            }
            // The result dispatch shares the cached target roll. The effect
            // dispatcher still tests the recipient's Resolve block gate.
            let applied = crate::effects::apply(state, game, skill, &crate::effects::Pending {
                resolved_chance: None, individual_roll: false,
                name: effect.name.clone(), performer: performer.key, target: r.target, roll: r.result.target_roll,
                critical: false, critical_multiplier: None,
            })?;
            if applied.accepted {
                fallen.push(r.target);
            }
            effects.push(applied);
            continue;
        }
        if !r.result.hit || !results.does_damage || result_fallen.contains(&r.target) {
            continue;
        }
        let target = state
            .actors
            .iter()
            .find(|a| a.key == r.target)
            .ok_or("Monster target absent")?
            .clone();
        let before = state.hp(target.key)?;
        let amount = (r.result.damage
            * resolver.damage_received(state, &performer, &target, skill)?)
        .round();
        if crate::health_damage_block::consume(state, &target, amount, 4)? {
            continue;
        }
        if controlled_hero {
            if let Some(entry) = crate::death_door::apply_native_hit(state, game, &performer, &target, skill, amount, 4)? {
                door_entries.push((skill.clone(), entry));
            }
            if crate::lifecycle::hero_is_dead(state, &target)? {
                fallen.push(target.key);
            } else if amount > 0.0 {
                effects.extend(crate::hp_reaction011::after_damage(state, game, &target, before, true)?);
            }
            crate::damage_reflect::accumulate(state, &resolver, &performer, &target, skill, r.result.damage, before)?;
            continue;
        }
        let enters = before > 0.0 && before - amount <= 0.0;
        if enters {
            // ApplyHit invokes the health-damage handler for each hit.
            // The handler commits entry immediately and schedules pressure
            // separately from PostSkillSideEffects, even for critical or
            // multi-target attacks. Keep the legacy replay boundary intact.
            if !steam_deaths && ((!state.input_context.boss_rules()
                && (results.targets.len() != 1 || r.result.critical
                    || !legacy_door_effects(skill)))
                || target.definition.mechanics.riposte.is_some())
            {
                return Err("无法预测: interleaved Death-door entry Timeline".into());
            }
            if !skill.effects.is_empty() {
                resolver.require_entry_effect_hp_stability(state, &performer, &target)?;
            }
            let pending = crate::death_door::plan_entry(state, game, &target)?;
            door_entries.push((skill.clone(), crate::death_door::commit_entry(state, game, &pending)?));
        } else if amount > 0.0 && before - amount <= 0.0 {
            if before == 0.0 && (steam_deaths || results.targets.len() == 1 || state.input_context.boss_rules())
            {
                let survived = crate::death_door::survive_hit(state, game, &performer, &target, skill)?;
                if !survived {
                    if !steam_deaths && !fallen.is_empty() {
                        return Err("无法预测: multiple lethal Hero damage callbacks".into());
                    }
                    fallen.push(target.key);
                }
            } else {
                return Err("无法预测: Monster damage reaches Hero death door".into());
            }
        }
        if amount > 0.0 {
            if !enters && !fallen.contains(&target.key) {
                hp_reactions.push((target.clone(),before));
                state.properties.set(
                    &target.document,
                    &format!("{}/current_hp", target.actor_path),
                    float((before - amount).max(0.0)),
                )?;
            }
            let (source, kind) = if controlled_hero {
                (performer.key.guid, 6)
            } else {
                (dd_data::dson013::hash(&performer.class), 5)
            };
            for (field, n) in [
                ("damage_source_data", source),
                ("damage_source_type", kind),
                ("damage_type", 4),
            ] {
                state.properties.set(
                    &target.document,
                    &format!("{}/{field}", target.actor_path),
                    Value::Uint32(n),
                )?;
            }
            crate::damage_reflect::accumulate(state, &resolver, &performer, &target, skill, r.result.damage, before)?;
            if !skill.tactical.boss.damage_heal.is_empty() {
                // Steam 5ba636..5ba715 credits each living base-class match
                // with the actual HP lost on this hit, before effects resolve.
                let lost = before - state.hp(target.key)?;
                if lost > 0.0 {
                    for family in &skill.tactical.boss.damage_heal {
                        for recipient in state.actors.iter().filter(|actor| {
                            actor.key.side == Side::Monsters
                                && crate::monster_ai::matches_base_class(state, actor, family)
                        }) {
                            if state.hp(recipient.key)? > 0.0 {
                                *damage_heal.entry(recipient.key).or_default() += lost;
                            }
                        }
                    }
                }
            }
        }
    }
    let ordinary_hag_group = state.input_context.steam_boss_rules
        && performer.definition.mechanics.family == "hag" && skill.id == "hag_tenderize";
    let single_hp_reaction = results.targets.len() == 1 || ordinary_hag_group;
    if state.steam_qualification.is_some() {
        // Steam's attack callback applies damage and its HP reactions before
        // the next callback can test the defender's Riposte eligibility.
        for (target, before) in hp_reactions.drain(..) {
            effects.extend(crate::hp_reaction011::after_damage(state, game, &target, before, single_hp_reaction)?);
        }
    }
    let steam_riposte = state.steam_qualification.is_some();
    let mut ripostes = if steam_riposte { Vec::new() }
        else { crate::riposte::build_counterattacks(state, game, &results)? };
    if controlled_hero {
        effects.extend(crate::critical::party_relief_for_actor(state, game, skill, &results.targets, performer.key)?);
    }
    let counter_relief = |state: &mut BattleState, counter: &crate::riposte::Counterattack,
                          effects: &mut Vec<crate::effects::Applied>| -> Result<(), String> {
        if let Some(r) = &counter.target {
            let actor = state
                .actors
                .iter()
                .find(|a| a.key == counter.performer)
                .ok_or("Riposte relief actor absent")?;
            let skill = crate::riposte::class_skill(actor)
                .ok_or("Riposte relief skill absent")?
                .clone();
            effects.extend(crate::critical::party_relief_for_actor(
                state,
                game,
                &skill,
                std::slice::from_ref(r),
                counter.performer,
            )?);
        }
        Ok(())
    };
    for counter in &ripostes {
        counter_relief(state, counter, &mut effects)?;
    }
    let mut dead = vec![];
    let mut counter_killing_relief = std::collections::BTreeSet::new();
    crate::dots::begin_wildfire_queue(state);
    let iterations = if steam_riposte { results.targets.len() } else { ripostes.len() };
    for index in 0..iterations {
        let counter = if steam_riposte {
            // Steam checks the original attacker's IsDead before visiting
            // each defender. Resolve each counter's damage before testing the
            // next defender, including a defender with zero Riposte chance.
            if crate::riposte::actor_is_dead(state, &performer)? {
                break;
            }
            let Some(counter) = crate::riposte::build_for_attack(state, game, &performer, skill,
                results.does_damage, std::slice::from_ref(&results.targets[index]))?.pop()
            else { continue };
            counter_relief(state, &counter, &mut effects)?;
            ripostes.push(counter);
            ripostes.last().unwrap()
        } else {
            &ripostes[index]
        };
        let Some(r) = &counter.target else {
            continue;
        };
        // Original597b60 and59f113 update these histories after construction.
        let path = "/base_root/battle/current_hero_consecutive_miss_acc_buff";
        let before = state.properties.float("battle-heroes", path)?;
        state.properties.set(
            "battle-heroes",
            path,
            float(if r.result.hit {
                0.0
            } else {
                before + game.rules.consecutive_miss_reduction_acc_buff as f32
            }),
        )?;
        let path = "/base_root/battle/consecutive_monster_dodges";
        let count = match state.properties.value("battle-heroes", path)? {
            Value::Uint32(n) => *n,
            _ => return Err("invalid Monster dodge history".into()),
        };
        state.properties.set(
            "battle-heroes",
            path,
            Value::Uint32(if r.result.hit {
                count.saturating_sub(1)
            } else {
                count
                    .checked_add(1)
                    .ok_or("Monster dodge counter overflow")?
            }),
        )?;
        if r.result.hit {
            let actor = state
                .actors
                .iter()
                .find(|a| a.key == counter.performer)
                .ok_or("Riposte actor absent")?
                .clone();
            let target = state
                .actors
                .iter()
                .find(|a| a.key == r.target)
                .ok_or("Riposte target absent")?
                .clone();
            let rp = crate::riposte::class_skill(&actor)
                .ok_or("Riposte skill absent")?;
            if target.hero.is_some() && controlled_hero {
                if let Some(entry) = crate::riposte::apply_to_hero(state, game, counter, &mut effects)? {
                    door_entries.push((rp.clone(), entry));
                }
                continue;
            }
            let received = (r.result.damage
                * Resolver::new(game)?.damage_received(state, &actor, &target, rp)?)
            .round();
            if crate::health_damage_block::consume(state, &target, received, 17)? {
                crate::buff_transfer::on_hit(state, game, &resolver, &actor, &target, rp)?;
                continue;
            }
            if state.steam_qualification.is_some() && target.definition.mechanics.boss.restrictions.no_direct_damage {
                // The same class damage-kind table marks both direct attacks and Riposte.
                crate::buff_transfer::on_hit(state, game, &resolver, &actor, &target, rp)?;
                continue;
            }
            let before = state.hp(target.key)?;
            let after = before - received;
            // This counterattack targets a Monster: the native damage
            // override records its source even when rounding produces zero.
            if received >= 0.0 {
                crate::monster_life::damage(state,target.key,17,r.result.critical)?;
                state.properties.set(
                    &target.document,
                    &format!("{}/current_hp", target.actor_path),
                    float(after),
                )?;
                for (field, n) in [
                    ("damage_source_data", actor.key.guid),
                    ("damage_source_type", 6),
                    ("damage_type", 17),
                ] {
                    state.properties.set(
                        &target.document,
                        &format!("{}/{field}", target.actor_path),
                        Value::Uint32(n),
                    )?;
                }
            }
            crate::damage_reflect::accumulate(state, &resolver, &actor, &target, rp, r.result.damage, before)?;
            if after <= 0.0 && !crate::monster_life::awaits_death_skill(state, &target) {
                // The counterattack damage kind is 17. Only the primary
                // damage callback populates the temporary Burn amount.
                if before > 0.0 {
                    effects.extend(crate::monster_life::begin_damage_death(state, game, Some(actor.key), &target)?);
                    crate::dots::request_monster_death_wildfire(state, game, &resolver, &target, 0)?;
                }
                if state.steam_qualification.is_some() {
                    counter_killing_relief.insert((actor.key, target.key));
                } else {
                    crate::lifecycle::killing_blow(state, game, rp, actor.key, target.key)?;
                }
                dead.push(target.key);
            }
            crate::buff_transfer::on_hit(state, game, &resolver, &actor, &target, rp)?;
        }
    }
    for (target, before) in hp_reactions {
        effects.extend(crate::hp_reaction011::after_damage(state, game, &target, before,
            single_hp_reaction && ripostes.is_empty())?);
    }
    let mut pending_timeline: Vec<_> = result_phase.deferred.into_iter().map(DeferredEffect::Skill).collect();
    let mut self_comment = false;
    crate::movement::begin_forced_moves(state);
    // Quirks can participate with a virtue or in the absence of a Resolve
    // state. The selector itself checks for positive entries before drawing.
    let model_comments = state.input_context.boss_rules()
        || state.steam_qualification.is_some() && state.route_loot.is_some();
    let mut dispatched_once = std::collections::BTreeSet::new();
    let mut hero_equipment = if controlled_hero {
        Some(crate::trinket_events::SkillEffects::collect(state, game, performer.key, skill)?)
    } else {
        None
    };
    let mut class_critical_dispatched = false;
    // PostSkillSideEffects processes each target in attack-vector order:
    // stress at 59490a, then the living performer's effects at 59495d.
    for r in &results.targets {
        if !fallen.contains(&r.target) {
            effects.extend(crate::critical::monster_stress(state, game, skill, r)?);
        }
        if if controlled_hero {
            !crate::lifecycle::hero_is_dead(state, &performer)?
        } else {
            state.hp(performer.key)? > 0.0
        } {
            let equipment_roll = crate::action::EffectRoll::attack(r.target, &r.result);
            let expanded = if fallen.is_empty() || controlled_hero {
                crate::effect_dispatch::ordinary(state, game, skill, performer.key, &equipment_roll, &mut dispatched_once)?
            } else { None };
            let ordinary = expanded.is_some();
            let declared = match expanded {
                Some(rows) => rows,
                None => crate::effects::plan(game, skill, performer.key, r.target, r.result.target_roll,
                    r.result.hit, r.result.critical, r.result.critical_multiplier)?,
            };
            let added = crate::effects::plan_attack_buff_effects(state, game, skill, performer.key, r.target, &r.result)?;
            let equipped = match &mut hero_equipment {
                Some(equipment) => equipment.plan(performer.key, r.target, &equipment_roll)?,
                None => Vec::new(),
            };
            for (is_equipped, expanded, pending) in declared.into_iter().map(|effect| (false, ordinary, effect))
                .chain(equipped.into_iter().map(|effect| (true, false, effect)))
                .chain(added.into_iter().map(|effect| (false, false, effect)))
            {
                let raw = game.effect_source(&pending.name)?;
                if state.steam_qualification.is_some() && fallen.contains(&pending.target)
                    && !crate::effects::flag(raw, "can_apply_on_death")?
                {
                    continue;
                }
                // The native dispatch shares a single seen Effect list across
                // all TargetData entries for this skill, including queued effects.
                if !expanded && (state.input_context.boss_rules() || state.steam_qualification.is_some()
                    || crate::reinforcements::ectoplasm_summon(state, &performer, skill))
                    && raw.param("apply_once").is_some()
                    && crate::effects::flag(raw, "apply_once")? && !dispatched_once.insert(pending.name.clone())
                {
                    continue;
                }
                // Native 5c00bf dispatches on Effect::queue. The Raid FIFO
                // retains the position of light effects relative to pressure;
                // the light handler writes the gameplay value at 61577e.
                let queued = raw
                    .param("queue")
                    .map(|_| dd_data::combat::text(raw, "queue"))
                    .transpose()?;
                if !matches!(queued, None | Some("true" | "false")) {
                    return Err("无法预测: invalid original effect queue flag".into());
                }
                let ranked_summon = state.input_context.boss_rules()
                    && raw.param("summon_count").is_some()
                    && dd_data::combat::text(raw, "summon_count")? != "1"
                    && raw.param("summon_ranks").is_some();
                if queued == Some("true") || ranked_summon {
                    if state.steam_qualification.is_none() && ["push", "pull", "shuffletarget"]
                        .iter()
                        .any(|k| raw.param(k).is_some())
                    {
                        return Err(
                            "无法预测: force-move construction interleaved with stress Timeline"
                                .into(),
                        );
                    }
                    if ranked_summon {
                        crate::reinforcements::prepare_ranked_summon(state, game, &pending)?;
                    }
                    pending_timeline.push(if is_equipped {
                        DeferredEffect::HeroEquipment(pending)
                    } else {
                        DeferredEffect::Skill(pending)
                    });
                } else {
                    if is_equipped {
                        effects.extend(hero_equipment.as_mut().ok_or("controlled attack equipment context absent")?
                            .settle(state, game, skill, &pending)?);
                    } else {
                        effects.push(crate::effects::apply(state, game, skill, &pending)?);
                    }
                    pending_timeline.extend(std::mem::take(&mut state.input_context.queued_effect_refusals)
                        .into_iter().map(|source| DeferredEffect::EffectRefusal { source }));
                }
            }
        }
        if controlled_hero && r.result.hit && r.result.critical && state.steam_qualification.is_some() {
            let (now, later) = crate::critical::steam_class_events(state, game, skill, performer.key, r, &mut dispatched_once)?;
            effects.extend(now);
            pending_timeline.extend(later.into_iter().map(DeferredEffect::Skill));
        } else if controlled_hero && r.result.hit && r.result.critical && !class_critical_dispatched {
            let class_effects = crate::critical::class_effects_for_result(
                state, game, performer.key, r,
            )?;
            class_critical_dispatched = !class_effects.is_empty();
            effects.extend(class_effects);
        }
        let receiver = if state.steam_qualification.is_some() {
            primary_target_key(state, performer.key, r.target)?
        } else {
            r.target
        };
        let reactions = crate::trinket_events::ReactiveEquipment::after_primary_target(
            state, game, &resolver, skill, performer.key, receiver, r.result.hit, r.stats.dodge,
        )?;
        pending_timeline.extend(reactions.into_iter().map(DeferredEffect::Reactive));
        if model_comments && !fallen.contains(&r.target)
            && state.input_context.newly_detached_prisoner != Some(r.target)
        {
            use dd_data::mechanics::ReactionKind as Kind;
            let target = state.actors.iter().find(|actor| actor.key == receiver)
                .ok_or("attack comment target absent")?.clone();
            let kind = if r.result.hit { Kind::CommentSelfHit } else { Kind::CommentSelfMissed };
            if let Some(targets) = crate::trait_turns::try_attack_comment(state, game, &target, &target, kind)? {
                pending_timeline.extend(targets.into_iter().map(DeferredEffect::Comment));
                self_comment = true;
            }
        }
    }
    // Steam 5b0ded and 5b0ff7 dispatch primary and counter effects
    // to the same immediate/queued machinery before the later FIFO drain.
    if state.steam_qualification.is_none() && !pending_timeline.is_empty()
        && ripostes
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|t| t.result.critical))
    {
        return Err("无法预测: interleaved incoming and critical Riposte effect Timelines".into());
    }
    // Native594b10 processes Riposte post-skill effects after the incoming
    // skill's effects, before the attack bark and deferred death handling.
    let mut healing = Vec::new();
    let mut counter_skills = Vec::new();
    let mut counter_effects_seen = std::collections::BTreeSet::new();
    for counter in &ripostes {
        if let Some(r) = &counter.target {
            // Settle critical stress from the incoming attack before
            // the counterattack awards killing-blow relief.
            if counter_killing_relief.remove(&(counter.performer, r.target)) {
                let actor = state.actors.iter().find(|actor| actor.key == counter.performer)
                    .ok_or("Riposte relief actor absent")?;
                let skill = crate::riposte::class_skill(actor)
                    .ok_or("Riposte relief skill absent")?.clone();
                crate::lifecycle::killing_blow(state, game, &skill, counter.performer, r.target)?;
            }
            if controlled_hero {
                let (entry, pending) = crate::riposte::effects_against_hero(
                    state, game, counter, &mut effects, &mut healing, &mut counter_effects_seen,
                )?;
                if !pending.is_empty() {
                    let context = counter_skills.len();
                    counter_skills.push(entry);
                    pending_timeline.extend(pending.into_iter().map(|pending| DeferredEffect::CounterSkill { context, pending }));
                }
                crate::riposte::consume_buffs(state, game, counter)?;
                continue;
            }
            let actor = state.actors.iter().find(|actor| actor.key == counter.performer)
                .ok_or("Riposte Buff owner absent")?;
            let skill = crate::riposte::class_skill(actor).ok_or("Riposte Buff effect skill absent")?.clone();
            let roll = crate::action::EffectRoll::attack(r.target, &r.result);
            let mut immediate = crate::riposte::attached_effects(state, game, actor, &skill, &roll)?;
            if state.steam_qualification.is_some() {
                immediate.extend(crate::effects::plan_vector(
                    state, game, &skill, counter.performer, std::slice::from_ref(&roll),
                )?);
            }
            let mut queued_counter = Vec::new();
            for pending in immediate {
                let raw = game.effect_source(&pending.name)?;
                if crate::effects::flag(raw, "queue")? {
                    queued_counter.push(crate::riposte::HeroCounterEffect::Skill(pending));
                } else {
                    effects.push(crate::effects::apply(state, game, &skill, &pending)?);
                }
            }
            // Steam 5c0ceb uses the same 479470 collector and 5c0dad
            // dispatches against the counter's cached TargetData.
            let mut equipment = crate::trinket_events::SkillEffects::collect_riposte(
                state, game, counter.performer, r.result.critical,
            )?;
            let planned = equipment.plan(counter.performer, r.target, &roll)?;
            queued_counter.extend(planned.into_iter().map(crate::riposte::HeroCounterEffect::Equipment));
            let added = crate::effects::plan_attack_buff_effects(
                state, game, &skill, counter.performer, r.target, &r.result,
            )?;
            for pending in added {
                effects.push(crate::effects::apply(state, game, &skill, &pending)?);
            }
            if r.result.hit && r.result.critical {
                if state.steam_qualification.is_some() {
                    let (immediate, queued) = crate::critical::steam_class_events(
                        state, game, &skill, counter.performer, r, &mut counter_effects_seen,
                    )?;
                    effects.extend(immediate);
                    queued_counter.extend(queued.into_iter().map(crate::riposte::HeroCounterEffect::Skill));
                } else {
                    effects.extend(crate::critical::class_effects_for_result(state, game, counter.performer, r)?);
                }
            }
            if !queued_counter.is_empty() {
                let context = counter_skills.len();
                counter_skills.push(crate::riposte::HeroCounterEffects::new(skill, equipment));
                pending_timeline.extend(queued_counter.into_iter().map(|pending| DeferredEffect::CounterSkill { context, pending }));
            }
            crate::riposte::consume_buffs(state, game, counter)?;
        }
    }
    crate::dots::drain_wildfire_queue(state, game)?;
    let excluded = if steam_deaths { fallen.as_slice() } else { &[] };
    if controlled_hero {
        if results.targets.iter().any(|result| result.result.critical) {
            crate::critical::hero_critical_feedback(state)?;
        }
    } else {
        // The native incoming-Monster reaction/bark tail is gated by the
        // performer's interface. Charming a Hero changes its side only.
        post_skill_comments(state, game, &results, self_comment, &mut pending_timeline, model_comments, excluded)?;
    }
    let torch_before_queue = f32::from_bits(state.context.torch_bits);
    //5947d7 builds effects, reaction selection and bark before ordinary
    // Timeline effects land. Resolves created by stress must follow them.
    let mut reactive_equipment = crate::trinket_events::ReactiveEquipment::default();
    let mut deferred_comments = Vec::new();
    if state.steam_qualification.is_some() {
        state.input_context.effect_heal_relief = Some(Vec::new());
    }
    for deferred in pending_timeline {
        let pending = match deferred {
            DeferredEffect::Skill(pending) => pending,
            DeferredEffect::Reactive(reaction) => {
                healing.extend(reactive_equipment.settle(state, game, skill, reaction, &mut effects)?);
                continue;
            }
            DeferredEffect::HeroEquipment(pending) => {
                effects.extend(hero_equipment.as_mut().ok_or("controlled attack equipment context absent")?
                    .settle(state, game, skill, &pending)?);
                continue;
            }
            DeferredEffect::CounterSkill { context, pending } => {
                counter_skills[context].settle(state, game, &pending, &mut effects, &mut healing)?;
                continue;
            }
            DeferredEffect::EffectRefusal { source } => {
                effects.extend(crate::effects::settle_effect_refusal(state, game, source)?);
                continue;
            }
            DeferredEffect::Comment(comment) => {
                // A living Death-door entrant's pressure precedes the
                // BarkStress callbacks. If the preceding skill effect killed
                // the entrant, the original runs the comment first.
                let mut living_door_entry = false;
                if steam_deaths {
                    for (_, entered) in &door_entries {
                        living_door_entry |= !entered.source_is_dead(state)?;
                    }
                }
                if living_door_entry {
                    deferred_comments.push(comment);
                } else {
                    effects.push(crate::trait_turns::settle_attack_comment(state, game, skill, comment, true)?);
                }
                continue;
            }
        };
        effects.push(crate::effects::apply_in_battle_queue(state, game, skill, &pending)?);
    }
    for (target, roll) in state.input_context.effect_heal_relief.take().unwrap_or_default() {
        effects.push(crate::effects::self_stress_heal_without_skill(
            state, game, target, "crit_heal_stress_heal", f32::from_bits(roll),
        )?);
    }
    effects.extend(crate::trinket_events::settle_equipment_heal_relief(state, game, &healing)?);
    crate::movement::settle_forced_moves(state, game)?;
    for (source_skill, entered) in door_entries {
        effects.extend(crate::death_door::apply_pressure(
            state, game, &source_skill, &entered,
        )?);
    }
    for comment in deferred_comments {
        effects.push(crate::trait_turns::settle_attack_comment(state, game, skill, comment, true)?);
    }
    let virtue_effects = crate::resolve::prepare_timeline(state, game)?;
    // The presentation update at 782e2b compares its previous light against
    // the final Raid value after the synchronous effect queue has drained.
    let torch_after_queue = f32::from_bits(state.context.torch_bits);
    crate::support_effect::torch_draw_crossings(state, torch_before_queue, torch_after_queue)?;
    effects.extend(crate::resolve::finish_timeline(
        state,
        game,
        skill,
        virtue_effects,
    )?);
    crate::action_context::record_actor_dot_attack_result(
        state, performer.key, results.targets.iter().map(|result| result.target),
    )?;
    if !damage_heal.is_empty() {
        // Steam phase 35 (76a237..76a2de) rounds and drains healing
        // before phase 36 handles the accumulated reflected damage.
        for recipient in state.actors.clone().iter() {
            if let Some(amount) = damage_heal.remove(&recipient.key) {
                let amount = amount.round();
                if amount > 0.0 && state.hp(recipient.key)? > 0.0 {
                    let stats = resolver.damage_healing(state, recipient)?;
                    healing.push(crate::healing::apply_monster_amount(
                        state, game, recipient, stats, amount, "attack damage healing",
                    )?);
                }
            }
        }
    }
    for key in crate::damage_reflect::settle(state, game)? {
        if !dead.contains(&key) { dead.push(key); }
    }
    crate::monster_life::append_effect_deaths(state, &mut dead)?;
    let hero_death_pending = !fallen.is_empty() || steam_deaths && crate::lifecycle::has_fallen_heroes(state)?;
    let captor_callbacks_done = steam_deaths && hero_death_pending && dead.is_empty()
        && state.actors.iter().any(|actor| actor.definition.mechanics.family == "pyre_full");
    if captor_callbacks_done {
        // Pyre damage and the subsequent prisoner bark or release run
        // before the party stress roll for a Hero killed by the attack.
        crate::captor011::upkeep(state, game)?;
        crate::captor011::settle_companions(state, game)?;
    }
    if hero_death_pending {
        let mut settled = state.clone();
        let cleanup = if steam_deaths {
            crate::lifecycle::settle_steam_hero_deaths(&mut settled, game, Some(skill))
        } else {
            crate::lifecycle::finish_hero_death(&mut settled, game, Some(skill), fallen[0])
                .map(|()| fallen.clone())
        };
        match cleanup {
            Ok(deaths) => {
                *state = settled;
                fallen = deaths;
            }
            Err(reason) if state.steam_qualification.is_some() && state.route_loot.is_some() => {
                return Ok(Turn { route_order: (0, 0), fallen, death_stop: Some(reason),
                    results, ripostes, healing, effects, durations: vec![] });
            }
            Err(reason) => return Err(reason),
        }
    }
    if state.context.phase == 0 {
        return Ok(Turn { route_order: (0, 0), fallen, death_stop: None,
            results, ripostes, healing, effects, durations: vec![] });
    }
    let self_killed = if !controlled_hero && state.input_context.boss_rules() && state.hp(performer.key)? <= 0.0
        && !crate::monster_life::awaits_death_skill(state, &performer)
        && !dead.contains(&performer.key)
    {
        dead.push(performer.key);
        Some(performer.key)
    } else { None };
    if self_killed.is_some()
        && state.input_context.farm_wave.as_ref().is_none_or(|wave| wave.complete)
        && crate::victory::all_enemies_dead(state)?
    {
        if performer.definition.mechanics.family == "crow" && skill.id == "escape" {
            crate::victory::finish_crow_escape(state, game, performer.key)?;
            return Ok(Turn { route_order: (0, 0), fallen, death_stop: None,
                results, ripostes, healing, effects, durations: vec![] });
        }
        return Err("无法预测: Monster self-death ends battle".into());
    }
    if crate::victory::try_finish(state, game, &dead)? {
        return Ok(Turn { route_order: (0, 0), fallen, death_stop: None,
            results,
            ripostes,
            healing,
            effects,
            durations: vec![],
        });
    }
    let critical_dead = ripostes
        .iter()
        .filter_map(|counter| counter.target.as_ref())
        .filter(|r| r.result.critical && dead.contains(&r.target))
        .map(|r| r.target)
        .collect::<Vec<_>>();
    crate::lifecycle::clear_after_damage(state, game, &dead, &critical_dead, self_killed)?;
    let durations = if controlled_hero && state.actors.iter().any(|actor| actor.key == performer.key) {
        finish_controlled_skill(state, game, &performer, skill, results.targets.iter().map(|result| result.target).collect(), &mut healing)?
    } else {
        crate::turns::finish_actor(state, game, performer.key)?
    };
    Ok(Turn { route_order: (0, 0), fallen, death_stop: None,
        results,
        ripostes,
        healing,
        effects,
        durations,
    })
}
