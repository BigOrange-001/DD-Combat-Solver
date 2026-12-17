//! Bounded search over independent original-game RNG timelines.
use crate::{
    action::{self, SkillAction, SkillSelection},
    battle_state::{ActorKey, BattleState, Side},
    capture004::Capture,
    combat_stats::Resolver,
    legal_actions::Verdict,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Recording;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU8,
    sync::Arc,
    time::{Duration, Instant},
};
mod history;
use history::History;
pub(crate) use view::safe_at_final_blow;
mod equivalence;
mod loot_priority;
pub(crate) mod supplies;
mod view;
use view::*;

pub enum SearchProgress {
    LootSearch,
    LootResults,
    ImprovedRoute(Json),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub reverse_courtyard: bool,
    pub reverse_targets: Option<BTreeSet<String>>,
    pub loot_preview: bool,
    pub prefer_blood: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loot_budget: Option<LootBudget>,
    // Old worker requests and replay settings may still contain this field.
    #[serde(rename = "courtyard_loot_tail", skip_serializing, deserialize_with = "ignore_legacy_loot_setting")]
    _legacy_loot_setting: (),
    #[serde(skip_serializing_if = "farm_segmented_search_is_default")]
    pub farm_segmented_search: bool,
    pub avoid_stall_reinforcements: bool,
    pub max_routes: usize,
    #[serde(deserialize_with = "read_search_width", skip_serializing_if = "default_width")]
    pub search_width: NonZeroU8,
    #[serde(deserialize_with = "read_search_seconds")]
    pub search_seconds: u64,
    #[serde(deserialize_with = "read_loot_seconds")]
    pub loot_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round_limit: Option<u32>,
    pub supply_policy: BTreeMap<String, SupplyPolicy>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub heirloom_priority: BTreeSet<Heirloom>,
}

/// Maximum extra cost relative to the lowest-loss safe finish, in whole units.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LootBudget {
    hp: u16,
    stress: u16,
    rounds: u16,
}

impl LootBudget {
    fn allows(self, hp_lost: i32, stress_added: i32, rounds_added: u32) -> bool {
        hp_lost <= i32::from(self.hp) * 10
            && stress_added <= i32::from(self.stress) * 10
            && rounds_added <= u32::from(self.rounds)
    }
}

#[test]
fn loot_budget_uses_independent_limits_and_tenths() {
    let b = LootBudget { hp: 3, stress: 4, rounds: 2 };
    assert!(b.allows(30, 40, 2));
    assert!(!b.allows(31, -50, 0));
    assert!(!b.allows(-80, 41, 0));
    assert!(!b.allows(0, 0, 3));
    assert!(serde_json::from_str::<Settings>("{}").unwrap().loot_budget.is_none());
}

fn ignore_legacy_loot_setting<'de, D: serde::Deserializer<'de>>(input: D) -> Result<(), D::Error> {
    serde::de::IgnoredAny::deserialize(input).map(drop)
}

// Preserve the existing plan format for searches at the default width.
fn default_width(width: &NonZeroU8) -> bool {
    *width == NonZeroU8::MIN
}

fn farm_segmented_search_is_default(enabled: &bool) -> bool {
    *enabled
}

fn read_search_width<'de, D: serde::Deserializer<'de>>(input: D) -> Result<NonZeroU8, D::Error> {
    let width = u8::deserialize(input)?;
    NonZeroU8::new(width)
        .filter(|n| n.get() <= 40)
        .ok_or_else(|| serde::de::Error::custom("搜索宽度须在 1 到 40 倍之间"))
}

fn read_loot_seconds<'de, D: serde::Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
    let seconds = u64::deserialize(input)?;
    (3..=30).contains(&seconds).then_some(seconds)
        .ok_or_else(|| serde::de::Error::custom("收尾战利品搜索时间须在 3 到 30 秒之间"))
}

