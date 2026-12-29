//! Native ordinary round transition and speed rolls. Unknown round effects,
//! unaligned stall penalties and unmodeled reorder paths reject.
use crate::{
    battle_state::{BattleState, QueueSlot, Side},
    combat_stats::Resolver,
    native_schema::Value,
    native_tree::Node,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;

fn bonus_slot(actor: crate::battle_state::ActorKey, priority: f32, skill_override: u32) -> QueueSlot {
    let bits = priority.to_bits();
    let mut raw = vec![0; 24];
    raw[8..12].copy_from_slice(&bits.to_le_bytes());
    raw[12] = 1;
    raw[16..20].copy_from_slice(&skill_override.to_le_bytes());
    QueueSlot { actor: Some(actor), priority_bits: bits, is_bonus: 1, skill_override, raw }
}

/// 5a8e70 inserts a regular initiative for the recipient after the current
/// physical slot. The priority is midway to its successor, or current minus
/// one when the source turn is last. No initiative roll is made.
pub(crate) fn insert_next_turns(
    state: &mut BattleState, actor: &crate::battle_state::Actor, count: u32,
) -> Result<(), String> {
    let cursor = state.context.cursor as usize;
    let current = state.queue.get(cursor).ok_or("missing initiative for granted turn")?;
    if count as usize > 32usize.saturating_sub(state.queue.len()) {
        return Err("无法预测: effect initiative exceeds the supported queue size".into());
    }
    let priority = f32::from_bits(current.priority_bits);
    for _ in 0..count {
        let next = state.queue.get(cursor + 1).map(|slot| f32::from_bits(slot.priority_bits));
        let bits = immediate_priority(priority, next).to_bits();
        let mut raw = vec![0; 24];
        raw[8..12].copy_from_slice(&bits.to_le_bytes());
        state.queue.insert(cursor + 1, QueueSlot {
            actor: Some(actor.key), priority_bits: bits, is_bonus: 0, skill_override: 0, raw,
        });
    }
    save_queue_side(state, if actor.hero.is_some() { Side::Heroes } else { Side::Monsters })
}

fn immediate_priority(current: f32, next: Option<f32>) -> f32 {
    next.map_or(current - 1.0, |n| (current - n) * 0.5 + n)
}

#[test]
fn immediate_grants_insert_at_the_same_cursor_without_a_speed_roll() {
    let first = immediate_priority(8.0, None);
    assert_eq!(first, 7.0);
    assert_eq!(immediate_priority(8.0, Some(first)), 7.5);
    assert_eq!(immediate_priority(8.0, Some(4.0)), 6.0);
}

/// SaveBattle writes native Heroes and Monsters as separate lists, each in
/// physical initiative order. A controlled Hero keeps its native type.
pub(crate) fn save_queue_side(state: &mut BattleState, side: Side) -> Result<(), String> {
    let steam = state.steam_qualification.is_some();
    let (name, guid_field) = match side {
        Side::Heroes => ("heroes", "roster_guid"),
        Side::Monsters => ("monsters", "battle_guid"),
    };
    let mut rows = Vec::new();
    for slot in &state.queue {
        let Some(key) = slot.actor else { continue };
        let saved_side = if steam {
            let actor = state.actors.iter().find(|actor| actor.key == key)
                .ok_or("missing native initiative actor")?;
            if actor.hero.is_some() { Side::Heroes } else { Side::Monsters }
        } else {
            key.side
        };
        if saved_side != side {
            continue;
        }
        let mut fields = vec![
            Node::primitive(guid_field, Value::Uint32(key.guid)),
            Node::primitive("initiative", Value::Float32 {
                bits: slot.priority_bits, value: f64::from(f32::from_bits(slot.priority_bits)),
            }),
            Node::primitive("is_bonus", Value::Bool(slot.is_bonus != 0)),
            Node::primitive("combat_skill_id_override", Value::Uint32(slot.skill_override)),
        ];
        if steam {
            fields.push(Node::primitive("is_daze_deferred", Value::Bool(slot.daze_deferred())));
        }
        rows.push(Node::object(&rows.len().to_string(), fields));
    }
    state.properties.replace_subtree(
        "battle-heroes", &format!("/base_root/battle/initiative/{name}"), Node::object(name, rows),
    )
}

/// At the end of a turn, last-skill and guaranteed desires can schedule an
/// immediate Monster follow-up. The next-turn boundary sees the amended list.
pub(crate) fn registered_bonus_slot(state: &BattleState, actor: &crate::battle_state::Actor) -> bool {
    state.steam_qualification.is_some() && actor.hero.is_none() && actor.key.side == Side::Monsters
        && state.queue.get(state.context.cursor as usize).is_some_and(|slot|
            slot.actor == Some(actor.key) && slot.is_bonus == 1 && (slot.skill_override == 0
                || actor.definition.skills.iter().any(|skill| dd_data::dson013::hash(&skill.id) == slot.skill_override)))
}

pub(crate) fn supports_corpse_bonus(state: &BattleState, actor: &crate::battle_state::Actor) -> bool {
    state.steam_qualification.is_some() && actor.hero.is_none()
        && actor.definition.mechanics.brain.as_ref().is_some_and(has_corpse_bonus)
}

pub(crate) fn has_corpse_bonus(brain: &dd_data::mechanics::Brain) -> bool {
    !brain.bonus_initiative_desires.is_empty()
                && brain.bonus_initiative_desires.iter().all(|row| {
                    let data = &row["data"];
                    row["type"] == "ally_actor_class_count"
                        && matches!(data["ally_base_class_id"].as_str(), Some("corpse" | "corpse_large"))
                        && data["is_round_finish"] == true && data["is_post_turn"] == true
                        && data["is_pre_turn"] == false && data["is_round_start"] == false
                        && data["is_round_in_progress"] == false
                        && data["ally_actor_class_count"] == 1 && data["ignore_if_stun"] == true
                        && data["is_cooldown_enabled"] == true
                })
}

pub(crate) fn post_turn_bonus(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let steam = state.steam_qualification.is_some();
    if steam {
        steam_post_turn_bonus(state, game)?;
    }
    let cursor = state.context.cursor as usize;
    let active = state.queue.get(cursor).ok_or("post-turn initiative slot absent")?;
    if active.is_bonus != 0 { return Ok(()); }
    let next = state.queue.iter().skip(cursor + 1).find(|slot| slot.actor.is_some());
    let phase = if next.is_some() { "is_round_in_progress" } else { "is_round_finish" };
    let last_skill = state.input_context.active_monster_skill.as_ref().map(|(_, skill)| skill.as_str());
    let mut grants = Vec::new();
    for actor in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none()) {
        let corpse_bonus = supports_corpse_bonus(state, actor);
        if !corpse_bonus && (steam || !state.input_context.boss_rules()) { continue; }
        let Some(brain) = &actor.definition.mechanics.brain else { continue };
        for desire in &brain.bonus_initiative_desires {
            let data = &desire["data"];
            if data["is_post_turn"] != true || data[phase] != true {
                continue;
            }
            let death = desire["type"] == "death";
            let hp = state.hp(actor.key)?;
            let qualifies = match desire["type"].as_str() {
                Some("death") => hp <= 0.0 && crate::monster_life::awaits_death_skill(state, actor),
                Some("guaranteed") => true,
                Some("last_skill") => last_skill == data["last_combat_skill_id"].as_str() && last_skill.is_some(),
                Some("ally_actor_class_count") => {
                    let class = data["ally_base_class_id"].as_str().ok_or("bonus ally class absent")?;
                    let min = data["ally_count_min"].as_u64().ok_or("bonus minimum ally count absent")?;
                    let max = data["ally_count_max"].as_u64().ok_or("bonus maximum ally count absent")?;
                    let mut count = 0;
                    for ally in state.actors.iter().filter(|ally| ally.key != actor.key
                        && ally.key.side == Side::Monsters && ally.hero.is_none()
                        && ally.definition.mechanics.family == class) {
                        count += u64::from(state.hp(ally.key)? > 0.0);
                    }
                    (min..=max).contains(&count)
                }
                _ => continue,
            };
            if !qualifies || !death && hp <= 0.0 {
                continue;
            }
            let allowed = ["is_round_start", "is_round_in_progress", "is_round_finish", "is_pre_turn",
                           "is_post_turn", "last_combat_skill_id", "monsters_size_limit", "combat_skill_id_override",
                           "ally_base_class_id", "ally_count_min", "ally_count_max"];
            if data.as_object().is_none_or(|row| row.keys().any(|name| !allowed.contains(&name.as_str())
                && !(corpse_bonus && matches!(name.as_str(), "ally_actor_class_count" | "ignore_if_stun" | "is_cooldown_enabled")))) {
                return Err("无法预测: additional post-turn bonus conditions".into());
            }
            if let Some(limit) = data["monsters_size_limit"].as_u64() {
                let width: u64 = state.actors.iter().filter(|actor| actor.key.side == Side::Monsters)
                    .map(|actor| u64::from(actor.formation_mask.count_ones())).sum();
                if width > limit { continue; }
            }
            let override_id = data["combat_skill_id_override"].as_str().filter(|id| !id.is_empty());
            let skill = override_id.map_or(0, dd_data::dson013::hash);
            if corpse_bonus && (state.properties.float(&actor.document, &format!("{}/stunned", actor.actor_path))? > 0.0
                || crate::monster_ai::cooldowns(state, actor)?.get(&skill).is_some_and(|count| *count > 0))
            {
                continue;
            }
            if !state.queue.iter().skip(cursor + 1)
                .any(|slot| slot.is_bonus != 0 && slot.actor == Some(actor.key) && slot.skill_override == skill)
            {
                grants.push((actor.key, skill));
            }
            break;
        }
    }
    if grants.is_empty() { return Ok(()); }
    // AddMonsterBonusInitiatives inserts after the physical current slot.
    // It uses the second following slot for its midpoint, or the tail - 1.
    for (base, (actor, skill_override)) in (cursor..).zip(grants) {
        let at = base + 1;
        let current = f32::from_bits(state.queue[base].priority_bits);
        let priority = if let Some(after) = state.queue.get(at + 1) {
            current + (current - f32::from_bits(after.priority_bits)) * -0.5
        } else {
            f32::from_bits(state.queue.last().ok_or("missing initiative tail")?.priority_bits) - 1.0
        };
        state.queue.insert(at, bonus_slot(actor, priority, skill_override));
    }
    save_queue_side(state, Side::Monsters)
}

