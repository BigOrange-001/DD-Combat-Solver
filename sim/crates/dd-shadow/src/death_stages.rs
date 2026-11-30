//! Mutable original death-stage guards. Missing native input stays unknown.
//! These guards are not death predicates or callback-completion flags.
use crate::{battle_state::ActorKey, native_lifecycle};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Started {
    pub first: bool,
    pub second: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct State {
    // Serialize as ordered rows: ActorKey cannot be a JSON object key.
    actors: Vec<(ActorKey, Started)>,
}
impl State {
    /// Only the import boundary may initialize these unpersisted guards.
    pub(crate) fn import(input: &native_lifecycle::Input) -> Result<Self, String> {
        let mut seen = BTreeMap::new();
        for actor in &input.actors {
            if seen.insert(actor.key, ()).is_some() {
                return Err("无法预测: duplicate native death-stage actor".into());
            }
        }
        if input.actors.is_empty() {
            return Err("无法预测: native death-stage actors absent".into());
        }
        Ok(Self {
            actors: input
                .actors
                .iter()
                .map(|actor| {
                    (
                        actor.key,
                        Started {
                            first: actor.death_stage1_started,
                            second: actor.death_stage2_started,
                        },
                    )
                })
                .collect(),
        })
    }

    pub fn get(&self, key: ActorKey) -> Result<Started, String> {
        self.actors
            .iter()
            .find(|(actor, _)| *actor == key)
            .map(|(_, flags)| *flags)
            .ok_or_else(|| "无法预测: native death-stage actor not captured".into())
    }

    /// 468296/4682a6: set before the callback. False means the native guard
    /// would return immediately, not that a previous callback completed.
    pub fn begin_first(&mut self, key: ActorKey) -> Result<bool, String> {
        self.begin(key, false)
    }
    /// 46837c/468389: the second guard is independent of the first guard.
    pub fn begin_second(&mut self, key: ActorKey) -> Result<bool, String> {
        self.begin(key, true)
    }
    fn begin(&mut self, key: ActorKey, second: bool) -> Result<bool, String> {
        let flags = &mut self
            .actors
            .iter_mut()
            .find(|(actor, _)| *actor == key)
            .ok_or("无法预测: native death-stage actor not captured")?
            .1;
        let flag = if second {
            &mut flags.second
        } else {
            &mut flags.first
        };
        let entered = !*flag;
        *flag = true;
        Ok(entered)
    }
}
