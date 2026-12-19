//! Original d56910/d5ad00/d6f810 threshold crossing, with named self Buffs.
//! Damage and healing threshold crossings and phase21 conditional cleanup.
use crate::{battle_state::{Actor,BattleState},combat_stats::Resolver,effects::Applied,
    native_schema::Value,skill_buffs::stat_buff_node};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;

/// UpdateBattleState phase21 calls UpdateBuffs on both complete parties.
/// Its inlined BuffNotActiveUpkeep removes remove_if_not_active entries
/// before rebuilding caches. This is separate from the current actor's
/// duration event and does not draw RNG or change buff_group_next_guid.
pub(crate) fn cleanup_before_turn(state:&mut BattleState,game:&GameData)->Result<(),String>{
    if state.context.phase!=21{return Err("无法预测: HP conditional cleanup outside original phase21".into())}
    let actors=state.actors.clone();
    for actor in actors.iter(){
        cleanup_actor(state,game,actor)?;
    }
    Ok(())
}

/// The same UpdateBuffsInternal removal also follows original stress healing
/// and combined HP DOTs. Call at those original boundaries, before later RNG.
pub(crate) fn cleanup_actor(state:&mut BattleState,game:&GameData,actor:&Actor)->Result<(),String>{
    cleanup_actor_with_prior_stealth(state, game, actor, None)
}

pub(crate) fn cleanup_actor_with_prior_stealth(
    state: &mut BattleState, game: &GameData, actor: &Actor, prior_stealth: Option<bool>,
) -> Result<(), String> {
        crate::conditional_buffs::refresh(state, actor, prior_stealth)?;
        let path=format!("{}/buff_group",actor.actor_path);
        let mut group=state.properties.subtree(&actor.document,&path)?;
        let mut remove=vec![];
        for (index,buff) in group.children()?.iter().enumerate(){
            match buff.at("remove_if_not_active")?.value()?{
                Value::Bool(false)=>continue,
                Value::Bool(true)=>{},
                _=>return Err("无法预测: conditional Buff removal flag type".into()),
            }
            if state.steam_qualification.is_some() && crate::conditional_buffs::stealth_gated(buff)? {
                continue;
            }
            if cobra_stealth_crit(state, actor, buff)? {
                if !Resolver::new(game)?.status(state, actor, "stealthed")? {
                    remove.push(index);
                }
                continue;
            }
            if actor.hero.is_none() {
                return Err("无法预测: Monster conditional Buff cleanup lifecycle".into());
            }
            let id=match buff.at("id")?.value()?{Value::String(s)=>s,_=>return Err("无法预测: conditional Buff id type".into())};
            let b=game.buffs.get(id).and_then(|v|v.as_object()).ok_or("无法预测: conditional Buff original definition absent")?;
            let allowed=["id","stat_type","stat_sub_type","amount","remove_if_not_active","rule_type","is_false_rule","rule_data"];
            let above = state.steam_qualification.is_some() && b["rule_type"] == "hpabove";
            if b.keys().any(|k|!allowed.contains(&k.as_str()))||!above && b["rule_type"]!="hpbelow"
                ||b["remove_if_not_active"]!=true||b["is_false_rule"]!=false||b["rule_data"]["string"]!=""{
                return Err("无法预测: conditional Buff cleanup outside original ordinary hpbelow shape".into());
            }
            let stat=match b["stat_type"].as_str(){Some("combat_stat_add")=>2,Some("combat_stat_multiply")=>3,
                _=>return Err("无法预测: hpbelow cleanup Buff stat kind".into())};
            let sub=b["stat_sub_type"].as_str().ok_or("无法预测: hpbelow cleanup Buff subtype")?;
            if !["crit_chance","damage_low","damage_high"].contains(&sub){return Err("无法预测: hpbelow cleanup Buff subtype outside scope".into())}
            let amount=b["amount"].as_f64().ok_or("无法预测: hpbelow cleanup Buff amount")? as f32;
            let threshold=b["rule_data"]["float"].as_f64().ok_or("无法预测: hpbelow cleanup threshold")? as f32;
            if !amount.is_finite()||!threshold.is_finite()||!(0.0..=1.0).contains(&threshold){return Err("无法预测: hpbelow cleanup nonfinite/out-of-range definition".into())}
            let expected=stat_buff_node(stat,sub,amount,3,1,if above { 5 } else { 4 },"");
            for field in ["stat_type","stat_sub_type","amount","source","rule","ruledata_string","is_false_rule","duration_type"]{
                if buff.at(field)?.value()?!=expected.at(field)?.value()?{return Err(format!("无法预测: hpbelow cleanup captured {field} differs from original shape"))}
            }
            if !matches!(buff.at("duration")?.value()?,Value::Int32(n) if *n>0)
                ||!matches!(buff.at("ruledata_number")?.value()?,Value::Float32{bits,..} if *bits==threshold.to_bits()){
                return Err("无法预测: hpbelow cleanup duration/threshold differs".into());
            }
            let maximum=Resolver::new(game)?.hp_reaction_maximum(state,&actor)?;
            let hp=state.hp(actor.key)?;
            if !hp.is_finite(){return Err("无法预测: hpbelow cleanup nonfinite HP".into())}
            let inactive = if above { hp/maximum < threshold } else { hp/maximum > threshold };
            if inactive { remove.push(index); }
        }
        if !remove.is_empty(){
            for index in remove.into_iter().rev(){group.children_mut()?.remove(index);}
            state.properties.replace_subtree(&actor.document,&path,group)?;
        }
    Ok(())
}

