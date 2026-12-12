use super::expansion::Search;
use super::*;
use std::collections::VecDeque;

#[derive(PartialEq, Eq)]
pub(super) struct Anchor {
    pub round: u32,
    pub actor: ActorKey,
    pub choice: Choice,
}

fn primary_hp(route: &Route, targets: &[ActorKey]) -> i64 {
    if targets.is_empty() {
        return 0;
    }
    let state = route.state();
    state
        .actors
        .iter()
        .filter(|actor| !actor.is_corpse() && targets.contains(&actor.key))
        .filter_map(|actor| state.hp(actor.key).ok())
        .map(|hp| (hp.max(0.0) * 10.0).round() as i64)
        .sum()
}

// Keep exact round-start battle states (including RNG) only for the one line
// under repair. No state from the incumbent suffix is spliced onto a new prefix.
pub(super) fn repair_start(
    search: &Search<'_>,
    root: &Route,
    route: &Route,
    targets: &[ActorKey],
    tried: &[Anchor],
    cancelled: &impl Fn() -> bool,
) -> Result<Option<(Route, Anchor)>, String> {
    let mut cursor = root.clone();
    let mut starts: VecDeque<Route> = VecDeque::new();
    let mut best = None;
    let mut best_gain = 0;
    for leg in route.legs.ordered() {
        if cancelled() {
            return Err("局面或设置已变化，本次搜索已停止".into());
        }
        if search.timed_out() {
            break;
        }
        let round = cursor.summary.round;
        if starts.back().is_none_or(|r| r.summary.round != round) {
            starts.push_back(cursor.clone());
        }
        while starts
            .front()
            .is_some_and(|r| r.summary.round < round.saturating_sub(SETUP_ROUNDS))
        {
            starts.pop_front();
        }
        let matrix = crate::route_qualification::for_route_state(cursor.state(), search.game)?;
        let prepared = prepare_supplies(&cursor, search.game, &leg.supplies, false)?;
        let after = grow_prepared(
            &cursor,
            leg.choice.clone(),
            &matrix,
            search.game,
            search.resolver,
            search.boss,
            search.settings,
            !leg.optional_pass,
            &leg.supplies,
            &leg.monster_targets,
            prepared.as_ref(),
            false,
            None,
        )
        .map_err(GrowError::reason)?;
        let before_hp = primary_hp(&cursor, targets);
        let after_hp = primary_hp(&after, targets);
        let gain = 4 * (before_hp - after_hp)
            + i64::from(cursor.summary.enemy_hp - after.summary.enemy_hp)
            + i64::from(cursor.summary.battle_loss() - after.summary.battle_loss())
            + if before_hp > 0 && after_hp == 0 {
                2000
            } else {
                0
            };
        if gain > best_gain
            && round > root.summary.round
            && !tried
                .iter()
                .any(|a| a.round == round && a.actor == leg.actor && a.choice == leg.choice)
        {
            best_gain = gain;
            best = Some((
                starts.front().unwrap().clone(),
                Anchor {
                    round,
                    actor: leg.actor,
                    choice: leg.choice.clone(),
                },
            ));
        }
        cursor = after;
    }
    Ok(best)
}

// Expire a protected alternative relative to its own first selection. Compare
// only within the same battle round and completed transformation count.
pub(super) fn expire_setups(routes: &mut Vec<Route>, targets: &[ActorKey]) -> usize {
    if !routes.iter().any(|r| {
        r.setup_trial
            .as_ref()
            .is_some_and(|trial| trial.expired(r.summary.round))
    }) {
        return 0;
    }
    let stage = |r: &Route| {
        (
            r.summary.round,
            r.state().input_context.monster_death_class_changes,
        )
    };
    let mut leaders = BTreeMap::new();
    for r in routes.iter() {
        let key = (
            r.harm(),
            r.summary.enemies,
            primary_hp(r, targets),
            r.summary.enemy_hp,
            r.summary.deficit(),
            r.summary.stress(),
            r.supply_count(),
        );
        let leader = leaders.entry(stage(r)).or_insert(key);
        if key < *leader {
            *leader = key;
        }
    }
    let size = routes.len();
    routes.retain_mut(|r| {
        let Some(trial) = &r.setup_trial else {
            return true;
        };
        if !trial.expired(r.summary.round) {
            return true;
        }
        let (harm, enemies, primary, enemy_hp, deficit, stress, supplies) = leaders[&stage(r)];
        let (d, l, doors, checks, afflictions) = r.harm();
        let no_more_harm = harm.0 <= d
            && harm.1 <= l
            && harm.2 <= doors
            && harm.3 <= checks
            && harm.4 <= afflictions;
        let own_primary = primary_hp(r, targets);
        let dominated = no_more_harm
            && enemies <= r.summary.enemies
            && primary <= own_primary
            && enemy_hp <= r.summary.enemy_hp
            && deficit <= r.summary.deficit()
            && stress <= r.summary.stress()
            && supplies <= r.supply_count()
            && (enemy_hp < r.summary.enemy_hp
                || deficit < r.summary.deficit()
                || stress < r.summary.stress()
                || harm < r.harm());
        let stalled = r.summary.enemy_hp >= trial.enemy_hp && r.summary.battle_loss() >= trial.burden
            && r.state().input_context.monster_death_class_changes == trial.phase_changes
            && trial.primary_hp.is_none_or(|start| !(start > 0 && own_primary == 0));
        r.setup_trial = None;
        !dominated && !stalled
    });
    size - routes.len()
}

