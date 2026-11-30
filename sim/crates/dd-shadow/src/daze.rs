//! Steam solo Daze clock and initiative deferral.
use crate::{
    battle_state::{Actor, BattleState, Side},
    native_schema::Value,
};

pub(crate) fn timer(state: &BattleState, actor: &Actor) -> Result<f32, String> {
    let value = state
        .properties
        .float(&actor.document, &format!("{}/dazed", actor.actor_path))?;
    if !value.is_finite() || value < 0.0 {
        return Err("无法预测: invalid Steam Daze clock".into());
    }
    Ok(value)
}

pub(crate) fn set(state: &mut BattleState, actor: &Actor, value: f32) -> Result<(), String> {
    state.properties.set(
        &actor.document,
        &format!("{}/dazed", actor.actor_path),
        Value::Float32 {
            bits: value.to_bits(),
            value: f64::from(value),
        },
    )
}

pub(crate) fn clear(state: &mut BattleState, actor: &Actor) -> Result<(), String> {
    if timer(state, actor)? > 0.0 {
        set(state, actor, 0.0)?;
    }
    Ok(())
}

pub(crate) fn prepare_turn(state: &mut BattleState) -> Result<(), String> {
    // Phase 17 calls 5a86d0 before retained skills, DOT and turn clocks.
    // One normal pending slot can be deferred at a time. Repeated calls
    // examine the new current slot at the same physical cursor.
    let cursor = state.context.cursor as usize;
    let count = state.queue.len();
    let mut changed = false;
    for _ in cursor..count {
        let slot = &state.queue[cursor];
        let actor = slot
            .actor
            .map(|key| {
                state
                    .actors
                    .iter()
                    .find(|actor| actor.key == key)
                    .ok_or("missing Daze initiative actor")
            })
            .transpose()?;
        let Some(actor) = actor.filter(|actor| !actor.is_corpse()) else {
            if !changed {
                break;
            }
            // After a deferral the original moves null/corpse slots behind
            // the new current slot without altering those slots' metadata.
            state.queue[cursor..].rotate_left(1);
            continue;
        };
        if slot.is_bonus != 0 || slot.daze_deferred() {
            break;
        }
        let remaining = timer(state, actor)?;
        if remaining == 0.0 {
            break;
        }
        let actor = actor.clone();
        let stunned = state
            .properties
            .float(&actor.document, &format!("{}/stunned", actor.actor_path))?;
        if stunned > 0.0 {
            clear(state, &actor)?;
            break;
        }

        // 5a892c decrements only on deferral. The tail priority is one
        // below the minimum of the complete vector, including empty slots.
        let lowest = state
            .queue
            .iter()
            .map(|row| f32::from_bits(row.priority_bits))
            .try_fold(f32::INFINITY, |minimum, priority| {
                priority.is_finite().then_some(minimum.min(priority))
            })
            .ok_or("non-finite native Daze initiative")?;
        set(state, &actor, (remaining - 1.0).max(0.0))?;
        let slot = &mut state.queue[cursor];
        slot.priority_bits = (lowest - 1.0).to_bits();
        slot.raw[8..12].copy_from_slice(&slot.priority_bits.to_le_bytes());
        slot.raw[20] = 1;
        state.queue[cursor..].rotate_left(1);
        changed = true;
    }
    if changed {
        crate::initiative::save_queue_side(state, Side::Heroes)?;
        crate::initiative::save_queue_side(state, Side::Monsters)?;
        let cursor = crate::turns::saved_cursor(state);
        state.context.original_saved_cursor = cursor;
        state.properties.set(
            "battle-heroes",
            "/base_root/battle/currentturn",
            Value::Uint32(cursor),
        )?;
    }
    Ok(())
}
