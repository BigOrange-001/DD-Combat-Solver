//! Native46d4c0 health-heal arithmetic/rolls. Later trait/effect/turn work is
//! explicitly separate, including death-door recovery and critical stress.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_config::Config,
    combat_stats::{HealingStats, Resolver},
    native_schema::Value,
};
use dd_data::combat::{GameData, Rules};
use dd_rng_exact::trace::Call;
use serde::Serialize;
#[derive(Debug, Clone, Serialize)]
pub struct HealResult {
    pub target: crate::battle_state::ActorKey,
    pub stats: HealingStats,
    pub scaled_amount: f32,
    pub critical: bool,
    pub multiplier: f32,
    pub hp_before: f32,
    pub hp_after: f32,
    pub recovery_unavailable: bool,
    pub pending_critical_stress: bool,
    pub critical_stress_roll: Option<f32>,
}
pub fn apply(
    state: &mut BattleState,
    rules: &Rules,
    target: &Actor,
    stats: HealingStats,
    raw: i32,
    semantic: impl std::fmt::Display,
) -> Result<HealResult, String> {
    apply_amount(state, rules, target, stats, raw as f32, semantic)
}

pub(crate) fn apply_amount(
    state: &mut BattleState,
    rules: &Rules,
    target: &Actor,
    stats: HealingStats,
    raw: f32,
    semantic: impl std::fmt::Display,
) -> Result<HealResult, String> {
    apply_amount_with_stream(state, rules, target, stats, raw, "Battle", semantic)
}

pub(crate) fn apply_amount_with_stream(
    state: &mut BattleState,
    rules: &Rules,
    target: &Actor,
    stats: HealingStats,
    raw: f32,
    stream: &str,
    semantic: impl std::fmt::Display,
) -> Result<HealResult, String> {
    apply_inner(state, rules, target, stats, raw, stream, semantic, None)
}

pub(crate) fn apply_monster_amount(
    state: &mut BattleState,
    game: &GameData,
    target: &Actor,
    stats: HealingStats,
    raw: f32,
    semantic: &str,
) -> Result<HealResult, String> {
    apply_with_game(state, game, target, stats, raw, "Battle", semantic)
}

pub(crate) fn apply_with_game(
    state: &mut BattleState, game: &GameData, target: &Actor, stats: HealingStats,
    raw: f32, stream: &str, semantic: impl std::fmt::Display,
) -> Result<HealResult, String> {
    let capacity = if state.steam_qualification.is_some() && crate::shared_health::member(target) {
        crate::shared_health::remaining_capacity(state, &Resolver::new(game)?, target)?
    } else {
        None
    };
    apply_inner(state, &game.rules, target, stats, raw, stream, semantic, capacity)
}

