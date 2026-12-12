use super::*;
use super::long_fight::{Anchor, completion_frontier, expire_setups, first_win_frontier, repair_start};
use rayon::prelude::*;
use std::collections::VecDeque;
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

const FARM_SEGMENT_STEPS: usize = 20;
pub(super) const MEMORY_LIMIT_REASON: &str = "达到搜索内存预算";
#[cfg(feature = "long-combat-benchmark")]
pub(super) const DEEP_SCOUT_ONLY: &str = "DD_ROUTE_BENCHMARK_DEEP_SCOUT_ONLY";

#[cfg(windows)]
const DEFAULT_SEARCH_MEMORY_BYTES: usize = 2 * 1024 * 1024 * 1024;

pub(super) struct MemoryBudget {
    farm: bool,
    reached: AtomicBool,
    #[cfg(windows)]
    next_sample_ms: std::sync::atomic::AtomicU64,
    #[cfg(windows)]
    peak_private: std::sync::atomic::AtomicUsize,
    #[cfg(windows)]
    search_bytes: usize,
    #[cfg(windows)]
    system_reserve_bytes: u64,
}

impl Default for MemoryBudget {
    fn default() -> Self {
        Self {
            farm: false,
            reached: AtomicBool::new(false),
            #[cfg(windows)]
            next_sample_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(windows)]
            peak_private: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(windows)]
            search_bytes: std::env::var("DD_ROUTE_SEARCH_MEMORY_BYTES")
                .ok().and_then(|value| value.parse().ok()).unwrap_or(DEFAULT_SEARCH_MEMORY_BYTES),
            #[cfg(windows)]
            system_reserve_bytes: std::env::var("DD_ROUTE_SYSTEM_RESERVE_BYTES")
                .ok().and_then(|value| value.parse().ok()).unwrap_or(0),
        }
    }
}

impl MemoryBudget {
    pub(super) fn for_battle(farm:bool)->Self { Self{farm,..Self::default()} }
    fn reached(&self, _elapsed: Duration) -> bool {
        #[cfg(windows)]
        if !self.reached.load(Ordering::Relaxed) {
            let now = _elapsed.as_millis() as u64;
            let next = self.next_sample_ms.load(Ordering::Relaxed);
            if now >= next
                && self.next_sample_ms.compare_exchange(next, now + 4, Ordering::Relaxed, Ordering::Relaxed).is_ok()
            {
                let private = private_memory_bytes();
                self.peak_private.fetch_max(private, Ordering::Relaxed);
                if private >= self.search_bytes.saturating_sub(self.farm_reserve()) || (self.system_reserve_bytes > 0
                    && available_system_bytes().is_some_and(|bytes| bytes <= self.system_reserve_bytes))
                {
                    self.reached.store(true, Ordering::Relaxed);
                }
            }
        }
        self.reached.load(Ordering::Relaxed)
    }

    fn allows_widening(&self, _base: NonZeroU8, _wider: NonZeroU8) -> bool {
        #[cfg(windows)]
        {
            let current = private_memory_bytes() as u64;
            let peak = (self.peak_private.load(Ordering::Relaxed) as u64).max(current);
            let mut ceiling = self.search_bytes as u64;
            if self.system_reserve_bytes > 0 {
                let Some(available) = available_system_bytes() else { return false };
                ceiling = ceiling.min(current.saturating_add(available.saturating_sub(self.system_reserve_bytes)));
            }
            widening_fits_memory(peak, ceiling, _base, _wider)
        }
        #[cfg(not(windows))]
        { true }
    }

    fn affordable_width(&self, width: usize) -> usize {
        #[cfg(windows)]
        {
            let private = private_memory_bytes();
            let mut headroom = self.search_bytes.saturating_sub(private) as u64;
            if self.system_reserve_bytes > 0 {
                headroom = headroom.min(available_system_bytes().unwrap_or(0)
                    .saturating_sub(self.system_reserve_bytes));
            }
            // The previous peak includes the children of a whole layer. Scale
            // down before the next fan-out if less than that space is free.
            let margin = (self.search_bytes / 8).min(128 * 1024 * 1024) as u64;
            headroom = headroom.saturating_sub(margin);
            let peak = self.peak_private.load(Ordering::Relaxed).max(private).max(1) as u64;
            return ((width as u128 * u128::from(headroom.min(peak)) / u128::from(peak)) as usize).max(1);
        }
        #[cfg(not(windows))]
        { width }
    }

    pub(super) fn allows_cold_opening(&self, _parents: usize) -> bool {
        #[cfg(windows)] {
            // Measured cold search peaked near 2.4 MiB per opening slot.
            // Reserve room for two such layers and for in-flight allocations.
            let needed = _parents.saturating_mul(5 << 20).saturating_add(128 << 20);
            let private = private_memory_bytes();
            return self.search_bytes.saturating_sub(private) >= needed
                && (self.system_reserve_bytes == 0 || available_system_bytes().is_some_and(|a|
                    a.saturating_sub(self.system_reserve_bytes) >= needed as u64));
        }
        #[cfg(not(windows))] { false }
    }

    #[cfg(windows)]
    fn farm_reserve(&self) -> usize {
        if self.farm {(self.search_bytes/6).min(256 << 20)} else {0}
    }

    fn farm_width(&self, requested: usize, _cost: usize) -> usize {
        #[cfg(windows)]
        {
            let mut room=self.search_bytes.saturating_sub(private_memory_bytes());
            if self.system_reserve_bytes>0 {
                room=room.min(available_system_bytes().unwrap_or(0).saturating_sub(self.system_reserve_bytes) as usize);
            }
            let parents=room.saturating_sub(self.farm_reserve())/_cost.max(1);
            requested.min(parents.max(1))
        }
        #[cfg(not(windows))]
        {requested}
    }

    fn current_private(&self) -> usize {
        #[cfg(windows)] {private_memory_bytes()}
        #[cfg(not(windows))] {0}
    }

    fn hit_limit(&self) -> bool {
        self.reached.load(Ordering::Relaxed)
    }
}

// Project the peak in proportion to beam width and leave 25% on top of
// the estimate for larger layers and other applications. The live guard
// stays active throughout the pass even when this projection fits.
#[cfg(any(windows, test))]
fn widening_fits_memory(peak: u64, ceiling: u64, base: NonZeroU8, wider: NonZeroU8) -> bool {
    peak > 0 && u128::from(peak) * u128::from(wider.get()) * 5
        <= u128::from(ceiling) * u128::from(base.get()) * 4
}

#[cfg(windows)]
fn available_system_bytes() -> Option<u64> {
    #[repr(C)]
    struct MemoryStatus {
        length: u32,
        load: u32,
        total_physical: u64,
        available_physical: u64,
        total_commit: u64,
        available_commit: u64,
        total_virtual: u64,
        available_virtual: u64,
        available_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }

    let mut status = std::mem::MaybeUninit::<MemoryStatus>::zeroed();
    // GlobalMemoryStatusEx requires the structure size and fills the rest.
    unsafe {
        (*status.as_mut_ptr()).length = std::mem::size_of::<MemoryStatus>() as u32;
        if GlobalMemoryStatusEx(status.as_mut_ptr()) == 0 {
            return None;
        }
        let status = status.assume_init();
        Some(status.available_physical.min(status.available_commit))
    }
}

#[cfg(windows)]
fn private_memory_bytes() -> usize {
    #[repr(C)]
    struct ProcessMemoryCountersEx {
        size: u32,
        page_fault_count: u32,
        counters: [usize; 8],
        private_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCountersEx,
            size: u32,
        ) -> i32;
    }

    let size = std::mem::size_of::<ProcessMemoryCountersEx>() as u32;
    let mut counters = ProcessMemoryCountersEx {
        size, page_fault_count: 0, counters: [0; 8], private_usage: 0,
    };
    // The buffer matches PROCESS_MEMORY_COUNTERS_EX and remains live for the call.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) } != 0 {
        counters.private_usage
    } else {
        0
    }
}

static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();

pub(super) fn pool(workers: usize) -> Option<&'static rayon::ThreadPool> {
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .ok()
    })
    .as_ref()
}

/// Discard losers only after the coordinator has fixed the exact ordering.
/// Destroying a fork releases many copy-on-write blocks. Join the same pool
/// before sampling memory or allocating the next layer.
pub(in crate::route_search) fn discard_after<T: Send>(rows: &mut Vec<T>, keep: usize) {
    if rows.len().saturating_sub(keep) >= 64
        && let Some(Some(pool)) = POOL.get()
    {
        pool.install(|| rows.par_drain(keep..).with_min_len(4).for_each(drop));
    } else {
        rows.truncate(keep);
    }
}

pub(super) enum Expansion {
    RecoveryLimit,
    RoundLimit,
    DepthLimit,
    TimeLimit,
    Refused(String),
    Children {
        children: Vec<Route>,
        reasons: Vec<String>,
        count: usize,
        incumbent_cuts: usize,
        postponed_risky: usize,
        timed_out: bool,
    },
}