pub(crate) fn cobra_stealth_crit(
    state: &BattleState, actor: &Actor, buff: &crate::native_tree::Node,
) -> Result<bool, String> {
    if state.steam_qualification.is_none() || state.route_loot.is_none()
        || actor.definition.mechanics.family != "snake_cobra"
        || buff.at("id")?.value()? != &Value::String("stealthed_crit_chance_buff".into())
    {
        return Ok(false);
    }
    let expected = stat_buff_node(2, "crit_chance", 0.12, 3, 1, 35, "");
    for field in ["stat_type", "stat_sub_type", "amount", "source", "rule", "ruledata_number",
        "ruledata_string", "is_false_rule", "duration_type"] {
        if buff.at(field)?.value()? != expected.at(field)?.value()? {
            return Err(format!("无法预测: Cobra stealth critical Buff field {field}"));
        }
    }
    if buff.at("remove_if_not_active")?.value()? != &Value::Bool(true)
        || !matches!(buff.at("duration")?.value()?, Value::Int32(1..=3))
    {
        return Err("无法预测: Cobra stealth critical Buff duration/removal".into());
    }
    Ok(true)
}

pub(crate) fn after_damage(state:&mut BattleState,game:&GameData,actor:&Actor,old_hp:f32,single:bool)->Result<Vec<Applied>,String>{
    // A death blow from zero HP does not cross any living HP threshold.
    // Death settlement removes the actor and its temporary Buffs.
    if old_hp == 0.0 && crate::lifecycle::hero_is_dead(state, actor)? {
        return Ok(vec![]);
    }
    if state.steam_qualification.is_some() && state.route_loot.is_some()
        && actor.hero.is_some() && state.input_context.auxiliary_rng.is_some()
        && state.actors.iter().any(|member| member.key.side == crate::battle_state::Side::Monsters && member.hero.is_some())
    {
        let hp = state.hp(actor.key)?;
        let maximum = Resolver::new(game)?.hp_reaction_maximum(state, actor)?;
        if hp >= 0.0 && old_hp / maximum > 0.30 && hp / maximum < 0.30
            && let Some(rng) = state.input_context.auxiliary_rng.as_mut()
        {
            rng.uniform();
        }
    }
    let applied=threshold_reaction(state,game,actor,old_hp,single)?;
    cleanup_actor(state,game,actor)?;
    Ok(applied)
}

/// Check thresholds after the virtual heal and its recovery callbacks.
/// Do not run damage-only barks on an upward crossing.
pub(crate) fn after_heal(
    state: &mut BattleState, game: &GameData, actor: &Actor, heal: &crate::healing::HealResult,
) -> Result<Vec<Applied>, String> {
    if state.steam_qualification.is_none() || actor.hero.is_none() || heal.hp_before == heal.hp_after {
        return Ok(Vec::new());
    }
    threshold_reaction(state, game, actor, heal.hp_before, true)
}

fn crosses(before: f32, after: f32, ratio: f32, under: bool) -> bool {
    if under { before > ratio && after <= ratio } else { before < ratio && after >= ratio }
}

#[test]
fn hp_threshold_includes_only_the_arrival_endpoint() {
    assert!(crosses(0.25, 0.5, 0.5, false));
    assert!(!crosses(0.5, 0.75, 0.5, false));
    assert!(crosses(0.75, 0.5, 0.5, true));
    assert!(!crosses(0.5, 0.25, 0.5, true));
    assert!(!crosses(0.25, 0.75, 0.5, true));
}

