//! Ordinary status/light effects preserve their cached rolls. The separate
//! lighting-draw crossing event retains its original Rules bark gate.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    effects::{Applied, Pending},
    native_schema::Value,
};
use dd_data::combat::{GameData, Skill};
/// Original lighting presentation76256c/762630/7626fd. Crossing a decreasing
/// 50/25/0 boundary samples Rules even when no bark is emitted. The .25 is
/// the registered build's f32 at eb9edc, not a configurable tactic.
pub(crate) fn torch_draw_crossings(
    state: &mut BattleState,
    before: f32,
    after: f32,
) -> Result<(), String> {
    for (boundary, site) in [(50.0, "76256c"), (25.0, "762630"), (0.0, "7626fd")] {
        if before > boundary && after <= boundary {
            let sample = state
                .rng
                .draw(
                    "Rules",
                    format_args!("torch falls through {boundary}: bark gate ({site})"),
                    dd_rng_exact::trace::Call::Uniform,
                )?
                .parse::<f32>()
                .map_err(|e| e.to_string())?;
            if sample < 0.25 {
                // The ordinary call passes three false filters to GetRandomHero.
                // Its extra Rules draw selects a speaker, without a combat write.
                let count = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes).count();
                if count != 0 {
                    state.rng.draw("Rules", "torch bark speaker (5e7d53)",
                        dd_rng_exact::trace::Call::IntN(count as u32))?;
                }
            }
        }
    }
    Ok(())
}
fn remove(state: &mut BattleState, game: &GameData, target: &Actor, stat: u32) -> Result<bool, String> {
    crate::buffs::remove_status(state, game, target,
        |row| Ok(row.at("stat_type")?.value()? == &Value::Uint32(stat)))
}

pub(crate) fn set_torchlight(state: &mut BattleState, light: f32) -> Result<(), String> {
    state.properties.set("persist.raid.json", "/base_root/torchlight",
        Value::Float32 { bits: light.to_bits(), value: f64::from(light) })?;
    state.context.torch_bits = light.to_bits();
    Ok(())
}

fn apply_torch_delta(state: &mut BattleState, delta: f32, settle_barks: bool) -> Result<(), String> {
    let before = f32::from_bits(state.context.torch_bits);
    if !before.is_finite() || !delta.is_finite() {
        return Err("无法预测: invalid torch state or delta".into());
    }
    // Steam Raid's light delta setter intersects the limits of current enemies.
    let (min, max) = state.actors.iter()
        .filter(|unit| unit.key.side == Side::Monsters)
        .filter_map(|unit| unit.definition.mechanics.boss.torch)
        .fold((0.0f32, 100.0f32), |(min, max), [lo, hi]| {
            (min.max(f32::from(lo)), max.min(f32::from(hi)))
        });
    let after = before + if delta > 0.0 {
        (max - before).min(delta)
    } else {
        (min - before).max(delta)
    };
    set_torchlight(state, after)?;
    if settle_barks {
        torch_draw_crossings(state, before, after)?;
    }
    Ok(())
}
pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    actor: &Actor,
    target: &Actor,
    settle_torch_barks: bool,
) -> Result<Applied, String> {
    apply_record(state, game, skill, p, actor, target, settle_torch_barks, game.effect_source(&p.name)?)
}

