//! Original Party/Inventory semantics with exact slot correspondence. These
//! fields are input components; unknown battle mechanisms are still unavailable.
use crate::{
    battle_state::BattleState,
    native_dson::Document,
    native_runtime::{BAG_STRIDE, RuntimeInput},
    native_schema::{Projection, Schema, Value},
    native_tree::{Node, Tree},
};
use serde::Serialize;
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};

fn value<'a>(p: &'a Projection, path: &str) -> Result<&'a Value, String> {
    p.known
        .get(path)
        .map(|v| &v.value)
        .ok_or_else(|| format!("无法预测: missing typed original party field {path}"))
}
fn u32_value(p: &Projection, path: &str) -> Result<u32, String> {
    if let Value::Uint32(v) = value(p, path)? {
        Ok(*v)
    } else {
        Err(format!("无法预测: {path} is not native uint32"))
    }
}
fn i32_value(p: &Projection, path: &str) -> Result<i32, String> {
    if let Value::Int32(v) = value(p, path)? {
        Ok(*v)
    } else {
        Err(format!("无法预测: {path} is not native int32"))
    }
}
fn shape(doc: &Document, path: &str, names: &[&str], all: bool) -> Result<(), String> {
    let fields = doc.children(path)?;
    let actual = fields
        .iter()
        .map(|v| v.name.as_str())
        .collect::<BTreeSet<_>>();
    let allowed = names.iter().copied().collect::<BTreeSet<_>>();
    if (all && actual != allowed) || !actual.is_subset(&allowed) {
        return Err(format!(
            "无法预测: unknown/missing original structure at {path}: {actual:?}"
        ));
    }
    Ok(())
}
fn numbered(doc: &Document, path: &str) -> Result<Vec<String>, String> {
    doc.children(path)?
        .iter()
        .enumerate()
        .map(|(i, v)| {
            if v.name != i.to_string() || !v.object {
                return Err(format!("无法预测: nonsequential original array at {path}"));
            }
            Ok(v.path.clone())
        })
        .collect()
}
fn word(raw: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap())
}
fn pointer(raw: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(raw[offset..offset + 8].try_into().unwrap())
}
fn inline(raw: &[u8], start: usize, end: usize) -> Result<String, String> {
    let bytes = &raw[start..end];
    let length = bytes
        .iter()
        .position(|v| *v == 0)
        .ok_or("无法预测: unterminated native item identity")?;
    std::str::from_utf8(&bytes[..length])
        .map(str::to_owned)
        .map_err(|e| e.to_string())
}

type SavedStack<'a> = (&'a String, &'a String, i32, bool);
type LiveStack = (String, String, i32);

