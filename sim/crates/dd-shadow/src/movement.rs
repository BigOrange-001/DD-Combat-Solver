//! Ordinary size-one Hero skill movement, preserving GUIDs while native
//! SaveHero snapshot indexes follow the reordered Party vector.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    native_schema::Value,
};
use dd_data::combat::{GameData, Skill};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};

pub(crate) fn begin_forced_moves(state: &mut BattleState) {
    if state.steam_qualification.is_some() {
        state.input_context.forced_move_targets = Some(BTreeMap::new());
    }
}

pub(crate) fn queue_forced_move(state: &mut BattleState, actor: &Actor, desired: usize) -> Result<bool, String> {
    let Some(requests) = &mut state.input_context.forced_move_targets else {
        return Ok(false);
    };
    let mask = ((1 << actor.definition.size) - 1) << desired;
    requests.insert(actor.key, mask);
    // 4c78ec applies the moving actor's rank-field crossings immediately.
    crate::controlled_burn::cross_ranks(state, actor, actor.formation_mask, mask)?;
    Ok(true)
}

/// 5c3104 drains the effect queue before 5c312a / 5c3179 commit the two
/// parties. Pending ranks are per actor and a later successful effect wins.
pub(crate) fn settle_forced_moves(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    if let Some(mut requests) = state.input_context.forced_move_targets.take() {
        for side in [Side::Heroes, Side::Monsters] {
            settle_party_requests(state, game, side, &mut requests)?;
        }
    }
    if std::mem::take(&mut state.input_context.replacement_ranks_dirty) {
        let rows = crate::reinforcements::enemy_rows(state)?;
        crate::reinforcements::store_enemies(state, rows)?;
    }
    Ok(())
}

fn settle_party_requests(
    state: &mut BattleState, game: &GameData, side: Side, requests: &mut BTreeMap<ActorKey, u32>,
) -> Result<BTreeSet<ActorKey>, String> {
    let actors = state.actors.clone();
    let party = actors.iter().filter(|actor| actor.key.side == side).collect::<Vec<_>>();
    let requested = party.iter().filter(|actor| requests.contains_key(&actor.key))
        .map(|actor| actor.key).collect::<Vec<_>>();
    if requested.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut uncounted = BTreeSet::new();
    if side == Side::Heroes {
        for hero in &party {
            // 5ce790 counts every living Hero, including Death's Door.
            // A dead Hero has no replacement corpse in a solo campaign.
            if crate::lifecycle::hero_is_dead(state, hero)? {
                uncounted.insert(hero.key);
            }
        }
    } else {
        uncounted = validate_monster_movement(state, game, &party, &requested)?;
    }
    let order = process_target_ranks(state, &party, requests)?;
    if side == Side::Heroes {
        store_hero_order_with_requests(state, &order, &[], None, &requested, Some(&actors), &uncounted)?;
    } else {
        let enemies = order.iter().map(|key| state.actors.iter().find(|actor| actor.key == *key)
            .cloned().ok_or("reranked Monster absent"))
            .collect::<Result<Vec<_>, _>>()?;
        store_monster_order(state, enemies, &uncounted, &requested, Some(&actors))?;
    }
    Ok(uncounted)
}

fn take_party_requests(state: &mut BattleState, party: &[&Actor]) -> BTreeMap<ActorKey, u32> {
    state.input_context.forced_move_targets.as_mut().map(|pending| {
        party.iter().filter_map(|actor| pending.remove(&actor.key).map(|mask| (actor.key, mask))).collect()
    }).unwrap_or_default()
}

fn restore_omitted_requests(
    state: &mut BattleState, requests: &BTreeMap<ActorKey, u32>, uncounted: &BTreeSet<ActorKey>,
) {
    if let Some(pending) = &mut state.input_context.forced_move_targets {
        // 5b0a74 skips the request reset on Actors the final ranks omit.
        pending.extend(requests.iter().filter(|(key, _)| uncounted.contains(key)).map(|(&key, &mask)| (key, mask)));
    }
}

