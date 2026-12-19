//! Independent execution entry. It never accepts an expected RNG trace,
//! native afterstate, or a native rolled outcome as input. Incomplete stages
//! remain unavailable and retain their partial trace for first-difference QA.
use crate::{
    battle_state::{ActorKey, BattleState, Side},
    combat_rolls::{AttackResult, AttackStats, RollBatch},
    combat_stats::Resolver,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Record;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillAction {
    pub performer: ActorKey,
    pub skill: String,
    pub targets: Vec<ActorKey>,
    #[serde(default)]
    pub selection: SkillSelection,
}
/// Input gesture, not a native outcome or an arbitrary reconstruction count.
/// A phase29 capture can precede automatic re-use of a retained skill; keeping
/// it does not call the player's5b1770 selector a second time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkillSelection {
    #[default]
    SelectSkill,
    KeepSelectedSkill,
    /// Actual selector-click history, in order, with final skill last.
    /// A proved disabled widget is a rejected click. Other intermediate
    /// selections that could allocate Buffs still need acceptance evidence.
    SelectSkills(Vec<String>),
    /// The phase29 handler already reused an earlier skill before this click
    /// in phase30 (including a repeated click of that same skill). The prior
    /// controlled input prefix or original H2 pointer must prove its identity.
    SelectSkillAfterAutomaticSelection {
        previous_skill: String,
    },
    TargetSelectedSkill,
    SwitchSelectedSkill,
}
#[derive(Debug, Clone, Serialize)]
pub struct TargetResult {
    pub target: ActorKey,
    pub stats: AttackStats,
    pub result: AttackResult,
}

