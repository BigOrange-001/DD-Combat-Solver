//! Original DistrictLightBuff queries, from the same BEFORE town commitment.
//! ea20b0 initializes built=false; ea2630 saves its byte at20. ea6e30 answers
//! LootDarknessBuffQuery from the active district's own darkness map. No actor
//! afterstate or fitted probability supplies this immutable input.
use crate::{native_dson::Document, capture004::utf16_hex};
use dd_data::{combat::GameData, lighting::{Darkness,Lighting}};
use serde_json::Value;
use sha2::{Digest,Sha256};
use std::{collections::{BTreeMap, BTreeSet},fs,path::Path,sync::Arc};

#[derive(Debug,Clone)]
pub struct Definition { pub id:String, pub darkness:Darkness, pub loot:Value }
#[derive(Debug,Clone,Default)]
pub struct Context {
    pub active: Option<Arc<Definition>>,
    pub(crate) stack_bonuses: Option<Vec<String>>,
}

fn active_stack_bonuses(game: &GameData, town: &Document) -> Result<Vec<String>, String> {
    let definitions = game.overlay.cached("district-stack-bonus-definitions", &[], || {
        let mut definitions = BTreeMap::<String, BTreeSet<String>>::new();
        for path in game.overlay.paths.keys().filter(|path| source_path(path)) {
            for bytes in game.overlay.read_town_versions(path)? {
                let file: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
                for building in file["buildings"].as_array().ok_or("missing district buildings")? {
                    let id = building["name"].as_str().ok_or("missing district name")?;
                    let mut bonuses = BTreeSet::new();
                    for buff in building["buff_list"].as_array().ok_or("missing district Buff list")? {
                        if buff["type"] == "DistrictStackingBuffData" {
                            bonuses.insert(buff["extra_stack_limit_id"].as_str()
                                .ok_or("missing district stack bonus id")?.to_owned());
                        }
                    }
                    if definitions.get(id).is_some_and(|prior| *prior != bonuses) {
                        return Err(format!("conflicting district stack bonuses: {id}"));
                    }
                    definitions.insert(id.to_owned(), bonuses);
                }
            }
        }
        Ok(definitions)
    })?;
    let mut active = Vec::new();
    for (id, bonuses) in definitions.iter().filter(|(_, bonuses)| !bonuses.is_empty()) {
        let path = format!("/base_root/districts/buildings/{id}");
        if town.fields.iter().any(|field| field.path == path) {
            match town.byte(&format!("{path}/built"))? {
                0 => {}
                1 => active.extend(bonuses.iter().cloned()),
                _ => return Err("non-boolean district built flag".into()),
            }
        }
    }
    Ok(active)
}