pub(super) struct Search<'a> {
    pub memory: &'a MemoryBudget,
    pub game: &'a GameData,
    pub resolver: &'a Resolver<'a>,
    pub settings: &'a Settings,
    pub boss: bool,
    pub stable_boss_search: bool,
    pub generic_loot: bool,
    pub recovery_death_limit: Option<usize>,
    pub incumbent_harm: Option<Harm>,
    pub postpone_risky: bool,
    pub adaptive_risk: bool,
    pub completion_targets: Option<&'a [ActorKey]>,
    pub diverse_width: Option<usize>,
    pub track_setups: bool,
    pub anchor: Option<&'a Anchor>,
    pub boss_pressure: bool,
    pub adaptive_search: bool,
    pub widening: bool,
    pub first_win_only: bool,
    pub avoid_new_harm: bool,
    pub start: Instant,
    pub budget: Duration,
    pub scale: Scale,
}

fn try_pass(safe_move: bool, only_move_or_pass: bool, stalling: bool) -> bool {
    !safe_move || (only_move_or_pass && !stalling)
}

enum Outcomes {
    One(Result<Route, String>),
    Branched(Vec<Result<Route, String>>, bool),
    TimedOut,
}

impl Outcomes {
    fn consume(self, mut record: impl FnMut(Result<Route, String>)) -> bool {
        match self {
            Self::One(result) => {
                record(result);
                false
            }
            Self::Branched(results, cutoff) => {
                results.into_iter().for_each(record);
                cutoff
            }
            Self::TimedOut => true,
        }
    }
}

impl Search<'_> {
    fn use_incumbent_pruning(&self) -> bool {
        self.track_setups && self.adaptive_risk
    }

    fn time_reason(&self) -> &'static str {
        if self.memory.hit_limit() {
            MEMORY_LIMIT_REASON
        } else if self.completion_targets.is_some() {
            "达到长线搜胜时间预算"
        } else if self.widening {
            "达到自动加宽时间预算"
        } else if self.scale == Scale::Classic {
            "达到初轮搜索时间预算"
        } else {
            "达到搜索耗时上限"
        }
    }

    pub fn timed_out(&self) -> bool {
        let elapsed = self.start.elapsed();
        elapsed >= self.budget || self.memory.reached(elapsed)
    }

    pub fn layer(
        &self,
        routes: Vec<Route>,
        workers: usize,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Vec<(Route, Expansion)>, String> {
        // The coordinator alone calls the client's cancellation hook. Each job
        // owns its output slot so scheduling cannot reorder ties or pruning draws.
        let mut rows: Vec<_> = routes.into_iter().map(|route| (route, None)).collect();
        if workers > 1
            && let Some(pool) = pool(workers)
        {
            let stopped = AtomicBool::new(false);
            // With many parents already in flight, keep the children local
            // to their parent. Narrow layers need action-level parallelism.
            let split_actions = rows.len() < pool.current_num_threads() * 2;
            let (done, wait) = mpsc::sync_channel(1);
            pool.in_place_scope(|scope| {
                let rows = &mut rows;
                let stopped = &stopped;
                scope.spawn(move |_| {
                    rows.par_iter_mut().for_each(|(route, result)| {
                        *result =
                            self.expand(route, &|| stopped.load(Ordering::Relaxed), Some(stopped), split_actions);
                    });
                    let _ = done.send(());
                });
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    wait.recv_timeout(Duration::from_millis(4))
                {
                    if cancelled() {
                        stopped.store(true, Ordering::Relaxed);
                    }
                }
            });
            if cancelled() {
                return Err("局面或设置已变化，本次搜索已停止".into());
            }
        } else {
            for (route, result) in &mut rows {
                *result = self.expand(route, cancelled, None, false);
            }
        }
        rows.into_iter()
            .map(|(route, result)| {
                result
                    .map(|expansion| (route, expansion))
                    .ok_or_else(|| "局面或设置已变化，本次搜索已停止".into())
            })
            .collect()
    }

    fn expand(
        &self,
        route: &Route,
        cancelled: &dyn Fn() -> bool,
        parallel: Option<&AtomicBool>,
        split_actions: bool,
    ) -> Option<Expansion> {
        if cancelled() {
            return None;
        }
        if self.recovery_death_limit.is_some_and(|deaths| route.summary.dead() >= deaths)
            && !route.state().actors.iter().chain(&route.state().detached_actors)
                .any(|actor| actor.key.side == Side::Monsters && actor.hero.is_some())
        {
            return Some(Expansion::RecoveryLimit);
        }
        let phases = 1 + route.state().input_context.monster_death_class_changes;
        let depth = self.scale.depth(route.tail.is_some()).saturating_mul(phases);
        if !self.settings.allows_round(route.state().source_runtime.round, route.summary.round) {
            return Some(Expansion::RoundLimit);
        }
        if self.settings.round_limit.is_none() && !self.scale.is_farm() && self.completion_targets.is_none() && !route.loot_choice && route.legs.len() >= depth {
            return Some(Expansion::DepthLimit);
        }
        if self.timed_out() {
            return Some(Expansion::TimeLimit);
        }
        let stalling = !self.boss
            && (route.tail.is_some() || (route.legs.is_empty() && route.summary.enemies == 1));
        let can_pass = route.loot_choice || stalling
            && (!self.scale.is_farm() && self.settings.loot_preview
                || route.summary.deficit() + route.summary.stress() > 0);
        let Choices {
            actions: ops,
            skipped: mut reasons,
            matrix,
        } = match choices(route.state(), self.game, route.legs.is_empty(), can_pass) {
            Ok(choices) => choices,
            Err(reason) => return Some(Expansion::Refused(reason)),
        };
        // Pass is last in the qualification order and depends on earlier moves.
        let only_move_or_pass = !ops.iter().any(|choice| matches!(choice, Choice::Skill(..)));
        let mut ops = ops;
        let pass = if ops.last() == Some(&Choice::Pass) {
            ops.pop()
        } else {
            None
        };
        let player_targets = route.state().actors.iter().any(|actor| actor.key.side == Side::Monsters
            && actor.definition.skills.iter().any(|skill| skill.tactical.boss.user_selected));
        let attempt = |op: Choice, supplies: &[supplies::Supply], prepared: Option<&PreparedSupplies>| {
            let is_move = matches!(op, Choice::Move(_));
            let cutoff = || self.timed_out() || parallel.is_some_and(|stop| stop.load(Ordering::Relaxed));
            let mut fork = None;
            let mut follow = |targets: &[ActorKey]| grow_prepared(route, op.clone(), &matrix,
                self.game, self.resolver, self.boss, self.settings, only_move_or_pass, supplies, targets, prepared, false, player_targets.then_some(&mut fork));
            if cutoff() { return (is_move, Outcomes::TimedOut); }
            let allowed = match follow(&[]) {
                Ok(route) => return (is_move, Outcomes::One(Ok(route))),
                Err(GrowError::Refused(reason)) => return (is_move, Outcomes::One(Err(reason))),
                Err(GrowError::NeedsMonsterTarget(allowed)) => allowed,
            };
            let mut plans = allowed.into_iter().rev().map(|target| vec![target]).collect::<Vec<_>>();
            let mut results = Vec::new();
            while let Some(targets) = plans.pop() {
                if cutoff() {
                    return (is_move, Outcomes::Branched(results, true));
                }
                match follow(&targets) {
                    Ok(route) => results.push(Ok(route)),
                    Err(GrowError::Refused(reason)) => results.push(Err(reason)),
                    Err(GrowError::NeedsMonsterTarget(allowed)) => {
                        plans.extend(allowed.into_iter().rev().map(|target| {
                            let mut plan = targets.clone();
                            plan.push(target);
                            plan
                        }));
                    }
                }
            }
            (is_move, Outcomes::Branched(results, false))
        };
        let move_is_safe = |child: &Route| {
            child.stop.is_none()
                && child.harm() == route.harm()
                && child.summary.deficit() <= route.summary.deficit() + 120
                && child.summary.stress() <= route.summary.stress() + 150
        };
        let mut children = Vec::with_capacity(ops.len());
        let mut count = 0;
        let mut safe_move = false;
        let mut timed_out = false;
        let mut record = |(is_move, outcomes): (bool, Outcomes)| {
            let cutoff = outcomes.consume(|result| {
                count += 1;
                match result {
                    Err(reason) => reasons.push(reason),
                    Ok(child) => {
                        safe_move |= is_move && move_is_safe(&child);
                        children.push(child);
                    }
                }
            });
            timed_out |= cutoff;
            !cutoff
        };
        if split_actions && let Some(stopped) = parallel {
            let outcomes: Vec<_> = ops
                .par_iter()
                .with_min_len(2)
                .map(|op| {
                    if stopped.load(Ordering::Relaxed) {
                        (false, Outcomes::TimedOut)
                    } else {
                        attempt(op.clone(), &[], None)
                    }
                })
                .collect();
            for outcome in outcomes {
                if !record(outcome) {
                    break;
                }
            }
        } else {
            for op in &ops {
                if cancelled() {
                    return None;
                }
                if !record(attempt(op.clone(), &[], None)) {
                    break;
                }
            }
        }
        if cancelled() {
            return None;
        }
        if !timed_out
            && (route.loot_choice || try_pass(safe_move, only_move_or_pass, stalling))
            && let Some(pass) = pass.clone()
        {
            let (_, outcomes) = attempt(pass, &[], None);
            timed_out |= outcomes.consume(|result| {
                count += 1;
                match result {
                    Ok(child) => children.push(child),
                    Err(reason) => reasons.push(reason),
                }
            });
        }
        let forecast_risk = children.iter().any(|child| child.stop.is_none())
            && children.iter().filter(|child| child.stop.is_none()).all(supplies::dangerous);
        if !timed_out && (self.boss || supplies::dangerous(route) || forecast_risk) {
            use supplies::Supply;
            let carries_crimson_supply = route.state().party.slots.iter().any(|slot| {
                slot.item.as_ref().is_some_and(|item| item.item_type == "estate"
                    && matches!(item.id.as_str(), "the_blood" | "the_cure"))
            });
            let vampire = carries_crimson_supply && route.state().current_actor()
                .is_ok_and(|hero| self.resolver.hero_vampire(route.state(), hero).unwrap_or(false));
            let available = [Supply::HolyWater, Supply::DogTreats, Supply::Bandage, Supply::Antivenom,
                             Supply::SnakeScale, Supply::TheBlood, Supply::TheCure]
                .into_iter()
                .filter(|supply| vampire || !matches!(supply, Supply::TheBlood | Supply::TheCure))
                .filter(|supply| supply.available(route.state(), self.game, self.settings))
                .collect::<Vec<_>>();
            for bits in 1..(1 << available.len()) {
                let items = available.iter().enumerate().filter_map(|(index, &supply)|
                    (bits & (1 << index) != 0).then_some(supply)).collect::<Vec<_>>();
                if self.timed_out() { timed_out = true; break; }
                let prepared = prepare_supplies(route, self.game, &items, false);
                let mut safe_move_with_items = false;
                for choice in ops.iter().chain(&pass) {
                    if cancelled() { return None; }
                    if *choice == Choice::Pass
                        && (!only_move_or_pass || !try_pass(safe_move_with_items, only_move_or_pass, stalling))
                    {
                        continue;
                    }
                    let (is_move, outcomes) = match &prepared {
                        Ok(prepared) => attempt(choice.clone(), &items, prepared.as_ref()),
                        Err(reason) => (false, Outcomes::One(Err(reason.clone()))),
                    };
                    if outcomes.consume(|result| {
                        count += 1;
                        match result {
                            Ok(child) => {
                                safe_move_with_items |= is_move && move_is_safe(&child);
                                children.push(child);
                            }
                            Err(reason) => reasons.push(reason),
                        }
                    }) {
                        timed_out = true;
                        break;
                    }
                }
                if timed_out { break; }
            }
        }
        if timed_out {
            reasons.insert(0, self.time_reason().into());
        }
        // Keep terminal siblings for the boss safe-finish rule and stopped
        // siblings for normal diagnostics. Drop other proven losers before
        // the coordinator collects the entire parallel layer of battle states.
        let before = children.len();
        if self.use_incumbent_pruning() && let Some(best) = self.incumbent_harm {
            children.retain(|r| r.ended || r.stop.is_some() || can_match_harm(r, best));
        }
        let incumbent_cuts = before - children.len();
        let eligible = children.len();
        if self.postpone_risky {
            children.retain(|r| r.ended || r.stop.is_some() || !r.added_risk_since(route));
        }
        Some(Expansion::Children {
            incumbent_cuts,
            postponed_risky: eligible - children.len(),
            children,
            reasons,
            count,
            timed_out,
        })
    }
}

