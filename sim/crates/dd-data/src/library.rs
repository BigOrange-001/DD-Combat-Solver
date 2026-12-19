//! ID merge without choosing an order for conflicting definitions.
use crate::{
    combat::{Result, text},
    darkest::{Document, Record},
    overlay::Overlay,
};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn insert_json(map: &mut BTreeMap<String, Value>, id: String, value: Value) {
    match map.entry(id) {
        std::collections::btree_map::Entry::Vacant(e) => {
            e.insert(value);
        }
        std::collections::btree_map::Entry::Occupied(mut e) => {
            if e.get() == &value {
                return;
            }
            if let Some(variants) = e.get_mut().as_array_mut() {
                if !variants.contains(&value) {
                    variants.push(value);
                }
            } else {
                let old = e.get().clone();
                e.insert(Value::Array(vec![old, value]));
            }
        }
    }
}
pub fn unique_json<'a>(
    map: &'a BTreeMap<String, Value>,
    id: &str,
    kind: &str,
) -> Result<&'a Value> {
    let value = map.get(id).ok_or_else(|| format!("missing {kind} {id}"))?;
    if value.is_array() {
        return Err(format!(
            "ambiguous {kind} {id}: conflicting original definitions"
        ));
    }
    Ok(value)
}
pub fn json_library(
    overlay: &Overlay,
    prefix: &str,
    suffix: &str,
    array: &str,
) -> Result<BTreeMap<String, Value>> {
    Ok(json_library_ordered(overlay, prefix, suffix, array)?.0)
}
pub fn json_library_ordered(
    overlay: &Overlay,
    prefix: &str,
    suffix: &str,
    array: &str,
) -> Result<(BTreeMap<String, Value>, Vec<String>)> {
    Ok((*json_library_arc(overlay, prefix, suffix, array)?).clone())
}
pub type JsonLibrary = (BTreeMap<String, Value>, Vec<String>);
pub fn json_library_arc(
    overlay: &Overlay,
    prefix: &str,
    suffix: &str,
    array: &str,
) -> Result<std::sync::Arc<JsonLibrary>> {
    if overlay.frozen004.is_some() {
        return overlay.cached(
            &format!("json_library:{prefix}:{suffix}:{array}"),
            &[],
            || json_library_uncached(overlay, prefix, suffix, array),
        );
    }
    let files = overlay.combat_files(prefix, suffix);
    overlay.cached(
        &format!("json_library:{prefix}:{suffix}:{array}"),
        &files,
        || json_library_uncached(overlay, prefix, suffix, array),
    )
}
fn json_library_uncached(
    overlay: &Overlay,
    prefix: &str,
    suffix: &str,
    array: &str,
) -> Result<JsonLibrary> {
    let _span = crate::telemetry024c::scope("parse_json_library");
    let mut map = BTreeMap::new();
    let mut order = vec![];
    let mut priorities = BTreeMap::new();
    let mut files = overlay.combat_files(prefix, suffix);
    files.sort_by_key(|p| (overlay.sources(p).into_iter().min(), p.clone()));
    for path in files {
        for bytes in overlay.read_versions(&path)? {
            let raw: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}"))?;
            for value in raw[array]
                .as_array()
                .ok_or_else(|| format!("{path}: missing {array}"))?
            {
                let id = value["id"]
                    .as_str()
                    .ok_or_else(|| format!("{path}: missing {array} id"))?;
                let priority = overlay.mod_priority(&path);
                if priority > 0 {
                    let previous = priorities.entry(id.to_owned()).or_insert(0);
                    if *previous > priority { continue; }
                    if *previous < priority {
                        *previous = priority;
                        if let Some(entry) = map.get_mut(id) {
                            *entry = value.clone();
                            continue;
                        }
                    }
                } else if priorities.contains_key(id) { continue; }
                if !map.contains_key(id) {
                    order.push(id.to_owned());
                }
                insert_json(&mut map, id.into(), value.clone());
            }
        }
    }
    Ok((map, order))
}
pub fn read_document(overlay: &Overlay, relative: &str) -> Result<Document> {
    let bytes = overlay.read(relative)?;
    parse_document(&bytes, relative)
}

