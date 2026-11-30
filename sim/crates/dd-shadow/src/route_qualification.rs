//! Qualification for synthetic successors. Only immutable compiled data is
//! inherited from the capture. All positions, limits and status checks here
//! are computed against the current shadow state.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    legal_actions::{self, ActorFacts, Gates, QualificationMatrix, Rule, Verdict},
    native_schema::Value,
    pass_dispatch::Qualification,
};
use dd_data::combat::GameData;
use std::collections::BTreeSet;

pub(crate) fn for_route_state(
    state: &BattleState,
    game: &GameData,
) -> Result<QualificationMatrix, String> {
    if let Some(steam) = state.steam_qualification.as_ref() {
        return steam.matrix(state, game);
    }
    let bound = state.qualification.as_ref().ok_or("缺少实机操作资格输入")?;
    if bound.at_state(state).is_ok() {
        return legal_actions::for_state(state, game);
    }
    let _execution = dd_data::execution004::enter();
    let current = state.current_actor()?;
    if state.context.phase != 29
        || current.key.side != Side::Heroes
        || state.context.game_mode.eq_ignore_ascii_case("arena_mp")
    {
        return Err("预测后态不是单机英雄决策点".into());
    }
    let native = bound.route_definitions(state)?;
    let generation = state.game_sources.as_ref().ok_or("缺少原版数据标识")?;
    let hero = current.hero.as_ref().ok_or("缺少英雄技能配置")?;
    let compiled = native
        .heroes
        .get(&current.key)
        .ok_or("缺少英雄的原版技能定义")?;
    let resolver = Resolver::new(game)?;
    let current_mode = mode(state, current)?;
    let mut facts = Vec::new();
    for actor in state.actors.iter() {
        let actor_mode = mode(state, actor)?;
        let class = bound.route_class(actor);
        let corpse = actor.class.starts_with("corpse_");
        let controlling = uint(state, actor, "controlling_actor_guid")? != 0
            && uint(state, actor, "controlling_duration")? > 0;
        facts.push(ActorFacts {
            key: actor.key,
            formation_mask: actor.formation_mask,
            controlled: Verdict::observed(controlling),
            immobilized: if actor.key.side == Side::Heroes {
                match resolver.has_buff_stat(state, actor, "immobilize") {
                    Ok(false)
                        if native
                            .heroes
                            .get(&actor.key)
                            .is_some_and(|h| !h.immobilized) =>
                    {
                        Verdict::Denied
                    }
                    _ => Verdict::unknown("预测后态的不可移动状态尚未确认"),
                }
            } else {
                Verdict::unknown("怪物移动资格不在英雄移动范围内")
            },
            stealthed: Verdict::observed(resolver.status(state, actor, "stealthed")?),
            ignores_stealth: Verdict::observed(resolver.has_ignore_stealth_buff(state, actor)?),
            attacks_any_launch_rank: Verdict::unknown("预测后态的无视出招站位未确认"),
            attacks_any_target_rank: Verdict::unknown("预测后态的无视目标站位未确认"),
            valid_friendly_target: if actor.key.side == Side::Heroes {
                Verdict::Allowed
            } else {
                class.map_or_else(
                    || Verdict::unknown("缺少怪物友方目标定义"),
                    |c| c.friendly(),
                )
            },
            target_mode_allowed: class.map_or_else(
                || {
                    if corpse && actor_mode == 0 {
                        Verdict::Allowed
                    } else {
                        Verdict::unknown("缺少预测目标的原版模式定义")
                    }
                },
                |c| c.mode(actor_mode),
            ),
            is_corpse: corpse,
        });
    }
    let performer = facts
        .iter()
        .find(|a| a.key == current.key)
        .ok_or("缺少预测行动者")?;
    let mut matrix = legal_actions::matrix(performer, &facts, &[]);
    let mut rules = Vec::new();
    for slot in &hero.skills {
        let Some(skill) = current.definition.skills.iter().find(|s| s.id == slot.id) else {
            continue;
        };
        let rule = Rule::hero_skill(skill, &generation.sha256)?;
        if !rule.valid_modes.is_empty()
            && !rule
                .valid_modes
                .iter()
                .any(|m| dd_data::dson013::hash(m) == current_mode)
        {
            continue;
        }
        rules.push(rule);
    }
    rules.push(Rule::hero_movement(
        current.definition.move_back as u32,
        current.definition.move_forward as u32,
        &generation.sha256,
    )?);
    // Native UpdateBattleState phase 17 empties each Actor+1040 tree.
    // A same-cursor action can retain prior keys and needs fresh evidence.
    let source = &state.source_runtime;
    let new_turn = (state.context.round, state.context.cursor) > (source.round, source.cursor);
    let known_empty_keys = BTreeSet::new();
    let block_free_heroes = if new_turn {
        state
            .actors
            .iter()
            .filter(|target| {
                target.key.side == Side::Heroes
                    && crate::trait_turns::require_no_block_reactions(
                        state,
                        game,
                        target,
                        &[1, 2, 3],
                    )
                    .is_ok()
            })
            .map(|target| target.key)
            .collect::<BTreeSet<_>>()
    } else {
        BTreeSet::new()
    };
    for mut rule in rules {
        let Some(skill) = compiled.skills.get(&rule.skill) else {
            matrix
                .unavailable
                .push(format!("{}：缺少当前模式的原版技能定义", rule.skill));
            continue;
        };
        skill.check_rule(&rule)?;
        if rule.launch_mask.is_none() {
            rule.launch_mask = Some(u32::from_le_bytes(
                skill.raw[0x3a4..0x3a8].try_into().unwrap(),
            ));
        }
        let mut gates = Gates::source_limits(&rule);
        gates.blocked =
            legal_actions::skill_blocking(Some(current_mode), Some(&skill.blocking_masks), None)
                .blocked;
        if gates.blocked.known().is_none() && resolver.live_self_skill_unblocked(state, current)? {
            gates.blocked = Verdict::Denied;
        }
        if let Some(limit) = rule.per_battle_limit {
            let group = "battle_limited_combat_skill_uses";
            let id = crate::action_context::limited_use_key(&rule.skill);
            let count = if state
                .properties
                .children(&current.document, &current.actor_path)?
                .iter()
                .any(|n| n == group)
                && state
                    .properties
                    .children(
                        &current.document,
                        &format!("{}/{group}", current.actor_path),
                    )?
                    .contains(&id)
            {
                uint(state, current, &format!("{group}/{id}"))?
            } else {
                0
            };
            gates.battle_uses_available = Verdict::observed(count < limit);
        }
        if let Some(limit) = rule.per_turn_limit {
            let hash = dd_data::dson013::hash(&rule.skill);
            if let Some(rows) = &state.input_context.hero_skill_uses {
                let count = rows
                    .iter()
                    .filter(|r| {
                        r.round == state.context.round
                            && r.cursor == Some(state.context.cursor)
                            && r.actor == Some(current.key)
                            && r.skill_hash == Some(hash)
                    })
                    .count();
                gates.turn_uses_available = Verdict::observed(count < limit as usize);
            }
        }
        // The compiled HP predicate depends on a live stat cache. A conditional
        // maximum HP remains unavailable instead of inheriting the old cache.
        if let Some(range) = rule.required_hp_range_bits
            && let Ok(max) = resolver.hp_reaction_maximum(state, current)
        {
            let fraction = state.hp(current.key)? / max;
            gates.hp_requirement_met = Verdict::observed(
                fraction >= f32::from_bits(range[0]) && fraction <= f32::from_bits(range[1]),
            );
        }
        for actor in &facts {
            gates.friendly_status_requirements.insert(
                actor.key,
                legal_actions::target_status_requirement(
                    Some(current_mode),
                    Some(&skill.target_requirements),
                    (block_free_heroes.contains(&actor.key)
                        && skill
                            .target_requirements
                            .get(&current_mode)
                            .is_some_and(|keys| keys.iter().all(|key| (1..=3).contains(key))))
                    .then_some(&known_empty_keys),
                ),
            );
            gates.has_any_extra_gate.insert(
                actor.key,
                legal_actions::has_any_extra_requirement(
                    current.hero_skill_rank_override.map(|v| v != 0),
                    None,
                    skill.base_effects_158.as_deref(),
                ),
            );
        }
        matrix
            .skills
            .push(legal_actions::qualify(&rule, performer, &facts, &gates));
    }
    if performer.controlled.known() == Some(false)
        && matches!(current.formation_mask, 1 | 2 | 4 | 8)
        && let (Some(ui), Some(_)) = (&native.ui, &native.pass_dispatch)
        && ui.evaluate()?.pass_button_gate
        && ui
            .actors()
            .any(|a| a.key() == current.key && a.ordinary_pass_actor())
    {
        // A simulated phase 29 is a decision opportunity. The actual
        // presentation still has to settle with the actor selected and the
        // skill selection cleared, so this never certifies current dispatch.
        matrix.pass_qualification = Some(Qualification {
            allowed: true,
            performer: current.key,
            destination: Some(current.formation_mask.trailing_zeros() as i32),
            selection_after: u32::MAX,
            dispatch_certified: false,
            execution_certified: false,
        });
    }
    Ok(matrix)
}

fn uint(state: &BattleState, actor: &Actor, field: &str) -> Result<u32, String> {
    match state
        .properties
        .value(&actor.document, &format!("{}/{field}", actor.actor_path))?
    {
        Value::Uint32(v) => Ok(*v),
        _ => Err(format!("原版字段类型无法确认：{field}")),
    }
}

fn mode(state: &BattleState, actor: &Actor) -> Result<u32, String> {
    uint(state, actor, "current_mode_id")
}