/// 4c78ec writes the crossing before 4c78f7 records the requested rank.
/// The +224 branch then settles this side without waiting for the FIFO.
pub(crate) fn immediate_forced_move(
    state: &mut BattleState, game: &GameData, party: &[&Actor], actor: &Actor, desired: usize,
) -> Result<(), String> {
    let mask = ((1 << actor.definition.size) - 1) << desired;
    crate::controlled_burn::cross_ranks(state, actor, actor.formation_mask, mask)?;
    let mut requests = take_party_requests(state, party);
    requests.insert(actor.key, mask);
    let uncounted = settle_party_requests(state, game, actor.key.side, &mut requests)?;
    restore_omitted_requests(state, &requests, &uncounted);
    Ok(())
}

/// 5b8c80 / 5b9150 settle this party immediately, even during a skill FIFO.
pub(crate) fn steam_party_shuffle(
    state: &mut BattleState, game: &GameData, side: Side, party: &[&Actor],
) -> Result<(), String> {
    let count = party.len();
    let mut requests = take_party_requests(state, party);
    let mut differs = false;
    let rank_mask = |actor: &Actor, rank: usize| ((1 << actor.definition.size) - 1) << rank;
    for actor in party {
        // 5b01b6 samples a destination actor index at equal weight in
        // physical order, with replacement, including the actor itself.
        let roll = state.rng.draw("Battle", "party shuffle target rank (5b01b6)",
            dd_rng_exact::trace::Call::Uniform)?.parse::<f32>()?;
        let rank = ((roll * count as f32) as usize).min(count - 1);
        let mask = rank_mask(actor, rank);
        if mask != actor.formation_mask {
            requests.insert(actor.key, mask);
            differs = true;
        }
    }
    if !differs && let (Some(first), Some(last)) = (party.first(), party.last()) {
        // This fallback depends on freshly proposed moves. An unchanged
        // draw leaves existing requests alone except for these two writes.
        requests.insert(first.key, rank_mask(first, count - 1));
        requests.insert(last.key, rank_mask(last, 0));
    }
    let uncounted = settle_party_requests(state, game, side, &mut requests)?;
    restore_omitted_requests(state, &requests, &uncounted);
    if !state.input_context.controlled_burns.is_empty() {
        let settled = state.actors.clone();
        // The shuffle wrapper records requested Actors before reranking.
        // It sweeps those Actors from old to actual ranks afterward.
        for before in party.iter().filter(|actor| requests.contains_key(&actor.key)) {
            let after = settled.iter().find(|actor| actor.key == before.key)
                .ok_or("shuffle Actor absent after rank settlement")?;
            crate::controlled_burn::cross_ranks(state, after, before.formation_mask, after.formation_mask)?;
        }
    }
    Ok(())
}

