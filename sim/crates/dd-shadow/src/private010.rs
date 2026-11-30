//! Same-point private BEFORE input only. Endpoint files never enter prediction.
use crate::{battle_state::{ActorKey,BattleState,Side},capture004::Capture};
use serde_json::{Value,json};
use sha2::{Digest,Sha256};
use std::{collections::BTreeMap,fs,path::Path};

#[derive(Debug,Clone,Default,PartialEq,Eq)]
pub(crate) struct Fields {pub source:Option<u32>,pub target:Option<u32>,pub selected:Option<u32>,pub previous:Option<u32>}
#[derive(Debug,Clone,Default,PartialEq,Eq)]
pub(crate) struct State {
    pub actors:BTreeMap<ActorKey,Fields>,
    pub slots:BTreeMap<ActorKey,BTreeMap<String,u32>>,
    pub clear_corpses: Option<BTreeMap<ActorKey, ClearCorpseMember>>,
    pub cache_updates_known:bool,
    pub death:Option<crate::monster_life::Context>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClearCorpseMember {
    pub class: String,
    pub hp_bits: u32,
}

// Only the original, living, uninhibited, non-corpse branch. Missing or
// unsupported input leaves this operation unavailable for the entire group.
fn clear_corpse_members(
    state: &BattleState, private: &Value,
) -> Option<BTreeMap<ActorKey, ClearCorpseMember>> {
    let block = private.get("corpse_before322")?;
    let movement = private.get("movement_before011")?;
    if block["schema"] != 1 || movement["schema"] != 1 { return None }
    let rows = block["monsters"].as_array()?;
    let moves = movement["actors"].as_array()?;
    let classes = state.qualification.as_ref()?.input().target_classes.as_ref()?;
    let party = state.source_runtime.parties.get(1)?;
    if rows.is_empty() || rows.len() != party.slots.len()
        || moves.iter().filter(|row| row["side"] == 1).count() != rows.len() { return None }
    let mut members = BTreeMap::new();
    for (index, (row, slot)) in rows.iter().zip(&party.slots).enumerate() {
        let native = slot.as_ref()?;
        let key = ActorKey { side: Side::Monsters, guid: native.guid };
        let actor = state.actors.iter().find(|actor| actor.key == key)?;
        let movement = moves.iter().find(|m| m["side"] == 1 && m["guid"] == native.guid)?;
        let class = classes.get(&key)?;
        let types = row["enemy_types"].as_array()?;
        if row["index"] != index || row["guid"] != native.guid || row["address"] != native.address
            || movement["index"] != index || movement["address"] != native.address
            || row["class_address"] != class.address() || class.is_corpse()
            || row["class_base"].as_str()? != class.base_id().ok()? || class.id().ok()? != actor.class
            || row["class_id"].as_str()? != actor.class || row["hp_bits"] != native.hp.bits
            || native.hp.value <= 0.0 || row["hero_or_networked_raw"] != 0
            || row["nonliving_raw"] != 0 || row["dead_override_raw"] != 0
            || row["class_hp_gate_raw"] != 1 || row["effect_inhibited_raw"] != 0
            || types.len() > 16 { return None }
        for kind in types {
            let name = kind["name"].as_str()?;
            if name.is_empty() || name.len() > 63 || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') { return None }
            let hash = dd_data::dson013::hash(name);
            if kind["hash"] != hash || hash == dd_data::dson013::hash("corpse") { return None }
        }
        if members.insert(key, ClearCorpseMember { class: actor.class.clone(), hp_bits: native.hp.bits }).is_some() { return None }
    }
    Some(members)
}

fn word(v:&Value)->Result<u32,String>{v.as_u64().and_then(|n|n.try_into().ok()).ok_or("无法预测: private010 u32 type".into())}
fn hash(b:&[u8])->String{format!("{:x}",Sha256::digest(b))}
pub fn attach(capture:&mut Capture,probe:&Path)->Result<(),String>{
    let pid=capture.provenance["parent_pid"].as_u64().ok_or("private010 PID absent")?;
    let qname=format!("clone-qualification-{pid}.json");let qraw=fs::read(probe.join(&qname)).map_err(|e|e.to_string())?;
    if capture.provenance["source_sha256"][&qname]!=hash(&qraw){return Err("无法预测: private010 Q7 origin differs".into())}
    let q:Value=serde_json::from_slice(&qraw).map_err(|e|e.to_string())?;
    let mut state=State::default();
    for a in capture.state.actors.iter(){state.actors.insert(a.key,Fields::default());}
    for h in q["heroes"].as_array().ok_or("private010 Q7 Hero array absent")? {
        let key=ActorKey{side:Side::Heroes,guid:word(&h["guid"])?};let mut slots=BTreeMap::new();
        for (i,s) in h["skills"].as_array().ok_or("private010 Q7 skills absent")?.iter().take(4).enumerate(){
            let id=s["id"].as_str().ok_or("private010 skill ID absent")?;
            if slots.insert(id.into(),i as u32).is_some(){return Err("无法预测: duplicate private010 equipped skill".into())}
        }
        state.slots.insert(key,slots);
    }
    let name=format!("clone-private-{pid}.json");let path=probe.join(&name);
    if path.exists(){
        let raw=fs::read(&path).map_err(|e|e.to_string())?;let p:Value=serde_json::from_slice(&raw).map_err(|e|e.to_string())?;
        let manifest:Value=serde_json::from_slice(&fs::read(probe.join("probe-manifest.json")).map_err(|e|e.to_string())?).map_err(|e|e.to_string())?;
        if manifest["reports"].as_array().ok_or("private010 report manifest absent")?.iter().filter(|r|r["kind"]=="clone-private"&&r["extension"]=="json"&&r["status"]=="copied").count()!=1 {
            return Err("无法预测: private010 native report was not archived".into())
        }
        let history=capture.native_history.as_ref().ok_or("private010 requires H2")?;
        let birth=format!("{:016x}",history.process_birth);let input=&capture.state.source_runtime;
        let root=format!("0x{:x}",input.root);
        let owned=capture.provenance["development_support_binding"]["owned_id"].as_str().unwrap_or_default();
        if !owned.starts_with("t010-")||p["schema"]!=1||p["task"]!="010"||p["kind"]!="before"||
            p["parent_pid"]!=pid||p["source_pid"]!=pid||p["parent_birth"]!=birth||p["source_birth"]!=birth||p["root"]!=root||
            p["probe_sequence"]!=capture.provenance["original_probe_sequence"]||p["phase"]!=input.phase||p["round"]!=input.round||p["cursor"]!=input.cursor||
            p["captured"]!=true||p["observer_invariants_unchanged"]!=true||p["error"]!=0||p["exception"]!=0||
            p["runtime_sha256"]!=capture.provenance["source_sha256"][format!("clone-input-{pid}.bin")]||
            p["dson_sha256"]!=capture.provenance["source_sha256"][format!("clone-state-before-{pid}.dson")]||
            word(&p["rules_seed_after"])?!=input.rules_seed||word(&p["battle_seed_after"])?!=input.battle_seed {
            return Err("无法预测: private010 BEFORE identity/hash/boundary mismatch".into())
        }
        let rows=p["actor_context_fields"].as_array().ok_or("private010 actors absent")?;let mut seen=BTreeMap::new();
        for r in rows {
            let side=word(&r["side"])?;let index=word(&r["index"])? as usize;
            let native=input.parties.get(side as usize).and_then(|p|p.slots.get(index)).and_then(|a|a.as_ref()).ok_or("private010 actor slot absent")?;
            let key=ActorKey{side:if side==0{Side::Heroes}else if side==1{Side::Monsters}else{return Err("private010 side invalid".into())},guid:word(&r["guid"])?};
            if native.guid!=key.guid||seen.insert(key,()).is_some(){return Err("无法预测: private010 actor identity differs".into())}
            let flags=capture.state.death_stages.as_ref().ok_or("private010 requires D1")?.get(key)?;
            if word(&r["first_8a0"])?!=u32::from(flags.first)||word(&r["second_8a1"])?!=u32::from(flags.second){return Err("private010/D1 flags differ".into())}
            state.actors.insert(key,Fields{source:Some(word(&r["actor_1010"])?),target:Some(word(&r["actor_1014"])?),
                selected:if side==0{Some(word(&r["hero_13a8"])?)}else{None},previous:if side==0{Some(word(&r["hero_13b0"])?)}else{None}});
        }
        if seen.len()!=state.actors.len(){return Err("无法预测: private010 actor coverage incomplete".into())}
        let expected:Vec<_>=history.skill_uses.as_ref().ok_or("private010 requires complete H2")?.iter().map(|u|json!({
            "hero":u32::from(u.actor.side==Side::Heroes),"guid":u.actor.guid,"skill":u.skill_hash,"round":u.round,"cursor":u.cursor,"invalidating":u32::from(u.invalidating)})).collect();
        let rules_hex=input.rules_object.iter().map(|b|format!("{b:02x}")).collect::<String>();
        if p["skill_uses"]!=json!(expected)||p["rules_object_after_hex"]!=rules_hex||
            capture.state.input_context.last_combat_actout.is_none_or(|n|p["previous_hero_actout"]!=n){
            return Err("无法预测: private010/H2/actout raw input differs".into())
        }
        if let Some(raw)=p.get("monster_death010"){state.death=Some(crate::monster_life::before(&capture.state,raw)?);}
        state.clear_corpses = clear_corpse_members(&capture.state, &p);
        state.cache_updates_known=true;
        capture.provenance["source_sha256"][&name]=hash(&raw).into();
    }
    capture.state=capture.state.qualification.as_ref().ok_or("private010 qualification absent")?.with_private_before(&capture.state,state)?;
    Ok(())
}
/// Route-only evidence captured on the original profile-0 parent. Archived
/// calibration points use the existing owned-010 importer instead.
pub fn attach_route_death(capture: &mut Capture, probe: &Path) -> Result<(), String> {
    let pid = capture.provenance["parent_pid"].as_u64().ok_or("route death PID absent")?;
    let name = format!("clone-route-death-{pid}.json");
    if capture.provenance.get("development_support_binding").is_some()
        && probe.join(format!("clone-private-{pid}.json")).is_file()
    {
        return attach(capture, probe);
    }
    let path = probe.join(&name);
    if !path.exists() {
        return Ok(());
    }
    if capture.provenance.get("development_support_binding").is_some()
        || fs::metadata(&path).map_err(|e| e.to_string())?.len() > 32768
    {
        return Err("无法预测: route death scope or size differs".into());
    }
    let raw = fs::read(path).map_err(|e| e.to_string())?;
    let evidence: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(probe.join("probe-manifest.json")).map_err(|e| e.to_string())?,
    ).map_err(|e| e.to_string())?;
    let history = capture.native_history.as_ref().ok_or("route death requires H2")?;
    let birth = format!("{:016x}", history.process_birth);
    let hashes = &capture.provenance["source_sha256"];
    let sequence = &capture.provenance["original_probe_sequence"];
    if evidence["schema"] != 1 || evidence["parent_pid"] != pid
        || evidence["process_birth"] != birth || evidence["probe_sequence"] != *sequence
        || manifest["parent_pid"] != pid || manifest["process_birth"] != birth
        || manifest["probe_sequence"] != *sequence
        || evidence["runtime_sha256"] != hashes[format!("clone-input-{pid}.bin")]
        || evidence["dson_sha256"] != hashes[format!("clone-state-before-{pid}.dson")]
        || manifest["reports"].as_array().is_none_or(|reports| {
            reports.iter().filter(|r| r["kind"] == "clone-route-death"
                && r["extension"] == "json" && r["status"] == "copied").count() != 1
        })
        || evidence["monster_death010"]["schema"] != 3
    {
        return Err("无法预测: route death input identity or seal differs".into());
    }
    let death = Some(crate::monster_life::before(&capture.state, &evidence["monster_death010"])?);
    let private = State { death, ..State::default() };
    capture.state = capture.state.qualification.as_ref().ok_or("route death qualification absent")?
        .with_private_before(&capture.state, private)?;
    capture.provenance["source_sha256"][&name] = hash(&raw).into();
    Ok(())
}