fn align_repacked_stacks(
    items: &[Node],
    saved: &[SavedStack<'_>],
    live: &[LiveStack],
) -> Result<Option<Vec<Node>>, String> {
    let mut saved_groups = BTreeMap::<_, Vec<_>>::new();
    let mut live_groups = BTreeMap::<_, Vec<_>>::new();
    for (index, (kind, id, amount, _)) in saved.iter().enumerate() {
        saved_groups.entry((kind.as_str(), id.as_str())).or_default().push((index, *amount));
    }
    for (index, (kind, id, amount)) in live.iter().enumerate() {
        live_groups.entry((kind.as_str(), id.as_str())).or_default().push((index, *amount));
    }
    if live_groups.keys().any(|key| !saved_groups.contains_key(key)) {
        return Ok(None);
    }

    let mut updated = vec![None; live.len()];
    for ((kind, id), mut original) in saved_groups {
        let current = live_groups.get(&(kind, id)).map(Vec::as_slice).unwrap_or_default();
        if crate::trinket_events::depletes_in_bag(kind, id) && original.len() > current.len()
            && original.iter().chain(current).all(|&(_, amount)| amount == 1)
        {
            // Native quantity removal starts at the first matching slot.
            original.drain(..original.len() - current.len());
        }
        let mut by_amount = current.to_vec();
        original.sort_by_key(|&(_, count)| count);
        by_amount.sort_by_key(|&(_, count)| count);
        if original.iter().map(|row| row.1).eq(by_amount.iter().map(|row| row.1)) {
            for ((from, _), (to, _)) in original.into_iter().zip(by_amount) {
                updated[to] = Some(items[from].clone());
            }
            continue;
        }

        // An item discarded in combat can still appear in the last Raid save.
        // With no surviving stack, there is no saved metadata to carry forward.
        if current.is_empty() {
            continue;
        }

        let template = &items[original[0].0];
        let total = |rows: &[(usize, i32)]| rows.iter().map(|row| i64::from(row.1)).sum::<i64>();
        let ordinary = matches!(kind, "supply" | "provision" | "gem" | "gold" | "heirloom")
            && template.at("/locking_condition").is_err()
            && template.at("/triggers_remaining").is_err()
            && template.at("/quest_uses_remaining").is_err();
        if ordinary {
            if total(current) > total(&original) {
                return Ok(None);
            }
        } else {
            // For items with state, only accept removal of whole stacks.
            // A surviving stack must keep its quantity and shared metadata.
            let mut counts = original.iter().map(|&(_, amount)| amount);
            for &(_, amount) in &by_amount {
                if !counts.any(|saved_amount| saved_amount == amount) {
                    return Ok(None);
                }
            }
        }
        let metadata = |node: &Node| -> Result<Vec<Node>, String> {
            Ok(node.children()?.iter().filter(|child| child.name != "amount").cloned().collect())
        };
        let expected = metadata(template)?;
        for &(index, _) in &original {
            let actual = metadata(&items[index])?;
            if actual.len() != expected.len()
                || !actual.iter().zip(&expected).all(|(left, right)| left.same_values(right))
            {
                return Ok(None);
            }
        }
        for &(index, amount) in current {
            let mut item = template.clone();
            item.at_mut("/amount")?.set(Value::Int32(amount))?;
            updated[index] = Some(item);
        }
    }
    Ok(updated.into_iter().enumerate().map(|(index, item)| {
        item.map(|mut item| {
            item.name = index.to_string();
            item
        })
    }).collect())
}

pub(crate) fn reconcile_steam_consumables(tree: &mut Tree, runtime: &RuntimeInput) -> Result<(), String> {
    let items = tree.at_mut("/base_root/party/inventory/items")?.children_mut()?;
    let native = runtime
        .bag_raw
        .chunks_exact(BAG_STRIDE)
        .filter(|raw| word(raw, 0) as i32 > 0).collect::<Vec<_>>();
    let live = native.iter()
        .map(|raw| Ok((inline(raw, 4, 0x44)?, inline(raw, 0x48, 0x88)?, word(raw, 0) as i32)))
        .collect::<Result<Vec<_>, String>>()?;
    align_steam_stacks(items, &live)?;
    if items.len() != live.len() {
        return Ok(()); // Native import will report the original mismatch.
    }
    for ((item, (kind, id, amount)), raw) in items.iter_mut().zip(&live).zip(native) {
        if crate::trinket_events::depletes_in_bag(kind, id)
            && item.at("id")?.value()? == &Value::String(id.clone())
            && item.at("type")?.value()? == &Value::String(kind.clone())
            && item.at("amount")?.value()? == &Value::Int32(*amount)
        {
            let count = word(raw, 0xd0) as i32;
            if count < 0 {
                return Err("无法预测: missing original bag trinket counter".into());
            }
            item.at_mut("triggers_remaining")?.set(Value::Int32(count))?;
        }
    }
    Ok(())
}

fn align_steam_stacks(items: &mut Vec<Node>, live: &[LiveStack]) -> Result<(), String> {
    let mut saved = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        if item.name != index.to_string() {
            return Ok(());
        }
        let (Value::String(id), Value::String(kind), Value::Int32(amount)) = (
            item.at("/id")?.value()?,
            item.at("/type")?.value()?,
            item.at("/amount")?.value()?,
        ) else {
            return Ok(());
        };
        let consumable = crate::route_search::supplies::is_combat_supply(kind, id)
            || crate::trinket_events::depletes_in_bag(kind, id);
        saved.push((kind, id, *amount, consumable));
    }
    let matches = |i: usize, j: usize| live.get(j).is_some_and(|(kind, id, amount)| {
        let (saved_kind, saved_id, saved_amount, consumable) = saved[i];
        kind == saved_kind && id == saved_id
            && (*amount == saved_amount || consumable && *amount < saved_amount)
    });
    if saved.len() == live.len() && saved.iter().zip(live).all(|((kind, id, amount, _), row)|
        (*kind, *id, *amount) == (&row.0, &row.1, row.2)) {
        return Ok(());
    }
    if let Some(repacked) = align_repacked_stacks(items, &saved, live)? {
        *items = repacked;
        return Ok(());
    }
    // More than one stack may have the same ID. Match the entire ordered bag
    // before accepting a partial decrement or removal of a depleted stack.
    let mut aligned = vec![vec![false; live.len() + 1]; saved.len() + 1];
    aligned[saved.len()][live.len()] = true;
    for i in (0..saved.len()).rev() {
        for j in (0..=live.len()).rev() {
            aligned[i][j] = (matches(i, j) && aligned[i + 1][j + 1])
                || (saved[i].3 && aligned[i + 1][j]);
        }
    }
    if !aligned[0][0] {
        return Ok(());
    }
    let mut j = 0;
    let mut updated = Vec::with_capacity(live.len());
    for (i, item) in items.iter().enumerate() {
        if matches(i, j) && aligned[i + 1][j + 1] {
            let mut item = item.clone();
            item.at_mut("/amount")?.set(Value::Int32(live[j].2))?;
            item.name = j.to_string();
            updated.push(item);
            j += 1;
        }
    }
    *items = updated;
    Ok(())
}
pub(crate) fn remove_bag_item(state: &mut BattleState, item_type: &str, id: &str, index: Option<usize>) -> Result<(), String> {
    const PATH: &str = "/base_root/party/inventory/items";
    const DOCUMENT: &str = "persist.raid.json";
    let mut party = (*state.party).clone();
    let slots = party.slots_mut();
    let slot = slots.iter_mut().find(|slot| index.is_none_or(|index| slot.index == index)
        && slot.item.as_ref().is_some_and(|item| item.item_type == item_type && item.id == id && item.amount > 0))
        .ok_or("没有剩余的指定补给")?;
    let item = slot.item.as_mut().unwrap();
    let index = item.original_saved_index;
    let mut inventory = state.properties.subtree(DOCUMENT, PATH)?;
    let rows = inventory.children_mut()?;
    let row = rows.get_mut(index).ok_or("补给的物理槽位与存档不一致")?;
    if row.at("type")?.value()? != &Value::String(item_type.into())
        || row.at("id")?.value()? != &Value::String(id.into())
        || row.at("amount")?.value()? != &Value::Int32(item.amount)
    {
        return Err("补给的数量与存档不一致".into());
    }
    item.amount -= 1;
    slot.original_amount = item.amount;
    if item.amount == 0 {
        slot.item = None;
        rows.remove(index);
        for (position, row) in rows.iter_mut().enumerate().skip(index) {
            row.name = position.to_string();
        }
        for item in slots.iter_mut().filter_map(|slot| slot.item.as_mut()) {
            if item.original_saved_index > index { item.original_saved_index -= 1; }
        }
    } else {
        let remaining = Value::Int32(item.amount);
        row.at_mut("amount")?.set(remaining.clone())?;
        item.fields.insert("amount".into(), remaining);
    }
    state.properties.replace_subtree(DOCUMENT, PATH, inventory)?;
    state.party = Arc::new(party);
    Ok(())
}