fn process_target_ranks(
    state: &mut BattleState, party: &[&Actor], requests: &mut BTreeMap<ActorKey, u32>,
) -> Result<Vec<ActorKey>, String> {
    let width = party.iter().map(|actor| u32::from(actor.definition.size)).sum::<u32>();
    if width > 4 || party.iter().any(|actor| actor.definition.size == 0
        && (state.steam_qualification.is_none() || actor.formation_mask != 0)) {
        return Err("无法预测: invalid shared forced movement dimensions".into());
    }
    let mut order = Vec::new();
    let mut movers = Vec::new();
    let mut ranks = BTreeMap::new();
    for &actor in party {
        ranks.insert(actor.key, actor.formation_mask);
        let size = u32::from(actor.definition.size);
        let requested = requests.get_mut(&actor.key).filter(|mask| **mask != 0).map(|mask| {
            let first = mask.trailing_zeros();
            let rank = first.min(width - size);
            if first != rank {
                *mask = ((1 << size) - 1) << rank;
            }
            (rank, *mask)
        });
        if let Some((rank, _)) = requested.filter(|&(_, mask)| mask != actor.formation_mask) {
            movers.push((rank, actor));
        } else {
            order.push(actor);
        }
    }
    // 5b4f36 stably sorts by the first requested rank. Contiguous
    // movers are inserted as a single span by 5afddf.
    movers.sort_by_key(|(rank, _)| *rank);
    let contiguous = movers.windows(2).all(|pair| pair[0].0 + u32::from(pair[0].1.definition.size) == pair[1].0);
    let mut movers = movers.iter();
    while let Some(&(rank, actor)) = movers.next() {
        let backward = rank > actor.formation_mask.trailing_zeros();
        let mut preceding = 0;
        let mut index = order.len();
        for (i, other) in order.iter().enumerate() {
            let end = preceding + u32::from(other.definition.size);
            if rank <= preceding || rank < end {
                index = i + usize::from(rank > preceding && backward);
                break;
            }
            preceding = end;
        }
        let inserted_before_end = index < order.len();
        order.insert(index, actor);
        if contiguous && inserted_before_end {
            for (_, actor) in movers.by_ref() {
                index += 1;
                order.insert(index, actor);
            }
        }
        if inserted_before_end {
            // 5afe50 refreshes the intermediate placement immediately.
            // The final wrapper will still rerank the complete Party.
            let mut prefix = 0;
            for &actor in &order {
                let size = u32::from(actor.definition.size);
                let mask = ((1 << size) - 1) << prefix;
                prefix += size;
                if ranks.insert(actor.key, mask) == Some(mask) {
                    continue;
                }
                let placed = Arc::make_mut(&mut state.actors).iter_mut().find(|placed| placed.key == actor.key)
                    .ok_or("intermediate rank actor absent")?;
                placed.formation_mask = mask;
                let placed = placed.clone();
                for field in ["rounds_in_ranks", "check_round_ranks"] {
                    state.properties.set(&placed.document, &format!("{}/{field}", placed.actor_path), Value::Uint32(0))?;
                }
                crate::conditional_buffs::refresh(state, &placed, None)?;
            }
        }
    }
    // 5b0000 keeps immobilized actors at their original physical indices.
    for (index, actor) in party.iter().enumerate() {
        if actor.immobilized.ok_or("无法预测: missing native immobilization state for forced movement")? {
            let actual = order.iter().position(|entry| entry.key == actor.key)
                .ok_or("immobilized Actor absent from rank result")?;
            order.swap(index, actual);
        }
    }
    Ok(order.iter().map(|actor| actor.key).collect())
}

fn steam_skill_move(state: &mut BattleState, game: &GameData, skill: &Skill) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    let start = actor.formation_mask.trailing_zeros() as usize;
    let width = state.actors.iter().filter(|member| member.key.side == actor.key.side)
        .map(|member| usize::from(member.definition.size)).sum::<usize>();
    let destination = (start + skill.move_back).saturating_sub(skill.move_forward)
        .min(width.saturating_sub(usize::from(actor.definition.size)));
    if destination == start {
        return Ok(());
    }
    // 5c1f03 stages the skill's own move, then checks its requested
    // path against rank fields at 5c1f15 before the movement timeline.
    steam_immediate_reposition(state, game, &actor, destination)
}

pub(crate) fn steam_immediate_reposition(
    state: &mut BattleState, game: &GameData, actor: &Actor, destination: usize,
) -> Result<(), String> {
    if state.steam_qualification.is_none() || state.input_context.forced_move_targets.is_some() {
        return Err("无法预测: immediate movement without an independent Steam settlement".into());
    }
    begin_forced_moves(state);
    queue_forced_move(state, actor, destination)?;
    settle_forced_moves(state, game)
}

