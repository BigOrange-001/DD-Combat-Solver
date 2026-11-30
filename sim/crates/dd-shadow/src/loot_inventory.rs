//! Ordinary newly generated battle-loot inventory. Original stack limits and
//! defaults are read from the enabled data, never from an expected result.
use crate::{battle_state::BattleState, loot::Generated, native_schema::Value, native_tree::Node};
use dd_data::{
    combat::{GameData, text},
    darkest,
};

pub(crate) fn records(
    game: &GameData,
    suffix: &str,
    key: &str,
) -> Result<std::sync::Arc<Vec<darkest::Record>>, String> {
    game.overlay
        .cached(&format!("shadow004:inventory:{suffix}:{key}"), &[], || {
            build_records(game, suffix, key)
        })
}
fn build_records(game: &GameData, suffix: &str, key: &str) -> Result<Vec<darkest::Record>, String> {
    let mut rows = vec![];
    for path in game
        .overlay
        .paths
        .keys()
        .filter(|p| p.starts_with("inventory/") && p.ends_with(suffix))
    {
        for data in game.overlay.read_combat_inventory(path)? {
            let doc = darkest::parse_str(std::str::from_utf8(&data).map_err(|e| e.to_string())?);
            if !doc.warnings.is_empty() {
                return Err("无法预测: ambiguous inventory source syntax".into());
            }
            rows.extend(doc.records.into_iter().filter(|r| r.key == key));
        }
    }
    Ok(rows)
}

pub(crate) fn recover_fallen_equipment(
    state: &mut BattleState,
    fallen: crate::battle_state::ActorKey,
) -> Result<(), String> {
    let hero = state.actors.iter().find(|actor| actor.key == fallen).ok_or("fallen Hero absent")?;
    let equipment = state.properties.subtree(&hero.document, &format!("{}/trinkets/items", hero.path))?;
    if equipment.children()?.is_empty() {
        return Ok(());
    }
    let path = "/base_root/loot/owned_items/items";
    let mut owned = state.properties.subtree("persist.raid.json", path)?;
    let rows = owned.children_mut()?;
    for item in equipment.children()? {
        if item.at("type")?.value()? != &Value::String("trinket".into())
            || item.at("amount")?.value()? != &Value::Int32(1)
        {
            return Err("无法预测: 装备掉落的饰品类型或数量无效".into());
        }
        let mut item = item.clone();
        item.name = rows.len().to_string();
        rows.push(item);
    }
    state.properties.replace_subtree("persist.raid.json", path, owned)
}

fn validate_owned_trinket(row: &Node, amount: i32) -> Result<(), String> {
    let fields = [
        "id", "type", "amount", "triggers_remaining", "quest_uses_remaining",
        "used_during_quest", "added_buffs", "hero_name", "previous_trinket_id",
        "did_transform", "trinkets_gained_count",
    ];
    if amount != 1 || row.children()?.iter().any(|field| !fields.contains(&field.name.as_str()))
        || !matches!(row.at("added_buffs")?.value()?, Value::Words(_))
        || !matches!(row.at("hero_name")?.value()?, Value::String(_))
        || !matches!(row.at("previous_trinket_id")?.value()?, Value::String(_))
        || !matches!(row.at("did_transform")?.value()?, Value::Bool(_))
        || !matches!(row.at("trinkets_gained_count")?.value()?, Value::Uint32(_))
    {
        return Err("无法预测: invalid owned trinket fields".into());
    }
    for field in ["triggers_remaining", "quest_uses_remaining"] {
        if let Ok(count) = row.at(field)
            && !matches!(count.value()?, Value::Int32(count) if *count >= 0)
        {
            return Err("无法预测: invalid owned trinket counter".into());
        }
    }
    match (row.at("quest_uses_remaining"), row.at("used_during_quest")) {
        (Ok(_), Ok(used)) if matches!(used.value()?, Value::Bool(_)) => (),
        (Err(_), Err(_)) => (),
        _ => return Err("无法预测: incomplete owned trinket quest fields".into()),
    }
    Ok(())
}

pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    generated: &Generated,
) -> Result<(), String> {
    apply_result(state, game, generated, "battle")
}

fn apply_result(
    state: &mut BattleState, game: &GameData, generated: &Generated, result_type: &str,
) -> Result<(), String> {
    let configs = records(
        game,
        ".inventory.system_configs.darkest",
        "inventory_system_config",
    )?;
    let mut capacity = None;
    for row in configs
        .iter()
        .filter(|r| text(r, "type").ok() == Some("loot"))
    {
        if text(row, "use_stack_limits")? != "true"
            || row
                .params
                .iter()
                .any(|p| !["type", "max_slots", "use_stack_limits"].contains(&p.name.as_str()))
        {
            return Err("无法预测: unsupported original loot inventory configuration".into());
        }
        let n = text(row, "max_slots")?
            .parse::<usize>()
            .map_err(|e| e.to_string())?;
        if n == 0 || n > 1024 || capacity.is_some_and(|old| old != n) {
            return Err("无法预测: ambiguous loot inventory capacity".into());
        }
        capacity = Some(n);
    }
    let capacity = capacity.ok_or("无法预测: missing loot inventory configuration")?;
    let definitions = records(game, ".inventory.items.darkest", "inventory_item")?;
    let path = "/base_root/loot";
    let mut loot = state.properties.subtree("persist.raid.json", path)?;
    let expected = ["queue", "queue_items", "owned_items"];
    let steam_route = state.steam_qualification.is_some() && state.route_loot.is_some();
    let shape = loot
        .children()?
        .iter()
        .map(|n| n.name.as_str())
        .collect::<Vec<_>>();
    if shape == ["queue", "queue_items", "owned_items", "result"] {
        let result = loot.at("result")?;
        let names = |node: &Node| -> Result<Vec<String>, String> {
            Ok(node.children()?.iter().map(|n| n.name.clone()).collect())
        };
        // Steam's generator writes the queued result type after transferring
        // owned_items, including when the previous quest reward was emptied.
        // Replacing a result that still contains items needs separate handling.
        if names(result)? != ["type", "inventory_system"]
            || !matches!(result.at("type")?.value()?, Value::String(kind)
                if kind == "battle" || steam_route && matches!(kind.as_str(), "hero_death" | "quest"))
            || names(result.at("inventory_system")?)? != ["items"]
            || !result.at("inventory_system/items")?.children()?.is_empty()
        {
            return Err("无法预测: preexisting loot result or unfamiliar loot structure".into());
        }
        //Local copy only. A later unknown item/capacity must leave the actual
        //state unchanged, rather than remove the retained result on failure.
        loot.children_mut()?.pop();
    } else if shape != expected {
        return Err("无法预测: preexisting loot result or unfamiliar loot structure".into());
    }
    let owned = loot.at("owned_items/items")?.children()?;
    let queued = loot.at("queue_items/items")?.children()?;
    if !steam_route && (!queued.is_empty() || !owned.is_empty()) {
        return Err("无法预测: preexisting native loot inventory transfer not aligned".into());
    }
    // 4451e7 transfers already-owned items before rolling loot. 44544f
    // appends the newly awarded Item queue last. Neither transfer rolls RNG.
    let mut transferred = Vec::with_capacity(owned.len());
    for row in owned {
        let (Value::String(kind), Value::String(id), Value::Int32(amount)) = (
            row.at("type")?.value()?, row.at("id")?.value()?, row.at("amount")?.value()?,
        ) else {
            return Err("无法预测: invalid owned loot item fields".into());
        };
        let carried = if kind == "trinket" && steam_route {
            validate_owned_trinket(row, *amount)?;
            Some(row)
        } else {
            if row.children()?.len() != 8
                || row.at("added_buffs")?.value()? != &Value::Words(vec![])
                || row.at("hero_name")?.value()? != &Value::String(String::new())
                || row.at("previous_trinket_id")?.value()? != &Value::String(String::new())
                || row.at("did_transform")?.value()? != &Value::Bool(false)
                || row.at("trinkets_gained_count")?.value()? != &Value::Uint32(0)
            {
                return Err("无法预测: owned loot item has additional saved state".into());
            }
            None
        };
        transferred.push((crate::loot::Item {
            table: String::new(), kind: kind.clone(), id: id.clone(), amount: *amount,
        }, carried));
    }
    let mut awarded = Vec::with_capacity(queued.len());
    for row in queued {
        validate_owned_trinket(row, 1)?;
        let (Value::String(id), Value::String(kind), Value::Int32(1)) =
            (row.at("id")?.value()?, row.at("type")?.value()?, row.at("amount")?.value()?)
        else {
            return Err("无法预测: invalid queued loot item".into());
        };
        if kind != "trinket" {
            return Err("无法预测: unsupported queued loot type".into());
        }
        awarded.push((crate::loot::Item {
            table: String::new(), kind: kind.clone(), id: id.clone(), amount: 1,
        }, row));
    }
    struct Stack<'a> {
        kind: String,
        id: String,
        amount: i32,
        limit: i32,
        carried: Option<&'a Node>,
    }
    let mut slots: Vec<Stack> = vec![];
    for (item, carried) in transferred.iter().map(|(item, row)| (item, *row))
        .chain(generated.items.iter().map(|item| (item, None)))
        .chain(awarded.iter().map(|(item, row)| (item, Some(*row))))
    {
        let mut limit = if item.kind == "trinket" {
            if item.amount != 1
                || !crate::trinket_loot::catalog(game, &state.context.saved_dlc_metadata)?
                    .iter()
                    .any(|d| d.id == item.id)
            {
                return Err("无法预测: trinket inventory identity/quantity not aligned".into());
            }
            // Original4e570c/4e5748 construct stack1 and disallow stack mods.
            Some(1)
        } else if item.kind == "journal_page" && state.steam_qualification.is_some() {
            if item.amount != 1 || item.id.parse::<u32>().is_err() {
                return Err("无法预测: invalid journal page inventory item".into());
            }
            Some(1)
        } else {
            None
        };
        for definition in definitions.iter().filter(|r| {
            text(r, "type").ok() == Some(item.kind.as_str())
                && text(r, "id").ok() == Some(item.id.as_str())
        }) {
            let allowed = [
                "type",
                "id",
                "base_stack_limit",
                "purchase_gold_value",
                "sell_gold_value",
                "purchase_shard_value",
                "sell_shard_value",
                "can_modify_stack_limit",
                "act_out_consume_priority",
                "replace_buffs",
                "estate_can_be_provision",
                "tutorial_id",
            ];
            if definition
                .params
                .iter()
                .any(|p| !allowed.contains(&p.name.as_str())
                    && !(p.name == "use_id_take_sfx" && item.kind == "estate"
                        && item.id == "snake_scale"
                        && state.steam_qualification.is_some()
                        && text(definition, "use_id_take_sfx") == Ok("true")))
            {
                return Err(format!(
                    "无法预测: special new loot item defaults {}:{}",
                    item.kind, item.id
                ));
            }
            // Linux998930 loads these into the shared item CLASS (+a8/ac).
            // Default Itemafd290 and Item::Saveaff830 do not project them as
            // per-instance fields. Keep this first scope to estate rewards.
            if ["estate_can_be_provision","tutorial_id"].iter().any(|k|definition.param(k).is_some())
                && item.kind!="estate" {
                return Err("无法预测: non-estate loot class metadata not aligned".into());
            }
            if definition.param("estate_can_be_provision").is_some()
                && !["true","false"].contains(&text(definition,"estate_can_be_provision")?.to_ascii_lowercase().as_str()) {
                return Err("无法预测: estate provision class flag encoding".into());
            }
            if definition.param("tutorial_id").is_some(){text(definition,"tutorial_id")?;}
            let n = text(definition, "base_stack_limit")?
                .parse::<i32>()
                .map_err(|e| e.to_string())?;
            if n <= 0 || limit.is_some_and(|old| old != n) {
                return Err("无法预测: ambiguous loot item stack limit".into());
            }
            limit = Some(n);
        }
        let limit = limit.ok_or_else(|| {
            format!(
                "无法预测: missing loot item class {}:{}",
                item.kind, item.id
            )
        })?;
        if item.amount <= 0 {
            return Err("invalid generated loot amount".into());
        }
        let mut remaining = item.amount;
        // Native5c22a0 scans physical slots in order, fills existing matching
        // identities, then appends free slots;5c3ab0 applies the class limit.
        for slot in &mut slots {
            if slot.kind == item.kind && slot.id == item.id {
                if slot.limit != limit {
                    return Err("inconsistent loot stack limit".into());
                }
                let added = (limit - slot.amount).min(remaining);
                slot.amount += added;
                remaining -= added;
            }
        }
        while remaining > 0 {
            if slots.len() >= capacity {
                return Err("无法预测: full native loot inventory".into());
            }
            let amount = remaining.min(limit);
            remaining -= amount;
            slots.push(Stack { kind: item.kind.clone(), id: item.id.clone(), amount, limit, carried });
        }
    }
    let mut rows = vec![];
    for (i, Stack { kind, id, amount, carried, .. }) in slots.into_iter().enumerate() {
        if let Some(item) = carried {
            // Existing queued or owned trinkets are moved as whole Items.
            // Their stack size is one, so no merge changes their saved fields.
            let mut item = item.clone();
            item.name = i.to_string();
            rows.push(item);
            continue;
        }
        // Item5c1060's explicit saver order;5c04a0 initializes the unused
        // trigger/quest counters to -1, so their conditional fields are absent.
        let values = [
            ("id", Value::String(id)),
            ("type", Value::String(kind)),
            ("amount", Value::Int32(amount)),
            ("added_buffs", Value::Words(vec![])),
            ("hero_name", Value::String(String::new())),
            ("previous_trinket_id", Value::String(String::new())),
            ("did_transform", Value::Bool(false)),
            ("trinkets_gained_count", Value::Uint32(0)),
        ];
        rows.push(Node::object(
            &i.to_string(),
            values
                .into_iter()
                .map(|(k, v)| Node::primitive(k, v))
                .collect(),
        ));
    }
    let mut owned_counts = std::collections::BTreeMap::new();
    for (item, _) in transferred {
        *owned_counts.entry((item.kind, item.id)).or_insert(0) += i64::from(item.amount);
    }
    loot.at_mut("queue")?.children_mut()?.clear();
    loot.at_mut("queue_items/items")?.children_mut()?.clear();
    loot.at_mut("owned_items/items")?.children_mut()?.clear();
    loot.children_mut()?.push(Node::object(
        "result",
        vec![
            Node::primitive("type", Value::String(result_type.into())),
            Node::object("inventory_system", vec![Node::object("items", rows)]),
        ],
    ));
    state
        .properties
        .replace_subtree("persist.raid.json", path, loot)?;
    state.input_context.transferred_loot = owned_counts;
    Ok(())
}

