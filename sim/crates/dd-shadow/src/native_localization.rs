//! Read-only original .loc2 labels. Locale is constrained by names in the
//! captured input or the hash-bound original launch options.
use crate::{
    battle_state::{BattleState, Side},
    native_schema::Value,
};
use dd_data::combat::GameData;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

fn u32_at(bytes: &[u8], offset: usize) -> Result<usize, String> {
    Ok(u32::from_le_bytes(
        bytes
            .get(offset..offset.checked_add(4).ok_or("loc2 overflow")?)
            .ok_or("无法预测: truncated loc2 word")?
            .try_into()
            .unwrap(),
    ) as usize)
}
fn rows(bytes: &[u8], begin: usize, count: usize, stride: usize, end: usize) -> Result<(), String> {
    let last = count
        .checked_mul(stride)
        .and_then(|n| begin.checked_add(n))
        .ok_or("loc2 bounds overflow")?;
    if last > end || end > bytes.len() {
        return Err("无法预测: invalid loc2 bounds".into());
    }
    Ok(())
}
pub fn plain_label(bytes: &[u8], key: &str) -> Result<Option<String>, String> {
    let (s1, s2, s3) = (u32_at(bytes, 0)?, u32_at(bytes, 4)?, u32_at(bytes, 8)?);
    if s1 < 4108
        || s2 < s1
        || s3 < s2
        || s3 > bytes.len()
        || (s2 - s1) % 8 != 0
        || (s3 - s2) % 12 != 0
    {
        return Err("无法预测: unsupported loc2 section layout".into());
    }
    let hash = dd_data::dson013::hash(key) as usize;
    let mut index = None;
    for bucket in 0..512 {
        let begin = u32_at(bytes, 12 + bucket * 8)?;
        let count = u32_at(bytes, 16 + bucket * 8)?;
        if count == 0 {
            continue;
        }
        if begin < 4108 {
            return Err("无法预测: invalid loc2 hash table".into());
        }
        rows(bytes, begin, count, 12, s1)?;
        for row in 0..count {
            let at = begin + row * 12;
            if u32_at(bytes, at)? != hash {
                continue;
            }
            if index.is_some() || u32_at(bytes, at + 8)? != 1 {
                return Err("无法预测: ambiguous/variant loc2 label".into());
            }
            index = Some(u32_at(bytes, at + 4)?);
        }
    }
    let Some(index) = index else {
        return Ok(None);
    };
    rows(
        bytes,
        s1,
        index.checked_add(1).ok_or("loc2 index overflow")?,
        8,
        s2,
    )?;
    let token = u32_at(bytes, s1 + index * 8)?;
    let token_count = u32_at(bytes, s1 + index * 8 + 4)?;
    if token_count == 0 || token_count > 16 {
        return Err("无法预测: invalid loc2 label token count".into());
    }
    rows(
        bytes,
        s2,
        token.checked_add(token_count).ok_or("loc2 token overflow")?,
        12,
        s3,
    )?;
    let mut label = None;
    for index in token..token + token_count {
        let at = s2 + index * 12;
        let offset = u32_at(bytes, at)?;
        let length = u32_at(bytes, at + 4)?;
        if length == 0 || u32_at(bytes, at + 8)? != 0x100 {
            return Err("无法预测: nonplain loc2 token".into());
        }
        let start = s3.checked_add(offset).ok_or("loc2 string overflow")?;
        rows(bytes, start, length, 1, bytes.len())?;
        let text = &bytes[start..start + length];
        if text.last() != Some(&0) || text[..length - 1].contains(&0) {
            return Err("无法预测: invalid loc2 string".into());
        }
        let plain = std::str::from_utf8(&text[..length - 1]).map_err(|e| e.to_string())?;
        // Some original keys repeat an identical plain translation in one
        // loc2 row. This case has the same output for every token choice.
        if label.is_some_and(|previous| previous != plain) {
            return Err("无法预测: formatted loc2 label".into());
        }
        label = Some(plain);
    }
    Ok(label.map(str::to_owned))
}