pub fn hero_skill(state: &mut BattleState, game: &GameData, skill: &Skill) -> Result<(), String> {
    if skill.move_forward == 0 && skill.move_back == 0 {
        return Ok(());
    }
    if state.steam_qualification.is_some() {
        return steam_skill_move(state, game, skill);
    }
    let current = state.current_actor()?.key;
    let from = state.current_actor()?.formation_mask.trailing_zeros() as usize;
    // Original59c650 clamps to total side width minus actor size, rather
    // than to four slots. Ordinary003 supplies the independent two-Hero
    // Duelist's Advance case; hero_to_rank still requires a dense size-one
    // party and preserves every existing reorder/history write below.
    let count = state.actors.iter().filter(|a| a.key.side == Side::Heroes).count();
    let to = if skill.move_forward != 0 {
        from.saturating_sub(skill.move_forward)
    } else {
        from.saturating_add(skill.move_back).min(count.saturating_sub(1))
    };
    hero_to_rank(state, current, to)
}
/// Same native size-one Party reorder used by a skill's own movement and
/// an accepted hostile push/pull. Queue actor GUIDs do not change.
pub(crate) fn hero_to_rank(
    state: &mut BattleState,
    current: ActorKey,
    to: usize,
) -> Result<(), String> {
    let mut heroes = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .cloned()
        .collect::<Vec<_>>();
    if current.side != Side::Heroes
        || heroes.is_empty()
        || heroes.len() > 4
        || to >= heroes.len()
        || heroes
            .iter()
            .enumerate()
            .any(|(i, a)| a.definition.size != 1 || a.formation_mask != 1 << i)
    {
        return Err("无法预测: skill movement outside contiguous size-one Hero party".into());
    }
    let from = heroes
        .iter()
        .position(|a| a.key == current)
        .ok_or("moving Hero absent")?;
    if from == to {
        return Ok(());
    }
    let moved = heroes.remove(from);
    heroes.insert(to, moved);
    let order = heroes.iter().map(|actor| actor.key).collect::<Vec<_>>();
    reorder_heroes(state, &order)
}

pub(crate) fn reorder_heroes(state: &mut BattleState, order: &[ActorKey]) -> Result<(), String> {
    reorder_shuffled_heroes(state, order, &[])
}

pub(crate) fn reorder_shuffled_heroes(
    state: &mut BattleState, order: &[ActorKey], movers: &[ActorKey],
) -> Result<(), String> {
    store_hero_order(state, order, movers, None)
}

pub(crate) fn remove_fallen_hero(state: &mut BattleState, fallen: ActorKey) -> Result<(), String> {
    let order = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes && actor.key != fallen)
        .map(|actor| actor.key).collect::<Vec<_>>();
    store_hero_order(state, &order, &[], Some(fallen))
}

pub(crate) fn store_hero_order(
    state: &mut BattleState, order: &[ActorKey], movers: &[ActorKey], fallen: Option<ActorKey>,
) -> Result<(), String> {
    store_hero_order_with_requests(state, order, movers, fallen, &[], None, &BTreeSet::new())
}

pub(crate) fn restore_released_hero_order(
    state: &mut BattleState, order: &[ActorKey], returned: ActorKey, dead: bool,
) -> Result<(), String> {
    if dead {
        // 6042e5 reinserts the pointer before the single-player rank pass.
        // The dead Hero stays in the vector but does not occupy a rank.
        store_hero_order_with_requests(state, order, &[], None, &[], None, &BTreeSet::from([returned]))
    } else {
        store_hero_order(state, order, &[returned], None)
    }
}