pub(crate) fn apply_record(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    actor: &Actor, target: &Actor, settle_torch_barks: bool, raw: &dd_data::darkest::Record,
) -> Result<Applied, String> {
    let allowed = [
        "name",
        "target",
        "chance",
        "curio_result_type",
        "crit_doesnt_apply_to_roll",
        "unstun",
        "untag",
        "torch_increase",
        "torch_decrease",
        "unstealth",
        "on_hit",
        "on_miss",
        "apply_once",
        "queue",
    ];
    let torch = raw.param("torch_increase").is_some() || raw.param("torch_decrease").is_some();
    // Native985970's unstealth branch uses the ordinary cached chance gate
    // and removes stat43 via98d5c0; it does not read critical duration or
    // draw again. Keep other critical clearing operations unavailable.
    let critical_unstealth = raw.param("unstealth").is_some()
        && ["unstun", "untag", "torch_increase", "torch_decrease"]
            .iter()
            .all(|key| raw.param(key).is_none());
    let native_destealth = critical_unstealth && (state.steam_qualification.is_some()
        || state.input_context.stop_at_settlement && actor.key.side == Side::Monsters && target.key == actor.key);
    let native_unstun = state.steam_qualification.is_some() && raw.param("unstun").is_some()
        && !torch && raw.param("unstealth").is_none();
    if ((!torch && actor.key.side != Side::Heroes && !native_destealth && !native_unstun)
        || (!torch && p.critical && !critical_unstealth && !native_unstun))
        || raw
            .params
            .iter()
            .any(|p| !allowed.contains(&p.name.as_str()))
    {
        return Err("无法预测: nonordinary clearing/light effect".into());
    }
    let number = |key: &str| crate::native_number::darkest(dd_data::combat::text(raw, key)?);
    let threshold = p.base_chance(raw)?;
    let roll = crate::effects::adjusted_roll(game, raw, p)?;
    // 4c56eb includes equality when removing stun. Removing a mark is a
    // separate strict gate at 4c7450, even when one effect requests both.
    let mut accepted = if native_unstun { threshold >= roll } else { threshold > roll };
    if accepted {
        if raw.param("unstealth").is_some() {
            if (!native_destealth && target.key.side != Side::Monsters)
                || number("unstealth")? != 1.0
                || raw.param("unstun").is_some()
                || raw.param("torch_increase").is_some()
                || raw.param("torch_decrease").is_some()
            {
                return Err("无法预测: nonordinary destealth operation".into());
            }
            let removed = remove(state, game, target, 43)?;
            if state.steam_qualification.is_some() {
                accepted = removed;
            }
        } else if raw.param("unstun").is_some() {
            let untag = raw.param("untag").is_some() && number("untag")? == 1.0;
            if number("unstun")? != 1.0
                || !native_unstun && (target.key.side != Side::Heroes || target.key == actor.key || !untag)
            {
                return Err("无法预测: nonordinary party status clear".into());
            }
            let stunned = format!("{}/stunned", target.actor_path);
            let before = state.properties.float(&target.document, &stunned)?;
            if before != 0.0 {
                if !before.is_finite() || !native_unstun && (before != 1.0 || !state.input_context.stop_at_settlement) {
                    return Err("无法预测: actual unstun recovery not aligned".into());
                }
                state.properties.set(&target.document, &stunned,
                    crate::native_schema::Value::Float32 { bits: 0, value: 0.0 })?;
            }
            if untag && threshold > roll {
                remove(state, game, target, 1)?;
            }
        } else if state.input_context.torch_burn_down_enabled != Some(false) {
            let target_scope = dd_data::combat::text(raw, "target")?;
            if target.key != actor.key
                || !(target_scope == "global"
                    || state.steam_qualification.is_some() && target_scope == "performer")
                || (state.context.dungeon == "farmstead" && state.input_context.torch_burn_down_enabled.is_none())
                || raw.param("torch_increase").is_some() == raw.param("torch_decrease").is_some()
            {
                return Err("无法预测: special torch effect context".into());
            }
            let decrease = raw.param("torch_decrease").is_some();
            let resolver = crate::combat_stats::Resolver::new(game)?;
            let modifier = if decrease {
                resolver.torch_decrease_modifier(state, actor, skill)?
            } else {
                resolver.torch_increase_modifier(state, actor, skill)?
            };
            let amount = ((modifier + 1.0)
                * number(if decrease {
                    "torch_decrease"
                } else {
                    "torch_increase"
                })?)
            .round();
            apply_torch_delta(state, if decrease { -amount } else { amount }, settle_torch_barks)?;
        }
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted,
        stress_before: None,
        stress_after: None,
        buff: None,
    })
}

