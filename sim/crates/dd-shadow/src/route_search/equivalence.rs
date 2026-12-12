//! Conservative equality for independent route prefixes at the same search layer.
use super::{Route, rank};
use crate::battle_state::{Actor, BattleState};
use std::{collections::BTreeMap, sync::Arc};

fn same_optional_arc<T>(left: &Option<Arc<T>>, right: &Option<Arc<T>>) -> bool {
    match (left, right) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn same_actor(a: &Actor, b: &Actor) -> bool {
    let Actor {
        key,
        class,
        formation_mask,
        immobilized,
        skip_combined_burn,
        death_wildfire_spread,
        document,
        path,
        actor_path,
        hero_skill_rank_override,
        hero,
        definition,
    } = a;
    *key == b.key
        && *class == b.class
        && *formation_mask == b.formation_mask
        && *immobilized == b.immobilized
        && *skip_combined_burn == b.skip_combined_burn
        && *death_wildfire_spread == b.death_wildfire_spread
        && *document == b.document
        && *path == b.path
        && *actor_path == b.actor_path
        && *hero_skill_rank_override == b.hero_skill_rank_override
        && same_optional_arc(hero, &b.hero)
        && Arc::ptr_eq(definition, &b.definition)
}

fn same_future(a: &BattleState, b: &BattleState) -> bool {
    let BattleState {
        route_loot,
        avoid_stall_reinforcements,
        route_loot_error,
        loot_rolls,
        safe_final_blow,
        live_runtime_buffs,
        clear_on_activation,
        district_light011,
        town_activity011,
        input_context,
        death_stages,
        properties,
        actors,
        detached_actors,
        queue,
        party,
        context,
        rng,
        game_sources,
        source_runtime,
        source_upgrades,
        qualification,
        steam_qualification,
    } = a;
    *context == b.context
        && *queue == b.queue
        && rng.same_future(&b.rng)
        && *safe_final_blow == b.safe_final_blow
        && same_optional_arc(loot_rolls, &b.loot_rolls)
        && *route_loot == b.route_loot
        && *avoid_stall_reinforcements == b.avoid_stall_reinforcements
        && *route_loot_error == b.route_loot_error
        && Arc::ptr_eq(source_runtime, &b.source_runtime)
        && Arc::ptr_eq(source_upgrades, &b.source_upgrades)
        && same_optional_arc(game_sources, &b.game_sources)
        && same_optional_arc(qualification, &b.qualification)
        && same_optional_arc(steam_qualification, &b.steam_qualification)
        && Arc::ptr_eq(clear_on_activation, &b.clear_on_activation)
        && same_optional_arc(&district_light011.active, &b.district_light011.active)
        && *town_activity011 == b.town_activity011
        && *death_stages == b.death_stages
        && (Arc::ptr_eq(actors, &b.actors)
            || actors.len() == b.actors.len()
                && actors
                    .iter()
                    .zip(b.actors.iter())
                    .all(|(left, right)| same_actor(left, right)))
        && (Arc::ptr_eq(party, &b.party) || **party == *b.party)
        && detached_actors.len() == b.detached_actors.len()
        && detached_actors.iter().zip(&b.detached_actors).all(|(left, right)| same_actor(left, right))
        && *input_context == b.input_context
        && live_runtime_buffs.len() == b.live_runtime_buffs.len()
        && live_runtime_buffs
            .iter()
            .zip(&b.live_runtime_buffs)
            .all(|((a, left), (b, right))| {
                a == b
                    && left.len() == right.len()
                    && left.iter().zip(right).all(|(x, y)| x.same_values(y))
            })
        && properties.same_values(&b.properties)
}

pub(super) fn merge(routes: Vec<Route>) -> Vec<Route> {
    if routes.len() < 2 || routes[0].state().steam_qualification.is_none() {
        return routes;
    }
    let mut unique: Vec<Route> = Vec::with_capacity(routes.len());
    let mut buckets = BTreeMap::<_, Vec<usize>>::new();
    for route in routes {
        let state = route.state();
        // Cheap candidate bucket only. Equality covers every stream and
        // state input, plus the route bookkeeping that controls continuation.
        let key = (
            state.context.round,
            state.context.cursor,
            route.summary.enemy_hp,
            state.rng.state("Battle").ok(),
            state.rng.state("Rules").ok(),
        );
        let indices = buckets.entry(key).or_default();
        if let Some(index) = indices.iter().copied().find(|&index| {
            let prior = &unique[index];
            route.legs.len() == prior.legs.len()
                && route.summary == prior.summary
                && route.played_anchor == prior.played_anchor
                // Different expiry baselines can prune different continuations
                // even when every combat value and RNG stream is identical.
                && route.setup_trial == prior.setup_trial
                && route.loot_choice == prior.loot_choice
                && route.tail == prior.tail
                && route.skipped_finish == prior.skipped_finish
                && route.has_pass() == prior.has_pass()
                && route.loot == prior.loot
                && same_future(state, prior.state())
        }) {
            if rank(&route) < rank(&unique[index]) {
                unique[index] = route;
            }
        } else {
            indices.push(unique.len());
            unique.push(route);
        }
    }
    unique
}