fn store_hero_order_with_requests(
    state: &mut BattleState, order: &[ActorKey], movers: &[ActorKey], fallen: Option<ActorKey>,
    requested: &[ActorKey], before_move: Option<&[Actor]>, uncounted: &BTreeSet<ActorKey>,
) -> Result<(), String> {
    let originals = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes)
        .collect::<Vec<_>>();
    if originals.len() != order.len() + usize::from(fallen.is_some())
        || order.iter().collect::<BTreeSet<_>>().len() != order.len()
        || fallen.is_some_and(|key| order.contains(&key) || !originals.iter().any(|actor| actor.key == key))
    {
        return Err("invalid Hero party permutation".into());
    }
    let path = "/base_root/hero_snapshots";
    let mut group = state.properties.subtree("battle-heroes", path)?;
    if group.children()?.len() != originals.len() {
        return Err("native Hero snapshot count mismatch".into());
    }
    let mut heroes = Vec::with_capacity(order.len());
    let mut rows = Vec::with_capacity(order.len());
    for key in order {
        let index = originals.iter().position(|actor| actor.key == *key)
            .ok_or("reordered Hero absent")?;
        heroes.push(originals[index].clone());
        rows.push(group.children()?[index].clone());
    }
    *group.children_mut()? = rows;
    let mut properties = state.properties.clone();
    for (i, row) in group.children_mut()?.iter_mut().enumerate() {
        row.name = i.to_string();
    }
    properties.replace_subtree("battle-heroes", path, group)?;
    let mut rank = 0;
    for (i, hero) in heroes.iter_mut().enumerate() {
        hero.path = format!("{path}/{i}");
        hero.actor_path = format!("{}/actor", hero.path);
        std::sync::Arc::make_mut(hero.hero.as_mut().ok_or("Hero support missing")?)
            .snapshot_index = i;
        if uncounted.contains(&hero.key) {
            continue;
        }
        let mask = 1 << rank;
        if hero.formation_mask != mask || movers.contains(&hero.key) {
            for field in ["rounds_in_ranks", "check_round_ranks"] {
                properties.set(
                    &hero.document,
                    &format!("{}/{field}", hero.actor_path),
                    Value::Uint32(0),
                )?;
            }
        }
        hero.formation_mask = mask;
        rank += 1;
    }
    let guids = heroes.iter().map(|a| a.key.guid).collect::<Vec<_>>();
    properties.set(
        "persist.raid.json",
        "/base_root/party/heroes",
        Value::Words(guids.clone()),
    )?;
    let mut party = (*state.party).clone();
    party.heroes = guids.clone();
    party
        .fields
        .known
        .get_mut("/base_root/party/heroes")
        .ok_or("native Party Hero field absent")?
        .value = Value::Words(guids);
    heroes.extend(
        state
            .actors
            .iter()
            .filter(|a| a.key.side == Side::Monsters)
            .cloned(),
    );
    state.properties = properties;
    state.party = Arc::new(party);
    let before = std::mem::replace(&mut state.actors, Arc::new(heroes));
    after_rerank_with_requests(state, &before, Side::Heroes, requested, before_move)
}

pub(crate) fn after_rerank(
    state: &mut BattleState, before: &[Actor], side: Side,
) -> Result<(), String> {
    after_rerank_with_requests(state, before, side, &[], None)
}

fn after_rerank_with_requests(
    state: &mut BattleState, before: &[Actor], side: Side, requested: &[ActorKey],
    before_move: Option<&[Actor]>,
) -> Result<(), String> {
    if state.steam_qualification.is_some() {
        let actors = state.actors.clone();
        if side == Side::Monsters {
            crate::conditional_buffs::preserve_stress_enemy_types(state, before);
        }
        for actor in actors.iter().filter(|actor| actor.key.side == side) {
            let previous = before.iter().find(|old| old.key == actor.key).map_or(0, |old| old.formation_mask);
            if actor.formation_mask != previous {
                // The setter at 47edf8 refreshes Buffs before movement
                // callbacks sweep the Controlled Burn ranks.
                crate::conditional_buffs::refresh(state, actor, None)?;
            }
        }
    }
    // 5b0910 does not repeat a crossing already processed at request time.
    crate::controlled_burn::after_rerank(state, before_move.unwrap_or(before), side, requested)
}

/// Native5a5770/59c650 compute a destination from the total party width,
/// and594190/5935a0 reorder that side before the damage Timeline callbacks.
/// 5942e5 enumerates every Party member, without a corpse class filter.
/// Only the independently qualified noncounting pending-death branch is
/// admitted; replacement widths and special liveness remain unavailable. Unknown
/// Buffs and control/movement reactions need further original proof.
pub fn monster_skill(state: &mut BattleState, game: &GameData, skill: &Skill) -> Result<(), String> {
    if skill.move_forward == 0 && skill.move_back == 0 {
        return Ok(());
    }
    if state.steam_qualification.is_some() {
        return steam_skill_move(state, game, skill);
    }
    let current = state.current_actor()?.key;
    let from = state.current_actor()?.formation_mask.trailing_zeros() as usize;
    if state.input_context.stop_at_settlement {
        let party = state.actors.iter().filter(|a| a.key.side == Side::Monsters).collect::<Vec<_>>();
        if party.iter().any(|a| a.definition.size != 1) {
            let width = party.iter().map(|a| usize::from(a.definition.size)).sum::<usize>();
            let size = usize::from(state.current_actor()?.definition.size);
            let rank = (from + skill.move_back).saturating_sub(skill.move_forward).min(width.saturating_sub(size));
            // The destination is a leading rank in the compacted party
            // after removing the mover, including when moving a large actor
            // to the last two slots.
            let mut preceding = 0;
            let mut to = 0;
            for actor in party.iter().filter(|actor| actor.key != current) {
                if preceding >= rank { break; }
                if rank < from && preceding + usize::from(actor.definition.size) > rank { break; }
                preceding += usize::from(actor.definition.size);
                to += 1;
            }
            return monster_to_rank(state, game, current, to);
        }
    }
    let count = state.actors.iter().filter(|a| a.key.side == Side::Monsters).count();
    let to = (from + skill.move_back)
        .saturating_sub(skill.move_forward)
        .min(count.saturating_sub(1));
    monster_to_rank(state, game, current, to)
}