fn round_start_bonus(state: &mut BattleState, game: &GameData, queue: &mut Vec<QueueSlot>) -> Result<(), String> {
    let actors = std::sync::Arc::clone(&state.actors);
    let mut grants = Vec::new();
    for actor in actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none()) {
        // Only opening desires are handled here. 5af7da advances the
        // insertion index on the first grant, so 59ecb6 no longer sees
        // RoundStart for later actors in the same pre-turn pass.
        if !grants.is_empty() { break; }
        if state.hp(actor.key)? <= 0.0 { continue; }
        if (state.steam_qualification.is_some() || state.input_context.farm_wave.is_some())
            && let Some(brain) = &actor.definition.mechanics.brain
        {
            let enemy_count = actors.iter().filter(|ally| ally.key.side == Side::Monsters).count() as u64;
            let hero_count = actors.len() as u64 - enemy_count;
            let enemy_size = actors.iter().filter(|ally| ally.key.side == Side::Monsters
                && (ally.hero.is_some() || !ally.definition.mechanics.boss.restrictions.no_brain_size))
                .map(|ally| u64::from(ally.definition.size)).sum::<u64>();
            for desire in &brain.bonus_initiative_desires {
                let data = &desire["data"];
                if data["is_pre_turn"] != true || data["is_round_start"] != true
                    || data["is_post_turn"] != false || data["is_round_in_progress"] != false
                    || data["is_round_finish"] != false
                    || !data.as_object().is_some_and(|fields| fields.keys().all(|key| matches!(key.as_str(),
                        "is_pre_turn" | "is_post_turn" | "is_round_start" | "is_round_in_progress" | "is_round_finish"
                        | "is_cooldown_enabled" | "combat_skill_id_override" | "monsters_min" | "monsters_max"
                        | "ally_base_class_id" | "ally_count_min" | "ally_count_max"
                        | "round_min" | "round_max" | "heroes_min" | "heroes_max" | "monsters_size_limit"
                        | "is_valid_if_stunned" | "ignore_if_stun" | "health_ratio_threshold" | "is_under_threshold")))
                {
                    continue;
                }
                let bound = |name: &str, default| {
                    data.get(name).map_or(Ok(default), |value| {
                        value.as_u64().ok_or("invalid round-start bonus count")
                    })
                };
                // Round-opening actions evaluate the common bounds and stun gate before
                // dispatching the specific desire callback.
                if !(bound("round_min", 0)?..=bound("round_max", u64::MAX)?).contains(&u64::from(state.context.round))
                    || !(bound("monsters_min", 0)?..=bound("monsters_max", u64::MAX)?).contains(&enemy_count)
                    || !(bound("heroes_min", 0)?..=bound("heroes_max", u64::MAX)?).contains(&hero_count)
                    || enemy_size > bound("monsters_size_limit", u64::MAX)?
                    || data["is_valid_if_stunned"] == false
                        && state.properties.float(&actor.document, &format!("{}/stunned", actor.actor_path))? > 0.0
                {
                    continue;
                }
                match desire["type"].as_str() {
                    Some("guaranteed") if data["is_cooldown_enabled"] == true
                        || ["monsters_min", "monsters_max", "round_min", "round_max"]
                            .iter().any(|key| data.get(key).is_some()) => {}
                    Some("hp_ratio_threshold") => {
                        if !bonus_hp_ratio_threshold(state, game, actor, state.hp(actor.key)?, data)? {
                            continue;
                        }
                    }
                    Some("ally_actor_class_count") => {
                        let class = data["ally_base_class_id"].as_str()
                            .ok_or("round-start bonus ally class absent")?;
                        let min = data["ally_count_min"].as_u64()
                            .ok_or("round-start bonus minimum ally count absent")?;
                        let max = data["ally_count_max"].as_u64()
                            .ok_or("round-start bonus maximum ally count absent")?;
                        // Steam walks the physical enemy list and
                        // excludes the performer from base-class matches.
                        let count = actors.iter().filter(|ally| ally.key.side == Side::Monsters
                            && ally.key != actor.key && crate::monster_ai::matches_base_class(state, ally, class))
                            .count() as u64;
                        if !(min..=max).contains(&count) { continue; }
                    }
                    _ => continue,
                }
                let skill = data["combat_skill_id_override"].as_str().filter(|id| !id.is_empty());
                if accept_override(state, game, actor, data, skill)? {
                    grants.push((actor.key, skill.map_or(0, dd_data::dson013::hash)));
                    break;
                }
            }
            if !grants.is_empty() { continue; }
        }
        let (skill, size_limit) = match actor.definition.mechanics.family.as_str() {
            "prophet" => ("prophet_mark", None),
            "brigand_cannon" => ("cannon_summon", Some(3)),
            _ => continue,
        };
        let brain = actor.definition.mechanics.brain.as_ref().ok_or("round-start Monster brain absent")?;
        let authored = brain.bonus_initiative_desires.iter().any(|row| {
            let data = &row["data"];
            row["type"] == "guaranteed" && data["combat_skill_id_override"] == skill
                && data["is_round_start"] == true && data["is_pre_turn"] == true
                && data["is_round_in_progress"] == false && data["is_round_finish"] == false
                && data["is_post_turn"] == false && data["monsters_size_limit"].as_u64() == size_limit
                && data.as_object().is_some_and(|fields| fields.len() == 6 + usize::from(size_limit.is_some()))
        });
        if !authored {
            return Err(format!("无法预测: round-start initiative differs for {}", actor.class));
        }
        if let Some(limit) = size_limit {
            // AddMonsterBonusInitiatives omits classes whose battle modifier
            // excludes their size from the brain (such as replaceable corpses).
            let size: u64 = state.actors.iter().filter(|actor| actor.key.side == Side::Monsters
                && (actor.hero.is_some() || !actor.definition.mechanics.boss.restrictions.no_brain_size))
                .map(|actor| u64::from(actor.definition.size)).sum();
            if size > limit { continue; }
        }
        grants.push((actor.key, dd_data::dson013::hash(skill)));
    }
    // Steam 5af6c1–5af7da inserts each opening grant at the next
    // physical index in enemy-party order, without an initiative roll.
    for (index, (actor, skill)) in grants.into_iter().enumerate() {
        let current = queue.get(index).ok_or("round-start initiative queue absent")?;
        let priority = f32::from_bits(current.priority_bits);
        let priority = if index == 0 {
            priority + 1.0
        } else if let Some(after) = queue.get(index + 1) {
            priority - (priority - f32::from_bits(after.priority_bits)) * 0.5
        } else {
            priority - 1.0
        };
        queue.insert(index, bonus_slot(actor, priority, skill));
    }
    Ok(())
}

