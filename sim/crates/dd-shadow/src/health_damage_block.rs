//! Steam 28385's charge-based HP damage shield.
use crate::{battle_state::{Actor, BattleState}, native_schema::Value};

pub(crate) fn count(state: &BattleState, target: &Actor) -> Result<u32, String> {
    match state.properties.value(&target.document, &format!("{}/health_damage_blocks", target.actor_path))? {
        Value::Uint32(count) => Ok(*count),
        _ => Err("无法预测: health damage block count has unexpected type".into()),
    }
}

fn set_count(state: &mut BattleState, target: &Actor, count: u32) -> Result<(), String> {
    state.properties.set(&target.document, &format!("{}/health_damage_blocks", target.actor_path),
        Value::Uint32(count))
}

pub(crate) fn clear_at_battle_end(state: &mut BattleState, target: &Actor) -> Result<(), String> {
    // The Steam battle cleanup iterates the Heroes at 5a57e3 and resets
    // the block count and clock in Hero's cleanup callback (5cd2ed).
    if count(state, target)? != 0 {
        set_count(state, target, 0)?;
    }
    Ok(())
}

pub(crate) fn grant(state: &mut BattleState, target: &Actor, charges: u32, maximum: u32) -> Result<(), String> {
    // Steam 4c8ed4 adds the grant, then applies the raid rules cap.
    let charges = count(state, target)?.checked_add(charges)
        .ok_or("无法预测: health damage block count overflow")?;
    set_count(state, target, charges.min(maximum))
}

pub(crate) fn consume(
    state: &mut BattleState, target: &Actor, rounded_damage: f32, damage_kind: u32,
) -> Result<bool, String> {
    let charges = count(state, target)?;
    if charges == 0 {
        return Ok(false);
    }
    if state.steam_qualification.is_none() {
        return Err("无法预测: health damage block outside Steam state".into());
    }
    // Both native damage callbacks round after applying the recipient factor.
    // 480400 passes through damage kinds 5/7 (HP DOT), 8 and 19 (burn).
    if rounded_damage <= 0.0 || matches!(damage_kind, 5 | 7 | 8 | 19) {
        return Ok(false);
    }
    let dead = if target.hero.is_some() {
        crate::lifecycle::hero_is_dead(state, target)?
    } else {
        crate::monster_life::guard_is_dead(state, target)?
    };
    if dead {
        return Ok(false);
    }
    // The authored single-player grants use clock 7, with no countdown.
    // A consumed charge leaves HP and the recorded damage source untouched.
    set_count(state, target, charges - 1)?;
    Ok(true)
}