fn load(game: &GameData) -> Result<BTreeMap<String, Vec<PathBuf>>, String> {
    let root = &game
        .overlay
        .layers
        .first()
        .ok_or("missing original root")?
        .root;
    let mut dirs = BTreeSet::from([root.join("localization"), root.join("localization/pc")]);
    // CC puts its shared names above features/. Only enabled SP packages
    // may contribute. No workshop/mod or arena directory is inspected.
    for layer in &game.overlay.layers {
        dirs.insert(layer.root.join("localization"));
        if let Ok(relative) = layer.root.strip_prefix(root) {
            let parts = relative.components().collect::<Vec<_>>();
            if parts.len() >= 2 && parts[0].as_os_str() == "dlc" {
                dirs.insert(root.join(parts[0]).join(parts[1]).join("localization"));
            }
        }
    }
    let mut cultures = BTreeMap::<String, Vec<PathBuf>>::new();
    for entry in std::fs::read_dir(root.join("localization")).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|s| s == "loc2") {
            cultures.insert(
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or("nonUTF8 locale")?
                    .to_owned(),
                vec![],
            );
        }
    }
    for dir in dirs {
        if !dir.exists() {
            continue;
        }
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_type().map_err(|e| e.to_string())?.is_symlink() {
                return Err("无法预测: linked localization input".into());
            }
            let path = entry.path();
            if path.extension().is_none_or(|s| s != "loc2") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("nonUTF8 loc2 name")?;
            for (culture, files) in &mut cultures {
                if stem == culture || stem.ends_with(&format!("_{culture}")) {
                    files.push(path.clone());
                }
            }
        }
    }
    Ok(cultures)
}
pub(crate) struct Labels {
    cultures: BTreeMap<String, BTreeMap<String, Result<String, String>>>,
}
pub(crate) fn prepare(game: &GameData) -> Result<std::sync::Arc<Labels>, String> {
    game.overlay.cached("shadow004:localization", &[], || {
        let mut cultures = BTreeMap::new();
        for (culture, files) in load(game)? {
            let buffers = files
                .iter()
                .map(|p| std::fs::read(p).map_err(|e| e.to_string()))
                .collect::<Result<Vec<_>, _>>()?;
            let mut labels = BTreeMap::new();
            for id in game.monster_ids() {
                let lookup = (|| {
                    let mut values = BTreeSet::new();
                    for bytes in &buffers {
                        if let Some(v) = plain_label(bytes, &format!("str_monstername_{id}"))? {
                            values.insert(v);
                        }
                    }
                    if values.len() > 1 {
                        return Err("无法预测: conflicting original localization layers".into());
                    }
                    Ok(values.into_iter().next().unwrap_or_else(|| id.clone()))
                })();
                labels.insert(id.clone(), lookup);
            }
            cultures.insert(culture, labels);
        }
        Ok(Labels { cultures })
    })
}
fn observed_monster_names(state: &BattleState) -> Result<Vec<(String, String)>, String> {
    state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Monsters && a.hero.is_none())
        .map(|a| {
            let value = state
                .properties
                .value(&a.document, &format!("{}/name", a.actor_path))?;
            match value {
                Value::String(s) => Ok((a.class.clone(), s.clone())),
                _ => Err("invalid native Monster name".into()),
            }
        })
        .collect()
}

pub(crate) fn bind_steam_farm_locale(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    if let Some(locale) = locale_from_monster_names(state, game)? {
        state.input_context.recorded_locale = Some(locale);
    }
    Ok(())
}

pub(crate) fn locale_from_monster_names(state: &BattleState, game: &GameData) -> Result<Option<String>, String> {
    let observed = observed_monster_names(state)?;
    if observed.is_empty() {
        return Ok(None);
    }
    let labels = prepare(game)?;
    let mut matching = labels.cultures.iter().filter(|(_, culture)| {
        observed.iter().all(|(id, name)| culture.get(id).and_then(|label| label.as_ref().ok()) == Some(name))
    });
    if let Some((name, _)) = matching.next()
        && matching.next().is_none()
    {
        return Ok(Some(name.clone()));
    }
    Ok(None)
}

pub fn monster_name(state: &BattleState, game: &GameData, class: &str) -> Result<String, String> {
    let labels = prepare(game)?;
    if let Some(locale) = &state.input_context.active_localization {
        // A loaded raid can retain names rendered by an earlier client language.
        // Original constructors use the current language for each new label.
        return labels.cultures.get(locale)
            .ok_or("无法预测: original active localization not installed")?
            .get(class)
            .ok_or("无法预测: localization definition not prepared")?
            .clone();
    }
    let observed = observed_monster_names(state)?;
    if observed.is_empty() && state.input_context.recorded_locale.is_none() {
        return Err("无法预测: absent locale evidence".into());
    }
    let mut answers = BTreeSet::new();
    // Old party members may retain names from a different language. A
    // language-independent label needs no choice between those cultures.
    if state.steam_qualification.is_some() {
        let mut labels_for_class = labels.cultures.values().map(|culture| culture.get(class));
        if let Some(Some(Ok(first))) = labels_for_class.next()
            && labels_for_class.all(|value| matches!(value, Some(Ok(label)) if label == first))
        {
            return Ok(first.clone());
        }
    }
    for (name, culture) in &labels.cultures {
        if state.input_context.recorded_locale.as_ref().is_some_and(|locale| locale != name) {
            continue;
        }
        let lookup = |id: &str| -> Result<String, String> {
            culture
                .get(id)
                .ok_or("无法预测: localization definition not prepared")?
                .clone()
        };
        let mut matches = true;
        for (id, name) in &observed {
            if lookup(id)? != *name {
                matches = false;
                break;
            }
        }
        if matches {
            answers.insert(lookup(class)?);
        }
    }
    if answers.len() != 1 {
        return Err(format!("无法预测: input names do not uniquely determine replacement label for {class}"));
    }
    Ok(answers.into_iter().next().unwrap())
}
