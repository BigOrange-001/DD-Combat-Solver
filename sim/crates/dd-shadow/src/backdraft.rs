//! Native Burn transfer and consumption while building the hostile action.
use crate::{
    action::TargetResult,
    battle_state::{Actor, ActorKey, BattleState},
    buffs,
    combat_stats::Resolver,
};
use dd_data::combat::{GameData, Skill};

pub(crate) struct Backdraft<'a> {
    primary: &'a Actor,
    rear: Option<ActorKey>,
    stacks: i32,
}

pub(crate) fn prepare<'a>(
    state: &BattleState,
    primary: &'a Actor,
    targets: &mut Vec<ActorKey>,
) -> Result<Backdraft<'a>, String> {
    if state.steam_qualification.is_none() {
        return Err("无法预测: Burn transfer without Steam skill inputs".into());
    }
    let stacks = buffs::burn_row(state, primary)?.map_or(0, |(_, stacks)| stacks);
    // 5bd729 indexes the Party vector with the primary's first occupied
    // rank + 1, even if an earlier actor occupies more than one rank.
    let index = if primary.formation_mask == 0 {
        0
    } else {
        primary.formation_mask.trailing_zeros() as usize + 1
    };
    let mut rear = None;
    if let Some(actor) = state
        .actors
        .iter()
        .filter(|actor| actor.key.side == primary.key.side)
        .nth(index)
        && actor.key != primary.key
    {
        let dead = if actor.hero.is_some() {
            crate::lifecycle::hero_is_dead(state, actor)?
        } else {
            crate::monster_life::guard_is_dead(state, actor)?
        };
        if !dead
            && !actor
                .definition
                .mechanics
                .enemy_types
                .iter()
                .any(|kind| kind == "corpse")
        {
            rear = Some(actor.key);
            if !targets.contains(&actor.key) {
                targets.push(actor.key);
            }
        }
    }
    Ok(Backdraft {
        primary,
        rear,
        stacks,
    })
}

impl Backdraft<'_> {
    pub(crate) fn apply(
        self,
        state: &mut BattleState,
        game: &GameData,
        resolver: &Resolver<'_>,
        performer: &Actor,
        skill: &Skill,
        results: &[TargetResult],
    ) -> Result<(), String> {
        // 5bd938 tests the rear result independently from the primary hit.
        if self.stacks > 0
            && let Some(result) = results
                .iter()
                .find(|r| Some(r.target) == self.rear && r.result.hit)
        {
            let rear = state
                .actors
                .iter()
                .find(|actor| actor.key == result.target)
                .ok_or("Burn transfer recipient absent")?
                .clone();
            let stacks = self.stacks as f32;
            let base = if result.result.critical {
                (stacks * 1.5).round()
            } else {
                stacks
            };
            // 5b8385 builds the attacker's cache for each target. The
            // rear actor is last, so conditional Burn bonuses use it.
            let modifier = resolver.effect_modifier(
                state,
                performer,
                &rear,
                skill,
                "hp_dot_burn_amount_percent",
                "",
            )?;
            let copied = (modifier * base + base).round();
            if !copied.is_finite() || copied >= i32::MAX as f32 {
                return Err("invalid native Burn transfer amount".into());
            }
            buffs::add_burn(state, &rear, copied as i32, None)?;
        }
        // 5bd9e5 clears the primary's Burn rows even without a rear hit.
        if results
            .iter()
            .any(|r| r.target == self.primary.key && r.result.hit)
        {
            buffs::clear_burn(state, game, self.primary)?;
        }
        Ok(())
    }
}
