use super::*;
use sha2::{Digest, Sha256};
use std::borrow::Cow;

mod expansion;
pub(super) use expansion::discard_after;
mod long_fight;
use expansion::{MEMORY_LIMIT_REASON, MemoryBudget, Search};

#[derive(PartialEq, Eq)]
struct Outcome<'a> {
    harm: Harm,
    time: (u32, usize),
    supplies: usize,
    heroes: BTreeMap<ActorKey, (i32, i32, i64, &'a BTreeSet<String>)>,
    loot: Option<Cow<'a, Loot>>,
}

impl<'a> Outcome<'a> {
    fn of(route: &'a Route) -> Self {
        Self {
            harm: route.harm(),
            time: (route.summary.round, route.legs.len()),
            supplies: route.supply_count(),
            heroes: route
                .summary
                .heroes
                .iter()
                .map(|h| (h.key, (h.hp_tenths, h.stress, h.remaining_dot_tenths, &h.lasting)))
                .collect(),
            loot: route.loot.as_ref().map(|loot|
                newly_earned_loot(loot, &route.loot_inventory.as_ref().unwrap().transferred)),
        }
    }

    fn no_worse_than(&self, other: &Self) -> bool {
        self.harm == other.harm
            && self.time <= other.time
            && self.supplies <= other.supplies
            && self.heroes.len() == other.heroes.len()
            && other.heroes.iter().all(|(key, (hp, stress, dot, lasting))| {
                self.heroes
                    .get(key)
                    .is_some_and(|(own_hp, own_stress, own_dot, own_lasting)| {
                        own_hp >= hp && own_stress <= stress && own_dot <= dot && own_lasting.is_subset(lasting)
                    })
            })
            && match (self.loot.as_deref(), other.loot.as_deref()) {
                (Some(own), Some(other)) => other
                    .iter()
                    .all(|(item, amount)| own.get(item).copied().unwrap_or_default() >= *amount),
                (None, None) => true,
                _ => false,
            }
    }
}

fn completed_order<'a>(
    routes: impl IntoIterator<Item = &'a Route>, loot_ordered: bool,
) -> Vec<usize> {
    let outcomes = routes.into_iter().map(Outcome::of).collect::<Vec<_>>();
    let frontier = outcomes
        .iter()
        .enumerate()
        .filter_map(|(i, outcome)| {
            let dominated = outcomes.iter().enumerate().any(|(j, other)| {
                j != i && other.no_worse_than(outcome) && (j < i || other != outcome)
            });
            (!dominated).then_some(i)
        })
        .collect::<Vec<_>>();

    if loot_ordered {
        return frontier;
    }
    let Some(&safest) = frontier.first() else {
        return frontier;
    };
    let base = &outcomes[safest];
    let peers = frontier
        .iter()
        .copied()
        .skip(1)
        .filter(|&i| outcomes[i].harm == base.harm);
    let different_loot = |i: usize| outcomes[i].loot.is_some() && outcomes[i].loot != base.loot;
    let fastest = peers
        .clone()
        .filter(|&i| outcomes[i].time < base.time)
        .min_by_key(|&i| (outcomes[i].time, !different_loot(i)));
    let loot = peers
        .into_iter()
        .find(|&i| Some(i) != fastest && different_loot(i) && base.loot.is_some());

    let mut ordered = vec![safest];
    ordered.extend(fastest);
    if !fastest.is_some_and(different_loot) {
        ordered.extend(loot);
    }
    ordered.extend(frontier.into_iter().filter(|&i| {
        i != safest
            && Some(i) != fastest
            && (fastest.is_some_and(different_loot) || Some(i) != loot)
    }));
    ordered
}

const LOOT_HP_TOLERANCE: i32 = 100;
const LOOT_STRESS_TOLERANCE: i32 = 150;

fn safe_loot_finish(route: &Route) -> bool {
    route.safe_ending() && route.safe_loot_kill && route.loot.is_some() && route.summary.loot_safe
}

// A known winning suffix of at most three hero decisions proves the fight can end here.
fn loot_prefix(route: &Route) -> Option<usize> {
    let start = route.legs.len().saturating_sub(3);
    (start..route.legs.len()).find(|&i| route.legs.prefix(i + 1).last().is_some_and(|leg| leg.safe_loot_start))
}

fn ready_to_lock(route: &Route) -> bool {
    safe_loot_finish(route) && loot_prefix(route).is_some()
}

fn eligible_loot_route(route: &Route) -> bool {
    route.loot.is_some()
        && route.harm() == (0, 0, 0, 0, 0)
        && route.summary.remaining_dot_tenths() == 0
        && route.summary.heroes.iter().all(|hero| !hero.door)
}

fn fully_recovered_loot(route: &Route, initial: &Summary) -> bool {
    if !eligible_loot_route(route) || route.supply_count() != 0 || route.summary.exposed()
        || initial.heroes.is_empty() || route.summary.heroes.len() != initial.heroes.len() {
        return false;
    }
    initial.heroes.iter().all(|before| route.summary.heroes.iter()
        .find(|after| after.key == before.key)
        .is_some_and(|after| after.stress == 0 && before.view.hp_max.zip(after.view.hp_max)
            .is_some_and(|(start, end)| f64::from(after.hp_tenths) >= (start.max(end) * 10.0).round())))
}

fn preserves_reference(route: &Route, reference: &Route, loot_preview: bool) -> bool {
    let a = route.harm();
    let b = reference.harm();
    if a.0 > b.0 || a.1 > b.1 || a.2 > b.2 || a.3 > b.3 || a.4 > b.4
        || route.supply_count() > reference.supply_count() || !route.summary.preserves_heroes(&reference.summary) {
        return false;
    }
    if !loot_preview { return true; }
    Outcome::of(route).loot.as_deref().zip(Outcome::of(reference).loot.as_deref())
        .is_some_and(|(own, old)| old.iter().all(|(item, amount)| own.get(item).copied().unwrap_or(0) >= *amount))
}

fn order_by_loot_bands(
    order: &mut [usize],
    routes: &[Route],
    score: impl Fn(&Route) -> Option<loot_priority::Score>,
) -> usize {
    let mut first_band = 0;
    let mut start = 0;
    while start < order.len() {
        let first = &routes[order[start]];
        if !eligible_loot_route(first) {
            start += 1;
            continue;
        }
        let (mut low_hp, mut high_hp) = (first.summary.hp(), first.summary.hp());
        let (mut low_stress, mut high_stress) = (first.summary.stress(), first.summary.stress());
        let mut end = start + 1;
        while let Some(candidate) = order.get(end).map(|&index| &routes[index]) {
            let hp = candidate.summary.hp();
            let stress = candidate.summary.stress();
            if !eligible_loot_route(candidate)
                || high_hp.max(hp) - low_hp.min(hp) > LOOT_HP_TOLERANCE
                || high_stress.max(stress) - low_stress.min(stress) > LOOT_STRESS_TOLERANCE
            {
                break;
            }
            (low_hp, high_hp) = (low_hp.min(hp), high_hp.max(hp));
            (low_stress, high_stress) = (low_stress.min(stress), high_stress.max(stress));
            end += 1;
        }
        order[start..end].sort_by_cached_key(|&index| std::cmp::Reverse(score(&routes[index])));
        if start == 0 {
            first_band = end;
        }
        start = end;
    }
    first_band
}

fn route_tags(route: &Route, safest: &Route, index: usize) -> Vec<&'static str> {
    if !route.ended {
        return vec![];
    }
    if index == 0 {
        return vec!["safest"];
    }
    let mut tags = Vec::new();
    if (route.summary.round, route.legs.len()) < (safest.summary.round, safest.legs.len()) {
        tags.push("faster");
    }
    if let (Some(own), Some(first)) = (&route.loot, &safest.loot)
        && newly_earned_loot(own, &route.loot_inventory.as_ref().unwrap().transferred)
            != newly_earned_loot(first, &safest.loot_inventory.as_ref().unwrap().transferred)
    {
        tags.push("loot_tradeoff");
    }
    tags
}

fn route_rank_reason(
    route: &Route,
    first: &Route,
    score: Option<loot_priority::Score>,
    first_score: Option<loot_priority::Score>,
) -> &'static str {
    if !route.ended && first.ended {
        return "首选已算到战斗结束";
    }
    let harm = route.harm();
    let first_harm = first.harm();
    for (value, best, reason) in [
        (harm.0, first_harm.0, "首选阵亡更少"),
        (harm.1, first_harm.1, "首选新增长期损伤更少"),
        (harm.2, first_harm.2, "首选进入死门更少"),
        (harm.3, first_harm.3, "首选死门检定更少"),
        (harm.4, first_harm.4, "首选触发折磨更少"),
    ] {
        if value != best {
            return reason;
        }
    }
    if route.summary.battle_loss() != first.summary.battle_loss() {
        return "首选的掉血与压力合计更少";
    }
    if route.supply_count() != first.supply_count() {
        return "战损相同，首选消耗的补给更少";
    }
    if score.map_or(0, |s| s.premium) != first_score.map_or(0, |s| s.premium) {
        return "战损相同，首选高价值饰品更好";
    }
    if route.summary.remaining_dot_tenths() != first.summary.remaining_dot_tenths() {
        return "战损相同，首选剩余持续伤害更少";
    }
    if score.map_or(0, |s| s.blood) != first_score.map_or(0, |s| s.blood) {
        return "战损相同，首选能带走更多血酿";
    }
    if score.map_or(0, |s| s.preferred_heirlooms) != first_score.map_or(0, |s| s.preferred_heirlooms) {
        return "战损相同，首选能带走的已勾选祖产价值更高";
    }
    if score != first_score {
        return "战损相同，首选换装背包后能带走的战利品价值更高";
    }
    if (route.summary.round, route.legs.len()) > (first.summary.round, first.legs.len()) {
        return "战损相同，首选更快结束";
    }
    "排序指标与首选相同"
}

