//! Unsaved Actor11f0/1200 maps: the constructor/load proves no persisted
//! history, but navigation can still cause overstress before the first skill.
//! Keep a conservative native pre-query RNG-message bound on unknown counts,
//! plus increments proved by earlier compared decisions. Never assume zero.
use crate::{
    action_context::Envelope,
    battle_state::{ActorKey, Side},
    capture004::Capture,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeroHistory {
    pub actor: ActorKey,
    /// Proved counts: direct native values, or compared increments when the
    /// containing State still has a nonzero unobserved-count bound.
    pub afflictions: BTreeMap<String, u32>,
    /// With a nonzero bound, a missing entry does not assert a zero total.
    pub virtues: BTreeMap<String, u32>,
    pub permanent_virtue_buffs: Vec<PermanentBuff>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermanentBuff {
    pub guid: u32,
    pub id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub process_birth: u64,
    pub root: u64,
    pub origin_input_sha256: String,
    pub origin_prepared_utc: String,
    pub completed_decisions: usize,
    pub unobserved_count_upper_bound: u32,
    // The decision counter changes every turn. Only a trait transition or
    // rekey needs a private copy of the per-Hero maps and permanent Buffs.
    pub heroes: std::sync::Arc<[HeroHistory]>,
}
impl State {
    pub(crate) fn heroes_mut(&mut self) -> &mut [HeroHistory] {
        std::sync::Arc::make_mut(&mut self.heroes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_a_virtue_does_not_change_sibling_branches() {
        let original = State {
            process_birth: 1, root: 2,
            origin_input_sha256: String::new(), origin_prepared_utc: String::new(),
            completed_decisions: 0, unobserved_count_upper_bound: 0,
            heroes: vec![HeroHistory {
                actor: ActorKey { side: Side::Heroes, guid: 3 },
                afflictions: BTreeMap::new(), virtues: BTreeMap::new(),
                permanent_virtue_buffs: vec![],
            }].into(),
        };
        let mut child = original.clone();
        child.completed_decisions += 1;
        assert!(std::sync::Arc::ptr_eq(&original.heroes, &child.heroes));
        child.heroes_mut()[0].virtues.insert("stalwart".into(), 1);
        assert!(original.heroes[0].virtues.is_empty());
        let json = serde_json::to_value(&child).unwrap();
        assert_eq!(json["heroes"][0]["virtues"]["stalwart"], 1);
        assert_eq!(serde_json::from_value::<State>(json).unwrap(), child);
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Previous {
    pub report: PathBuf,
    pub report_sha256: String,
    pub comparison: PathBuf,
    pub comparison_sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundProof {
    pub proof_kind: String,
    pub source_sha256: String,
    pub messages_before: u32,
}
fn read(path: &Path, sha: &str) -> Result<Value, String> {
    let raw = fs::read(path).map_err(|e| e.to_string())?;
    if format!("{:x}", Sha256::digest(&raw)) != sha {
        return Err("无法预测: prior trait-history artifact hash differs".into());
    }
    serde_json::from_slice(&raw).map_err(|e| e.to_string())
}
pub(crate) fn import(
    capture: &Capture,
    input: &Envelope,
    native_hash: &str,
) -> Result<Option<State>, String> {
    let heroes = capture
        .state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .map(|a| a.key)
        .collect::<Vec<_>>();
    let bound = if let Some(proof) = &input.trait_history_bound {
        if proof.proof_kind != "native_counter_frozen_before_query_v1"
            || proof.source_sha256.len() != 64
            || !proof.source_sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || proof.messages_before > 1_000_000
        {
            return Err("无法预测: native pre-query trait-history bound proof invalid".into());
        }
        Some(proof.messages_before)
    } else {
        None
    };
    if let Some(previous) = &input.previous_decision {
        let report = read(&previous.report, &previous.report_sha256)?;
        let comparison = read(&previous.comparison, &previous.comparison_sha256)?;
        if report["progress"]["complete_decision"] != true
            || comparison["matched_decision"] != true
            || comparison["rng"]["equal"] != true
            || comparison["state"]["equal"] != true
            || report["provenance"]["parent_pid"] != u64::from(input.parent_pid)
            || report["progress"]["phase_after"] != 29
        {
            return Err(
                "无法预测: preceding trait-history decision is not a matched same-session boundary"
                    .into(),
            );
        }
        let mut state: State =
            serde_json::from_value(report["progress"]["trait_history_after"].clone())
                .map_err(|e| format!("无法预测: prior trait-history state unavailable: {e}"))?;
        let prefix = &report["provenance"]["prior_input_context"];
        let last = input
            .earlier_skills
            .last()
            .ok_or("无法预测: previous decision without earlier skill")?;
        let rng = capture.state.rng.snapshot();
        if state.process_birth != input.process_birth
            || state.root != capture.state.source_runtime.root
            || state.completed_decisions != input.earlier_skills.len()
            || state.heroes.len() != heroes.len()
            || state
                .heroes
                .iter()
                .map(|h| h.actor)
                .collect::<BTreeSet<_>>()
                != heroes.iter().copied().collect::<BTreeSet<_>>()
            || prefix["before_prepared_utc"]
                .as_str()
                .is_none_or(|s| s >= input.before_prepared_utc.as_str())
            || report["progress"]["action"]["performer"]["guid"] != last.hero_guid
            || report["progress"]["action"]["skill"] != last.skill
            || report["progress"]["rules_after"] != rng["Rules"]
            || report["progress"]["battle_after"] != rng["Battle"]
        {
            return Err(
                "无法预测: prior trait-history time, identity, prefix or stream continuity differs"
                    .into(),
            );
        }
        if let Some(bound) = bound {
            state.unobserved_count_upper_bound = state.unobserved_count_upper_bound.max(bound);
        }
        return Ok(Some(state));
    }
    let Some(bound) = bound else {
        return Ok(None);
    };
    //4628ef..46294c constructs empty maps; Load5b5af0 does not import
    // them. In this registered controlled gameplay session every native
    // generated-trait history increment requires a logged selection draw.
    // Counting *all* prior messages is deliberately a loose upper bound;
    // this admits unobserved navigation events without declaring them absent.
    Ok(Some(State {
        process_birth: input.process_birth,
        root: capture.state.source_runtime.root,
        origin_input_sha256: native_hash.into(),
        origin_prepared_utc: input.before_prepared_utc.clone(),
        completed_decisions: 0,
        unobserved_count_upper_bound: bound,
        heroes: heroes
            .into_iter()
            .map(|actor| HeroHistory {
                actor,
                afflictions: BTreeMap::new(),
                virtues: BTreeMap::new(),
                permanent_virtue_buffs: vec![],
            })
            .collect(),
    }))
}
pub(crate) fn describe(state: &Option<State>) -> Value {
    match state {
        Some(s) => {
            json!({"available":true,"kind":if s.unobserved_count_upper_bound==0 {"exact_counts"} else {"bounded_unknown_counts_plus_proved_increments"},"origin_input_sha256":s.origin_input_sha256,"completed_decisions":s.completed_decisions,
        "unobserved_count_upper_bound":s.unobserved_count_upper_bound,
        "scope":if s.unobserved_count_upper_bound==0 {"exact counts proved by native capture or constructor/counter; no missing-field defaults"} else {"pre-query native counter bound; predictions require the same result for every admissible history; earlier compared transitions supply lower bounds only"}})
        }
        None => {
            json!({"available":false,"reason":"no proved constructor-to-decision history chain"})
        }
    }
}
