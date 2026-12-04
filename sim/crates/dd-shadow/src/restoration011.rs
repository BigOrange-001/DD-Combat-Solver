//! Bounded original stat36 restoration. Attachment uses cached chance and
//! attack duration; ticking has no performer/Skill and heals before damage.
use crate::{battle_state::{Actor,BattleState,Side},combat_stats::Resolver,effects::{Applied,Pending}};
use dd_data::{combat::{GameData,Skill}, darkest::Record};

pub(crate) fn equipment_attachment(raw: &Record) -> Result<bool, String> {
    if raw.param("dotHpHeal").is_none() {
        return Ok(false);
    }
    let fields = ["name", "target", "curio_result_type", "chance", "dotHpHeal",
        "duration", "on_hit", "on_miss", "queue", "apply_once", "can_apply_on_death"];
    let text = |key| dd_data::combat::text(raw, key);
    Ok(text("target")? == "performer_group_other"
        && text("curio_result_type")? == "positive"
        && ["on_hit", "on_miss", "queue", "apply_once"].iter()
            .all(|flag| crate::effects::flag(raw, flag) == Ok(true))
        && raw.params.iter().all(|param| fields.contains(&param.name.as_str())))
}

pub(crate) fn attach(
    state:&mut BattleState,game:&GameData,skill:&Skill,p:&Pending,actor:&Actor,target:&Actor,
)->Result<Applied,String>{
    attach_record(state,game,skill,p,actor,target,game.effect_source(&p.name)?)
}

pub(crate) fn attach_record(
    state:&mut BattleState,game:&GameData,skill:&Skill,p:&Pending,actor:&Actor,target:&Actor,r:&Record,
)->Result<Applied,String>{
    let allowed=["name","target","curio_result_type","chance","dotHpHeal","duration","on_hit","on_miss","queue",
        "crit_doesnt_apply_to_roll","can_apply_on_death","apply_once"];
    let monster = state.input_context.boss_rules()
        && actor.key.side == Side::Monsters && target.key.side == Side::Monsters
        && actor.hero.is_none() && target.hero.is_none();
    let steam = state.steam_qualification.is_some();
    let steam_hero = steam && state.route_loot.is_some() && target.hero.is_some();
    let equipment = steam_hero && equipment_attachment(r)?;
    let dead = if steam_hero { crate::lifecycle::hero_is_dead(state, target)? } else { state.hp(target.key)? <= 0.0 };
    if dead || (!steam && !monster && (actor.key.side!=Side::Heroes || target.key.side!=Side::Heroes))
        || !equipment && (r.params.iter().any(|v|!allowed.contains(&v.name.as_str()))
            || !steam && (dd_data::combat::text(r,"target")? != "target"
                || (dd_data::combat::text(r,"curio_result_type").ok() != Some("positive")
                    && !(monster && r.param("curio_result_type").is_none())))) {
        return Err("无法预测: nonordinary restoration effect attachment".into());
    }
    let resolver = Resolver::new(game)?;
    let number=|key|crate::native_number::darkest(dd_data::combat::text(r,key)?);
    let mut threshold=number("chance")?;
    if steam {
        threshold = p.chance_in_context(&resolver, state, actor, target, Some(skill), r)?;
    }
    let roll = crate::effects::adjusted_roll(game, r, p)?;
    if !threshold.is_finite() || !roll.is_finite(){return Err("无法预测: restoration chance/roll not finite".into())}
    // d867e1 accepts equality; restoration has no resistance term.
    let accepted=threshold>=roll;
    let mut buff=None;
    if accepted {
        if !steam {
            resolver.require_unmodified_buff_duration(state,actor)?;
            resolver.require_unmodified_buff_duration(state,target)?;
        }
        let multiplier=p.critical_multiplier.unwrap_or(1.0);
        if p.critical!=p.critical_multiplier.is_some() || !multiplier.is_finite() || multiplier<1.0 {
            return Err("无法预测: restoration critical duration multiplier absent/invalid".into());
        }
        let given=|stat|resolver.effect_modifier(state,actor,target,skill,stat,"");
        let received=|stat|resolver.effect_modifier(state,target,actor,skill,stat,"");
        let base=number("dotHpHeal")?;
        let amount=(base*(given("hp_heal_dot_amount_percent")?+received("hp_heal_dot_amount_received_percent")?)+base).round();
        let given_duration = given("hp_heal_dot_duration_percent")?;
        let received_duration = received("hp_heal_dot_duration_received_percent")?;
        // 4c5e37 sums the restoration-specific modifiers first. The
        // generic attachment duration at 4c5ec5 is a separate addition.
        let duration_scale = if steam {
            (multiplier + (given_duration + received_duration))
                + resolver.attachment_duration_modifier(state, actor, target, Some(skill), 0)?
        } else {
            (multiplier + given_duration) + received_duration
        };
        let duration = (number("duration")? * duration_scale).round();
        if !amount.is_finite() || !duration.is_finite() || !steam && duration<0.0 || duration>=i32::MAX as f32 {
            return Err("无法预测: restoration amount/duration outside native range".into());
        }
        if amount>0.0 && duration>0.0 {
            buff=Some(crate::buffs::restoration(state,actor,target,amount,duration as i32)?);
        }
    }
    Ok(Applied{name:p.name.clone(),target:target.key,cached_roll:p.roll,threshold,accepted,
        stress_before:None,stress_after:None,buff})
}

pub(crate) fn tick(state:&mut BattleState,game:&GameData,actor:&Actor,amount:f32)->Result<(),String>{
    if !amount.is_finite() || amount<=0.0 || amount.fract()!=0.0 || amount>=i32::MAX as f32 {
        return Err("无法预测: fractional/out-of-range restoration healing not aligned".into());
    }
    let stats=Resolver::new(game)?.restoration_healing(state,actor)?;
    let outcome=crate::healing::apply(state,&game.rules,actor,stats,amount as i32,"original restoration source12")?;
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    if !steam && (outcome.recovery_unavailable || outcome.pending_critical_stress) {
        return Err("无法预测: restoration recovery/critical side effects not aligned".into());
    }
    // Heal source 12 drains the crit relief queue before recovery (46d625).
    if let Some(roll) = outcome.critical_stress_roll {
        crate::effects::self_stress_heal_without_skill(
            state, game, actor.key, "crit_heal_stress_heal", roll,
        )?;
    }
    if actor.hero.is_some() && outcome.recovery_unavailable {
        crate::death_door::recover(state, game, actor)?;
    }
    Ok(())
}