fn read_search_seconds<'de, D: serde::Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
    let seconds = u64::deserialize(input)?;
    if (30..=300).contains(&seconds) {
        Ok(seconds)
    } else {
        Err(serde::de::Error::custom("搜索耗时上限须在 30 到 300 秒之间"))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SupplyPolicy {
    pub mode: SupplyMode,
    pub reserve: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SupplyMode {
    Auto,
    Never,
    Ask,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Heirloom {
    Bust,
    Crest,
    Deed,
    Portrait,
}
impl Heirloom {
    // Each full stack of an original heirloom is worth twelve points.
    fn value(self) -> i64 {
        match self {
            Self::Portrait => 4,
            Self::Deed | Self::Bust => 2,
            Self::Crest => 1,
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "bust" => Some(Self::Bust),
            "crest" => Some(Self::Crest),
            "deed" => Some(Self::Deed),
            "portrait" => Some(Self::Portrait),
            _ => None,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            loot_preview: false,
            prefer_blood: false,
            loot_budget: None,
            _legacy_loot_setting: (),
            farm_segmented_search: true,
            avoid_stall_reinforcements: false,
            max_routes: 3,
            search_width: NonZeroU8::MIN,
            search_seconds: 60,
            reverse_courtyard: false,
            reverse_targets: None,
            loot_seconds: 5,
            round_limit: None,
            supply_policy: BTreeMap::new(),
            heirloom_priority: BTreeSet::new(),
        }
    }
}

impl Settings {
    fn allows_round(&self, first: u32, round: u32) -> bool {
        self.round_limit.is_none_or(|limit| round.saturating_sub(first) < limit)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Choice {
    Skill(String, ActorKey, bool, bool),
    Move(ActorKey),
    Pass,
}
impl Choice {
    fn same_gesture(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Skill(id, target, keep, _),
                Self::Skill(other_id, other_target, other_keep, _),
            ) => (id, target, keep) == (other_id, other_target, other_keep),
            _ => self == other,
        }
    }
}
#[derive(Clone)]
struct Leg {
    safe_loot_start: bool,
    choice: Choice,
    actor: ActorKey,
    round: u32,
    cursor: u32,
    supplies: Box<[supplies::Supply]>,
    monster_targets: Box<[ActorKey]>,
    details: std::sync::OnceLock<Arc<LegDetails>>,
    move_destination: Option<u32>,
    optional_pass: bool,
    terminal: Option<Vec<TerminalHero>>,
    harm: Harm,
}
#[derive(Clone)]
struct LegDetails {
    steps: Vec<Json>,
    after: Arc<BattleState>,
    checkpoint: std::sync::OnceLock<ExecutionCheckpoint>,
}
impl LegDetails {
    // Shared prefixes survive intermediate publications and zero-work
    // continuations. Their immutable playback states have one exact digest.
    fn checkpoint(&self) -> &ExecutionCheckpoint {
        self.checkpoint.get_or_init(|| execution_checkpoint(&self.after))
    }
}
impl Leg {
    fn playback(&self) -> &LegDetails {
        self.details.get().expect("published route has been reconstructed")
    }
}
type Harm = (usize, usize, usize, usize, usize);
const SETUP_ROUNDS: u32 = 4;

#[derive(PartialEq, Eq)]
struct SetupTrial {
    round: u32,
    enemy_hp: i32,
    burden: i32,
    primary_hp: Option<i64>,
    phase_changes: usize,
}

impl SetupTrial {
    fn expired(&self, round: u32) -> bool {
        round.saturating_sub(self.round) >= SETUP_ROUNDS
    }
}

#[derive(Clone)]
struct Route {
    active: Option<Arc<BattleState>>,
    setup_trial: Option<Arc<SetupTrial>>,
    played_anchor: bool,
    loot_inventory: Option<Arc<loot_priority::Inventory>>,
    farm_boss_won: bool,
    summary: Summary,
    legs: History,
    doors: usize,
    deathblow_checks: usize,
    afflictions: usize,
    lasting: usize,
    ended: bool,
    reused: bool,
    continued_from: Option<usize>,
    stop: Option<String>,
    tail: Option<Tail>,
    skipped_finish: Option<(u32, i32)>,
    loot: Option<Loot>,
    loot_choice: bool,
    safe_loot_kill: bool,
}
#[derive(Clone, PartialEq, Eq)]
struct Tail {
    baseline: (i32, i32),
    round: u32,
    improved_rounds: u32,
}

impl Tail {
    fn new(summary: &Summary) -> Self {
        Self {
            baseline: (summary.stress(), summary.deficit()),
            round: summary.round,
            improved_rounds: 0,
        }
    }

    fn improves(&self, stress: i32, deficit: i32) -> bool {
        stress <= self.baseline.0
            && deficit <= self.baseline.1
            && (stress, deficit) != self.baseline
    }

    fn observe(&mut self, round: u32, stress: i32, deficit: i32) {
        if round > self.round {
            self.round = round;
            self.improved_rounds = if self.improves(stress, deficit) {
                self.improved_rounds + 1
            } else {
                0
            };
        }
    }
}

impl Route {
    fn state(&self) -> &Arc<BattleState> {
        self.active.as_ref().unwrap_or_else(|| &self.legs.last().unwrap().playback().after)
    }

    // A finished or stopped candidate will never expand again. Its ranking
    // fields stay available; only a selected route reconstructs this state.
    fn archived(mut self) -> Self {
        self.active = None;
        self
    }

    fn start(state: &BattleState, initial: &Summary, boss: bool, loot_preview: bool) -> Self {
        let mut state = state.clone();
        state.rng.set_recording(Recording::Search);
        state.route_loot = Some(loot_preview);
        state.input_context.farm_boss_search = crate::farm_wave::boss_search(&state);
        Self {
            active: Some(Arc::new(state)),
            setup_trial: None,
            played_anchor: false,
            loot_inventory: None,
            farm_boss_won: false,
            summary: initial.clone(),
            legs: History::default(),
            doors: 0,
            deathblow_checks: 0,
            afflictions: 0,
            lasting: 0,
            ended: false,
            reused: false,
            continued_from: None,
            stop: None,
            tail: (!boss && initial.enemies == 1).then(|| Tail::new(initial)),
            skipped_finish: None,
            loot: None,
            loot_choice: false,
            safe_loot_kill: false,
        }
    }

    fn harm(&self) -> Harm {
        (
            self.summary.dead(),
            self.lasting,
            self.doors,
            self.deathblow_checks,
            self.afflictions,
        )
    }
    fn added_risk_since(&self, parent: &Self) -> bool {
        self.doors > parent.doors || self.deathblow_checks > parent.deathblow_checks
            || self.afflictions > parent.afflictions
    }

    fn safe_ending(&self) -> bool {
        self.ended && self.stop.is_none() && self.harm() == (0, 0, 0, 0, 0)
            && self.summary.heroes.iter().all(|hero| !hero.door && !hero.affliction)
    }

    fn protect_setup(&mut self, primary_hp: Option<i64>) {
        if self.setup_trial.is_none() {
            self.setup_trial = Some(Arc::new(SetupTrial {
                round: self.summary.round, enemy_hp: self.summary.enemy_hp,
                burden: self.summary.battle_loss(), primary_hp,
                phase_changes: self.state().input_context.monster_death_class_changes,
            }));
        }
    }

    fn has_pass(&self) -> bool {
        self.legs.has_pass()
    }
    fn supply_count(&self) -> usize {
        self.legs.supply_count()
    }

    fn recovering(&self) -> bool {
        self.tail.as_ref().is_some_and(|t| {
            t.improved_rounds >= 2 && t.improves(self.summary.stress(), self.summary.deficit())
        })
    }

    fn finish_allowed(&self, loot_preview: bool) -> bool {
        let improved_finish = self.skipped_finish
            .is_some_and(|(_, loss)| self.summary.battle_loss() < loss);
        let delayed = self.skipped_finish.is_some_and(|(round, _)| self.summary.round > round);
        (!delayed && !self.has_pass()) || improved_finish
            || self.recovering() || (loot_preview && self.loot.is_some())
    }
}

struct Choices {
    actions: Vec<Choice>,
    skipped: Vec<String>,
    matrix: crate::legal_actions::QualificationMatrix,
}

fn choices(
    state: &BattleState,
    game: &GameData,
    initial: bool,
    allow_pass: bool,
) -> Result<Choices, String> {
    let current = state.current_actor()?;
    let matrix = crate::route_qualification::for_route_state(state, game)?;
    if initial && !matrix.ui_conditions.as_ref().is_some_and(|u| u.input_idle) {
        return Err("游戏界面当前无法确认可以操作".into());
    }
    let mut options = Vec::new();
    let mut skipped = BTreeSet::new();
    if state.steam_qualification.is_some() {
        skipped.extend(matrix.unavailable.iter().cloned());
    }
    for row in &matrix.skills {
        let skill = current.definition.skills.iter().find(|s| s.id == row.skill);
        let group = if let Some(skill) = skill {
            let steam = state.steam_qualification.is_some();
            let single_hostile = crate::action::supports_steam_random_attack(skill);
            let self_only = skill.target.friendly && skill.target.ranks.is_empty()
                && !skill.target.multi && skill.tactical.extra_targets_count == 0;
            let continues = steam && !skill.target.random && (single_hostile || self_only);
            if skill.target.random && !(steam && single_hostile)
                || skill.tactical.continue_turn && !continues
            {
                skipped.insert(format!("{}：随机目标或连续行动未覆盖", row.skill));
                continue;
            }
            skill.target.multi
        } else if row.skill == "move" {
            false
        } else {
            continue;
        };
        let unique = group
            || row
                .targets
                .iter()
                .filter(|t| t.side_matches && t.selectable != Verdict::Denied)
                .count()
                == 1;
        for target in &row.targets {
            match &target.selectable {
                Verdict::Allowed => {
                    if row.skill == "move" {
                        options.push(Choice::Move(target.target));
                    } else {
                        let retain = state.input_context.retained_skills.get(&current.key)
                            == Some(&row.skill);
                        // At Steam's targeting screen the current skill is
                        // ready to aim. Re-clicking it is not a required step.
                        if !retain || (state.steam_qualification.is_none() && state.context.phase != 30) {
                            options.push(Choice::Skill(
                                row.skill.clone(),
                                target.target,
                                false,
                                unique,
                            ));
                        }
                        if retain {
                            options.push(Choice::Skill(
                                row.skill.clone(),
                                target.target,
                                true,
                                unique,
                            ));
                        }
                    }
                    if group {
                        break;
                    }
                }
                Verdict::Unavailable(reason) if target.side_matches => {
                    skipped.insert(format!("{}：{reason}", row.skill));
                }
                _ => {}
            }
        }
    }
    let no_skill = !options.iter().any(|choice| matches!(choice, Choice::Skill(..)));
    if state.steam_qualification.is_some() && !no_skill {
        options.retain(|choice| !matches!(choice, Choice::Move(_)));
    }
    if allow_pass || (state.steam_qualification.is_some() && no_skill) {
        if matrix.pass_qualification.as_ref().is_some_and(|p| {
            p.allowed
                && (!initial || p.dispatch_certified)
                && p.performer == current.key
                && matches!(current.formation_mask, 1 | 2 | 4 | 8)
                && p.destination == Some(current.formation_mask.trailing_zeros() as i32)
        }) {
            options.push(Choice::Pass);
        } else if matrix.pass_qualification.is_none() {
            skipped.insert("跳过：缺少本回合的派发资格".into());
        }
    }
    Ok(Choices { actions: options, skipped: skipped.into_iter().collect(), matrix })
}

#[cfg(test)]
fn grow(
    route: &Route,
    choice: Choice,
    matrix: &crate::legal_actions::QualificationMatrix,
    game: &GameData,
    resolver: &Resolver<'_>,
    boss: bool,
    settings: &Settings,
    only_move_or_pass: bool,
    supplies: &[supplies::Supply],
) -> Result<Route, String> {
    grow_with_monster_targets(route, choice, matrix, game, resolver, boss, settings, only_move_or_pass, supplies, &[])
        .map_err(GrowError::reason)
}

enum GrowError {
    Refused(String),
    NeedsMonsterTarget(Vec<ActorKey>),
}

impl GrowError {
    fn reason(self) -> String {
        match self {
            Self::Refused(reason) => reason,
            Self::NeedsMonsterTarget(_) => "需要选择敌方技能的目标".into(),
        }
    }
}

impl From<String> for GrowError {
    fn from(reason: String) -> Self { Self::Refused(reason) }
}

impl From<&str> for GrowError {
    fn from(reason: &str) -> Self { Self::Refused(reason.into()) }
}

fn grow_with_monster_targets(
    route: &Route,
    choice: Choice,
    matrix: &crate::legal_actions::QualificationMatrix,
    game: &GameData,
    resolver: &Resolver<'_>,
    boss: bool,
    settings: &Settings,
    only_move_or_pass: bool,
    supplies: &[supplies::Supply],
    monster_targets: &[ActorKey],
) -> Result<Route, GrowError> {
    let prepared = prepare_supplies(route, game, supplies, true)?;
    grow_prepared(route, choice, matrix, game, resolver, boss, settings, only_move_or_pass,
        supplies, monster_targets, prepared.as_ref(), true, None)
}

struct PreparedSupplies {
    state: BattleState,
    steps: Vec<Json>,
}

fn prepare_supplies(route: &Route, game: &GameData, supplies: &[supplies::Supply], details: bool)
    -> Result<Option<PreparedSupplies>, String>
{
    if supplies.is_empty() { return Ok(None); }
    let mut state = route.state().as_ref().clone();
    let mut steps = Vec::new();
    for &supply in supplies {
        let actor = state.current_actor()?.clone();
        supply.apply(&mut state, game)?;
        if details {
            let target = unit_target(&state, &state, actor.key);
            let mut prefix = step(&actor, state.context.round, "item", supply.id(), vec![target]);
            prefix["free"] = json!(true);
            prefix["after_checkpoint"] = json!(view::execution_checkpoint(&state).playback);
            steps.push(prefix);
        }
    }
    Ok(Some(PreparedSupplies { state, steps }))
}

// Scoped to one parent, one set of supplies and one hero gesture. Capture
// before automatic settlement; a failed target request has already drawn RNG.
struct AutomaticFork {
    scheduler: BattleState,
    boundary: BattleState,
    move_destination: Option<u32>,
}

impl AutomaticFork {
    fn resume(&self, game: &GameData, targets: &[ActorKey])
        -> Result<(BattleState, Vec<crate::dots::Tick>, Option<String>), GrowError>
    {
        let with_targets = |start: &BattleState| {
            let mut state = start.clone();
            state.input_context.planned_monster_targets.extend(targets.iter().copied());
            state
        };
        let mut state = with_targets(&self.scheduler);
        let mut dots = Vec::new();
        match crate::advance::to_hero_with_policy(&mut state, game, &mut Vec::new(),
            &mut dots, &mut Vec::new(), true)
        {
            Ok(None) if self.move_destination.is_none() && crate::resolve::has_pending_resolves(&state) =>
                Ok((with_targets(&self.boundary), Vec::new(), Some("无法预测: pending resolve Timeline has not reached the next decision".into()))),
            Ok(Some(reason)) if self.move_destination.is_none() && reason == crate::stall::REINFORCEMENTS_DISABLED => Err(reason.into()),
            Ok(stop) => Ok((state, dots, stop)),
            Err(_) if !state.input_context.pending_monster_targets.is_empty() =>
                Err(GrowError::NeedsMonsterTarget(state.input_context.pending_monster_targets)),
            Err(reason) if reason == crate::stall::REINFORCEMENTS_DISABLED => Err(reason.into()),
            Err(reason) => Ok((with_targets(&self.boundary), Vec::new(), Some(reason))),
        }
    }
}

fn grow_prepared(
    route: &Route,
    choice: Choice,
    matrix: &crate::legal_actions::QualificationMatrix,
    game: &GameData,
    resolver: &Resolver<'_>,
    boss: bool,
    settings: &Settings,
    only_move_or_pass: bool,
    supplies: &[supplies::Supply],
    monster_targets: &[ActorKey],
    prepared: Option<&PreparedSupplies>,
    details: bool,
    mut fork: Option<&mut Option<AutomaticFork>>,
) -> Result<Route, GrowError> {
    let base = prepared.map_or(route.state().as_ref(), |p| &p.state);
    let targeted;
    let before = if monster_targets.is_empty() || fork.as_deref().is_some_and(Option::is_some) { base } else {
        let mut state = base.clone();
        state.input_context.planned_monster_targets.extend(monster_targets.iter().copied());
        targeted = state;
        &targeted
    };
    let mut steps = prepared.map_or_else(Vec::new, |p| p.steps.clone());
    let choice = match choice {
        Choice::Skill(id, target, _, unique) if !supplies.is_empty() => Choice::Skill(id, target, false, unique),
        choice => choice,
    };
    let current = before.current_actor()?;
    let round = before.context.round;
    let mut after;
    let mut first = Json::Null;
    let monsters;
    let dots;
    let mut stop = None;
    let mut incomplete_action = false;
    let mut move_destination = None;
    match (fork.as_deref().and_then(Option::as_ref), &choice) {
        (Some(saved), _) => {
            (after, dots, stop) = saved.resume(game, monster_targets)?;
            move_destination = saved.move_destination;
            monsters = Vec::new();
        }
        (None, Choice::Skill(id, target, keep, _)) => {
            let selection = if before.context.phase == 30 {
                if *keep { SkillSelection::TargetSelectedSkill } else { SkillSelection::SwitchSelectedSkill }
            } else if *keep {
                SkillSelection::KeepSelectedSkill
            } else if before.steam_qualification.is_some() && !route.legs.is_empty() {
                // At a simulated handoff an eligible retained skill has
                // already reached phase 30.
                SkillSelection::SelectSkill
            } else {
                crate::live_decision011::hero_selection(before, current.key, vec![id.clone()])?.1
            };
            let action = SkillAction {
                performer: current.key,
                skill: id.clone(),
                targets: vec![*target],
                selection,
            };
            let mut scheduler = None;
            let result = if fork.is_some() && monster_targets.is_empty() {
                action::execute_route_skill_checkpoint(before, game, &action, matrix, &mut scheduler)
            } else if !details {
                action::execute_search_skill(before, game, &action, matrix)
            } else {
                action::execute_route_skill(before, game, &action, matrix)
            };
            if !result.partial_state.input_context.pending_monster_targets.is_empty() {
                if let (Some(slot), Some(scheduler), Some(boundary)) =
                    (fork.take(), scheduler, result.route_boundary)
                {
                    *slot = Some(AutomaticFork { scheduler, boundary, move_destination: None });
                }
                return Err(GrowError::NeedsMonsterTarget(result.partial_state.input_context.pending_monster_targets));
            }
            if !result.complete_decision {
                let reason = result
                    .reason
                    .unwrap_or_else(|| "本行动未推进到下一决策点".into());
                if reason == crate::stall::REINFORCEMENTS_DISABLED {
                    return Err(reason.into());
                }
                after = match result.route_boundary {
                    Some(boundary) => boundary,
                    None if game.overlay.estimate_unmodeled
                        && (!result.damage_changes.is_empty() || !result.healing.is_empty() || !result.effects.is_empty()) => {
                        incomplete_action = true;
                        result.partial_state
                    }
                    None => return Err(reason.into()),
                };
                stop = Some(reason);
                if result.route_boundary_includes_automatic {
                    monsters = result.monster_turns;
                    dots = result.dot_changes;
                } else {
                    monsters = vec![];
                    dots = vec![];
                }
            } else {
                after = result.partial_state;
                monsters = result.monster_turns;
                dots = result.dot_changes;
            }
            if details {
                first = step(
                    current,
                    round,
                    "skill",
                    id,
                    skill_targets(
                        before,
                        &after,
                        *target,
                        &result.targets,
                        &result.damage_changes,
                        &result.healing,
                        &result.effects,
                    ),
                );
                first["aim"] = unit_target(before, &after, *target);
                if let Some(seeds) = result.selected_seeds {
                    first["selected_seeds"] = json!(seeds);
                }
            }
        }
        (None, Choice::Move(_) | Choice::Pass) => {
            after = before.clone();
            let destination = match choice {
                Choice::Move(key) => slot(actor(before, key).ok_or("换位目标已离场")?) - 1,
                _ => slot(current) - 1,
            };
            move_destination = Some(destination);
            let kind = crate::live_decision011::move_or_pass(&mut after, game, destination)?;
            let refused = matches!(after.context.phase, 29 | 30);
            let mut durations = Vec::new();
            let mut dot_changes = Vec::new();
            let mut monster_turns = Vec::new();
            let boundary = after.clone();
            let pass_target = if details && choice == Choice::Pass {
                let mut target = unit_target(before, &boundary, current.key);
                if let Some(survivor) = actor(&boundary, current.key) {
                    let stress = boundary.properties.float(&survivor.document, &format!("{}/m_Stress", survivor.path))?
                        - before.properties.float(&current.document, &format!("{}/m_Stress", current.path))?;
                    target["stress"] = json!(number(stress));
                } else {
                    target["killed"] = json!(true);
                }
                Some(target)
            } else {
                None
            };
            if !refused {
                match crate::advance::to_hero_with_policy(
                    &mut after,
                    game,
                    &mut durations,
                    &mut dot_changes,
                    &mut monster_turns,
                    true,
                ) {
                    Ok(Some(reason)) => stop = Some(reason),
                    Ok(None) => {}
                    Err(reason) => {
                        if !after.input_context.pending_monster_targets.is_empty() {
                            if monster_targets.is_empty() && let Some(slot) = fork.take() {
                                *slot = Some(AutomaticFork { scheduler: boundary.clone(), boundary, move_destination });
                            }
                            return Err(GrowError::NeedsMonsterTarget(after.input_context.pending_monster_targets));
                        }
                        if reason == crate::stall::REINFORCEMENTS_DISABLED {
                            return Err(reason.into());
                        }
                        after = boundary;
                        stop = Some(reason);
                        dot_changes.clear();
                        monster_turns.clear();
                    }
                }
            }
            if details {
                let targets = match choice {
                    Choice::Move(key) => vec![unit_target(before, &after, key)],
                    _ => pass_target.into_iter().collect(),
                };
                first = step(current, round, kind, kind, targets);
            }
            monsters = monster_turns;
            dots = dot_changes;
        }
    }
    if details && incomplete_action {
        first["preview_only"] = json!(true);
    }
    if details { steps.push(first); }
    if stop.is_none() && !after.input_context.planned_monster_targets.is_empty() {
        return Err("路线包含当前局面未触发的额外目标选择".into());
    }
    if details {
        steps.extend(automatic_steps(before, &after, &monsters, &dots, &route.summary));
    }
    let teleported = after.input_context.combat_teleport_destination.is_some();
    let ended = (after.context.phase == 0 || crate::farm_wave::boss_search_defeated(&after))
        && !after.party.heroes.is_empty() && !teleported && !incomplete_action;
    if teleported {
        stop = Some("队伍被敌方传送，未赢得当前战斗".into());
    } else if after.context.phase == 0 && after.party.heroes.is_empty() {
        stop = Some("全队阵亡".into());
    }
    let summary = summary(&after, resolver, Some(&route.summary))?;
    let fallen = summary.dead() > route.summary.dead();
    let stop_on_death = fallen && after.steam_qualification.is_none();
    if !ended
        && stop.is_none()
        && !stop_on_death
        && (!(after.context.phase == 29 || after.context.phase == 30 && after.steam_qualification.is_some())
            || after.current_actor()?.key.side != Side::Heroes)
    {
        return Err("下一局面不在已支持的英雄阶段".into());
    }
    let deathblow_checks = route.deathblow_checks + after.input_context.deathblow_checks
        .saturating_sub(before.input_context.deathblow_checks);
    let mut next = Route {
        farm_boss_won: crate::farm_wave::boss_search_defeated(&after),
        safe_loot_kill: after.safe_final_blow && !after.input_context.loot_harm_seen,
        active: Some(Arc::new(after)),
        setup_trial: route.setup_trial.clone(),
        played_anchor: route.played_anchor,
        loot_inventory: route.loot_inventory.clone(),
        summary,
        stop,
        ended: ended && !stop_on_death,
        legs: route.legs.clone(),
        doors: route.doors,
        deathblow_checks,
        afflictions: route.afflictions,
        lasting: route.lasting,
        reused: route.reused,
        continued_from: route.continued_from,
        tail: route.tail.clone(),
        skipped_finish: route.skipped_finish,
        loot: route.loot.clone(),
        loot_choice: route.loot_choice,
    };
    for h in &next.summary.heroes {
        if let Some(old) = route.summary.heroes.iter().find(|o| o.key == h.key) {
            next.doors += usize::from(
                h.door && !old.door
                    || dots
                        .iter()
                        .any(|d| d.actor == h.key && d.hp_before > 0.0 && d.hp_after == 0.0)
                    || (!old.lasting.contains("visited_deaths_door")
                        && h.lasting.contains("visited_deaths_door")),
            );
            next.afflictions += usize::from(h.affliction && !old.affliction);
            next.lasting += h.lasting.difference(&old.lasting).count();
        }
    }
    if stop_on_death {
        next.stop = Some("英雄阵亡，暂停这条路线".into());
    }
    if !boss && !ended && next.summary.enemies == 1 && next.harm() == route.harm() {
        let t = next.tail.get_or_insert_with(|| Tail::new(&next.summary));
        t.observe(
            next.summary.round,
            next.summary.stress(),
            next.summary.deficit(),
        );
    } else if !ended || next.harm() != route.harm() {
        next.tail = None;
    }
    if next.ended && next.state().context.phase == 0 && settings.loot_preview && next.state().route_loot_error.is_none() {
        next.loot = loot(next.state()).ok();
        if next.loot.is_some() {
            next.loot_inventory = Some(Arc::new(loot_priority::Inventory::capture(next.state())));
        }
    }
    next.legs.push(Arc::new(Leg {
        safe_loot_start: route.summary.loot_safe && !before.input_context.loot_harm_seen && route.harm() == (0, 0, 0, 0, 0),
        actor: current.key,
        round,
        cursor: before.context.cursor,
        supplies: supplies.into(),
        monster_targets: monster_targets.into(),
        details: if details {
            std::sync::OnceLock::from(Arc::new(LegDetails {
                steps, after: Arc::clone(next.state()), checkpoint: Default::default(),
            }))
        } else { Default::default() },
        move_destination,
        optional_pass: matches!(&choice, Choice::Pass)
            && (before.steam_qualification.is_none() || !only_move_or_pass),
        choice,
        terminal: next
            .ended
            .then(|| terminal_party(next.state()))
            .transpose()?,
        harm: next.harm(),
    }));
    Ok(next)
}

#[derive(Clone, Copy)]
struct PruningRng(u64);
impl PruningRng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn sample(&mut self) -> f64 {
        ((self.next() >> 11) + 1) as f64 / ((1u64 << 53) + 1) as f64
    }
}
fn rank(route: &Route) -> (Harm, i32, usize, i64, u32, usize) {
    (
        route.harm(),
        route.summary.battle_loss(),
        route.supply_count(),
        route.summary.remaining_dot_tenths(),
        route.summary.round,
        route.legs.len(),
    )
}
fn shape(route: &Route) -> (Option<&Choice>, usize, i32, Vec<i32>) {
    (
        route.legs.first().map(|l| &l.choice),
        route.summary.enemies,
        route.summary.enemy_hp / 70,
        route.summary.health().into_iter().map(|v| v / 100).collect(),
    )
}
fn retain(
    frontier: Vec<Route>,
    width: usize,
    keep_leading: bool,
    preserve_opening: bool,
    preserve_delayed: bool,
    boss_pressure: bool,
    track_setups: bool,
    rng: &mut PruningRng,
) -> Vec<Route> {
    if width == 0 { return Vec::new(); }
    if frontier.len() <= width {
        return frontier;
    }
    // The lottery only needs indices. Leave full battle states in their
    // original slots until all ordinary and reserved winners are known.
    let mut order: Vec<_> = (0..frontier.len()).collect();
    order.sort_by_cached_key(|&index| {
        let r = &frontier[index];
        (
            r.harm(),
            r.summary.teleport_threat,
            r.supply_count(),
            std::cmp::Reverse(r.state().input_context.monster_death_class_changes),
            r.summary.enemies,
            r.summary.enemy_hp,
            r.summary.battle_loss(),
            r.summary.health(),
        )
    });
    let route = |i: usize| &frontier[order[i]];
    let leading_harm = route(0).harm();
    let lower_half = frontier.len() / 2;
    let mut counts = Vec::new();
    let mut groups = BTreeMap::new();
    let mut tickets = Vec::with_capacity(order.len());
    for &index in &order {
        let group = *groups.entry(shape(&frontier[index])).or_insert_with(|| {
            counts.push(0usize);
            counts.len() - 1
        });
        counts[group] += 1;
        tickets.push((0.0, group));
    }
    for (i, (ticket, index)) in tickets.iter_mut().enumerate() {
        let weight = (1.0 + 3.0 / (1.0 + i as f64 / width as f64)) / counts[*index] as f64;
        *ticket = -rng.sample().ln() / weight;
        *index = i;
    }
    // Keep the best enemy-reduction path and the safest teleport path.
    if keep_leading {
        tickets[0].0 = f64::NEG_INFINITY;
    }
    if frontier.iter().any(|r| r.summary.teleport_threat.0 != 0)
        && let Some((ticket, _)) = tickets.iter_mut().min_by_key(|(_, i)| {
            let r = route(*i);
            (r.summary.teleport_threat, r.harm(), *i)
        })
    {
        *ticket = f64::NEG_INFINITY;
    }
    // Explicit rank tie-break reproduces the original stable sort, including
    // the case where both protected paths receive negative infinity.
    tickets.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut reserved = Vec::new();
    if preserve_delayed && width >= 8 {
        let mut openings = BTreeSet::new();
        let diversity = |i| {
            let r = route(i);
            let leg = if preserve_opening { r.legs.first() } else { r.legs.last() }?;
            Some((leg.actor, &leg.choice))
        };
        let protected = tickets.iter().enumerate()
            .filter(|(_, (ticket, i))| ticket.is_finite() && route(*i).harm() == leading_harm)
            .min_by_key(|(_, (_, i))| (route(*i).summary.battle_loss(), *i))
            .map(|(position, _)| position);
        if let Some(position) = protected {
            let (_, i) = tickets.remove(position);
            if let Some(key) = diversity(i) { openings.insert(key); }
            reserved.push((i, false));
        }
        tickets.retain(|&(_, i)| {
            if reserved.len() < width / 4 && i >= lower_half && route(i).harm() == leading_harm
                && diversity(i).is_some_and(|key| openings.insert(key))
            {
                reserved.push((i, track_setups));
                return false;
            }
            true
        });
    }
    if boss_pressure {
        // Keep some paths that press the actual Farm boss even when they
        // leave more summoned enemies alive. Preserve their lottery order.
        let mut pressure: Vec<_> = tickets.iter().filter_map(|&(ticket, i)| {
            let r = route(i);
            (ticket.is_finite() && r.harm() == leading_harm && r.summary.farm_boss_progress.is_some())
                .then_some(i)
        }).collect();
        if let Some(least_progress) = pressure.iter().map(|&i| route(i).summary.farm_boss_progress).max() {
            pressure.sort_by_cached_key(|&i| {
                (route(i).summary.farm_boss_progress, route(i).summary.battle_loss(), i)
            });
            let mut openings = BTreeSet::new();
            let favored = pressure.into_iter().take_while(|&i| {
                route(i).summary.farm_boss_progress < least_progress
            }).filter(|&i| {
                let r = route(i);
                openings.insert((r.legs.first().map(|leg| &leg.choice), r.legs.last().map(|leg| &leg.choice)))
            }).take(width / 4).collect::<BTreeSet<_>>();
            reserved.extend(tickets.extract_if(.., |(_, i)| favored.contains(i)).map(|(_, i)| (i, false)));
        }
    }
    let mut slots: Vec<_> = frontier.into_iter().map(Some).collect();
    let result = tickets.into_iter().take(width - reserved.len()).map(|(_, i)| (i, false))
        .chain(reserved).map(|(i, protect)| {
            let mut selected = slots[order[i]].take().expect("unique lottery winner");
            if protect { selected.protect_setup(None); }
            selected
        }).collect();
    session::discard_after(&mut slots, 0);
    result
}

fn save_partial(partial: &mut Vec<Route>, mut route: Route, reason: &str) {
    if !route.legs.is_empty() && !route.has_pass() && route.skipped_finish.is_none() {
        route.stop = Some(reason.into());
        partial.push(route.archived());
    }
}

pub(crate) mod session;
pub use session::{ObservedItem, ObservedMove, ObservedSkill, Session, TerminalEvidence};