pub(crate) fn sort_after_summon(state: &mut BattleState) -> Result<(), String> {
    sort_remaining_initiative(state, true)
}

pub(crate) fn append_steam_rolled_turn(
    state: &mut BattleState, game: &GameData, key: crate::battle_state::ActorKey,
    base_speed: bool, roll: u32,
) -> Result<(), String> {
    let actor = state.actors.iter().find(|actor| actor.key == key)
        .ok_or("rolled initiative actor absent")?;
    let resolver = Resolver::new(game)?;
    let speed = if base_speed {
        // A summon enters the initiative queue before receiving the
        // raid's persistent light and modifier buffs.
        resolver.base_initiative_speed(actor)?
    } else {
        resolver.initiative_speed(state, actor)?
    };
    let mut priority = roll as f32 + speed * f32::from_bits(0x3f8020c5);
    let cursor = state.context.cursor as usize;
    let ceiling = f32::from_bits(state.queue.get(cursor)
        .ok_or("missing current initiative for new turn")?.priority_bits);
    // Fold an extra turn above the current one back below it.
    if priority > ceiling {
        let mut maximum = 0.0_f32;
        for slot in &state.queue {
            let Some(queued) = slot.actor else { continue };
            let queued = state.actors.iter().find(|actor| actor.key == queued)
                .ok_or("missing queued actor for rolled initiative")?;
            maximum = maximum.max(resolver.initiative_speed(state, queued)? + game.rules.initiative_base as f32);
        }
        priority = ceiling - (1.0 - (priority / maximum).min(0.99).abs());
    }
    let priority_bits = priority.to_bits();
    let mut raw = vec![0; 24];
    raw[8..12].copy_from_slice(&priority_bits.to_le_bytes());
    state.queue.push(QueueSlot {
        actor: Some(key), priority_bits, is_bonus: 0, skill_override: 0, raw,
    });
    Ok(())
}

