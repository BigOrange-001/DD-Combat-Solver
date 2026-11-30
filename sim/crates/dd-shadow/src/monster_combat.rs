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
    state.input_context.active_monster_skill = Some((actor.key, skill.id.clone()));
    // The ordinary NPC also passes the shared selected-skill handler
    //7484e7/74853d, before ActorDoSkill59d603/59d6a2's two contexts.
    crate::skill_buffs::refresh_for_actor(state, game, skill, &actor)?;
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
            false,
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
    let destinations = state.input_context.teleport_destinations
        .filter(|count| *count > 0).ok_or("路线触发了敌方传送，但未能确认目的地")?;
    let heroes = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes).cloned().collect::<Vec<_>>();
    if heroes.len() != state.actors.iter().filter(|actor| actor.hero.is_some()).count() {
        return Err("无法预测: combat teleport with a controlled Hero".into());
    }
    state.rng.draw("Rules", "combat teleport visited room selection", Call::IntN(destinations))?;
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
    state.context.phase = 0;
    state.context.round = 1;
    state.queue.clear();
    state.actors = std::sync::Arc::new(heroes);
    state.properties.set("battle-heroes", "/base_root/battle/round", Value::Uint32(1))?;
    state.properties.set("battle-heroes", "/base_root/battle/before_turn_save", Value::Bool(false))?;
    state.rng.draw("Battle", "combat teleport raid save", Call::GetSeed)?;
    let seed = state.rng.draw("Battle", "combat teleport Battle/Hero save", Call::GetSeed)?.parse::<i32>()?;
    state.properties.set("battle-heroes", "/base_root/battle/seed", Value::Int32(seed))?;
    state.input_context.combat_teleported = true;
    Ok(())
}
fn execute_friendly(state: &mut BattleState, game: &GameData, choice: Choice) -> Result<Turn, String> {
    let performer = state.current_actor()?.clone();
    let skill = performer.definition.skills.iter().find(|s| s.id == choice.skill).ok_or("NPC selected skill absent")?;
    let range=skill.heal.unwrap_or([0,0]);
    let heals=range[0]>0||range[1]>0;
    let collector_call = crate::reinforcements::collector_call(state, &performer, skill);
    let head_guard = crate::reinforcements::collector_head(state, &performer) && skill.id == "head_guard";
    let snake_guard = crate::guarding::steam_snake_guard(state, &performer, skill);
    let plain_guard = crate::guarding::steam_plain_guard(state, game, skill)?;
    let steam_friendly = state.steam_qualification.is_some() && skill.target.friendly
        && !skill.target.random && !skill.target.ranks.is_empty();
    let live_support = (state.input_context.boss_rules() || collector_call
        || crate::reinforcements::corpse_bonus_summon(state, game, &performer, skill)?)
        && skill.target.ranks.is_empty() && choice.target == performer.key;
    let group_heal = state.input_context.boss_rules() && skill.target.multi && heals
        && skill.effects.is_empty();
    if live_support {
        if !skill.target.friendly || skill.target.multi || skill.target.random
            || !choice.additional_targets.is_empty() || range[0] < 0 || range[1] < range[0]
            || skill.per_battle_limit.is_some()
        {
            return Err("无法预测: unsupported Monster self skill target".into());
        }
    } else if skill.id=="octo_guard" || state.input_context.boss_rules() && skill.id=="shield_defend" || head_guard || snake_guard || plain_guard {
        crate::guarding::supported_skill(skill)?;
    } else if heals {
        if !skill.target.friendly || skill.target.multi && !group_heal || skill.target.random
            || !choice.additional_targets.is_empty() || range[0]<0 || range[1]<range[0]
            || skill.move_forward!=0 || skill.move_back!=0 || skill.per_battle_limit.is_some()
            || !state.input_context.boss_rules() && !skill.effects.is_empty() {
            return Err("无法预测: nonordinary Monster friendly healing skill".into());
        }
    } else if !state.input_context.boss_rules() && !steam_friendly {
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
    if state.input_context.boss_rules() {
        crate::movement::monster_skill(state, game, skill)?;
    }
    // Original octo_guard:5a3189 (heal wrapper), then5a45b5 (effects).
    let raw=state.rng.draw("Battle", "Monster guard friendly heal range (5a3189)", dd_rng_exact::trace::Call::IntRange(range[0],range[1]))?
        .parse::<i32>().map_err(|e|e.to_string())?;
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
            let stats = resolver.monster_skill_healing(state, &performer, &target, skill)?;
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
    CounterEquipment { context: usize, pending: crate::effects::Pending },
    Comment { source: ActorKey, target: ActorKey },
    EffectRefusal { source: ActorKey },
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
        let other = party.iter().find(|actor| actor.key == target.target).ok_or("ally comment recipient absent")?;
        for actor in party.iter().filter(|actor| actor.key.side == Side::Heroes
            && actor.key != target.target && !fallen.contains(&actor.key))
        {
            let kind = if target.result.hit { Kind::CommentAllyHit } else { Kind::CommentAllyMissed };
            // Steam 5b12ea dispatches the party wrapper, which writes the
            // successful Hero reaction back to Raid+434.
            if let Some(targets) = crate::trait_turns::try_attack_comment(state, game, actor, other, kind)? {
                queued.extend(targets.into_iter().map(|(source, target)| DeferredEffect::Comment { source, target }));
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
    let Some(choice) = crate::monster_ai::select_or_pass(state, game)? else {
        let actor = state.current_actor()?.key;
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
    let skill = state.current_actor()?.definition.skills.iter().find(|s| s.id == choice.skill).ok_or("NPC selected skill absent")?;
    if skill.target.friendly { return execute_friendly(state, game, choice); }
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
            state.input_context.teleport_destinations.filter(|count| *count > 0)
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
    crate::movement::monster_skill(state, game, skill)?;
    // Original5a0b3e updates the Monster critical history once per vector.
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
    let resolver = Resolver::new(game)?;
    let mut door_entries = Vec::new();
    let steam_deaths = state.steam_qualification.is_some() && state.route_loot.is_some();
    let mut fallen = Vec::new();
    let mut hp_reactions=vec![];
    let mut damage_heal = std::collections::BTreeMap::<ActorKey, f32>::new();
    let mut effects = Vec::new();
    for r in &results.targets {
        if !r.result.hit || !results.does_damage {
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
            door_entries.push(crate::death_door::commit_entry(state, game, &pending)?);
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
            for (field, n) in [
                (
                    "damage_source_data",
                    dd_data::dson013::hash(&performer.class),
                ),
                ("damage_source_type", 5),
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
    let ripostes = crate::riposte::build_counterattacks(state, game, &results)?;
    // Native5947dc/594816 gives each Riposte result its own performer for
    // critical relief, before59490a's killing-blow/stress processing.
    for counter in &ripostes {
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
    }
    let mut dead = vec![];
    crate::dots::begin_wildfire_queue(state);
    for counter in &ripostes {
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
            let received = (r.result.damage
                * Resolver::new(game)?.damage_received(state, &actor, &target, rp)?)
            .round();
            if crate::health_damage_block::consume(state, &target, received, 17)? {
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
                    effects.extend(crate::monster_life::begin_damage_death(state, game, actor.key, &target)?);
                    crate::dots::request_monster_death_wildfire(state, game, &resolver, &target, 0)?;
                }
                crate::lifecycle::killing_blow(state, game, rp, actor.key, target.key)?;
                dead.push(target.key);
            }
            crate::buff_transfer::on_hit(state, game, &resolver, &actor, &target, rp)?;
        }
    }
    // ApplyHit ed9990 calls ApplyHealthDamage before returning to the
    // critical-stress stage. Its d56910 wrapper runs the HP reaction inline.
    let ordinary_hag_group = state.input_context.steam_boss_rules
        && performer.definition.mechanics.family == "hag" && skill.id == "hag_tenderize";
    for (target,before) in hp_reactions {
        effects.extend(crate::hp_reaction011::after_damage(state, game, &target, before,
            (results.targets.len() == 1 || ordinary_hag_group) && ripostes.is_empty())?);
    }
    let mut pending_timeline = vec![];
    let mut self_comment = false;
    crate::movement::begin_forced_moves(state);
    // Quirks can participate with a virtue or in the absence of a Resolve
    // state. The selector itself checks for positive entries before drawing.
    let model_comments = state.input_context.boss_rules()
        || state.steam_qualification.is_some() && state.route_loot.is_some();
    let mut dispatched_once = std::collections::BTreeSet::new();
    // PostSkillSideEffects processes each target in attack-vector order:
    // stress at 59490a, then the living performer's effects at 59495d.
    for r in &results.targets {
        if !fallen.contains(&r.target) {
            effects.extend(crate::critical::monster_stress(state, game, skill, r)?);
        }
        if state.hp(performer.key)? > 0.0 {
            let declared = crate::effects::plan(
                game,
                skill,
                performer.key,
                r.target,
                r.result.target_roll,
                r.result.hit,
                r.result.critical,
                r.result.critical_multiplier,
            )?;
            let added = crate::effects::plan_attack_buff_effects(state, game, skill, performer.key, r.target, &r.result)?;
            for pending in declared.into_iter().chain(added) {
                let raw = game.effect_source(&pending.name)?;
                if state.steam_qualification.is_some() && fallen.contains(&pending.target)
                    && !crate::effects::flag(raw, "can_apply_on_death")?
                {
                    continue;
                }
                // The native dispatch shares a single seen Effect list across
                // all TargetData entries for this skill, including queued effects.
                if (state.input_context.boss_rules() || state.steam_qualification.is_some()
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
                    pending_timeline.push(DeferredEffect::Skill(pending));
                } else {
                    effects.push(crate::effects::apply(state, game, skill, &pending)?);
                    pending_timeline.extend(std::mem::take(&mut state.input_context.queued_effect_refusals)
                        .into_iter().map(|source| DeferredEffect::EffectRefusal { source }));
                }
            }
        }
        let reactions = crate::trinket_events::ReactiveEquipment::after_primary_target(
            state, game, &resolver, skill, performer.key, r.target, r.result.hit, r.stats.dodge,
        )?;
        pending_timeline.extend(reactions.into_iter().map(DeferredEffect::Reactive));
        if model_comments && !fallen.contains(&r.target)
            && state.input_context.newly_detached_prisoner != Some(r.target)
        {
            use dd_data::mechanics::ReactionKind as Kind;
            let target = state.actors.iter().find(|actor| actor.key == r.target)
                .ok_or("attack comment target absent")?.clone();
            let kind = if r.result.hit { Kind::CommentSelfHit } else { Kind::CommentSelfMissed };
            if let Some(targets) = crate::trait_turns::try_attack_comment(state, game, &target, &target, kind)? {
                pending_timeline.extend(targets.into_iter().map(|(source, target)| DeferredEffect::Comment { source, target }));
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
    let mut counter_equipment = Vec::new();
    for counter in &ripostes {
        if let Some(r) = &counter.target {
            let skill = state.actors.iter().find(|actor| actor.key == counter.performer)
                .and_then(crate::riposte::class_skill).ok_or("Riposte Buff effect skill absent")?.clone();
            // Steam 5c0ceb uses the same 479470 collector and 5c0dad
            // dispatches against the counter's cached TargetData.
            let mut equipment = crate::trinket_events::SkillEffects::collect_riposte(
                state, game, counter.performer, r.result.critical,
            )?;
            let roll = crate::action::EffectRoll::attack(r.target, &r.result);
            let planned = equipment.plan(counter.performer, r.target, &roll)?;
            if !planned.is_empty() {
                let context = counter_equipment.len();
                pending_timeline.extend(planned.into_iter().map(|pending| {
                    DeferredEffect::CounterEquipment { context, pending }
                }));
                counter_equipment.push((skill.clone(), equipment));
            }
            let added = crate::effects::plan_attack_buff_effects(
                state, game, &skill, counter.performer, r.target, &r.result,
            )?;
            for pending in added {
                effects.push(crate::effects::apply(state, game, &skill, &pending)?);
            }
            if r.result.hit && r.result.critical {
                effects.extend(crate::critical::class_effects_for_result(
                    state,
                    game,
                    counter.performer,
                    r,
                )?);
            }
            crate::riposte::consume_buffs(state, game, counter)?;
        }
    }
    crate::dots::drain_wildfire_queue(state, game)?;
    let excluded = if steam_deaths { fallen.as_slice() } else { &[] };
    post_skill_comments(state, game, &results, self_comment, &mut pending_timeline, model_comments, excluded)?;
    let torch_before_queue = f32::from_bits(state.context.torch_bits);
    //5947d7 builds effects, reaction selection and bark before ordinary
    // Timeline effects land. Resolves created by stress must follow them.
    let mut reactive_equipment = crate::trinket_events::ReactiveEquipment::default();
    let mut healing = Vec::new();
    for deferred in pending_timeline {
        let pending = match deferred {
            DeferredEffect::Skill(pending) => pending,
            DeferredEffect::Reactive(reaction) => {
                healing.extend(reactive_equipment.settle(state, game, skill, reaction, &mut effects)?);
                continue;
            }
            DeferredEffect::CounterEquipment { context, pending } => {
                let (skill, equipment) = &mut counter_equipment[context];
                equipment.settle_riposte(state, game, skill, &pending, &mut effects, &mut healing)?;
                continue;
            }
            DeferredEffect::EffectRefusal { source } => {
                effects.extend(crate::effects::settle_effect_refusal(state, game, source)?);
                continue;
            }
            DeferredEffect::Comment { source, target } => crate::effects::Pending {
                name: "BarkStress".into(), performer: source, target,
                roll: state.rng.draw("Battle", "BarkStress cached reaction effect", dd_rng_exact::trace::Call::Uniform)?
                    .parse::<f32>()?,
                critical: false, critical_multiplier: None,
            },
        };
        effects.push(crate::effects::apply_in_battle_queue(state, game, skill, &pending)?);
    }
    effects.extend(crate::trinket_events::settle_equipment_heal_relief(state, game, &healing)?);
    crate::movement::settle_forced_moves(state, game)?;
    for entered in door_entries {
        effects.extend(crate::death_door::apply_pressure(
            state, game, skill, &entered,
        )?);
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
    if !fallen.is_empty() || steam_deaths && crate::lifecycle::has_fallen_heroes(state)? {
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
    let self_killed = if state.input_context.boss_rules() && state.hp(performer.key)? <= 0.0
        && !crate::monster_life::awaits_death_skill(state, &performer)
        && !dead.contains(&performer.key)
    {
        dead.push(performer.key);
        Some(performer.key)
    } else { None };
    if self_killed.is_some() && crate::victory::all_enemies_dead(state)? {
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
    let durations = crate::turns::finish_actor(state, game, performer.key)?;
    Ok(Turn { route_order: (0, 0), fallen, death_stop: None,
        results,
        ripostes,
        healing,
        effects,
        durations,
    })
}
