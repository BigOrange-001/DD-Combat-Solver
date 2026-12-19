//! Shared monster HP is a party operation. Each recipient owns its own HP,
//! damage history and death callbacks, including between synchronization points.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    combat_stats::Resolver,
    native_schema::Value,
};
use std::borrow::Cow;

fn group(actor: &Actor) -> Option<u32> {
    if actor.key.side != Side::Monsters || actor.hero.is_some() {
        return None;
    }
    actor
        .definition
        .mechanics
        .boss
        .shared_health
        .as_deref()
        .map(dd_data::dson013::hash)
        .filter(|&id| id != 0)
}

pub(crate) fn member(actor: &Actor) -> bool {
    group(actor).is_some()
}

pub(crate) fn write_hp(state: &mut BattleState, actor: &Actor, hp: f32) -> Result<(), String> {
    if !hp.is_finite() {
        return Err("non-finite monster HP".into());
    }
    state.properties.set(
        &actor.document,
        &format!("{}/current_hp", actor.actor_path),
        Value::Float32 {
            bits: hp.to_bits(),
            value: f64::from(hp),
        },
    )?;
    if member(actor) {
        state.input_context.shared_hp_pending = true;
    }
    Ok(())
}

/// Sum live values in physical party order. The engine visits a group once
/// for each member, so the later visits also round in single precision.
fn redistributed_hp(values: impl Iterator<Item = Result<f32, String>>) -> Result<f32, String> {
    let mut count = 0usize;
    let mut total = 0.0f32;
    for value in values {
        total += value?;
        count += 1;
    }
    if count == 0 || !total.is_finite() {
        return Err("invalid shared HP group".into());
    }
    let mut hp = total / count as f32;
    for _ in 1..count {
        let mut sum = 0.0f32;
        for _ in 0..count {
            sum += hp;
        }
        hp = sum / count as f32;
    }
    if !hp.is_finite() {
        return Err("shared HP overflow".into());
    }
    Ok(hp)
}

pub(crate) fn synchronize(state: &mut BattleState) -> Result<(), String> {
    if !state.input_context.shared_hp_pending {
        return Ok(());
    }
    if state.steam_qualification.is_none() && !state.input_context.boss_rules() {
        return Err("无法预测: shared HP outside a supported monster party".into());
    }
    let actors = state.actors.clone();
    let groups: Vec<_> = actors
        .iter()
        .filter_map(|a| group(a).map(|id| (id, a)))
        .collect();
    for (index, &(id, _)) in groups.iter().enumerate() {
        if groups[..index].iter().any(|&(other, _)| other == id) {
            continue;
        }
        let members = groups
            .iter()
            .filter(|(other, _)| *other == id)
            .map(|&(_, actor)| actor);
        let hp = redistributed_hp(members.clone().map(|actor| state.hp(actor.key)))?;
        for actor in members {
            if state.hp(actor.key)?.to_bits() != hp.to_bits() {
                write_hp(state, actor, hp)?;
            }
        }
    }
    state.input_context.shared_hp_pending = false;
    Ok(())
}

/// A healing recipient can temporarily exceed its own maximum. Both totals
/// use the current party, including earlier recipients of the same skill.
pub(crate) fn remaining_capacity(
    state: &BattleState,
    resolver: &Resolver<'_>,
    target: &Actor,
) -> Result<Option<f32>, String> {
    let Some(id) = group(target) else {
        return Ok(None);
    };
    let members = state.actors.iter().filter(|a| group(a) == Some(id));
    if !members.clone().any(|a| a.key == target.key) {
        return Err("shared health healing recipient absent".into());
    }
    let values = members.map(|actor| {
        Ok((
            state.hp(actor.key)?,
            resolver.hp_reaction_maximum(state, actor)?,
        ))
    });
    capacity(values).map(Some)
}

fn capacity(values: impl Iterator<Item = Result<(f32, f32), String>>) -> Result<f32, String> {
    let mut current = 0.0f32;
    let mut maximum = 0.0f32;
    for row in values {
        let (hp, limit) = row?;
        current += hp;
        maximum += limit;
    }
    if !maximum.is_finite() || !current.is_finite() {
        return Err("invalid shared health healing recipient".into());
    }
    Ok(maximum - current)
}

/// The struck body can incur a local kill record before the party survives
/// redistribution. Final kills are credited by the ordinary death scan.
pub(crate) fn settle_damage(
    state: &mut BattleState,
    target: &Actor,
    local_hp: f32,
    hero_source: Option<u32>,
) -> Result<f32, String> {
    synchronize(state)?;
    if !member(target) {
        return Ok(local_hp);
    }
    let hp = state.hp(target.key)?;
    if local_hp <= 0.0
        && hp > 0.0
        && !crate::monster_life::awaits_death_skill(state, target)
        && let Some(guid) = hero_source
    {
        let mut properties = state.properties.clone();
        crate::lifecycle::record_hero_kill(state, &mut properties, guid)?;
        state.properties = properties;
    }
    Ok(hp)
}

pub(crate) fn defer_death(state: &mut BattleState, key: ActorKey) {
    if !state.input_context.shared_death_candidates.contains(&key) {
        state.input_context.shared_death_candidates.push(key);
    }
}

