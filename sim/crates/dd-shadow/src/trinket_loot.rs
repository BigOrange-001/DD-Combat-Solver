//! Native-ordered catalog and battle-loot selection. Data order/filter projections are
//! independently checked against the full original loaded catalog. Limited
//! items require the original ownership inputs; absence never means zero.
use dd_data::combat::GameData;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Definition {
    pub id: String,
    pub rarity: String,
    pub origin_dungeon: String,
    pub limit: u32,
    pub hero_class_requirements: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct NativeDefinition(String, u32, u32, u32, #[serde(default)] Option<Vec<u32>>);

fn project(raw: &Value) -> Result<Definition, String> {
    let text = |key: &str| {
        raw[key]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("无法预测: original trinket {key} missing"))
    };
    Ok(Definition {
        id: text("id")?,
        rarity: text("rarity")?,
        // Omitted origins have no dungeon restriction in the loaded catalog.
        origin_dungeon: match raw.get("origin_dungeon") {
            None => String::new(),
            Some(_) => text("origin_dungeon")?,
        },
        limit: raw["limit"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("无法预测: original trinket limit invalid")?,
        hero_class_requirements: raw["hero_class_requirements"]
            .as_array()
            .ok_or("无法预测: original trinket class list absent")?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or("无法预测: invalid trinket class name".into())
            })
            .collect::<Result<_, String>>()?,
    })
}
pub fn catalog(
    game: &GameData,
    activation_order: &[String],
) -> Result<std::sync::Arc<Vec<Definition>>, String> {
    enabled_classes(game)?;
    game.overlay.cached(
        &format!("shadow004:native-trinket-catalog:{activation_order:?}"),
        &[],
        || build_catalog(game, activation_order),
    )
}
pub fn enabled_classes(
    game: &GameData,
) -> Result<std::sync::Arc<std::collections::BTreeMap<String, bool>>, String> {
    game.overlay.cached("shadow004:native-trinket-class-generation", &[], || {
        let mut enabled = std::collections::BTreeMap::new();
        for id in game.hero_ids() {
            // Native4b3997 initializes false;4b48e3 overwrites from each
            // generation.is_generation_enabled record. This is the same
            // definition byte checked at5ffd51, independent of party makeup.
            let mut value = false;
            let path = format!("heroes/{id}/{id}.override.darkest");
            let mut overrides = vec![];
            if !game.overlay.sources(&path).is_empty() {
                let sources = game.overlay.read_versions(&path)?;
                if sources.len() != 1 {
                    return Err("无法预测: ambiguous native hero override order".into());
                }
                let parsed = dd_data::darkest::parse_str(
                    std::str::from_utf8(&sources[0]).map_err(|e| e.to_string())?,
                );
                if !parsed.warnings.is_empty() || parsed.records.iter().any(|r|
                    r.key != "generation" || r.params.iter().any(|p| p.name != "is_generation_enabled")) {
                    return Err("无法预测: additional native hero override mechanism".into());
                }
                overrides = parsed.records;
            }
            //4b3e2b..4b3e69 reads .override.darkest after .info.darkest.
            // The Musketeer's shipped info flag is false; its enabled-DLC
            // override sets true. Do not infer this from class presence.
            for row in game.hero_document(id)?.records_keyed("generation")
                .chain(overrides.iter()) {
                if let Some(param) = row.param("is_generation_enabled") {
                    if param.values.len() != 1 {
                        return Err("无法预测: invalid native class generation flag".into());
                    }
                    value = match param.values[0].text.to_ascii_lowercase().as_str() {
                        "true" => true,
                        "false" => false,
                        _ => return Err("无法预测: unknown native class generation flag".into()),
                    };
                }
            }
            enabled.insert(id.clone(), value);
        }
        Ok(enabled)
    })
}
fn build_catalog(game: &GameData, activation_order: &[String]) -> Result<Vec<Definition>, String> {
    //3d995d enumerates files via245b40.246258 appends base files first;
    //246327..24638a then walks registered alternate directories backwards.
    // Preserve the captured original DLC registration order, not dd-data's
    // normalized package names. Modes containing new trinket entries remain
    // unavailable until their additional override rules have native evidence.
    let mut sources = vec![];
    let mut roots =
        std::collections::BTreeMap::<String, std::collections::BTreeSet<std::path::PathBuf>>::new();
    for path in game
        .overlay
        .combat_files("trinkets/", ".entries.trinkets.json")
    {
        for index in game.overlay.sources(&path) {
            let layer = &game.overlay.layers[index];
            if layer.mode {
                return Err("无法预测: mode-specific trinket source ordering not aligned".into());
            }
            let rank = if layer.package == "base" {
                0
            } else if layer.id.starts_with("mod:") {
                // Workshop layers are mounted after the DLC layers. Actual random
                // loot still takes its candidate order from the live catalog.
                activation_order.len() + index
            } else {
                activation_order.len()
                    - activation_order
                        .iter()
                        .position(|p| p == &layer.package)
                        .ok_or("无法预测: original trinket package registration order absent")?
            };
            roots
                .entry(layer.package.clone())
                .or_default()
                .insert(layer.root.clone());
            sources.push((rank, path.clone(), index));
        }
    }
    if roots.values().any(|r| r.len() > 1) {
        return Err("无法预测: multiple trinket roots per DLC registration not aligned".into());
    }
    sources.sort();
    let mut rows: Vec<Definition> = vec![];
    for (_, path, source) in sources {
        let bytes = game.overlay.read_combat_source(&path, source)?;
        let raw: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        for entry in raw["entries"]
            .as_array()
            .ok_or("无法预测: trinket entries absent")?
        {
            let row = project(entry)?;
            //4e4399..4e4487 invalidates a definition with an absent required
            // Hero. This is separate from the draw-time enabled-flag gate.
            if row
                .hero_class_requirements
                .iter()
                .any(|id| !game.hero_ids().any(|known| known == id))
            {
                continue;
            }
            if let Some(old) = rows.iter().find(|old| old.id == row.id) {
                if old != &row {
                    return Err("无法预测: conflicting trinket loot filter definitions".into());
                }
            } else {
                rows.push(row);
            }
        }
    }
    Ok(rows)
}
pub(crate) fn candidates(
    game: &GameData,
    activation_order: &[String],
    rarity: &str,
    dungeon: &str,
    native: Option<&[NativeDefinition]>,
    ownership: Option<&std::collections::BTreeMap<u32, u32>>,
    fallen_equipment: &std::collections::BTreeMap<u32, u32>,
) -> Result<Vec<Definition>, String> {
    // The native ordinary mode is named `base` (also the dd-data config
    // spelling). GetValidNewTrinketsList b5da70 filters the already loaded
    // catalog by specification, ownership limits and class generation;
    // it does not require a separate `normal` content layer. Catalog source
    // ordering still rejects any unaligned mode-specific trinket layer.
    let mode = game.overlay.config.mode.as_str();
    if !["base", "normal", "radiant"].contains(&mode) && (mode != "bloodmoon" || native.is_none()) {
        return Err("无法预测: trinket loot in an unaligned game mode".into());
    }
    let definitions = catalog(game, activation_order)?;
    let rows = if mode == "bloodmoon" || (native.is_some() && ownership.is_some()) {
        let by_id = definitions.iter().map(|row| (row.id.as_str(), row))
            .collect::<std::collections::BTreeMap<_, _>>();
        let hash = dd_data::dson013::hash;
        let (rarity_hash, dungeon_hash) = (hash(rarity), hash(dungeon));
        let mut seen = std::collections::BTreeSet::new();
        let mut rows = Vec::new();
        for NativeDefinition(id, rarity, dungeon, limit, _) in native.unwrap() {
            if (*rarity != 0 && rarity_hash != 0 && *rarity != rarity_hash)
                || (*dungeon != 0 && dungeon_hash != 0 && *dungeon != dungeon_hash)
            {
                continue;
            }
            let row = by_id.get(id.as_str())
                .ok_or_else(|| format!("无法预测: native trinket {id} lacks a loaded definition"))?;
            if !seen.insert(id)
                || (hash(&row.rarity), hash(&row.origin_dungeon), row.limit) != (*rarity, *dungeon, *limit)
            {
                return Err(format!("无法预测: native trinket definition differs for {id}"));
            }
            rows.push(*row);
        }
        rows
    } else if game.overlay.combat_files("trinkets/", ".entries.trinkets.json")
        .iter().any(|path| game.overlay.sources(path).iter()
            .any(|&index| game.overlay.layers[index].id.starts_with("mod:")))
    {
        return Err("无法预测: mod trinket loot needs the original catalog and ownership counts".into());
    } else {
        definitions.iter().collect()
    };
    let mut eligible = vec![];
    let enabled = enabled_classes(game)?;
    for row in rows {
        if (!rarity.is_empty() && !row.rarity.is_empty() && row.rarity != rarity)
            || (!dungeon.is_empty()
                && !row.origin_dungeon.is_empty()
                && row.origin_dungeon != dungeon)
        {
            continue;
        }
        //5ffd80 tests the owned limit before the class predicate. Zero limit
        // bypasses the entire count map, including shared-limit IDs.
        if row.limit != 0 {
            let counts = ownership.ok_or("无法预测: limited trinket needs complete original ownership counts")?;
            let limit_ids = native.and_then(|catalog| catalog.iter().find(|item| item.0 == row.id))
                .and_then(|item| item.4.as_deref())
                .ok_or("无法预测: original shared trinket limit IDs unavailable")?;
            let owned = |id: u32| u64::from(counts.get(&id).copied().unwrap_or_default());
            let own_id = [dd_data::dson013::hash(&row.id)];
            let ids = if limit_ids.is_empty() { own_id.as_slice() } else { limit_ids };
            let count: u64 = ids.iter().copied().map(owned).sum();
            let possible_loss: u64 = ids.iter().filter_map(|id| fallen_equipment.get(id))
                .copied().map(u64::from).sum();
            // A combat loss can only change the ownership of the victim's
            // equipment. Keep the pool when either count yields the same result.
            let minimum = count.checked_sub(possible_loss).ok_or("实机持有数量少于阵亡英雄的装备数。")?;
            let limit = u64::from(row.limit);
            if minimum < limit && limit <= count {
                return Err(format!("无法预测: fallen Hero equipment changes the ownership limit for {}", row.id));
            }
            if count >= limit {
                continue;
            }
        }
        if row
            .hero_class_requirements
            .iter()
            .any(|id| enabled.get(id) != Some(&true))
        {
            continue;
        }
        eligible.push(row.clone());
    }
    Ok(eligible)
}