pub(super) struct Explored {
    pub scale: Scale,
    pub finished: Vec<Route>,
    pub first_win_at: Option<Duration>,
    pub partial: Vec<Route>,
    pub boundary: Vec<Route>,
    pub time_reason: &'static str,
    pub refusals: BTreeSet<String>,
    pub attempts: usize,
    pub merged: usize,
    pub farm_checkpoints: usize,
    pub opening_pruned: BTreeSet<Choice>,
    pub pruned: bool,
    pub setup_cuts: usize,
    pub incumbent_cuts: usize,
    pub expired_parents: usize,
    pub pressure_policy: Option<&'static str>,
    pub postponed_risky: usize,
    pub memory_trims: usize,
    pub reward_complete: bool,
    pub repair_stalled: bool,
    pub repair_window: Option<(u32, u32)>,
    pub recovery_limited: bool,
    pub widening_memory_limited: bool,
    pub depth_limited: bool,
    pub timed_out: bool,
}

fn accept_calm_finishes(phases: &mut [Explored], initial: &Summary, settings: &Settings) -> bool {
    // A safe win can still leave substantial stress recovery on the table.
    // Restrict this shortcut to parties starting with little stress and to
    // endings where even the most stressed hero has at most 25 points left.
    if initial.exposed() || initial.stress() > 200 * initial.heroes.len() as i32 { return false; }
    let calm = |r: &Route| r.safe_ending() && !r.summary.exposed()
        && r.summary.remaining_dot_tenths() == 0 && r.supply_count() == 0
        && r.summary.hp() >= initial.hp() - 30 && r.summary.stress() <= initial.stress() + 50
        && (!settings.loot_preview || r.loot.is_some())
        && r.summary.heroes.iter().all(|h| initial.heroes.iter().any(|old| old.key == h.key
            && h.hp_tenths >= old.hp_tenths - 30 && h.stress <= 250 && h.stress <= old.stress + 50));
    // Limit the cost of testing the early exit. If this sample is inconclusive
    // we continue searching; all qualifying routes are retained on success.
    let required = settings.max_routes.clamp(1, 3);
    let candidates: Vec<_> = phases.iter().flat_map(|p| &p.finished)
        .filter(|r| calm(r)).take(128).collect();
    if candidates.len() < required || completed_order(candidates, settings.loot_preview).len() < required {
        return false;
    }
    // The witness ends the search. Keep other finished drops for the final ranking.
    phases[0].pressure_policy = Some("verified_calm_finish");
    true
}

fn preserves_serious_outcome(candidate: Harm, reference: Harm) -> bool {
    candidate.0 < reference.0 || (candidate.0 == reference.0 && candidate.1 <= reference.1
        && candidate.2 <= reference.2 && candidate.3 <= reference.3 && candidate.4 <= reference.4)
}

fn best_finished_harm(phases: &[Explored]) -> Option<Harm> {
    phases.iter().flat_map(|phase| &phase.finished).map(Route::harm).min()
}

// The final plan discards all higher-harm endings before ranking HP, stress,
// loot or opening alternatives. These four event counters can only grow.
// Leave deaths at zero in the bound, including when a hero is off the board.
fn can_match_harm(route: &Route, best: Harm) -> bool {
    (0, route.lasting, route.doors, route.deathblow_checks, route.afflictions) <= best
}

fn widening_budget(
    base: NonZeroU8, elapsed: Duration, budget: Duration, cost: Duration,
) -> Option<(NonZeroU8, Duration)> {
    let wider = base.get().saturating_mul(2).min(40);
    let estimate = cost.mul_f64(f64::from(wider) / f64::from(base.get()));
    // Keep one observed pass worth of headroom for variability and publication.
    (wider > base.get() && cost > Duration::ZERO
        && estimate.saturating_add(cost) <= budget.saturating_sub(elapsed))
        .then(|| (NonZeroU8::new(wider).unwrap(), elapsed.saturating_add(estimate)))
}

fn completion_targets(root: &Route) -> Vec<ActorKey> {
    root.state().actors.iter()
        .filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none() && !actor.is_corpse())
        .map(|actor| actor.key)
        .collect()
}

fn first_choices(routes: &[Route]) -> BTreeSet<Choice> {
    routes.iter().filter_map(|route| route.legs.first().map(|leg| leg.choice.clone())).collect()
}

fn diversity_gap(phases: &[Explored]) -> bool {
    let mut settled = BTreeSet::new();
    let mut safe = false;
    for route in phases.iter().flat_map(|phase| &phase.finished) {
        if route.harm() == (0, 0, 0, 0, 0) {
            safe = true;
        }
        if let Some(first) = route.legs.first() {
            settled.insert(&first.choice);
        }
    }
    !safe || phases.iter().any(|phase| phase.opening_pruned.iter().any(|choice| !settled.contains(choice)))
}

// Only spend a further pass on a recovered party if it could save another hero.
// Evaluate complete passes, so a short early win cannot crowd out a longer recovery.
fn recovered_party(
    phases: &[Explored], initial: &Summary, max_routes: usize, widened: bool,
) -> Option<(usize, bool)> {
    let finished = || phases.iter().flat_map(|phase| &phase.finished);
    let has_safe = finished().any(Route::safe_ending);
    let eligible = || finished().filter(|route| !has_safe || route.safe_ending());
    let best = eligible().min_by_key(|route| rank(route))?;
    let (deaths, lasting, doors, checks, afflictions) = best.harm();
    if (lasting, doors, checks, afflictions) != (0, 0, 0, 0)
        || best.summary.remaining_dot_tenths() != 0
        || best.supply_count() > usize::from(deaths > 0)
    {
        return None;
    }
    let mut survivors = 0;
    let mut deficit = 0;
    let mut stress_gain = 0;
    for hero in best.summary.heroes.iter().filter(|hero| !hero.dead) {
        let before = initial.heroes.iter().find(|before| before.key == hero.key)?;
        if hero.door || (hero.affliction && !before.affliction) {
            return None;
        }
        survivors += 1;
        deficit += hero.deficit;
        stress_gain += before.stress - hero.stress;
    }
    if survivors == 0 {
        return None;
    }
    // With little stress left, healing is the main remaining opportunity.
    let recovered = if best.summary.stress() <= 50 {
        deficit <= 30
    } else {
        stress_gain >= 40 * survivors && (deficit <= 30 * survivors
            || (widened && deaths == 0 && best.summary.hp() >= initial.hp()))
    };
    if !recovered {
        return None;
    }
    // Use the same non-dominated alternatives as the published plan. Multiple
    // useful outcomes can share their first action, particularly in a boss fight.
    let same_harm = eligible().filter(|route| route.harm() == best.harm());
    if completed_order(same_harm, false).len() < max_routes {
        return None;
    }
    // Only curtail the optional retry for one loss that occurred on the
    // same decision as the player's target selection. A later unrelated
    // death still gets all of the ordinary attempts to save that hero.
    let chosen_losses = deaths == 1 && best.summary.heroes.iter().find(|hero| hero.dead)
        .is_some_and(|victim| {
            let mut previous_deaths = initial.dead();
            best.legs.ordered().into_iter().any(|leg| {
                let selected = leg.harm.0 > previous_deaths
                    && leg.monster_targets.as_ref() == [victim.key];
                previous_deaths = leg.harm.0;
                selected
            })
        });
    Some((deaths, chosen_losses))
}