/// Reflected and effect damage leave the local value visible to later
/// callbacks, including the actor's burn check. A surviving group must
/// never generate a corpse, Wildfire or a loot request at that point.
pub(crate) fn finish_deferred(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
) -> Result<(), String> {
    synchronize(state)?;
    let dead = take_deferred(state, game, &[])?;
    if !dead.is_empty() && !crate::victory::try_finish_with_uncredited(state, game, &dead, &dead)? {
        crate::lifecycle::clear_monster_effect_kills(state, game, &dead)?;
    }
    Ok(())
}

pub(crate) fn take_deferred(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
    already_dead: &[ActorKey],
) -> Result<Vec<ActorKey>, String> {
    let candidates = std::mem::take(&mut state.input_context.shared_death_candidates);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let actors = state.actors.clone();
    let mut dead = Vec::new();
    for actor in actors.iter().rev().filter(|a| candidates.contains(&a.key)) {
        if already_dead.contains(&actor.key)
            || actor.is_corpse()
            || state.hp(actor.key)? > 0.0
            || crate::monster_life::awaits_death_skill(state, actor)
        {
            continue;
        }
        crate::monster_life::dispatch_monster_death(state, game, actor)?;
        crate::dots::request_monster_death_wildfire(state, game, &Resolver::new(game)?, actor, 0)?;
        dead.push(actor.key);
    }
    Ok(dead)
}

/// Complete the party-wide reverse death scan after a group reaches zero.
/// Indirect victims still leave the queue and contribute their own loot, but
/// their old damage-source fields cannot award a new kill or a kill trigger.
pub(crate) fn complete_deaths<'a>(
    state: &BattleState,
    dead: &'a [ActorKey],
    no_credit: &'a [ActorKey],
) -> Result<(Cow<'a, [ActorKey]>, Cow<'a, [ActorKey]>), String> {
    if dead.is_empty()
        || !state.input_context.boss_rules() && state.steam_qualification.is_none()
        || !state
            .actors
            .iter()
            .any(|a| member(a) && dead.contains(&a.key))
    {
        return Ok((Cow::Borrowed(dead), Cow::Borrowed(no_credit)));
    }
    let mut groups = Vec::new();
    for actor in state.actors.iter() {
        if let Some(id) = group(actor)
            && (dead.contains(&actor.key)
                || !actor.is_corpse()
                    && !crate::monster_life::awaits_death_skill(state, actor)
                    && state.hp(actor.key)? <= 0.0)
        {
            groups.push((actor.key, id));
        }
    }
    Ok(expand_deaths(dead, no_credit, &groups))
}

fn expand_deaths<'a>(
    dead: &'a [ActorKey],
    no_credit: &'a [ActorKey],
    groups: &[(ActorKey, u32)],
) -> (Cow<'a, [ActorKey]>, Cow<'a, [ActorKey]>) {
    let mut all = Cow::Borrowed(dead);
    let mut indirect = Cow::Borrowed(no_credit);
    for &(key, id) in groups.iter().rev() {
        if all.contains(&key)
            || !groups
                .iter()
                .any(|(other, group)| *group == id && dead.contains(other))
        {
            continue;
        }
        all.to_mut().push(key);
        if !indirect.contains(&key) {
            indirect.to_mut().push(key);
        }
    }
    (all, indirect)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_counter_can_overkill_one_body_and_leave_the_next_counter_live() {
        let first = redistributed_hp([-3.0, 5.0, 5.0, 5.0].into_iter().map(Ok)).unwrap();
        assert_eq!(first, 3.0);
        let second =
            redistributed_hp([first - 12.0, first, first, first].into_iter().map(Ok)).unwrap();
        assert_eq!(second, 0.0);
        assert_eq!(
            redistributed_hp([-4.5, 0.5, 0.5, 0.5].into_iter().map(Ok)),
            Ok(-0.75)
        );
    }

    #[test]
    fn temporary_overheal_and_later_damage_use_the_recipient_before_redistribution() {
        let prior = capacity([(5.0, 6.0), (5.0, 12.0)].into_iter().map(Ok)).unwrap();
        assert_eq!(prior, 8.0);
        let local = 5.0 + prior;
        assert_eq!(
            capacity([(local, 6.0), (5.0, 12.0)].into_iter().map(Ok)),
            Ok(0.0)
        );
        assert_eq!(
            redistributed_hp([local - 4.0, 5.0].into_iter().map(Ok)),
            Ok(7.0)
        );
    }

    #[test]
    fn reverse_scan_adds_only_indirect_members_once_without_kill_credit() {
        let key = |guid| ActorKey {
            side: Side::Monsters,
            guid,
        };
        let party = [(key(1), 17), (key(2), 17), (key(3), 23), (key(4), 17)];
        let direct = [key(2)];
        let (dead, exempt) = expand_deaths(&direct, &[], &party);
        assert_eq!(&*dead, &[key(2), key(4), key(1)]);
        assert_eq!(&*exempt, &[key(4), key(1)]);
        let (again, same) = expand_deaths(&dead, &exempt, &party);
        assert_eq!(again, dead);
        assert_eq!(same, exempt);
    }
}
