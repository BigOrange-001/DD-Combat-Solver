//! Original guard entries (stat27), provider clearing and hostile redirection.
use crate::{battle_state::{Actor,ActorKey,BattleState,Side},effects::{Applied,Pending},native_schema::Value};
use crate::combat_stats::Resolver;
use dd_data::combat::{GameData,Skill};

fn uint(state:&BattleState,actor:&Actor,path:&str)->Result<u32,String>{
    match state.properties.value(&actor.document,path)?{Value::Uint32(n)=>Ok(*n),_=>Err("无法预测: guard field type".into())}
}
pub(crate) fn is_guarded(state:&BattleState,actor:&Actor)->Result<bool,String>{
    for id in state.properties.children(&actor.document,&format!("{}/buff_group",actor.actor_path))?{
        if uint(state,actor,&format!("{}/buff_group/{id}/stat_type",actor.actor_path))?==27{return Ok(true)}
    }Ok(false)
}
pub(crate) fn has_guards(state:&BattleState)->Result<bool,String>{
    for actor in state.actors.iter(){if is_guarded(state,actor)?{return Ok(true)}}Ok(false)
}
pub(crate) fn require_existing(state:&BattleState)->Result<(),String>{
    for actor in state.actors.iter() {
        if !is_guarded(state,actor)?{continue}
        if actor.key.side==Side::Monsters{crate::monster_life::guard_is_dead(state,actor)?;}
        require_plain_guard_stats(state,actor)?;
        for id in state.properties.children(&actor.document,&format!("{}/buff_group",actor.actor_path))?{
            let path=format!("{}/buff_group/{id}",actor.actor_path);
            if uint(state,actor,&format!("{path}/stat_type"))?==27 && uint(state,actor,&format!("{path}/source"))?!=13 {
                return Err("无法预测: existing guard outside ordinary source13".into())
            }
        }
    }Ok(())
}
/// Linuxedbab0 is called by hostile Actor_GenerateAttack before its two
/// cached rolls. Providers follow first stat27 GUID occurrence, deduplicated;
/// providers in the original attack vector are excluded. Battle+2f0 is the
/// same stream used by the immediately following cached attack rolls.
pub(crate) fn attack_targets(
    state: &mut BattleState, resolver: &Resolver<'_>, performer: ActorKey,
    skill: &Skill, intended: &[ActorKey],
) -> Result<Vec<ActorKey>, String> {
    if skill.tactical.ignore_guard || !has_guards(state)?{return Ok(intended.to_vec())}
    let caster=state.actors.iter().find(|a|a.key==performer).ok_or("guard caster absent")?;
    let steam = state.steam_qualification.is_some();
    if !steam {
        for id in state.properties.children(&caster.document,&format!("{}/buff_group",caster.actor_path))? {
            if uint(state,caster,&format!("{}/buff_group/{id}/stat_type",caster.actor_path))?==87 {
                return Err("无法预测: conditional DoesIgnoreGuard stat87 not aligned".into());
            }
        }
    }
    let mut lists=Vec::<(usize,Vec<ActorKey>)>::new();
    for (index,key) in intended.iter().enumerate(){
        let target=state.actors.iter().find(|a|a.key==*key).ok_or("guard recipient absent")?;
        if steam && resolver.ignores_guard_for(state, caster, target, skill)? {
            continue;
        }
        let mut providers=vec![];
        for id in state.properties.children(&target.document,&format!("{}/buff_group",target.actor_path))?{
            let path=format!("{}/buff_group/{id}",target.actor_path);
            if uint(state,target,&format!("{path}/stat_type"))?!=27{continue}
            let guid=uint(state,target,&format!("{path}/guarded_guid"))?;
            let Some(provider)=state.actors.iter().find(|a|a.key.side==key.side&&a.key.guid==guid) else {continue};
            let dead=if provider.hero.is_some(){crate::lifecycle::hero_is_dead(state,provider)?}
                else{crate::monster_life::guard_is_dead(state,provider)?};
            if dead||intended.contains(&provider.key)||providers.contains(&provider.key){continue}
            providers.push(provider.key);
        }
        if !providers.is_empty(){lists.push((index,providers))}
    }
    let mut output=intended.to_vec();
    while !lists.is_empty(){
        let mut selected=0;let mut count=usize::MAX;
        for (index,(_,providers)) in lists.iter().enumerate(){
            if providers.len()<count {selected=index;count=providers.len()}
            else if providers.len()==count {
                let roll=state.rng.draw("Battle","guard target tie (Linuxedc185)",dd_rng_exact::trace::Call::Uniform)?.parse::<f32>().map_err(|e|e.to_string())?;
                if roll>0.5{selected=index}
            }
        }
        let (index,providers)=lists.remove(selected);
        let roll=state.rng.draw("Battle","guard provider including unique (Linuxedc1d1)",dd_rng_exact::trace::Call::IntN(providers.len().try_into().map_err(|_|"guard provider count overflow")?))?.parse::<i32>().map_err(|e|e.to_string())?;
        let provider=*providers.get(usize::try_from(roll).map_err(|_|"negative guard provider index")?).ok_or("guard provider draw outside vector")?;output[index]=provider;
        for (_,others) in &mut lists {others.retain(|p|*p!=provider)}
        lists.retain(|(_,others)|!others.is_empty());
    }
    Ok(output)
}
pub(crate) fn clear(state:&mut BattleState,target:ActorKey,provider:Option<u32>)->Result<bool,String>{
    let actors=state.actors.iter().filter(|a|if provider.is_some(){a.key.side==target.side}else{a.key==target}).cloned().collect::<Vec<_>>();
    let mut changed=false;
    for actor in actors {
        let path=format!("{}/buff_group",actor.actor_path);let mut group=state.properties.subtree(&actor.document,&path)?;
        let mut remove=vec![];
        for (index,row) in group.children_mut()?.iter().enumerate(){
            if row.at("stat_type")?.value()?==&Value::Uint32(27) && match provider {Some(guid)=>row.at("guarded_guid")?.value()?==&Value::Uint32(guid),None=>true} {remove.push(index)}
        }
        if remove.is_empty(){continue}
        for index in remove.into_iter().rev(){group.children_mut()?.remove(index);}
        state.properties.replace_subtree(&actor.document,&path,group)?;changed=true;
    }Ok(changed)
}