pub(crate) fn add_effect_turns(
    state: &mut BattleState, game: &GameData, target: &crate::battle_state::Actor, count: u32,
) -> Result<(), String> {
    let bound = u32::try_from(game.rules.initiative_base).map_err(|_| "invalid initiative base")?;
    if count as usize > 32usize.saturating_sub(state.queue.len()) {
        return Err("无法预测: effect initiative exceeds the supported queue size".into());
    }
    // Clear the ceiling flag for this caller. Summons still use
    // append_steam_rolled_turn's separate priority folding path.
    for _ in 0..count {
        let speed = Resolver::new(game)?.initiative_speed(state, target)?;
        let roll = state.rng.draw("Battle", "effect-granted ordinary initiative", Call::IntN(bound))?
            .parse::<u32>().map_err(|error| error.to_string())?;
        let priority_bits = (roll as f32 + speed * f32::from_bits(0x3f8020c5)).to_bits();
        let mut raw = vec![0; 24];
        raw[8..12].copy_from_slice(&priority_bits.to_le_bytes());
        state.queue.push(QueueSlot { actor: Some(target.key), priority_bits, is_bonus: 0, skill_override: 0, raw });
    }
    // Pass (true, false) for both ordinary grants and removals.
    sort_remaining_initiative(state, false)
}

fn previous_skill_performer(state: &BattleState) -> Result<Option<u32>, String> {
    let uses = state.input_context.hero_skill_uses.as_deref()
        .ok_or("无法预测: repeated Monster initiative history absent")?;
    Ok(if let [use_] = uses { use_.actor.map(|key| key.guid) } else { None })
}

fn sort_remaining_initiative(
    state: &mut BattleState, repeat_after_current: bool,
) -> Result<(), String> {
    let cursor = state.context.cursor as usize;
    if cursor >= state.queue.len() {
        return Err("missing current initiative for Steam reordering".into());
    }
    let next_slot = cursor + 1;
    let sort_start = if cursor != 0 && next_slot < state.queue.len() { next_slot } else { 0 };
    let tail = &mut state.queue[sort_start..];
    if tail.iter().any(|slot| !f32::from_bits(slot.priority_bits).is_finite()) {
        return Err("invalid native initiative priority".into());
    }
    sort_by_priority(tail);
    let (start, previous) = if repeat_after_current {
        (next_slot, state.queue[cursor].actor.map(|key| key.guid))
    } else {
        (0, previous_skill_performer(state)?)
    };
    separate_monster_turns(&mut state.queue, &state.actors, start, previous);
    save_queue_side(state, Side::Heroes)?;
    save_queue_side(state, Side::Monsters)
}

fn sort_by_priority(queue: &mut [QueueSlot]) {
    queue.sort_by(|a, b| {
        f32::from_bits(b.priority_bits).partial_cmp(&f32::from_bits(a.priority_bits)).unwrap()
    });
}

fn separate_monster_turns(
    queue: &mut [QueueSlot], actors: &[crate::battle_state::Actor],
    start: usize, mut previous: Option<u32>,
) {
    // Steam 5a9190–5a9285 skips null slots and looks for a different GUID.
    // If none follows the duplicate, it uses the last earlier alternative.
    let mut last_distinct = 0;
    for index in start..queue.len() {
        let Some(key) = queue[index].actor else { continue; };
        if previous != Some(key.guid) {
            previous = Some(key.guid);
            last_distinct = index;
        } else if actors.iter().any(|actor| actor.key == key && actor.hero.is_none()) {
            let mut alternate = index;
            for (other, slot) in queue.iter().enumerate().skip(start) {
                if other == index || slot.actor.is_none_or(|other| other.guid == key.guid) {
                    continue;
                }
                alternate = other;
                if index < other {
                    last_distinct = index;
                    break;
                }
            }
            queue.swap(last_distinct, alternate);
            previous = queue[last_distinct].actor.map(|key| key.guid);
        }
    }
}