pub(crate) fn selected(state:&mut BattleState,actor:ActorKey,skill:&str){
    if let Some(input)=&mut state.input_context.private010 {
        // Cache refresh ordering is not yet implemented. Explicitly unknown,
        // never copied from an endpoint or treated as an unchanged cache.
        input.cache_updates_known=false;
        if actor.side==Side::Heroes {
            let index=input.slots.get(&actor).and_then(|s|s.get(skill)).copied();
            if let Some(fields)=input.actors.get_mut(&actor){fields.selected=index;fields.previous=index;}
        }
    }
}
pub(crate) fn cleared_selection(state:&mut BattleState,actor:ActorKey){
    if let Some(input)=&mut state.input_context.private010 {
        input.cache_updates_known=false;
        // Hero::SelectCombatAbility(-1) writes the selected slot only;
        // its last nonnegative ability slot remains unchanged.
        if let Some(fields)=input.actors.get_mut(&actor){fields.selected=Some(u32::MAX);}
    }
}
pub(crate) fn describe(state:&BattleState)->Value{
    let input=state.input_context.private010.as_ref();
    json!(state.actors.iter().map(|actor|{
        let fields=input.and_then(|i|i.actors.get(&actor.key));let cached=input.is_some_and(|i|i.cache_updates_known);
        json!({"actor":actor.key,"actor_1010":fields.and_then(|f|cached.then_some(f.source).flatten()),
            "actor_1014":fields.and_then(|f|cached.then_some(f.target).flatten()),
            "hero_13a8":fields.and_then(|f|f.selected),"hero_13b0":fields.and_then(|f|f.previous)})
    }).collect::<Vec<_>>())
}
pub(crate) fn missing(state:&BattleState)->Vec<&'static str>{
    let mut missing=vec![];let input=state.input_context.private010.as_ref();
    // DECISIONS3.12: UI caches are reported separately. Their current
    // exclusion is an evidence-based scope decision, not an irrelevance proof.
    if state.actors.iter().filter(|a|a.key.side==Side::Heroes).any(|a|input.and_then(|s|s.actors.get(&a.key)).is_none_or(|f|f.selected.is_none()||f.previous.is_none())) {
        missing.push("Hero13a8/13b0 missing original before values");
    }
    missing
}
