//! Original pending battle loot component. This is separate from victory
//! state cleanup: neither a matching prefix nor generated items certify T3.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Properties, Side},
    memory_state::Node,
    native_schema::Value,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Journal {
    raid_read: BTreeSet<u32>,
    raid_unread: BTreeSet<u32>,
}

impl Journal {
    fn take_random(&mut self, min: u32, max: u32, rolled: u32) -> Option<u32> {
        let page = if self.raid_unread.contains(&rolled) {
            rolled
        } else {
            self.raid_unread.range(min..=rolled).next_back()
                .or_else(|| self.raid_unread.range(rolled..=max).next())
                .copied()?
        };
        self.take(page);
        Some(page)
    }

    fn take(&mut self, page: u32) {
        self.raid_read.insert(page);
        self.raid_unread.remove(&page);
    }
}

fn journal_page(
    data: &Json,
    state: &mut BattleState,
    journal: Option<&mut Journal>,
) -> Result<Option<u32>, String> {
    let journal = journal.ok_or("无法预测: loot entry journal_page not aligned")?;
    let index = |name: &str| {
        data[name].as_u64().and_then(|n| i32::try_from(n).ok())
            .ok_or("无法预测: invalid journal page index")
    };
    let fields = data.as_object().ok_or("无法预测: invalid journal loot definition")?;
    if fields.len() == 1 && fields.contains_key("specific_page_index") {
        let page = index("specific_page_index")? as u32;
        if journal.raid_read.contains(&page) {
            return Ok(None);
        }
        journal.take(page);
        return Ok(Some(page));
    }
    if fields.len() != 2 || !fields.contains_key("min_page_index") || !fields.contains_key("max_page_index") {
        return Err("无法预测: special journal page loot definition".into());
    }
    let min = index("min_page_index")?;
    let max = index("max_page_index")?;
    let rolled = state.rng.draw(
        "Rules", "Steam journal page inclusive range (61ad7d)", Call::IntRange(min, max),
    )?.parse::<u32>()?;
    Ok(journal.take_random(min as u32, max as u32, rolled))
}

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub table: String,
    pub kind: String,
    pub id: String,
    pub amount: i32,
}
#[derive(Clone, Debug, Serialize)]
pub struct Generated {
    pub codes: Vec<String>,
    pub items: Vec<Item>,
    pub darkness_bonus: bool,
}
// One cache belongs to one captured battle. The game data, district, dungeon,
// difficulty, DLC, journal and observed trinket ownership are fixed at its root.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RollKey {
    rules: u32,
    codes: Vec<String>,
    darkness_row: usize,
    hero_count: usize,
    present_heroes: Vec<u32>,
}
#[derive(Debug)]
struct CachedRoll {
    generated: Generated,
    rules_after: u32,
    messages: u64,
}
type RollCell = std::sync::Arc<std::sync::OnceLock<Result<CachedRoll, String>>>;
#[derive(Debug, Default)]
pub(crate) struct RollCache(std::sync::Mutex<BTreeMap<RollKey, RollCell>>);

