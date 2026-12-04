//! Direct transcription of build28063's attack-roll order, not dd-core's
//! probability-equivalent attack routine. Rule/stat resolution and Timeline
//! application are separate: this component alone cannot certify a decision.
use dd_data::combat::Rules;
use dd_rng_exact::trace::{Call, TracedStreams};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct AttackStats {
    pub accuracy: f32,
    pub dodge: f32,
    pub crit: f32,
    pub damage_low: f32,
    pub damage_high: f32,
    #[serde(skip)]
    pub(crate) critical_damage_add: f32,
    #[serde(skip)]
    pub(crate) critical_damage_multiplier: f32,
    pub protection: f32,
    pub protection_ignore: f32,
    pub light_damage_modifier: f32,
    pub miss_streak_accuracy: f32,
    pub monster_dodge_accuracy: f32,
    pub critical_history_modifier: f32,
    pub target_can_be_hit: bool,
    pub can_miss: bool,
    pub can_crit: bool,
    pub ignore_protection: bool,
    pub corpse: bool,
    pub fated: bool,
    #[serde(skip)]
    pub(crate) fated_miss_chance: f32,
}
#[derive(Debug, Clone, Serialize)]
pub struct AttackResult {
    pub hit: bool,
    pub critical: bool,
    /// Native result vector+12: an unconditional extra uniform, including on
    /// misses and corpse attacks. It is not the cached hit roll.
    pub target_roll: f32,
    pub raw_damage: Option<i32>,
    pub critical_multiplier: Option<f32>,
    /// Before the later damage-received/HP/Timeline application stages.
    pub damage: f32,
}
pub struct RollBatch {
    pub hit: f32,
    pub discarded: f32,
}
fn uniform(rng: &mut TracedStreams, label: impl std::fmt::Display) -> Result<f32, String> {
    rng.draw("Battle", label, Call::Uniform)?
        .parse::<f32>()
        .map_err(|e| e.to_string())
}
fn table_roll(
    rng: &mut TracedStreams,
    rules: &Rules,
    label: impl std::fmt::Display,
    hero: bool,
) -> Result<f32, String> {
    let table = if hero {
        &rules.player_crit_multiplier_table
    } else {
        &rules.monster_crit_multiplier_table
    };
    if table.is_empty() {
        return Err("无法预测: empty native critical multiplier table".into());
    }
    let mut sum = 0.0f32;
    for row in table {
        sum += row.chance as f32;
    }
    let sample = uniform(rng, label)? * sum;
    let mut cumulative = 0.0f32;
    for row in table {
        cumulative += row.chance as f32;
        if cumulative > sample {
            return Ok(row.value as f32);
        }
    }
    Ok(table.last().unwrap().value as f32)
}
impl RollBatch {
    /// Native5a0ab9..5a0ae4 caches one roll across the target vector and draws
    /// another even though597c20 then replaces xmm0 with a history statistic.
    pub fn begin(
        rng: &mut TracedStreams,
        semantic: impl std::fmt::Display,
    ) -> Result<Self, String> {
        let hit = uniform(rng, format_args!("{semantic}: cached hit (5a0ac7)"))?;
        let discarded = uniform(
            rng,
            format_args!("{semantic}: overwritten cache roll (5a0adb)"),
        )?;
        Ok(Self { hit, discarded })
    }
    pub fn begin_riposte(
        rng: &mut TracedStreams,
        semantic: impl std::fmt::Display,
    ) -> Result<Self, String> {
        let hit = uniform(rng, format_args!("{semantic}: cached hit (59f085)"))?;
        let discarded = uniform(
            rng,
            format_args!("{semantic}: overwritten cache roll (59f095)"),
        )?;
        Ok(Self { hit, discarded })
    }
    pub fn target(
        &self,
        rng: &mut TracedStreams,
        rules: &Rules,
        stats: &AttackStats,
        hero: bool,
        semantic: impl std::fmt::Display,
    ) -> Result<AttackResult, String> {
        for n in [
            stats.accuracy,
            stats.dodge,
            stats.crit,
            stats.damage_low,
            stats.damage_high,
            stats.critical_damage_add, stats.critical_damage_multiplier,
            stats.protection,
            stats.protection_ignore,
            stats.light_damage_modifier,
            stats.miss_streak_accuracy,
            stats.monster_dodge_accuracy,
            stats.critical_history_modifier,
        ] {
            if !n.is_finite() {
                return Err("无法预测: non-finite resolved attack stat".into());
            }
        }
        // 59be5a happens before checking a corpse or forced-hit flag.
        let target_roll = uniform(rng, format_args!("{semantic}: target result roll (59be5a)"))?;
        let mut threshold = stats.accuracy - stats.dodge;
        threshold += stats.miss_streak_accuracy;
        threshold -= stats.monster_dodge_accuracy;
        let mut hit = if !stats.target_can_be_hit {
            false
        } else if stats.corpse || !stats.can_miss {
            true
        } else if self.hit <= rules.hit_min as f32 {
            false
        } else if self.hit >= rules.hit_max as f32 {
            true
        } else {
            threshold > self.hit
        };
        if !hit && stats.target_can_be_hit && stats.fated {
            hit = stats.fated_miss_chance
                >= uniform(
                    rng,
                    format_args!("{semantic}: fated miss conversion (59c13a)"),
                )?;
        }
        if !hit {
            return Ok(AttackResult {
                hit: false,
                critical: false,
                target_roll,
                raw_damage: None,
                critical_multiplier: None,
                damage: 0.0,
            });
        }
        // Steam uses the rounded-up lower bound when the
        // interval is equal or inverted, then still rolls for a critical hit.
        let low = stats.damage_low.ceil() as i32;
        let high = stats.damage_high.ceil() as i32;
        let raw = if low < high {
            rng.draw(
                "Battle",
                format_args!("{semantic}: damage range (59c1b6)"),
                Call::IntRange(low, high),
            )?
            .parse::<i32>()
            .map_err(|e| e.to_string())?
        } else {
            low
        };
        let crit_roll = uniform(rng, format_args!("{semantic}: critical test (59c1e5)"))?;
        let critical = stats.can_crit && stats.crit + stats.critical_history_modifier > crit_roll;
        let multiplier = if critical {
            Some(table_roll(
                rng,
                rules,
                format_args!("{semantic}: critical multiplier table (59c261)"),
                hero,
            )?)
        } else {
            None
        };
        let mut damage = if let Some(m) = multiplier {
            let high = stats.damage_high + stats.critical_damage_add;
            (high * m * (1.0 + stats.critical_damage_multiplier).max(0.0)).max(0.0)
        } else {
            raw as f32
        };
        if !hero {
            damage *= stats.light_damage_modifier + 1.0;
        }
        let protection = if stats.ignore_protection {
            0.0
        } else {
            (stats.protection - stats.protection_ignore).max(0.0)
        };
        let mut removed = (protection * damage).round();
        if protection != 0.0 {
            removed = removed.max(1.0);
        }
        damage = (damage - removed).max(0.0);
        Ok(AttackResult {
            hit,
            critical,
            target_roll,
            raw_damage: Some(raw),
            critical_multiplier: multiplier,
            damage,
        })
    }
}