pub(crate) fn install_mode_guards(
    state: &mut BattleState, provider: ActorKey, families: &[String],
) -> Result<(), String> {
    if families.is_empty() {
        return Ok(());
    }
    let source = state.actors.iter().find(|actor| actor.key == provider)
        .ok_or("mode guard provider absent")?;
    let group = format!("{}/buff_group", source.actor_path);
    let mut reverse_guards = Vec::new();
    for id in state.properties.children(&source.document, &group)? {
        let path = format!("{group}/{id}");
        if uint(state, source, &format!("{path}/stat_type"))? == 27 {
            reverse_guards.push(uint(state, source, &format!("{path}/guarded_guid"))?);
        }
    }
    let protected = state.actors.iter().filter(|actor| {
        actor.key.side == provider.side && actor.key != provider
            && !reverse_guards.contains(&actor.key.guid)
            && families.iter().any(|family| crate::monster_ai::matches_base_class(state, actor, family))
    }).cloned().collect::<Vec<_>>();
    // 47f2c0 rejects a reciprocal guard on the provider. 47f34f
    // appends to the protected actor even when it already has this guard.
    for actor in protected {
        let mut row = crate::skill_buffs::stat_buff_node(27, "", 0.0, -1, 13, 27, "");
        row.at_mut("guarded_guid")?.set(Value::Uint32(provider.guid))?;
        crate::buffs::append_rows(state, &actor, vec![row])?;
    }
    Ok(())
}
pub(crate) fn is_guarding(state:&BattleState,key:ActorKey)->Result<bool,String>{
    for actor in state.actors.iter().filter(|a|a.key.side==key.side&&a.key!=key){
        for id in state.properties.children(&actor.document,&format!("{}/buff_group",actor.actor_path))?{
            let path=format!("{}/buff_group/{id}",actor.actor_path);
            if uint(state,actor,&format!("{path}/stat_type"))?==27&&uint(state,actor,&format!("{path}/guarded_guid"))?==key.guid{return Ok(true)}
        }
    }Ok(false)
}
fn require_plain_guard_stats(state:&BattleState,actor:&Actor)->Result<(),String>{
    if steam_guard_rules(state) {
        return Ok(());
    }
    for id in state.properties.children(&actor.document,&format!("{}/buff_group",actor.actor_path))?{
        let stat=uint(state,actor,&format!("{}/buff_group/{id}/stat_type",actor.actor_path))?;
        if matches!(stat, 44 | 78 | 79) {
            return Err("无法预测: blocked/modified guard eligibility or duration not aligned".into());
        }
    }Ok(())
}
pub(crate) fn steam_snake(state: &BattleState, actor: &Actor) -> bool {
    state.steam_qualification.is_some()
        && state.route_loot.is_some()
        && matches!(actor.definition.mechanics.family.as_str(), "snake_rattler" | "snake_cobra")
}