fn loot_band_rank_reason(score: Option<loot_priority::Score>, first: Option<loot_priority::Score>) -> &'static str {
    if score.map(|s| s.premium) != first.map(|s| s.premium) {
        "战损在容差内，首选高价值饰品更好"
    } else if score.map(|s| s.blood) != first.map(|s| s.blood) {
        "战损在容差内，首选能带走更多血酿"
    } else if score.map(|s| s.preferred_heirlooms) != first.map(|s| s.preferred_heirlooms) {
        "战损在容差内，首选能带走的已勾选祖产价值更高"
    } else if score != first {
        "战损在容差内，首选换装背包后能带走的战利品价值更高"
    } else {
        "战损在容差内，战利品优先级相同"
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedMove {
    from_probe: u32,
    round: u32,
    cursor: u32,
    actor_guid: u32,
    destination: u32,
    pass: bool,
}
impl ObservedMove {
    fn matches(&self, choice: &Choice, destination: Option<u32>) -> bool {
        destination == Some(self.destination) && (*choice == Choice::Pass) == self.pass
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedSkill {
    from_probe: u32,
    round: u32,
    cursor: u32,
    actor_guid: u32,
    skill: String,
    target_guid: u32,
    target_hero: bool,
}
impl ObservedSkill {
    fn matches(&self, choice: &Choice) -> bool {
        let side = if self.target_hero {
            Side::Heroes
        } else {
            Side::Monsters
        };
        matches!(choice, Choice::Skill(id, target, _, _)
            if *id == self.skill && target.guid == self.target_guid && target.side == side)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedItem {
    from_probe: u32,
    round: u32,
    cursor: u32,
    actor_guid: u32,
    target_guid: u32,
    item: String,
}

impl ObservedItem {
    fn matches(&self, leg: &Leg, previous_probe: u32) -> bool {
        self.from_probe == previous_probe
            && self.actor_guid == leg.actor.guid
            && self.round == leg.round
            && self.cursor == leg.cursor
            && self.target_guid != 0
            && !self.item.is_empty()
            && self.item.len() <= 64
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalEvidence {
    pub parent_pid: u32,
    pub process_birth: u64,
    from_probe: u32,
    heroes: Vec<TerminalHero>,
    loot: Option<Vec<ObservedLoot>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservedLoot {
    kind: String,
    item: String,
    amount: i32,
}

fn terminal_loot(rows: &[ObservedLoot]) -> Option<Loot> {
    if rows.len() > 256 {
        return None;
    }
    let mut items = Loot::new();
    for row in rows {
        if row.kind.is_empty() || row.kind.len() > 64 || row.item.len() > 64 || row.amount <= 0 {
            return None;
        }
        *items
            .entry((row.kind.clone(), row.item.clone()))
            .or_default() += i64::from(row.amount);
    }
    Some(items)
}

fn loot_difference(expected: &Loot, actual: &Loot) -> Option<String> {
    expected.keys().chain(actual.keys()).find_map(|key| {
        let predicted = expected.get(key).copied().unwrap_or_default();
        let observed = actual.get(key).copied().unwrap_or_default();
        (predicted != observed).then(|| {
            let (kind, id) = key;
            let item = if id.is_empty() { kind } else { id };
            format!("掉落 {item}（预计 {predicted}，实机 {observed}）")
        })
    })
}

#[derive(Default)]
pub struct Session {
    pending: Option<Prior>,
    published: Option<Prior>,
    #[cfg(any(test, feature = "long-combat-benchmark"))]
    benchmark_seed: Option<PruningRng>,
    #[cfg(feature = "long-combat-benchmark")]
    frozen_search_policy: bool,
}
struct Prior {
    trinket_ownership: Option<BTreeMap<u32, u32>>,
    identity: crate::preview006::DecisionIdentity,
    routes: Vec<Route>,
    selected_rank: Option<usize>,
    settings: Settings,
    root: Arc<Json>,
    source_root: u64,
}
// Protect the existing candidates, then spend the remaining shared budget on a
// wider search. Late layers carry fewer siblings so long battles can advance.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scale {
    Classic,
    Farm(NonZeroU8),
    Extended(NonZeroU8),
}

impl Scale {
    fn is_farm(self) -> bool {
        matches!(self, Self::Farm(_))
    }

    fn depth(self, recovery: bool) -> usize {
        match (self, recovery) {
            (Self::Classic | Self::Farm(_), false) => 24,
            (Self::Classic | Self::Farm(_), true) => 38,
            (_, false) => 64,
            (_, true) => 96,
        }
    }

    fn width(self, depth: usize, seeking_first_win: bool) -> usize {
        match self {
            Self::Classic if seeking_first_win => 16,
            Self::Classic if depth <= 4 => 45,
            Self::Classic => 24,
            Self::Farm(multiplier) => Self::Classic.width(depth, seeking_first_win) * usize::from(multiplier.get()),
            Self::Extended(multiplier) => {
                let base = match depth {
                    41.. => 16,
                    25.. => 24,
                    0..=4 if !seeking_first_win => 64,
                    _ if seeking_first_win => 32,
                    _ => 40,
                };
                base * usize::from(multiplier.get())
            }
        }
    }

    fn recovery_width(self, only_recovery: bool) -> usize {
        match self {
            Self::Classic => if only_recovery { 7 } else { 3 },
            Self::Farm(multiplier) => Self::Classic.recovery_width(only_recovery) * usize::from(multiplier.get()),
            Self::Extended(multiplier) => {
                let base = if only_recovery { 10 } else { 5 };
                base * usize::from(multiplier.get())
            }
        }
    }
}

pub(crate) fn is_boss(state: &BattleState, game: &GameData) -> bool {
    state.actors.iter().any(|actor| {
        actor.key.side == Side::Monsters
            && actor.hero.is_none()
            && !actor.is_corpse()
            && (actor.definition.mechanics.boss.tags.iter().any(|tag| tag == "boss")
                // Darkest Dungeon 2/3's authored miniboss formations use
                // untagged Templars. WaveLogic's native tag test is separate.
                || matches!(actor.class.as_str(), "templar_melee_mb_D" | "templar_ranged_mb_D"
                    | "templar_melee_D" | "templar_ranged_D")
                || actor.definition.mechanics.boss.death.transform_instead
                || actor.definition.mechanics.boss.death.carry_min.is_some()
                || actor.definition.skills.iter().any(|skill| skill.tactical.boss.user_selected)
                || game.monster_document(&actor.class).is_err())
    })
}

pub(crate) fn has_teleport_threat(state: &BattleState, game: &GameData) -> bool {
    state.actors.iter().any(|actor| {
        actor.key.side == Side::Monsters && actor.definition.skills.iter().any(|skill| {
            skill.tactical.boss.teleport || skill.effects.iter().any(|effect| {
                game.effect_source(&effect.name).is_ok_and(|raw| {
                    raw.param("summon_monsters").is_some_and(|classes| classes.values.iter().any(|class| {
                        crate::prepared_data::monster(game, &class.text).is_ok_and(|definition| {
                            definition.skills.iter().any(|skill| skill.tactical.boss.teleport)
                        })
                    }))
                })
            })
        })
    })
}

fn add_farm_outcome(row: &mut Json, route: &Route) {
    if route.ended && crate::farm_wave::boss_search_defeated(route.state())
        && let Some(scope) = &route.state().input_context.farm_boss_search
    {
        row["farm_boss_defeated"] = json!(true);
        row["farm_boss_guids"] = json!(scope.target_guids().collect::<Vec<_>>());
    }
    if let (Some(wave), Some(heroes)) = (crate::farm_wave::checkpoint(route.state()),
        route.legs.last().and_then(|leg| leg.terminal.as_ref()))
        && route.state().context.phase == 0
    {
        row["farm_terminal"] = json!({"heroes":heroes, "kills":wave["kills"]["Uint32"],
            "area_kills":wave["area_kills"]["Uint32"],"complete":wave["completed"],
            "waves_completed":wave["waves"],
            "rng":route.state().rng.snapshot()});
    }
}

impl Session {
    pub fn verify_playback_checkpoint(capture: &Capture, expected: &[String]) -> Option<Json> {
        let actual = Self::playback_checkpoint(capture)?;
        expected.iter().any(|value| actual["battle"]["checkpoint"] == value.as_str()).then_some(actual)
    }

    pub fn playback_checkpoint(capture: &Capture) -> Option<Json> {
        let state = &capture.state;
        let actor = state.current_actor().ok()?;
        let checkpoint = super::view::execution_checkpoint(state);
        Some(json!({"battle": {
            "round": state.context.round, "cursor": state.context.cursor, "actor_guid": actor.key.guid,
            "checkpoint": checkpoint.playback, "exact_checkpoint": checkpoint.exact,
            "checkpoint_details": checkpoint.details,
        }}))
    }

    /// Reconcile a miss by simulating the one already-chosen operation. Both
    /// the interval output and its full endpoint must agree with the route.
    pub fn replay_playback_interval(capture: &Capture, expected: &Json, settings: &Settings) -> Result<Json, String> {
        let state = &capture.state;
        let game = &capture.game;
        let step = expected["steps"].as_array().and_then(|steps| steps.first())
            .ok_or("所选路线缺少下一步操作")?;
        let id = step["id"].as_str().ok_or("所选操作没有编号")?;
        let kind = step["kind"].as_str().ok_or("所选操作没有类型")?;
        let mut proof = Self::playback_checkpoint(capture).ok_or("没有可核对的英雄行动点")?;
        let outcome = if kind == "item" {
            let supply = supplies::forced_supply(id)
                .filter(|supply| supply.available(state, game, settings))
                .ok_or("所选补给当前不可用")?;
            let mut after = state.clone();
            supply.apply(&mut after, game)?;
            view::playback_hash(&after)
        } else {
            let target = if kind == "skill" { &step["aim"] } else { &step["targets"][0] };
            let same_target = |key: &ActorKey| {
                target["guid"] == key.guid && target["side"] == if key.side == Side::Heroes { "hero" } else { "enemy" }
            };
            let available = choices(state, game, true, true)?;
            let choice = available.actions.into_iter().find(|choice| match choice {
                Choice::Skill(skill, key, ..) => kind == "skill" && skill == id && same_target(key),
                Choice::Move(key) => kind == "move" && same_target(key),
                Choice::Pass => kind == "pass",
            }).ok_or("实机当前无法执行所选路线的下一步")?;
            let resolver = Resolver::new(game)?;
            let initial = summary(state, &resolver, None)?;
            let boss = is_boss(state, game) || has_teleport_threat(state, game);
            let mut route = Route::start(state, &initial, boss, settings.loot_preview);
            Arc::make_mut(route.active.as_mut().unwrap()).avoid_stall_reinforcements = settings.avoid_stall_reinforcements;
            let keep_selected = matches!(&choice, Choice::Skill(_, _, true, _));
            let monster_targets = expected["steps"].as_array().into_iter().flatten()
                .filter_map(|step| step.get("player_target_guid"))
                .map(|guid| guid.as_u64().and_then(|guid| u32::try_from(guid).ok())
                    .map(|guid| ActorKey { side: Side::Heroes, guid }).ok_or("路线的敌方选定目标无效"))
                .collect::<Result<Vec<_>, _>>()?;
            let replay = grow_with_monster_targets(&route, choice, &available.matrix, game, &resolver,
                boss, settings, false, &[], &monster_targets).map_err(GrowError::reason)?;
            let leg = replay.legs.first().ok_or("固定操作没有生成结算")?;
            let mut expected_steps = expected["steps"].as_array().unwrap().clone();
            for step in &mut expected_steps {
                if let Some(fields) = step.as_object_mut() {
                    for key in ["n", "keep_selected", "confirm_dispatch", "selected_seeds"] {
                        fields.remove(key);
                    }
                }
            }
            let mut observed_steps = leg.playback().steps.clone();
            for step in &mut observed_steps {
                if let Some(fields) = step.as_object_mut() {
                    fields.remove("selected_seeds");
                }
            }
            if expected_steps != observed_steps {
                return Err("已选操作的结算与原路线不同".into());
            }
            proof["replayed"] = json!({"keep_selected":keep_selected,
                "selected_seeds":leg.playback().steps[0]["selected_seeds"], "selection_phase":state.context.phase});
            view::playback_hash(&leg.playback().after)
        };
        if expected["after"] != outcome {
            return Err("已选操作后的战斗状态或随机数与原路线不同".into());
        }
        if kind == "item" {
            proof["replayed"] = json!({"keep_selected":false});
        }
        Ok(proof)
    }

    /// A selected display rank belongs to the published snapshot that offered it.
    /// Keep that route while retries and subsequent live checkpoints settle.
    pub fn select_playback_route(&mut self, source: &str, rank: usize) {
        self.acknowledge(Some(source));
        let Some(prior) = self.published.as_mut().filter(|prior| prior.identity.snapshot_key == source)
        else { return; };
        if prior.selected_rank == Some(rank) {
            return;
        }
        if prior.selected_rank.is_none()
            && let Some(index) = rank.checked_sub(1).filter(|&index| index < prior.routes.len())
        {
            let selected = prior.routes.swap_remove(index);
            prior.routes = vec![selected];
            prior.selected_rank = Some(rank);
        }
    }

    pub fn advance_playback_checkpoint(
        &mut self, capture: &Capture, expected: &[String], settings: &Settings,
        model: &str, previous_published: Option<&str>,
    ) -> Result<Option<Json>, String> {
        let Some(verified) = Self::verify_playback_checkpoint(capture, expected) else {
            return Ok(None);
        };
        self.advance_verified_playback(capture, verified, settings, model, previous_published).map(Some)
    }

    /// The worker already verified the entire interval from this exact capture.
    pub fn advance_replayed_playback(
        &mut self, capture: &Capture, proof: &Json, expected: &[String], settings: &Settings,
        model: &str, previous_published: Option<&str>,
    ) -> Result<Option<Json>, String> {
        if !expected.iter().any(|id| proof["battle"]["checkpoint"] == id.as_str()) {
            return Ok(None);
        }
        self.advance_verified_playback(capture, proof.clone(), settings, model, previous_published).map(Some)
    }

    fn advance_verified_playback(
        &mut self, capture: &Capture, mut verified: Json, settings: &Settings, model: &str,
        previous_published: Option<&str>,
    ) -> Result<Json, String> {
        let identity = crate::preview006::identity(capture, &SkillSelection::SelectSkill, model)?;
        self.acknowledge(previous_published);
        let (_, routes) = self.compare(capture, &identity, settings, previous_published, None, None, None);
        if !routes.is_empty() {
            verified["battle"]["decision_id"] = json!(identity.snapshot_key);
            self.remember(capture, identity, settings.clone(), routes, Arc::new(checkpoint(&capture.state)));
        }
        Ok(verified)
    }

    fn remember(&mut self, capture: &Capture, identity: crate::preview006::DecisionIdentity,
        settings: Settings, routes: Vec<Route>, root: Arc<Json>) {
        let state = &capture.state;
        self.pending = Some(Prior {
            trinket_ownership: if settings.loot_preview {
                state.steam_qualification.as_ref().and_then(|bound| bound.trinket_ownership()).cloned()
            } else {
                None
            },
            identity, routes, selected_rank: None, settings, root,
            source_root: state.source_runtime.root,
        });
    }

    #[cfg(any(test, feature = "long-combat-benchmark"))]
    pub fn for_benchmark(seed: u64) -> Self {
        Self { benchmark_seed: Some(PruningRng(seed)), ..Self::default() }
    }

    /// Preserve the archived search policy for the exact-work benchmark.
    #[cfg(feature = "long-combat-benchmark")]
    pub fn for_frozen_benchmark(seed: u64) -> Self {
        Self { frozen_search_policy: true, ..Self::for_benchmark(seed) }
    }

    fn acknowledge(&mut self, previous_published: Option<&str>) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| Some(p.identity.snapshot_key.as_str()) == previous_published)
        {
            self.published = self.pending.take();
        }
    }

    pub fn check_terminal(
        &mut self,
        endpoint: &TerminalEvidence,
        previous_published: Option<&str>,
        movement: Option<&ObservedMove>,
        skill: Option<&ObservedSkill>,
    ) -> (Json, Option<String>) {
        self.acknowledge(previous_published);
        let unknown = (json!({"last":null}), None);
        let Some(prior) = self.published.as_ref().filter(|p| {
            Some(p.identity.snapshot_key.as_str()) == previous_published
                && p.identity.parent_pid == endpoint.parent_pid
                && p.identity.process_birth == endpoint.process_birth
                && p.identity.probe_sequence == endpoint.from_probe
        }) else {
            return unknown;
        };
        if !(1..=4).contains(&endpoint.heroes.len())
            || endpoint.heroes.iter().any(|h| !h.valid())
            || endpoint
                .heroes
                .iter()
                .map(|h| h.guid)
                .collect::<BTreeSet<_>>()
                .len()
                != endpoint.heroes.len()
        {
            return unknown;
        }
        let Some(first) = prior.routes.first().and_then(|r| r.legs.first()) else {
            return unknown;
        };
        let movement = movement.filter(|m| {
            m.from_probe == endpoint.from_probe
                && m.actor_guid == first.actor.guid
                && m.round == first.round
                && m.cursor == first.cursor
                && m.destination < 4
        });
        let skill = skill.filter(|s| {
            s.from_probe == endpoint.from_probe
                && s.actor_guid == first.actor.guid
                && s.round == first.round
                && s.cursor == first.cursor
                && s.target_guid != 0
        });
        if movement.is_some() == skill.is_some() {
            return unknown;
        }
        let mut had_gesture = false;
        let mut party_difference = None;
        let mut drops_difference = None;
        let mut party_match = false;
        let mut matching_prefix_stop = None;
        let observed_loot = endpoint.loot.as_deref().and_then(terminal_loot);
        for route in &prior.routes {
            let Some(leg) = route.legs.first() else {
                continue;
            };
            if !movement.is_some_and(|m| m.matches(&leg.choice, leg.move_destination))
                && !skill.is_some_and(|s| s.matches(&leg.choice))
            {
                continue;
            }
            had_gesture = true;
            let Some(expected) = &leg.terminal else {
                if route.legs.len() == 1
                    && let Some(reason) = route.stop.as_deref()
                {
                    matching_prefix_stop.get_or_insert(reason);
                }
                continue;
            };
            if let Some(field) = terminal_difference(expected, &endpoint.heroes) {
                party_difference.get_or_insert(field);
                continue;
            }
            match (route.loot.as_ref(), observed_loot.as_ref()) {
                (Some(predicted), Some(observed)) => {
                    if let Some(field) = loot_difference(predicted, observed) {
                        drops_difference.get_or_insert(field);
                    } else {
                        return (
                            json!({"last":"match","loot":"match"}),
                            Some("末步队伍的站位、生命、压力和掉落相符".into()),
                        );
                    }
                }
                _ => party_match = true,
            }
        }
        if party_match {
            return (
                json!({"last":"match"}),
                Some(
                    if prior.settings.loot_preview {
                        "末步队伍的站位、生命与压力相符，掉落尚未核对"
                    } else {
                        "末步队伍的站位、生命与压力相符"
                    }
                    .into(),
                ),
            );
        }
        if let Some(field) = drops_difference {
            return (
                json!({"last":"mismatch","field":field,"loot":"mismatch"}),
                Some(format!("末步掉落分歧 {field}")),
            );
        }
        if let Some(field) = party_difference {
            return (
                json!({"last":"mismatch","field":field}),
                Some(format!("末步队伍首处分歧 {field}")),
            );
        }
        if !had_gesture {
            return (
                json!({"last":"off_route"}),
                Some("末步采用了其他操作".into()),
            );
        }
        if let Some(reason) = matching_prefix_stop {
            return (
                json!({"last":null,"observed_prefix":true}),
                Some(format!("已观察到路线中的末步。预测在此处停止（{reason}）")),
            );
        }
        unknown
    }

    pub fn solve(
        &mut self,
        capture: &Capture,
        settings: Settings,
        model: &str,
        previous_published: Option<&str>,
        observed_move: Option<&ObservedMove>,
        observed_skill: Option<&ObservedSkill>,
        observed_item: Option<&ObservedItem>,
        cancelled: impl Fn() -> bool,
    ) -> Result<(Json, Json), String> {
        self.solve_with_progress(
            capture, settings, model, previous_published, observed_move, observed_skill,
            observed_item, cancelled, |_| Ok(()),
        )
    }

    pub fn solve_with_progress(
        &mut self,
        capture: &Capture,
        settings: Settings,
        model: &str,
        previous_published: Option<&str>,
        observed_move: Option<&ObservedMove>,
        observed_skill: Option<&ObservedSkill>,
        observed_item: Option<&ObservedItem>,
        cancelled: impl Fn() -> bool,
        mut progress: impl FnMut(SearchProgress) -> Result<(), String>,
    ) -> Result<(Json, Json), String> {
        let start = Instant::now();
        let budget = Duration::from_secs(settings.search_seconds);
        let ensure_current = || {
            if cancelled() {
                Err("局面或设置已变化，本次搜索已停止".to_owned())
            } else {
                Ok(())
            }
        };
        ensure_current()?;
        let state = &capture.state;
        let current = state.current_actor()?;
        let identity = crate::preview006::identity(capture, &SkillSelection::SelectSkill, model)?;
        let resolver = Resolver::new(&capture.game)?;
        let initial = summary(state, &resolver, None)?;
        let enemies = state
            .actors
            .iter()
            .filter(|a| a.key.side == Side::Monsters)
            .map(|a| {
                Ok(
                    json!({"slot":slot(a),"formation_mask":a.formation_mask,"monster":a.class,"hp":number(state.hp(a.key)?),
                "hp_max":resolver.hp_reaction_maximum(state,a).ok().map(number),
                "statuses":statuses(state,a,&resolver)?,"corpse":a.is_corpse()}),
                )
            })
            .collect::<Result<Vec<_>, String>>()?;
        self.acknowledge(previous_published);
        let (check, mut continued) = self.compare(
            capture,
            &identity,
            &settings,
            previous_published,
            observed_move,
            observed_skill,
            observed_item,
        );
        let boss = is_boss(state, &capture.game) || has_teleport_threat(state, &capture.game);
        if !continued.is_empty() {
            // Endpoint equivalence does not certify input-side caches. Every
            // remaining suggestion starts at a fresh original decision.
            match choices(state, &capture.game, true, !boss) {
                Ok(Choices { actions: current_choices, .. }) => {
                    continued.retain_mut(|r| {
                        let Some(leg) = r.legs.first() else { return false };
                        if state.steam_qualification.is_some() && state.context.phase == 30 {
                            // A click can change which skill button is already selected
                            // while leaving the recommended skill and target valid.
                            let Choice::Skill(id, target, _, _) = &leg.choice else {
                                return current_choices.contains(&leg.choice);
                            };
                            let choice = current_choices.iter().find(|choice| {
                                matches!(choice, Choice::Skill(skill, aim, _, _) if skill == id && aim == target)
                            });
                            let Some(choice) = choice else { return false };
                            if matches!(choice, Choice::Skill(_, _, true, _))
                                && current.definition.skills.iter().find(|s| &s.id == id).is_none_or(|s| {
                                    crate::skill_buffs::require_retained_signature(state, &capture.game, s).is_err()
                                })
                            {
                                return false;
                            }
                            if leg.choice != *choice {
                                let mut updated = (**leg).clone();
                                updated.choice = choice.clone();
                                r.legs.replace_first(Some(Arc::new(updated)));
                            }
                            return true;
                        }
                        current_choices.iter().any(|choice| choice.same_gesture(&leg.choice))
                    });
                }
                Err(_) => continued.clear(),
            }
        }
        // A verified Steam continuation already has its next action, even
        // when the cached route ends at a later search or safety boundary.
        let reuse_available = continued.iter().any(|route| route.state().input_context.combat_teleport_destination.is_none())
            && (state.steam_qualification.is_some() || check["last"].is_null());
        let (mut finished, mut partial): (Vec<_>, Vec<_>) =
            continued.into_iter().partition(|r| r.ended);
        let reverse = settings.reverse_courtyard;
        let search_more = finished.is_empty() && (!reuse_available || reverse);
        let mut attempts = 0;
        let mut merged = 0;
        let mut farm_checkpoints = 0;
        let farm = state.input_context.farm_wave.is_some();
        let mut width_used = if search_more { 1 } else { settings.search_width.get() };
        #[cfg(feature = "long-combat-benchmark")]
        let adaptive_search = !self.frozen_search_policy;
        #[cfg(not(feature = "long-combat-benchmark"))]
        let adaptive_search = true;
        let mut limits = BTreeSet::new();
        let mut refusals = BTreeSet::new();
        let loot_tail = !farm && settings.loot_preview
            && state.steam_qualification.is_some();
        let courtyard_tail = loot_tail && state.context.dungeon == "courtyard"
            && crate::loot::has_courtyard_set_draw(state, &capture.game, false).unwrap_or(false);
        let courtier_tail = loot_tail
            && crate::loot::has_courtier_draw(state, &capture.game, false).unwrap_or(false)
            && crate::loot::goblet_in_drop_pool(state, &capture.game).unwrap_or(false);
        let targeted_tail = courtyard_tail || courtier_tail;
        let loot_rolls = loot_tail.then(|| Arc::new(crate::loot::RollCache::default()));
        let make_root = || {
            let mut root = Route::start(state, &initial, boss, settings.loot_preview);
            let start_state = Arc::make_mut(root.active.as_mut().unwrap());
            start_state.loot_rolls = loot_rolls.clone();
            start_state.input_context.loot_harm_seen = loot_tail && initial.heroes.iter().any(|h| h.dead || h.door || h.affliction);
            start_state.avoid_stall_reinforcements = settings.avoid_stall_reinforcements;
            root
        };
        let workers = std::thread::available_parallelism().map_or(1, usize::from);
        // Benchmark processes can measure scaling with a smaller fixed pool.
        // A process reuses the same pool for all of its decisions.
        #[cfg(feature = "long-combat-benchmark")]
        let workers = std::env::var("DD_ROUTE_BENCHMARK_WORKERS").ok()
            .and_then(|value| value.parse::<usize>().ok())
            .map_or(workers, |requested| requested.clamp(1, workers));
        let stable_boss_search = boss && state.steam_qualification.is_some();
        let memory = MemoryBudget::for_battle(farm);
        let search = Search {
            memory: &memory,
            incumbent_harm: None,
            postpone_risky: false,
            adaptive_risk: true,
            game: &capture.game,
            resolver: &resolver,
            settings: &settings,
            boss,
            stable_boss_search,
            generic_loot: !targeted_tail,
            boss_pressure: false,
            recovery_death_limit: None,
            completion_targets: None,
            diverse_width: None,
            track_setups: false,
            anchor: None,
            adaptive_search,
            widening: false,
            first_win_only: false,
            avoid_new_harm: false,
            start,
            budget,
            scale: Scale::Extended(settings.search_width),
        };
        // Only kept routes need action descriptions and past combat states.
        // Shared legs cache reconstruction across alternatives and loot prefixes.
        let replay_root = make_root();
        let hydrate_from = |route: &Route, mut cache: Option<&mut BTreeMap<usize, Summary>>| -> Result<(), String> {
            if route.legs.last().is_none_or(|leg| leg.details.get().is_some()) { return Ok(()); }
            let mut cursor = replay_root.clone();
            let mut forks = Vec::new();
            if let Some(summaries) = cache.as_ref() {
                for (depth, id) in route.legs.replay_forks() {
                    if let Some(saved) = summaries.get(&id) {
                        cursor.legs = route.legs.prefix(depth);
                        cursor.active = Some(Arc::clone(&cursor.legs.last().unwrap().playback().after));
                        cursor.summary = saved.clone();
                        break;
                    }
                    forks.push((depth, id));
                }
            }
            let skip = cursor.legs.len();
            for leg in route.legs.ordered().into_iter().skip(skip) {
                ensure_current()?;
                if let Some(details) = leg.details.get() {
                    cursor.summary = summary(&details.after, &resolver, Some(&cursor.summary))?;
                    cursor.active = Some(Arc::clone(&details.after));
                    cursor.legs.push(Arc::clone(leg));
                } else {
                    let matrix = crate::route_qualification::for_route_state(cursor.state(), &capture.game)?;
                    let mut next = grow_with_monster_targets(&cursor, leg.choice.clone(), &matrix, &capture.game,
                        &resolver, boss, &settings, !leg.optional_pass, &leg.supplies, &leg.monster_targets)
                        .map_err(GrowError::reason)?;
                    let last = next.legs.last().expect("replay produced a leg");
                    let playback = Arc::clone(last.details.get().expect("detailed replay"));
                    let _ = leg.details.set(playback);
                    next.legs = cursor.legs;
                    next.legs.push(Arc::clone(leg));
                    cursor = next;
                }
                if forks.last().is_some_and(|(depth, _)| *depth == cursor.legs.len()) {
                    let (_, id) = forks.pop().unwrap();
                    cache.as_mut().unwrap().insert(id, cursor.summary.clone());
                }
            }
            Ok(())
        };
        let hydrate = |route: &Route| hydrate_from(route, None);
        let execution_root = state.steam_qualification.as_ref().map(|_| super::view::execution_checkpoint(state));
        let prior_root = Arc::new(checkpoint(state));
        let prepare_checks = |routes: &[Route]| -> Result<(), String> {
            if execution_root.is_none() || workers < 2 { return Ok(()); }
            let mut seen = BTreeSet::new();
            let pending: Vec<_> = routes.iter().flat_map(|route| route.legs.ordered())
                .map(|leg| leg.playback())
                .filter(|d| d.checkpoint.get().is_none() && seen.insert(Arc::as_ptr(&d.after)))
                .collect();
            if pending.len() >= 4 && let Some(pool) = expansion::pool(workers) {
                use rayon::prelude::*;
                for batch in pending.chunks(workers.clamp(2, 16) * 2) {
                    ensure_current()?;
                    pool.install(|| batch.par_iter().for_each(|details| { details.checkpoint(); }));
                }
            }
            Ok(())
        };
        let farm_reward = farm.then(|| capture.game.farm_completion_reward(&state.context.quest_id).ok()).flatten();
        let base_plan = || {
            let mut plan = json!({"schema":"dd-solver-plan/0","seq":0,"settings":settings,
                "battle":{"dungeon":state.context.dungeon,"round":state.context.round,"decision_id":identity.snapshot_key,
                    "acting":slot(current),"actor_guid":current.key.guid,"cursor":state.context.cursor,"boss":boss},
                "party":initial.heroes.iter().map(|h|&h.view).collect::<Vec<_>>(),"enemies":enemies,"supplies":inventory(state),
                "limitations":["Boss 与危险战斗考虑圣水、狗狗饼干、绷带和解毒剂"],"check":check,"auto":{"available":false}});
            if let Some(root) = &execution_root {
                plan["battle"]["checkpoint"] = json!(root.playback);
                plan["battle"]["exact_checkpoint"] = json!(root.exact);
                plan["battle"]["checkpoint_details"] = root.details.clone();
            }
            if let Some(reward) = &farm_reward {
                plan["battle"]["farm_completion_reward"] = json!(reward);
            }
            plan
        };
        let mut setup_cuts = 0;
        let mut incumbent_cuts = 0;
        let mut pressure_policy = None;
        let mut expired_parents = 0;
        let mut postponed_risky = 0;
        let mut memory_trims = 0;
        let mut repair_windows = Vec::new();
        let mut incumbent = None;
        let mut reward_complete=false;
        let progress_loot_rules = (!farm && settings.loot_preview)
            .then(|| loot_priority::Rules::load(&capture.game, state).ok()).flatten();
        let ranked_finish = |route: &Route| {
            let (harm, burden, supplies, dot, round, legs) = rank(route);
            let score = progress_loot_rules.as_ref().and_then(|rules| {
                Some(rules.evaluate(route.loot_inventory.as_ref()?, route.loot.as_ref()?, &settings))
            });
            (harm, burden, supplies, std::cmp::Reverse(score.map_or(0, |value| value.premium)), dot,
             std::cmp::Reverse(score.map_or(0, |value| value.blood)),
             std::cmp::Reverse(score.map_or(0, |value| value.preferred_heirlooms)),
             std::cmp::Reverse(score), round, legs)
        };
        let mut published_rank = None;
        let mut publish_finish = |session: &mut Self, progress: &mut dyn FnMut(SearchProgress) -> Result<(), String>, route: &Route, attempts| {
            let priority = (!route.safe_ending(), ranked_finish(route));
            if published_rank.is_some_and(|previous| previous <= priority)
                || !settings.allows_round(initial.round, route.summary.round)
            {
                return Ok(());
            }
            ensure_current()?;
            let mut plan = base_plan();
            plan["status"] = json!("ready");
            plan["status_reason"] = Json::Null;
            plan["solve"] = json!({"seconds":number(start.elapsed().as_secs_f32()),
                "timelines":attempts,"distinct_routes":1,"shown":1,"reused":false,"limits":[]});
            if let Some(limit) = settings.round_limit {
                plan["solve"]["round_limit"] = json!(limit);
            }
            hydrate(route)?;
            prepare_checks(std::slice::from_ref(route))?;
            let mut row = display(route, &initial, 1, &settings, &[], execution_root.as_ref());
            add_farm_outcome(&mut row, route);
            plan["routes"] = json!([row]);
            progress(SearchProgress::ImprovedRoute(plan))?;
            session.remember(capture, identity.clone(), settings.clone(), vec![route.clone()], Arc::clone(&prior_root));
            published_rank = Some(priority);
            Ok(())
        };
        if reverse && search_more {
            partial.clear();
            let root = make_root();
            let entries = dd_data::library::json_library_arc(
                &capture.game.overlay, "trinkets/", ".entries.trinkets.json", "entries",
            )?;
            let targets: BTreeSet<_> = entries.0.iter().filter(|(id, row)| settings.reverse_targets.as_ref()
                .map_or_else(|| row["rarity"] == "crimson_court", |ids| ids.contains(*id)))
                .map(|(id, _)| id.clone()).collect();
            let is_target = |r: &Route| r.ended && r.stop.is_none() && r.loot.as_ref().zip(r.loot_inventory.as_ref())
                .is_some_and(|(loot, inventory)| newly_earned_loot(loot, &inventory.transferred).keys()
                    .any(|(kind, id)| kind == "trinket" && targets.contains(id)));
            let scan_end = start.elapsed() + budget / 10;
            if loot_tail && !targets.is_empty() {
                let (offsets, hits) = crate::loot::courtyard_positions(root.state(), &capture.game, &targets,
                    || cancelled() || start.elapsed() >= scan_end || search.timed_out())?;
                let distance = |r: &Route| r.state().rng.state("Rules").ok()
                    .and_then(|seed| offsets.get(&seed))
                    .and_then(|offset| hits.get(hits.partition_point(|hit| hit < offset)).map(|hit| hit-offset))
                    .unwrap_or(usize::MAX);
                let mut frontier = vec![root];
                while !frontier.is_empty() && !search.timed_out() {
                    ensure_current()?;
                    let batch = frontier.drain(..frontier.len().min(12)).collect();
                    for (_, expansion) in search.layer(batch, workers, &cancelled)? {
                        let expansion::Expansion::Children { children, count, .. } = expansion else { continue };
                        attempts += count;
                        for child in children {
                            if child.stop.is_some() || !settings.allows_round(initial.round, child.summary.round) { continue; }
                            if !child.ended {
                                frontier.push(child);
                            } else if is_target(&child) && finished.first().is_none_or(|old|
                                (child.harm(), child.summary.battle_loss()) < (old.harm(), old.summary.battle_loss())) {
                                hydrate(&child)?;
                                let mut plan = base_plan();
                                plan["status"] = json!("ready");
                                plan["solve"] = json!({"seconds":start.elapsed().as_secs_f64(),"timelines":attempts,"shown":1,"distinct_routes":1});
                                prepare_checks(std::slice::from_ref(&child))?;
                                plan["routes"] = json!([display(&child, &initial, 1, &settings, &[], execution_root.as_ref())]);
                                self.remember(capture, identity.clone(), settings.clone(), vec![child.clone()], Arc::clone(&prior_root));
                                progress(SearchProgress::ImprovedRoute(plan))?;
                                finished = vec![child];
                            }
                        }
                    }
                    frontier = super::equivalence::merge(frontier);
                    frontier.sort_by_cached_key(|r| (r.harm(), if finished.is_empty() {0} else {r.summary.battle_loss()},
                        r.summary.enemies, distance(r), r.summary.enemy_hp, r.legs.len()));
                    frontier.truncate(96);
                }
            }
            if finished.is_empty() {
                refusals.insert(if loot_tail && !targets.is_empty() {"本次倒推未找到能赢且掉落所选饰品的路线"}
                    else {"当前模式或已启用内容中没有可搜索的目标"}.to_owned());
            }
        } else if search_more {
            let seed = if stable_boss_search {
                // The probe sequence changes on a manual recalculation. Seed
                // pruning from the combat state so an identical position
                // starts with the same search.
                let hash = Sha256::digest(prior_root.to_string());
                PruningRng(u64::from_le_bytes(hash[..8].try_into().unwrap()) | 1)
            } else {
                PruningRng((start.elapsed().as_nanos() as u64 ^ 0x78f23e41d4788937) | 1)
            };
            #[cfg(any(test, feature = "long-combat-benchmark"))]
            let seed = self.benchmark_seed.unwrap_or(seed);
            for phase in search.passes(make_root(), workers, seed, &cancelled, &mut incumbent, &mut |route, attempts| publish_finish(self, &mut progress, route, attempts))? {
                if let Some(best) = phase.finished.iter().min_by_key(|route| (!route.safe_ending(), ranked_finish(route))) {
                    publish_finish(self, &mut progress, best, attempts + phase.attempts)?;
                }
                reward_complete |= phase.reward_complete;
                attempts += phase.attempts;
                setup_cuts += phase.setup_cuts;
                incumbent_cuts += phase.incumbent_cuts;
                pressure_policy = phase.pressure_policy.or(pressure_policy);
                expired_parents += phase.expired_parents;
                postponed_risky += phase.postponed_risky;
                memory_trims += phase.memory_trims;
                if let Some((start, action)) = phase.repair_window {
                    repair_windows.push(json!({"from_round": start, "action_round": action,
                        "complete_candidates": phase.finished.len()}));
                }
                merged += phase.merged;
                farm_checkpoints += phase.farm_checkpoints;
                if let Scale::Extended(width) = phase.scale {
                    width_used = width_used.max(width.get());
                }
                finished.extend(phase.finished);
                partial.extend(phase.partial);
                if phase.widening_memory_limited {
                    limits.insert("预计自动加宽会超出内存余量，保留当前搜索宽度");
                }
                if phase.recovery_limited {
                    limits.insert("已找到恢复良好的完整路线，缩减后续搜索");
                }
                if phase.pruned {
                    limits.insert("按预算随机保留部分分支");
                }
                if phase.scale != Scale::Classic && phase.depth_limited {
                    limits.insert("达到路线深度预算");
                }
                if phase.timed_out {
                    limits.insert(phase.time_reason);
                }
                for reason in phase.refusals {
                    if reason == phase.time_reason {
                        continue;
                    }
                    if phase.scale == Scale::Classic || refusals.len() < 12 {
                        refusals.insert(reason);
                    }
                }
            }
        }
        let mut courtyard_tail_attempts = 0;
        let mut loot_search_time = None;
        let mut results_started = None;
        let mut loot_choices = finished.iter().any(|route| route.loot_choice);
        if loot_tail && search_more && !reverse {
            // Prefer a known safe victory. A safe prefix of another confirmed win
            // can still yield a safe final blow even if the original ending failed.
            let anchor = finished.iter().filter(|r| r.loot.is_some())
                .filter_map(|r| loot_prefix(r).map(|prefix| (r, prefix)))
                .min_by_key(|(r, _)| (!safe_loot_finish(r), rank(r)));
            if let Some((best, mut prefix)) = anchor {
                hydrate(best)?;
                if targeted_tail {
                    let legs = best.legs.ordered();
                    let min_round = best.summary.round.saturating_sub(1);
                    if let Some(earlier) = (0..prefix).find(|&i| {
                        let before = if i == 0 { state } else { &legs[i - 1].playback().after };
                        legs[i].safe_loot_start && before.context.round >= min_round
                            && (courtyard_tail && crate::loot::has_courtyard_set_draw(before, &capture.game, true).unwrap_or(false)
                                || courtier_tail && crate::loot::has_courtier_draw(before, &capture.game, true).unwrap_or(false))
                    }) {
                        prefix = earlier;
                    }
                }
                ensure_current()?;
                progress(SearchProgress::LootSearch)?;
                let loot_start = start.elapsed();
                let tail = Search { budget: loot_start + Duration::from_secs(settings.loot_seconds), ..search };
                let (routes, tail_attempts) = tail.loot_endings(best, workers, prefix, &finished, make_root, &cancelled,
                    &mut |route, count| publish_finish(self, &mut progress, route, attempts + count))?;
                loot_search_time = Some(start.elapsed() - loot_start);
                ensure_current()?;
                progress(SearchProgress::LootResults)?;
                results_started = Some(Instant::now());
                attempts += tail_attempts;
                if courtyard_tail { courtyard_tail_attempts = tail_attempts; }
                finished = routes;
                partial.clear();
                loot_choices = true;
            }
        }
        ensure_current()?;
        if finished.iter().any(Route::safe_ending) {
            finished.retain(Route::safe_ending);
        } else if let Some(best_harm) = finished.iter().map(Route::harm).min() {
            finished.retain(|route| route.harm() == best_harm);
        }
        if !finished.is_empty() {
            partial.clear();
        }
        let round_limit = settings.round_limit;
        if round_limit.is_some() {
            finished.retain(|route| settings.allows_round(initial.round, route.summary.round));
            partial.clear();
        }
        let filter_rules = (settings.loot_preview && finished.iter().any(|route| route.loot.is_some()))
            .then(|| loot_priority::Rules::load(&capture.game, state));
        let loot_ranking_error = filter_rules.as_ref().and_then(|rules| rules.as_ref().err()).cloned();
        let filter_rules = filter_rules.and_then(Result::ok);
        let loot_rules = filter_rules.as_ref().filter(|_| !farm);
        let cash_bag = filter_rules.as_ref().and_then(|rules| rules.cash_bag(&capture.game, state));
        let loot_score = |route: &Route| {
            Some(loot_rules?.evaluate(route.loot_inventory.as_ref()?, route.loot.as_ref()?, &settings))
        };
        finished.sort_by_cached_key(ranked_finish);
        partial.sort_by_cached_key(|r| {
            (
                r.harm(),
                r.supply_count(),
                r.summary.farm_boss_progress,
                r.summary.enemies,
                r.summary.enemy_hp,
                std::cmp::Reverse(r.legs.len()),
                r.summary.health(),
            )
        });
        let mut order = if loot_choices { (0..finished.len()).collect() }
            else { completed_order(&finished, loot_rules.is_some()) };
        // Promote the best drops within the user's single reference budget.
        // Never chain tolerances between candidates or cross the safety boundary.
        let budget = settings.loot_budget.filter(|_| loot_rules.is_some()
            && order.first().is_some_and(|&i| eligible_loot_route(&finished[i])));
        let mut first_loot_band = if let Some(budget) = budget {
            let baseline = &finished[order[0]].summary;
            let hp = baseline.hp();
            let stress = baseline.stress();
            let allowed = |r: &Route| eligible_loot_route(r) && budget.allows(
                hp - r.summary.hp(), r.summary.stress() - stress,
                r.summary.round.saturating_sub(baseline.round));
            let count = order.iter().filter(|&&i| allowed(&finished[i])).count();
            order.sort_by_cached_key(|&i| {
                let r = &finished[i];
                std::cmp::Reverse(allowed(r).then(|| loot_score(r)))
            });
            count
        } else if loot_rules.is_some() {
            order_by_loot_bands(&mut order, &finished, loot_score)
        } else {
            0
        };
        let mut finished = finished.into_iter().map(Some).collect::<Vec<_>>();
        let mut alternatives = order
            .into_iter()
            .map(|i| finished[i].take().unwrap())
            .collect::<Vec<_>>();
        let mut outcomes = BTreeSet::new();
        let mut starts = BTreeSet::new();
        let mut repeated = Vec::new();
        for r in partial {
            let Some(first) = r.legs.first() else {
                continue;
            };
            let outcome = (
                r.summary
                    .heroes
                    .iter()
                    .map(|h| serde_json::to_string(&h.view).expect("serializable Hero view"))
                    .collect::<Vec<_>>(),
                first.choice.clone(),
            );
            if !outcomes.insert(outcome) {
                continue;
            }
            if starts.insert(first.choice.clone()) {
                alternatives.push(r);
            } else {
                repeated.push(r);
            }
        }
        let same_line = |a: &Route, b: &Route| a.legs.last().zip(b.legs.last())
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b));
        let uncounted_win = incumbent.as_ref().is_some_and(|(win, _, _)|
            !alternatives.iter().any(|r| same_line(r, win)));
        let distinct = alternatives.len() + repeated.len() + usize::from(!loot_choices && uncounted_win);
        alternatives.extend(repeated);
        let max_routes = settings.max_routes.clamp(1, 10);
        let mut reward_slots=0u16;
        if budget.is_none() && !loot_choices && loot_rules.is_some() && !farm && !initial.exposed() && max_routes>1
            && alternatives.len()>max_routes && alternatives[..max_routes].iter().all(|r|r.safe_ending() && r.loot.is_some())
            && fully_recovered_loot(&alternatives[0],&initial) {
            let covers=|idx:usize| (0..max_routes).fold(0u16,|mask,old| {
                if idx==old || preserves_reference(&alternatives[idx],&alternatives[old],true) {mask | (1u16<<old)} else {mask}
            });
            let required=(1u16<<max_routes)-1;
            let mut chosen=(0..max_routes).collect::<Vec<_>>();
            let mut masks=(0..max_routes).map(covers).collect::<Vec<_>>();
            for idx in max_routes..alternatives.len().min(max_routes+256) {
                let candidate=&alternatives[idx];
                if !fully_recovered_loot(candidate,&initial)
                    || chosen.iter().any(|&j|preserves_reference(&alternatives[j],candidate,true)) {continue;}
                let new_mask=covers(idx);
                let available=(1..max_routes).rev().find(|&slot|reward_slots & (1u16<<slot)==0
                    && masks.iter().enumerate().filter(|(i,_)|*i!=slot)
                       .fold(new_mask,|all,(_,part)|all|part)==required);
                if let Some(slot)=available {
                    chosen[slot]=idx;
                    masks[slot]=new_mask;
                    reward_slots|=1u16<<slot;
                }
            }
            for (slot,idx) in chosen.into_iter().enumerate() {
                if idx!=slot {alternatives.swap(slot,idx);}
            }
        }
        if !loot_choices { alternatives.truncate(max_routes); }
        let mut pinned_slot = None;
        if !loot_choices && let Some((win, _, _)) = &incumbent {
            // Retain the exact scout route even when ordinary ranking removes
            // it as a near duplicate. A user-selected safe loot budget takes
            // precedence when there is only one display slot.
            if let Some(index) = alternatives.iter().position(|r| same_line(r, win)) {
                pinned_slot = Some(index);
            } else if max_routes > 1 || budget.is_none() && alternatives.first().is_none_or(|r|
                !r.ended || !preserves_reference(r, win, settings.loot_preview)) {
                let index = alternatives.iter().take_while(|r| r.ended).count().min(max_routes - 1);
                alternatives.truncate(max_routes - 1);
                alternatives.insert(index, win.clone());
                first_loot_band = first_loot_band.min(index);
                reward_slots &= (1u16 << index) - 1;
                pinned_slot = Some(index);
            }
            if budget.is_none() && let Some(index) = pinned_slot && index > 0
                && preserves_reference(win, &alternatives[0], settings.loot_preview)
                && !preserves_reference(&alternatives[0], win, settings.loot_preview)
            {
                alternatives[..=index].rotate_right(1);
                pinned_slot = Some(0);
                first_loot_band = 0;
                reward_slots = 0;
            }
        }
        let ranked = Instant::now();
        // Alternatives own the history links until publication is complete.
        let mut fork_summaries = BTreeMap::new();
        for route in &alternatives {
            hydrate_from(route, Some(&mut fork_summaries))?;
        }
        #[cfg(feature = "long-combat-benchmark")]
        if std::env::var_os("DD_ROUTE_BENCHMARK_VERIFY").is_some() {
            // Re-run each published line independently of the shared history.
            // Compare speculative execution with the detailed playback states,
            // including the full RNG streams after every player decision.
            let mut decisions = 0usize;
            let mut verified = 0usize;
            for (index, route) in alternatives.iter().enumerate() {
                if route.reused { continue; }
                let mut cursor = replay_root.clone();
                for (step, leg) in route.legs.ordered().into_iter().enumerate() {
                    ensure_current()?;
                    let matrix = crate::route_qualification::for_route_state(cursor.state(), &capture.game)?;
                    let prepared = prepare_supplies(&cursor, &capture.game, &leg.supplies, false)?;
                    let next = grow_prepared(
                        &cursor, leg.choice.clone(), &matrix, &capture.game, &resolver,
                        boss, &settings, !leg.optional_pass, &leg.supplies,
                        &leg.monster_targets, prepared.as_ref(), false, None,
                    ).map_err(GrowError::reason)?;
                    let expected = &leg.playback().after;
                    if next.harm() != leg.harm || !next.state().rng.same_future(&expected.rng)
                        || checkpoint(next.state()) != checkpoint(expected)
                    {
                        return Err(format!("route {} diverged at decision {}", index + 1, step + 1));
                    }
                    decisions += 1;
                    cursor = next;
                }
                if cursor.summary != route.summary || cursor.loot != route.loot {
                    return Err(format!("route {} final summary or loot diverged", index + 1));
                }
                verified += 1;
            }
            eprintln!("VERIFIED {verified} {decisions}");
        }
        let hydrated = Instant::now();
        let reused = alternatives.iter().any(|r| r.reused);
        let status = if alternatives.first().is_some_and(|r| r.ended) {
            "ready"
        } else if alternatives.is_empty() {
            "unavailable"
        } else {
            "partial"
        };
        let reason = if let Some(limit) = round_limit.filter(|_| alternatives.is_empty()) {
            Some(if limit == 0 { "0 回合内无法完成当前战斗".into() }
                else { format!("本次搜索未找到 {limit} 回合内取胜的路线") })
        } else if alternatives.is_empty() && loot_choices {
            Some("收尾搜索未找到符合血量、压力和安全条件的战利品路线".into())
        } else if alternatives.is_empty() && limits.contains(MEMORY_LIMIT_REASON) {
            Some(MEMORY_LIMIT_REASON.into())
        } else if alternatives.is_empty() {
            refusals
                .first()
                .cloned()
                .or_else(|| Some("没有可确认的战斗路线".into()))
        } else if status == "partial" && limits.contains(MEMORY_LIMIT_REASON) {
            Some("达到搜索内存预算，显示已算出的行动前缀".into())
        } else if status == "partial" {
            Some("当前仅能提供已算出的行动前缀".into())
        } else {
            None
        };
        let first_loot_score = alternatives.first().and_then(loot_score);
        let mut plan = base_plan();
        plan["status"] = json!(status);
        plan["status_reason"] = json!(reason);
        plan["solve"] = json!({"seconds":number(start.elapsed().as_secs_f32()),"timelines":attempts,
            "distinct_routes":distinct,"shown":alternatives.len(),"reused":reused,"limits":limits});
        if let Some((_, elapsed, width)) = incumbent {
            plan["solve"]["narrow_win"] = json!({"seconds": elapsed.as_secs_f64(),
                "next_width": width, "kept_at_rank": pinned_slot.map(|i| i + 1)});
        }
        if reward_complete {plan["solve"]["pressure_policy"]=json!("sampled_reward_frontier");}
        if memory_trims > 0 { plan["solve"]["frontier_reductions"] = json!(memory_trims); }
        if incumbent_cuts > 0 { plan["solve"]["incumbent_cuts"] = json!(incumbent_cuts); }
        if postponed_risky > 0 { plan["solve"]["postponed_risky"] = json!(postponed_risky); }
        if let Some(policy) = pressure_policy { plan["solve"]["pressure_policy"] = json!(policy); }
        if expired_parents > 0 { plan["solve"]["expired_parents"] = json!(expired_parents); }
        if setup_cuts > 0 { plan["solve"]["expired_setups"] = json!(setup_cuts); }
        if !repair_windows.is_empty() { plan["solve"]["setup_windows"] = json!(repair_windows); }
        if loot_choices { plan["solve"]["loot_choices"] = json!(true); }
        if let Some(time) = loot_search_time {
            plan["solve"]["loot_search_seconds"] = json!(number(time.as_secs_f32()));
        }
        plan["unknown_actions"] = json!(refusals);
        prepare_checks(&alternatives)?;
        let checked = Instant::now();
        let trinket_entries = if settings.loot_preview && alternatives.iter().any(|route| {
            route.loot.as_ref().is_some_and(|loot| loot.keys().any(|(kind, _)| kind == "trinket"))
        }) {
            dd_data::library::json_library_arc(
                &capture.game.overlay, "trinkets/", ".entries.trinkets.json", "entries",
            ).ok()
        } else {
            None
        };
        plan["routes"] = Json::Array(alternatives.iter().enumerate().map(|(i, route)| {
                let score = loot_score(route);
                let mut tags = route_tags(route, &alternatives[0], i);
                if i == 0 && first_loot_band > 1 {
                    tags = vec!["loot_priority"];
                }
                if budget.is_some() && i < first_loot_band {
                    tags.push("within_budget");
                }
                if score.is_some_and(|value| value.premium > 0) {
                    tags.push("jackpot");
                }
                let mut row = display(route, &initial, i + 1, &settings, &tags, execution_root.as_ref());
                add_farm_outcome(&mut row, route);
                if settings.loot_preview && route.ended && let Some(loot) = &route.loot {
                    row["loot_filter"] = json!(loot_priority::filter_score(
                        loot, &route.state().input_context.transferred_loot, trinket_entries.as_deref(),
                        filter_rules.as_ref(), cash_bag.as_ref(),
                    ));
                }
                if i > 0 && alternatives[0].ended {
                    row["rank_reason"] = json!(if budget.is_some() && first_loot_band > 0 {
                        if i < first_loot_band { "预算内按战利品排序" } else { "未进入预算内的安全候选" }
                    } else if i < max_routes && reward_slots & (1u16<<i)!=0 {"已验证的其他战利品选择"} else if i < first_loot_band && eligible_loot_route(route) {
                        loot_band_rank_reason(score, first_loot_score)
                    } else if first_loot_band > 1 && eligible_loot_route(route) {
                        "按掉血与压力分组，首选所在组优先"
                    } else {
                        route_rank_reason(route, &alternatives[0], score, first_loot_score)
                    });
                }
                if let Some(score) = score {
                    row["loot_value"] = json!({"gold":score.gold,"heirlooms":score.heirlooms,
                        "premium_trinkets":score.premium,"blood":score.blood,"preferred_heirlooms":score.preferred_heirlooms});
                }
                row
            }).collect::<Vec<_>>());
        if let Some(begin) = results_started {
            plan["solve"]["loot_results_ms"] = json!({
                "ranking": ranked.duration_since(begin).as_millis() as u64,
                "replay": hydrated.duration_since(ranked).as_millis() as u64,
                "checkpoints_and_setup": checked.duration_since(hydrated).as_millis() as u64,
                "route_rows": checked.elapsed().as_millis() as u64,
            });
        }
        if adaptive_search {
            plan["solve"]["merged_branches"] = json!(merged);
            if !farm {
                plan["solve"]["search_width_used"] = json!(width_used);
            }
        }
        if let Some(limit) = round_limit {
            plan["solve"]["round_limit"] = json!(limit);
        }
        if farm {
            plan["solve"]["farm_checkpoints"] = json!(farm_checkpoints);
        }
        if courtyard_tail_attempts > 0 {
            plan["solve"]["courtyard_tail_attempts"] = json!(courtyard_tail_attempts);
        }
        if let Some(reason) = loot_ranking_error {
            plan["solve"]["loot_ranking_error"] = json!(reason);
        }
        ensure_current()?;
        self.remember(capture, identity.clone(), settings, alternatives, prior_root);
        Ok((json!(identity), plan))
    }

    fn compare(
        &self,
        capture: &Capture,
        identity: &crate::preview006::DecisionIdentity,
        settings: &Settings,
        previous_published: Option<&str>,
        observed_move: Option<&ObservedMove>,
        observed_skill: Option<&ObservedSkill>,
        observed_item: Option<&ObservedItem>,
    ) -> (Json, Vec<Route>) {
        let none = json!({"last":null});
        let Some(prior) = self
            .published
            .as_ref()
            .filter(|p| Some(p.identity.snapshot_key.as_str()) == previous_published)
        else {
            return (none, vec![]);
        };
        if prior.identity.parent_pid != identity.parent_pid
            || prior.identity.process_birth != identity.process_birth
            || prior.identity.probe_sequence >= identity.probe_sequence
            || prior.identity.game_sources_sha256 != identity.game_sources_sha256
            || prior.identity.model_key != identity.model_key
            || prior.source_root != capture.state.source_runtime.root
            || prior.settings != *settings
            || settings.loot_preview && prior.trinket_ownership.as_ref()
                != capture.state.steam_qualification.as_ref().and_then(|bound| bound.trinket_ownership())
        {
            return (none, vec![]);
        }
        let Some(first) = prior.routes.first().and_then(|r| r.legs.first()) else {
            return (none, vec![]);
        };
        if let Some(item) =
            observed_item.filter(|item| item.matches(first, prior.identity.probe_sequence))
        {
            return (
                json!({"last":"off_route","observed_item":item.item,"note":"已观察到使用补给，按实机重新计算"}),
                vec![],
            );
        }
        let used = capture
            .native_history
            .as_ref()
            .and_then(|h| h.skill_uses.as_ref())
            .and_then(|rows| {
                rows.iter().find(|row| {
                    row.actor == first.actor
                        && row.round == first.round
                        && row.cursor == first.cursor
                })
            });
        let observed_move = observed_move.filter(|movement| {
            used.is_none()
                && movement.from_probe == prior.identity.probe_sequence
                && movement.from_probe < identity.probe_sequence
                && movement.destination < 4
                && movement.actor_guid == first.actor.guid
                && movement.round == first.round
                && movement.cursor == first.cursor
        });
        let observed_skill = observed_skill.filter(|skill| {
            skill.from_probe == prior.identity.probe_sequence
                && skill.actor_guid == first.actor.guid
                && skill.round == first.round
                && skill.cursor == first.cursor
                && skill.target_guid != 0
                && used.is_some_and(|row| row.skill_hash == dd_data::dson013::hash(&skill.skill))
        });
        let action_observed = observed_move.is_some() || observed_skill.is_some();
        let actual = checkpoint(&capture.state);
        if actual == *prior.root {
            let mut routes = prior.routes.clone();
            for (index, route) in routes.iter_mut().enumerate() {
                route.reused = true;
                route.continued_from = Some(prior.selected_rank.unwrap_or(index + 1));
            }
            return (none, routes);
        }
        // A plan that finished late can precede several manual decisions.
        // Its first predicted interval must not be compared to a later turn.
        if capture.native_history.as_ref().and_then(|h| h.skill_uses.as_ref()).is_some_and(|rows| {
            rows.iter().any(|row| row.actor.side == Side::Heroes
                && (row.round, row.cursor) > (first.round, first.cursor)
                && (row.round, row.cursor) < (identity.round, identity.cursor))
        }) {
            return (none, vec![]);
        }
        let mut matched = false;
        let mut remaining = Vec::new();
        if capture.state.steam_qualification.is_some() && prior.routes.iter().any(|route|
            route.legs.first().and_then(|leg| leg.playback().steps.first()).is_some_and(|step| step["kind"] == "item"))
        {
            let actual_checkpoint = view::playback_hash(&capture.state);
            for (index, route) in prior.routes.iter().enumerate() {
                let leg = route.legs.first().unwrap();
                let consumed = leg.playback().steps.iter().take_while(|step| step["kind"] == "item")
                    .position(|step| step["after_checkpoint"].as_str() == Some(&actual_checkpoint));
                if let Some(consumed) = consumed {
                    let mut continuation = route.clone();
                    let mut updated = (**leg).clone();
                    Arc::make_mut(updated.details.get_mut().unwrap()).steps.drain(..=consumed);
                    updated.supplies = updated.supplies[consumed + 1..].into();
                    continuation.legs.replace_first(Some(Arc::new(updated)));
                    continuation.reused = true;
                    continuation.continued_from = Some(prior.selected_rank.unwrap_or(index + 1));
                    remaining.push(continuation);
                }
            }
            if !remaining.is_empty() {
                return (json!({"last":"match","note":"补给结算与路线一致"}), remaining);
            }
        }
        let mut same_skill = false;
        let mut confirmed_diff = None;
        let mut observed_route = false;
        let mut diff = None;
        let mut interval = None;
        for (index, r) in prior.routes.iter().enumerate() {
            let leg = r.legs.first().unwrap();
            if action_observed {
                if !observed_move.is_some_and(|m| m.matches(&leg.choice, leg.move_destination))
                    && !observed_skill.is_some_and(|s| s.matches(&leg.choice))
                {
                    continue;
                }
                observed_route = true;
            }
            // A partial leg may end before the next decision. Its checkpoint
            // is for display only and cannot be compared to phase 29.
            let expected = checkpoint(&leg.playback().after);
            if expected["phase"].as_u64() != Some(29) {
                continue;
            }
            if expected == actual {
                matched = true;
                if r.legs.len() > 1 {
                    let mut continuation = r.clone();
                    continuation.reused = true;
                    continuation.continued_from = Some(prior.selected_rank.unwrap_or(index + 1));
                    continuation.legs.replace_first(None);
                    continuation.lasting = continuation.lasting.saturating_sub(leg.harm.1);
                    continuation.doors = continuation.doors.saturating_sub(leg.harm.2);
                    continuation.deathblow_checks = continuation.deathblow_checks.saturating_sub(leg.harm.3);
                    continuation.afflictions = continuation.afflictions.saturating_sub(leg.harm.4);
                    remaining.push(continuation);
                }
                continue;
            }
            if action_observed {
                confirmed_diff = confirmed_diff.or_else(|| difference(Some(&expected), Some(&actual), ""));
                continue;
            }
            if let (Choice::Skill(id, _, _, unique), Some(used)) = (&leg.choice, used)
                && used.skill_hash == dd_data::dson013::hash(id)
            {
                same_skill = true;
                let field = difference(Some(&expected), Some(&actual), "");
                if capture.state.steam_qualification.is_some()
                    && (interval.is_none() || (*unique && confirmed_diff.is_none() && field.is_some()))
                {
                    interval = Some(json!({
                        "expected_rng": expected["rng"],
                        "actual_rng": actual["rng"],
                        "expected_reaction": expected["last_combat_reaction"],
                        "actual_reaction": actual["last_combat_reaction"],
                        "unit_difference": difference(Some(&expected["units"]), Some(&actual["units"]), "/units"),
                        "expected_battle_history": expected["battle_history"],
                        "actual_battle_history": actual["battle_history"],
                        "modeled_outcomes": leg.playback().steps.iter().take(8).map(|step| {
                            (&step["id"], step["targets"].as_array().into_iter().flatten().take(4)
                                .map(|target| (&target["guid"], &target["result"], &target["hp"], &target["stress"]))
                                .collect::<Vec<_>>())
                        }).collect::<Vec<_>>(),
                        "expected_steps": leg.playback().steps.iter().take(16)
                            .map(|step| (&step["round"], &step["id"], &step["actor_guid"]))
                            .collect::<Vec<_>>(),
                        "observed_uses": capture.native_history.as_ref().and_then(|history| history.skill_uses.as_ref())
                            .map(|rows| rows.iter().filter(|row| (row.round, row.cursor) >= (leg.round, leg.cursor)
                                    && (row.round, row.cursor) < (identity.round, identity.cursor))
                                .take(16).map(|row| (row.round, row.cursor, row.actor, row.skill_hash))
                                .collect::<Vec<_>>()),
                    }));
                }
                if *unique {
                    confirmed_diff = confirmed_diff.or_else(|| field.clone());
                }
                diff = diff.or(field);
            }
        }
        if matched {
            return (json!({"last":"match","saved_sample":false}), remaining);
        }
        if let Some(field) = confirmed_diff {
            return (
                json!({"last":"mismatch","field":field,"saved_sample":false,"interval":interval}),
                vec![],
            );
        }
        if same_skill {
            return (
                json!({"last":null,"field":diff,"interval":interval,"note":"实机技能相同，目标未确认，已按实机重算"}),
                vec![],
            );
        }
        if action_observed && observed_route {
            return (
                json!({"last":null,"note":"已观察到这次操作，候选停在下一决策点之前，已按实机重算"}),
                vec![],
            );
        }
        if used.is_some() || action_observed {
            return (json!({"last":"off_route"}), vec![]);
        }
        (none, vec![])
    }
}

fn terminal_difference(expected: &[TerminalHero], actual: &[TerminalHero]) -> Option<String> {
    if expected.len() != actual.len() {
        return Some(format!(
            "队伍人数（预计 {}，实机 {}）",
            expected.len(),
            actual.len()
        ));
    }
    for e in expected {
        let Some(a) = actual.iter().find(|a| a.guid == e.guid) else {
            return Some(format!("队伍缺少英雄 {}", e.guid));
        };
        for (name, before, after) in [
            ("生命", e.hp_bits, a.hp_bits),
            ("压力", e.stress_bits, a.stress_bits),
        ] {
            if before != after {
                return Some(format!(
                    "英雄 {} 的{name}（预计 {}，实机 {}）",
                    e.guid,
                    f32::from_bits(before),
                    f32::from_bits(after)
                ));
            }
        }
        if e.formation != a.formation {
            return Some(format!(
                "英雄 {} 的位置（预计 {}，实机 {}）",
                e.guid,
                e.formation.trailing_zeros() + 1,
                a.formation.trailing_zeros() + 1
            ));
        }
    }
    None
}

fn difference(old: Option<&Json>, new: Option<&Json>, prefix: &str) -> Option<String> {
    if old == new {
        return None;
    }
    if let (Some(a), Some(b)) = (old.and_then(Json::as_object), new.and_then(Json::as_object)) {
        for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
            if let Some(diff) = difference(a.get(key), b.get(key), &format!("{prefix}/{key}")) {
                return Some(diff);
            }
        }
    }
    if let (Some(a), Some(b)) = (old.and_then(Json::as_array), new.and_then(Json::as_array)) {
        for i in 0..a.len().max(b.len()) {
            if let Some(diff) = difference(a.get(i), b.get(i), &format!("{prefix}/{i}")) {
                return Some(diff);
            }
        }
    }
    let describe = |value: Option<&Json>| value.map_or_else(|| "缺失".into(), ToString::to_string);
    let (old, new) = (describe(old), describe(new));
    Some(
        format!("{prefix}（预计 {old}，实机 {new}）")
            .chars()
            .take(240)
            .collect(),
    )
}