pub(crate) struct Library {
    tables: BTreeMap<String, Vec<Json>>,
    darkness: Json,
}
fn text<'a>(v: &'a Json, name: &str) -> Result<&'a str, String> {
    v[name]
        .as_str()
        .ok_or_else(|| format!("无法预测: original loot {name} missing"))
}
impl Library {
    pub(crate) fn load(game: &GameData) -> Result<std::sync::Arc<Self>, String> {
        game.overlay
            .cached("shadow004:loot", &[], || Self::build(game))
    }
    fn build(game: &GameData) -> Result<Self, String> {
        let court = game
            .overlay
            .config
            .packages
            .iter()
            .any(|p| p == "crimson_court");
        let mut tables: BTreeMap<String, Vec<Json>> = BTreeMap::new();
        let districts = game.overlay.config.packages.iter().any(|p| p == "districts");
        let mut darkness = None;
        for path in game
            .overlay
            .paths
            .keys()
            .filter(|p| p.starts_with("loot/") && p.ends_with("loot.json"))
        {
            for layer in game.overlay.sources(path) {
                let bytes = game.overlay.read_initial_source(path, layer)?;
                let raw: Json = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                if let Some(rows) = raw.get("loot_tables") {
                    for row in rows.as_array().ok_or("invalid loot table array")? {
                        let id = text(row, "id")?;
                        if districts && id == "BLUEPRINT" && row["difficulty"] == 0
                            && row["dungeon"] == ""
                            && (path != "loot/blueprint_overrides.loot.json"
                                || game.overlay.layers[layer].id != "package:districts:0")
                        {
                            continue;
                        }
                        // The enabled Court's common override is already an
                        // explicit data-source selection in dd-data. Original
                        // library vectors are retained separately as evidence.
                        if court
                            && ["A", "S"].contains(&id)
                            && row["difficulty"] == 0
                            && row["dungeon"] == ""
                            && (path != "loot/common_overrides.loot.json"
                                || game.overlay.layers[layer].id != "package:crimson_court:0")
                        {
                            continue;
                        }
                        let values = tables.entry(id.into()).or_default();
                        if !values.contains(row) {
                            values.push(row.clone());
                        }
                    }
                }
                if let Some(rows) = raw.get("darkness_bonuses") {
                    if darkness.as_ref().is_some_and(|old| old != rows) {
                        return Err("无法预测: conflicting loot darkness definitions".into());
                    }
                    darkness = Some(rows.clone());
                }
            }
        }
        Ok(Self {
            tables,
            darkness: darkness.ok_or("无法预测: loot darkness data absent")?,
        })
    }
    fn table<'a>(&'a self, state: &BattleState, id: &str) -> Result<&'a Json, String> {
        let mut found = vec![];
        let heroes = state
            .actors
            .iter()
            .filter(|a| a.key.side == Side::Heroes)
            .count() as u64;
        for row in self
            .tables
            .get(id)
            .ok_or_else(|| format!("无法预测: loot table {id} absent"))?
        {
            let difficulty = row["difficulty"]
                .as_u64()
                .ok_or("invalid loot difficulty")?;
            let dungeon = text(row, "dungeon")?;
            if (difficulty != 0 && difficulty != state.context.difficulty as u64)
                || (!dungeon.is_empty() && dungeon != state.context.dungeon)
            {
                continue;
            }
            if row
                .as_object()
                .ok_or("invalid loot definition")?
                .keys()
                .any(|key| {
                    ![
                        "id",
                        "difficulty",
                        "dungeon",
                        "entries",
                        "min_hero_count",
                        "max_hero_count",
                    ]
                    .contains(&key.as_str())
                })
            {
                return Err("无法预测: special loot definition predicates".into());
            }
            let minimum = row
                .get("min_hero_count")
                .map(|v| v.as_u64().ok_or("invalid loot minimum"))
                .transpose()?
                .unwrap_or(0);
            let maximum = row
                .get("max_hero_count")
                .map(|v| v.as_u64().ok_or("invalid loot maximum"))
                .transpose()?
                .unwrap_or(u32::MAX as u64);
            if minimum <= heroes && heroes <= maximum {
                found.push(row);
            }
        }
        if found.len() != 1 {
            return Err(format!(
                "无法预测: ambiguous/ineligible native loot table {id}"
            ));
        }
        Ok(found[0])
    }
    fn draw(
        &self,
        state: &mut BattleState,
        game: &GameData,
        id: &str,
        items: &mut Vec<Item>,
        stack: &mut Vec<String>,
        journal: &mut Option<Journal>,
    ) -> Result<bool, String> {
        if stack.iter().any(|s| s == id) {
            return Err("无法预测: recursive loot table cycle".into());
        }
        stack.push(id.into());
        let table = self.table(state, id)?;
        let rows = table["entries"].as_array().ok_or("invalid loot entries")?;
        let mut sum = 0.0f32;
        let mut weights = vec![];
        for row in rows {
            if row
                .as_object()
                .ok_or("invalid loot entry")?
                .keys()
                .any(|k| !["type", "chances", "data"].contains(&k.as_str()))
            {
                return Err("无法预测: additional loot entry predicates".into());
            }
            let w = row["chances"]
                .as_u64()
                .ok_or("无法预测: loot weight outside native integer form")?
                as f32;
            if w > 0.0 {
                sum += w;
                weights.push((row, w));
            }
        }
        if !sum.is_finite() || sum <= 0.0 {
            return Err("无法预测: empty native loot distribution".into());
        }
        while !weights.is_empty() {
            let u = state
                .rng
                .draw(
                    "Rules",
                    format_args!("loot table {id} weighted entry (4310e0)"),
                    Call::Uniform,
                )?
                .parse::<f32>()
                .map_err(|e| e.to_string())?;
            let sample = u * sum;
            let mut cumulative = 0.0f32;
            let index = weights.iter().position(|(_, weight)| {
                cumulative += weight;
                cumulative > sample
            }).unwrap_or(weights.len() - 1);
            let (selected, removed_weight) = weights.remove(index);
            sum -= removed_weight;
            if self.draw_entry(state, game, id, selected, items, stack, journal)? {
                stack.pop();
                return Ok(true);
            }
        }
        stack.pop();
        Ok(false)
    }

    fn draw_entry(
        &self,
        state: &mut BattleState,
        game: &GameData,
        id: &str,
        selected: &Json,
        items: &mut Vec<Item>,
        stack: &mut Vec<String>,
        journal: &mut Option<Journal>,
    ) -> Result<bool, String> {
        match text(selected, "type")? {
            "nothing" => {}
            "table" => return self.draw(state, game, text(&selected["data"], "table")?, items, stack, journal),
            "journal_page" => {
                let Some(page) = journal_page(&selected["data"], state, journal.as_mut())? else {
                    // The original selection removes this entry before retrying.
                    return Ok(false);
                };
                items.push(Item {
                    table: id.into(),
                    kind: "journal_page".into(),
                    id: page.to_string(),
                    amount: 1,
                });
            }
            "trinket" => {
                let data = &selected["data"];
                if data
                    .as_object()
                    .is_none_or(|o| o.len() != 1 || !o.contains_key("rarity"))
                {
                    return Err("无法预测: special trinket loot definition".into());
                }
                let rarity = text(data, "rarity")?;
                let bound = state.steam_qualification.as_ref();
                let fallen_equipment = bound.map(|bound| bound.fallen_equipment(state))
                    .transpose()?.unwrap_or_default();
                let pool = crate::trinket_loot::candidates(
                    game,
                    &state.context.saved_dlc_metadata,
                    rarity,
                    &state.context.dungeon,
                    bound.and_then(|bound| bound.trinket_catalog()),
                    bound.and_then(|bound| bound.trinket_ownership()),
                    &fallen_equipment,
                )?;
                if pool.is_empty() {
                    // Native trinket selection fails before drawing an index
                    // when the pool is empty. The table can retry its other entries.
                    return Ok(false);
                }
                let size = u32::try_from(pool.len()).map_err(|e| e.to_string())?;
                let index = state
                    .rng
                    .draw(
                        "Rules",
                        format_args!("loot trinket {rarity} original indexed pool (42fef6)"),
                        Call::IntN(size),
                    )?
                    .parse::<u32>()? as usize;
                let selected = pool
                    .get(index)
                    .ok_or("无法预测: native trinket index outside pool")?;
                items.push(Item {
                    table: id.into(),
                    kind: "trinket".into(),
                    id: selected.id.clone(),
                    amount: 1,
                });
            }
            "item" => {
                let data = &selected["data"];
                if data
                    .as_object()
                    .ok_or("invalid loot item")?
                    .keys()
                    .any(|k| !["type", "id", "amount"].contains(&k.as_str()))
                {
                    return Err("无法预测: special loot item definition".into());
                }
                let kind = text(data, "type")?;
                if !["gold", "gem", "heirloom", "provision", "supply", "estate", "shard"].contains(&kind) {
                    return Err(format!("无法预测: special generated loot item {kind}"));
                }
                let amount = data["amount"]
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .filter(|v| *v > 0)
                    .ok_or("无法预测: native loot item amount")?;
                items.push(Item {
                    table: id.into(),
                    kind: kind.into(),
                    id: text(data, "id")?.into(),
                    amount,
                });
            }
            other => return Err(format!("无法预测: loot entry {other} not aligned")),
        }
        Ok(true)
    }
}