/// Steam guard links follow the engine-wide rules already proved for the
/// 28063 settlement path. Every stock Monster guard skill (octo_guard,
/// shield_defend, head_guard, snake_guard) writes the same Clear/Guard/
/// Defend rows, so their links are not specific to the snake family.
pub(crate) fn steam_guard_rules(state: &BattleState) -> bool {
    state.steam_qualification.is_some() && state.route_loot.is_some()
}

pub(crate) fn steam_snake_guard(state: &BattleState, actor: &Actor, skill: &Skill) -> bool {
    steam_snake(state, actor)
        && actor.definition.mechanics.family == "snake_rattler" && skill.id == "snake_guard"
        && skill.effects.iter().map(|effect| effect.name.as_str()).eq([
            "Clear Guard Performer", "Clear Guard Target", "Snake Guard 1", "Snake Defend 1", "Rattler Riposte",
        ])
}

/// Recognize the native Clear/Clear/Guard sequence, including a following
/// self effect. Mode eligibility has already been checked by the AI.
pub(crate) fn steam_plain_guard(state: &BattleState, game: &GameData, skill: &Skill) -> Result<bool, String> {
    if !steam_guard_rules(state) || !skill.target.friendly {
        return Ok(false);
    }
    let [clear_provider, clear_target, guard, rest @ ..] = skill.effects.as_slice() else { return Ok(false) };
    for (effect, target) in [(clear_provider, "performer"), (clear_target, "target")] {
        let raw = game.effect_source(&effect.name)?;
        if dd_data::combat::text(raw, "target")? != target
            || raw.param("clearguarding").is_none() || raw.param("clearguarded").is_none()
        {
            return Ok(false);
        }
    }
    let raw = game.effect_source(&guard.name)?;
    if raw.param("guard").is_none() {
        return Ok(false);
    }
    for effect in rest {
        if dd_data::combat::text(game.effect_source(&effect.name)?, "target")? != "performer" {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn supported_skill(skill:&Skill)->Result<(),String>{
    // The friendly dispatcher rolls [0,0] when the skill has no heal bounds.
    if !skill.target.friendly||skill.target.multi||skill.target.random
        ||skill.damage.is_some_and(|d| d != [0, 0])||skill.heal.is_some_and(|h|h!=[0,0])||skill.tactical.crit_valid
        ||skill.tactical.self_target_valid {
        return Err("无法预测: Monster friendly skill outside recorded ordinary guard".into());
    }Ok(())
}
pub(crate) fn targets(state:&BattleState,game:&GameData,actor:&Actor,skill:&Skill)->Result<Vec<ActorKey>,String>{
    supported_skill(skill)?;require_plain_guard_stats(state,actor)?;
    let mut keys=vec![];
    for target in state.actors.iter().filter(|a|a.key.side==actor.key.side&&a.key!=actor.key){
        if !skill.target.ranks.iter().any(|r|target.formation_mask&(1<<(*r-1))!=0){continue}
        if target.hero.is_some() && state.steam_qualification.is_some() {
            if !crate::lifecycle::hero_is_dead(state, target)? {
                keys.push(target.key);
            }
            continue;
        }
        if state.hp(target.key)?<=0.0{continue}
        let doc=game.monster_document(&target.class)?;
        let records=doc.records_keyed("battle_modifier").collect::<Vec<_>>();
        if records.len()!=1{return Err("无法预测: Monster guard target flags absent/ambiguous".into())}
        if records[0].param("is_valid_friendly_target").is_some(){
            match dd_data::combat::text(records[0],"is_valid_friendly_target")?.to_ascii_lowercase().as_str(){
                "false"=>continue,"true"=>{},_=>return Err("无法预测: native friendly target flag".into()),
            }
        }
        if records[0].param("can_be_guarded").is_some()&&dd_data::combat::text(records[0],"can_be_guarded")?.eq_ignore_ascii_case("false"){
            return Err("无法预测: class-blocked Monster guard target".into());
        }
        require_plain_guard_stats(state,target)?;keys.push(target.key);
    }Ok(keys)
}
pub(crate) fn apply(state:&mut BattleState,game:&GameData,skill:&Skill,p:&Pending,performer:&Actor,target:&Actor)->Result<Applied,String>{
    let r=game.effect_source(&p.name)?;
    let allowed=["name","target","curio_result_type","chance","guard","clearguarding","clearguarded",
        "on_hit","on_miss","duration","has_description","queue","apply_once","can_apply_on_death","can_apply_on_corpse",
        "affliction_blockable_chance","virtue_blockable_chance","swap_source_and_target"];
    if r.params.iter().any(|x|!allowed.contains(&x.name.as_str())){
        return Err("无法预测: combined/critical guard operation".into());
    }
    // effects::apply_with_stream already installed the original swapped
    // roles before its common trait gate. Never swap them a second time.
    if r.param("swap_source_and_target").is_some(){crate::effects::flag(r,"swap_source_and_target")?;}
    let number=|key:&str|dd_data::combat::text(r,key).and_then(crate::native_number::darkest);
    let enabled=|key:&str|->Result<bool,String>{
        if r.param(key).is_none(){return Ok(false)}
        match number(key)?{0.0=>Ok(false),1.0=>Ok(true),_=>Err("无法预测: native guard operation flag".into())}
    };
    let steam = steam_guard_rules(state);
    // The current Steam stat-27 registration (7648c) disables critical
    // duration scaling. Keep the earlier build's separate proof boundary.
    if p.critical && !steam && enabled("guard")? {
        return Err("无法预测: combined/critical guard operation".into());
    }
    let mut buff=None;let mut accepted=false;
    // Linuxd876d8/d8778b clear provider links first, then recipient links,
    // before d877bc constructs a new guard; these flags do not roll chance.
    if enabled("clearguarding")?{accepted|=clear(state,target.key,Some(target.key.guid))?;}
    if enabled("clearguarded")?{accepted|=clear(state,target.key,None)?;}
    if enabled("guard")?{
        if performer.key==target.key||performer.key.side!=target.key.side{
            return Err("无法预测: guard source/recipient expansion".into());
        }
        // Linux956d10 calls the target virtual eligibility then the cached
        // stat44 block; Hero::GetCanBeGuardedInternal(aec410) returns true.
        // The same stat27/source13 entry is used on either friendly party.
        require_plain_guard_stats(state,performer)?;require_plain_guard_stats(state,target)?;
        let mut duration = number("duration")?;
        let mut eligible = true;
        if steam {
            let resolver = Resolver::new(game)?;
            // 4c6edf tests the receiver's class, then 4c6ee8 tests its
            // guard-block cache. Previous clears stay applied either way.
            eligible = (target.hero.is_some() || target.definition.mechanics.lifecycle.can_be_guarded)
                && resolver.effect_modifier(state, target, performer, skill, "guard_blocked", "")? <= 0.0;
            if eligible {
                let received = resolver.effect_modifier(
                    state, target, performer, skill, "guard_duration_received_percent", "",
                )?;
                let given = resolver.effect_modifier(
                    state, performer, target, skill, "guard_duration_percent", "",
                )?;
                let common = resolver.attachment_duration_modifier(state, performer, target, Some(skill), 0)?;
                // 4c6f4f adds the two dedicated caches before 4c6fbd adds
                // the base factor and 4c6fc1 adds the general modifier.
                duration = (duration * ((1.0 + (received + given)) + common)).round();
            }
        }
        if eligible {
            if !duration.is_finite() || duration < 1.0 || duration.fract() != 0.0 || duration >= i32::MAX as f32 {
                return Err("无法预测: guard duration bounds".into());
            }
            let mut row=crate::skill_buffs::stat_buff_node(27,"",0.0,duration as i32,13,0,"");
            row.at_mut("guarded_guid")?.set(Value::Uint32(performer.key.guid))?;
            buff=crate::buffs::append_rows(state,target,vec![row])?.into_iter().next();accepted=true;
        }
    }
    //4ac742/4ac75f/4ac7b9 do not test the cached effect chance for these
    //operations. The shared trait gate was already evaluated by effects.
    Ok(Applied{name:p.name.clone(),target:p.target,cached_roll:p.roll,
        threshold:if r.param("chance").is_some(){number("chance")?}else{1.0},accepted,
        stress_before:None,stress_after:None,buff})
}

pub(crate) fn clear_control_links(state: &mut BattleState, actor: ActorKey) -> Result<(), String> {
    clear(state, actor, None)?;
    for side in [Side::Heroes, Side::Monsters] {
        clear(state, ActorKey { side, guid: actor.guid }, Some(actor.guid))?;
    }
    Ok(())
}