pub fn start_next_round(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let round = state
        .context
        .round
        .checked_add(1)
        .ok_or("native round overflow")?;
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    let boss = state.input_context.boss_rules();
    for actor in state.actors.iter() {
        let corpse = actor.is_corpse();
        let dead = if actor.key.side == Side::Heroes {
            crate::lifecycle::hero_is_dead(state, actor)?
        } else {
            state.hp(actor.key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, actor)
        };
        let mechanics = &actor.definition.mechanics;
        let steam_shambler = state.steam_qualification.is_some()
            && mechanics.family == "shambler"
            && mechanics.boss.tags.as_slice() == ["boss"];
        let ordinary_large = actor.key.side == Side::Monsters
            && actor.definition.size == 2
            && (corpse
                || ((mechanics.boss.tags.is_empty() || steam_shambler)
                    && mechanics.boss.shared_health.is_none()
                    && mechanics.boss.shifter.is_none()
                    && mechanics.boss.modes.is_empty()
                    && mechanics.boss.companion.is_none()
                    && mechanics.lifecycle.aura_heroes.is_empty()
                    && mechanics.lifecycle.aura_allies.is_empty()
                    && mechanics.lifecycle.spawn.is_empty()
                    && mechanics.lifecycle.wave_spawn.is_empty()));
        let passive_zero_rank = steam && actor.hero.is_none() && actor.definition.size == 0
            && actor.formation_mask == 0 && mechanics.lifecycle.turns == 0;
        if dead || (actor.definition.size != 1 && !ordinary_large && !passive_zero_rank
            && !((boss || steam && (mechanics.boss.shifter.is_some() || crate::shared_health::member(actor)))
                && actor.key.side == Side::Monsters && (2..=4).contains(&actor.definition.size))) {
            return Err("无法预测: end-of-round death/corpse/large-actor hooks".into());
        }
        if actor.hero.is_some() && state.hp(actor.key)? == 0.0 {
            crate::death_door::require_active(state, game, actor)?;
        }
        if actor.key.side == Side::Monsters
            && !corpse
            && !boss
            && ((actor.definition.mechanics.lifecycle.turns != 1
                && !steam)
                || actor
                    .definition
                    .mechanics
                    .brain
                    .as_ref()
                    .is_none_or(|b| !b.bonus_initiative_desires.is_empty()
                        && !supports_corpse_bonus(state, actor)))
        {
            return Err("无法预测: special Monster round initiatives".into());
        }
        let control = state.properties.value(
            &actor.document, &format!("{}/controlling_actor_guid", actor.actor_path),
        )?;
        let duration = state.properties.value(
            &actor.document, &format!("{}/controlling_duration", actor.actor_path),
        )?;
        if control != &Value::Uint32(0) || duration != &Value::Uint32(0) {
            let supported = steam && state.input_context.steam_boss_rules
                && actor.key.side == Side::Monsters && actor.hero.is_some()
                && matches!(duration, Value::Uint32(1 | 2))
                && matches!(control, Value::Uint32(guid) if *guid != 0 && state.actors.iter().any(|source|
                    source.hero.is_none() && source.key.side == Side::Monsters && source.key.guid == *guid));
            if !supported {
                return Err("无法预测: controlled actor round hook".into());
            }
        }
        // Steam 5a672f only ages shields with clock 10. The original
        // single-player shield grants use the default clock 7.
        if !steam
            && crate::health_damage_block::count(state, actor)? != 0
        {
            return Err("无法预测: health damage block round hook".into());
        }
        let mode = state.properties.value(
            &actor.document,
            &format!("{}/current_mode_id", actor.actor_path),
        )?;
        if mode != &Value::Uint32(0) {
            if actor.hero.is_some() {
                let Value::Uint32(id)=mode else{return Err("无法预测: Hero round mode type".into())};
                crate::mode_effect::ordinary_hero_round_mode(game,&actor.class,*id)?;
            } else {
                let Value::Uint32(mode) = mode else { return Err("invalid Monster round mode".into()); };
                // An offscreen mode changes target selection, leaving the
                // class speed and initiative callbacks intact.
                if !crate::mode_effect::plain_monster_mode(game, &actor.class, *mode)?
                    && !(steam && crate::mode_effect::steam_mode_with_targetability(game, &actor.class, *mode)?)
                {
                    return Err("无法预测: nonplain Monster mode initiative hooks".into());
                }
            }
        }
        for id in state
            .properties
            .children(&actor.document, &format!("{}/buff_group", actor.actor_path))?
        {
            let path = format!("{}/buff_group/{id}", actor.actor_path);
            let duration = state
                .properties
                .value(&actor.document, &format!("{path}/duration_type"))?;
            if !["before_turn", "after_turn", "combat_end", "quest_end"]
                .iter()
                .any(|s| duration == &Value::String((*s).into()))
            {
                if state.steam_qualification.is_some()
                    && crate::buffs::is_living_monster_aura(&state.properties.subtree(&actor.document, &path)?)
                {
                    continue;
                }
                if steam && duration == &Value::String("after_round".into()) {
                    continue;
                }
                return Err("无法预测: round-duration Buff event not aligned".into());
            }
        }
    }
    let mut next = state.clone();
    crate::trinket_events::round_end(&mut next, game)?;
    if steam && let Some(key) = next.actors.first().map(|actor| actor.key) {
        crate::turns::durations(&mut next, key, "after_round")?;
    }
    next.context.round = round;
    next.context.cursor = 0;
    crate::controlled_burn::advance_round(&mut next)?;
    let farm_end = crate::farm_wave::prepare_round_end(&mut next, game)?;
    let mut expires = Vec::new();
    for actor in next.actors.clone().iter() {
        crate::death_door::start_round(&mut next, game, actor)?;
        let lifetime = actor.definition.mechanics.lifecycle.lifetime.filter(|limit| *limit > 0);
        if actor.key.side == Side::Monsters && actor.hero.is_none()
            && (steam || actor.is_corpse() || crate::farm_wave::is_crystal(&next, actor))
            && let Some(lifetime) = lifetime
        {
            // The pre-round pass compares the old counter for equality and
            // queues expiry independently of the class initiative count.
            let path = format!("{}/monster_class_check_counter", actor.path);
            let Value::Uint32(age) = *next.properties.value(&actor.document, &path)? else {
                return Err("invalid monster lifetime counter".into());
            };
            if !steam && age >= lifetime {
                return Err("无法预测: corpse round expiry".into());
            }
            if age == lifetime {
                expires.push(actor.key);
            }
            next.properties.set(&actor.document, &path, Value::Uint32(age.wrapping_add(1)))?;
        }
        let check = format!("{}/check_round_ranks", actor.actor_path);
        let count = format!("{}/rounds_in_ranks", actor.actor_path);
        let old = match next.properties.value(&actor.document, &count)? {
            Value::Uint32(n) => *n,
            _ => return Err("invalid rank round counter".into()),
        };
        let same =
            next.properties.value(&actor.document, &check)? == &Value::Uint32(actor.formation_mask);
        next.properties.set(
            &actor.document,
            &count,
            Value::Uint32(if same {
                old.checked_add(1).ok_or("rank round overflow")?
            } else {
                0
            }),
        )?;
        next.properties
            .set(&actor.document, &check, Value::Uint32(actor.formation_mask))?;
    }
    if steam {
        // 5a6606/5a6628 reset +489 before scheduling the next round.
        for actor in std::sync::Arc::make_mut(&mut next.actors) {
            actor.skip_combined_burn = Some(false);
        }
    }
    // Class turn count, not the presence of a bonus slot, gates the
    // upkeep before phase 9 builds the next round's initiatives.
    let upkeep = next.actors.iter().filter(|actor| actor.key.side == Side::Monsters
        && actor.hero.is_none() && (actor.is_corpse() || expires.contains(&actor.key)
            || steam && actor.definition.mechanics.lifecycle.turns == 0))
        .map(|actor| actor.key).collect::<Vec<_>>();
    let mut dead = Vec::new();
    let mut living_monster_died = false;
    for key in upkeep {
        if expires.contains(&key) {
            let actor = next.actors.iter().find(|actor| actor.key == key)
                .ok_or("expired monster absent")?.clone();
            crate::monster_life::start_death_without_damage(&mut next, game, &actor, -1.0)?;
            living_monster_died |= !actor.is_corpse();
            dead.push(key);
        } else if crate::dots::zero_initiative_round(&mut next, game, key)? {
            living_monster_died |= next.actors.iter().any(|actor| actor.key == key
                && !actor.is_corpse());
            dead.push(key);
        }
    }
    if living_monster_died && crate::victory::try_finish_with_uncredited(
        &mut next, game, &dead, &expires,
    )? {
        *state = next;
        return Ok(());
    }
    crate::lifecycle::clear_round_deaths(&mut next, game, &dead, &expires)?;
    if living_monster_died {
        // These deaths happen after end-of-turn aura maintenance.
        crate::buffs::refresh_monster_auras(&mut next)?;
    }
    // Round-rank/lifetime hooks precede phase9's summon callbacks. New
    // actors have not taken those hooks; a summon reorder resets moved ranks.
    if next.input_context.farm_wave.is_some() {
        crate::farm_wave::settle_round_end(&mut next, game, farm_end)?;
        if next.context.phase == 0 {
            *state = next;
            return Ok(());
        }
    } else {
        crate::stall::round(&mut next, game)?;
    }
    crate::monster_spawn::pre_round_shapes(&mut next, game)?;
    crate::controlled011::round_start(&mut next, game)?;
    // The stall pressure can cause a fatal heart attack at the round
    // boundary, after the previous turn already settled ordinary deaths.
    if next.steam_qualification.is_some() && next.route_loot.is_some()
        && crate::lifecycle::has_fallen_heroes(&next)?
    {
        crate::lifecycle::settle_steam_hero_deaths(&mut next, game, None)?;
        if next.context.phase == 0 {
            *state = next;
            return Ok(());
        }
    }
    let (mut queue, repeats) = roll_queue(&mut next, game, round, boss, steam, None)?;
    if !steam && !boss && !repeats && queue
        .windows(2)
        .any(|v| v[0].priority_bits == v[1].priority_bits)
    {
        let unique = queue.iter().filter_map(|slot| slot.actor.map(|actor| actor.guid))
            .collect::<std::collections::BTreeSet<_>>();
        let uses = next.input_context.hero_skill_uses.as_ref()
            .ok_or("无法预测: tied initiative skill-history context absent")?;
        let previous_collision = matches!(uses.as_slice(), [used] if used.actor.is_none_or(|a| a.side == Side::Monsters));
        if queue.len() > 32 || unique.len() != queue.len() || unique.contains(&0) || previous_collision {
            return Err("无法预测: tied initiative repeated-Monster/large-queue reordering not aligned".into());
        }
    }
    if steam || boss || repeats {
        // The native post-sort pass checks the previous performer at the
        // first slot even when each new Actor has one action. It remembers
        // the last distinct slot.
        // When the repeated Monster has no later alternate, the last
        // eligible earlier slot becomes the swap destination.
        let previous = previous_skill_performer(&next)?;
        separate_monster_turns(&mut queue, &next.actors, 0, previous);
    }
    if steam || boss {
        round_start_bonus(&mut next, game, &mut queue)?;
    }
    install_round_queue(&mut next, round, queue)?;
    *state = next;
    Ok(())
}

