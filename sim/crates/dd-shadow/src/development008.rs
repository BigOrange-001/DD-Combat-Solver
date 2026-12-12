//! Read-only development reporting; no additional battle rule or RNG draw.
use crate::battle_state::BattleState;
use serde_json::{Value,json};
use std::collections::BTreeMap;

// The engine uses names to index the captured definition/history library;
// H2 and the unchanged native comparator use uint32 hash keys. Preserve
// counts (including zero), and refuse a collision instead of dropping a row.
fn native_trait_map(map:&BTreeMap<String,u32>)->Result<BTreeMap<String,u32>,String>{
    let mut native=BTreeMap::new();
    for (id,count) in map {
        let key=dd_data::dson013::hash(id).to_string();
        if native.insert(key,*count).is_some(){
            return Err("无法预测: native trait history hash collision".into());
        }
    }
    Ok(native)
}
fn native_trait_history(history:&crate::trait_history::State)->Result<Value,String>{
    let mut heroes=Vec::with_capacity(history.heroes.len());
    for hero in history.heroes.iter() {
        let mut row=serde_json::to_value(hero).map_err(|e|e.to_string())?;
        row["afflictions"]=json!(native_trait_map(&hero.afflictions)?);
        row["virtues"]=json!(native_trait_map(&hero.virtues)?);
        heroes.push(row);
    }
    Ok(json!({"heroes":heroes,"unobserved_count_upper_bound":history.unobserved_count_upper_bound}))
}

pub fn private_state(state: &BattleState) -> Value {
    let input=&state.input_context;
    let mut missing=crate::private010::missing(state);
    if input.hero_skill_uses.as_ref().is_none_or(|uses|uses.iter().any(|u|u.actor.is_none()||u.skill_hash.is_none()||u.cursor.is_none())) {
        missing.push("H2 skill-use actor/skill/cursor identities");
    }
    let trait_history=match input.trait_history.as_ref().map(native_trait_history).transpose(){
        Ok(value)=>value,
        Err(_)=>{missing.push("native trait history hash collision/unrepresentable keys");None}
    };
    json!({
        "retained_skills":input.retained_skills.iter().map(|(actor,skill)|json!({"actor":actor,"skill":skill})).collect::<Vec<_>>(),
        "known_empty_selections":input.known_empty_selections,
        "hero_skill_uses":input.hero_skill_uses.as_ref().map(|uses|uses.iter().map(|u|json!({"round":u.round,"invalidating":u.invalidating})).collect::<Vec<_>>()),
        "native_skill_uses":input.hero_skill_uses.as_ref().map(|uses|uses.iter().map(|u|json!({"actor":u.actor,"skill_hash":u.skill_hash,"cursor":u.cursor,"round":u.round,"invalidating":u.invalidating})).collect::<Vec<_>>()),
        "last_combat_actout":input.last_combat_actout,
        "pending_virtue":input.pending_virtue.is_some(),
        "trait_history":trait_history,
        "death_stages":state.death_stages,
        "actor_context_fields":crate::private010::describe(state),
        "monster_death010":crate::monster_life::describe(state),
        "ui_cache_tier":{
            "fields":["Actor1010","Actor1014"],
            "modeled":input.private010.as_ref().is_some_and(|p|p.cache_updates_known),
            "scope":"DECISIONS3.12 evidence-based separate UI-cache tier; influence not disproved",
            "blocks_full_match":false},
        "unrepresented_native_fields":missing
    })
}
