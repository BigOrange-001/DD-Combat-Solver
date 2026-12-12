//! Candidate SP Battle::GetIsSkillBattleValid gates. Linuxec7e30 and the
//! two SP Monster AI invokersed31d0/ed32d0 call this before target selection.
//! No RNG; unknown Buff/mode/history inputs remain explicit unknowns.
use crate::{battle_state::{Actor,ActorKey,BattleState,Side},native_schema::Value,combat_stats::Resolver};
use dd_data::combat::{GameData,Skill};

fn allowed(limit:u32,used:u32)->Result<bool,String>{
    crate::usage_limits::result(Some(limit),Some(used)).available.known()
        .ok_or_else(||"无法预测: Monster skill-use limit unavailable".into())
}

fn turn_used(state:&BattleState,hash:u32)->Result<u32,String>{
    // Q's original complete history is used only to certify the prefix.
    // Current eligibility uses the evolving H2/record_use history, never old
    // dynamic qualification results or an afterstate returned by the game.
    let bound=state.qualification.as_ref().ok_or("无法预测: complete Monster skill-use history origin absent")?;
    let raw=&bound.input().skill_use_raw;
    let uses=state.input_context.hero_skill_uses.as_ref().ok_or("无法预测: Monster skill-use history absent")?;
    if raw.len()%0x90!=0 || uses.len()>1024 || uses.len()<raw.len()/0x90
        || uses.iter().any(|r|r.cursor.is_none()||r.skill_hash.is_none()) {
        return Err("无法预测: complete Monster skill-use history not represented".into());
    }
    for (row,used) in raw.chunks_exact(0x90).zip(uses) {
        let word=|at|u32::from_le_bytes(row[at..at+4].try_into().unwrap());
        if used.round!=word(0x80)||used.cursor!=Some(word(0x84))||used.skill_hash!=Some(word(0x28)) {
            return Err("无法预测: original Monster history prefix changed".into());
        }
    }
    Ok(uses.iter().filter(|r|r.round==state.context.round&&r.cursor==Some(state.context.cursor)&&r.skill_hash==Some(hash)).count() as u32)
}

pub(crate) fn battle_valid(state:&BattleState,game:&GameData,actor:&Actor,skill:&Skill)->Result<bool,String>{
    let controlled = state.input_context.steam_boss_rules && actor.hero.is_some();
    if controlled {
        let resolver = Resolver::new(game)?;
        if let Some(bound) = &state.steam_qualification {
            if !bound.live_skill_unblocked(state, &resolver, actor, &skill.id)?
                .ok_or("无法预测: controlled Hero skill-disable attribute")?
            {
                return Ok(false);
            }
        } else if !resolver.live_self_skill_unblocked(state, actor)? {
            return Err("无法预测: controlled Hero skill-disable attribute".into());
        }
    }
    if skill.tactical.per_turn_limit.is_none() && skill.per_battle_limit.is_none() && skill.tactical.hp_range.is_none() {
        return Ok(true);
    }
    if !controlled && (!state.properties.children(&actor.document, &format!("{}/buff_group", actor.actor_path))?.is_empty()
        || state.properties.value(&actor.document, &format!("{}/current_mode_id", actor.actor_path))? != &Value::Uint32(0))
    {
        return Err("无法预测: Monster special eligibility Buff/mode context".into());
    }
    let hash=dd_data::dson013::hash(&skill.id);
    if let Some(limit)=skill.tactical.per_turn_limit {
        let used = if controlled {
            crate::action_context::uses_this_turn_for_native_hero(state, actor.key, &skill.id)?
        } else {
            turn_used(state, hash)?
        };
        if !allowed(limit, used)? { return Ok(false); }
    }
    if let Some(limit)=skill.per_battle_limit {
        let name="battle_limited_combat_skill_uses";let key=crate::action_context::limited_use_key(&skill.id);
        let count=if state.properties.children(&actor.document,&actor.actor_path)?.iter().any(|n|n==name) {
            let group=format!("{}/{name}",actor.actor_path);
            if state.properties.children(&actor.document,&group)?.iter().any(|n|n==&key) {
                match state.properties.value(&actor.document,&format!("{group}/{key}"))?{Value::Uint32(n)=>*n,_=>return Err("无法预测: Monster battle-use counter encoding".into())}
            }else{0}
        }else{0}; // Actor Save omits an actually empty map; not a missing input.
        if !allowed(u32::from(limit),count)?{return Ok(false)}
    }
    if let Some([compiled_low,compiled_high])=skill.tactical.hp_range {
        let (doc, tag, rank) = if let Some(hero) = &actor.hero {
            let rank = hero.skills.iter().find(|entry| entry.id == skill.id)
                .ok_or("controlled Hero HP-gate skill absent")?.trained_rank.to_string();
            (game.hero_document(&actor.class)?, "combat_skill", Some(rank))
        } else {
            (game.monster_document_ref(&actor.class)?, "skill", None)
        };
        let records = doc.records_keyed(tag).filter(|r| {
            dd_data::combat::text(r, "id").ok() == Some(skill.id.as_str())
                && rank.as_deref().is_none_or(|rank| dd_data::combat::text(r, "level").ok() == Some(rank))
        }).collect::<Vec<_>>();
        if records.len()!=1{return Err("无法预测: Monster HP-gate source absent/ambiguous".into())}
        let values=&records[0].param("required_performer_hp_range").ok_or("无法预测: original Monster HP bounds absent")?.values;
        if values.len()!=2{return Err("无法预测: original Monster HP bounds shape".into())}
        let low=crate::native_number::darkest(&values[0].text)?;
        let high=crate::native_number::darkest(&values[1].text)?;
        if low.to_bits()!=(compiled_low as f32).to_bits()||high.to_bits()!=(compiled_high as f32).to_bits(){return Err("无法预测: compiled Monster HP bounds differ from original source".into())}
        let ratio=Resolver::new(game)?.monster_skill_hp_fraction(state,actor)?;
        if !hp_allowed(ratio,low,high){return Ok(false)}
    }
    Ok(true)
}