fn roll_queue(
    next: &mut BattleState,
    game: &GameData,
    round: u32,
    boss: bool,
    steam: bool,
    mut opening_rolls: Option<&mut Vec<u32>>,
) -> Result<(Vec<QueueSlot>, bool), String> {
    let resolver = Resolver::new(game)?;
    let mut queue = Vec::new();
    let mut repeats = false;
    // Native58b260 visits current party order first, then Enemy order.
    for actor in next.actors.iter() {
        if actor.is_corpse() {
            continue;
        }
        let count = if (boss || steam) && actor.hero.is_none() {
            actor.definition.mechanics.lifecycle.turns
        } else {
            1
        };
        if count > 8 || queue.len() + usize::from(count) > 32 {
            return Err("无法预测: initiative queue outside the verified size".into());
        }
        repeats |= count > 1;
        let speed = resolver.initiative_speed(next, actor)?;
        for _ in 0..count {
        let roll = next
            .rng
            .draw(
                "Battle",
                format_args!("round{round} initiative {:?} (58b3c2/58cd39)", actor.key),
                Call::IntN(
                    game.rules
                        .initiative_base
                        .try_into()
                        .map_err(|_| "invalid initiative base")?,
                ),
            )?
            .parse::<u32>()
            .map_err(|e| e.to_string())?;
        if let Some(rolls) = opening_rolls.as_deref_mut() { rolls.push(roll); }
        let priority = roll as f32 + speed * f32::from_bits(0x3f8020c5);
        if !priority.is_finite() {
            return Err("invalid native initiative result".into());
        }
        let mut raw = match next.queue.iter().find(|q| q.actor == Some(actor.key)) {
            Some(previous) => previous.raw.clone(),
            None if opening_rolls.is_some() => vec![0; 24],
            // Steam recreates every surviving actor's slots, even when a
            // class change or a negative initiative effect erased the old ones.
            None if steam
                || crate::reinforcements::collector_head(next, actor)
                || crate::reinforcements::steam_ectoplasm(next, actor) || boss => vec![0; 24],
            None => return Err("无法预测: initiative actor absent from imported queue".into()),
        };
        if raw.len() != 24 {
            return Err("invalid imported initiative row".into());
        }
        // Retain opaque padding; replace only fields explicitly initialized
        // by native58b3c8/58cdd5. No claim of native padding-byte equivalence.
        raw[8..12].copy_from_slice(&priority.to_bits().to_le_bytes());
        raw[12] = 0;
        raw[16..20].copy_from_slice(&0u32.to_le_bytes());
        if next.steam_qualification.is_some() {
            raw[20] = 0;
        }
        queue.push(QueueSlot {
            actor: Some(actor.key),
            priority_bits: priority.to_bits(),
            is_bonus: 0,
            skill_override: 0,
            raw,
        });
        }
    }
    sort_by_priority(&mut queue);
    Ok((queue, repeats))
}

fn install_round_queue(next: &mut BattleState, round: u32, queue: Vec<QueueSlot>) -> Result<(), String> {
    next.queue = queue;
    save_queue_side(next, Side::Heroes)?;
    save_queue_side(next, Side::Monsters)?;
    next.properties.set(
        "battle-heroes",
        "/base_root/battle/round",
        Value::Uint32(round),
    )?;
    next.properties.set(
        "battle-heroes",
        "/base_root/battle/currentturn",
        Value::Uint32(0),
    )?;
    next.properties.set(
        "battle-heroes",
        "/base_root/battle/before_turn_save",
        Value::Bool(true),
    )?;
    let seed = next
        .rng
        .draw("Battle", "round-start native save (590326)", Call::GetSeed)?
        .parse::<i32>()
        .map_err(|e| e.to_string())?;
    next.properties.set(
        "battle-heroes",
        "/base_root/battle/seed",
        Value::Int32(seed),
    )?;
    next.context.phase = 17;
    Ok(())
}


/// Only a surviving physical slot can reopen selection after an extra action.
pub(crate) fn retains_turn(state: &BattleState, key: crate::battle_state::ActorKey) -> bool {
    state.steam_qualification.is_none()
        || state.queue.get(state.context.cursor as usize).is_some_and(|slot| slot.actor == Some(key))
}

