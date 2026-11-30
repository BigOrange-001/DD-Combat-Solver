//! Original596010 single-player usage gates. Complete native history/map
//! inputs are distinct from missing inputs. No RNG, I/O or DSON operations.
use crate::legal_actions::Verdict;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Limit {
    pub available: Verdict,
    /// Original initializes the remaining count to0 even for unlimited use.
    pub remaining: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Limits {
    pub turn: Limit,
    pub battle: Limit,
}
pub(crate) fn result(limit: Option<u32>, used: Option<u32>) -> Limit {
    match (limit, used) {
        (Some(0), _) => Limit {
            available: Verdict::Allowed,
            remaining: Some(0),
        },
        (Some(limit), Some(used)) => {
            // Native SUB wraps in32 bits, then CMOVG clamps a signed result.
            let remaining = (limit.wrapping_sub(used) as i32).max(0) as u32;
            Limit {
                available: Verdict::observed(remaining > 0),
                remaining: Some(remaining),
            }
        }
        _ => Limit {
            available: Verdict::unknown("complete native use-limit inputs absent"),
            remaining: None,
        },
    }
}
fn word(raw: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(raw[at..at + 4].try_into().unwrap())
}

/// In SP, the native per-turn scan filters only round, current Battle turn
/// index and native Skill+4c hash. GUID, side and invalidating88 do not filter
/// it. This deliberately implements no arena behavior; callers must refuse it.
pub fn single_player(
    turn_limit: Option<u32>,
    battle_limit: Option<u32>,
    skill_hash: Option<u32>,
    round: Option<u32>,
    turn: Option<u32>,
    complete_history: Option<&[u8]>,
    complete_battle_uses: Option<&BTreeMap<u32, u32>>,
) -> Result<Limits, String> {
    if complete_history.is_some_and(|raw| raw.len() % 0x90 != 0 || raw.len() / 0x90 > 1024) {
        return Err("无法预测: native use history length/capacity invalid".into());
    }
    let turn_used = match (skill_hash, round, turn, complete_history) {
        (Some(hash), Some(round), Some(turn), Some(raw)) => Some(
            raw.chunks_exact(0x90)
                .filter(|row| {
                    word(row, 0x80) == round && word(row, 0x84) == turn && word(row, 0x28) == hash
                })
                .count() as u32,
        ),
        _ => None,
    };
    let battle_used = match (skill_hash, complete_battle_uses) {
        (Some(hash), Some(uses)) => Some(uses.get(&hash).copied().unwrap_or(0)),
        _ => None,
    };
    Ok(Limits {
        turn: result(turn_limit, turn_used),
        battle: result(battle_limit, battle_used),
    })
}