/// Select inventory definitions by the enabled mod order even when a mod
/// declares a stock item, system, or stack bonus in a different file.
pub fn inventory_records(overlay: &Overlay, suffix: &str, key: &str) -> Result<Vec<Record>> {
    let fields: &[&str] = match key {
        "inventory_item" => &["type", "id"],
        "inventory_system_config" => &["type"],
        "extra_stack_limit" => &["id"],
        _ => return Err(format!("unsupported combat inventory record {key}")),
    };
    let mut priorities = BTreeMap::new();
    let mut rows = Vec::new();
    for (path, layer, priority) in overlay.combat_inventory_sources(suffix) {
        let bytes = overlay.read_source004(path, layer).map_err(|e| format!("{path}: {e}"))?;
        for record in parse_document(&bytes, path)?.records.into_iter().filter(|r| r.key == key) {
            let identity = fields.iter()
                .map(|field| text(&record, field).map(str::to_owned))
                .collect::<Result<Vec<_>>>()
                .map_err(|error| format!("{path}: {error}"))?;
            if *priorities.entry(identity).or_insert(priority) == priority {
                rows.push(record);
            }
        }
    }
    Ok(rows)
}
fn parse_document(bytes: &[u8], relative: &str) -> Result<Document> {
    if bytes.contains(&0) {
        return Err(format!("{relative}: binary .darkest content"));
    }
    let source = std::str::from_utf8(bytes).map_err(|e| format!("{relative}: not UTF-8: {e}"))?;
    let d = crate::darkest::parse_str(source);
    if !d.warnings.is_empty() {
        return Err(format!("{relative}: {:?}", d.warnings));
    }
    Ok(d)
}
/// Locations and whitespace are not content. Retain parameter/value ordering
/// and spelling; unexplained differences remain ambiguous rather than guessed.
pub fn same_record(a: &Record, b: &Record) -> bool {
    a.key == b.key
        && a.params.len() == b.params.len()
        && a.params.iter().zip(&b.params).all(|(a, b)| {
            a.name == b.name
                && a.values
                    .iter()
                    .map(|v| &v.text)
                    .eq(b.values.iter().map(|v| &v.text))
        })
}
pub fn same_document(a: &Document, b: &Document) -> bool {
    a.records.len() == b.records.len()
        && a.records
            .iter()
            .zip(&b.records)
            .all(|(a, b)| same_record(a, b))
}
pub fn effects(overlay: &Overlay) -> Result<Document> {
    effects_with_modes(overlay, true)
}
pub fn effects_with_modes(overlay: &Overlay, include_mode_effects: bool) -> Result<Document> {
    Ok(effects_and_mod_names(overlay, include_mode_effects)?.0)
}
pub(crate) fn effects_and_mod_names(overlay: &Overlay, include_mode_effects: bool)
    -> Result<(Document, std::collections::BTreeSet<String>)> {
    if overlay.steam_28385 && !overlay.mod_layers.is_empty() {
        return steam_effects(overlay, include_mode_effects);
    }
    let mut result = Document {
        records: vec![],
        warnings: vec![],
    };
    let mut ids: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut files = overlay.combat_files("effects/", ".effects.darkest");
    // Choose mod definitions by effect name even when a mod supplies its own filename.
    // Stock-only paths retain their original relative order and ambiguity handling.
    files.sort_by_key(|path| std::cmp::Reverse(overlay.mod_priority(path)));
    let mut priorities = BTreeMap::new();
    for path in files {
        let priority = overlay.mod_priority(&path);
        if !include_mode_effects && path.ends_with("/mode.effects.darkest") {
            continue;
        }
        for bytes in overlay.read_versions(&path)? {
            for record in parse_document(&bytes, &path)?.records {
                let id = text(&record, "name")?.to_owned();
                if priority > 0 {
                    if *priorities.entry(id.clone()).or_insert(priority) > priority { continue; }
                } else if priorities.contains_key(&id) { continue; }
                let variants = ids.entry(id).or_default();
                if !variants
                    .iter()
                    .any(|i| same_record(&result.records[*i], &record))
                {
                    variants.push(result.records.len());
                    result.records.push(record);
                }
            }
        }
    }
    Ok((result, priorities.into_keys().collect()))
}
// The Steam file enumerator feeds every header into the same Effect library.
// Keep the historical stock/DLC selections for names no mod touches.
fn steam_effects(overlay: &Overlay, include_mode_effects: bool)
    -> Result<(Document, std::collections::BTreeSet<String>)> {
    let mut files = Vec::new();
    for path in overlay.combat_files("effects/", ".effects.darkest") {
        if !include_mode_effects && path.ends_with("/mode.effects.darkest") { continue; }
        for layer in overlay.sources(&path) {
            files.push((layer, path.clone()));
        }
    }
    // read_mod_layers mounts the lowest priority first. File names only
    // break ties within a layer; do not sort all mods together by filename.
    files.sort_by_cached_key(|(layer, path)| (*layer, path.to_ascii_lowercase()));
    let mut by_id = BTreeMap::<String, Vec<Record>>::new();
    let mut order = Vec::new();
    let mut patched = std::collections::BTreeSet::new();
    for (layer, path) in files {
        let bytes = overlay.read_combat_source(&path, layer)?;
        let is_mod = overlay.layers[layer].id.starts_with("mod:");
        for mut row in parse_document(&bytes, &path)?.records {
            let id = text(&row, "name")?.to_owned();
            if is_mod { patched.insert(id.clone()); }
            crate::steam_rows::effect_header(&mut row)?;
            let rows = by_id.entry(id.clone()).or_default();
            if rows.is_empty() { order.push(id); }
            rows.push(row);
        }
    }
    let mut result = Document { records: vec![], warnings: vec![] };
    for id in order {
        let rows = by_id.remove(&id).expect("first occurrence recorded once");
        if rows.len() > 1 && patched.contains(&id) {
            let mut combined = rows[0].clone();
            if rows[1..].iter().all(|row| crate::steam_rows::merge_effect(&mut combined, row)) {
                result.records.push(combined);
                continue;
            }
        }
        let start = result.records.len();
        for row in rows {
            if !result.records[start..].iter().any(|old| same_record(old, &row)) {
                result.records.push(row);
            }
        }
    }
    Ok((result, patched))
}