/// Native d87b92 uses the cached chance and removes every stat1 row.
/// Hero eed130 refreshes only after an actual removal; target1 expands
/// refresh to the Raid. That broader lifecycle remains unqualified here.
pub(crate) fn clear_mark_target(
    state:&mut BattleState,game:&GameData,p:&Pending,performer:&Actor,target:&Actor,raw:&dd_data::darkest::Record,
) -> Result<Applied,String> {
    let allowed=["name","target","chance","curio_result_type","untag","on_hit","on_miss","apply_once","queue",
        "duration","buff_duration_type","crit_doesnt_apply_to_roll","can_apply_on_death"];
    let number=|key:&str|crate::native_number::darkest(dd_data::combat::text(raw,key)?);
    if state.steam_qualification.is_some() {
        if raw.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
            || number("untag")? != 1.0
        {
            return Err("无法预测: unaligned mark-removal effect".into());
        }
        let threshold = p.base_chance(raw)?;
        let roll = crate::effects::adjusted_roll(game, raw, p)?;
        let accepted = threshold > roll && remove(state, game, target, 1)?;
        return Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: roll, threshold,
            accepted, stress_before: None, stress_after: None, buff: None });
    }
    if p.name!="Clear Marked Target" || target.key.side!=Side::Heroes
        || (performer.key.side!=Side::Heroes && !state.input_context.stop_at_settlement)
        || (p.critical && performer.key.side == Side::Heroes)
        || raw.params.iter().any(|p|!allowed.contains(&p.name.as_str()))
        || dd_data::combat::text(raw,"target")?!="target" || crate::effects::flag(raw,"queue")? || number("untag")?!=1.0 {
        return Err("无法预测: Clear Marked Target outside bounded Hero operation".into())
    }
    let threshold=number("chance")?;let accepted=threshold>p.roll;
    if accepted {
        let path=format!("{}/buff_group",target.actor_path);
        let group=state.properties.subtree(&target.document,&path)?;
        let mut removed=0usize;
        for row in group.children()? {
            let stat=match row.at("stat_type")?.value()? {
                Value::Uint32(n)=>*n,_=>return Err("无法预测: clear-mark native stat type".into()),
            };
            if stat==1 {
                removed+=1;
                if row.at("target")?.value()?!=&Value::Uint32(0) {
                    return Err("无法预测: clear-mark removed Buff requires broader Raid refresh".into())
                }
            }
        }
        if removed>0 {
            // UpdateBuffsInternal can erase inactive rows. Only an entirely
            // unconditional, non-removing remainder qualifies for this first
            // implementation. No source2 regeneration or GUID advance occurs.
            for row in group.children()? {
                if row.at("stat_type")?.value()?==&Value::Uint32(1){continue}
                if row.at("rule")?.value()?!=&Value::Uint32(0)
                    || row.at("is_false_rule")?.value()?!=&Value::Bool(false)
                    || row.at("remove_if_not_active")?.value()?!=&Value::Bool(false) {
                    return Err("无法预测: clear-mark conditional Buff refresh not aligned".into())
                }
            }
            remove(state,game,target,1)?;
        }
    }
    Ok(Applied{name:p.name.clone(),target:target.key,cached_roll:p.roll,threshold,accepted,
        stress_before:None,stress_after:None,buff:None})
}

/// Rank marks belong to the performer and survive the marked actor moving.
pub(crate) fn rank_target(
    state: &mut BattleState, game: &GameData, pending: &Pending, performer: &Actor, target: &Actor,
) -> Result<Applied, String> {
    use dd_data::combat::text;
    let raw = game.effect_source(&pending.name)?;
    let allowed = ["name", "target", "chance", "performer_rank_target", "clear_rank_target",
                   "on_hit", "on_miss", "apply_with_result", "queue"];
    let hero_clear_result = state.steam_qualification.is_some() && performer.hero.is_some()
        && performer.key == target.key && raw.param("clear_rank_target").is_some()
        && raw.param("apply_with_result").is_some() && crate::effects::flag(raw, "apply_with_result")?
        && !crate::effects::flag(raw, "queue")?;
    if (performer.key.side != Side::Monsters && !hero_clear_result)
        || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str())
            || (!hero_clear_result && param.name == "queue"))
    {
        return Err("无法预测: alternate rank target effect".into());
    }
    let threshold = crate::native_number::darkest(text(raw, "chance")?)?;
    let accepted = threshold > pending.roll;
    if raw.param("performer_rank_target").is_none() && raw.param("clear_rank_target").is_some()
        && (text(raw, "target")? == "target" || performer.key == target.key)
    {
        if accepted {
            clear_rank_targets(state, target.key, text(raw, "clear_rank_target")?)?;
        }
    } else if text(raw, "target")? == "target" && raw.param("clear_rank_target").is_none()
        && text(raw, "performer_rank_target")? == "1" && target.key.side == Side::Heroes
    {
        if accepted {
            write_enemy_rank_targets(state, performer.key, u32::from(target.formation_mask), true)?;
        }
    } else {
        return Err("无法预测: alternate rank target side or operation".into());
    }
    Ok(Applied {
        name: pending.name.clone(), target: target.key, cached_roll: pending.roll, threshold,
        accepted, stress_before: None, stress_after: None, buff: None,
    })
}