fn threshold_reaction(state:&mut BattleState,game:&GameData,actor:&Actor,old_hp:f32,single:bool)->Result<Vec<Applied>,String>{
    let doc=game.hero_document(&actor.class)?;
    let reactions=doc.records_keyed("hp_reaction").collect::<Vec<_>>();
    if reactions.is_empty(){return Ok(vec![])}
    let maximum=Resolver::new(game)?.hp_reaction_maximum(state,actor)?;
    let before=old_hp/maximum;let after=state.hp(actor.key)?/maximum;
    for reaction in reactions {
        if reaction.params.iter().any(|p|!["hp_ratio","is_under","effects"].contains(&p.name.as_str())){
            return Err("无法预测: HP reaction definition fields".into());
        }
        let ratio=crate::native_number::darkest(dd_data::combat::text(reaction,"hp_ratio")?)?;
        let under=match dd_data::combat::text(reaction,"is_under")?{"true"=>true,"false"=>false,_=>return Err("无法预测: HP reaction direction".into())};
        if !ratio.is_finite()||!(0.0..=1.0).contains(&ratio){return Err("无法预测: HP reaction threshold".into())}
        let crossed=crosses(before, after, ratio, under);
        if !crossed{continue}
        if (!under && state.steam_qualification.is_none()) || !single || after<=0.0 {
            return Err("无法预测: HP reaction group/Riposte/death-door Timeline".into());
        }
        Resolver::new(game)?.require_unmodified_buff_duration(state,actor)?;
        let list=reaction.param("effects").ok_or("无法预测: HP reaction effects absent")?;
        let mut applied=vec![];
        for effect in &list.values {
            let raw=game.effect_source(&effect.text)?;
            if state.steam_qualification.is_some()
                && raw.param("buff_ids").is_some_and(|p| p.values.iter().all(|id| {
                    game.buffs.get(&id.text).is_some_and(|b|
                        b["rule_type"] == "always" && b["remove_if_not_active"] == false)
                }))
                && dd_data::combat::text(raw,"target")? == "performer"
                && crate::trinket_events::kill_named_buff(raw)?
            {
                // Use one Rules draw per reference, without a skill.
                let pending = crate::effects::Pending {
                    name: effect.text.clone(), performer: actor.key, target: actor.key,
                    roll: state.rng.draw("Rules", format_args!("{} HP feedback {}", actor.class, effect.text),
                        Call::Uniform)?.parse::<f32>().map_err(|e|e.to_string())?,
                    individual_roll: false, resolved_chance: None, critical: false, critical_multiplier: None,
                };
                crate::effects::trait_acceptance(state,game,raw,actor,"Rules")?;
                applied.push(crate::named_buffs::apply_in_context(state,game,None,&pending,actor,actor,raw)?);
                continue;
            }
            if raw.params.iter().any(|p|!["name","target","buff_ids","on_hit","on_miss"].contains(&p.name.as_str()))
                ||dd_data::combat::text(raw,"target")?!="performer"
                ||!crate::effects::flag(raw,"on_hit")?||!crate::effects::flag(raw,"on_miss")? {
                return Err("无法预测: HP reaction effect outside ordinary named self Buffs".into());
            }
            let ids=raw.param("buff_ids").ok_or("无法预测: HP reaction named Buffs absent")?;
            let mut nodes=vec![];
            for id in &ids.values {
                let b=game.buffs.get(&id.text).and_then(|v|v.as_object()).ok_or("无法预测: HP reaction named Buff definition")?;
                let allowed=["id","stat_type","stat_sub_type","amount","remove_if_not_active","rule_type","is_false_rule","rule_data"];
                let expected_rule = if under { "hpbelow" } else { "hpabove" };
                if b.keys().any(|k|!allowed.contains(&k.as_str()))||b["rule_type"]!=expected_rule
                    ||b["remove_if_not_active"]!=true||b["is_false_rule"]!=false
                    ||b["rule_data"]["string"]!=""||b["rule_data"]["float"].as_f64().map(|x|x as f32)!=Some(ratio) {
                    return Err("无法预测: HP reaction conditional Buff lifecycle shape".into());
                }
                let stat=match b["stat_type"].as_str(){Some("combat_stat_add")=>2,Some("combat_stat_multiply")=>3,_=>return Err("无法预测: HP reaction Buff stat kind".into())};
                let sub=b["stat_sub_type"].as_str().ok_or("无法预测: HP reaction Buff subtype")?;
                if !["crit_chance","damage_low","damage_high"].contains(&sub){return Err("无法预测: HP reaction Buff subtype outside current scope".into())}
                let amount=b["amount"].as_f64().ok_or("无法预测: HP reaction Buff amount")? as f32;
                if !amount.is_finite(){return Err("无法预测: HP reaction nonfinite Buff".into())}
                // The ordinary named Effect template has duration3/source1;
                // these data rows contain no duration or event override.
                let mut node=stat_buff_node(stat,sub,amount,3,1,if under { 4 } else { 5 },"");
                for (field,value) in [("id",Value::String(id.text.clone())),("ruledata_number",Value::Float32{bits:ratio.to_bits(),value:f64::from(ratio)}),("remove_if_not_active",Value::Bool(true))]{node.at_mut(field)?.set(value)?;}
                nodes.push(node);
            }
            let roll=state.rng.draw("Rules",format_args!("{} HP threshold reaction {} (d5ada2)",actor.class,effect.text),Call::Uniform)?.parse::<f32>().map_err(|e|e.to_string())?;
            crate::effects::trait_acceptance(state,game,raw,actor,"Rules")?;
            let accepted=1.0>roll;
            let buff=if accepted{crate::buffs::append_rows(state,actor,nodes)?.into_iter().next()}else{None};
            applied.push(Applied{name:effect.text.clone(),target:actor.key,cached_roll:roll,threshold:1.0,accepted,stress_before:None,stress_after:None,buff});
        }
        return Ok(applied);
    }
    Ok(vec![])
}
