//! Native 28385 rank-bound burn zones and their attachment callbacks.
use crate::{
    battle_state::{Actor, BattleState, Side},
    native_schema::Value,
    native_tree::Node,
};
use serde::Serialize;
use serde_json::Value as Json;

const COLLECTION: &str = "controlled_burn_entries";
const PATH: &str = "/base_root/battle/controlled_burn_entries";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Entry {
    rank_bitmask: u32,
    burn_stacks: i32,
    rounds_remaining: i32,
    source_actor_guid: u32,
    source_class_id: u32,
    targets_heroes: bool,
}

pub(crate) fn read_live(battle: &Json) -> Result<Vec<Entry>, String> {
    let count = battle["controlled_burn_count"]
        .as_u64()
        .filter(|count| *count <= 256)
        .ok_or("invalid live Controlled Burn count")? as usize;
    let hex = battle["controlled_burn_storage_hex"]
        .as_str()
        .ok_or("missing live Controlled Burn vector")?;
    if hex.len() != count * 48 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid live Controlled Burn vector length or encoding".into());
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&hex[offset..offset + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    bytes
        .chunks_exact(24)
        .map(|row| {
            let word = |offset| u32::from_le_bytes(row[offset..offset + 4].try_into().unwrap());
            let entry = Entry {
                rank_bitmask: word(0),
                burn_stacks: word(4) as i32,
                rounds_remaining: word(8) as i32,
                source_actor_guid: word(12),
                source_class_id: word(16),
                targets_heroes: row[20] == 1,
            };
            if row[20] > 1 || entry.rank_bitmask & !15 != 0 || entry.rounds_remaining == i32::MIN {
                return Err("invalid live Controlled Burn rank, clock or party".into());
            }
            Ok(entry)
        })
        .collect()
}

pub(crate) fn saved_rows(entries: &[Entry]) -> Node {
    Node::object(
        COLLECTION,
        entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                Node::object(
                    &index.to_string(),
                    vec![
                        Node::primitive("rank_bitmask", Value::Uint32(entry.rank_bitmask)),
                        Node::primitive("burn_stacks", Value::Int32(entry.burn_stacks)),
                        Node::primitive("rounds_remaining", Value::Int32(entry.rounds_remaining)),
                        Node::primitive(
                            "source_actor_guid",
                            Value::Uint32(entry.source_actor_guid),
                        ),
                        Node::primitive("source_class_id", Value::Uint32(entry.source_class_id)),
                        Node::primitive("targets_heroes", Value::Bool(entry.targets_heroes)),
                    ],
                )
            })
            .collect(),
    )
}

fn update(state: &mut BattleState) -> Result<(), String> {
    state.properties.replace_subtree(
        "battle-heroes",
        PATH,
        saved_rows(&state.input_context.controlled_burns),
    )
}

pub(crate) fn place(
    state: &mut BattleState,
    source: &Actor,
    target: &Actor,
    stacks: i32,
    rounds: i32,
) -> Result<(), String> {
    // 4c86ef reduces the target's mask to its frontmost occupied rank.
    // Its recipient faction is opposite the performer, including control.
    let mask = target.formation_mask;
    let entry = Entry {
        rank_bitmask: mask & mask.wrapping_neg(),
        burn_stacks: stacks,
        rounds_remaining: if rounds > 0 { rounds } else { 3 },
        source_actor_guid: source.key.guid,
        source_class_id: dd_data::dson013::hash(&source.class),
        targets_heroes: source.key.side == Side::Monsters,
    };
    let entries = &mut state.input_context.controlled_burns;
    // 5a5d10 replaces the first overlapping same-faction entry in place.
    if let Some(row) = entries.iter_mut().find(|row| {
        row.targets_heroes == entry.targets_heroes && row.rank_bitmask & entry.rank_bitmask != 0
    }) {
        *row = entry;
    } else {
        entries.push(entry);
    }
    update(state)
}

pub(crate) fn advance_round(state: &mut BattleState) -> Result<(), String> {
    let entries = &mut state.input_context.controlled_burns;
    if entries.is_empty() {
        return Ok(());
    }
    // 5a6566 decrements immediately on the round change and removes zeroes.
    entries.retain_mut(|entry| {
        entry.rounds_remaining -= 1;
        entry.rounds_remaining > 0
    });
    update(state)
}

pub(crate) fn clear(state: &mut BattleState) -> Result<(), String> {
    if state.input_context.controlled_burns.is_empty() {
        return Ok(());
    }
    state.input_context.controlled_burns.clear();
    update(state)
}

pub(crate) fn before_turn(state: &mut BattleState, actor: &Actor) -> Result<(), String> {
    apply_at_ranks(state, actor, actor.formation_mask, true)
}

pub(crate) fn after_rerank(
    state: &mut BattleState,
    before: &[Actor],
    side: Side,
    requested: &[crate::battle_state::ActorKey],
) -> Result<(), String> {
    if state.input_context.controlled_burns.is_empty() {
        return Ok(());
    }
    for actor in state
        .actors
        .clone()
        .iter()
        .filter(|actor| actor.key.side == side && !requested.contains(&actor.key))
    {
        let old = before
            .iter()
            .find(|old| old.key == actor.key)
            .map_or(0, |old| old.formation_mask);
        cross_ranks(state, actor, old, actor.formation_mask)?;
    }
    Ok(())
}

pub(crate) fn cross_ranks(state: &mut BattleState, actor: &Actor, old: u32, new: u32) -> Result<(), String> {
    if old == new || new == 0 || state.input_context.controlled_burns.is_empty() {
        return Ok(());
    }
    // 5a6396 includes every traversed rank, then excludes the old mask.
    let entered = if old == 0 {
        new
    } else {
        let (start, end) = (old.trailing_zeros(), new.trailing_zeros());
        let first = start.min(end);
        let width = start.max(end) - first + u32::from(actor.definition.size);
        if first + width > 4 || width == 0 {
            return Err("invalid formation sweep for Controlled Burn".into());
        }
        (((1 << width) - 1) << first) & !old
    };
    apply_at_ranks(state, actor, entered, false)
}

fn apply_at_ranks(
    state: &mut BattleState,
    actor: &Actor,
    mask: u32,
    count_overlap: bool,
) -> Result<(), String> {
    if mask == 0 || state.context.phase == 0 || state.input_context.controlled_burns.is_empty() {
        return Ok(());
    }
    let dead = if actor.hero.is_some() {
        crate::lifecycle::hero_is_dead(state, actor)?
    } else {
        state.hp(actor.key)? <= 0.0
    };
    if dead {
        return Ok(());
    }
    let heroes = actor.key.side == Side::Heroes;
    let grants = state
        .input_context
        .controlled_burns
        .iter()
        .filter_map(|entry| {
            let overlap = entry.rank_bitmask & mask;
            if entry.rounds_remaining <= 0 || entry.targets_heroes != heroes || overlap == 0 {
                return None;
            }
            let triggers = if count_overlap {
                overlap.count_ones() as i32
            } else {
                1
            };
            Some(entry.burn_stacks.wrapping_mul(triggers))
        })
        .collect::<Vec<_>>();
    for stacks in grants {
        // Field damage carries no source actor. 47cf00 either adds to the
        // existing burn stack row, or allocates one with no source GUID.
        crate::buffs::add_burn(state, actor, stacks, None)?;
    }
    Ok(())
}