fn hp_allowed(ratio:f32,low:f32,high:f32)->bool{ratio>=low&&high>=ratio}

/// An ordinary empty-mask movement skill can select its performer and then
/// use the friendly skill timeline. Other empty-mask skills have their own
/// dispatch rules (summons, death phases, and controlled Hero commands).
pub(crate) fn steam_targetless_movement(state: &BattleState, actor: &Actor, skill: &Skill) -> bool {
    state.steam_qualification.is_some()
        && actor.hero.is_none()
        && skill.target.friendly
        && skill.target.ranks.is_empty()
        && !skill.target.multi
        && !skill.target.random
        && skill.tactical.self_target_valid
        && !skill.tactical.requires_burning
        && !skill.tactical.boss.user_selected
        && !skill.tactical.boss.teleport
        && skill.tactical.extra_targets_count == 0
        && !skill.tactical.crit_valid
        && skill.damage.is_none_or(|range| range == [0, 0])
        && skill.heal.is_none_or(|range| range == [0, 0])
        && skill.effects.is_empty()
        && skill.tactical.mode_effects.is_empty()
        && (skill.move_back != 0 || skill.move_forward != 0)
}

/// GetIsSkillTargetValid/GetIsTargetable, normal SP friendly Monster scope.
/// The old guard component retains its separate guard-stat qualification.
pub(crate) fn friendly_targets(state:&BattleState,game:&GameData,actor:&Actor,skill:&Skill)->Result<Vec<ActorKey>,String>{
    let live = state.input_context.boss_rules() || state.steam_qualification.is_some();
    let controlled_hero = state.input_context.steam_boss_rules && actor.hero.is_some();
    if actor.key.side!=Side::Monsters || !skill.target.friendly || skill.target.multi && !live || skill.target.random
        || skill.tactical.requires_burning || !controlled_hero && !skill.tactical.mode_effects.is_empty()
        || !live && (game.monster_document_ref(&actor.class)?.records_keyed("mode").next().is_some()
        || state.properties.value(&actor.document,&format!("{}/current_mode_id",actor.actor_path))?!=&Value::Uint32(0)) {
        return Err("无法预测: friendly Monster target mode/burn/multi qualification".into());
    }
    for effect in &skill.effects {
        if !controlled_hero && game.effect_source(&effect.name)?.param("guard").is_some(){
            // Native d6a797 reads the performer byte, not the recipient's
            // class eligibility. Ordinary Create/CreateVariant explicitly
            // construct MonsterClass(false); SetMonsterClass copies its
            // +15b8 into Actor+12e6. Both results of target CanBeGuarded
            // therefore pass this extra gate, without guessing stat44.
            // Qualify only the independently parsed ordinary variant path.
            let (base,variant)=actor.class.rsplit_once('_').ok_or("无法预测: friendly guard nonvariant performer")?;
            if !matches!(variant,"A"|"B"|"C") && !(live && variant == "D") || base!=actor.definition.mechanics.family {
                return Err("无法预测: friendly guard performer creation path not aligned".into());
            }
        }
    }
    let mut result=vec![];
    for target in state.actors.iter().filter(|a|a.key.side==actor.key.side){
        if target.key==actor.key && !skill.tactical.self_target_valid {continue}
        if !skill.target.ranks.iter().any(|r|target.formation_mask&(1<<(*r-1))!=0){continue}
        if target.hero.is_some() && state.input_context.steam_boss_rules {
            if !crate::lifecycle::hero_is_dead(state, target)? {
                result.push(target.key);
            }
            continue;
        }
        let doc=game.monster_document_ref(&target.class)?;
        let modifiers=doc.records_keyed("battle_modifier").collect::<Vec<_>>();
        if modifiers.len()>1 || !live && modifiers.is_empty() {
            return Err("无法预测: friendly Monster class qualification absent/ambiguous".into());
        }
        // Original MonsterClass ctor/load defaults this flag to true. Its
        // native virtual getter was read independently at Linuxb28c70.
        if let Some(row) = modifiers.first().filter(|row| row.param("is_valid_friendly_target").is_some()) {
            match dd_data::combat::text(row,"is_valid_friendly_target")?.to_ascii_lowercase().as_str(){
                "false"=>continue,"true"=>(),_=>return Err("无法预测: friendly Monster target flag encoding".into()),
            }
        }
        if target.is_corpse(){continue}
        if state.input_context.steam_boss_rules {
            if !crate::monster_life::guard_is_dead(state, target)? {
                result.push(target.key);
            }
            continue;
        }
        // Do not guess corpse/lifetime, dead-predicate or target-mode rules
        // from positive HP alone. Ordinary captured actors have none of them.
        if doc.records_keyed("life_time").next().is_some() || !live && (doc.records_keyed("mode").next().is_some()
            || state.properties.value(&target.document,&format!("{}/current_mode_id",target.actor_path))?!=&Value::Uint32(0))
            || state.hp(target.key)?<=0.0
        {
            return Err("无法预测: friendly Monster lifetime/death/mode context".into());
        }
        result.push(target.key);
    }
    Ok(result)
}