// Search for a first victory on a separate beam. Killing a summoner is progress
// even when it has just replaced its minions. After it dies, the remaining
// enemies still have to be defeated by the simulator's normal victory rule.
pub(super) fn completion_frontier(
    routes: Vec<Route>,
    targets: &[ActorKey],
    width: usize,
    setup: bool,
) -> Vec<Route> {
    if routes.len() <= width {
        return routes;
    }
    let mut scored: Vec<_> = routes
        .into_iter()
        .map(|route| {
            let primary_hp = primary_hp(&route, targets);
            let remaining = 4 * primary_hp + i64::from(route.summary.enemy_hp);
            let loss = i64::from(route.summary.battle_loss());
            let score = 4 * remaining + loss;
            (remaining, score, route)
        })
        .collect();
    scored.sort_by_cached_key(|(remaining, score, r)| {
        (
            r.summary.dead(),
            *score,
            *remaining,
            r.harm(),
            r.supply_count(),
        )
    });
    let progress_slots = if setup { width / 2 } else { width * 3 / 4 };
    let mut kept = Vec::with_capacity(width);
    let mut other = Vec::new();
    let mut shapes = BTreeSet::new();
    for (remaining, score, r) in scored {
        let shape = (
            remaining / 40,
            r.summary.battle_loss() / 60,
            r.legs.last().map(|leg| leg.choice.clone()),
        );
        if kept.len() < progress_slots.max(1) && shapes.insert(shape) {
            kept.push(r);
        } else {
            other.push((remaining, score, r));
        }
    }
    // Reserve more alternatives inside the moving preparation window.
    other.sort_by_cached_key(|(remaining, score, r)| {
        (
            r.harm(),
            *remaining + i64::from(r.summary.battle_loss()) * 2,
            *score,
        )
    });
    let best_score = kept.first().map_or(i64::MAX, |r| {
        4 * (4 * primary_hp(r, targets) + i64::from(r.summary.enemy_hp))
            + i64::from(r.summary.battle_loss())
    });
    discard_after(&mut other, width - kept.len());
    kept.extend(
        other
            .into_iter()
            .map(|(_, score, mut route)| {
                if score > best_score {
                    route.protect_setup(Some(primary_hp(&route, targets)));
                }
                route
            }),
    );
    kept
}

/// Keep a few independent lines for boss damage, summons and party survival.
/// All three make progress toward victory, so a defensive line must still
/// spend actions on the encounter.
pub(super) fn first_win_frontier(routes: Vec<Route>, targets: &[ActorKey], width: usize) -> Vec<Route> {
    if routes.len() <= 1 {
        return routes;
    }
    let width = width.min(routes.len());

    let mut scores = Vec::with_capacity(routes.len());
    let mut shapes = Vec::with_capacity(routes.len());
    for route in &routes {
        let primary = primary_hp(route, targets);
        let secondary = (i64::from(route.summary.enemy_hp) - primary).max(0);
        let state = route.state();
        let upcoming_add_actions = state.queue.iter().skip(state.context.cursor as usize)
            .filter(|slot| slot.actor.is_some_and(|key| {
                key.side == Side::Monsters && !targets.contains(&key)
            })).count() as i64;
        let danger: i64 = route.summary.heroes.iter().filter(|hero| !hero.dead).map(|hero| {
            let net_hp = i64::from(hero.hp_tenths) - hero.remaining_dot_tenths;
            2 * (100 - net_hp).max(0) + i64::from((hero.stress - 850).max(0))
        }).sum();
        let loss = i64::from(route.summary.battle_loss());
        let deaths = route.summary.dead() as i64;
        let damage_score = 8 * primary + 2 * secondary + danger + loss + 600 * deaths;
        let control_score = 5 * primary + 6 * secondary + 100 * upcoming_add_actions
            + 2 * danger + loss + 800 * deaths;
        let survival_score = 5 * primary + 3 * secondary + 4 * danger + 2 * loss + 1600 * deaths;
        scores.push([damage_score, control_score, survival_score]);
        let first_round = state.source_runtime.round;
        shapes.push((
            primary / 40, secondary / 30, upcoming_add_actions, danger / 40,
            (route.summary.round < first_round.saturating_add(2))
                .then(|| route.legs.first().map(|leg| &leg.choice)).flatten(),
            route.legs.last().map(|leg| &leg.choice),
        ));
    }

    let mut rankings = std::array::from_fn::<_, 3, _>(|tactic| {
        let mut indices: Vec<_> = (0..routes.len()).collect();
        indices.sort_unstable_by_key(|&i| (scores[i][tactic], i));
        indices.into_iter()
    });
    let mut used = vec![false; routes.len()];
    let mut selected = Vec::with_capacity(width);
    let mut distinct = BTreeSet::new();
    while selected.len() < width {
        let before = selected.len();
        for ranking in &mut rankings {
            if let Some(index) = ranking.find(|&i| !used[i] && distinct.insert(shapes[i])) {
                used[index] = true;
                selected.push(index);
            }
            if selected.len() == width {
                break;
            }
        }
        if selected.len() == before {
            break;
        }
    }
    // Keep the remaining capacity available for different exact states that
    // happen to share the same coarse search scores.
    if selected.len() < width {
        let mut remaining: Vec<_> = (0..routes.len()).filter(|&i| !used[i]).collect();
        remaining.sort_unstable_by_key(|&i| (scores[i][0], i));
        selected.extend(remaining.into_iter().take(width - selected.len()));
    }
    let mut routes: Vec<_> = routes.into_iter().map(Some).collect();
    let kept = selected.into_iter().map(|i| routes[i].take().unwrap()).collect();
    discard_after(&mut routes, 0);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_setup_has_its_own_four_round_window() {
        let trial = SetupTrial {
            round: 8,
            enemy_hp: 600,
            burden: 50,
            primary_hp: Some(300),
            phase_changes: 0,
        };
        for _ in 0..20 {
            assert!(!trial.expired(8));
        }
        assert!(!trial.expired(11));
        assert!(trial.expired(12));
    }
}
