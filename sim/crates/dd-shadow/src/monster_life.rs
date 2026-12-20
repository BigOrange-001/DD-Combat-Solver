//! Optional actual010 Monster death inputs. Missing old values stay unknown.
use crate::{battle_state::{Actor,ActorKey,BattleState,Side},native_schema::Value};
use dd_data::combat::GameData;
use serde::Deserialize;
use serde_json::{Value as Json,json};
use std::collections::BTreeMap;

#[derive(Debug,Clone,PartialEq,Eq)]
pub(crate) struct Record {
    hash:u32,enabled:bool,blocked:bool,damage:u32,critical:bool,flags:Option<Flags>,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
struct Flags {life_link_dead:bool,override_is_dead:bool,hero_or_networked:Option<bool>}
#[derive(Debug,Clone,PartialEq,Eq)]
pub(crate) struct Context {schema:u32,corpse_option:i32,actors:BTreeMap<ActorKey,Record>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {schema:u32,captured:bool,corpse_option_raw:i32,monsters:Vec<Row>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {guid:u32,death_class_hash_150c:u32,death_class_enabled_1510:u8,
    death_blocked_1295:u8,damage_type_b5c:u32,critical_b64:u8,
    #[serde(default,deserialize_with="present_flag")]
    life_link_dead_1504:Option<u8>,
    #[serde(default,deserialize_with="present_flag")]
    override_is_dead_1511:Option<u8>,
    #[serde(default,deserialize_with="present_flag")]
    hero_or_networked_1296:Option<u8>}
// Missing schema1 values remain absent; explicit null/boolean are invalid.
fn present_flag<'de,D:serde::Deserializer<'de>>(d:D)->Result<Option<u8>,D::Error>{
    Ok(Some(u8::deserialize(d)?))
}
impl Row {
    fn flags(&self,schema:u32)->Result<Option<Flags>,String>{
        match (schema,self.life_link_dead_1504,self.override_is_dead_1511,self.hero_or_networked_1296){
            (1,None,None,None)=>Ok(None),
            (2,Some(a),Some(b),None) if a<=1&&b<=1=>Ok(Some(Flags{life_link_dead:a==1,override_is_dead:b==1,hero_or_networked:None})),
            (3,Some(a),Some(b),Some(c)) if a<=1&&b<=1&&c<=1=>Ok(Some(Flags{life_link_dead:a==1,override_is_dead:b==1,hero_or_networked:Some(c==1)})),
            _=>Err("无法预测: Monster death input schema/instance flags".into()),
        }
    }
}

pub(crate) fn before(state:&BattleState,value:&Json)->Result<Context,String>{
    let input:Input=serde_json::from_value(value.clone()).map_err(|e|format!("无法预测: Monster death input {e}"))?;
    // The death receipt covers native Monsters. A controlled Hero can occupy
    // their formation, but still has the Hero writer and death callbacks.
    let actors=state.actors.iter().filter(|a|a.key.side==Side::Monsters && a.hero.is_none()).collect::<Vec<_>>();
    if ![1,2,3].contains(&input.schema)||!input.captured||input.monsters.len()!=actors.len()||actors.len()>32 {
        return Err("无法预测: Monster death input coverage/schema".into());
    }
    let mut rows=BTreeMap::new();
    for (row,actor) in input.monsters.iter().zip(actors){
        let flags=row.flags(input.schema)?;
        // Capturing a true flag is supported, but executing its special
        // lifecycle is not yet aligned. Do not silently ignore either flag.
        if flags.is_some_and(|f|f.life_link_dead||f.override_is_dead){
            return Err("无法预测: active Monster life-linked/override death flag".into());
        }
        if flags.is_some_and(|f|f.hero_or_networked==Some(true)){
            return Err("无法预测: active Monster shared Hero death branch".into());
        }
        if row.guid!=actor.key.guid||row.death_class_enabled_1510>1||row.death_blocked_1295>1||row.critical_b64>1 {
            return Err("无法预测: Monster death input identity/order/boolean".into());
        }
        let hash=if state.properties.children(&actor.document,&actor.path)?.iter().any(|n|n=="death_class") {
            match state.properties.value(&actor.document,&format!("{}/death_class/monster_class_id",actor.path))? {
                Value::Uint32(n)=>*n,_=>return Err("无法预测: saved Monster death class type".into()),
            }
        }else{0};
        if hash!=row.death_class_hash_150c||state.properties.value(&actor.document,&format!("{}/damage_type",actor.actor_path))?!=&Value::Uint32(row.damage_type_b5c){
            return Err("无法预测: Monster death input differs from saved native fields".into());
        }
        if rows.insert(actor.key,Record{hash,enabled:row.death_class_enabled_1510==1,
            blocked:row.death_blocked_1295==1,damage:row.damage_type_b5c,critical:row.critical_b64==1,flags}).is_some(){
            return Err("无法预测: duplicate Monster death input".into());
        }
    }
    Ok(Context{schema:input.schema,corpse_option:input.corpse_option_raw,actors:rows})
}
fn context(state:&BattleState)->Option<&Context>{state.input_context.private010.as_ref()?.death.as_ref()}
pub(crate) fn available(state:&BattleState)->bool{context(state).is_some()}


/// Monster::IsDead tests the class's CanDieFromDamage flag before HP.
pub(crate) fn awaits_death_skill(state: &BattleState, actor: &Actor) -> bool {
    state.input_context.boss_rules() && actor.key.side == Side::Monsters
        && actor.hero.is_none() && actor.definition.mechanics.boss.death.transform_instead
}

pub(crate) fn replace_death_class(state: &mut BattleState, key: ActorKey, hash: u32, damage: u32) -> Result<(), String> {
    set_death_class(state, key, hash, damage, false)?;
    state.input_context.monster_death_class_changes += 1;
    Ok(())
}

pub(crate) fn refresh_death_class(state: &mut BattleState, key: ActorKey, hash: u32, damage: u32) -> Result<(), String> {
    // SetClass (Steam 5fd930) changes the current body in place. Its last
    // damage source, kind and critical flag belong to the same Actor.
    let critical = context(state).and_then(|input| input.actors.get(&key))
        .is_some_and(|row| row.critical);
    set_death_class(state, key, hash, damage, critical)
}

fn set_death_class(state: &mut BattleState, key: ActorKey, hash: u32, damage: u32, critical: bool) -> Result<(), String> {
    if let Some(input) = state.input_context.private010.as_mut().and_then(|input| input.death.as_mut()) {
        let row = input.actors.get_mut(&key).ok_or("original phase carrier death input absent")?;
        row.hash = hash;
        row.enabled = hash != 0;
        row.blocked = false;
        row.damage = damage;
        row.critical = critical;
        if let Some(flags) = &mut row.flags {
            flags.life_link_dead = false;
            flags.override_is_dead = false;
        }
    }
    state.input_context.monster_damage_written.insert(key, (damage, critical));
    state.input_context.changed_monster_classes.insert(key);
    Ok(())
}

pub(crate) fn initialize_steam_spawn(state: &mut BattleState, guid: u32, hash: u32) -> Result<(), String> {
    let input = state.input_context.private010.as_mut().and_then(|p| p.death.as_mut())
        .filter(|input| input.schema == 3)
        .ok_or("无法预测: Steam summon needs complete Monster death inputs")?;
    let key = ActorKey { side: Side::Monsters, guid };
    // Steam's fresh Monster constructor clears last damage and instance
    // flags. SetClass enables the selected nonzero death class.
    match input.actors.entry(key) {
        std::collections::btree_map::Entry::Vacant(slot) => {
            slot.insert(Record { hash, enabled: hash != 0, blocked: false, damage: 0, critical: false,
                flags: Some(Flags { life_link_dead: false, override_is_dead: false, hero_or_networked: Some(false) }) });
            Ok(())
        }
        std::collections::btree_map::Entry::Occupied(_) => Err("无法预测: duplicate Steam summon death input".into()),
    }
}

fn positive_guard_is_dead(flags:Option<Flags>,hp:f32)->Result<bool,String>{
    // Windows5de61c first dispatches the captured1296 branch; zero reaches
    // override1511 and then class+378. With an actual false override and
    // finite positive HP, BOTH class branches return false. No guessed
    // IsLiving value, HP-only death inference, or old missing flag default.
    if !matches!(flags,Some(Flags{life_link_dead:false,override_is_dead:false,hero_or_networked:Some(false)}))
        || !hp.is_finite() || hp<=0.0 {
        return Err("无法预测: existing Monster guard death predicates not aligned".into());
    }
    Ok(false)
}

fn steam_monster_is_dead(flags: Option<Flags>, hp: f32, can_die_from_damage: bool) -> Option<bool> {
    // Steam Monster::IsDead (5fbfe0). The ordinary Monster branch first
    // checks the instance override. The class flag gates the HP comparison.
    let Flags { override_is_dead, hero_or_networked: Some(false), .. } = flags? else {
        return None;
    };
    hp.is_finite().then(|| override_is_dead || can_die_from_damage && hp <= 0.0)
}

pub(crate) fn guard_is_dead(state:&BattleState,actor:&Actor)->Result<bool,String>{
    if actor.key.side!=Side::Monsters{return Err("无法预测: Monster guard predicate used for non-Monster".into())}
    if actor.hero.is_some() {
        return crate::lifecycle::hero_is_dead(state, actor);
    }
    let flags=context(state).and_then(|c|c.actors.get(&actor.key)).and_then(|r|r.flags);
    let hp = state.hp(actor.key)?;
    if state.steam_qualification.is_some()
        && let Some(dead) = steam_monster_is_dead(flags, hp, !actor.definition.mechanics.boss.death.transform_instead)
    {
        return Ok(dead);
    }
    // At an ordinary live action boundary, both override setters
    // (4abd79, 4ae31c) have already forced HP to a nonpositive value.
    // SetClass clears the override before resetting HP. This only
    // supports the ordinary, non-linked Monster IsDead predicate.
    if flags.is_none() && state.input_context.stop_at_settlement
        && hp.is_finite() && hp > 0.0 && actor.hero.is_none()
        && actor.definition.mechanics.life_link.as_ref().is_none_or(|master| {
            !state.actors.iter().any(|member| member.definition.mechanics.family == *master)
        })
    {
        return Ok(false);
    }
    positive_guard_is_dead(flags,hp)
}

/// 47ecaa calls Monster::IsDead, not the HP-only death-removal gate.
pub(crate) fn is_dead_for_death_reaction(state: &BattleState, actor: &Actor) -> Result<bool, String> {
    let hp = state.hp(actor.key)?;
    if !hp.is_finite() {
        return Err("无法预测: Monster death reaction has invalid HP".into());
    }
    let can_die_from_damage = !actor.definition.mechanics.boss.death.transform_instead;
    if can_die_from_damage && hp <= 0.0 {
        return Ok(true);
    }
    if let Some(Flags { override_is_dead, hero_or_networked: Some(false), .. }) = context(state)
        .and_then(|ctx| ctx.actors.get(&actor.key)).and_then(|row| row.flags)
    {
        return Ok(override_is_dead);
    }
    guard_is_dead(state, actor)
}

fn hero_at_deaths_door(hp:f32)->Result<bool,String>{
    if !hp.is_finite(){return Err("无法预测: nonfinite Hero death-door HP".into())}
    // Actor::AtDeathsDoor d63940 compares cached current_hp with zero;
    // negative HP is not equivalent, and either signed zero compares equal.
    Ok(hp==0.0)
}
fn monster_at_deaths_door(flags:Option<Flags>)->Result<bool,String>{
    // Monster overrides Actor's virtual predicate (f292f0). Its first call
    // is IsHeroOrNetworkedHero; actual false returns false WITHOUT reading HP.
    // Never infer that flag from Side or backfill old schema1/2 captures.
    match flags.and_then(|f|f.hero_or_networked){
        Some(false)=>Ok(false),
        _=>Err("无法预测: AI desire Monster death-door virtual input not aligned".into()),
    }
}
pub(crate) fn at_deaths_door(state:&BattleState,actor:&Actor)->Result<bool,String>{
    match actor.key.side {
        Side::Heroes=>hero_at_deaths_door(state.hp(actor.key)?),
        Side::Monsters=>monster_at_deaths_door(context(state).and_then(|c|c.actors.get(&actor.key)).and_then(|r|r.flags)),
    }
}

/// ActorClass ctor zeros331..333; LoadDeathClass overrides the individual
/// DOT flags. A false flag proves no replacement even if old runtime
/// enable/block inputs are absent. It does not invent those private values.
pub(crate) fn dot_replacement_disabled(state:&BattleState,game:&GameData,target:&Actor)->Result<bool,String>{
    let kind=match state.properties.value(&target.document,&format!("{}/damage_type",target.actor_path))?{
        Value::Uint32(n)=>*n,_=>return Err("无法预测: Monster DOT death damage type".into()),
    };
    dot_kind_replacement_disabled(game,target,kind)
}
pub(crate) fn dot_kind_replacement_disabled(game:&GameData,target:&Actor,kind:u32)->Result<bool,String>{
    let key=match kind{5=>"is_valid_on_bleed_dot",7=>"is_valid_on_blight_dot",19=>"is_valid_on_burn_dot",_=>return Ok(false)};
    let doc=game.monster_document_ref(&target.class)?;
    let records=doc.records_keyed("death_class").collect::<Vec<_>>();
    if records.is_empty(){return Ok(true)}
    if records.len()!=1{return Err("无法预测: ambiguous Monster DOT death definition".into())}
    let record=records[0];
    if dd_data::combat::text(record,"type")?!="corpse"||record.params.iter().any(|p|
        !["type","monster_class_id","is_valid_on_crit","is_valid_on_bleed_dot","is_valid_on_blight_dot","is_valid_on_burn_dot"].contains(&p.name.as_str())){
        return Err("无法预测: nonordinary Monster DOT death definition".into());
    }
    match record.param(key){
        None=>Ok(true),
        Some(_)=>match dd_data::combat::text(record,key)?.to_ascii_lowercase().as_str(){
            "false"=>Ok(true),"true"=>Ok(false),_=>Err("无法预测: original Monster DOT death validity flag".into()),
        }
    }
}

/// Monster5de9a0 writes both values for every nonnegative applied damage.
pub(crate) fn damage(state:&mut BattleState,key:ActorKey,kind:u32,critical:bool)->Result<(),String>{
    if key.side != Side::Monsters || state.actors.iter().any(|actor| actor.key == key && actor.hero.is_some()) {
        return Ok(());
    }
    state.input_context.monster_damage_written.insert(key,(kind,critical));
    if let Some(input)=state.input_context.private010.as_mut().and_then(|p|p.death.as_mut()){
        let row=input.actors.get_mut(&key).ok_or("无法预测: new Monster death input not initialized")?;
        row.damage=kind;row.critical=critical;
    }
    Ok(())
}

/// CanSpawnDeathClass is a necessary condition even when old runtime
/// enable/block fields are absent. A known critical write and an explicit
/// false original is_valid_on_crit prove rejection without inventing them.
pub(crate) fn known_critical_replacement_disabled(state:&BattleState,game:&GameData,target:&Actor)->Result<bool,String>{
    let Some((kind,true))=state.input_context.monster_damage_written.get(&target.key)else{return Ok(false)};
    if state.properties.value(&target.document,&format!("{}/damage_type",target.actor_path))?!=&Value::Uint32(*kind){
        return Err("无法预测: modeled Monster damage write differs from saved damage type".into());
    }
    let doc=game.monster_document_ref(&target.class)?;
    let records=doc.records_keyed("death_class").collect::<Vec<_>>();
    if records.len()!=1{return Ok(false)}
    match records[0].param("is_valid_on_crit") {
        None=>Ok(false), // No new default: the missing-input path stays unknown.
        Some(_)=>match dd_data::combat::text(records[0],"is_valid_on_crit")?.to_ascii_lowercase().as_str(){
            "false"=>Ok(true),"true"=>Ok(false),_=>Err("无法预测: original death critical validity flag".into()),
        }
    }
}
pub(crate) fn corpse_class(state:&mut BattleState,key:ActorKey)->Result<(),String>{
    if let Some(input)=state.input_context.private010.as_mut().and_then(|p|p.death.as_mut()){
        let row=input.actors.get_mut(&key).ok_or("无法预测: corpse death input absent")?;
        if row.blocked||row.critical{return Err("无法预测: critical/blocked corpse private reset not aligned".into())}
        //5dfeb0 installs the ordinary inert corpse definition: no next
        //death class. Last damage/critical and Actor's block byte survive.
        row.hash=0;row.enabled=false;
        if let Some(flags) = &mut row.flags {
            flags.override_is_dead = false;
        }
    }
    Ok(())
}
/// Linuxb2a4d0: an ordinary dead Monster with no valid replacement and no
/// captor-full contract consumes no rerank width. This bounded branch is
/// entered only for a death produced by the current modeled damage path.
/// A same-size corpse retains one rank when it passes the same
/// original eligibility check that the rerank loop uses.
pub(crate) fn pending_death_counts_for_rerank(state:&BattleState,game:&GameData,target:&Actor)->Result<bool,String>{
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    if steam && target.key.side == Side::Monsters && target.definition.size == 0
        && state.hp(target.key)? <= 0.0 && !target.definition.mechanics.lifecycle.spawn.is_empty() {
        return Ok(false);
    }
    if target.key.side!=Side::Monsters || state.hp(target.key)? > 0.0
        || !(target.definition.size == 1 || steam && (2..=4).contains(&target.definition.size)) {
        return Err("无法预测: pending rerank Monster outside supported rank layout".into());
    }
    if steam && target.class.starts_with("corpse_")
        && target.definition.mechanics.enemy_types.iter().any(|kind| kind == "corpse")
        && context(state).and_then(|input| input.actors.get(&target.key))
            .is_some_and(|row| row.hash == 0 && !row.enabled)
    {
        return Ok(false);
    }
    if steam && awaits_death_skill(state, target)
        && !is_dead_for_death_reaction(state, target)?
    {
        // GetDoesCountForRerankInternal keeps the current width of a
        // living phase carrier. It only tests a replacement after death.
        return Ok(true);
    }
    if !state.input_context.monster_damage_written.contains_key(&target.key)
        && !(steam && crate::shared_health::member(target) && available(state)) {
        return Err("无法预测: pending rerank death was not produced by aligned damage".into());
    }
    let b=&target.definition.mechanics.boss;
    let plain_mode = if b.modes.is_empty() {
        true
    } else if steam {
        match *state.properties.value(&target.document, &format!("{}/current_mode_id", target.actor_path))? {
            Value::Uint32(mode) => crate::mode_effect::plain_monster_mode(game, &target.class, mode)?,
            _ => false,
        }
    } else {
        false
    };
    if b.death.transform_instead||b.empty.is_some()||b.full.is_some()
        ||!steam && (b.shared_health.is_some()||b.shifter.is_some())
        ||b.companion.is_some()||b.controller_stress.is_some()
        ||b.death_damage.is_some()||!plain_mode {
        return Err(format!("无法预测: pending rerank death has special liveness/captor contracts ({})", target.class));
    }
    // IsLiving=false already enters the death branch. A living companion
    // counts at its existing width when the captured life-link death bit
    // is clear (Monster::GetDoesCountForRerankInternal).
    for other in state.actors.iter().filter(|a|a.key.side==Side::Monsters&&a.key!=target.key) {
        if state.hp(other.key)?>0.0&&other.definition.mechanics.life_link.is_some()
            && !(crate::reinforcements::collector_head(state, target)
                && crate::reinforcements::collector_head(state, other))
        {
            if state.steam_qualification.is_none() || guard_is_dead(state, other).ok() != Some(false) {
                return Err("无法预测: pending rerank with a living life-linked companion".into());
            }
        }
    }
    if !valid(state,game,target)? {
        return Ok(false);
    }
    if state.steam_qualification.is_some() && state.route_loot.is_some() {
        let doc = game.monster_document_ref(&target.class)?;
        let corpse = doc.records_keyed("death_class").next().ok_or("missing replacement death class")?;
        let corpse = game.monster(dd_data::combat::text(corpse, "monster_class_id")?)?;
        if corpse.size == target.definition.size {
            return Ok(true);
        }
    }
    Err("无法预测: pending rerank replacement width not aligned".into())
}
pub(crate) fn ordinary_corpse_raid(state: &BattleState) -> Result<bool, String> {
    let quest = state.properties.value("persist.raid.json", "/base_root/raid_instance/type");
    if state.steam_qualification.is_some() {
        // Steam 600718 tests the original quest type hash for "wave".
        return match quest? {
            Value::String(kind) => Ok(kind != "wave"),
            _ => Err("无法预测: invalid original quest type for corpse eligibility".into()),
        };
    }
    Ok(matches!(quest, Ok(Value::String(kind)) if matches!(kind.as_str(), "explore" | "cleanse"))
        && state.properties.value("persist.raid.json", "/base_root/raid_instance/raid_rules_override")?
            == &Value::String(String::new()))
}

fn steam_death_class_valid(
    state: &BattleState, target: &Actor, record: &dd_data::darkest::Record,
    death_class: u32, damage: u32, critical: bool, corpse_option: i32,
) -> Result<bool, String> {
    use dd_data::combat::text;
    let allowed = |field| -> Result<bool, String> {
        // ActorClass constructor 487708 zeros the four permission bytes.
        if record.param(field).is_none() {
            return Ok(false);
        }
        match text(record, field)?.to_ascii_lowercase().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!("无法预测: invalid death-class flag {field}")),
        }
    };
    let selected = if let Some(ids) = record.param("random_monster_class_ids") {
        ids.values.iter().any(|id| dd_data::dson013::hash(&id.text) == death_class)
    } else {
        dd_data::dson013::hash(text(record, "monster_class_id")?) == death_class
    };
    if !selected {
        return Err("无法预测: selected Steam death class differs from original definition".into());
    }
    let corpse = record.param("type").is_some() && text(record, "type")? == "corpse";
    if corpse && corpse_option <= 0 {
        return Ok(false);
    }
    let dot_flag = match damage {
        5 => Some("is_valid_on_bleed_dot"),
        7 => Some("is_valid_on_blight_dot"),
        19 => Some("is_valid_on_burn_dot"),
        _ => None,
    };
    if critical && !allowed("is_valid_on_crit")? {
        return Ok(false);
    }
    if let Some(flag) = dot_flag
        && !allowed(flag)?
    {
        return Ok(false);
    }
    if !corpse || !ordinary_corpse_raid(state)? {
        return Ok(true);
    }
    // 600729 walks the opposing Party vector. A living Hero on this side
    // qualifies directly. A Monster must have no lifetime or count for loot.
    for other in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.key != target.key) {
        if other.hero.is_some() {
            if !crate::lifecycle::hero_is_dead(state, other)? {
                return Ok(true);
            }
        } else if !is_dead_for_death_reaction(state, other)? {
            let life = &other.definition.mechanics.lifecycle;
            if !life.is_temporary() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn valid(state:&BattleState,game:&GameData,target:&Actor)->Result<bool,String>{
    let (death_class, damage, critical, corpse_option) = if let Some(input) = context(state) {
        let row = input.actors.get(&target.key).ok_or("无法预测: target Monster death input absent")?;
        //5e2be0 checks these first, without any random call.
        if row.hash == 0 || !row.enabled || row.blocked { return Ok(false); }
        (row.hash, row.damage, row.critical, input.corpse_option)
    } else if state.input_context.stop_at_settlement {
        let (damage, critical) = *state.input_context.monster_damage_written.get(&target.key)
            .ok_or("无法预测: pending death was not produced by the current action")?;
        let original = state.source_runtime.parties[1].slots.iter().flatten()
            .find(|actor| actor.guid == target.key.guid && !actor.is_hero)
            .ok_or("无法预测: pending death actor missing from earlier runtime")?;
        let class = &target.definition.mechanics;
        if original.hp.value <= 0.0 || !matches!(damage, 4 | 5) || class.boss.full.is_some()
            || class.boss.empty.is_some() || class.boss.death.transform_instead
            || class.life_link.is_some()
        {
            return Err("无法预测: live death-class eligibility outside ordinary direct damage".into());
        }
        let hash = state.properties.value(&target.document, &format!("{}/death_class/monster_class_id", target.path))?;
        let Value::Uint32(hash) = hash else { return Err("invalid live selected corpse class".into()); };
        let option = match state.properties.value("persist.game.json", "/base_root/profile_options/values/corpses")? {
            Value::Words(words) if words.as_slice() == [0] => 0,
            Value::Words(words) if words.as_slice() == [1] => 1,
            _ => return Err("无法预测: live corpse option encoding".into()),
        };
        (*hash, damage, critical, option)
    } else {
        return Err("无法预测: permitted dead-target effect needs original death-class eligibility flags".into());
    };
    let doc=game.monster_document_ref(&target.class)?;
    let records=doc.records_keyed("death_class").collect::<Vec<_>>();
    if records.len()!=1{return Err("无法预测: selected runtime death definition absent/ambiguous".into())}
    let record=records[0];
    if state.steam_qualification.is_some() {
        return steam_death_class_valid(state, target, record, death_class, damage, critical, corpse_option);
    }
    if state.input_context.boss_rules() && target.definition.mechanics.boss.death.carry_min.is_some()
        && record.param("type").is_none()
        && death_class == dd_data::dson013::hash(dd_data::combat::text(record, "monster_class_id")?)
    {
        let dot_gate = match damage {
            5 => Some("is_valid_on_bleed_dot"),
            7 => Some("is_valid_on_blight_dot"),
            19 => Some("is_valid_on_burn_dot"),
            _ => None,
        };
        let allowed = |flag| -> Result<bool, String> {
            if record.param(flag).is_none() { return Ok(false); }
            match dd_data::combat::text(record, flag)?.to_ascii_lowercase().as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(format!("无法预测: invalid death-class flag {flag}")),
            }
        };
        return Ok((!critical || allowed("is_valid_on_crit")?)
            && match dot_gate { Some(flag) => allowed(flag)?, None => true });
    }
    if dd_data::combat::text(record,"type")?!="corpse"||record.params.iter().any(|p|
        !["type","monster_class_id","is_valid_on_crit"].contains(&p.name.as_str())){
        return Err("无法预测: nonordinary death-class eligibility definition".into());
    }
    if dd_data::dson013::hash(dd_data::combat::text(record,"monster_class_id")?)!=death_class {
        return Err("无法预测: selected runtime death class differs from original definition".into());
    }
    //46a5c0 has an explicit standalone corpse-option gate. Arena exemption
    //is outside the project boundary and is never implemented here.
    if corpse_option<=0{return Ok(false)}
    if [7,19].contains(&damage) || damage == 5 && context(state).is_some(){return Err("无法预测: death-class DOT validity flags/defaults not aligned".into())}
    if critical {
        match dd_data::combat::text(record,"is_valid_on_crit")?.to_ascii_lowercase().as_str(){
            "false"=>return Ok(false),"true"=>{},_=>return Err("无法预测: original death critical flag".into()),
        }
    }
    if !ordinary_corpse_raid(state)? {
        return Err("无法预测: death-class wave/special expedition context".into());
    }
    //5e2c45..5e2c99 skips dead actors and finite-lifetime actors whose
    //does_check_for_loot flag is false (ordinary corpses). Unknown lifetimes
    //remain a refusal, rather than treating every positive-HP body as alive.
    for other in state.actors.iter().filter(|a|a.key.side==Side::Monsters&&a.key!=target.key){
        if state.hp(other.key)?<=0.0{continue}
        let d=game.monster_document_ref(&other.class)?;let life=d.records_keyed("life_time").collect::<Vec<_>>();
        if life.is_empty(){return Ok(true)}
        if life.len()!=1{return Err("无法预测: death-class lifetime context ambiguous".into())}
        let rounds=crate::native_number::darkest(dd_data::combat::text(life[0],"alive_round_limit")?)?;
        if rounds==0.0{return Ok(true)}
        match dd_data::combat::text(life[0],"does_check_for_loot")?.to_ascii_lowercase().as_str(){
            "true"=>return Ok(true),"false"=>{},_=>return Err("无法预测: death-class lifetime eligibility flag".into()),
        }
    }
    Ok(false)
}
pub(crate) fn describe(state:&BattleState)->Json{
    let Some(input)=context(state)else{return Json::Null};
    let rows=state.actors.iter().filter(|a|a.key.side==Side::Monsters && a.hero.is_none()).map(|actor|{
        match input.actors.get(&actor.key){Some(r)=>{
            let mut row=json!({"guid":actor.key.guid,
            "death_class_hash_150c":r.hash,"death_class_enabled_1510":u32::from(r.enabled),
            "death_blocked_1295":u32::from(r.blocked),"damage_type_b5c":r.damage,"critical_b64":u32::from(r.critical)});
            if let Some(flags)=r.flags{
                row["life_link_dead_1504"]=json!(u32::from(flags.life_link_dead));
                row["override_is_dead_1511"]=json!(u32::from(flags.override_is_dead));
                if let Some(actual)=flags.hero_or_networked {
                    row["hero_or_networked_1296"]=json!(u32::from(actual));
                }
            }
            row
        },
            None=>Json::Null}
    }).collect::<Vec<_>>();
    json!({"schema":input.schema,"captured":true,"corpse_option_raw":input.corpse_option,"monsters":rows})
}

pub(crate) fn linked_death_option(
    game: &GameData, actor: &Actor, option: &str,
) -> Result<bool, String> {
    let doc = game.monster_document_ref(&actor.class)?;
    let Some(row) = doc.records_keyed("life_link").next() else { return Ok(false); };
    if row.param(option).is_none() {
        // MonsterClass constructor 4d7efd clears both life-link policy flags.
        return Ok(false);
    }
    let value = dd_data::combat::text(row, option)?;
    match value {
        value if value.eq_ignore_ascii_case("true") => Ok(true),
        value if value.eq_ignore_ascii_case("false") => Ok(false),
        _ => Err(format!("invalid original life-link flag {option}")),
    }
}

/// Both ordinary hits and Ripostes use the same damage result callback.
/// The local HP loss drives reflection. Only the subsequent party value
/// determines whether the next defender can still counter.
pub(crate) fn attack_damage(
    state: &mut BattleState, game: &GameData, resolver: &crate::combat_stats::Resolver<'_>,
    attacker: &Actor, target: &Actor, skill: &dd_data::combat::Skill,
    result: &crate::combat_rolls::AttackResult, kind: u32, before: f32, received: f32,
    track_death: bool, effects: &mut Vec<crate::effects::Applied>,
) -> Result<f32, String> {
    let local = before - received;
    if received > 0.0 || target.hero.is_none() && received == 0.0 {
        damage(state, target.key, kind, result.critical)?;
        for (field, value) in [
            ("damage_source_data", attacker.key.guid),
            ("damage_source_type", 6),
            ("damage_type", kind),
        ] {
            state.properties.set(&target.document, &format!("{}/{field}", target.actor_path),
                Value::Uint32(value))?;
        }
    }
    crate::shared_health::write_hp(state, target, local)?;
    let lethal = track_death && before > 0.0 && local <= 0.0 && target.hero.is_none()
        && !awaits_death_skill(state, target);
    if lethal {
        effects.extend(local_death_reactions(state, game, Some(attacker.key), target)?);
    }
    crate::hit_feedback::accumulate(state, resolver, attacker, target, skill, result.damage, before)?;
    let after = if result.damage > 0.0 {
        crate::shared_health::settle_damage(state, target, local,
            (before > 0.0 && received > 0.0).then_some(attacker.key.guid))?
    } else {
        local
    };
    if lethal && after <= 0.0 {
        start_damage_death(state, game, target)?;
    } else if track_death && before <= 0.0 && after <= 0.0
        && crate::shared_health::member(target) && !awaits_death_skill(state, target)
    {
        // A later hit in the same area attack can visit an indirectly
        // killed body before the reverse party scan. Preserve loot order
        // without granting a second kill for the earlier HP redistribution.
        crate::loot::start_monster_death(state, game, target);
    }
    Ok(after)
}

pub(crate) fn set_scripted_death_override(state: &mut BattleState, key: ActorKey) {
    let input = state.input_context.private010.as_mut().and_then(|private| private.death.as_mut());
    if let Some(input) = input
        && let Some(flags) = input.actors.get_mut(&key).and_then(|row| row.flags.as_mut())
    {
        flags.override_is_dead = true;
    }
}

pub(crate) fn only_trinket_exclusions(doc: &dd_data::darkest::Document) -> bool {
    let mut records = doc.records_keyed("additional_effect");
    let Some(record) = records.next() else { return false; };
    records.next().is_none() && record.params.len() == 2
        && record.params.iter().all(|param| {
            ["is_valid_trinket_target", "is_valid_trinket_attacker"].contains(&param.name.as_str())
                && param.values.len() == 1 && param.values[0].text.eq_ignore_ascii_case("false")
        })
}

/// The lifetime and after-turn cleanup callbacks enter death directly.
pub(crate) fn start_death_without_damage(
    state: &mut BattleState, game: &dd_data::combat::GameData, actor: &Actor,
    hp: f32,
) -> Result<(), String> {
    state.properties.set(&actor.document, &format!("{}/current_hp", actor.actor_path),
        Value::Float32 { bits: hp.to_bits(), value: f64::from(hp) })?;
    if state.steam_qualification.is_some() {
        state.set_immobilized(actor.key, false)?;
    }
    crate::loot::start_monster_death(state, game, actor);
    Ok(())
}

/// The damage callback runs the victim's reactions before the scheduler
/// removes its body. Non-damage expiry enters death without these reactions.
pub(crate) fn begin_damage_death(
    state: &mut BattleState, game: &dd_data::combat::GameData, killer: Option<ActorKey>, victim: &Actor,
) -> Result<Vec<crate::effects::Applied>, String> {
    let effects = local_death_reactions(state, game, killer, victim)?;
    start_damage_death(state, game, victim)?;
    Ok(effects)
}

pub(crate) fn start_damage_death(
    state: &mut BattleState, game: &GameData, victim: &Actor,
) -> Result<(), String> {
    dispatch_monster_death(state, game, victim)?;
    crate::loot::start_monster_death(state, game, victim);
    Ok(())
}

/// These reactions belong to the damage receiver even if sharing saves it.
pub(crate) fn local_death_reactions(
    state: &mut BattleState, game: &GameData, killer: Option<ActorKey>, victim: &Actor,
) -> Result<Vec<crate::effects::Applied>, String> {
    let mut effects = Vec::new();
    if state.steam_qualification.is_some() && !victim.definition.mechanics.boss.reactions.killed_others.is_empty() {
        // The native loop is effect-major and visits the opposing party in
        // physical order. Target eligibility is tested inside each callback.
        let others = state.actors.iter().filter(|actor| {
            actor.key.side == victim.key.side && actor.key != victim.key
        }).map(|actor| actor.key).collect::<Vec<_>>();
        for effect in &victim.definition.mechanics.boss.reactions.killed_others {
            for &target in &others {
                effects.extend(crate::effects::apply_death_reaction(state, game, &effect.name, victim.key, target)?);
            }
        }
    }
    if let Some(killer) = killer {
        effects.extend(hero_kill_heal(state, game, killer, victim)?);
    }
    Ok(effects)
}

/// Run the monster's authored healing reaction for a hero kill.
fn hero_kill_heal(
    state: &mut BattleState, game: &dd_data::combat::GameData, killer: ActorKey, victim: &Actor,
) -> Result<Option<crate::effects::Applied>, String> {
    if victim.hero.is_some() || state.steam_qualification.is_none()
        && (killer.side != Side::Heroes || !crate::farm_wave::is_crystal(state, victim))
    {
        return Ok(None);
    }
    // The native damage source resolves to an Actor and tests its Hero
    // interface. A controlled Hero still passes with an enemy-party key.
    let source = state.actors.iter().find(|actor| actor.key == killer);
    if source.is_some_and(|actor| actor.hero.is_none()) {
        return Ok(None);
    }
    let doc = game.monster_document_ref(&victim.class)?;
    let mut reactions = doc.records_keyed("skill_reaction")
        .filter_map(|row| row.param("was_killed_by_hero_effects"))
        .flat_map(|param| &param.values)
        .filter(|value| !value.text.is_empty());
    let Some(name) = reactions.next() else { return Ok(None); };
    if reactions.next().is_some() {
        return Err("无法预测: multiple monster hero-kill effects".into());
    }
    let name = name.text.as_str();
    let killer = source.cloned().ok_or("无法预测: Monster hero-kill reaction source missing from battle state")?;
    let raw = game.effect_source(name)?;
    let amount = crate::native_number::darkest(dd_data::combat::text(raw, "heal")?)?;
    let allowed = ["name", "target", "curio_result_type", "chance", "heal", "on_hit", "on_miss", "queue"];
    if raw.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        || dd_data::combat::text(raw, "target")? != "target"
        || dd_data::combat::text(raw, "curio_result_type")? != "positive"
        || crate::native_number::darkest(dd_data::combat::text(raw, "chance")?)? != 1.0
        || !crate::effects::flag(raw, "queue")? || !crate::effects::flag(raw, "on_hit")?
        || crate::effects::flag(raw, "on_miss")? || !amount.is_finite() || amount <= 0.0
    {
        return Err("无法预测: unsupported monster hero-kill effect".into());
    }
    let roll = state.rng.draw("Rules", "Monster hero-kill reaction", dd_rng_exact::trace::Call::Uniform)?
        .parse::<f32>()?;
    // The queued no-skill effect uses its supplied Rules generator for
    // the Hero trait gate, even with a zero block chance.
    crate::effects::trait_acceptance(state, game, raw, &killer, "Rules")?;
    if roll < 1.0 {
        let resolver = crate::combat_stats::Resolver::new(game)?;
        let stats = crate::combat_stats::HealingStats {
            maximum_hp: resolver.hp_reaction_maximum(state, &killer)?,
            percent: 1.0 + resolver.contextless_modifier(state, &killer, "hp_heal_received_percent")?,
            flat: 0.0,
            received_flat: resolver.contextless_modifier(state, &killer, "hp_heal_amount_received")?,
            critical_add: 0.0, critical_multiplier: 0.0,
            can_crit: true,
            source: "effect".into(),
        };
        let healed = crate::healing::apply_amount_with_stream(
            state, &game.rules, &killer, stats, amount, "Rules", name,
        )?;
        if healed.recovery_unavailable {
            crate::death_door::recover(state, game, &killer)?;
        }
        crate::hp_reaction011::cleanup_actor(state, game, &killer)?;
        if let Some(critical_roll) = healed.critical_stress_roll {
            crate::effects::self_stress_heal_without_skill(
                state, game, killer.key, "crit_heal_stress_heal", critical_roll,
            )?;
        }
    }
    Ok(Some(crate::effects::Applied {
        name: name.into(), target: killer.key, cached_roll: roll, threshold: 1.0,
        accepted: roll < 1.0, stress_before: None, stress_after: None, buff: None,
    }))
}

pub(crate) fn append_effect_deaths(state: &mut BattleState, game: &dd_data::combat::GameData, dead: &mut Vec<ActorKey>) -> Result<(), String> {
    let mut cleared = Vec::new();
    for key in std::mem::take(&mut state.input_context.monster_effect_deaths) {
        let Some(actor) = state.actors.iter().find(|actor| actor.key == key) else { continue; };
        if !dead.contains(&key) && is_dead_for_death_reaction(state, actor)? {
            if actor.is_corpse() {
                if !cleared.contains(&key) { cleared.push(key); }
            } else {
                dead.push(key);
            }
        }
    }
    if !cleared.is_empty() {
        crate::lifecycle::remove_cleared_corpses(state, game, &cleared)?;
    }
    Ok(())
}

pub(crate) fn remove_result_linked_deaths(state: &mut BattleState) -> Result<(), String> {
    if state.input_context.linked_deaths.is_empty() {
        return Ok(());
    }
    let mut rows = crate::reinforcements::enemy_rows(state)?;
    let mut removed = false;
    for index in (0..rows.len()).rev() {
        let actor = &rows[index].0;
        if !state.input_context.linked_deaths.contains(&actor.key) {
            continue;
        }
        if actor.hero.is_some() || crate::captor011::releases_attached_on_death(actor) {
            return Err("无法预测: result death with a controlled or captive-linked actor".into());
        }
        crate::reinforcements::remove_summon_body(state, &mut rows, index);
        removed = true;
    }
    if removed {
        crate::reinforcements::store_enemies(state, rows)?;
        crate::initiative::save_queue_side(state, Side::Monsters)?;
    }
    Ok(())
}

pub(crate) fn mark_linked_deaths(state: &mut BattleState, victim: &Actor) {
    let family = crate::monster_ai::base_class_hash(state, victim);
    let linked = state.actors.iter().filter(|actor| {
        actor.key.side == Side::Monsters && actor.hero.is_none() && actor.key != victim.key
            && actor.definition.mechanics.life_link.as_deref()
                .is_some_and(|master| dd_data::dson013::hash(master) == family)
    });
    let input = state.input_context.private010.as_mut().and_then(|private| private.death.as_mut());
    if let Some(input) = input {
        for actor in linked.clone() {
            if let Some(flags) = input.actors.get_mut(&actor.key).and_then(|row| row.flags.as_mut()) {
                flags.life_link_dead = true;
            }
        }
    }
    state.input_context.linked_deaths.extend(linked.map(|actor| actor.key));
}

pub(crate) fn dispatch_monster_death(
    state: &mut BattleState, game: &dd_data::combat::GameData, victim: &Actor,
) -> Result<(), String> {
    if !state.input_context.steam_boss_rules {
        return Ok(());
    }
    mark_linked_deaths(state, victim);
    crate::farm_wave::record_death(state, victim)?;
    // A dying captor releases an attached prisoner during the Monster
    // death event. The release callback consumes its Rules draw here,
    // before the attack settlement can try critical or killing-blow relief.
    if crate::captor011::releases_attached_on_death(victim) {
        crate::captor011::release_on_death(state, game, victim)?;
    }
    Ok(())
}
