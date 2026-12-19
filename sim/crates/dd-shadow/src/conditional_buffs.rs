//! The native clear-on-rule and inactive-Buff passes that precede cache rebuild.
use crate::{
    battle_state::{Actor, BattleState},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::{combat::GameData, dson013::hash};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub(crate) struct ClearOnActivation(BTreeMap<String, Vec<u32>>);

impl ClearOnActivation {
    pub(crate) fn from_game(game: &GameData) -> Result<Self, String> {
        let mut entries = BTreeMap::new();
        for (id, definition) in &game.buffs {
            let Some(ids) = definition.get("clear_buffs_on_rule_active") else {
                continue;
            };
            let names = ids.as_array().ok_or("invalid native clear-on-rule list")?;
            let hashes = names
                .iter()
                .map(|name| {
                    let id = name.as_str().ok_or("invalid native clear-on-rule Buff ID")?;
                    // Store a NUL-terminated 64-byte array per target.
                    let bytes = id.split('\0').next().unwrap_or_default().as_bytes();
                    Ok::<_, &str>(dd_data::dson013::hash_bytes(&bytes[..bytes.len().min(63)]))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if !hashes.is_empty() {
                entries.insert(id.clone(), hashes);
            }
        }
        Ok(Self(entries))
    }

    pub(crate) fn has_list(&self, row: &Node) -> bool {
        matches!(row.field("id"), Some(Value::String(id)) if self.0.contains_key(id))
    }

    fn collect(&self, row: &Node, formation_mask: u32, clear: &mut BTreeSet<u32>) -> Result<(), String> {
        let Some(ids) = self.0.get(buff_name(row)?) else {
            return Ok(());
        };
        let active = match row.at("rule")?.value()? {
            Value::Uint32(0) => true, // Apply ordinary inversion below.
            Value::Uint32(16) => {
                // Read the first occupied rank, or -1 when absent.
                let rank = if formation_mask == 0 { -1 } else { formation_mask.trailing_zeros() as i32 };
                let Value::Float32 { bits, .. } = row.at("ruledata_number")?.value()? else {
                    return Err("invalid native Buff rank operand".into());
                };
                rank == f32::from_bits(*bits) as i32
            }
            _ => return Err("无法预测: clear-on-active Buff rule".into()),
        };
        let Value::Bool(invert) = row.at("is_false_rule")?.value()? else {
            return Err("invalid native Buff rule inversion".into());
        };
        if active ^ *invert {
            clear.extend(ids.iter().copied());
        }
        Ok(())
    }
}

#[test]
fn collect_all_active_clear_lists_before_removing_any_rows() {
    let mut rules = ClearOnActivation::default();
    rules.0.insert("A".into(), vec![hash("A"), hash("B")]);
    rules.0.insert("B".into(), vec![hash("C")]);
    let make = |id: &str| {
        let mut row = crate::skill_buffs::stat_buff_node(2, "speed_rating", 0.0, 2, 1, 0, "");
        row.at_mut("id").unwrap().set(Value::String(id.into())).unwrap();
        row
    };
    let run = |input: &[&str]| {
        let mut rows = Vec::new();
        for id in input {
            rows.push(make(id));
            let mut clear = BTreeSet::new();
            for row in &rows {
                rules.collect(row, 1, &mut clear).unwrap();
            }
            rows.retain(|row| !clear.contains(&hash(buff_name(row).unwrap())));
        }
        rows.iter().map(|r| buff_name(r).unwrap().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(run(&["B", "A", "B"]), ["B"]);
    assert!(run(&["B", "A"]).is_empty());
    let mut inverted = make("A");
    inverted.at_mut("is_false_rule").unwrap().set(Value::Bool(true)).unwrap();
    let mut clear = BTreeSet::new();
    rules.collect(&inverted, 1, &mut clear).unwrap();
    assert!(clear.is_empty());
    rules.collect(&make("A"), 1, &mut clear).unwrap();
    rules.collect(&make("B"), 1, &mut clear).unwrap();
    assert!(clear.contains(&hash("C")));
}

pub(crate) fn consumes_on_activation(game: &GameData, id: &str) -> bool {
    game.buffs.get(id).is_some_and(|row| row["consume_on_rule_active"] == true)
}

pub(crate) fn consume_on_rule(
    state: &mut BattleState, game: &GameData, actor: &Actor, rule: u32,
) -> Result<(), String> {
    let matches = |row: &Node| -> Result<bool, String> {
        Ok(row.at("rule")?.value()? == &Value::Uint32(rule)
            && consumes_on_activation(game, buff_name(row)?))
    };
    let rows = state.properties.buff_rows(actor)?;
    let live = state.live_runtime_buffs.get(&actor.key).into_iter().flatten();
    for row in rows.iter().chain(live) {
        if matches(row)? {
            crate::buffs::remove_status(state, game, actor, matches)?;
            break;
        }
    }
    Ok(())
}

pub(crate) fn stealth_gated(row: &Node) -> Result<bool, String> {
    if row.at("rule")?.value()? != &Value::Uint32(35)
        || row.at("remove_if_not_active")?.value()? != &Value::Bool(true)
    {
        return Ok(false);
    }
    // The current single-player definitions use attack/crit, HoT and Burn
    // amount. Keep unknown combinations on the existing strict path.
    Ok(
        matches!(row.at("stat_type")?.value()?, Value::Uint32(2 | 36 | 89))
            && matches!(row.at("source")?.value()?, Value::Uint32(1 | 2))
            && row.at("target")?.value()? == &Value::Uint32(0),
    )
}

fn amount(row: &Node) -> Result<f32, String> {
    match row.at("amount")?.value()? {
        Value::Float32 { bits, .. } if f32::from_bits(*bits).is_finite() => {
            Ok(f32::from_bits(*bits))
        }
        _ => Err("invalid native Buff float".into()),
    }
}

fn stealth_from_rows(rows: &[Node]) -> Result<bool, String> {
    // Steam 47a3b2 reads the summed positive stat-43 cache. The stock
    // sources attach unconditional stealth and leave subtype empty.
    let mut sum = 0.0;
    for row in rows {
        if row.at("stat_type")?.value()? != &Value::Uint32(43) {
            continue;
        }
        if row.at("rule")?.value()? != &Value::Uint32(0)
            || row.at("stat_sub_type")?.value()? != &Value::String(String::new())
            || row.at("source")?.value()? == &Value::Uint32(14)
        {
            return Err("无法预测: contextual stealth cache".into());
        }
        match row.at("is_false_rule")?.value()? {
            Value::Bool(false) => sum += amount(row)?,
            Value::Bool(true) => {}
            _ => return Err("invalid native stealth rule inversion".into()),
        }
    }
    Ok(sum > 0.0)
}

pub(crate) fn stealthed(state: &BattleState, actor: &Actor) -> Result<bool, String> {
    stealth_from_rows(state.properties.buff_rows(actor)?)
}

pub(crate) fn prior_stealth(state: &BattleState, actor: &Actor) -> Result<Option<bool>, String> {
    if state.steam_qualification.is_none() {
        return Ok(None);
    }
    let rows = state.properties.buff_rows(actor)?;
    for row in rows {
        if stealth_gated(row)? {
            return stealth_from_rows(rows).map(Some);
        }
    }
    Ok(None)
}

fn buff_name(row: &Node) -> Result<&str, String> {
    match row.at("id")?.value()? {
        Value::String(id) => Ok(id),
        _ => Err("invalid native Buff ID".into()),
    }
}

pub(crate) fn preserve_stress_enemy_types(state: &mut BattleState, before: &[Actor]) {
    let old_types = enemy_type_counts(before);
    if old_types == enemy_type_counts(&state.actors) {
        return;
    }
    let old_types = std::sync::Arc::new(old_types);
    // SetClass and enemy reranking refresh the affected bodies, while a
    // Hero's received-stress cache remains on its last rebuild (481565).
    for actor in state.actors.iter().filter(|actor| actor.hero.is_some()) {
        state.input_context.cached_stress_enemy_types.entry(actor.key.guid)
            .or_insert_with(|| old_types.clone());
    }
}

fn enemy_type_counts(actors: &[Actor]) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for kind in actors.iter().filter(|actor| {
        actor.key.side == crate::battle_state::Side::Monsters && actor.hero.is_none()
    }).flat_map(|actor| &actor.definition.mechanics.enemy_types) {
        *counts.entry(kind.clone()).or_default() += 1;
    }
    counts
}

pub(crate) fn refresh(
    state: &mut BattleState,
    actor: &Actor,
    mut previous_stealth: Option<bool>,
) -> Result<(), String> {
    if state.steam_qualification.is_none() {
        return Ok(());
    }
    let rows = state.properties.buff_rows(actor)?;
    let mut clear = BTreeSet::new();
    let mut dependent = false;
    for row in rows {
        dependent |= stealth_gated(row)?;
        state.clear_on_activation.collect(row, actor.formation_mask, &mut clear)?;
    }
    for row in state.live_runtime_buffs.get(&actor.key).into_iter().flatten() {
        state.clear_on_activation.collect(row, actor.formation_mask, &mut clear)?;
    }
    if dependent && previous_stealth.is_none() {
        previous_stealth = Some(stealth_from_rows(rows)?);
    }
    // 4805ac collects every ID before modifying the vector. 4806bd calls
    // the virtual remover, which refreshes when at least one row disappears.
    // Its nested rebuild makes the new stealth value visible to the outer pass.
    let nested = !clear.is_empty()
        && crate::buffs::remove_matching(state, actor, |row| {
            Ok(clear.contains(&hash(buff_name(row)?)))
        })?;
    // The nested pass first prunes against the old cache, then the
    // outer pass sees the updated value. Without nesting there is only
    // one inactive pass, still against the old cache.
    if let Some(before) = previous_stealth.filter(|_| dependent) {
        let after = if nested {
            stealthed(state, actor)?
        } else {
            before
        };
        crate::buffs::remove_matching(state, actor, |row| {
            Ok(stealth_gated(row)?
                && (before != after || row.at("is_false_rule")?.value()? == &Value::Bool(before)))
        })?;
    }
    if actor.hero.is_some() {
        // 480540 rebuilds the stat cache after removing inactive rows.
        state.input_context.cached_stress_enemy_types.remove(&actor.key.guid);
    }
    Ok(())
}