pub(crate) fn unit_path(path: &str, heroes: bool) -> Result<(&str, &str)> {
    let parts: Vec<_> = path.split('/').collect();
    let (family, id, file) = match parts.as_slice() {
        ["heroes", id, file] if heroes => (*id, *id, *file),
        ["monsters", wrappers @ .., family, id, file] if !heroes
            && wrappers.iter().all(|part| !matches!(*part, "" | "." | "..")) => {
            // Workshop asset packs can nest a complete family below another folder.
            (*family, *id, *file)
        }
        _ => return Err(format!("unsupported combat unit path {path}")),
    };
    if file.strip_suffix(".info.darkest") != Some(id) {
        return Err(format!("unit filename mismatch {path}"));
    }
    Ok((family, id))
}

pub fn units(overlay: &Overlay, heroes: bool) -> Result<BTreeMap<String, Vec<Document>>> {
    let mut units: BTreeMap<String, Vec<Document>> = BTreeMap::new();
    for path in overlay.combat_files(
        if heroes { "heroes/" } else { "monsters/" },
        ".info.darkest",
    ) {
        let (_, id) = unit_path(&path, heroes)?;
        for bytes in overlay.read_versions(&path)? {
            let mut d = parse_document(&bytes, &path)?;
            if overlay.steam_28385 {
                crate::steam_rows::skills(&mut d, heroes, overlay.mod_priority(&path) > 0)?;
            }
            if overlay.steam_28385 && !heroes {
                // A parameterless declaration installs no replacement target.
                d.records.retain(|row| row.key != "death_class" || !row.params.is_empty());
            }
            let variants = units.entry(id.to_owned()).or_default();
            if !variants.iter().any(|old| same_document(old, &d)) {
                variants.push(d);
            }
        }
    }
    Ok(units)
}
pub fn unique_unit<'a>(
    units: &'a BTreeMap<String, Vec<Document>>,
    id: &str,
    kind: &str,
) -> Result<&'a Document> {
    let variants = units
        .get(id)
        .ok_or_else(|| format!("missing {kind} {id}"))?;
    if variants.len() != 1 {
        return Err(format!("{id}: ambiguous {kind} definitions"));
    }
    Ok(&variants[0])
}