impl Search<'_> {
    pub(super) fn loot_endings(
        &self,
        best: &Route,
        workers: usize,
        prefix_len: usize,
        known_endings: &[Route],
        root: impl FnOnce() -> Route,
        cancelled: &impl Fn() -> bool,
        publish_finish: &mut impl FnMut(&Route, usize) -> Result<(), String>,
    ) -> Result<(Vec<Route>, usize), String> {
        let tail_width = 48;
        let mut frontier = vec![if prefix_len == 0 {
            root()
        } else {
            let legs = best.legs.prefix(prefix_len);
            let prefix = legs.last().unwrap();
            let state = Arc::clone(&prefix.playback().after);
            let (_, lasting, doors, deathblow_checks, afflictions) = prefix.harm;
            let summary = summary(&state, self.resolver, None)?;
            let tail = (!self.boss && summary.enemies == 1).then(|| Tail::new(&summary));
            Route {
                active: Some(state),
                loot_inventory: None,
                farm_boss_won: false,
                summary,
                legs,
                lasting,
                doors,
                deathblow_checks,
                afflictions,
                ended: false,
                reused: false,
                continued_from: None,
                tail,
                skipped_finish: None,
                loot: None,
                ..best.clone()
            }
        }];
        let first_round = frontier[0].state().source_runtime.round;
        frontier[0].loot_choice = true;
        let mut finished = BTreeMap::<Loot, Route>::new();
        let mut record = |mut route: Route, attempts| {
            if safe_loot_finish(&route) {
                route.loot_choice = true;
                let key = route.loot.as_ref().unwrap();
                let cost = |r: &Route| (r.summary.round, r.legs.len(), r.supply_count(), r.summary.battle_loss());
                if finished.get(key).is_none_or(|old| cost(&route) < cost(old)) {
                    publish_finish(&route, attempts)?;
                    finished.insert(key.clone(), route.archived());
                }
            }
            Ok::<_, String>(())
        };
        let locked = best.legs.prefix(prefix_len);
        for route in known_endings {
            // Siblings already settled by the main search are free candidates.
            // Shared legs establish the identical action prefix and RNG history.
            if route.legs.len() > prefix_len && (prefix_len == 0
                || route.legs.prefix(prefix_len).last().zip(locked.last()).is_some_and(|(a, b)| Arc::ptr_eq(a, b))) {
                record(route.clone(), 0)?;
            }
        }
        let mut attempts = 0;
        let mut deferred = Vec::new();
        while !frontier.is_empty() && !self.timed_out() {
            let mut next = Vec::new();
            for (_, expansion) in self.layer(std::mem::take(&mut frontier), workers, cancelled)? {
                let Expansion::Children { children, count, .. } = expansion else { continue };
                attempts += count;
                for child in children {
                    if child.stop.is_some() || child.state().input_context.loot_harm_seen || child.harm() != (0, 0, 0, 0, 0)
                        || !self.settings.allows_round(first_round, child.summary.round) {
                        continue;
                    }
                    if !child.ended {
                        next.push(child);
                    } else {
                        record(child, attempts)?;
                    }
                }
            }
            if self.timed_out() {
                break;
            }
            next = crate::route_search::equivalence::merge(next);
            next.sort_by_cached_key(rank);
            // Prefer different Rules states without discarding combat states
            // that share the seed but can still reach different future draws.
            let mut seeds = BTreeSet::new();
            let mut repeated = Vec::new();
            for child in next {
                if frontier.len() < tail_width && seeds.insert(child.state().rng.state("Rules")?) {
                    frontier.push(child);
                } else {
                    repeated.push(child);
                }
            }
            let fill = (tail_width - frontier.len()).min(repeated.len());
            frontier.extend(repeated.drain(..fill));
            // Resume a deferred sibling if the preferred continuations run out.
            // Exact equivalents have already been merged; seed alone is not a merge key.
            deferred.extend(repeated.into_iter().rev());
            if frontier.is_empty() {
                frontier.extend((0..tail_width).map_while(|_| deferred.pop()));
            }
        }
        // The timer may expire with thousands of exact siblings in reserve.
        // Join their destruction before ranking and hydrating the winners.
        discard_after(&mut deferred, 0);
        Ok((finished.into_values().collect(), attempts))
    }

    pub(super) fn passes(
        &self,
        root: Route,
        workers: usize,
        seed: PruningRng,
        cancelled: &impl Fn() -> bool,
        incumbent: &mut Option<(Route, Duration, u8)>,
        publish_finish: &mut impl FnMut(&Route, usize) -> Result<(), String>,
    ) -> Result<Vec<Explored>, String> {
        let requested = self.settings.search_width;
        if !self.adaptive_search || self.settings.round_limit.is_some()
            || root.state().steam_qualification.is_none() || requested.get() == 1
        {
            return self.pressure_passes(root, workers, seed, cancelled, publish_finish);
        }
        let one = NonZeroU8::MIN;
        let farm = root.state().input_context.farm_wave.is_some();
        let deep_scout = !farm && self.stable_boss_search && root.summary.enemy_hp > root.summary.hp();
        let scout = Search {
            scale: if farm { Scale::Farm(one) } else { Scale::Extended(one) },
            budget: self.budget / 4,
            first_win_only: true,
            ..*self
        };
        let first = if deep_scout {
            scout.diverse_first_win(&root, workers, seed, 16, self.budget / 2, cancelled, publish_finish)?
        } else {
            scout.explore_with_progress(
                vec![root.clone()], workers, seed, false, cancelled, publish_finish,
            )?
        };
        #[cfg(feature = "long-combat-benchmark")]
        if std::env::var_os(DEEP_SCOUT_ONLY).is_some() {
            if !deep_scout {
                return Err("The frozen state did not qualify for the requested deep scout.".into());
            }
            return Ok(vec![first]);
        }
        let mut phases = vec![first];
        let mut measured_width = one;
        if !deep_scout && phases[0].finished.is_empty() && self.stable_boss_search && !scout.timed_out() {
            if farm {
                measured_width = NonZeroU8::new(2).unwrap();
                let pressure = Search { scale: Scale::Farm(measured_width), boss_pressure: true, ..scout };
                phases.push(pressure.explore_with_progress(
                    vec![root.clone()], workers, seed, false, cancelled, publish_finish,
                )?);
            } else {
                scout.complete_long_fight(&root, &[], &mut phases, workers, seed, cancelled, publish_finish)?;
            }
        }
        if root.state().loot_rolls.is_some() && phases.iter().any(|p| p.finished.iter().any(ready_to_lock)) {
            return Ok(phases);
        }
        let mut width = requested;
        if let Some((win, found_at)) = phases.iter().find_map(|phase|
            Some((phase.finished.first()?.clone(), phase.first_win_at?))) {
            // The shared action history is sufficient to reconstruct the incumbent.
            // Discard unfinished states before estimating what the wider pass can use.
            for phase in &mut phases {
                phase.partial.clear();
                phase.boundary.clear();
            }
            // A repair uses its own fixed-size frontier, so its peak does not
            // scale with the scout multiplier. Size a fresh opening from free memory.
            let repair = !farm && phases.iter().any(|p| p.repair_window.is_some());
            let fits = |w| if repair && cfg!(windows) {
                self.memory.allows_cold_opening(Scale::Extended(w).width(1, false))
            } else {
                self.memory.allows_widening(measured_width, w)
            };
            while width > measured_width && !fits(width) {
                width = NonZeroU8::new(width.get() - 1).unwrap();
            }
            let can_widen = width > measured_width && !self.timed_out();
            let lost_hero = win.summary.dead() > root.summary.dead();
            *incumbent = Some((win, found_at, if can_widen { width.get() } else { 0 }));
            if !can_widen {
                phases[0].widening_memory_limited = width == measured_width && width < requested;
                // A first-win scout stops as soon as it sees a victory, even
                // one with deaths. Keep that fallback, but if memory alone
                // prevents widening, run the normal survivor search at the
                // measured width under the same deadline and memory checks.
                if farm || !lost_hero || !phases[0].widening_memory_limited {
                    return Ok(phases);
                }
            }
        }
        if self.timed_out() { return Ok(phases); }
        let mut settings = self.settings.clone();
        settings.search_width = width;
        let wide = Search { settings: &settings, scale: Scale::Extended(width), ..*self };
        if !farm && self.stable_boss_search
            && incumbent.as_ref().is_some_and(|(win, _, _)| !win.safe_ending())
        {
            let elapsed = self.start.elapsed();
            let safe = Search { avoid_new_harm: true, track_setups: true,
                budget: elapsed + self.budget.saturating_sub(elapsed) / 2, ..wide };
            let pass = safe.explore_with_progress(vec![root.clone()], workers, seed, false, cancelled, publish_finish)?;
            let improved = pass.finished.iter().any(Route::safe_ending);
            phases.push(pass);
            if improved || self.timed_out() { return Ok(phases); }
        }
        phases.extend(wide.pressure_passes(root.clone(), workers, seed, cancelled, publish_finish)?);
        if deep_scout {
            // The ordinary phases can exhaust their frontier or sub-budget
            // long before the user's deadline. Spend the spare time trying
            // wider versions of the depth-first search, while it still has
            // an unresolved first victory.
            for width in [24, 32] {
                if self.timed_out() || phases.iter().any(|pass| !pass.finished.is_empty()) {
                    break;
                }
                phases.push(scout.diverse_first_win(&root, workers, seed, width, self.budget, cancelled, publish_finish)?);
            }
        }
        Ok(phases)
    }

    fn diverse_first_win(
        &self, root: &Route, workers: usize, seed: PruningRng, width: usize,
        budget: Duration, cancelled: &impl Fn() -> bool,
        publish_finish: &mut impl FnMut(&Route, usize) -> Result<(), String>,
    ) -> Result<Explored, String> {
        let targets = completion_targets(root);
        let deep = Search {
            completion_targets: Some(&targets),
            diverse_width: Some(width),
            budget,
            ..*self
        };
        let pass = deep.explore_with_progress(vec![root.clone()], workers, seed, false, cancelled, publish_finish)?;
        #[cfg(feature = "long-combat-benchmark")]
        if std::env::var_os("DD_ROUTE_BENCHMARK_FIRST_WIN").is_some() {
            eprintln!("DD_ROUTE_DEEP_SCOUT {}", serde_json::json!({
                "width": width,
                "seconds": self.start.elapsed().as_secs_f64(),
                "timelines": pass.attempts,
                "max_partial_round": pass.partial.iter().map(|r| r.summary.round).max(),
                "finished": pass.finished.len(),
                "timed_out": pass.timed_out,
            }));
        }
        Ok(pass)
    }

    fn pressure_passes(
        &self,
        root: Route,
        workers: usize,
        seed: PruningRng,
        cancelled: &impl Fn() -> bool,
        publish_finish: &mut impl FnMut(&Route, usize) -> Result<(), String>,
    ) -> Result<Vec<Explored>, String> {
        if !self.adaptive_search || self.settings.round_limit.is_some()
            || root.state().steam_qualification.is_none() || root.state().input_context.farm_wave.is_some()
        {
            return self.search_passes(root, workers, seed, cancelled, publish_finish);
        }
        let conservative = Search { adaptive_risk: false, ..*self };
        if root.summary.exposed() {
            let mut phases = conservative.search_passes(root, workers, seed, cancelled, publish_finish)?;
            if let Some(p) = phases.first_mut() { p.pressure_policy = Some("exposed_party"); }
            return Ok(phases);
        }
        let mut phases = self.search_passes(root.clone(), workers, seed, cancelled, publish_finish)?;
        if !phases.iter().any(|p| p.incumbent_cuts > 0 || p.postponed_risky > 0 || p.expired_parents > 0) {
            return Ok(phases);
        }
        if phases.iter().any(|p| p.finished.iter().any(Route::safe_ending)) {
            phases[0].pressure_policy = Some("safe_win_verified");
            return Ok(phases);
        }
        // A narrow or wide beam can both find a risky win. Recheck it against
        // the original sampling with the same seed and the reserved time.
        if self.timed_out() {
            phases[0].pressure_policy = Some("reference_budget_exhausted");
            return Ok(phases);
        }
        if phases.iter().any(|p| !p.finished.is_empty()) {
            for p in &mut phases { p.partial.clear(); p.boundary.clear(); }
        }
        let mut reference = conservative.search_passes(root, workers, seed, cancelled, publish_finish)?;
        if let Some(harm) = best_finished_harm(&reference) {
            for p in &mut phases { p.finished.retain(|r| preserves_serious_outcome(r.harm(), harm)); }
            reference[0].pressure_policy = Some("risky_win_rechecked");
        } else if let Some(p) = reference.first_mut() {
            p.pressure_policy = Some("reference_incomplete");
        }
        phases.extend(reference);
        Ok(phases)
    }

    fn search_passes(
        &self,
        root: Route,
        workers: usize,
        seed: PruningRng,
        cancelled: &impl Fn() -> bool,
        publish_finish: &mut impl FnMut(&Route, usize) -> Result<(), String>,
    ) -> Result<Vec<Explored>, String> {
        if root.state().input_context.farm_wave.is_some() {
            let search = Search { scale: Scale::Farm(self.settings.search_width), ..*self };
            let mut phases = Vec::new();
            if root.state().input_context.farm_boss_search.is_some() {
                // Give the direct-boss search an opening pass. Leave the
                // original pruning policy its own pass and share one deadline
                // and memory budget across both.
                let pressure = Search { boss_pressure: true, budget: self.budget / 3, ..search };
                if !pressure.timed_out() {
                    phases.push(pressure.explore_with_progress(
                        vec![root.clone()], workers, seed, false, cancelled, publish_finish,
                    )?);
                }
            }
            if phases.is_empty() || !search.timed_out() {
                phases.push(search.explore_with_progress(
                    vec![root], workers, seed, false, cancelled, publish_finish,
                )?);
            }
            return Ok(phases);
        }
        if self.settings.round_limit.is_some() {
            return Ok(vec![self.explore_with_progress(vec![root], workers, seed, false, cancelled, publish_finish)?]);
        }
        // All deadlines use the original start time. Reserve at least three
        // quarters of the search budget for longer lines and extra openings.
        let initial = Search {
            scale: Scale::Classic,
            budget: self.start.elapsed() + self.budget.saturating_sub(self.start.elapsed()) / 4,
            ..*self
        };
        let mut classic = initial.explore_with_progress(vec![root.clone()], workers, seed, false, cancelled, publish_finish)?;
        if classic.finished.iter().any(ready_to_lock) { return Ok(vec![classic]); }
        let widen = classic.pruned || classic.timed_out;
        let boundary = std::mem::take(&mut classic.boundary);
        let mut phases = vec![classic];
        let has_safe_ending = |phases: &[Explored]| {
            phases.iter().any(|phase| phase.finished.iter().any(Route::safe_ending))
        };
        let steam = self.adaptive_search && root.state().steam_qualification.is_some();
        let allow_recovery_stop = steam && !self.settings.loot_preview
            && self.settings.search_width.get() == 1;
        let recovery_limit = |phases: &[Explored], widened| {
            if allow_recovery_stop {
                recovered_party(phases, &root.summary, self.settings.max_routes.clamp(1, 10), widened)
            } else { None }
        };
        let needs_completion = steam && phases[0].finished.is_empty()
            && (phases[0].depth_limited || boundary.iter().any(|r| r.summary.round.saturating_sub(root.summary.round) >= SETUP_ROUNDS));
        // A narrow ordinary pass is cheap. Preserve the routes it can already
        // finish before spending the remaining budget on an aggressive scout.
        let long_fight = needs_completion && self.settings.search_width.get() > 1;
        if self.adaptive_risk && steam
            && accept_calm_finishes(&mut phases, &root.summary, self.settings) {
            return Ok(phases);
        }
        let elapsed = self.start.elapsed();
        // When the ordinary pass cannot finish, reserve time to check the
        // conservative outcome in case every aggressive win costs a hero event.
        let remaining = self.budget.saturating_sub(elapsed);
        let search = Search { budget: if needs_completion && self.adaptive_risk {
            elapsed + remaining / 2
        } else { self.budget }, ..*self };
        if long_fight && !search.timed_out() {
            search.complete_long_fight(&root, &boundary, &mut phases, workers, seed, cancelled, publish_finish)?;
            if phases.iter().any(|pass|pass.repair_stalled) {
                return Ok(phases);
            }
        }
        let mut extra_seed = seed;
        if !boundary.is_empty() && !search.memory.hit_limit() {
            // Resume the simulated battle and RNG at each cutoff. Give these
            // proven prefixes priority over exploring a different opening.
            let recovery = recovery_limit(&phases, false);
            if recovery.is_some_and(|(deaths, _)| deaths == 0) {
                phases.last_mut().unwrap().recovery_limited = true;
                return Ok(phases);
            }
            let resumed = Search { incumbent_harm: best_finished_harm(&phases), track_setups: long_fight, recovery_death_limit: recovery.map(|(deaths, _)| deaths), ..search };
            phases.push(resumed.explore_with_progress(boundary, workers, seed, has_safe_ending(&phases), cancelled, publish_finish)?);
        }
        if phases.iter().any(|p| p.finished.iter().any(ready_to_lock)) { return Ok(phases); }
        if widen && steam && self.generic_loot && self.settings.loot_preview
            && !root.summary.exposed() && root.summary.heroes.iter().all(|h|h.stress==0
                && h.view.hp_max.is_some_and(|max|f64::from(h.hp_tenths)>=(10.0*max).round()))
            && phases.iter().all(|p|!p.timed_out) && self.sampled_rewards(&phases,&root) {
            phases[0].reward_complete=true;
            return Ok(phases);
        }
        if widen && !search.memory.hit_limit() {
            let limit = recovery_limit(&phases, false).map(|(deaths, _)| deaths);
            if limit == Some(0) {
                phases.last_mut().unwrap().recovery_limited = true;
                return Ok(phases);
            }
            let focused = Search { incumbent_harm: best_finished_harm(&phases), track_setups: long_fight, recovery_death_limit: limit, ..search };
            let rerun_started = Instant::now();
            let elapsed = search.start.elapsed();
            let probe_time = search.budget.saturating_sub(elapsed) / 4;
            // With a real all-survivor win in hand, first try improving it
            // without storing the risky reserve. That reserve cannot produce
            // a clean finish. If the clean search needs it, repeat the same
            // beam with its original seed and the reserve enabled.
            let probe = focused.use_incumbent_pruning() && !has_safe_ending(&phases)
                && focused.incumbent_harm.is_some_and(|harm| harm.0 == 0)
                && probe_time >= elapsed;
            if probe {
                let clean = Search { postpone_risky: true, budget: elapsed + probe_time, ..focused };
                let pass = clean.explore_with_progress(vec![root.clone()], workers, seed, false, cancelled, publish_finish)?;
                phases.push(pass);
            } else {
                phases.push(focused.explore_with_progress(vec![root.clone()], workers, seed, has_safe_ending(&phases), cancelled, publish_finish)?);
            }
            let elapsed = search.start.elapsed();
            let observed_cost = rerun_started.elapsed();
            if !needs_completion && search.adaptive_risk && steam
                && accept_calm_finishes(&mut phases, &root.summary, search.settings) {
                return Ok(phases);
            }
            if steam && !phases.iter().any(|p| p.finished.iter().any(ready_to_lock))
                && let Scale::Extended(base) = search.scale
                && let Some((width, budget)) = widening_budget(base, elapsed, search.budget, observed_cost)
                && phases.last().is_some_and(|phase| phase.pruned && !phase.timed_out)
                && diversity_gap(&phases)
            {
                let recovery = recovery_limit(&phases, true);
                // Once a full-width pass looking for fewer losses has exhausted its beam,
                // skip the speculative double-width retry for a player-selected sacrifice.
                let searched_for_survivors = recovery.is_some_and(|(deaths, chosen_losses)| {
                    chosen_losses && limit == Some(deaths)
                });
                let limit = recovery.map(|(deaths, _)| deaths);
                if limit == Some(0) || searched_for_survivors {
                    phases.last_mut().unwrap().recovery_limited = true;
                    return Ok(phases);
                }
                if search.memory.allows_widening(base, width) {
                    let adaptive = Search { incumbent_harm: best_finished_harm(&phases), track_setups: long_fight, scale: Scale::Extended(width), budget, widening: true, recovery_death_limit: limit, ..search };
                    phases.push(adaptive.explore_with_progress(
                        vec![root.clone()], workers, PruningRng(extra_seed.next()), has_safe_ending(&phases), cancelled, publish_finish
                    )?);
                } else {
                    phases.last_mut().unwrap().widening_memory_limited = true;
                }
            }
        }
        if search.stable_boss_search {
            let mut retry_seeds = extra_seed;
            // An exhausted beam can finish long before the wall-clock
            // budget. Resample pruned branches before publishing a prefix.
            for _ in 0..3 {
                if search.timed_out() || phases.iter().any(|phase| !phase.finished.is_empty())
                    || !phases.last().is_some_and(|phase| phase.pruned)
                {
                    break;
                }
                let retry_seed = PruningRng(retry_seeds.next());
                phases.push(search.explore_with_progress(vec![root.clone()], workers, retry_seed, false, cancelled, publish_finish)?);
            }
        }
        if needs_completion && !long_fight && !search.timed_out()
            && phases.iter().all(|phase| phase.finished.is_empty())
        {
            let fallback = phases.iter().flat_map(|phase| &phase.partial)
                .min_by_key(|r| (r.harm(), r.summary.enemy_hp, r.summary.battle_loss())).cloned();
            search.complete_long_fight(&root, fallback.as_slice(), &mut phases, workers, seed, cancelled, publish_finish)?;
        }
        Ok(phases)
    }

    fn sampled_rewards(&self, phases:&[Explored], root:&Route)->bool {
        let mut full=BTreeSet::new();
        let mut counts=BTreeMap::<Loot,u8>::new();
        let mut other=BTreeMap::<Loot,Vec<&Route>>::new();
        for r in phases.iter().flat_map(|p|&p.finished).filter(|r|r.safe_ending()) {
            let (Some(items),Some(inv))=(&r.loot,&r.loot_inventory) else {return false};
            let net=newly_earned_loot(items,&inv.transferred).into_owned();
            let count=counts.entry(net.clone()).or_default();
            *count=count.saturating_add(1);
            if fully_recovered_loot(r,&root.summary) {full.insert(net);}
            else {other.entry(net).or_default().push(r);}
        }
        let goal=2*self.settings.max_routes.clamp(1,10);
        let covers=|a:&Loot,b:&Loot|b.iter().all(|(k,v)|a.get(k).copied().unwrap_or(0)>=*v);
        if counts.values().filter(|&&n|n<4).take(2).count()>1 {return false;}
        if full.len()<goal || full.iter().filter(|old|!full.iter().any(|got|got!=*old && covers(got,old))).take(goal).count()<goal {
            return false;
        }
        other.retain(|old,_|!full.iter().any(|got|covers(got,old)));
        if other.is_empty() {return true;}
        if other.len()!=1 {return false;}
        let Ok(rules)=loot_priority::Rules::load(self.game,root.state()) else {return false};
        other.into_values().flatten().all(|r|rules.evaluate(r.loot_inventory.as_ref().unwrap(),
            r.loot.as_ref().unwrap(),self.settings)==loot_priority::Score::default())
    }

    fn complete_long_fight(
        &self,
        root: &Route,
        boundary: &[Route],
        phases: &mut Vec<Explored>,
        workers: usize,
        seed: PruningRng,
        cancelled: &impl Fn() -> bool,
        publish_finish: &mut impl FnMut(&Route, usize) -> Result<(), String>,
    ) -> Result<(), String> {
        let targets = completion_targets(root);
        let elapsed = self.start.elapsed();
        let completion = Search { completion_targets: Some(&targets), track_setups: true,
            budget: elapsed + self.budget.saturating_sub(elapsed) / 3, ..*self };
        phases.push(completion.explore_with_progress(vec![root.clone()], workers, seed, false, cancelled, publish_finish)?);
        let elapsed = self.start.elapsed();
        let repair_deadline = elapsed + self.budget.saturating_sub(elapsed) / 3;
        let tight_boss = self.stable_boss_search && self.generic_loot
            && root.summary.enemies == 1 && root.summary.enemy_hp > root.summary.hp()
            && !self.memory.allows_cold_opening(self.scale.width(1,false).saturating_mul(2));
        let mut tried = Vec::new();
        while tried.len() < 3 && self.start.elapsed() < repair_deadline && !self.memory.hit_limit() {
            let incumbent = phases.iter().flat_map(|p| &p.finished).min_by_key(|r| rank(r));
            if !tried.is_empty() && incumbent.is_some_and(Route::safe_ending) { break; }
            let promising = incumbent.or_else(|| boundary.iter().min_by_key(|r| {
                (r.harm(), r.summary.enemy_hp, r.summary.battle_loss())
            }));
            let Some(route) = promising else { break };
            let Some((prefix, anchor)) = repair_start(self, root, route, &targets, &tried, cancelled)? else { break };
            let previous = incumbent.map(|route|route.harm());
            let repair = Search { incumbent_harm: best_finished_harm(phases), anchor: Some(&anchor), budget: repair_deadline, ..completion };
            phases.push(repair.explore_with_progress(vec![prefix], workers, seed, false, cancelled, publish_finish)?);
            tried.push(anchor);
            // Stop spending reserve when a full local repair of a costly win
            // produces only strictly worse irreversible outcomes.
            if tight_boss && let Some(best) = previous
                && best.0 == 0 && best != (0,0,0,0,0)
                && phases.iter().flat_map(|p|&p.finished).any(|r|r.harm()==best
                    && (!self.settings.loot_preview || r.loot.is_some()))
                && let Some(pass)=phases.last_mut()
                && !pass.timed_out && pass.memory_trims==0
                && pass.repair_window.is_some_and(|(a,b)|b.saturating_sub(a)>=SETUP_ROUNDS)
                && !pass.finished.is_empty() && pass.finished.iter().all(|r|{
                    let h=r.harm();
                    h!=best && h.0>=best.0 && h.1>=best.1 && h.2>=best.2
                        && h.3>=best.3 && h.4>=best.4
                }) {
                pass.repair_stalled=true;
                break;
            }
        }
        Ok(())
    }

    fn explore_with_progress(
        &self,
        mut frontier: Vec<Route>,
        workers: usize,
        mut rng: PruningRng,
        mut safe_ending_found: bool,
        cancelled: &impl Fn() -> bool,
        publish_finish: &mut impl FnMut(&Route, usize) -> Result<(), String>,
    ) -> Result<Explored, String> {
        let boss = self.boss;
        let settings = self.settings;
        let capped = settings.round_limit.is_some();
        let lock_loot = frontier.first().is_some_and(|r| r.state().loot_rolls.is_some());
        let first_round = frontier.first().map_or(0, |route| route.state().source_runtime.round);
        let farm = self.scale.is_farm();
        let farm_boss_start = frontier.first().filter(|route| route.state().input_context.farm_boss_search.is_some())
            .map(|route| route.summary.battle_loss());
        let deferred_width = match self.scale {
            Scale::Classic => 12,
            Scale::Farm(multiplier) => 20 * usize::from(multiplier.get()),
            Scale::Extended(_) => 20,
        };
        let mut setup_cuts = 0;
        let mut expired_parents = 0;
        let mut postponed_risky = 0;
        let mut incumbent_cuts = 0;
        let mut best_harm = self.incumbent_harm;
        let repair_window = self.anchor.and_then(|a| frontier.first().map(|r| (r.summary.round, a.round)));
        let mut victory_depth = None;
        let mut memory_trims = 0;
        // Reclaiming the risky reserve must not perturb the lottery for the
        // still viable main beam.
        let mut reserve_rng = PruningRng(rng.0 ^ 0x6a09e667f3bcc909);
        let mut segment_end = FARM_SEGMENT_STEPS;
        let mut farm_checkpoints = 0;
        let mut boundary = Vec::new();
        let mut finished = Vec::new();
        let mut best_earlier_finish: Option<Route> = None;
        let mut first_win_at = None;
        let mut partial = Vec::new();
        let mut deferred = Vec::new();
        // Save exact sibling states in layer order. A stalled deep beam can
        // revisit an earlier choice without re-simulating the shared prefix.
        let mut deep_alternatives = VecDeque::new();
        let mut deep_retries = 0;
        let mut refusals = BTreeSet::new();
        let opening_end = frontier.first().map_or(0, |route| route.state().source_runtime.round.saturating_add(2));
        let steam = self.adaptive_search
            && frontier.first().is_some_and(|route| route.state().steam_qualification.is_some());
        let regulate_width = steam && !farm && !capped;
        let regulate_farm=steam && farm && !capped;
        // Reserve two simultaneous expansions for each slot. Update the
        // estimate from the largest observed per-parent allocation in this pass.
        let mut farm_parent_cost=1usize<<20;
        let mut attempts = 0;
        let mut merged = 0;
        let mut opening_pruned = BTreeSet::new();
        let mut pruned = false;
        let mut depth_limited = false;
        let mut timed_out = false;
        'layers: while !frontier.is_empty() {
            if self.use_incumbent_pruning() {
                // Resumed boundaries and delayed alternatives may bypass the
                // usual next-layer expiry check. Check before simulating actions.
                let expired = expire_setups(&mut frontier, self.completion_targets.unwrap_or(&[]));
                expired_parents += expired;
                setup_cuts += expired;
                if let Some(best) = best_harm {
                    let before = frontier.len();
                    frontier.retain(|route| can_match_harm(route, best));
                    incumbent_cuts += before - frontier.len();
                }
            }
            let mut next = Vec::new();
            let parents=frontier.len();
            let before=if regulate_farm {self.memory.current_private()} else {0};
            let layer = Search { incumbent_harm: best_harm, ..*self };
            let expanded=layer.layer(frontier,workers,cancelled)?;
            if regulate_farm {
                let bytes=self.memory.current_private().saturating_sub(before);
                let burst=bytes.div_ceil(parents.max(1)).saturating_mul(2);
                farm_parent_cost=farm_parent_cost.max(burst);
            }
            for (route, expansion) in expanded {
                let (children, reasons) = match expansion {
                    Expansion::RecoveryLimit | Expansion::RoundLimit => continue,
                    Expansion::DepthLimit => {
                        depth_limited = true;
                        if self.scale == Scale::Classic {
                            save_partial(&mut partial, route.clone(), "达到初轮路线深度预算");
                            boundary.push(route);
                        } else {
                            save_partial(&mut partial, route, "达到路线深度预算");
                        }
                        continue;
                    }
                    Expansion::TimeLimit => {
                        timed_out = true;
                        if self.scale == Scale::Classic {
                            save_partial(&mut partial, route.clone(), self.time_reason());
                            boundary.push(route);
                        } else {
                            save_partial(&mut partial, route, self.time_reason());
                        }
                        continue;
                    }
                    Expansion::Refused(reason) => {
                        refusals.insert(reason.clone());
                        save_partial(&mut partial, route, &reason);
                        continue;
                    }
                    Expansion::Children {
                        children,
                        reasons,
                        count,
                        incumbent_cuts: discarded,
                        postponed_risky: postponed,
                        timed_out: cut_short,
                    } => {
                        attempts += count;
                        if cut_short {
                            timed_out = true;
                            if self.scale == Scale::Classic {
                                boundary.push(route.clone());
                            }
                        }
                        incumbent_cuts += discarded;
                        postponed_risky += postponed;
                        if discarded + postponed > 0 && children.is_empty() { continue; }
                        (children, reasons)
                    }
                };
                for reason in reasons.iter().take(4) {
                    if refusals.len() < 12 {
                        refusals.insert(reason.clone());
                    }
                }
                if children.is_empty() {
                    save_partial(
                        &mut partial,
                        route,
                        reasons
                            .first()
                            .map(String::as_str)
                            .unwrap_or("没有可确认的行动"),
                    );
                    continue;
                }
                let safe_finish = children
                    .iter()
                    .filter(|r| r.ended && r.stop.is_none() && r.harm() == route.harm()
                        && r.supply_count() == route.supply_count()
                        && settings.allows_round(first_round, r.summary.round))
                    .map(|r| (r.summary.round, r.summary.battle_loss()))
                    .min_by_key(|&(round, loss)| (loss, round));
                for mut child in children {
                    if self.avoid_new_harm && child.harm() > route.harm() {
                        continue;
                    }
                    if let Some(anchor) = self.anchor {
                        let last = child.legs.last().expect("expanded child has a leg");
                        child.played_anchor |= last.round == anchor.round && last.actor == anchor.actor
                            && last.choice.same_gesture(&anchor.choice);
                        if !child.played_anchor && child.summary.round > anchor.round && !child.ended {
                            continue;
                        }
                    }
                    if !settings.allows_round(first_round, child.summary.round) {
                        continue;
                    }
                    if child.ended && child.stop.is_none() {
                        if farm || capped || child.finish_allowed(settings.loot_preview) {
                            #[cfg(feature = "long-combat-benchmark")]
                            if finished.is_empty() && std::env::var_os("DD_ROUTE_BENCHMARK_FIRST_WIN").is_some() {
                                eprintln!("DD_ROUTE_FIRST_WIN {}", serde_json::json!({
                                    "seconds": self.start.elapsed().as_secs_f64(),
                                    "diverse_deep_width": self.diverse_width,
                                    "round": child.summary.round,
                                    "decisions": child.legs.len(),
                                    "deaths": child.summary.dead(),
                                    "deaths_door": child.doors,
                                    "deathblow_checks": child.deathblow_checks,
                                    "afflictions": child.afflictions,
                                    "hp_tenths_end": child.summary.hp(),
                                    "stress_tenths_end": child.summary.stress(),
                                }));
                            }
                            publish_finish(&child, attempts)?;
                            if self.use_incumbent_pruning() {
                                let harm = child.harm();
                                best_harm = Some(best_harm.map_or(harm, |best| best.min(harm)));
                            }
                            safe_ending_found |= child.safe_ending();
                            finished.push(child.archived());
                            if self.first_win_only {
                                first_win_at = Some(self.start.elapsed());
                                pruned = true;
                                break 'layers;
                            }
                        }
                        continue;
                    }
                    // Preserve same-round improvements without farming an
                    // extra Boss round once a safe finish is available.
                    if boss && safe_finish.is_some_and(|(round, _)| child.summary.round > round) {
                        continue;
                    }
                    if route.tail.is_some() && child.skipped_finish.is_none() {
                        child.skipped_finish = safe_finish;
                    }
                    if let Some(reason) = child.stop.take() {
                        save_partial(&mut partial, child, &reason);
                    } else if self.completion_targets.is_none() && !capped && child.added_risk_since(&route) {
                        if !safe_ending_found {
                            deferred.push(child);
                        }
                    } else {
                        next.push(child);
                    }
                }
            }
            if lock_loot && finished.iter().any(ready_to_lock) {
                break;
            }
            if best_harm != layer.incumbent_harm && let Some(best) = best_harm {
                let before = deferred.len() + next.len();
                deferred.retain(|route| can_match_harm(route, best));
                next.retain(|route| can_match_harm(route, best));
                incumbent_cuts += before - deferred.len() - next.len();
            }
            if safe_ending_found && !(farm && settings.farm_segmented_search) {
                // Whole-fight search never reopens these riskier prefixes
                // once it has a safe finish. Release their combat states now.
                discard_after(&mut deferred, 0);
            }
            // Delayed high-risk alternatives otherwise accumulate full battle states
            // across every layer. Keep a bounded reserve for unresolved long fights.
            if regulate_farm && deferred.len()>deferred_width {
                let cap=self.memory.farm_width(deferred_width*4,farm_parent_cost);
                if cap<deferred_width*4 && deferred.len()>2*cap {
                    let pending=std::mem::take(&mut deferred);
                    deferred=retain(pending,cap,true,false,steam,self.boss_pressure,self.track_setups,&mut reserve_rng);
                    memory_trims+=1;
                    pruned=true;
                }
            }
            if regulate_width && deferred.len() > 2 * deferred_width {
                let reserve = self.memory.affordable_width(deferred_width * 8);
                if reserve < deferred_width * 8 && deferred.len() > 2 * reserve {
                    let pending = std::mem::take(&mut deferred);
                    deferred = retain(pending, reserve, true, false, steam, self.boss_pressure, self.track_setups, &mut reserve_rng);
                    memory_trims += 1;
                    pruned = true;
                }
            }
            if !capped && let Some(baseline) = farm_boss_start
                && finished.iter().any(|ending| ending.safe_ending()
                    && ending.farm_boss_won
                    && ending.summary.battle_loss() <= baseline)
            {
                break;
            }
            if !capped && farm && settings.farm_segmented_search && !self.memory.hit_limit() {
                finished.sort_by_cached_key(rank);
                finished.truncate(1);
                // Within a segment the starting burden is shared, so ordering
                // endpoints by burden also orders their net battle loss.
                let checkpoint = next.iter().chain(&deferred)
                    .filter(|route| route.legs.len() == segment_end)
                    .min_by_key(|route| rank(route));
                if let Some(winner) = checkpoint {
                    if finished.first().is_some_and(|ending| rank(ending) <= rank(winner)) {
                        break;
                    }
                    if let Some(ending) = finished.pop()
                        && best_earlier_finish.as_ref().is_none_or(|best| rank(&ending) < rank(best))
                    {
                        best_earlier_finish = Some(ending);
                    }
                    frontier = vec![winner.clone()];
                    // Only the committed endpoint continues, including its
                    // original RNG and the already selected actions.
                    safe_ending_found = false;
                    partial.clear();
                    discard_after(&mut deferred, 0);
                    segment_end += FARM_SEGMENT_STEPS;
                    farm_checkpoints += 1;
                    continue;
                }
            }
            if self.track_setups {
                setup_cuts += expire_setups(&mut next, self.completion_targets.unwrap_or(&[]));
            }
            let generated = next.len();
            let next = if steam { crate::route_search::equivalence::merge(next) } else { next };
            merged += generated - next.len();
            if let Some(targets) = self.completion_targets {
                let depth = next.first().map_or(0, |r| r.legs.len());
                if !finished.is_empty() && depth >= *victory_depth.get_or_insert(depth) + 4 {
                    break;
                }
                let round = next.iter().map(|r| r.summary.round).min().unwrap_or(first_round);
                let setup = self.anchor.is_some_and(|a| round <= a.round);
                let width = self.diverse_width.unwrap_or(if setup { 64 } else { 32 });
                let affordable = self.memory.affordable_width(width);
                if affordable < width { memory_trims += 1; }
                pruned |= next.len() > affordable;
                frontier = if self.diverse_width.is_some() {
                    let keep_reserve = affordable == width
                        && self.memory.affordable_width(2 * width) == 2 * width;
                    if !keep_reserve {
                        deep_alternatives.clear();
                    }
                    let capacity = if keep_reserve { 2 * width } else { affordable };
                    let mut selected = first_win_frontier(next, targets, capacity);
                    if selected.len() > width {
                        if deep_alternatives.len() == 24 {
                            deep_alternatives.pop_front();
                        }
                        deep_alternatives.push_back(selected.split_off(width));
                    }
                    if selected.is_empty() && !self.timed_out() {
                        // Alternate revisiting an earlier setup and working
                        // back from the closest discarded continuation.
                        let saved = if deep_retries % 3 == 0 {
                            deep_alternatives.pop_front()
                        } else {
                            deep_alternatives.pop_back()
                        };
                        if let Some(saved) = saved {
                            deep_retries += 1;
                            selected = saved;
                        }
                    }
                    selected
                } else {
                    completion_frontier(next, targets, affordable, setup)
                };
                continue;
            }
            let (early, mut tail): (Vec<_>, Vec<_>) =
                next.into_iter().partition(|r| r.tail.is_none());
            let depth = early.first().map_or(0, |r| r.legs.len());
            let requested_width = self.scale.width(depth, !boss && finished.is_empty());
            let width = if regulate_farm { self.memory.farm_width(requested_width,farm_parent_cost) } else if regulate_width { self.memory.affordable_width(requested_width) } else {requested_width};
            if width < requested_width { memory_trims += 1; }
            let requested_tail = self.scale.recovery_width(early.is_empty());
            let tail_width = if regulate_width { self.memory.affordable_width(requested_tail) } else { requested_tail };
            if early.len() > width || tail.len() > tail_width {
                pruned = true;
            }
            let opening = steam && early.first().is_some_and(|r| r.summary.round < opening_end);
            let openings = if opening && early.len() > width {
                first_choices(&early)
            } else {
                BTreeSet::new()
            };
            frontier = retain(
                early, width, (!boss || self.stable_boss_search) && finished.is_empty(),
                opening, steam, self.boss_pressure, self.track_setups, &mut rng,
            );
            if !openings.is_empty() {
                let kept = first_choices(&frontier);
                opening_pruned.extend(openings.difference(&kept).cloned());
            }
            if tail.len() > tail_width {
                let best_recovery = tail.iter().enumerate().min_by_key(|(_, r)| {
                    let t = r.tail.as_ref().unwrap();
                    (
                        r.harm(),
                        r.supply_count(),
                        std::cmp::Reverse(t.improved_rounds),
                        !t.improves(r.summary.stress(), r.summary.deficit()),
                        r.summary.health(),
                    )
                });
                if let Some((i, _)) = best_recovery {
                    frontier.push(tail.swap_remove(i));
                }
                frontier.extend(retain(tail, tail_width - 1, false, false, steam, false, self.track_setups, &mut rng));
            } else {
                frontier.extend(tail);
            }
            if frontier.is_empty()
                && !deferred.is_empty()
                && !safe_ending_found
                && !self.timed_out()
            {
                let generated = deferred.len();
                let candidates = std::mem::take(&mut deferred);
                let candidates = if steam { crate::route_search::equivalence::merge(candidates) } else { candidates };
                merged += generated - candidates.len();
                pruned |= candidates.len() > deferred_width;
                frontier = retain(candidates, deferred_width, false, false, steam, self.boss_pressure, self.track_setups, &mut rng);
            }
        }
        if !deferred.is_empty() && !safe_ending_found && !(self.first_win_only && !finished.is_empty()) {
            timed_out = true;
            for route in deferred {
                save_partial(&mut partial, route, self.time_reason());
            }
        }
        if let Some(ending) = best_earlier_finish {
            finished.push(ending);
        }
        Ok(Explored {
            first_win_at,
            scale: self.scale,
            finished,
            partial,
            boundary,
            time_reason: self.time_reason(),
            refusals,
            attempts,
            merged,
            farm_checkpoints,
            opening_pruned,
            pruned,
            setup_cuts,
            incumbent_cuts,
            expired_parents,
            pressure_policy: None,
            postponed_risky,
            memory_trims,
            reward_complete: false,
            repair_stalled: false,
            repair_window,
            recovery_limited: self.recovery_death_limit.is_some(),
            widening_memory_limited: false,
            depth_limited,
            timed_out,
        })
    }
}