/// Candidate hostile forced movement shares the already aligned Monster
/// reorder and its death/DOT/Buff/control guards. It does not change GUIDs.
pub(crate) fn monster_to_rank(state: &mut BattleState, game: &GameData, current: ActorKey, to: usize) -> Result<(), String> {
    let mut enemies = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Monsters)
        .cloned()
        .collect::<Vec<_>>();
    let mut previous_rank = 0;
    let invalid_formation = enemies.iter().any(|actor| {
        let size = u32::from(actor.definition.size);
        let steam_ranked = state.steam_qualification.is_some() && state.route_loot.is_some();
        if size == 0 || size + previous_rank > 4
            || !state.input_context.stop_at_settlement && size != 1 && !steam_ranked
        {
            return true;
        }
        let expected = ((1 << size) - 1) << previous_rank;
        previous_rank += size;
        actor.formation_mask != expected
    });
    if current.side != Side::Monsters
        || enemies.is_empty()
        || enemies.len() > 4
        || to >= enemies.len()
        || invalid_formation
    {
        return Err("无法预测: Monster movement outside a supported contiguous formation".into());
    }
    let from = enemies.iter().position(|actor| actor.key == current)
        .ok_or("moving Monster absent")?;
    if from == to {
        return Ok(());
    }
    let native = validate_monster_movement(state, game, &enemies.iter().collect::<Vec<_>>(), &[current])?;
    let moved = enemies.remove(from);
    enemies.insert(to, moved);
    store_monster_order(state, enemies, &native, &[], None)
}

pub(crate) fn compact_attack_deaths(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let enemies: Vec<_> = state.actors.iter().filter(|actor| actor.key.side == Side::Monsters)
        .cloned().collect();
    let mut omitted = BTreeSet::new();
    for actor in &enemies {
        if actor.hero.is_none() && state.input_context.monster_damage_written.contains_key(&actor.key)
            && state.hp(actor.key)? <= 0.0
            && !crate::monster_life::pending_death_counts_for_rerank(state, game, actor)?
        {
            omitted.insert(actor.key);
        }
    }
    if !omitted.is_empty() {
        // TargetData still addresses the original bodies. Only their formation
        // changes before the next per-target effects, not the physical list.
        store_monster_order(state, enemies, &omitted, &[], None)?;
        state.input_context.compacted_attack_deaths.extend(omitted);
    }
    Ok(())
}