/// Check living Courtyard set sources. Corpses and enemies that cannot drop
/// loot do not supply a draw. Other living enemies count for the tail gate.
pub(crate) fn has_courtyard_set_draw(
    state: &BattleState, game: &GameData, last_enemy_only: bool,
) -> Result<bool, String> {
    has_battle_draw(state, game, &["A_COURTYARD", "T_CC"], last_enemy_only, false)
}

/// Probe individual table-entry positions on a private RNG copy. Earlier drops
/// and death callbacks shift the position, so hits only guide legal action search.
pub(crate) fn courtyard_positions(
    state: &BattleState, game: &GameData, targets: &BTreeSet<String>, stop: impl Fn() -> bool,
) -> Result<(BTreeMap<u32, usize>, Vec<usize>), String> {
    let mut probe = state.clone();
    probe.loot_rolls = None;
    // One possible death order guides the search. Only actual victory confirms the item.
    let mut codes = Vec::new();
    for actor in state.actors.iter().rev().filter(|a| a.key.side == Side::Monsters
        && !a.is_corpse() && a.hero.is_none() && !state.input_context.loot_death_started.contains(&a.key)) {
        if state.hp(actor.key)? > 0.0 && state.properties.value(&actor.document,
            &format!("{}/can_spawn_loot", actor.path))? == &Value::Bool(true) {
            codes.extend(class_codes(game, &actor.class)?);
        }
    }
    if !codes.is_empty() { append_battle_codes(&mut probe.properties, codes)?; }
    let mut stream = dd_rng_exact::Minstd::from_state(state.rng.state("Rules")?)?;
    let mut offsets = BTreeMap::new();
    let mut hits = Vec::new();
    for offset in 0..4096 {
        if stop() { break; }
        let seed = stream.state();
        offsets.insert(seed, offset);
        probe.rng.apply_cached_search_draws("Rules", seed, 0)?;
        let reward = generate(&mut probe, game, &[])?;
        if reward.items.iter().any(|item| item.kind == "trinket" && targets.contains(&item.id)) {
            hits.push(offset);
        }
        stream.step();
    }
    Ok((offsets, hits))
}