pub(crate) fn record_hero_accuracy(
    state: &mut BattleState, game: &GameData, results: &[TargetResult],
) -> Result<(), String> {
    let hit = results.iter().any(|r| r.result.hit);
    let miss = results.iter().any(|r| !r.result.hit);
    let path = "/base_root/battle/current_hero_consecutive_miss_acc_buff";
    let before = state.properties.float("battle-heroes", path)?;
    let after = if hit {
        0.0
    } else {
        before + game.rules.consecutive_miss_reduction_acc_buff as f32
    };
    state.properties.set(
        "battle-heroes",
        path,
        crate::native_schema::Value::Float32 {
            bits: after.to_bits(),
            value: f64::from(after),
        },
    )?;
    let path = "/base_root/battle/consecutive_monster_dodges";
    let count = match state.properties.value("battle-heroes", path)? {
        crate::native_schema::Value::Uint32(n) => *n,
        _ => return Err("invalid native dodge counter".into()),
    };
    let after = if miss {
        count
            .checked_add(1)
            .ok_or("native dodge counter overflow")?
    } else {
        count.saturating_sub(1)
    };
    state.properties.set(
        "battle-heroes",
        path,
        crate::native_schema::Value::Uint32(after),
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct EffectRoll {
    pub target: ActorKey,
    pub roll: f32,
    pub hit: bool,
    pub critical: bool,
    pub critical_multiplier: Option<f32>,
}
impl EffectRoll {
    pub(crate) fn attack(target: ActorKey, result: &AttackResult) -> Self {
        Self { target, roll: result.target_roll, hit: result.hit, critical: result.critical,
            critical_multiplier: result.critical_multiplier }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct DamageChange {
    pub target: ActorKey,
    pub hp_before: f32,
    pub hp_after: f32,
    pub pending_death: bool,
}
#[derive(Debug, Serialize)]
pub struct Progress {
    pub trait_history_after: Option<crate::trait_history::State>,
    pub status: String,
    pub component_status: String,
    pub reason: Option<String>,
    pub stage: String,
    pub action: SkillAction,
    pub targets: Vec<TargetResult>,
    pub raw_heal: Option<i32>,
    pub healing: Vec<crate::healing::HealResult>,
    pub effect_rolls: Vec<EffectRoll>,
    pub damage_changes: Vec<DamageChange>,
    pub effects: Vec<crate::effects::Applied>,
    pub duration_changes: Vec<crate::turns::DurationChange>,
    pub dot_changes: Vec<crate::dots::Tick>,
    pub monster_turns: Vec<crate::monster_combat::Turn>,
    pub phase_after: u32,
    pub rng: Vec<Record>,
    pub rng_message_count: u64,
    pub rules_after: u32,
    pub battle_after: u32,
    pub complete_decision: bool,
    #[serde(skip)]
    pub(crate) selected_seeds: Option<[u32; 2]>,
    #[serde(skip)]
    pub partial_state: BattleState,
    #[serde(skip)]
    pub(crate) route_boundary: Option<BattleState>,
    pub(crate) route_boundary_includes_automatic: bool,
    #[serde(skip)]
    pub reactions: Vec<crate::riposte::Counterattack>,
}
/// First actual action component: hostile skill roll/result construction.
/// Callers cannot mistake it for a next-decision result: success still has
/// complete_decision=false until effects/Timeline/scheduling are implemented.
pub fn execute_skill_components(
    state: &BattleState,
    game: &GameData,
    action: &SkillAction,
) -> Progress {
    execute(state, game, action, true, false, None, false, RouteCheckpoints::Keep)
}
/// Isolated player body for differential component tests. It stops before
/// an NPC turn and never grants a complete-decision result at that boundary.
pub fn execute_player_skill_components(
    state: &BattleState,
    game: &GameData,
    action: &SkillAction,
) -> Progress {
    execute(state, game, action, false, false, None, false, RouteCheckpoints::Keep)
}

/// Stop after applying the automatic counterattack damage in the parent
/// action's Timeline, before the parent resumes its remaining effects.
pub fn execute_monster_reaction(
    state: &BattleState,
    game: &GameData,
    action: &SkillAction,
) -> Progress {
    execute(state, game, action, false, true, None, false, RouteCheckpoints::Keep)
}
fn reopen_after_extra_action(next: &mut BattleState, actor: ActorKey, skill: &dd_data::combat::Skill) -> Result<(), String> {
    // The native selection reset clears an unavailable skill
    // before accepting another input on the same initiative slot.
    if next.steam_qualification.is_some() {
        let current = next.current_actor()?;
        let mode = next.properties.value(
            &current.document, &format!("{}/current_mode_id", current.actor_path),
        )?;
        let crate::native_schema::Value::Uint32(mode) = mode else {
            return Err("invalid mode after continuing action".into());
        };
        let exhausted = if let Some(limit) = skill.tactical.per_turn_limit {
            crate::action_context::uses_this_turn(next, actor, &skill.id)
                .ok_or("limited turn history missing after use")? >= limit as usize
        } else {
            false
        };
        if exhausted || !crate::legal_actions::mode_selects_skill(*mode, &skill.tactical.valid_modes) {
            crate::skill_buffs::clear_retained_skill(next, actor);
        }
    }
    reopen_hero_selection(next)
}

fn reopen_hero_selection(next: &mut BattleState) -> Result<(), String> {
    let seed = next.rng.snapshot()["Battle"];
    next.properties.set(
        "battle-heroes", "/base_root/battle/seed",
        crate::native_schema::Value::Int32(seed as i32),
    )?;
    next.context.phase = 29;
    Ok(())
}

pub(crate) fn execute_route_skill(state: &BattleState, game: &GameData, action: &SkillAction, matrix: &crate::legal_actions::QualificationMatrix) -> Progress {
    execute(state, game, action, true, false, Some(matrix), false, RouteCheckpoints::Keep)
}

/// A speculative success only consumes the final state. Keep the settling
/// state uniquely owned; recreate its failure boundary only when needed.
pub(crate) fn execute_search_skill(state: &BattleState, game: &GameData, action: &SkillAction,
    matrix: &crate::legal_actions::QualificationMatrix) -> Progress {
    let mut reached = false;
    let result = execute(state, game, action, true, false, Some(matrix), false,
        RouteCheckpoints::OnFailure(&mut reached));
    if reached && !result.complete_decision && result.route_boundary.is_none()
        && result.partial_state.input_context.pending_monster_targets.is_empty()
        && result.reason.as_deref() != Some(crate::stall::REINFORCEMENTS_DISABLED)
    {
        drop(result);
        return execute_route_skill(state, game, action, matrix);
    }
    result
}

enum RouteCheckpoints<'a> {
    Keep,
    Scheduler(&'a mut Option<BattleState>),
    OnFailure(&'a mut bool),
}

impl RouteCheckpoints<'_> {
    fn save_boundary(&mut self, state: &BattleState, boundary: &mut Option<BattleState>) {
        match self {
            Self::OnFailure(reached) => **reached = true,
            _ => *boundary = Some(state.clone()),
        }
    }

    fn save_scheduler(&mut self, state: &BattleState) {
        if let Self::Scheduler(slot) = self { **slot = Some(state.clone()); }
    }
}

/// Save the scheduler entry only for an action with player-directed enemy
/// targets. Each possible choice starts after the same settled hero action.
pub(crate) fn execute_route_skill_checkpoint(
    state: &BattleState, game: &GameData, action: &SkillAction,
    matrix: &crate::legal_actions::QualificationMatrix, checkpoint: &mut Option<BattleState>,
) -> Progress {
    execute(state, game, action, true, false, Some(matrix), false, RouteCheckpoints::Scheduler(checkpoint))
}

pub(crate) fn execute_random_command(state: &BattleState, game: &GameData, action: &SkillAction, matrix: &crate::legal_actions::QualificationMatrix) -> Progress {
    execute(state, game, action, true, false, Some(matrix), true, RouteCheckpoints::Keep)
}

pub(crate) fn supports_steam_random_attack(skill: &dd_data::combat::Skill) -> bool {
    !skill.target.friendly
        && !skill.target.multi
        && !skill.target.ranks.is_empty()
        && skill.tactical.extra_targets_count == 0
}

fn random_hostile_target(
    state: &mut BattleState, game: &GameData, resolver: &Resolver<'_>, skill: &dd_data::combat::Skill,
    performer: &crate::battle_state::Actor, clicked: ActorKey,
) -> Result<ActorKey, String> {
    let bound = state.steam_qualification.as_ref()
        .ok_or("无法预测: hostile retarget needs current Steam target qualification")?;
    if performer.hero_skill_rank_override != Some(0) {
        return Err("无法预测: hostile retarget outside ordinary Hero launch context".into());
    }
    // 5abd06 tests the selected launch mask and its override. Selection
    // refreshes Buffs before the callback; the opening matrix may be stale.
    if !skill.launch.iter().any(|rank| performer.formation_mask & (1 << (rank - 1)) != 0) {
        match resolver.route_rank_overrides(state, performer)?.launch.known() {
            Some(true) => (),
            Some(false) => return Ok(clicked),
            None => return Err("无法预测: hostile retarget launch qualification missing".into()),
        }
    }
    let matrix = bound.after_skill_selection(state, game)?;
    let skill_row = matrix.skills.iter().find(|row| row.skill == skill.id)
        .ok_or("无法预测: selected skill is absent from hostile retarget qualification")?;
    let mut candidates = Vec::new();
    // 5abc6a loops the opposed Party in native order. It does not re-run
    // HasAnyTarget or the UI selectable gate for each candidate.
    for enemy in state.actors.iter().filter(|actor| actor.key.side != performer.key.side) {
        if !bound.can_be_random_target(enemy)? {
            continue;
        }
        let row = skill_row.targets.iter().find(|row| row.target == enemy.key)
            .ok_or("无法预测: hostile retarget Actor qualification missing")?;
        match row.raw_predicate.known() {
            Some(true) => candidates.push(enemy.key),
            Some(false) => (),
            None => return Err(format!("无法预测: hostile retarget Actor {:?} qualification {:?}", enemy.key, row.raw_predicate)),
        }
    }
    if candidates.is_empty() {
        return Ok(clicked);
    }
    // 5abf69 samples even a one-element vector. Every candidate weighs
    // one and the loop accepts the first cumulative sum strictly > sample.
    let roll = state.rng.draw("Battle", "hostile retarget choice (5abf69)", dd_rng_exact::trace::Call::Uniform)?
        .parse::<f32>()?;
    let index = ((roll * candidates.len() as f32) as usize).min(candidates.len() - 1);
    Ok(candidates[index])
}

fn execute(
    state: &BattleState,
    game: &GameData,
    action: &SkillAction,
    advance_monsters: bool,
    stop_at_reaction: bool,
    route_matrix: Option<&crate::legal_actions::QualificationMatrix>,
    return_to_scheduler: bool,
    mut checkpoints: RouteCheckpoints<'_>,
) -> Progress {
    let route = route_matrix.is_some();
    // Every sibling is evaluated against the same immutable parent decision.
    let qualification = || match route_matrix {
        Some(matrix) => Ok(std::borrow::Cow::Borrowed(matrix)),
        None => crate::legal_actions::for_state(state, game).map(std::borrow::Cow::Owned),
    };
    let _kernel = dd_data::execution004::enter();
    let mut next = state.clone();
    let mut results = vec![];
    let mut raw_heal = None;
    let mut healing = vec![];
    let mut effect_rolls = vec![];
    let mut damage_changes = vec![];
    let mut effects = vec![];
    let mut queued = vec![];
    let mut duration_changes = vec![];
    let mut dot_changes = vec![];
    let mut monster_turns = vec![];
    let mut reactions = vec![];
    let mut controlled_door_entries = Vec::new();
    let mut hit_reactions = Vec::new();
    let mut queued_hit_reactions = Vec::new();
    let mut complete_decision = false;
    let mut route_boundary = None;
    let mut route_boundary_includes_automatic = false;
    let mut selected_seeds = None;
    let result = (|| -> Result<(), String> {
        let sources = state
            .game_sources
            .as_ref()
            .ok_or("无法预测: battle state has no prepared source generation")?;
        if !game.overlay.prepared_valid004()
            || game
                .overlay
                .frozen004
                .as_ref()
                .is_none_or(|g| !std::sync::Arc::ptr_eq(sources, g))
        {
            return Err(
                "无法预测: state/game prepared source generation differs or is invalid".into(),
            );
        }
        let after_selection = matches!(action.selection,
            SkillSelection::TargetSelectedSkill | SkillSelection::SwitchSelectedSkill);
        let expected_phase = if after_selection { 30 } else { 29 };
        if action.performer != state.current_actor()?.key || state.context.phase != expected_phase
            || (after_selection && (!route || state.steam_qualification.is_none())) {
            return Err("无法预测: action is not at its imported Hero decision".into());
        }
        crate::guarding::require_existing(state)?;
        let actor = state.current_actor()?;
        let equipped_skill = actor
            .definition
            .skills
            .iter()
            .find(|s| s.id == action.skill)
            .ok_or("无法预测: unequipped skill")?;
        let mode_skill = crate::mode_effect::continuing_skill(state, actor, equipped_skill)?;
        let skill = mode_skill.as_ref().unwrap_or(equipped_skill);
        next.input_context.note_assumptions(skill.tactical.assumptions.iter().cloned());
        let self_only=skill.target.ranks.is_empty();
        if self_only && mode_skill.is_none() && (!skill.tactical.mode_effects.is_empty() || skill.tactical.continue_turn) {
            return Err("无法预测: self mode effects/continue-turn execution not aligned".into());
        }
        if skill.target.friendly
            && skill
                .effects
                .iter()
                .map(|effect| {
                    let raw = game.effect_source(&effect.name)?;
                    let instant = crate::skill_buffs::instant(raw)?;
                    let tooltip_only = state.steam_qualification.is_some()
                        && raw.param("buff_ids").is_some_and(|ids| !ids.values.is_empty()
                            && ids.values.iter().all(|id|
                                game.buffs.get(&id.text).is_some_and(|buff|
                                    buff["stat_type"] == "upgrade_discount"
                                        && (self_only || buff["amount"].as_f64() == Some(0.0)))));
                    Ok::<_, String>(instant && !tooltip_only)
                })
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .any(|instant| instant)
        {
            return Err("无法预测: friendly instant-Buff result clearing not aligned".into());
        }
        if action.targets.is_empty()
            || (!skill.target.multi && action.targets.len() != 1)
            || skill.target.random && (!route || return_to_scheduler
                || state.steam_qualification.is_none() || !supports_steam_random_attack(skill))
        {
            return Err("无法预测: unsupported target-vector construction".into());
        }
        let rank_override = if route && state.steam_qualification.is_some() && !skill.target.friendly {
            Some(Resolver::new(game)?.route_rank_overrides(state, actor)?)
        } else { None };
        let rank = actor.formation_mask.trailing_zeros() + 1;
        if !skill.launch.contains(&(rank as u8))
            && !rank_override.as_ref().is_some_and(|r| r.launch.known() == Some(true))
        {
            return Err("无法预测: skill launch rank invalid".into());
        }
        if self_only {
            // Linux96a850's3ae branch bypasses the zero rank mask and
            // requires this Actor plus3af.96a730 still checks launch/use.
            // Reuse the before-only qualification evaluator, including its
            // unknown gates; never substitute a captured Allowed outcome.
            let usable = if state.input_context.boss_rules() && state.steam_qualification.is_none() {
                let count_available = if let Some(limit) = skill.per_battle_limit {
                    let path = format!("{}/battle_limited_combat_skill_uses", actor.actor_path);
                    let root = state.properties.children(&actor.document, &actor.actor_path)?;
                    let count = if root.iter().any(|name| name == "battle_limited_combat_skill_uses") {
                        let id = crate::action_context::limited_use_key(&skill.id);
                        let entries = state.properties.children(&actor.document, &path)?;
                        if entries.contains(&id) {
                            match state.properties.value(&actor.document, &format!("{path}/{id}"))? {
                                crate::native_schema::Value::Uint32(value) => *value,
                                _ => return Err("invalid live limited-use count".into()),
                            }
                        } else { 0 }
                    } else { 0 };
                    count < limit
                } else { true };
                let turn_available = match skill.tactical.per_turn_limit {
                    None => true,
                    Some(limit) if mode_skill.is_some() => {
                        crate::action_context::uses_this_turn(state, actor.key, &skill.id)
                            .ok_or("limited turn history missing")? < limit as usize
                    }
                    Some(_) => false,
                };
                count_available && turn_available
                    && skill.tactical.hp_range.is_none() && (skill.tactical.valid_modes.is_empty() || mode_skill.is_some())
                    && !skill.tactical.requires_burning
                    && Resolver::new(game)?.live_self_skill_unblocked(state, actor)?
            } else {
                let matrix = qualification()?;
                let qualified=matrix.skills.iter().find(|s|s.skill==skill.id)
                    .ok_or("无法预测: self-target qualification absent")?;
                qualified.usable.known()==Some(true)
                    && qualified.targets.iter().any(|t|t.target==actor.key && t.selectable.known()==Some(true))
            };
            if !skill.target.friendly || !skill.tactical.self_target_valid
                || action.targets!=[actor.key] || !usable {
                return Err("无法预测: self-target use/identity eligibility not aligned".into());
            }
        }
        for target in &action.targets {
            let t = state
                .actors
                .iter()
                .find(|a| a.key == *target)
                .ok_or("无法预测: action target absent")?;
            if (t.key.side == actor.key.side) != skill.target.friendly
                || (!self_only && !skill
                    .target
                    .ranks
                    .iter()
                    .any(|r| t.formation_mask & (1 << (*r - 1)) != 0)
                    && !(rank_override.as_ref().is_some_and(|r| r.target.known() == Some(true))
                        && !skill.target.multi && !t.class.starts_with("corpse_")))
            {
                return Err("无法预测: target side/rank invalid".into());
            }
        }
        let skill_targets = if skill.target.multi {
            if skill.tactical.extra_targets_count != 0 {
                return Err("无法预测: multi-target extra eligibility not aligned".into());
            }
            // Linuxad92e0 (hostile) / ad85b0 (friendly) receive a single
            // clicked actor, enumerate the native Party, and filter
            // GetIsTargetable96a850 before the vector execution overload.
            // Group stealth differs from the single-target HasAny gate.
            // Reuse those source-backed predicates, never an oracle vector.
            let matrix = qualification()?;
            let qualified=matrix.skills.iter().find(|s|s.skill==skill.id)
                .ok_or("无法预测: native group targeting rule absent")?;
            let mut expanded=Vec::new();
            let side=if skill.target.friendly{actor.key.side}else{Side::Monsters};
            for candidate in state.actors.iter().filter(|a|a.key.side==side){
                let predicate=&qualified.targets.iter().find(|t|t.target==candidate.key)
                    .ok_or("无法预测: native group target facts absent")?.raw_predicate;
                match predicate.known(){
                    Some(true)=>expanded.push(candidate.key),
                    Some(false)=>{},
                    None=>return Err(format!("无法预测: native group target eligibility {predicate:?}")),
                }
            }
            if expanded.is_empty() || !action.targets.iter().all(|t|expanded.contains(t))
                || (action.targets.len() != 1 && action.targets != expanded) {
                return Err(
                    "无法预测: group target input disagrees with full native target vector".into(),
                );
            }
            expanded
        } else {
            action.targets.clone()
        };
        let resolver = Resolver::new(game)?;
        let target = state
            .actors
            .iter()
            .find(|a| a.key == action.targets[0])
            .ok_or("native target missing")?;
        if skill.tactical.requires_burning && crate::buffs::burn_row(state, target)?.is_none() {
            return Err("无法预测: selected target has no Burn stacks".into());
        }
        // The actual input phase determines whether74853d precedes or
        // follows5b1770. It must never be inferred from a critical/victory.
        match &action.selection {
            SkillSelection::TargetSelectedSkill => {
                if next.input_context.retained_skills.get(&actor.key) != Some(&skill.id) {
                    return Err("实机当前技能已改变。".into());
                }
                crate::skill_buffs::require_retained_signature(&next, game, skill)?;
            }
            SkillSelection::SwitchSelectedSkill => {
                crate::skill_buffs::refresh_selected(&mut next, game, skill)?;
            }
            SkillSelection::SelectSkillAfterAutomaticSelection { previous_skill } => {
                if next.input_context.retained_skills.get(&actor.key) != Some(previous_skill) {
                    return Err("无法预测: phase30 selector lacks proved previous skill".into());
                }
                let previous = actor
                    .definition
                    .skills
                    .iter()
                    .find(|s| &s.id == previous_skill)
                    .ok_or("无法预测: previous automatic skill not equipped")?;
                //5b1770 has no same-skill early return: it still calls
                //464650. H2's retained pointer plus the recorded phase30
                //click therefore require two refreshes even for Smite's
                //instant rows. A different ordinary skill with no instant
                //templates only clears source2; its hostile/friendly target
                //classification does not add a refresh or a random draw.
                if previous.target.random {
                    return Err(
                        "无法预测: automatic selection before phase30 switch outside aligned scope"
                            .into(),
                    );
                }
                let affliction = next.properties.value(
                    &actor.document,
                    &format!("{}/affliction_type_id", actor.path),
                )?;
                if !matches!(affliction, crate::native_schema::Value::String(id)
                    if id.is_empty() || crate::resolve::steam_affliction(&next, game, id)
                        && (next.input_context.last_combat_actout == Some(0)
                            || matches!(next.input_context.last_combat_actout, Some(1 | 2))
                                && next.route_loot.is_some()
                            || matches!(next.input_context.last_combat_actout, Some(6 | 7 | 9..=13))
                                && next.route_loot.is_some()
                                && (next.context.round, next.context.cursor)
                                    > (next.source_runtime.round, next.source_runtime.cursor)))
                {
                    return Err(format!("无法预测: automatic trait selection before phase30 switch (affliction): {:?}, act-out {:?}",
                        affliction, next.input_context.last_combat_actout));
                }
                let virtue = next
                    .properties
                    .value(&actor.document, &format!("{}/virtue_type_id", actor.path))?;
                // The projected virtue already settled at phase 23. Its
                // act-out marker does not change the retained-skill refresh.
                let virtue_actout = next.steam_qualification.is_some() && next.route_loot.is_some()
                    && matches!((virtue, next.input_context.last_combat_actout),
                        (crate::native_schema::Value::String(id), Some(9..=13))
                            if crate::resolve::supports_virtue(&next, game, id))
                    && (next.context.round, next.context.cursor)
                        > (next.source_runtime.round, next.source_runtime.cursor);
                if virtue != &crate::native_schema::Value::String(String::new())
                    && (!matches!(virtue, crate::native_schema::Value::String(id) if crate::resolve::supports_virtue(&next, game, id))
                        || next.input_context.last_combat_actout != Some(0) && !virtue_actout
                        || !next
                            .input_context
                            .trait_history
                            .as_ref()
                            .is_some_and(|h| h.unobserved_count_upper_bound == 0))
                {
                    return Err(format!("无法预测: automatic trait selection before phase30 switch (virtue): {:?}, act-out {:?}",
                        virtue, next.input_context.last_combat_actout));
                }
                crate::skill_buffs::require_retained_signature(&next, game, previous)?;
                //748444 reads8e0;74853d refreshes that earlier skill, then
                // phase30's6feafc->5b1770 changes selection. The callback
                // never runs phase29 again (and never rewinds a Buff GUID).
                // The previous signature and strict template constructor
                // cover an ordinary instant old skill too: reconstruct it,
                // then clear/replace it with the newly selected templates.
                crate::skill_buffs::refresh_selected(&mut next, game, previous)?;
                crate::skill_buffs::refresh_selected(&mut next, game, skill)?;
            }
            SkillSelection::SelectSkill if return_to_scheduler => {}
            SkillSelection::SelectSkill => {
                crate::skill_buffs::refresh_selected(&mut next, game, skill)?
            }
            SkillSelection::KeepSelectedSkill => {
                crate::skill_buffs::require_retained_signature(&next, game, skill)?
            }
            SkillSelection::SelectSkills(history) => {
                if history.is_empty() || history.len() > 8 || history.last() != Some(&skill.id) {
                    return Err("无法预测: invalid explicit selector history".into());
                }
                for (index, name) in history[..history.len() - 1].iter().enumerate() {
                    let previous = actor
                        .definition
                        .skills
                        .iter()
                        .find(|s| &s.id == name)
                        .ok_or("无法预测: intermediate selector skill not equipped")?;
                    if crate::skill_buffs::has_instant_templates(game, previous)? {
                        if index == 0
                            && crate::skill_buffs::selection_disabled_by_stealth(
                                &next, game, previous,
                            )?
                        {
                            //6f9aa4 bypasses the interactive callback block
                            // when HasAnyTarget is false. The rejected click
                            // never reaches5b1770/464650 and allocates no GUID.
                            continue;
                        }
                        return Err("无法预测: intermediate selector with skill Buffs needs native acceptance evidence".into());
                    }
                }
                // 464650's zero-template prefix can only clear source2.
                // The final selector does the identical clear before attaching
                // its own rows. Accepted or rejected empty prefixes allocate
                // no GUID and consume no RNG; no acceptance is guessed here.
                crate::skill_buffs::refresh_selected(&mut next, game, skill)?;
            }
        }
        crate::action_context::selected(&mut next, actor.key, skill);
        if !skill.target.friendly || state.steam_qualification.is_none() {
            crate::action_context::record_skill(&mut next, actor.key, skill);
        }
        if !return_to_scheduler && !matches!(
            action.selection,
            SkillSelection::SelectSkillAfterAutomaticSelection { .. }
                | SkillSelection::TargetSelectedSkill | SkillSelection::SwitchSelectedSkill
        ) {
            crate::skill_buffs::refresh_selected(&mut next, game, skill)?;
        }
        if route && !self_only && state.steam_qualification.is_some() {
            let before = [state.rng.state("Battle")?, state.rng.state("Rules")?];
            let after = [next.rng.state("Battle")?, next.rng.state("Rules")?];
            if before != after {
                selected_seeds = Some(after);
            }
        }
        // A route branch records the click directly. A replay of a
        // native dispatch only has its final target unless that click was captured.
        let has_hostile_click = route && state.steam_qualification.is_some() && !skill.target.friendly;
        if !return_to_scheduler && state.input_context.boss_rules() && !has_hostile_click
            && (!resolver.live_retarget_impossible(state, actor, skill.target.friendly)?
                || !resolver.live_retarget_impossible(&next, actor, skill.target.friendly)?)
        {
            return Err("无法预测: live capture has no pre-retarget Hero click identity".into());
        }
        if skill.target.friendly {
            let range = match skill.heal {
                Some(range)=>range,
                None=>{
                    if let Some(bound) = &state.qualification {
                        if !bound.original_zero_heal_range(state,actor.key,&skill.id)? {
                            return Err("无法预测: omitted friendly heal range differs from original Q7".into());
                        }
                    } else if let Some(bound) = &state.steam_qualification {
                        if !bound.original_zero_heal_range(state, game, actor, &skill.id)? {
                            return Err("无法预测：辅助技能的原版治疗数值未知或与配置不同".into());
                        }
                    } else if !state.input_context.boss_rules() {
                        return Err("无法预测: friendly Skill static definition witness absent".into());
                    }
                    // The stock CombatSkill constructor at4b31b3 zeroes
                    // both 364/368 fields. Unmodified live skill definitions
                    // without .heal keep those initialized bounds.
                    [0,0]
                }
            };
            if !return_to_scheduler {
                let chance = resolver.random_friendly_chance(state, actor, target, skill)?;
                // Original58f530 uses Rules rather than Battle for this gate.
                let sample = next
                    .rng
                    .draw(
                        "Rules",
                        format_args!(
                            "{} {}: friendly retarget gate (58f5bc)",
                            actor.class, skill.id
                        ),
                        dd_rng_exact::trace::Call::Uniform,
                    )?
                    .parse::<f32>()
                    .map_err(|e| e.to_string())?;
                if chance > sample {
                    return Err(
                        "无法预测: triggered friendly retarget selection is not modeled yet".into(),
                    );
                }
            }
            // 5abaae records the selected actor before the friendly effect
            // expands the recipients. Phase 39 iterates that selection.
            let selected_targets = [target.key];
            crate::trinket_events::track_round_targets(&mut next, actor.key, &selected_targets);
            // Actor_DoSkill59d603/59d6a2 reconstructs instant Buffs in
            // both native effect contexts, before constructing the result.
            crate::skill_buffs::refresh_execution(&mut next, game, skill)?;
            // Original recipient requirements run before5a3186's base range
            // draw. Self targets bypass the reaction selector.
            let mut accepted_targets = Vec::with_capacity(skill_targets.len());
            let mut refusals = Vec::new();
            for key in skill_targets {
                let recipient = state.actors.iter().find(|a| a.key == key).ok_or("native healing recipient absent")?;
                if let Some(effect) = crate::trait_turns::friendly_skill_refusal(&mut next, game, actor, recipient, skill)? {
                    refusals.push((recipient, effect));
                } else {
                    accepted_targets.push(key);
                }
            }
            let skill_targets = accepted_targets;
            let all_refused = next.steam_qualification.is_some() && !return_to_scheduler
                && !refusals.is_empty() && skill_targets.is_empty();
            if next.steam_qualification.is_some() && !all_refused {
                crate::action_context::record_skill(&mut next, actor.key, skill);
            }
            // 5a3186 calls the integer wrapper even for equal bounds, once
            // for the whole target vector, before the effect Timeline.
            raw_heal = Some(
                next.rng
                    .draw(
                        "Battle",
                        format_args!("{} {}: friendly heal range (5a3186)", actor.class, skill.id),
                        dd_rng_exact::trace::Call::IntRange(range[0], range[1]),
                    )?
                    .parse::<i32>()
                    .map_err(|e| e.to_string())?,
            );
            let mut refusal_effect = false;
            for (recipient, effect) in refusals {
                if let Some(applied) = crate::trait_turns::apply_friendly_refusal(&mut next, game, recipient, actor, effect)? {
                    effects.push(applied);
                    refusal_effect = true;
                }
            }
            // Steam 28385 schedules the skill-use history callback only for a
            // nonempty accepted target list. 5c2f80 reopens selection for the
            // same hero after the refusal Timeline, without after-turn effects.
            if all_refused {
                if crate::resolve::has_pending_resolves(&next) {
                    let resolves = crate::resolve::prepare_timeline(&mut next, game)?;
                    effects.extend(crate::resolve::finish_timeline_with(&mut next, game, None, resolves)?);
                }
                if crate::lifecycle::has_fallen_heroes(&next)? {
                    return Err("无法预测: Hero death during friendly skill refusal".into());
                }
                crate::skill_buffs::clear_retained_skill(&mut next, actor.key);
                reopen_hero_selection(&mut next)?;
                complete_decision = true;
                return Ok(());
            }
            // Native friendly callback5a3560/ae1440 does not call HP healing
            // unless either skill bound is positive. The range draw above is
            // still made for an assistance skill with original bounds0,0.
            for key in skill_targets.iter().filter(|_|range[0]>0||range[1]>0) {
                let target = state
                    .actors
                    .iter()
                    .find(|a| a.key == *key)
                    .ok_or("native healing target missing")?;
                let steam = next.steam_qualification.is_some();
                if steam {
                    // Refresh both actors before resolving the heal.
                    crate::hp_reaction011::cleanup_actor(&mut next, game, actor)?;
                    if target.key != actor.key {
                        crate::hp_reaction011::cleanup_actor(&mut next, game, target)?;
                    }
                }
                let stats = resolver.healing(if steam { &next } else { state }, actor, target, skill)?;
                let mut outcome = crate::healing::apply(
                    &mut next,
                    &game.rules,
                    target,
                    stats,
                    raw_heal.unwrap(),
                    format_args!("{} {} -> {:?}", actor.class, skill.id, key),
                )?;
                // The native skill-heal callback queues heal narration per
                // recipient. Its entry roll shares the cocoon hatch RNG.
                if steam && let Some(rng) = next.input_context.auxiliary_rng.as_mut() {
                    rng.uniform();
                }
                if outcome.recovery_unavailable {
                    if skill_targets.len() != 1 && next.steam_qualification.is_none() {
                        return Err(
                            "无法预测: group death-door healing recovery not aligned".into()
                        );
                    }
                    crate::death_door::recover(&mut next, game, target)?;
                    outcome.recovery_unavailable = false;
                }
                effects.extend(crate::hp_reaction011::after_heal(&mut next, game, target, &outcome)?);
                if !steam && next.input_context.boss_rules() {
                    crate::hp_reaction011::cleanup_actor(&mut next, game, target)?;
                }
                if let Some(roll) = outcome.critical_stress_roll {
                    // Original46d625 enqueues this before the skill's own
                    // effects. The queue drains later in original5edca0.
                    queued.push(crate::effects::Pending {
                        resolved_chance: None, individual_roll: false,
                        name: "crit_heal_stress_heal".into(),
                        performer: *key,
                        target: *key,
                        roll,
                        critical: false,
                        critical_multiplier: None,
                    });
                }
                healing.push(outcome);
            }
            for key in &skill_targets {
                let roll = next
                    .rng
                    .draw(
                        "Battle",
                        format_args!(
                            "{} {} -> {:?}: friendly effect roll (5a45b5)",
                            actor.class, skill.id, key
                        ),
                        dd_rng_exact::trace::Call::Uniform,
                    )?
                    .parse::<f32>()
                    .map_err(|e| e.to_string())?;
                effect_rolls.push(EffectRoll {
                    target: *key,
                    roll,
                    hit: true,
                    critical: false,
                    critical_multiplier: None,
                });
            }
            let mut trinkets = crate::trinket_events::SkillEffects::collect(&next, game, actor.key, skill)?;
            let result = crate::effect_dispatch::apply_hero_results(
                &mut next, game, skill, actor.key, &effect_rolls, false, &mut trinkets, false,
            )?;
            effects.extend(result.effects);
            queued.extend(result.deferred);
            let groups = if mode_skill.is_some() || state.steam_qualification.is_some() {
                // The heal callbacks enqueue critical relief before the
                // skill's own effects. Group planning must preserve that FIFO.
                crate::effects::plan_vector_results(state, game, skill, actor.key, &effect_rolls)?
            } else {
                effect_rolls.iter().map(|roll| crate::effects::plan(
                    game, skill, actor.key, roll.target, roll.roll, roll.hit,
                    roll.critical, roll.critical_multiplier,
                )).collect::<Result<Vec<_>, _>>()?
            };
            let mut seen = std::collections::BTreeSet::new();
            for (roll, group) in effect_rolls.iter().zip(groups) {
                for pending in group {
                    if next.steam_qualification.is_none() || !crate::effects::flag(game.effect_source(&pending.name)?, "apply_once")?
                        || seen.insert(pending.name.clone()) {
                        queued.push(pending);
                    }
                }
                queued.extend(trinkets.plan_phase(actor.key, roll.target, roll, false, &mut seen)?);
                for pending in crate::effects::skill_buff_entries(&next, game, skill, actor.key, roll, false, false)? {
                    if !crate::effects::flag(game.effect_source(&pending.name)?, "apply_once")?
                        || seen.insert(pending.name.clone()) {
                        queued.push(pending);
                    }
                }
            }
            // Actor_DoSkillFriendly builds the performer's movement timeline
            // for a nonempty target vector before applying the effects.
            let steam_self_move = state.steam_qualification.is_some() && skill_targets == [actor.key];
            if (state.input_context.boss_rules() || steam_self_move) && self_only
                && (skill.move_back != 0 || skill.move_forward != 0)
            {
                crate::movement::hero_skill(&mut next, game, skill)?;
            } else if actor.class == "antiquarian" && skill.id == "cower"
                && skill.move_back == 2 && skill.move_forward == 0
            {
                if skill_targets.as_slice() != [actor.key] || queued.len() != 3
                    || !healing.is_empty()
                {
                    return Err("无法预测: Cower moving support target or effects".into());
                }
                for pending in &queued {
                    if pending.performer != actor.key || pending.target != actor.key
                        || !crate::effects::flag(game.effect_source(&pending.name)?, "queue")?
                    {
                        return Err("无法预测: Cower movement with non-self or immediate effects".into());
                    }
                }
                if state.steam_qualification.is_none() {
                    let facts = state.qualification.as_ref().ok_or("无法预测: party movement evidence absent")?
                        .at_state(state)?;
                    for hero in state.actors.iter().filter(|a| a.key.side == Side::Heroes) {
                        if facts.heroes.get(&hero.key).ok_or("无法预测: party movement evidence absent")?.immobilized {
                            return Err("无法预测: Cower movement with immobilized party member".into());
                        }
                    }
                }
                crate::movement::hero_skill(&mut next, game, skill)?;
            }
            // Both friendly and hostile callbacks use Actor_ApplySideEffect
            // (Linuxadff30). It executes immediate entries during traversal,
            // queues .queue entries, then Raid b3b030 drains their FIFO later.
            // An immediate entry records how many queued entries preceded it;
            // a crit relief from that entry joins the FIFO at that position.
            let mut immediate=Vec::new();let mut deferred=Vec::new();
            for pending in &queued {
                if crate::effects::flag(game.effect_source(&pending.name)?,"queue")? {
                    deferred.push(pending);
                } else {
                    immediate.push((deferred.len(), pending));
                }
            }
            let steam_relief = route && next.steam_qualification.is_some() && next.route_loot.is_some();
            let mut reliefs = Vec::new();
            for (position, pending) in immediate {
                if steam_relief {
                    next.input_context.effect_heal_relief = Some(Vec::new());
                }
                let applied = if next.steam_qualification.is_some() && trinkets.includes(&pending.name) {
                    trinkets.settle(&mut next, game, skill, pending)
                } else {
                    crate::effects::apply_hero_party_effect(&mut next, game, skill, pending)
                };
                let rows = next.input_context.effect_heal_relief.take();
                effects.extend(applied?);
                for (key, bits) in rows.unwrap_or_default() {
                    reliefs.push((position, key, f32::from_bits(bits)));
                }
            }
            let mut reliefs = reliefs.into_iter().peekable();
            next.input_context.queued_critical_recoveries = Some(Vec::new());
            for index in 0..=deferred.len() {
                while let Some((_, key, roll)) = reliefs.next_if(|relief| relief.0 == index) {
                    effects.push(crate::effects::self_stress_heal_without_skill(
                        &mut next, game, key, "crit_heal_stress_heal", roll,
                    )?);
                }
                let Some(pending) = deferred.get(index) else { break };
                if trinkets.includes(&pending.name) {
                    effects.extend(trinkets.settle(&mut next, game, skill, pending)?);
                    continue;
                }
                effects.extend(crate::effects::apply_hero_party_effect(&mut next, game, skill, pending)?);
                if pending.name == "crit_heal_stress_heal" {
                    for heal in healing.iter_mut().filter(|h| h.target == pending.target) {
                        heal.pending_critical_stress = false;
                    }
                }
            }
            if reliefs.next().is_some() {
                return Err("无法预测: immediate heal relief outside the effect FIFO".into());
            }
            crate::death_door::settle_queued_critical_recoveries(&mut next, game)?;
            if refusal_effect || mode_skill.is_some() && next.steam_qualification.is_some()
                && crate::resolve::has_pending_resolves(&next)
            {
                let resolves = crate::resolve::prepare_timeline(&mut next, game)?;
                effects.extend(crate::resolve::finish_timeline_with(&mut next, game, None, resolves)?);
            }
            crate::action_context::finish_limited_use(&mut next,actor.key,skill)?;
            if skill.tactical.continue_turn {
                reopen_after_extra_action(&mut next, actor.key, skill)?;
                complete_decision = true;
                return Ok(());
            }
            healing.extend(crate::trinket_events::turn_end(&mut next, game, actor, &selected_targets)?);
            if route { checkpoints.save_boundary(&next, &mut route_boundary); }
            duration_changes = crate::turns::finish_actor(&mut next, game, actor.key)?;
            if return_to_scheduler || next.input_context.stop_at_settlement {
                complete_decision = true;
                return Ok(());
            }
            if !advance_monsters && next.current_actor()?.key.side == Side::Monsters {
                return Err("无法预测: isolated player component stops before Monster turn".into());
            }
            checkpoints.save_scheduler(&next);
            if let Some(reason) = crate::advance::to_hero_with_policy(
                &mut next,
                game,
                &mut duration_changes,
                &mut dot_changes,
                &mut monster_turns,
                route,
            )? {
                route_boundary = Some(next.clone());
                route_boundary_includes_automatic = true;
                return Err(reason);
            }
            complete_decision = true;
            return Ok(());
        }
        // 5abbd2 reads the selected performer's hostile-retarget cache,
        // even when the chance is zero. Older replay callers keep their
        // original source state and lack the unresolved click on a proc.
        let mut committed = target.key;
        if !return_to_scheduler {
            let chance_state = if has_hostile_click { &next } else { state };
            let chance = resolver.random_attack_chance(chance_state, actor, target, skill)?;
            let sample = next
                .rng
                .draw(
                    "Battle",
                    format_args!(
                        "{} {}: hostile retarget gate (58fa32)",
                        actor.class, skill.id
                    ),
                    dd_rng_exact::trace::Call::Uniform,
                )?
                .parse::<f32>()
                .map_err(|e| e.to_string())?;
            if skill.target.random || chance > sample {
                if !has_hostile_click {
                    return Err("无法预测: hostile retarget proc lacks the original Hero click".into());
                }
                committed = random_hostile_target(&mut next, game, &resolver, skill, actor, committed)?;
            }
        }
        let target = state.actors.iter().find(|actor| actor.key == committed)
            .ok_or("无法预测: committed hostile target is absent")?;
        let mut skill_targets = if skill.target.multi { skill_targets } else { vec![committed] };
        // 5abfd6 appends the final selection before attack target expansion.
        // RandomCommand already supplied its own selected vector.
        let selected = [committed];
        let selected_targets = if !return_to_scheduler { &selected[..] } else { &skill_targets[..] };
        crate::trinket_events::track_round_targets(&mut next, actor.key, selected_targets);
        let selected_targets = selected_targets.to_vec();
        crate::skill_buffs::refresh_execution(&mut next, game, skill)?;
        let does_damage = resolver.attack_does_damage(&next, actor, skill)?;
        let backdraft = if skill.tactical.copy_burn_behind {
            Some(crate::backdraft::prepare(&next, target, &mut skill_targets)?)
        } else {
            None
        };
        let skill_targets = crate::guarding::attack_targets(&mut next, &resolver, actor.key, skill, &skill_targets)?;
        let batch = RollBatch::begin(&mut next.rng, format_args!("{} {}", actor.class, skill.id))?;
        for target in &skill_targets {
            let stats = resolver.attack(&next, action.performer, *target, skill)?;
            let result = batch.target(
                &mut next.rng,
                &game.rules,
                &stats,
                actor.key.side == Side::Heroes,
                format_args!("{} {} -> {:?}", actor.class, skill.id, target),
            )?;
            results.push(TargetResult {
                target: *target,
                stats,
                result,
            });
            let result = &results.last().unwrap().result;
            effect_rolls.push(EffectRoll::attack(*target, result));
        }
        let mut incoming = Vec::new();
        let mut trinkets = crate::trinket_events::SkillEffects::collect(&next, game, actor.key, skill)?;
        let result_phase = crate::effect_dispatch::apply_hero_results(
            &mut next, game, skill, actor.key, &effect_rolls, does_damage, &mut trinkets, false,
        )?;
        effects.extend(result_phase.effects);
        let result_kills = result_phase.kills;
        // Original5a2a76 / Steam5be482 removes temporary skill Buffs
        // after building the results, before returning to the caller.
        crate::skill_buffs::clear_selected(&mut next)?;
        if let Some(backdraft) = backdraft {
            backdraft.apply(&mut next, game, &resolver, actor, skill, &results)?;
        }
        record_hero_accuracy(&mut next, game, &results)?;
        // post-skill5947d7->5a0c50 critical relief. The latter iterates the
        // live Party vector, so its Rules draws belong to the moved order.
        crate::movement::hero_skill(&mut next, game, skill)?;
        // The nested counterattack's settlement precedes the parent skill's
        // post-skill relief, even when the triggering attack was critical.
        let controlled_battle = route && next.steam_qualification.is_some()
            && next.actors.iter().any(|actor| actor.key.side == Side::Monsters && actor.hero.is_some());
        let monster_counter = does_damage && skill.tactical.can_be_riposted
            && results.iter().any(|result| next.actors.iter().any(|target| {
                target.key == result.target && (crate::riposte::steam_monster_counter(&next, target)
                    || controlled_battle && target.hero.is_some() && crate::riposte::has_class_entry(target))
            }));
        // A defeated full captor returns its prisoner to the original Party
        // vector before the post-skill critical relief iterates it (Steam 5bd4d6).
        let mut release_before_critical = false;
        if does_damage && results.iter().any(|result| result.result.critical) {
            for result in results.iter().filter(|result| result.result.hit) {
                let target = state.actors.iter().find(|target| target.key == result.target)
                    .ok_or("native damage target missing")?;
                if crate::captor011::steam_death_release_captor(state, target)
                    && !target.definition.mechanics.boss.restrictions.no_direct_damage
                    && !crate::monster_life::awaits_death_skill(&next, target)
                {
                    let received = (result.result.damage
                        * resolver.damage_received(state, actor, target, skill)?).round();
                    release_before_critical |= received > 0.0 && received >= next.hp(target.key)?
                        && crate::health_damage_block::count(&next, target)? == 0;
                }
            }
        }
        let post_damage_relief = next.steam_qualification.is_some() || monster_counter;
        if !stop_at_reaction && !post_damage_relief && !release_before_critical {
            effects.extend(crate::critical::party_relief(
                &mut next, game, skill, &results,
            )?);
        }
        if route {
            crate::dots::begin_wildfire_queue(&mut next);
        }
        let defer_killing_relief = (post_damage_relief || release_before_critical) && !stop_at_reaction;
        let mut deferred_killing_relief = Vec::new();
        let mut result_entries = result_phase.deferred.iter().peekable();
        for target_result in &results {
            // Each TargetData contributes its result entries before the
            // defender rolls. Keep separate visits to the same actor in order.
            while let Some(effect) = result_entries.next_if(|effect| {
                effect.target == target_result.target
                    && effect.roll.to_bits() == target_result.result.target_roll.to_bits()
            }) {
                incoming.push(if trinkets.includes(&effect.name) {
                    DeferredAttack::Trinket(effect.clone())
                } else {
                    DeferredAttack::Skill(Cow::Borrowed(skill), Cow::Borrowed(effect))
                });
            }
            if crate::effect_dispatch::result_target_removed(&next, target_result.target) {
                continue;
            }
            let result = &target_result.result;
            'damage: {
                if !result.hit {
                    break 'damage;
                }
                let result_killed = result_kills.contains(&target_result.target);
                let target = if result_kills.is_empty() { &state.actors } else { &next.actors }
                    .iter()
                    .find(|a| a.key == target_result.target)
                    .ok_or("native damage target missing")?.clone();
                let target = &target;
                if result_killed && (!does_damage || !target.is_corpse()) {
                    break 'damage;
                }
                let direct_protected = target.definition.mechanics.boss.restrictions.no_direct_damage;
                if direct_protected && next.steam_qualification.is_none() {
                    return Err("无法预测: direct-damage restriction outside Steam matching".into());
                }
                let before = next.hp(target.key)?;
                // Original46cf97 imports roundf after the received-damage
                // multiplier. Negative monster HP remains until death handling;
                // clamping it here would invent a native lifecycle state.
                let received = if does_damage {
                    let damage_state = if result_killed { &next } else { state };
                    (result.damage * resolver.damage_received(damage_state, actor, target, skill)?).round()
                } else { 0.0 };
                if does_damage && crate::health_damage_block::consume(&mut next, target, received, 4)? {
                    damage_changes.push(DamageChange { target: target.key, hp_before: before, hp_after: before, pending_death: false });
                    break 'damage;
                }
                if does_damage && direct_protected {
                    // Steam checks the class flag and damage kind after consuming a block.
                    // A protected hit can still run its skill effects without writing HP.
                    break 'damage;
                }
                if does_damage && target.key.side == Side::Heroes && before - received <= 0.0 {
                    return Err("无法预测: Hero death-door damage application not implemented".into());
                }
                let after = before - received;
                let controlled_hero = target.key.side == Side::Monsters && target.hero.is_some();
                if controlled_hero && controlled_battle && does_damage {
                    if let Some(entry) = crate::death_door::apply_native_hit(&mut next, game, actor, target, skill, received, 4)? {
                        controlled_door_entries.push((skill.clone(), entry));
                    }
                    let hp_after = next.hp(target.key)?;
                    if received > 0.0 && !crate::lifecycle::hero_is_dead(&next, target)? {
                        effects.extend(crate::hp_reaction011::after_damage(&mut next, game, target, before, true)?);
                    }
                    crate::damage_reflect::accumulate(&mut next, &resolver, actor, target, skill, result.damage, before)?;
                    damage_changes.push(DamageChange { target: target.key, hp_before: before, hp_after, pending_death: false });
                    break 'damage;
                }
                let lethal_monster = !result_killed && route && does_damage && before > 0.0 && after <= 0.0
                    && target.hero.is_none() && !crate::monster_life::awaits_death_skill(&next, target);
                let pending_burn = if lethal_monster {
                    let live_target = next.actors.iter().find(|entry| entry.key == target.key)
                        .ok_or("Wildfire victim absent at damage write")?;
                    crate::dots::direct_damage_burn(
                        &next, game, &resolver, actor, live_target, skill, result.critical,
                    )?
                } else {
                    0
                };
                // Monster5de9a0 writes the source for nonnegative received
                // damage, including a hit rounded to zero. Hero46cef0 keeps
                // its distinct positive-damage gate.
                if does_damage && (received > 0.0 || (target.hero.is_none() && received >= 0.0)) {
                    if target.hero.is_none() {
                        crate::monster_life::damage(&mut next,target.key,4,result.critical)?;
                    }
                    for (field, value) in [
                        ("damage_source_data", actor.key.guid),
                        ("damage_source_type", 6),
                        ("damage_type", 4),
                    ] {
                        next.properties.set(
                            &target.document,
                            &format!("{}/{field}", target.actor_path),
                            crate::native_schema::Value::Uint32(value),
                        )?;
                    }
                }
                let unshared_after = after;
                let after = if does_damage && received > 0.0 && target.hero.is_none() {
                    crate::monster_life::share_health(&mut next, target, after)?
                } else {
                    after
                };
                next.properties.set(
                    &target.document,
                    &format!("{}/current_hp", target.actor_path),
                    crate::native_schema::Value::Float32 {
                        bits: after.to_bits(),
                        value: f64::from(after),
                    },
                )?;
                if does_damage && received > 0.0 && target.hero.is_none()
                    && target.definition.mechanics.boss.shared_health.is_some()
                    && unshared_after <= 0.0 && after > 0.0
                {
                    // Native damage credits the struck body before the shared HP average.
                    let mut properties = next.properties.clone();
                    crate::lifecycle::record_hero_kill(&next, &mut properties, actor.key.guid)?;
                    next.properties = properties;
                }
                damage_changes.push(DamageChange {
                    target: target.key,
                    hp_before: before,
                    hp_after: after,
                    pending_death: does_damage && after <= 0.0
                        && !crate::monster_life::awaits_death_skill(&next, target),
                });
                if lethal_monster && after <= 0.0 {
                    let live_target = next.actors.iter().find(|entry| entry.key == target.key)
                        .ok_or("Wildfire victim absent after damage write")?.clone();
                    effects.extend(crate::monster_life::begin_damage_death(&mut next, game, Some(actor.key), &live_target)?);
                    crate::dots::request_monster_death_wildfire(
                        &mut next, game, &resolver, &live_target, pending_burn,
                    )?;
                }
                if does_damage {
                    crate::damage_reflect::accumulate(&mut next, &resolver, actor, target, skill, result.damage, before)?;
                }
                if next.steam_qualification.is_none() && next.input_context.boss_rules() && target.class == "ancestor_pod_D" && does_damage {
                    let doc = game.monster_document_ref(&target.class)?;
                    let rows = doc.records_keyed("skill_reaction").collect::<Vec<_>>();
                    let [record] = rows.as_slice() else { return Err("gestating Heart reaction definition differs".into()); };
                    let reactions = &record.param("was_hit_performer_effects").ok_or("gestating Heart reaction list absent")?.values;
                    if results.len() != 1 || reactions.iter().map(|row| row.text.as_str()).ne(["Egg Heal Hero", "Egg Blight Hero"]) {
                        return Err("无法预测: alternate gestating Heart reaction list".into());
                    }
                    for reaction in reactions {
                        let roll = next.rng.draw("Rules", "gestating Heart hit reaction (59e3cf)", dd_rng_exact::trace::Call::Uniform)?
                            .parse::<f32>()?;
                        let pending = if crate::effects::flag(game.effect_source(&reaction.text)?, "queue")? {
                            &mut queued_hit_reactions
                        } else {
                            &mut hit_reactions
                        };
                        pending.push(crate::effects::Pending {
                            resolved_chance: None, individual_roll: false,
                            name: reaction.text.clone(), performer: target.key, target: actor.key, roll,
                            critical: false, critical_multiplier: None,
                        });
                    }
                }
                if !result_killed && does_damage && after <= 0.0
                    && !crate::monster_life::awaits_death_skill(&next, target)
                {
                    if defer_killing_relief {
                        deferred_killing_relief.push(target.key);
                    } else {
                        crate::lifecycle::killing_blow(&mut next, game, skill, actor.key, target.key)?;
                    }
                }
            }
            // The native hit/miss callback runs even on blocked and zero-damage hits.
            incoming.extend(crate::trinket_events::ReactiveEquipment::after_primary_target(
                &mut next, game, &resolver, skill, actor.key, target_result.target,
                result.hit, target_result.stats.dodge,
            )?.into_iter().map(DeferredAttack::Reactive));
        }
        if result_entries.next().is_some() {
            return Err("无法预测: missing TargetData for a queued result effect".into());
        }
        let mut counter_skills = Vec::new();
        let mut counter_door_entries = Vec::new();
        if stop_at_reaction || monster_counter {
            // 5bb450 revisits the original attacker's IsDead after each
            // counter has hit. A subsequent defender sees those HP and Buffs.
            for result in &results {
                for reaction in crate::riposte::build_for_attack(
                    &mut next, game, actor, skill, does_damage, std::slice::from_ref(result),
                )? {
                    if let Some((entry, pending)) = crate::riposte::result_effects(
                        &mut next, game, skill, &reaction, &mut effects,
                    )? {
                        let index = counter_skills.len();
                        counter_skills.push(entry);
                        incoming.extend(pending.into_iter().map(|effect| DeferredAttack::Counter(index, effect)));
                    }
                    if controlled_battle && next.actors.iter().any(|unit| unit.key == reaction.performer && unit.hero.is_some()) {
                        if let Some(entry) = crate::riposte::apply_to_hero(&mut next, game, &reaction, &mut effects)? {
                            let riposte = next.actors.iter().find(|unit| unit.key == reaction.performer)
                                .and_then(crate::riposte::class_skill).ok_or("counterattack skill absent")?.clone();
                            counter_door_entries.push((entry, riposte));
                        }
                    } else if let Some(entry) = crate::riposte::apply_monster_damage(
                        &mut next, game, &reaction, &mut effects,
                    )? {
                        counter_door_entries.push(entry);
                    }
                    incoming.extend(crate::trinket_events::ReactiveEquipment::after_counter(
                        &mut next, game, &reaction,
                    )?.into_iter().map(DeferredAttack::Reactive));
                    crate::riposte::consume_buffs(&mut next, game, &reaction)?;
                    reactions.push(reaction);
                }
            }
        }
        let mut transformed = Vec::new();
        if release_before_critical && !stop_at_reaction {
            for damage in damage_changes.iter().filter(|damage| damage.pending_death) {
                let captor = next.actors.iter().find(|target| target.key == damage.target
                    && crate::captor011::steam_death_release_captor(&next, target)).cloned();
                if let Some(captor) = captor {
                    crate::captor011::release_prisoner_on_captor_death(&mut next, game, &captor)?;
                    transformed.push(damage.target);
                }
            }
        }
        let initiative_before_relief = defer_killing_relief && skill.effects.iter().any(|effect| {
            game.effect_source(&effect.name).is_ok_and(|raw| raw.param("initiative_change").is_some()
                && !crate::effects::flag(raw, "queue").unwrap_or(true)
                && dd_data::combat::text(raw, "initiative_change").and_then(crate::native_number::darkest)
                    .is_ok_and(|count| count > 0.0))
        });
        deferred_killing_relief.retain(|victim| !transformed.contains(victim));
        if defer_killing_relief {
            // Steam applies damage and its death events before
            // PostSkillSideEffects. That callback processes critical relief
            // before the killing-blow checks.
            effects.extend(crate::critical::party_relief(&mut next, game, skill, &results)?);
            if !initiative_before_relief {
                for victim in deferred_killing_relief.drain(..) {
                    crate::lifecycle::killing_blow(&mut next, game, skill, actor.key, victim)?;
                }
            }
        }
        if controlled_battle && !stop_at_reaction {
            for counter in &reactions {
                let Some(result) = &counter.target else { continue };
                let source = next.actors.iter().find(|actor| actor.key == counter.performer)
                    .ok_or("counterattack performer absent")?;
                if source.hero.is_some() {
                    let riposte = crate::riposte::class_skill(source).ok_or("counterattack skill absent")?.clone();
                    effects.extend(crate::critical::party_relief_for_actor(
                        &mut next, game, &riposte, std::slice::from_ref(result), counter.performer,
                    )?);
                }
            }
        }
        if stop_at_reaction {
            if reactions.iter().all(|reaction| !reaction.accepted) {
                return Err("无法预测: triggering action produced no Monster counterattack".into());
            }
            for (entry, riposte) in counter_door_entries {
                effects.extend(crate::death_door::apply_pressure(&mut next, game, &riposte, &entry)?);
                let pending = crate::resolve::prepare_timeline(&mut next, game)?;
                effects.extend(crate::resolve::finish_timeline(&mut next, game, &riposte, pending)?);
            }
            next.context.phase = 34;
            let seed = next.rng.state("Battle")?;
            next.properties.set(
                "battle-heroes", "/base_root/battle/seed",
                crate::native_schema::Value::Int32(seed as i32),
            )?;
            complete_decision = true;
            return Ok(());
        }
        if next.steam_qualification.is_some() && skill.target.multi && !skill.target.friendly
            && damage_changes.iter().any(|change| change.pending_death)
            && skill.effects.iter().any(|effect| game.effect_source(&effect.name).is_ok_and(|raw|
                effect.target == dd_data::combat::EffectTarget::Performer
                    && raw.param("requires_kill_target").is_some()
                    && crate::effects::flag(raw, "requires_kill_target") == Ok(true)))
        {
            crate::movement::compact_attack_deaths(&mut next, game)?;
        }
        let effect_groups=crate::effects::plan_vector_results(
            &next,
            game,
            skill,
            actor.key,
            &effect_rolls,
        )?;
        if effect_groups.len()!=results.len(){return Err("无法预测: native effect result boundaries differ".into())}
        queued.extend(result_phase.deferred.iter().cloned());
        queued.extend(effect_groups.iter().flatten().cloned());
        enum DeferredAttack<'a> {
            Skill(Cow<'a, dd_data::combat::Skill>, Cow<'a, crate::effects::Pending>),
            Trinket(crate::effects::Pending),
            Reactive(crate::trinket_events::ReactiveEffect),
            Counter(usize, crate::riposte::HeroCounterEffect),
        }
        // The result callbacks have already appended their entries to the Raid FIFO.
        // Ordinary immediate effects still execute before this queue drains.
        let mut deferred = incoming;
        crate::movement::begin_forced_moves(&mut next);
        let mut critical_class_dispatched=false;
        let mut class_effects_seen = std::collections::BTreeSet::new();
        for ((target_result, roll), group) in results.iter().zip(&effect_rolls).zip(&effect_groups) {
            if controlled_battle && next.actors.iter().any(|target| target.key == target_result.target
                && target.key.side == Side::Monsters && target.hero.is_some())
            {
                effects.extend(crate::critical::monster_stress_for_actor(&mut next, game, skill, target_result, actor.key)?);
            }
            if monster_counter && crate::lifecycle::hero_is_dead(&next, actor)? {
                break;
            }
            // The native TargetData retains its pointer when the lethal
            // hit ends Siren control. That single recipient has rejoined.
            let result_removed = crate::effect_dispatch::result_target_removed(&next, target_result.target)
                || does_damage && result_kills.contains(&target_result.target);
            let added = if result_removed {
                Vec::new()
            } else {
                crate::effects::skill_buff_entries(&next, game, skill, actor.key, roll, false, false)?
            };
            for pending in group {
                let raw = game.effect_source(&pending.name)?;
                // RequiresKillTarget is a per-TargetData dispatch predicate
                // (5c0063), evaluated before queueing the performer effect.
                let kill_gate = raw.param("requires_kill_target").is_some()
                    && crate::effects::flag(raw, "requires_kill_target")?;
                if kill_gate && (!damage_changes.iter().any(|change| change.target == target_result.target
                        && change.pending_death && change.hp_before > 0.0)
                        || state.actors.iter().any(|actor| actor.key == target_result.target
                            && actor.class.starts_with("corpse_")))
                {
                    continue;
                }
                if raw.param("apply_once").is_some() && crate::effects::flag(raw, "apply_once")? {
                    if !class_effects_seen.insert(pending.name.clone()) && (kill_gate || next.steam_qualification.is_some()) {
                        continue;
                    }
                }
                if crate::effects::flag(raw,"queue")? {
                    deferred.push(DeferredAttack::Skill(Cow::Borrowed(skill), Cow::Borrowed(pending)));
                }else{
                    if pending.name == "clear_corpses" {
                        effects.extend(crate::effects::clear_corpse_group(&mut next, game, skill, pending)?);
                    } else {
                        effects.extend(crate::effects::apply_hero_party_effect(&mut next, game, skill, pending)?);
                    }
                }
            }
            let trinket_pending = trinkets.plan_phase(
                actor.key, target_result.target, roll, false, &mut class_effects_seen,
            )?;
            queued.extend(trinket_pending.iter().cloned());
            for pending in trinket_pending {
                // 5c00bf dispatches nonqueued equipment effects at this
                // TargetData, before the later buff/class effect entries.
                if crate::effects::flag(game.effect_source(&pending.name)?, "queue")? {
                    deferred.push(DeferredAttack::Trinket(pending));
                } else {
                    effects.extend(trinkets.settle(&mut next, game, skill, &pending)?);
                }
            }
            for pending in added {
                let raw = game.effect_source(&pending.name)?;
                if crate::effects::flag(raw, "apply_once")? && !class_effects_seen.insert(pending.name.clone()) {
                    continue;
                }
                queued.push(pending.clone());
                if crate::effects::flag(raw, "queue")? {
                    deferred.push(DeferredAttack::Skill(Cow::Borrowed(skill), Cow::Owned(pending)));
                } else {
                    effects.extend(crate::effect_dispatch::dispatch(&mut next, game, skill, &pending, "Battle", true)?);
                }
            }
            if result_removed {
                continue;
            }
            if target_result.result.critical && next.steam_qualification.is_some() {
                let (now, later) = crate::critical::steam_class_events(
                    &mut next, game, skill, actor.key, target_result, &mut class_effects_seen)?;
                effects.extend(now);
                deferred.extend(later.into_iter().map(|p| DeferredAttack::Skill(Cow::Borrowed(skill), Cow::Owned(p))));
            } else if target_result.result.critical && !critical_class_dispatched {
                // d52c40 appends its class effects. An early bleed-chance
                // Buff therefore changes later targets' immediate DOT gates.
                // Native eccf20 initializes one Effect-pointer seen vector
                // at ecd172 and shares it across every edb780/edff30 call.
                // Every admitted class effect requires apply_once=true.
                // A rejected chance still counts as dispatched; a target
                // whose class excludes critical effects contributes none.
                let class_effects=crate::critical::class_effects(&mut next,game,target_result)?;
                if class_effects.iter().any(|e|queued.iter().any(|p|p.name==e.name)) {
                    return Err("无法预测: class effect overlaps ordinary effect pointer ledger".into());
                }
                critical_class_dispatched=!class_effects.is_empty();
                effects.extend(class_effects);
            }
        }
        for counter in &reactions {
            let Some(result) = &counter.target else { continue; };
            let defender = next.actors.iter().find(|actor| actor.key == counter.performer)
                .ok_or("counterattack performer absent")?.clone();
            if controlled_battle && defender.hero.is_some() {
                let (context, pending) = crate::riposte::post_skill_effects(
                    &mut next, game, counter, &mut effects, &mut healing, &mut class_effects_seen,
                )?;
                if !pending.is_empty() {
                    let index = counter_skills.len();
                    counter_skills.push(context);
                    deferred.extend(pending.into_iter().map(|effect| DeferredAttack::Counter(index, effect)));
                }
                continue;
            }
            let riposte = crate::riposte::class_skill(&defender)
                .ok_or("counterattack Buff effect skill absent")?.clone();
            if counter.performer.side == Side::Monsters && next.steam_qualification.is_some() {
                // PostSkillSideEffects processes this counter's TargetData at
                // 5b0fce, then dispatches its ordinary skill effects at 5b0ff7.
                effects.extend(crate::critical::monster_stress_from(
                    &mut next, game, &defender, &riposte, result,
                )?);
                let roll = EffectRoll::attack(result.target, &result.result);
                let mut pending = crate::effects::plan_vector(
                    &next, game, &riposte, counter.performer, std::slice::from_ref(&roll),
                )?;
                pending.extend(crate::effects::skill_buff_entries(
                    &next, game, &riposte, counter.performer, &roll, false, true,
                )?);
                pending.extend(crate::riposte::attached_effects(&next, game, &defender, &riposte, &roll)?);
                for effect in pending {
                    let raw = game.effect_source(&effect.name)?;
                    if crate::effects::flag(raw, "apply_once")? && !class_effects_seen.insert(effect.name.clone()) {
                        continue;
                    }
                    queued.push(effect.clone());
                    if crate::effects::flag(raw, "queue")? {
                        // The counter's TargetData follows the primary results in the same FIFO.
                        deferred.push(DeferredAttack::Skill(Cow::Owned(riposte.clone()), Cow::Owned(effect)));
                    } else {
                        effects.extend(crate::effects::apply_hero_party_effect(&mut next, game, &riposte, &effect)?);
                    }
                }
            }
        }
        for victim in deferred_killing_relief {
            crate::lifecycle::killing_blow(&mut next, game, skill, actor.key, victim)?;
        }
        // 5b10ec drains the requests in death order after immediate
        // TargetData effects, before 5b117d dispatches deferred effects.
        crate::dots::drain_wildfire_queue(&mut next, game)?;
        // A broken cocoon changes class on the same Actor before queued
        // skill effects resolve. Those effects use the new class's stats.
        for damage in damage_changes.iter().filter(|damage| damage.pending_death) {
            if crate::monster_spawn::hatch_after_death(&mut next, game, damage.target)? {
                transformed.push(damage.target);
            }
        }
        let mut deferred_healing = Vec::new();
        let ally_comment = if route && next.steam_qualification.is_some() {
            crate::trait_turns::hero_attack_comment(&mut next, game, actor,
                results.iter().any(|result| result.result.hit))?
        } else {
            None
        };
        let mut reactive_equipment = crate::trinket_events::ReactiveEquipment::default();
        let mut hit_healing = Vec::new();
        next.input_context.queued_critical_recoveries = Some(Vec::new());
        if next.steam_qualification.is_some() {
            next.input_context.effect_heal_relief = Some(Vec::new());
        }
        for deferred in deferred {
            let (origin, pending) = match deferred {
                DeferredAttack::Counter(index, pending) => {
                    counter_skills[index].settle(&mut next, game, &pending, &mut effects, &mut healing)?;
                    continue;
                }
                DeferredAttack::Trinket(pending) => {
                    effects.extend(trinkets.settle(&mut next, game, skill, &pending)?);
                    continue;
                }
                DeferredAttack::Reactive(reaction) => {
                    hit_healing.extend(reactive_equipment.settle(&mut next, game, skill, reaction, &mut effects)?);
                    continue;
                }
                DeferredAttack::Skill(origin, pending) => (origin, pending),
            };
            let effect = game.effect_source(&pending.name)?;
            if (effect.param("heal").is_some() || effect.param("heal_percent").is_some())
                && (if next.steam_qualification.is_some() {
                    dd_data::combat::text(effect, "target")? == "performer"
                        || pending.performer == pending.target && dd_data::combat::text(effect, "target")? == "target"
                } else { pending.performer == pending.target })
            {
                deferred_healing.push((origin, pending));
            } else {
                effects.extend(crate::effects::apply_hero_party_effect(&mut next, game, &origin, &pending)?);
            }
        }
        if results.iter().any(|r| r.result.critical) {
            crate::critical::hero_critical_feedback(&mut next)?;
        }
        for (origin, pending) in deferred_healing {
            effects.extend(crate::effects::apply_hero_party_effect(&mut next, game, &origin, &pending)?);
        }
        crate::death_door::settle_queued_critical_recoveries(&mut next, game)?;
        for (target, roll) in next.input_context.effect_heal_relief.take().unwrap_or_default() {
            effects.push(crate::effects::self_stress_heal_without_skill(
                &mut next, game, target, "crit_heal_stress_heal", f32::from_bits(roll),
            )?);
        }
        if let Some(comment) = ally_comment {
            effects.push(crate::trait_turns::settle_attack_comment(&mut next, game, skill, comment, false)?);
        }
        effects.extend(crate::trinket_events::settle_equipment_heal_relief(&mut next, game, &hit_healing)?);
        healing.extend(hit_healing);
        crate::movement::settle_forced_moves(&mut next, game)?;
        for (source_skill, entry) in controlled_door_entries {
            effects.extend(crate::death_door::apply_pressure(&mut next, game, &source_skill, &entry)?);
        }
        for (entry, riposte) in counter_door_entries {
            effects.extend(crate::death_door::apply_pressure(&mut next, game, &riposte, &entry)?);
        }
        let resolve = crate::resolve::prepare_timeline(&mut next, game)?;
        effects.extend(crate::resolve::finish_timeline(&mut next, game, skill, resolve)?);
        // Older captures retain their pre-Steam reaction grouping.
        for pending in hit_reactions.into_iter().chain(queued_hit_reactions) {
            effects.extend(crate::effects::apply_hero_party_effect(&mut next, game, skill, &pending)?);
        }
        let cleared = effects.iter().filter(|e| e.name == "clear_corpses" && e.accepted)
            .map(|e| e.target).collect::<Vec<_>>();
        crate::action_context::record_actor_dot_attack_result(
            &mut next, actor.key, results.iter().map(|result| result.target),
        )?;
        let reflected_deaths = crate::damage_reflect::settle(&mut next, game)?;
        if next.input_context.boss_rules() {
            for change in damage_changes.iter().filter(|change| change.pending_death) {
                if transformed.contains(&change.target) {
                    continue;
                }
                let captor = next.actors.iter().find(|a| a.key == change.target
                    && crate::captor011::steam_death_release_captor(&next, a)).cloned();
                if let Some(captor) = captor {
                    crate::captor011::release_prisoner_on_captor_death(&mut next, game, &captor)?;
                    transformed.push(change.target);
                } else if next.input_context.stop_at_settlement
                    && crate::monster_spawn::carry_health_death(&mut next, game, change.target, None)? {
                    transformed.push(change.target);
                }
            }
        }
        let mut dead = damage_changes
            .iter()
            .filter(|d| d.pending_death && !transformed.contains(&d.target))
            .map(|d| d.target)
            .collect::<Vec<_>>();
        for key in reflected_deaths {
            if !dead.contains(&key) { dead.push(key); }
        }
        crate::monster_life::append_effect_deaths(&mut next, &mut dead)?;
        crate::action_context::finish_limited_use(&mut next,actor.key,skill)?;
        if route && next.steam_qualification.is_some() && crate::lifecycle::has_fallen_heroes(&next)? {
            crate::lifecycle::settle_steam_hero_deaths(&mut next, game, Some(skill))?;
            if next.context.phase == 0 {
                complete_decision = true;
                return Ok(());
            }
        }
        let mut settled_deaths = next.input_context.settled_result_deaths
            .difference(&state.input_context.settled_result_deaths).peekable();
        let victory_deaths = if result_kills.is_empty() && settled_deaths.peek().is_none() {
            Cow::Borrowed(dead.as_slice())
        } else {
            let mut kills = result_kills;
            for key in settled_deaths.chain(&dead) {
                if !kills.contains(key) {
                    kills.push(*key);
                }
            }
            Cow::Owned(kills)
        };
        if crate::victory::try_finish(&mut next, game, &victory_deaths)? {
            complete_decision = true;
            return Ok(());
        }
        let critical_dead = if next.steam_qualification.is_some() {
            dead.iter().copied().filter(|key| {
                next.input_context.monster_damage_written.get(key).is_some_and(|&(_, critical)| critical)
            }).collect::<Vec<_>>()
        } else {
            results.iter().filter(|r| r.result.critical && dead.contains(&r.target))
                .map(|r| r.target).collect::<Vec<_>>()
        };
        crate::lifecycle::clear_corpses_with_critical(&mut next, game, &dead, &critical_dead)?;
        crate::lifecycle::remove_cleared_corpses(&mut next, game, &cleared)?;
        if skill.tactical.continue_turn && next.steam_qualification.is_some()
            && !crate::lifecycle::hero_is_dead(&next, actor)? {
            reopen_after_extra_action(&mut next, actor.key, skill)?;
            complete_decision = true;
            return Ok(());
        }
        healing.extend(crate::trinket_events::turn_end(&mut next, game, actor, &selected_targets)?);
        if route { checkpoints.save_boundary(&next, &mut route_boundary); }
        if next.input_context.steam_boss_rules {
            next.input_context.attack_damage_families = results.iter()
                .filter(|row| row.result.damage > 0.0)
                .filter_map(|row| state.actors.iter().find(|actor| {
                    actor.key == row.target && row.target.side == Side::Monsters && actor.hero.is_none()
                }))
                .map(|actor| actor.definition.mechanics.family.clone())
                .collect();
        }
        duration_changes = crate::turns::finish_actor(&mut next, game, actor.key)?;
        if return_to_scheduler || next.input_context.stop_at_settlement {
            complete_decision = true;
            return Ok(());
        }
        if !advance_monsters && next.current_actor()?.key.side == Side::Monsters {
            return Err("无法预测: isolated player component stops before Monster turn".into());
        }
        checkpoints.save_scheduler(&next);
        if let Some(reason) = crate::advance::to_hero_with_policy(
            &mut next,
            game,
            &mut duration_changes,
            &mut dot_changes,
            &mut monster_turns,
                route,
        )? {
            route_boundary = Some(next.clone());
            route_boundary_includes_automatic = true;
            return Err(reason);
        }
        complete_decision = true;
        Ok(())
    })();
    let result = result.and_then(|_| {
        if crate::resolve::has_pending_resolves(&next) {
            complete_decision = false;
            Err("无法预测: pending resolve Timeline has not reached the next decision".into())
        } else {
            Ok(())
        }
    });
    let rules_after = next.rng.state("Rules").expect("required original stream");
    let battle_after = next.rng.state("Battle").expect("required original stream");
    Progress {
        status: if complete_decision {
            "candidate"
        } else {
            "unavailable"
        }
        .into(),
        component_status: if complete_decision {
            "decision_candidate"
        } else if result.is_ok() {
            "skill_roll_component_candidate"
        } else {
            "unavailable"
        }
        .into(),
        reason: if complete_decision {
            None
        } else {
            Some(result.err().unwrap_or_else(||"无法预测: skill rolls constructed, but effects/Timeline/next-decision advancement are incomplete".into()))
        },
        stage: if complete_decision {
            "next Hero decision candidate; independent differential required"
        } else if [17, 19, 21, 22].contains(&next.context.phase) {
            "player healing/effects/save/queue; next actor start-turn incomplete"
        } else {
            "player target commitment and skill rolls; effects/Timeline/next decision incomplete"
        }
        .into(),
        action: action.clone(),
        targets: results,
        raw_heal,
        healing,
        effect_rolls,
        damage_changes,
        effects,
        duration_changes,
        dot_changes,
        monster_turns,
        phase_after: next.context.phase,
        rng_message_count: next.rng.message_count() - state.rng.message_count(),
        rng: next.rng.take_records(),
        rules_after,
        battle_after,
        complete_decision,
        selected_seeds,
        trait_history_after: next.input_context.trait_history.clone(),
        partial_state: next,
        route_boundary,
        route_boundary_includes_automatic,
        reactions,
    }
}