/// Replace a removed future turn with the last eligible slot of the same
/// physical kind. Leave the priority intact in the newly vacated slot.
fn clear_matching_turns(
    queue: &mut [QueueSlot], cursor: usize, actor: crate::battle_state::ActorKey, count: u32,
    mut can_replace: impl FnMut(crate::battle_state::ActorKey) -> Result<bool, String>,
) -> Result<(), String> {
    let mut removed = 0;
    for index in 0..queue.len() {
        if queue[index].actor != Some(actor) { continue; }
        let mut clear = index;
        if index > cursor {
            for later in (index + 1..queue.len()).rev() {
                if let Some(key) = queue[later].actor && can_replace(key)? {
                    queue[index] = queue[later].clone();
                    clear = later;
                    break;
                }
            }
        }
        queue[clear].actor = None;
        queue[clear].raw[..8].fill(0);
        // Past and current slots never spend the quota. Do not revisit a
        // replacement, even if it is another turn of the same actor.
        if index > cursor {
            removed += 1;
            if removed == count { break; }
        }
    }
    Ok(())
}

pub(crate) fn remove_turns(
    state: &mut BattleState, actor: crate::battle_state::ActorKey, count: u32,
) -> Result<(), String> {
    if count == 0 { return Err("invalid initiative reduction".into()); }
    let cursor = state.context.cursor as usize;
    if state.steam_qualification.is_some() {
        let hero = state.actors.iter().find(|a| a.key == actor)
            .ok_or("无法预测: initiative reduction actor absent")?.hero.is_some();
        let mut queue = state.queue.clone();
        clear_matching_turns(&mut queue, cursor, actor, count, |key| {
            let candidate = state.actors.iter().find(|a| a.key == key)
                .ok_or("无法预测: initiative replacement actor absent")?;
            if candidate.is_corpse() || candidate.hero.is_some() != hero { return Ok(false); }
            let dead = if hero {
                crate::lifecycle::hero_is_dead(state, candidate)?
            } else {
                crate::monster_life::guard_is_dead(state, candidate)?
            };
            Ok(!dead)
        })?;
        state.queue = queue;
        return sort_remaining_initiative(state, false);
    }
    clear_matching_turns(&mut state.queue, cursor, actor, count, |_| Ok(false))?;
    save_queue_side(state, actor.side)
}

#[test]
fn negative_initiative_counts_future_slots_and_preserves_replacement_metadata() {
    use crate::battle_state::ActorKey;
    let a = ActorKey { side: Side::Heroes, guid: 1 };
    let b = ActorKey { side: Side::Heroes, guid: 2 };
    let m = ActorKey { side: Side::Monsters, guid: 3 };
    let mut slots = vec![bonus_slot(a, 8., 0), bonus_slot(a, 7., 0), bonus_slot(a, 6., 0),
        bonus_slot(a, 5., 0), bonus_slot(b, 4., 17), bonus_slot(m, 3., 0)];
    clear_matching_turns(&mut slots, 1, a, 1, |key| Ok(key.side == Side::Heroes)).unwrap();
    assert_eq!(slots.iter().map(|s| s.actor).collect::<Vec<_>>(),
        [None, None, Some(b), Some(a), None, Some(m)]);
    assert_eq!(slots[2].priority_bits, 4f32.to_bits());
    assert_eq!(slots[2].skill_override, 17);
    assert_eq!(slots[4].priority_bits, 4f32.to_bits());
    // A second queued effect is legal when the current pointer is already null.
    clear_matching_turns(&mut slots, 1, a, 9, |key| Ok(key.side == Side::Heroes)).unwrap();
    assert_eq!(slots.iter().filter_map(|s| s.actor).collect::<Vec<_>>(), [b, m]);
}

fn accept_override(
    state: &mut BattleState, game: &GameData, actor: &crate::battle_state::Actor,
    data: &serde_json::Value, skill: Option<&str>,
) -> Result<bool, String> {
    let Some(skill) = skill else { return Ok(true); };
    let hash = dd_data::dson013::hash(skill);
    let mut values = crate::monster_ai::cooldowns(state, actor)?;
    let cooldown = values.get(&hash).copied().unwrap_or_default();
    if data["is_cooldown_enabled"] == true && cooldown > 0
        || !crate::monster_ai::bonus_targets_available(state, game, actor, skill)?
    {
        // 59f0b4 decrements this override only after its qualifying desire
        // cannot use it. A later desire sees the updated cooldown.
        if data["decrement_combat_skill_id_override_cooldown"] == true && cooldown > 0 {
            values.insert(hash, cooldown - 1);
            crate::monster_ai::save_cooldowns(state, actor, &values)?;
        }
        return Ok(false);
    }
    crate::monster_ai::update_cooldowns(state, actor, values, skill)?;
    Ok(true)
}

fn bonus_hp_ratio_threshold(
    state: &BattleState, game: &GameData, actor: &crate::battle_state::Actor,
    hp: f32, data: &serde_json::Value,
) -> Result<bool, String> {
    // The health-ratio condition checks this inclusive threshold only for hp_ratio_threshold.
    let max_hp = Resolver::new(game)?.hp_reaction_maximum(state, actor)?;
    let ratio = (hp / max_hp).max(0.0);
    let threshold = data["health_ratio_threshold"].as_f64().ok_or("bonus HP threshold absent")? as f32;
    Ok(if data["is_under_threshold"] == true { ratio <= threshold } else { ratio >= threshold })
}