pub(crate) fn has_courtier_draw(
    state: &BattleState, game: &GameData, last_enemy_only: bool,
) -> Result<bool, String> {
    // A Courtier killed earlier still contributes its table at victory.
    has_battle_draw(state, game, &["COURTIER", "T_COURTIER"], last_enemy_only, true)
}

pub(crate) fn goblet_in_drop_pool(state: &BattleState, game: &GameData) -> Result<bool, String> {
    let Some(bound) = state.steam_qualification.as_ref() else { return Ok(false); };
    Ok(crate::trinket_loot::candidates(
        game, &state.context.saved_dlc_metadata, "courtier", &state.context.dungeon,
        bound.trinket_catalog(), bound.trinket_ownership(), &BTreeMap::new(),
    )?.iter().any(|item| item.id == "tempting_goblet"))
}

fn has_battle_draw(
    state: &BattleState, game: &GameData, codes: &[&str], last_enemy_only: bool, include_queue: bool,
) -> Result<bool, String> {
    if state.route_loot_error.is_some() { return Ok(false); }
    let mut living = 0;
    let mut found = include_queue && pending_battle_codes(state)?.iter().any(|code| codes.contains(&code.as_str()));
    for actor in state.actors.iter().filter(|actor| {
        actor.key.side == Side::Monsters && !actor.is_corpse()
    }) {
        if state.hp(actor.key)? <= 0.0 {
            continue;
        }
        living += 1;
        if last_enemy_only && living > 1 {
            return Ok(false);
        }
        if actor.hero.is_none()
            && matches!(state.properties.value(&actor.document, &format!("{}/can_spawn_loot", actor.path)),
                Ok(Value::Bool(true)))
            && class_codes(game, &actor.class)?.iter().any(|code| codes.contains(&code.as_str()))
        {
            if !last_enemy_only {
                return Ok(true);
            }
            found = true;
        }
    }
    Ok(found && (!last_enemy_only || living == 1))
}

fn death_codes(
    state: &BattleState,
    game: &GameData,
    dead: &[ActorKey],
) -> Result<Vec<String>, String> {
    let mut codes = vec![];
    let mut deferred = Vec::new();
    let keys = if state.steam_qualification.is_some() && state.route_loot.is_some() {
        if dead.iter().any(|key| !state.actors.iter().any(|actor| actor.key == *key)
            && !(state.input_context.settled_result_deaths.contains(key)
                && state.input_context.loot_death_started.contains(key)))
        {
            return Err("loot victim absent".into());
        }
        // 5a7689–5a7a36 scans the remaining enemy array in reverse.
        // Actors already handled by 47e7c0 retain their earlier queue order.
        deferred.extend(state.actors.iter().rev().map(|actor| actor.key).filter(|key| dead.contains(key)));
        deferred.as_slice()
    } else {
        dead
    };
    for key in keys {
        if state.input_context.loot_death_started.contains(key) {
            continue;
        }
        let actor = state
            .actors
            .iter()
            .find(|a| a.key == *key)
            .ok_or("loot victim absent")?;
        let linked_death = state.input_context.linked_deaths.contains(key);
        if key.side != Side::Monsters || state.hp(*key)? > 0.0 && !linked_death {
            return Err("invalid loot victim".into());
        }
        if actor.is_corpse()
            || linked_death && !crate::monster_life::linked_death_option(game, actor, "does_spawn_loot")?
        {
            continue;
        }
        if state
            .properties
            .value(&actor.document, &format!("{}/can_spawn_loot", actor.path))?
            != &Value::Bool(true)
        {
            continue;
        }
        codes.extend(class_codes(game, &actor.class)?);
    }
    Ok(codes)
}