fn apply_inner(
    state: &mut BattleState,
    rules: &Rules,
    target: &Actor,
    stats: HealingStats,
    raw: f32,
    stream: &str,
    semantic: impl std::fmt::Display,
    shared_capacity: Option<f32>,
) -> Result<HealResult, String> {
    let percent = stats.percent.clamp(
        rules.heal_buff_percent_min as f32,
        rules.heal_buff_percent_max as f32,
    );
    // The native caller adds the receiving flat bonus only to positive
    // incoming amounts, then adds the performer's flat bonus in either case.
    let flat = (if raw > 0.0 { stats.received_flat } else { 0.0 }) + stats.flat;
    let amount = ((percent * raw) + flat).max(0.0).ceil();
    let mut critical = false;
    let mut multiplier = 1.0;
    if stats.can_crit {
        let tables = Config::registered()?;
        let source = if state.steam_qualification.is_some() { tables.steam_heal(&stats.source)? }
            else { tables.heal(&stats.source)? };
        let roll = state
            .rng
            .draw(
                stream,
                format_args!(
                    "{semantic}: heal critical test ({})",
                    if target.key.side == crate::battle_state::Side::Monsters {
                        "5de7db"
                    } else {
                        "46d595"
                    }
                ),
                Call::Uniform,
            )?
            .parse::<f32>()
            .map_err(|e| e.to_string())?;
        let chance = f32::from_bits(source.critical_chance_bits);
        let chance = if chance > 0.0 {
            ((chance + stats.critical_add) * (1.0 + stats.critical_multiplier)).clamp(0.0, 1.0)
        } else { chance };
        critical = chance > roll && amount > 0.0;
        if critical {
            if source.critical_multiplier_bits.is_empty() {
                return Err("无法预测: critical heal has no original multiplier table".into());
            }
            // Original4a42a0 builds equal weights, including the singleton.
            // Monster::ApplyHealthHealInternal (Linux f294c3) uses the same
            // multiplier selector and stream before applying the HP change.
            let roll = state
                .rng
                .draw(
                    stream,
                    format_args!("{semantic}: heal critical multiplier (4a4397)"),
                    Call::Uniform,
                )?
                .parse::<f32>()
                .map_err(|e| e.to_string())?;
            let sample = roll * source.critical_multiplier_bits.len() as f32;
            let mut selected = source.critical_multiplier_bits.len() - 1;
            let mut cumulative = 0.0f32;
            for i in 0..source.critical_multiplier_bits.len() {
                cumulative += 1.0;
                if cumulative > sample {
                    selected = i;
                    break;
                }
            }
            multiplier = f32::from_bits(source.critical_multiplier_bits[selected]);
        }
    }
    let before = state.hp(target.key)?;
    let legacy_group = target.definition.mechanics.boss.shared_health.as_ref()
        .filter(|_| shared_capacity.is_none())
        .map(|id| {
            state.actors.iter().filter(|actor| actor.key.side == target.key.side
                && actor.definition.mechanics.boss.shared_health.as_ref() == Some(id))
                .cloned().collect::<Vec<_>>()
        });
    if let Some(group) = &legacy_group {
        if !state.input_context.boss_rules() || group.is_empty()
            || target.key.side != Side::Monsters
        {
            return Err("无法预测: shared Monster healing outside live group".into());
        }
        for actor in group {
            if state.hp(actor.key)?.to_bits() != before.to_bits()
                || actor.definition.stats.hp as f32 != stats.maximum_hp
            {
                return Err("无法预测: mismatched shared Monster health".into());
            }
        }
    }
    let divisor = legacy_group.as_ref().map_or(1, Vec::len) as f32;
    let received = (amount * multiplier / divisor).min(shared_capacity.unwrap_or(stats.maximum_hp - before));
    // Effects later in this skill observe the recipient's local HP. The
    // party pass follows the whole batch, including any reflected damage.
    let after = if shared_capacity.is_some() {
        let after = before + received;
        crate::shared_health::write_hp(state, target, after)?;
        after
    } else {
        let after = before + received;
        if !after.is_finite() {
            return Err("无法预测: non-finite resulting native healing HP".into());
        }
        for actor in legacy_group.as_deref().unwrap_or(std::slice::from_ref(target)) {
            state.properties.set(
                &actor.document,
                &format!("{}/current_hp", actor.actor_path),
                Value::Float32 { bits: after.to_bits(), value: f64::from(after) },
            )?;
        }
        after
    };
    let recovery_unavailable = before == 0.0 && after > 0.0;
    let critical_stress_roll = if critical && target.hero.is_some() {
        // Original5eda80 constructs crit_heal_stress_heal using Rules even
        // when the effect's chance is100%. Applying it remains a later stage.
        Some(
            state
                .rng
                .draw(
                    "Rules",
                    format_args!("{semantic}: critical heal stress effect (5edaae)"),
                    Call::Uniform,
                )?
                .parse::<f32>()
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    Ok(HealResult {
        target: target.key,
        stats,
        scaled_amount: amount,
        critical,
        multiplier,
        hp_before: before,
        hp_after: after,
        recovery_unavailable,
        pending_critical_stress: critical_stress_roll.is_some(),
        critical_stress_roll,
    })
}