fn validate_monster_movement(
    state: &BattleState, game: &GameData, enemies: &[&Actor], movers: &[ActorKey],
) -> Result<BTreeSet<ActorKey>, String> {
    let mut uncounted = BTreeSet::new();
    for &actor in enemies {
        if state.input_context.steam_boss_rules && actor.hero.is_some() {
            if crate::lifecycle::hero_is_dead(state, actor)? {
                uncounted.insert(actor.key);
            }
            continue;
        }
        if state.hp(actor.key)? <= 0.0 {
            if state.steam_qualification.is_none() && !movers.contains(&actor.key) {
                return Err("无法预测: movement with another pending Monster death".into());
            }
            if !crate::monster_life::pending_death_counts_for_rerank(state, game, actor)? {
                uncounted.insert(actor.key);
            }
        }
        if state.steam_qualification.is_none() && !state
                .properties
                .children(&actor.document, &format!("{}/actor_dot", actor.actor_path))?
                .is_empty()
        {
            return Err("无法预测: Monster movement death/Buff/DOT reactions not aligned".into());
        }
        for id in state
            .properties
            .children(&actor.document, &format!("{}/buff_group", actor.actor_path))?
        {
            let buff = state.properties.subtree(
                &actor.document,
                &format!("{}/buff_group/{id}", actor.actor_path),
            )?;
            if state.steam_qualification.is_some()
                && (buff.at("remove_if_not_active")?.value()? == &Value::Bool(false)
                    || crate::conditional_buffs::stealth_gated(&buff)?)
            {
                // 47ee16 invokes the ordinary cache refresh. Retain Buff
                // rows without inactive cleanup and let the shared refresh
                // handle existing clear-on-active and stealth rules.
                continue;
            }
            let received_crit = buff.at("stat_type")?.value()? == &Value::Uint32(45)
                && buff.at("rule")?.value()? == &Value::Uint32(0)
                && buff.at("source")?.value()? == &Value::Uint32(1);
            let instant = matches!(buff.at("stat_type")?.value()?, Value::Uint32(2 | 3))
                && (matches!(buff.at("rule")?.value()?, Value::Uint32(13 | 14))
                    || state.input_context.stop_at_settlement
                        && buff.at("rule")?.value()? == &Value::Uint32(30)
                        && matches!(buff.at("id")?.value()?, Value::String(id)
                            if matches!(id.as_str(), "fanatic_kill_vamps_buff_dmgL" | "fanatic_kill_vamps_buff_dmgH")))
                && buff.at("source")?.value()? == &Value::Uint32(2);
            // SetRanks recomputes Buffs after resetting rank history. These
            // unconditional modifiers retain their truth/value at every rank;
            // conditional removal and inversion are still rejected below.
            // Linux SetRanks/UpdateBuffsInternal rebuild caches, without
            // ticking DOTs. Unconditional tag/stealth, HP-DOT and resistance
            // rows stay active at every rank; ordinary upkeep owns expiry.
            // Linux d59ec4 tail-calls d522b0 with no actor/skill contexts;
            // rule0 truth is independent of the newly installed rank mask.
            let ordinary = buff.at("source")?.value()? == &Value::Uint32(1)
                && match (buff.at("stat_type")?.value()?, buff.at("rule")?.value()?) {
                    (Value::Uint32(1 | 2 | 3 | 4 | 5 | 11 | 14 | 43 | 44), Value::Uint32(0)) => true,
                    // Rule 13 queries the selected target's status. Rank
                    // changes do not change that status or discard this row.
                    (Value::Uint32(88 | 92), Value::Uint32(0)) => state.steam_qualification.is_some(),
                    (Value::Uint32(2 | 3), Value::Uint32(13)) => state.steam_qualification.is_some(),
                    _ => false,
                };
            let recovered = (state.input_context.stop_at_settlement
                || state.steam_qualification.is_some()
                    && buff.at("id")?.value()? == &Value::String("STUNRECOVERYBUFF".into()))
                && buff.at("stat_type")?.value()? == &Value::Uint32(11)
                && buff.at("rule")?.value()? == &Value::Uint32(0)
                && buff.at("source")?.value()? == &Value::Uint32(12);
            let guard_link = crate::guarding::steam_guard_rules(state)
                && matches!((buff.at("source")?.value()?, buff.at("stat_type")?.value()?, buff.at("rule")?.value()?),
                    (Value::Uint32(13), Value::Uint32(27), Value::Uint32(0))
                    | (Value::Uint32(14), Value::Uint32(26), Value::Uint32(0))
                    | (Value::Uint32(14), Value::Uint32(2 | 3), Value::Uint32(25)));
            let rank_independent = guard_link || state.steam_qualification.is_some()
                && crate::buffs::is_living_monster_aura(&buff)
                || state.input_context.stop_at_settlement
                && matches!(
                    (buff.at("source")?.value()?, buff.at("stat_type")?.value()?,
                     buff.at("rule")?.value()?),
                    (Value::Uint32(1 | 2), _, Value::Uint32(0))
                    | (Value::Uint32(13), Value::Uint32(27), Value::Uint32(0))
                    | (Value::Uint32(14), Value::Uint32(26), Value::Uint32(0))
                    | (Value::Uint32(14), Value::Uint32(2 | 3), Value::Uint32(25))
                    | (Value::Uint32(25), Value::Uint32(2 | 3), Value::Uint32(0))
                );
            let stealth_critical = crate::hp_reaction011::cobra_stealth_crit(state, actor, &buff)?
                || state.input_context.stop_at_settlement
                && buff.at("id")?.value()? == &Value::String("stealthed_crit_chance_buff".into())
                && buff.at("rule")?.value()? == &Value::Uint32(35)
                && crate::combat_stats::Resolver::new(game)?.status(state, actor, "stealthed")?;
            if (!received_crit && !instant && !ordinary && !recovered && !rank_independent && !stealth_critical)
                || buff.at("is_false_rule")?.value()? != &Value::Bool(false)
                || (!stealth_critical && buff.at("remove_if_not_active")?.value()? != &Value::Bool(false))
            {
                return Err(format!(
                    "无法预测: Monster movement Buff reactions not aligned: {} stat={:?} source={:?} rule={:?}",
                    actor.class, buff.at("stat_type")?.value()?, buff.at("source")?.value()?,
                    buff.at("rule")?.value()?
                ));
            }
        }
        for field in ["controlling_actor_guid", "controlling_duration"] {
            if state
                .properties
                .value(&actor.document, &format!("{}/{field}", actor.actor_path))?
                != &Value::Uint32(0)
            {
                return Err("无法预测: controlled Monster movement".into());
            }
        }
    }
    Ok(uncounted)
}