pub(crate) fn clear_rank_targets(
    state: &mut BattleState, target: ActorKey, ranks: &str,
) -> Result<(), String> {
    let target_ranks = dd_data::combat::Target::parse(ranks)?;
    let field = if target_ranks.friendly { "friendly_rank_targets" } else { "enemy_rank_targets" };
    let mask = target_ranks.ranks.into_iter().fold(0, |mask, rank| mask | (1 << (rank - 1)));
    if mask != 0 {
        write_rank_targets(state, target, field, mask, false)?;
    }
    Ok(())
}

pub(crate) fn write_enemy_rank_targets(
    state: &mut BattleState, target: ActorKey, mask: u32, set: bool,
) -> Result<(), String> {
    write_rank_targets(state, target, "enemy_rank_targets", mask, set)
}

fn write_rank_targets(
    state: &mut BattleState, target: ActorKey, field: &str, mask: u32, set: bool,
) -> Result<(), String> {
    let actor = state.actors.iter().find(|actor| actor.key == target)
        .ok_or("native rank-target owner absent")?;
    let path = format!("{}/{field}", actor.actor_path);
    let Value::Uint32(before) = state.properties.value(&actor.document, &path)? else {
        return Err("native enemy rank targets type".into());
    };
    let after = if set { *before | mask } else { *before & !mask };
    state.properties.set(&actor.document, &path, Value::Uint32(after))
}

/// Exact original Mark Self. The tag and empty inline-stat-list operations
/// share the cached roll. The caller already applied the common trait gate;
/// unlike the act-out callback, this path keeps its real incoming Skill.
pub(crate) fn skill_mark_self(
    state:&mut BattleState,game:&GameData,skill:&Skill,p:&Pending,performer:&Actor,target:&Actor,
) -> Result<Applied,String> {
    let raw=game.effect_source(&p.name)?;
    let allowed=["name","target","curio_result_type","chance","tag","combat_stat_buff",
        "duration","on_hit","on_miss","queue"];
    let text=|key:&str|dd_data::combat::text(raw,key);
    let number=|key:&str|crate::native_number::darkest(text(key)?);
    if performer.key!=target.key || target.key.side!=Side::Heroes
        || raw.params.iter().any(|v|!allowed.contains(&v.name.as_str()))
        || text("target")?!="performer" || text("curio_result_type")?!="positive"
        || number("tag")?!=1.0 || number("combat_stat_buff")?!=1.0
        || !["queue","on_hit","on_miss"].iter().map(|k|crate::effects::flag(raw,k)).collect::<Result<Vec<_>,_>>()?.iter().all(|v|*v) {
        return Err("无法预测: skill Mark Self outside exact ordinary Hero operation".into())
    }
    let duration=number("duration")?;
    if duration.fract()!=0.0 || duration<1.0 || duration>=i32::MAX as f32 {
        return Err("无法预测: invalid self mark duration".into())
    }
    let threshold=number("chance")?;
    let resolver=crate::combat_stats::Resolver::new(game)?;
    let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let accepted=threshold>roll && resolver.effect_modifier(state,target,performer,skill,"tag_blocked","")?<=0.0;
    let buff=if accepted {
        resolver.require_unmodified_buff_duration(state,target)?;
        crate::buffs::append_rows(state,target,vec![crate::skill_buffs::stat_buff_node(1,"",1.0,duration as i32,1,0,"")])?.into_iter().next()
    }else{None};
    Ok(Applied{name:p.name.clone(),target:target.key,cached_roll:p.roll,threshold,accepted,
        stress_before:None,stress_after:None,buff})
}
