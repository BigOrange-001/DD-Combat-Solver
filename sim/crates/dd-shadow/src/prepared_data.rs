//! All shadow-specific source tables are prepared once at the load boundary.
use dd_data::combat::GameData;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
pub fn roster(game: &GameData) -> Result<Arc<Value>, String> {
    game.overlay.cached("shadow004:roster", &[], || {
        serde_json::from_slice(
            &game
                .overlay
                .read_opening("campaign/roster/roster.variables.json")?,
        )
        .map_err(|e| e.to_string())
    })
}
pub fn plots(game: &GameData) -> Result<Arc<Vec<Value>>, String> {
    game.overlay.cached("shadow004:plots", &[], || {
        let mut libraries = Vec::new();
        for path in game.overlay.paths.keys().filter(|path| dd_data::overlay::plot_quest_path(path)) {
            for bytes in game.overlay.read_map_versions(path)? {
                libraries.push(serde_json::from_slice(&bytes).map_err(|error| error.to_string())?);
            }
        }
        Ok(libraries)
    })
}
pub fn mash(game: &GameData, path: &str) -> Result<Arc<dd_data::darkest::Document>, String> {
    game.overlay
        .cached(&format!("shadow004:mash:{path}"), &[], || {
            dd_data::library::read_document(&game.overlay, path)
        })
}
pub fn monster(game: &GameData, class: &str) -> Result<Arc<dd_data::combat::Blueprint>, String> {
    let table = game.overlay.cached("shadow004:monsters", &[], || {
        Ok(game
            .monster_ids()
            .map(|id| (id.clone(), game.monster(id).map(Arc::new)))
            .collect::<BTreeMap<_, _>>())
    })?;
    table
        .get(class)
        .ok_or_else(|| format!("missing monster {class}"))?
        .clone()
}
pub fn monster_modes(
    game: &GameData,
    class: &str,
) -> Result<Arc<Vec<dd_data::darkest::Record>>, String> {
    let table = game.overlay.cached("shadow004:monster_modes", &[], || {
        Ok(game
            .monster_ids()
            .map(|id| {
                (
                    id.clone(),
                    game.monster_document(id).map(|doc| {
                        Arc::new(doc.records_keyed("mode").cloned().collect::<Vec<_>>())
                    }),
                )
            })
            .collect::<BTreeMap<_, _>>())
    })?;
    table
        .get(class)
        .ok_or_else(|| format!("无法预测: Monster mode source missing {class}"))?
        .clone()
}
pub fn prepare(game: &GameData) -> Result<(), String> {
    crate::district_light011::definitions(game)?;
    crate::combat_config::Config::registered()?;
    game.overlay.json("shared/rules.json")?;
    crate::combat_stats::Resolver::new(game)?;
    crate::legal_actions::prepare(game)?;
    roster(game)?;
    plots(game)?;
    crate::town_goals::prepare(game)?;
    dd_data::library::json_library_arc(
        &game.overlay,
        "shared/trait/",
        "trait_library.json",
        "traits",
    )?;
    crate::trait_turns::prepare(game)?;
    crate::loot::Library::load(game)?;
    crate::loot::hero_battle_codes(game)?;
    crate::loot_inventory::records(
        game,
        ".inventory.system_configs.darkest",
        "inventory_system_config",
    )?;
    crate::loot_inventory::records(game, ".inventory.items.darkest", "inventory_item")?;
    for path in game.overlay.combat_files("dungeons/", ".mash.darkest") {
        mash(game, &path)?;
        source_hash(game, &path)?;
    }
    if let Some(id) = game.monster_ids().next() {
        let _ = monster(game, id);
        let _ = monster_modes(game, id);
    }
    deathblow_skill_table(game)?;
    deathdoor_classes(game)?;
    crate::native_localization::prepare(game)?;
    if game.overlay.config.packages.iter().any(|package| package == "crimson_court") {
        game.actor_dot("egg")?;
    }
    for effect in game.effects.records_keyed("effect").filter(|row| row.param("actor_dot").is_some()) {
        if let Ok(id) = dd_data::combat::text(effect, "actor_dot") {
            // The cache retains a definition error for the affected effect.
            // Unsupported clocks in one mod must not prevent other actions.
            let _ = game.actor_dot(id);
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct DeathdoorClass {
    pub buffs: Vec<String>,
    pub enter_effects: Vec<String>,
    pub cooldown: u32,
}
type DeathdoorClasses = BTreeMap<String, Result<Arc<DeathdoorClass>, String>>;
fn deathdoor_classes(game: &GameData) -> Result<Arc<DeathdoorClasses>, String> {
    game.overlay.cached("shadow004:deathdoor_classes", &[], || {
        Ok(game
            .hero_ids()
            .map(|id| {
                let parsed = (|| {
                    let doc = game.hero_document(id)?;
                    let rows = doc.records_keyed("deaths_door").collect::<Vec<_>>();
                    if rows.len() != 1 {
                        return Err("无法预测: ambiguous Death-door class data".into());
                    }
                    let row = rows[0];
                    let buffs = row
                        .param("buffs")
                        .ok_or("无法预测: Death-door Buff list absent")?
                        .values
                        .iter()
                        .map(|v| v.text.clone())
                        .collect();
                    let enter_effects = row
                        .param("enter_effects")
                        .map(|p| p.values.iter().map(|v| v.text.clone()).collect())
                        .unwrap_or_default();
                    let cooldown = match row.param("enter_effect_round_cooldown") {
                        Some(_) => dd_data::combat::text(row, "enter_effect_round_cooldown")?
                            .parse::<u32>()
                            .map_err(|e| format!("无法预测: Death-door cooldown: {e}"))?,
                        None => {
                            crate::combat_config::Config::registered()?
                                .deathdoor_entry_policy
                                .enter_effect_round_cooldown_default
                        }
                    };
                    Ok(Arc::new(DeathdoorClass {
                        buffs,
                        enter_effects,
                        cooldown,
                    }))
                })();
                (id.clone(), parsed)
            })
            .collect())
    })
}
pub(crate) fn deathdoor_class(game: &GameData, class: &str) -> Result<Arc<DeathdoorClass>, String> {
    deathdoor_classes(game)?
        .get(class)
        .ok_or("无法预测: Death-door Hero class absent")?
        .clone()
}

/// Native Skill4b3363 clears43f;471190 optionally parses
/// .ignore_deathsdoor. Build this source table once with the shared game data.
type DeathblowSkills = BTreeMap<(String, String), Result<bool, String>>;
fn deathblow_skill_table(game: &GameData) -> Result<Arc<DeathblowSkills>, String> {
    game.overlay.cached("shadow004:deathblow_skills", &[], || {
        let mut table = BTreeMap::new();
        for class in game.monster_ids() {
            let doc = game.monster_document(class)?;
            for record in doc.records_keyed("skill").chain(doc.records_keyed("riposte_skill")) {
                let id = dd_data::combat::text(record, "id")?;
                let value = match record.param("ignore_deathsdoor") {
                    None => Ok(crate::combat_config::Config::registered()?
                        .deathblow_policy
                        .ignore_deathsdoor_default),
                    Some(_) => match dd_data::combat::text(record, "ignore_deathsdoor") {
                        Ok("true") => Ok(true),
                        Ok("false") => Ok(false),
                        _ => Err("无法预测: original ignore_deathsdoor boolean".into()),
                    },
                };
                let key = (class.clone(), id.to_string());
                if table.contains_key(&key) {
                    table.insert(
                        key,
                        Err("无法预测: ambiguous death-blow skill source".into()),
                    );
                } else {
                    table.insert(key, value);
                }
            }
        }
        Ok(table)
    })
}
pub fn deathblow_ignores_door(game: &GameData, class: &str, skill: &str) -> Result<bool, String> {
    deathblow_skill_table(game)?
        .get(&(class.to_string(), skill.to_string()))
        .ok_or("无法预测: original death-blow skill source absent")?
        .clone()
}

pub fn source_hash(game: &GameData, path: &str) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    Ok((*game
        .overlay
        .cached(&format!("shadow004:source_hash:{path}"), &[], || {
            Ok(format!("{:x}", Sha256::digest(game.overlay.read(path)?)))
        })?)
    .clone())
}