pub(crate) fn start_monster_death(state: &mut BattleState, game: &GameData, victim: &Actor) {
    if state.steam_qualification.is_none() || state.route_loot != Some(true)
        || state.route_loot_error.is_some() || victim.hero.is_some() || victim.is_corpse()
        || state.input_context.loot_death_started.contains(&victim.key)
    {
        return;
    }
    let result = (|| {
        let codes = death_codes(state, game, &[victim.key])?;
        if !codes.is_empty() && state.properties.value("persist.raid.json", "/base_root/raid_instance/type")?
            != &Value::String("wave".into())
        {
            append_battle_codes(&mut state.properties, codes)?;
        }
        Ok::<(), String>(())
    })();
    if let Err(reason) = result {
        state.route_loot_error = Some(reason);
    }
    // Native 47e7d6 prevents the phase-40 scan appending the codes again.
    state.input_context.loot_death_started.insert(victim.key);
}

pub(crate) fn class_codes(game: &GameData, class: &str) -> Result<Vec<String>, String> {
    let mut codes = Vec::new();
    for record in game.monster_document_ref(class)?.records_keyed("loot") {
        // The original class parser stores raid-finish quirks separately
        // from combat loot tables. Thing From the Stars defines both.
        if record.param("code").is_none() && record.param("raid_finish_quirk_class_id").is_some() {
            continue;
        }
        let code = dd_data::combat::text(record, "code")?;
        if code.is_empty() || code == "NONE"
            && record.param("count").is_some_and(|count| count.values.is_empty())
        {
            continue;
        }
        let count = dd_data::combat::text(record, "count")?
            .parse::<u32>()
            .map_err(|e| e.to_string())?;
        for _ in 0..count {
            codes.push(code.into());
        }
    }
    Ok(codes)
}

/// Native OnDeathStart appends each eligible class loot code before
/// changing its class. No RNG draws occur until the queue is drained.
pub(crate) fn append_nonterminal_deaths(
    state: &BattleState,
    game: &GameData,
    dead: &[ActorKey],
    properties: &mut Properties,
) -> Result<Option<&'static str>, String> {
    if state.route_loot == Some(false) || state.route_loot_error.is_some() {
        return Ok(None);
    }
    let codes = death_codes(state, game, dead)?;
    if codes.is_empty() {
        return Ok(None);
    }
    let quest = match state
        .properties
        .value("persist.raid.json", "/base_root/raid_instance/type")?
    {
        Value::String(value) => value,
        _ => return Err("无法预测: pending loot quest type".into()),
    };
    //5e3000 compares25f3134. Initializer5ffa0 hashes the exact word wave.
    if quest == "wave" {
        return Ok(None);
    }
    // P4/ordinary execution supports one new living Monster death at a time.
    // Do not guess the order of simultaneous heterogeneous death callbacks.
    let ordinary_deaths = dead
        .iter()
        .filter(|key| {
            state
                .actors
                .iter()
                .any(|actor| actor.key == **key && !actor.is_corpse()
                    && !state.input_context.linked_deaths.contains(key))
        })
        .count();
    // 5bc460–5bc53d walks the hit vector in order and 5bc031
    // runs OnDeathStart for each direct death. Deferred life-link deaths
    // are already appended in reverse enemy order by the later death scan.
    let ordered_steam_hits = state.steam_qualification.is_some() && state.route_loot.is_some()
        || state.input_context.steam_boss_rules && dead.iter().all(|key| {
        state.input_context.linked_deaths.contains(key)
            || matches!(state.input_context.monster_damage_written.get(key), Some((4 | 17, _)))
    });
    if ordinary_deaths > 1 && !ordered_steam_hits && codes.iter().any(|code| code != &codes[0]) {
        // This queue is first used at victory. Other rounds and their
        // combat RNG can still be projected with the drops marked unknown.
        return if state.route_loot == Some(true) {
            Ok(Some("同一行动击倒多只怪物，掉落入队顺序待验证"))
        } else {
            Err("无法预测: simultaneous pending-loot death order not aligned".into())
        };
    }
    append_battle_codes(properties, codes)?;
    Ok(None)
}

pub(crate) fn append_battle_codes(properties: &mut Properties, codes: Vec<String>) -> Result<(), String> {
    let path = "/base_root/loot/queue";
    let mut queue = properties.subtree("persist.raid.json", path)?;
    for (index, row) in queue.children()?.iter().enumerate() {
        if row.name != index.to_string()
            || row.children()?.len() != 1
            || row.children()?[0].name != "battle"
            || !matches!(row.children()?[0].value()?, Value::String(_))
        {
            return Err("无法预测: pending battle loot queue shape/order".into());
        }
    }
    for code in codes {
        let name = queue.children()?.len().to_string();
        queue.children_mut()?.push(Node::object(
            &name,
            vec![Node::primitive("battle", Value::String(code))],
        ));
    }
    properties.replace_subtree("persist.raid.json", path, queue)
}