fn store_monster_order(
    state: &mut BattleState, mut enemies: Vec<Actor>, uncounted: &BTreeSet<ActorKey>,
    requested: &[ActorKey], before_move: Option<&[Actor]>,
) -> Result<(), String> {
    let path = "/base_root/battle/enemies";
    let mut group = state.properties.subtree("battle-heroes", path)?;
    let old = state.actors.iter().filter(|actor| actor.key.side == Side::Monsters)
        .map(|actor| actor.key).collect::<Vec<_>>();
    if group.children()?.len() != enemies.len() || old.len() != enemies.len() {
        return Err("Monster movement snapshot count mismatch".into());
    }
    *group.children_mut()? = enemies.iter().map(|actor| {
        let index = old.iter().position(|key| *key == actor.key).ok_or("reordered Monster absent")?;
        Ok(group.children()?[index].clone())
    }).collect::<Result<Vec<_>, String>>()?;
    for (i, row) in group.children_mut()?.iter_mut().enumerate() {
        row.name = i.to_string();
    }
    let mut properties = state.properties.clone();
    properties.replace_subtree("battle-heroes", path, group)?;
    let mut rank = 0;
    for (i, actor) in enemies.iter_mut().enumerate() {
        if actor.hero.is_none() {
            actor.path = format!("{path}/{i}/data");
            actor.actor_path = format!("{}/actor", actor.path);
        }
        // acb760's physical ordering does not query liveness. acc9c0 then
        // calls SetRanks/clears rank history only for counting actors. A
        // noncounted pending death keeps its old mask and consumes no width.
        if uncounted.contains(&actor.key) {
            continue;
        }
        let mask = ((1 << actor.definition.size) - 1) << rank;
        if actor.formation_mask != mask {
            for field in ["rounds_in_ranks", "check_round_ranks"] {
                properties.set(
                    &actor.document,
                    &format!("{}/{field}", actor.actor_path),
                    Value::Uint32(0),
                )?;
            }
        }
        actor.formation_mask = mask;
        rank += actor.definition.size;
    }
    let mut actors = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .cloned()
        .collect::<Vec<_>>();
    actors.extend(enemies);
    state.properties = properties;
    let before = std::mem::replace(&mut state.actors, Arc::new(actors));
    after_rerank_with_requests(state, &before, Side::Monsters, requested, before_move)
}