#[cfg(test)]
mod retained_result_tests {
    use super::*;
    use crate::capture004::Capture;
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires original35 and read-only development data"]
    fn exact_empty_retained_result_replaces_without_rng_and_rejects_unproven_transfers() {
        let root = PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root.join("t4-continuous-200-v1/attempts/0036");
        let capture = Capture::load(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let generated = Generated {
            codes: vec![],
            items: vec![crate::loot::Item {
                table: "synthetic component control".into(),
                kind: "gold".into(),
                id: "".into(),
                amount: 600,
            }],
            darkness_bonus: false,
        };
        let path = "/base_root/loot";
        let original = capture
            .state
            .properties
            .subtree("persist.raid.json", path)
            .unwrap();
        assert!(
            original
                .at("result/inventory_system/items")
                .unwrap()
                .children()
                .unwrap()
                .is_empty()
        );
        let mut absent = capture.state.clone();
        let mut loot = original.clone();
        loot.children_mut().unwrap().retain(|n| n.name != "result");
        absent
            .properties
            .replace_subtree("persist.raid.json", path, loot)
            .unwrap();
        let mut retained = capture.state.clone();
        let violations = dd_data::execution004::violations();
        {
            let _kernel = dd_data::execution004::enter();
            apply(&mut retained, &capture.game, &generated).unwrap();
            apply(&mut absent, &capture.game, &generated).unwrap();
        }
        assert_eq!(retained.rng.snapshot(), capture.state.rng.snapshot());
        assert_eq!(retained.rng.message_count(), 0);
        for name in retained.properties.coverage().keys() {
            assert!(
                retained.properties.export(name).unwrap()
                    == absent.properties.export(name).unwrap(),
                "empty-result equivalence: {name}"
            );
        }
        let item = retained
            .properties
            .subtree(
                "persist.raid.json",
                "/base_root/loot/result/inventory_system/items/0",
            )
            .unwrap();
        for variant in 0..8 {
            let mut state = capture.state.clone();
            let mut loot = original.clone();
            match variant {
                0 => loot
                    .at_mut("result/type")
                    .unwrap()
                    .set(Value::String("curio".into()))
                    .unwrap(),
                1 => loot
                    .at_mut("result/inventory_system/items")
                    .unwrap()
                    .children_mut()
                    .unwrap()
                    .push(item.clone()),
                2 => loot
                    .at_mut("owned_items/items")
                    .unwrap()
                    .children_mut()
                    .unwrap()
                    .push(item.clone()),
                3 => loot
                    .at_mut("queue_items/items")
                    .unwrap()
                    .children_mut()
                    .unwrap()
                    .push(item.clone()),
                4 => loot
                    .at_mut("result")
                    .unwrap()
                    .children_mut()
                    .unwrap()
                    .push(Node::primitive("unobserved", Value::Bool(false))),
                5 => loot
                    .at_mut("result/inventory_system")
                    .unwrap()
                    .children_mut()
                    .unwrap()
                    .push(Node::object("unobserved", vec![])),
                6 => {
                    loot.at_mut("result")
                        .unwrap()
                        .children_mut()
                        .unwrap()
                        .retain(|n| n.name != "type");
                }
                _ => {}
            }
            state
                .properties
                .replace_subtree("persist.raid.json", path, loot)
                .unwrap();
            let mut input = Generated {
                codes: vec![],
                items: vec![],
                darkness_bonus: false,
            };
            if variant == 7 {
                //The retained result is popped only from a local copy. A
                //later unknown item cannot leave the actual state half changed.
                input.items.push(crate::loot::Item {
                    table: "unknown control".into(),
                    kind: "missing-class".into(),
                    id: "missing-item".into(),
                    amount: 1,
                });
            }
            let before = state.clone();
            {
                let _kernel = dd_data::execution004::enter();
                let reason = apply(&mut state, &capture.game, &input).unwrap_err();
                assert!(reason.contains("无法预测"), "control{variant}: {reason}");
            }
            assert_eq!(state.rng.snapshot(), before.rng.snapshot());
            assert_eq!(state.rng.message_count(), 0);
            for name in before.properties.coverage().keys() {
                assert!(
                    state.properties.export(name) == before.properties.export(name),
                    "control{variant}: {name}"
                );
            }
        }
        assert!(
            capture
                .state
                .properties
                .subtree("persist.raid.json", path)
                .unwrap()
                .at("queue")
                .unwrap()
                .children()
                .unwrap()
                .len()
                == 3
        );
        assert_eq!(dd_data::execution004::violations(), violations);
    }
}

pub(crate) fn apply_threshold(
    state: &mut BattleState, game: &GameData, generated: &Generated,
) -> Result<(), String> {
    apply_result(state, game, generated, "threshold")
}