pub(crate) fn hero_battle_codes(game: &GameData) -> Result<std::sync::Arc<BTreeMap<String, Vec<String>>>, String> {
    game.overlay.cached("shadow012:hero-battle-loot", &[], || {
        let mut classes = BTreeMap::new();
        for class in game.hero_ids() {
            let mut codes = Vec::new();
            for record in game.hero_document(class)?.records_keyed("extra_battle_loot") {
                let code = dd_data::combat::text(record, "code")?;
                let count = dd_data::combat::text(record, "count")?.parse::<u32>()
                    .ok().filter(|count| *count <= 1000).ok_or("无法预测: invalid Hero battle loot count")?;
                codes.extend(std::iter::repeat_n(code.to_owned(), count as usize));
            }
            if !codes.is_empty() {
                classes.insert(class.clone(), codes);
            }
        }
        Ok(classes)
    })
}

fn pending_battle_codes(state: &BattleState) -> Result<Vec<String>, String> {
    let mut codes = vec![];
    let path = "/base_root/loot/queue";
    for id in state.properties.children("persist.raid.json", path)? {
        let row = format!("{path}/{id}");
        if state.properties.children("persist.raid.json", &row)? != ["battle"] {
            return Err("无法预测: non-battle native queued loot".into());
        }
        match state
            .properties
            .value("persist.raid.json", &format!("{row}/battle"))?
        {
            Value::String(code) => codes.push(code.clone()),
            _ => return Err("invalid native battle loot code".into()),
        }
    }
    Ok(codes)
}

/// Drain the input's queued battle codes plus this interval's newly dead
/// enemies. This does not read an expected outcome or apply victory fields.
pub fn generate(
    state: &mut BattleState,
    game: &GameData,
    dead: &[ActorKey],
) -> Result<Generated, String> {
    let mut codes = pending_battle_codes(state)?;
    codes.extend(death_codes(state, game, dead)?);
    // Steam 4451f8 skips the table and darkness rolls when the table
    // queue is empty. Direct and recovered items still transfer separately.
    if state.steam_qualification.is_some() && codes.is_empty() {
        return Ok(Generated { codes, items: vec![], darkness_bonus: false });
    }
    let library = Library::load(game)?;
    // Hero::OnBattleComplete appends extra battle codes only when a loot
    // queue already exists. They are drained before the darkness bonus.
    if !codes.is_empty() {
        let extra = hero_battle_codes(game)?;
        for hero in state.actors.iter().filter(|actor| actor.key.side == Side::Heroes) {
            if let Some(hero_codes) = extra.get(&hero.class)
                && !crate::lifecycle::hero_is_dead(state, hero)?
            {
                codes.extend(hero_codes.iter().cloned());
            }
        }
    }
    let darkness=state.district_light011.active.as_ref().map(|d|&d.loot).unwrap_or(&library.darkness);
    let rows = darkness
        .as_array()
        .ok_or("invalid loot darkness list")?;
    let battle = rows
        .iter()
        .filter(|r| r["key"] == "battle")
        .collect::<Vec<_>>();
    if battle.len() != 1 {
        return Err("无法预测: ambiguous battle darkness bonus".into());
    }
    let light = f32::from_bits(state.context.torch_bits);
    let mut selected = None;
    for (index, row) in battle[0]["data"]
        .as_array()
        .ok_or("invalid darkness bonus records")?.iter().enumerate()
    {
        let threshold = row["darkness"]
            .as_f64()
            .ok_or("invalid loot darkness threshold")? as f32;
        if light < threshold {
            break;
        }
        selected = Some((index, row));
    }
    let (darkness_row, bonus) = selected.ok_or("无法预测: loot darkness bonus absent")?;
    let bonus = bonus.clone();
    let roll = |state: &mut BattleState| draw_codes(state, game, &library, codes.clone(), &bonus);
    let Some(cache) = state.loot_rolls.clone().filter(|_| state.rng.recording() == dd_rng_exact::trace::Recording::Search)
        else { return roll(state) };
    let mut present_heroes = state.actors.iter().chain(&state.detached_actors)
        .filter(|actor| actor.hero.is_some()).map(|actor| actor.key.guid).collect::<Vec<_>>();
    present_heroes.sort_unstable();
    let key = RollKey {
        rules: state.rng.state("Rules")?, codes: codes.clone(), darkness_row,
        hero_count: state.actors.iter().filter(|actor| actor.key.side == Side::Heroes).count(),
        present_heroes,
    };
    let cell = cache.0.lock().map_err(|_| "loot cache poisoned")?.entry(key).or_default().clone();
    let mut rolled_here = false;
    let cached = cell.get_or_init(|| {
        rolled_here = true;
        let before = state.rng.message_count();
        let generated = roll(state)?;
        Ok(CachedRoll { generated, rules_after: state.rng.state("Rules")?, messages: state.rng.message_count() - before })
    }).as_ref().map_err(Clone::clone)?;
    if !rolled_here {
        state.rng.apply_cached_search_draws("Rules", cached.rules_after, cached.messages)?;
    }
    Ok(cached.generated.clone())
}