pub(crate) fn source_path(path:&str)->bool {
    path.starts_with("campaign/town/districts/")&&path.ends_with(".json")
}
pub(crate) fn definitions(game:&GameData)->Result<Arc<Vec<Definition>>,String>{
    game.overlay.cached("shadow011:district-light",&[],||{
        let mut found=BTreeMap::<String,Value>::new();
        if !game.overlay.config.packages.iter().any(|p|p=="districts"){return Ok(vec![])}
        for path in game.overlay.paths.keys().filter(|p|source_path(p)) {
            for bytes in game.overlay.read_town_versions(path)? {
                let file:Value=serde_json::from_slice(&bytes).map_err(|e|e.to_string())?;
                if file.get("enabled").is_some_and(|v|v!=true){return Err("无法预测: disabled district definition in active layer".into())}
                for building in file["buildings"].as_array().ok_or("missing district buildings")? {
                    let id=building["name"].as_str().ok_or("missing district name")?;
                    for buff in building["buff_list"].as_array().ok_or("missing district Buff list")? {
                        if buff["type"]!="DistrictLightBuffData"{continue}
                        let keys=buff.as_object().ok_or("invalid district light definition")?;
                        if keys.keys().any(|k|!["type","name","darkness","loot_darkness_bonus"].contains(&k.as_str()))
                            ||buff["name"]!="darkness" {
                            return Err("无法预测: unknown district light fields".into())
                        }
                        if let Some(old)=found.insert(id.into(),buff.clone()) {
                            if old!=*buff{return Err("无法预测: conflicting district light definitions".into())}
                        }
                    }
                }
            }
        }
        found.into_iter().map(|(id,value)|{
            let darkness:Darkness=serde_json::from_value(value["darkness"].clone()).map_err(|e|e.to_string())?;
            Lighting{torch:100,table:darkness.clone()}.validate()?;
            let loot=value["loot_darkness_bonus"].clone();validate_loot(&loot)?;
            Ok(Definition{id,darkness,loot})
        }).collect()
    })
}
fn validate_loot(value:&Value)->Result<(),String>{
    let mut names=std::collections::BTreeSet::new();
    for row in value.as_array().ok_or("missing district darkness bonus")? {
        let key=row["key"].as_str().ok_or("missing district darkness key")?;
        if !names.insert(key)||!["battle","chest"].contains(&key){return Err("无法预测: unknown/duplicate district loot key".into())}
        let mut previous=None;
        for entry in row["data"].as_array().ok_or("invalid district darkness records")? {
            let threshold=entry["darkness"].as_f64().ok_or("invalid district darkness threshold")?;
            let chance=entry["chance"].as_f64().ok_or("invalid district darkness chance")?;
            if !threshold.is_finite()||!(0.0..=100.0).contains(&threshold)||previous.is_some_and(|p|threshold<=p)
                ||!chance.is_finite()||!(0.0..=1.0).contains(&chance) {
                return Err("无法预测: malformed district darkness probability map".into())
            }
            previous=Some(threshold);
            if entry["codes"].as_array().is_none_or(|rows|rows.is_empty()||rows.iter().any(|v|v.as_str().is_none_or(|s|s.is_empty()||!s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_')))) {
                return Err("无法预测: invalid district darkness loot code".into())
            }
        }
        if previous.is_none(){return Err("empty district darkness map".into())}
    }
    if !names.contains("battle"){return Err("missing district battle darkness map".into())}
    Ok(())
}

impl Context {
    pub(crate) fn load(game:&GameData,effects:&Value,relative_upgrades:&str,upgrades:&Path)->Result<(Self,Value),String>{
        if !game.overlay.config.packages.iter().any(|p|p=="districts") {
            return Ok((Self::default(),serde_json::json!({"districts_active":false})))
        }
        let relative=relative_upgrades.strip_suffix("persist.upgrades.json").ok_or("invalid original support path")?.to_owned()+"persist.town.json";
        let snapshots=effects["save_snapshots"].as_array().ok_or("missing original town support inventory")?;
        let mut expected:Option<(String,u64)>=None;let mut present=None;
        for snapshot in snapshots {
            let rows=snapshot.as_array().ok_or("invalid original town inventory")?;
            let matches=rows.iter().filter_map(|row|{
                let path=utf16_hex(row["relative_utf16_hex"].as_str()?).ok()?;
                (path==relative).then_some(row)
            }).collect::<Vec<_>>();
            if matches.len()>1{return Err("无法预测: duplicate original town support path".into())}
            let found=!matches.is_empty();
            if present.is_some_and(|old|old!=found){return Err("无法预测: original town support appeared/disappeared".into())}
            present=Some(found);
            if let Some(row)=matches.first(){
                let sha=row["sha256"].as_str().ok_or("missing original town hash")?.to_owned();
                let size=row["bytes"].as_u64().ok_or("missing original town byte count")?;
                if sha.len()!=64||!sha.bytes().all(|b|b.is_ascii_hexdigit()&&!b.is_ascii_uppercase())||!(64..=5_000_000).contains(&size) {
                    return Err("无法预测: invalid original town support commitment".into())
                }
                if expected.as_ref().is_some_and(|old|old!=&(sha.clone(),size)){return Err("无法预测: town differs from original BEFORE commitment".into())}
                expected=Some((sha,size));
            }
        }
        if snapshots.len()<2{return Err("missing original complete town inventories".into())}
        let Some((sha,size))=expected else {
            // Original ea20b0, before any optional SaveData load. This is a
            // complete native file-absence proof, not an uncaptured field.
            return Ok((Self { stack_bonuses: Some(Vec::new()), ..Self::default() },serde_json::json!({"relative_path":relative,"native_complete_inventory_absent":true,"original_constructor_built":false})))
        };
        let sidecar=upgrades.with_file_name("town.source");
        let path=if sidecar.is_file(){sidecar}else{upgrades.with_file_name("persist.town.json")};
        let raw=fs::read(&path).map_err(|_|"无法预测: same-BEFORE town support bytes unavailable".to_string())?;
        if raw.len() as u64!=size||format!("{:x}",Sha256::digest(&raw))!=sha{return Err("无法预测: town support does not match original BEFORE hash".into())}
        let decoded = Self::from_before_save(game, &raw)?;
        let proof=serde_json::json!({"relative_path":relative,"sha256":sha,"bytes":size,"same_original_before_hash":true,
            "support_path":path,"active_light_district":decoded.active.as_ref().map(|d|&d.id),"original_afterstate_fields_used":false});
        Ok((decoded,proof))
    }

    pub(crate) fn from_before_save(game: &GameData, raw: &[u8]) -> Result<Self, String> {
        if !game.overlay.config.packages.iter().any(|p|p=="districts") {
            return Ok(Self::default());
        }
        let town=Document::parse_town_support(raw)?;let mut active=None;
        for definition in definitions(game)?.iter(){
            let prefix=format!("/base_root/districts/buildings/{}",definition.id);
            if !town.fields.iter().any(|f|f.path==prefix){continue}
            let built=town.byte(&format!("{prefix}/built"))?;
            if built>1{return Err("无法预测: non-boolean original district built flag".into())}
            if built==1 {
                if active.is_some(){return Err("无法预测: competing district light queries".into())}
                active=Some(Arc::new(definition.clone()));
            }
        }
        Ok(Self { active, stack_bonuses: active_stack_bonuses(game, &town).ok() })
    }
}

pub(crate) fn table<'a>(
    state: &'a crate::battle_state::BattleState,
    game: &GameData,
    default: &'a std::sync::OnceLock<Result<Darkness, String>>,
) -> Result<std::borrow::Cow<'a, Darkness>, String> {
    use std::borrow::Cow;
    let raid_override = raid_rules_override(state);
    if state.steam_qualification.is_some() && let Some(id) = raid_override
        && let Some(darkness) = game.raid_darkness_override(id)?
    {
        return Ok(Cow::Owned(darkness));
    }
    if state.steam_qualification.is_none() && (state.input_context.bloodlight_torch.is_some()
        || state.input_context.stop_at_settlement && raid_override == Some("cc"))
    {
        return Ok(Cow::Owned(game.bloodlight()?.darkness));
    }
    if let Some(active) = &state.district_light011.active {
        return Ok(Cow::Borrowed(&active.darkness));
    }
    // Only immutable prepared data has a generation-scoped resolver. Select
    // the actual band from the live fractional torch level on every query.
    if game.overlay.prepared_valid004() {
        default.get_or_init(|| game.lighting(100).map(|light| light.table))
            .as_ref().map(Cow::Borrowed).map_err(Clone::clone)
    } else {
        Ok(Cow::Owned(game.lighting(100)?.table))
    }
}

pub(crate) fn raid_rules_override(state: &crate::battle_state::BattleState) -> Option<&str> {
    match state.properties.value("persist.raid.json", "/base_root/raid_instance/raid_rules_override") {
        Ok(crate::native_schema::Value::String(id)) if !id.is_empty() => Some(id),
        _ => None,
    }
}