#[cfg(test)]
mod memory_tests {
    use super::*;

    #[test]
    fn retirement_keeps_the_exact_prefix_and_drops_each_loser_once() {
        use std::sync::atomic::AtomicUsize;
        struct Item<'a>(usize, &'a AtomicUsize);
        impl Drop for Item<'_> {
            fn drop(&mut self) { self.1.fetch_add(1, Ordering::Relaxed); }
        }
        let _ = pool(std::thread::available_parallelism().map_or(1, usize::from));
        for keep in [0, 5, 192, 193, 256, 257] {
            let dropped = AtomicUsize::new(0);
            let mut rows: Vec<_> = (0..256).map(|i| Item(i, &dropped)).collect();
            discard_after(&mut rows, keep);
            assert!(rows.iter().map(|v| v.0).eq(0..keep.min(256)));
            assert_eq!(dropped.load(Ordering::Relaxed), 256 - keep.min(256));
            drop(rows);
            assert_eq!(dropped.load(Ordering::Relaxed), 256);
        }
    }

    #[test]
    fn high_pressure_comparison_preserves_each_serious_event_count() {
        let reference = (0, 4, 6, 11, 1);
        assert!(!preserves_serious_outcome((0, 4, 5, 15, 2), reference));
        assert!(preserves_serious_outcome((0, 4, 5, 10, 1), reference));
        assert!(preserves_serious_outcome(reference, reference));
        assert!(preserves_serious_outcome(reference, (1, 0, 0, 0, 0)));
    }

    #[test]
    fn widening_respects_the_available_ceiling_and_keeps_margin() {
        let base = NonZeroU8::new(8).unwrap();
        let wider = NonZeroU8::new(16).unwrap();
        assert!(widening_fits_memory(400, 1000, base, wider));
        assert!(!widening_fits_memory(401, 1000, base, wider));
        assert!(!widening_fits_memory(0, 1000, base, wider));
        assert!(!widening_fits_memory(u64::MAX, u64::MAX, base, wider));
    }
}