fn draw_codes(
    state: &mut BattleState, game: &GameData, library: &Library, codes: Vec<String>, bonus: &Json,
) -> Result<Generated, String> {
    let mut items = vec![];
    let mut journal = state.steam_qualification.as_ref().and_then(|bound| bound.journal()).cloned();
    for code in &codes {
        library.draw(state, game, code, &mut items, &mut vec![], &mut journal)?;
    }
    let chance = bonus["chance"]
        .as_f64()
        .ok_or("invalid loot darkness chance")? as f32;
    let u = state
        .rng
        .draw(
            "Rules",
            "battle darkness loot bonus (42f672)",
            Call::Uniform,
        )?
        .parse::<f32>()
        .map_err(|e| e.to_string())?;
    let darkness_bonus = chance > u;
    if darkness_bonus {
        for code in bonus["codes"]
            .as_array()
            .ok_or("invalid darkness bonus codes")?
        {
            library.draw(
                state,
                game,
                code.as_str().ok_or("invalid darkness bonus code")?,
                &mut items,
                &mut vec![],
                &mut journal,
            )?;
        }
    }
    Ok(Generated {
        codes,
        items,
        darkness_bonus,
    })
}

#[cfg(test)]
mod pending_tests {
    use super::*;
    use crate::capture004::Capture;
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires the archived Steam Antiquarian party with the original loot table"]
    fn steam_antiquarian_adds_class_loot_only_to_a_nonempty_battle_queue() {
        let witness = PathBuf::from(std::env::var_os("DD_STEAM_ANTIQUARIAN_WITNESS").unwrap());
        let game = PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
        let read = |file| std::fs::read(witness.join(file)).unwrap();
        let capture = crate::steam_battle::Importer::new(game).load(1, 1, &witness.join("profile"),
            &read("decision.i2"), &read("decision.h2"), &read("decision.json")).unwrap();
        let mut state = capture.state;
        let antiquarian = state.actors.iter().find(|actor| actor.class == "antiquarian").unwrap();
        assert_eq!(hero_battle_codes(&capture.game).unwrap()[&antiquarian.class], ["ANTIQ"]);
        let mut no_queue = state.clone();
        assert!(!generate(&mut no_queue, &capture.game, &[]).unwrap().codes.iter().any(|code| code == "ANTIQ"));
        append_battle_codes(&mut state.properties, vec!["A".into()]).unwrap();
        let generated = generate(&mut state, &capture.game, &[]).unwrap();
        assert_eq!(generated.codes.last().map(String::as_str), Some("ANTIQ"));
        assert_eq!(generated.items.iter().filter(|item| item.table == "ANTIQ")
            .map(|item| item.amount).sum::<i32>(), 1, "{generated:?}");
    }