fn steam_post_turn_bonus(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let cursor = state.context.cursor as usize;
    state.queue.get(cursor).ok_or("post-turn initiative slot absent")?;
    // 5af5b4 records the last non-null regular slot. 59ecc1 treats physical
    // index zero as the opening, even if a bonus slot is also in the queue.
    let last_regular = state.queue.iter().rposition(|slot| slot.actor.is_some() && slot.is_bonus == 0).unwrap_or(0);
    let last_skill = state.input_context.active_monster_skill.as_ref().map(|(_, skill)| skill.clone());
    let actors = std::sync::Arc::clone(&state.actors);
    let enemy_count = actors.iter().filter(|actor| actor.key.side == Side::Monsters).count() as u64;
    let hero_count = actors.len() as u64 - enemy_count;
    let enemy_size: u64 = actors.iter().filter(|actor| actor.key.side == Side::Monsters
        && (actor.hero.is_some() || !actor.definition.mechanics.boss.restrictions.no_brain_size))
        .map(|actor| u64::from(actor.definition.size)).sum();
    let attack_damage_families = std::mem::take(&mut state.input_context.attack_damage_families);
    let mut grants = Vec::new();
    for actor in actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none()) {
        if supports_corpse_bonus(state, actor) { continue; }
        let Some(brain) = &actor.definition.mechanics.brain else { continue };
        let phase = match cursor + grants.len() {
            0 => "is_round_start",
            index if index == last_regular => "is_round_finish",
            _ => "is_round_in_progress",
        };
        for desire in &brain.bonus_initiative_desires {
            let data = &desire["data"];
            if data["is_post_turn"] != true || data[phase] != true {
                continue;
            }
            let death = desire["type"] == "death";
            let hp = state.hp(actor.key)?;
            let eligible = |value: u64, min: &str, max: &str| {
                (data[min].as_u64().unwrap_or(0)..=data[max].as_u64().unwrap_or(u64::MAX)).contains(&value)
            };
            if !eligible(u64::from(state.context.round), "round_min", "round_max")
                || !eligible(enemy_count, "monsters_min", "monsters_max")
                || !eligible(hero_count, "heroes_min", "heroes_max")
                || enemy_size > data["monsters_size_limit"].as_u64().unwrap_or(u64::MAX)
                || data["is_valid_if_stunned"] == false
                    && state.properties.float(&actor.document, &format!("{}/stunned", actor.actor_path))? > 0.0
            {
                continue;
            }
            if data.get("performer_health_ratio_min").is_some() || data.get("performer_health_ratio_max").is_some() {
                let max_hp = Resolver::new(game)?.hp_reaction_maximum(state, actor)?;
                let min = data["performer_health_ratio_min"].as_f64().unwrap_or(0.0) as f32;
                let max = data["performer_health_ratio_max"].as_f64().unwrap_or(1.0) as f32;
                if !(min..=max).contains(&(hp / max_hp)) {
                    continue;
                }
            }
            let qualifies = match desire["type"].as_str() {
                Some("death") => hp <= 0.0 && crate::monster_life::awaits_death_skill(state, actor),
                Some("guaranteed") => true,
                Some("last_skill") => last_skill.as_deref() == data["last_combat_skill_id"].as_str() && last_skill.is_some(),
                Some("ally_last_damaged") => {
                    // Native a071d7..a07221 uses the last action's cached
                    // TargetData damage, even if that target has died and
                    // left the roster. Its stun filter reads the stance-reset
                    // delta captured before the attack's queued status effects.
                    let family = data["ally_base_class_id"].as_str().ok_or("bonus damaged ally class absent")?;
                    if data.get("ignore_if_stun").is_some_and(|flag| !flag.is_boolean()) {
                        return Err("invalid bonus damaged-ally stun flag".into());
                    }
                    attack_damage_families.iter().any(|class| class == family)
                }
                Some("ally_actor_class_count") => {
                    let class = data["ally_base_class_id"].as_str().ok_or("bonus ally class absent")?;
                    let min = data["ally_count_min"].as_u64().ok_or("bonus minimum ally count absent")?;
                    let max = data["ally_count_max"].as_u64().ok_or("bonus maximum ally count absent")?;
                    // 49fe31 counts the physical actor list, excluding self.
                    let count = actors.iter().filter(|ally| ally.key != actor.key
                        && ally.key.side == Side::Monsters && ally.hero.is_none()
                        && crate::monster_ai::matches_base_class(state, ally, class)).count() as u64;
                    (min..=max).contains(&count)
                }
                Some("hp_ratio_threshold") => bonus_hp_ratio_threshold(state, game, actor, hp, data)?,
                Some("actor_dot_count") => {
                    // 4a0050 counts actors with at least one matching entry.
                    let id = data["actor_dot_entry_id"].as_str().ok_or("bonus ActorDot ID absent")?;
                    let hash = Value::Uint32(dd_data::dson013::hash(id));
                    let mut count = 0;
                    for unit in actors.iter().filter(|unit| {
                        if unit.key.side == Side::Heroes { data["count_heroes"] == true }
                        else { data["count_monsters"] == true }
                    }) {
                        let dots = state.properties.subtree(&unit.document, &format!("{}/actor_dot", unit.actor_path))?;
                        if dots.children()?.iter().any(|row| row.at("entry_id").and_then(Node::value) == Ok(&hash)) {
                            count += 1;
                        }
                    }
                    eligible(count, "actor_dot_count_min", "actor_dot_count_max")
                }
                _ => continue,
            };
            if !qualifies || !death && hp <= 0.0 {
                continue;
            }
            let allowed = ["is_round_start", "is_round_in_progress", "is_round_finish", "is_pre_turn",
                           "is_post_turn", "last_combat_skill_id", "monsters_size_limit", "combat_skill_id_override",
                           "ally_base_class_id", "ally_count_min", "ally_count_max", "ignore_if_stun",
                           "round_min", "round_max", "monsters_min", "monsters_max", "heroes_min", "heroes_max",
                           "is_valid_if_stunned", "is_cooldown_enabled", "decrement_combat_skill_id_override_cooldown",
                           "health_ratio_threshold", "is_under_threshold", "performer_health_ratio_min", "performer_health_ratio_max",
                           "actor_dot_entry_id", "actor_dot_count_min", "actor_dot_count_max", "count_heroes", "count_monsters",
                           // These keys appear in this callback's authored JSON but its native reader never reads them.
                           "performing_turn_min", "performing_turn_max", "ally_actor_class_count"];
            if data.as_object().is_none_or(|row| row.keys().any(|name| !allowed.contains(&name.as_str()))) {
                return Err("无法预测: additional post-turn bonus conditions".into());
            }
            let override_id = data["combat_skill_id_override"].as_str().filter(|id| !id.is_empty());
            let skill = override_id.map_or(0, dd_data::dson013::hash);
            if !accept_override(state, game, actor, data, override_id)? {
                continue;
            }
            grants.push((actor.key, skill));
            break;
        }
    }
    if grants.is_empty() { return Ok(()); }
    // AddMonsterBonusInitiatives inserts after the physical current slot.
    // It uses the second following slot for its midpoint, or the tail - 1.
    for (base, (actor, skill_override)) in (cursor..).zip(grants) {
        let at = base + 1;
        let current = f32::from_bits(state.queue[base].priority_bits);
        let priority = if let Some(after) = state.queue.get(at + 1) {
            current + (current - f32::from_bits(after.priority_bits)) * -0.5
        } else {
            f32::from_bits(state.queue.last().ok_or("missing initiative tail")?.priority_bits) - 1.0
        };
        state.queue.insert(at, bonus_slot(actor, priority, skill_override));
    }
    save_queue_side(state, Side::Monsters)
}