pub(crate) fn set_bag_trigger_count(state: &mut BattleState, index: usize, count: i32) -> Result<(), String> {
    let mut party = (*state.party).clone();
    let item = party.slots_mut().iter_mut().find(|slot| slot.index == index)
        .and_then(|slot| slot.item.as_mut()).ok_or("original bag trinket slot absent")?;
    let property = "triggers_remaining";
    if !matches!(item.fields.get(property), Some(Value::Int32(n)) if *n >= 0) || count < 0 {
        return Err("无法预测: invalid bag trinket counter write".into());
    }
    let value = Value::Int32(count);
    let path = format!("/base_root/party/inventory/items/{}/{property}", item.original_saved_index);
    state.properties.set("persist.raid.json", &path, value.clone())?;
    item.fields.insert(property.into(), value);
    state.party = Arc::new(party);
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Item {
    pub id: String,
    pub item_type: String,
    pub amount: i32,
    pub original_saved_index: usize,
    pub fields: BTreeMap<String, Value>,
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Slot {
    pub index: usize,
    pub original_amount: i32,
    pub item: Option<Item>,
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatisticParameter {
    pub parameter_type: u32,
    pub data_type: u32,
    pub data: Value,
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Statistic {
    pub value: Value,
    pub time_stamp: Value,
    pub parameters: Vec<StatisticParameter>,
}
const HERO_ORDER: &str = "/base_root/party/heroes";

/// The imported projection includes the whole raid. Movement only replaces
/// one field. Keep the entire projection available to readers and exporters
/// without cloning every saved value and its provenance on every move.
#[derive(Debug, Clone)]
pub struct PartyFields {
    original: Arc<Projection>,
    order: Option<Vec<u32>>,
    current: std::sync::OnceLock<Arc<Projection>>,
}

impl PartyFields {
    fn new(original: Projection) -> Self {
        Self { original: Arc::new(original), order: None, current: Default::default() }
    }

    fn set_order(&mut self, order: &[u32], missing: &'static str) -> Result<(), String> {
        let field = self.original.known.get(HERO_ORDER).ok_or(missing)?;
        self.order = match &field.value {
            Value::Words(initial) if initial == order => None,
            _ => Some(order.to_vec()),
        };
        self.current.take();
        Ok(())
    }
}

impl std::ops::Deref for PartyFields {
    type Target = Projection;

    fn deref(&self) -> &Projection {
        let Some(order) = &self.order else { return &self.original };
        self.current.get_or_init(|| {
            let mut projection = (*self.original).clone();
            // set_order validated this key in the immutable original.
            projection.known.get_mut(HERO_ORDER).unwrap().value = Value::Words(order.clone());
            Arc::new(projection)
        })
    }
}

impl PartialEq for PartyFields {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.original, &other.original) {
            self.order == other.order
        } else {
            **self == **other
        }
    }
}

impl Serialize for PartyFields {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(serializer)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Party {
    pub heroes: Vec<u32>,
    pub start_heroes_size: u32,
    pub moving_left: bool,
    pub retreat_room: [u8; 4],
    pub hunger_room_buffer: i32,
    pub slots: Arc<[Slot]>,
    pub statistics: Arc<BTreeMap<String, Vec<Statistic>>>,
    pub fields: PartyFields,
}
impl Party {
    pub(crate) fn slots_mut(&mut self) -> &mut [Slot] {
        Arc::make_mut(&mut self.slots)
    }

    pub(crate) fn set_heroes(&mut self, order: Vec<u32>, missing: &'static str) -> Result<(), String> {
        self.fields.set_order(&order, missing)?;
        self.heroes = order;
        Ok(())
    }

    pub fn import(doc: &Document, runtime: &RuntimeInput) -> Result<Self, String> {
        let fields = Schema::registered()?.project(doc);
        Self::import_inner(doc, runtime, fields, false)
    }
    pub fn import_raid(
        doc: &Document,
        runtime: &RuntimeInput,
        observed: &Projection,
    ) -> Result<Self, String> {
        Self::import_inner(doc, runtime, observed.clone(), true)
    }
    fn import_inner(
        doc: &Document,
        runtime: &RuntimeInput,
        fields: Projection,
        raid: bool,
    ) -> Result<Self, String> {
        if runtime.parties.len() != 2
            || runtime.bag_raw.len() != runtime.bag_vector.count as usize * BAG_STRIDE
        {
            return Err("无法预测: incomplete native runtime party/inventory".into());
        }
        let schema = Schema::registered()?;
        fields
            .require_all_scalar_types()
            .map_err(|e| format!("无法预测: unknown/invalid original Party field: {e:?}"))?;
        if fields.export(doc)? != doc.rebuild()? {
            return Err("无法预测: typed Party reconstruction differs".into());
        }
        if !raid {
            shape(
                doc,
                "/base_root",
                &["version", "party", "stat_database"],
                true,
            )?;
        }
        shape(
            doc,
            "/base_root/party",
            &[
                "IsMovingLeft()",
                "retreat_room",
                "heroes",
                "start_heroes_size",
                "inventory",
                "hunger_room_buffer",
            ],
            true,
        )?;
        shape(doc, "/base_root/party/inventory", &["items"], true)?;
        let Value::Words(heroes) = value(&fields, "/base_root/party/heroes")? else {
            return Err("无法预测: missing original party identities".into());
        };
        let actual = runtime.parties[0]
            .slots
            .iter()
            .map(|v| {
                v.as_ref()
                    .map(|v| v.guid)
                    .ok_or("无法预测: absent original Hero party member".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if *heroes != actual {
            return Err("无法预测: original Party GUID order / runtime differs".into());
        }
        let Value::Bool(moving_left) = value(&fields, "/base_root/party/IsMovingLeft()")? else {
            return Err("无法预测: moving-left type".into());
        };
        let Value::Bytes4(retreat_room) = value(&fields, "/base_root/party/retreat_room")? else {
            return Err("无法预测: retreat token type".into());
        };
        let saved = numbered(doc, "/base_root/party/inventory/items")?;
        let mut used = 0;
        let mut slots = vec![];
        for (index, raw) in runtime.bag_raw.chunks_exact(BAG_STRIDE).enumerate() {
            let amount = word(raw, 0) as i32;
            if amount <= 0 {
                slots.push(Slot {
                    index,
                    original_amount: amount,
                    item: None,
                });
                continue;
            }
            let path = saved
                .get(used)
                .ok_or("无法预测: original inventory omitted positive slot")?;
            shape(
                doc,
                path,
                &[
                    "id",
                    "type",
                    "amount",
                    "locking_condition",
                    "unlocked",
                    "triggers_remaining",
                    "quest_uses_remaining",
                    "used_during_quest",
                    "added_buffs",
                    "hero_name",
                    "previous_trinket_id",
                    "did_transform",
                    "trinkets_gained_count",
                ],
                false,
            )?;
            let id = inline(raw, 0x48, 0x88)?;
            let item_type = inline(raw, 4, 0x44)?;
            // The original saver admits positive counts with at least one
            // identity hash. Empty IDs are valid for provision/gold classes.
            if word(raw, 0x44) | word(raw, 0x88) == 0
                || !id.is_ascii()
                || !item_type.is_ascii()
                || word(raw, 0x44) != dd_data::dson013::hash(&item_type)
                || word(raw, 0x88) != dd_data::dson013::hash(&id)
                || value(&fields, &format!("{path}/id"))? != &Value::String(id.clone())
                || value(&fields, &format!("{path}/type"))? != &Value::String(item_type.clone())
                || i32_value(&fields, &format!("{path}/amount"))? != amount
            {
                return Err(format!(
                    "无法预测: original inventory identity/count differs at slot {index}"
                ));
            }
            for (name, offset) in [("triggers_remaining", 0xd0), ("quest_uses_remaining", 0xd4)] {
                let raw_value = word(raw, offset) as i32;
                let observed = fields.known.get(&format!("{path}/{name}"));
                if (raw_value >= 0 && observed.map(|v| &v.value) != Some(&Value::Int32(raw_value)))
                    || (raw_value < 0 && observed.is_some())
                {
                    return Err(format!(
                        "无法预测: conditional native {name} differs at slot {index}"
                    ));
                }
            }
            for (name, start, end) in [
                ("hero_name", 0xf8, 0x178),
                ("previous_trinket_id", 0x178, 0x378),
            ] {
                if value(&fields, &format!("{path}/{name}"))?
                    != &Value::String(inline(raw, start, end)?)
                {
                    return Err(format!("无法预测: native {name} differs at slot {index}"));
                }
            }
            for (name, offset, required) in [
                ("did_transform", 0x378, true),
                ("used_during_quest", 0xd8, (word(raw, 0xd4) as i32) >= 0),
            ] {
                if required
                    && (raw[offset] > 1
                        || value(&fields, &format!("{path}/{name}"))?
                            != &Value::Bool(raw[offset] != 0))
                {
                    return Err(format!("无法预测: native {name} differs at slot {index}"));
                }
                if !required && fields.known.contains_key(&format!("{path}/{name}")) {
                    return Err(format!(
                        "无法预测: unexpected conditional {name} at slot {index}"
                    ));
                }
            }
            let Value::Words(added) = value(&fields, &format!("{path}/added_buffs"))? else {
                return Err("无法预测: native added-buff vector type".into());
            };
            let begin = pointer(raw, 0xe0);
            let end = pointer(raw, 0xe8);
            if begin.checked_add(added.len() as u64 * 4) != Some(end) || (begin == 0 && end != 0) {
                return Err(format!(
                    "无法预测: added-buff vector count differs at slot {index}"
                ));
            }
            let locking = format!("{path}/locking_condition");
            if doc.fields.iter().any(|f| f.path == locking) {
                shape(doc, &locking, &["achievements", "prestige"], false)?;
                if doc.children(&locking)?.is_empty() {
                    return Err("无法预测: empty original locking condition".into());
                }
                for (object, count, field) in [
                    ("achievements", "num_achievements", "achievement"),
                    ("prestige", "num_prestiges", "prestige"),
                ] {
                    let object_path = format!("{locking}/{object}");
                    if doc.fields.iter().any(|f| f.path == object_path) {
                        let n = u32_value(&fields, &format!("{object_path}/{count}"))? as usize;
                        let children = doc.children(&object_path)?;
                        if n == 0 || children.len() != n + 1 || children[0].name != count {
                            return Err("无法预测: native locking condition count differs".into());
                        }
                        for (i, child) in children[1..].iter().enumerate() {
                            if child.name != i.to_string() || !child.object {
                                return Err(
                                    "无法预测: native locking condition index differs".into()
                                );
                            }
                            shape(doc, &child.path, &[field], true)?;
                        }
                    }
                }
            }
            if u32_value(&fields, &format!("{path}/trinkets_gained_count"))? != word(raw, 0x37c) {
                return Err(format!(
                    "无法预测: native trinket gain count differs at slot {index}"
                ));
            }
            let prefix = format!("{path}/");
            let item_fields = fields
                .known
                .iter()
                .filter_map(|(key, v)| {
                    key.strip_prefix(&prefix)
                        .map(|s| (s.to_string(), v.value.clone()))
                })
                .collect();
            slots.push(Slot {
                index,
                original_amount: amount,
                item: Some(Item {
                    id,
                    item_type,
                    amount,
                    original_saved_index: used,
                    fields: item_fields,
                }),
            });
            used += 1;
        }
        if used != saved.len() {
            return Err("无法预测: original inventory contains extra saved items".into());
        }
        let root = "/base_root/stat_database";
        let categories = doc.children(root)?;
        if categories
            .iter()
            .map(|v| &v.name)
            .ne(schema.statistic_categories.iter())
        {
            return Err("无法预测: original statistic category order/names differ".into());
        }
        let mut statistics = BTreeMap::new();
        for category in categories {
            let path = &category.path;
            shape(doc, path, &["count", "entries"], true)?;
            let entries = numbered(doc, &format!("{path}/entries"))?;
            if i32_value(&fields, &format!("{path}/count"))? != entries.len() as i32 {
                return Err(format!("无法预测: statistic count differs at {path}"));
            }
            let mut values = vec![];
            for path in entries {
                shape(
                    doc,
                    &path,
                    &["value", "time_stamp", "count", "parameters"],
                    true,
                )?;
                let parameters = numbered(doc, &format!("{path}/parameters"))?;
                if u32_value(&fields, &format!("{path}/count"))? != parameters.len() as u32 {
                    return Err(format!(
                        "无法预测: statistic parameter count differs at {path}"
                    ));
                }
                let parameters = parameters
                    .iter()
                    .map(|p| {
                        shape(doc, p, &["type", "data_type", "data"], true)?;
                        Ok(StatisticParameter {
                            parameter_type: u32_value(&fields, &format!("{p}/type"))?,
                            data_type: u32_value(&fields, &format!("{p}/data_type"))?,
                            data: value(&fields, &format!("{p}/data"))?.clone(),
                        })
                    })
                    .collect::<Result<_, String>>()?;
                values.push(Statistic {
                    value: value(&fields, &format!("{path}/value"))?.clone(),
                    time_stamp: value(&fields, &format!("{path}/time_stamp"))?.clone(),
                    parameters,
                });
            }
            statistics.insert(category.name.clone(), values);
        }
        Ok(Self {
            heroes: heroes.clone(),
            start_heroes_size: u32_value(&fields, "/base_root/party/start_heroes_size")?,
            moving_left: *moving_left,
            retreat_room: *retreat_room,
            hunger_room_buffer: i32_value(&fields, "/base_root/party/hunger_room_buffer")?,
            slots: slots.into(),
            statistics: Arc::new(statistics),
            fields: PartyFields::new(fields),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_schema::{Kind, Known};

    fn projection(order: Vec<u32>) -> Projection {
        let field = Known {
            kind: Kind::Words,
            value: Value::Words(order),
            source_calls: vec!["source".into()],
        };
        Projection {
            known: BTreeMap::from([(HERO_ORDER.into(), field)]),
            unknown: vec![],
            invalid: vec![],
        }
    }

    #[test]
    fn hero_order_isolated_across_forks_and_round_trips() {
        let original = PartyFields::new(projection(vec![1, 2]));
        let mut moved = original.clone();
        moved.set_order(&[2, 1], "missing").unwrap();
        assert_ne!(moved, original);
        assert!(moved.current.get().is_none());
        let mut fallen = moved.clone();
        let serialize = |v: &PartyFields| serde_json::to_value(v).unwrap();
        assert_eq!(serialize(&moved), serde_json::to_value(projection(vec![2, 1])).unwrap());
        assert_eq!(moved, PartyFields::new(projection(vec![2, 1])));
        fallen.set_order(&[2], "missing").unwrap();
        assert_eq!(fallen.known[HERO_ORDER].value, Value::Words(vec![2]));
        assert_eq!(moved.known[HERO_ORDER].value, Value::Words(vec![2, 1]));
        moved.set_order(&[1, 2], "missing").unwrap();
        assert_eq!(moved, original);
        assert_eq!(serialize(&moved), serialize(&original));
        assert!(moved.current.get().is_none());
        let mut invalid = projection(vec![]);
        invalid.known.clear();
        assert_eq!(PartyFields::new(invalid).set_order(&[], "missing").unwrap_err(), "missing");
    }
}