    #[test]
    #[ignore = "requires a private Steam decision with live journal state and its campaign copy"]
    fn steam_journal_draw_keeps_the_rules_stream_aligned_when_pages_are_exhausted() {
        let witness = PathBuf::from(std::env::var_os("DD_STEAM_JOURNAL_WITNESS").unwrap());
        let game_root = PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
        let read = |file| std::fs::read(witness.join(file)).unwrap();
        let capture = crate::steam_battle::Importer::new(game_root)
            .load(1, 1, &witness.join("profile"), &read("decision.i2"),
                &read("decision.h2"), &read("decision.json")).unwrap();
        let table = "journal_control";
        let library = Library {
            tables: BTreeMap::from([(table.into(), vec![serde_json::json!({
                "id": table, "difficulty": 0, "dungeon": "",
                "entries": [
                    {"type": "journal_page", "chances": 1,
                     "data": {"min_page_index": 1, "max_page_index": 3}},
                    {"type": "item", "chances": 1,
                     "data": {"type": "gold", "id": "", "amount": 25}}
                ]
            })])]),
            darkness: Json::Null,
        };
        for (unread, expected, draws) in [(vec![3], "journal_page", 2), (vec![], "gold", 3)] {
            let mut state = capture.state.clone();
            let mut seeds = state.rng.snapshot();
            seeds.insert("Rules".into(), 1);
            state.rng = dd_rng_exact::trace::TracedStreams::from_states(seeds).unwrap();
            let mut journal = Some(Journal {
                raid_read: BTreeSet::new(),
                raid_unread: unread.into_iter().collect(),
            });
            let mut items = vec![];
            assert!(library.draw(&mut state, &capture.game, table, &mut items, &mut vec![], &mut journal).unwrap());
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].kind, expected);
            assert_eq!(items[0].id, if expected == "gold" { "" } else { "3" });
            let mut rng = dd_rng_exact::Minstd::seeded(1).unwrap();
            for _ in 0..draws {
                rng.uniform();
            }
            assert_eq!(state.rng.state("Rules").unwrap(), rng.state());
        }
    }

    #[test]
    #[ignore = "requires actual48 prestate; owned copies only, no game process"]
    fn pending_loot_is_atomic_has_no_draws_and_keeps_native_skip_gates() {
        let root = PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root
            .parent()
            .unwrap()
            .join("task006/p4-delivery-v1/panel58-v1/generation-6-probe-1");
        let capture = Capture::load(
            &source,
            &source.join("persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let mut state = capture.state.clone();
        let key = ActorKey {
            side: Side::Monsters,
            guid: 808,
        };
        let victim = state.actors.iter().find(|a| a.key == key).unwrap().clone();
        state
            .properties
            .set(
                &victim.document,
                &format!("{}/current_hp", victim.actor_path),
                Value::Float32 {
                    bits: 0,
                    value: 0.0,
                },
            )
            .unwrap();
        let path = "/base_root/loot/queue";
        let original_rng = state.rng.snapshot();
        let original_messages = state.rng.message_count();
        let mut positive = state.properties.clone();
        append_nonterminal_deaths(&state, &capture.game, &[key], &mut positive).unwrap();
        assert_eq!(positive.children("persist.raid.json", path).unwrap(), ["0"]);
        assert_eq!(
            positive
                .value("persist.raid.json", &format!("{path}/0/battle"))
                .unwrap(),
            &Value::String("A".into())
        );
        assert!(
            state
                .properties
                .children("persist.raid.json", path)
                .unwrap()
                .is_empty()
        );
        for variant in 0..4 {
            let mut properties = state.properties.clone();
            if variant == 3 {
                let mut loot = properties
                    .subtree("persist.raid.json", "/base_root/loot")
                    .unwrap();
                loot.children_mut()
                    .unwrap()
                    .retain(|row| row.name != "queue");
                properties
                    .replace_subtree("persist.raid.json", "/base_root/loot", loot)
                    .unwrap();
            } else {
                let mut queue = properties.subtree("persist.raid.json", path).unwrap();
                let row = match variant {
                    0 => Node::object(
                        "1",
                        vec![Node::primitive("battle", Value::String("A".into()))],
                    ),
                    1 => Node::object(
                        "0",
                        vec![Node::primitive("curio", Value::String("A".into()))],
                    ),
                    _ => Node::object("0", vec![Node::primitive("battle", Value::Uint32(7))]),
                };
                queue.children_mut().unwrap().push(row);
                properties
                    .replace_subtree("persist.raid.json", path, queue)
                    .unwrap();
            }
            let before = properties.export_values("persist.raid.json").unwrap();
            assert!(
                append_nonterminal_deaths(&state, &capture.game, &[key], &mut properties).is_err()
            );
            assert_eq!(
                properties.export_values("persist.raid.json").unwrap(),
                before,
                "transaction {variant}"
            );
        }
        for wave in [false, true] {
            let mut skipped = state.clone();
            if wave {
                skipped
                    .properties
                    .set(
                        "persist.raid.json",
                        "/base_root/raid_instance/type",
                        Value::String("wave".into()),
                    )
                    .unwrap();
            } else {
                skipped
                    .properties
                    .set(
                        &victim.document,
                        &format!("{}/can_spawn_loot", victim.path),
                        Value::Bool(false),
                    )
                    .unwrap();
            }
            let mut properties = skipped.properties.clone();
            let before = properties.export_values("persist.raid.json").unwrap();
            append_nonterminal_deaths(&skipped, &capture.game, &[key], &mut properties).unwrap();
            assert_eq!(
                properties.export_values("persist.raid.json").unwrap(),
                before
            );
        }
        assert_eq!(state.rng.snapshot(), original_rng);
        assert_eq!(state.rng.message_count(), original_messages);
    }
}
