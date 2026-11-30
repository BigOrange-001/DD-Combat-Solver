//! WaveLogic maintains Farm enemy slots independently of Battle initiative.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::{combat::GameData, farm011::{Goal, Light}};
use dd_rng_exact::trace::Call;
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc};

pub(crate) const LIGHT_SOURCE: u32 = 27;

const RAID: &str = "persist.raid.json";
const ROOT: &str = "/base_root/wave_logic";

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Wave {
    state: u32,
    next_action: u32,
    waves_completed: u32,
    boss_spawned: bool,
    boss_added: bool,
    pub(crate) complete: bool,
    buffered_empty_ranks: Vec<u32>,
    respawn_delay: u32,
    #[serde(default)]
    pub(crate) crystal_classes: Option<Vec<String>>,
    #[serde(default)]
    min_crystals: Option<u32>,
    #[serde(default)]
    gate_classes: Option<Vec<String>>,
    #[serde(default)]
    has_plot: Option<bool>,
    #[serde(default)]
    recurring_groups: Arc<Vec<Vec<WaveInfo>>>,
    #[serde(default)]
    curio_groups: Arc<BTreeMap<String, CurioPool>>,
    #[serde(default)]
    room_count: Option<u32>,
    #[serde(default)]
    hero_class_shards: Arc<BTreeMap<String, u32>>,
    #[serde(default)]
    shard_modifiers: Vec<u32>,
    #[serde(skip)]
    threshold_rewards: Arc<Vec<dd_data::farm011::ThresholdReward>>,
    #[serde(skip)]
    next_curio: Option<u32>,
    #[serde(skip)]
    goals: Arc<Vec<Goal>>,
    #[serde(skip)]
    mash_sources: Arc<BTreeMap<u32, Result<MashSource, String>>>,
    #[serde(skip)]
    monster_light_buffs: Arc<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WaveInfo {
    kill_range: [u32; 2],
    curio: String,
    background: String,
    kind: u32,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CurioPool {
    original: Vec<u32>,
    available: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MashSource {
    formations: Result<[Vec<(Vec<String>, u32)>; 5], String>,
    prefer_front_bits: u32,
}

fn saved_u32(state: &BattleState, path: &str) -> Result<u32, String> {
    match state.properties.value(RAID, path)? {
        Value::Uint32(value) => Ok(*value),
        _ => Err(format!("农场波次字段类型无效 {path}")),
    }
}

fn mash_sources(state: &BattleState, game: &GameData) -> Result<BTreeMap<u32, Result<MashSource, String>>, String> {
    let mut sources = BTreeMap::new();
    let root = format!("{ROOT}/waveDungeons");
    for name in state.properties.children(RAID, &root)? {
        if name == "waveDungeonsCount" {
            continue;
        }
        let index: u32 = name.parse::<u32>().map_err(|error| error.to_string())?;
        let path = format!("{root}/{index}");
        if state.properties.value(RAID, &format!("{path}/loaded"))? != &Value::Bool(true) {
            continue;
        }
        let Value::String(dungeon) = state.properties.value(RAID, &format!("{path}/dungeon"))? else {
            return Err("农场波次地图标识无效。".into());
        };
        let level = saved_u32(state, &format!("{path}/difficulty"))?;
        // A different area's table cannot block import of the current fight.
        let source = game.farm_room_table(dungeon, level).map(|table| {
            // The native wave-table constructor at 516a8b starts at 1.0.
            let prefer_front_bits = (table.front_chance.unwrap_or(1.0) as f32).to_bits();
            // Only a branch that refills the table needs its formations.
            let formations = (|| {
                let mut formations: [Vec<(Vec<String>, u32)>; 5] = Default::default();
                for row in table.mash {
                    let mut width = 0;
                    let mut double = None;
                    // Steam 517530 expands each authored row into one entry
                    // per single actor, and takes the first large actor for
                    // the two-slot table. Extracted entries have unit weight.
                    for class in &row.monsters {
                        let size = crate::prepared_data::monster(game, class)?.size;
                        width += usize::from(size);
                        if size == 1 {
                            formations[1].push((vec![class.clone()], 1.0_f32.to_bits()));
                        } else if size == 2 {
                            double.get_or_insert(class);
                        }
                    }
                    if let Some(class) = double {
                        formations[2].push((vec![class.clone()], 1.0_f32.to_bits()));
                    }
                    if (width == 2 && double.is_none()) || matches!(width, 3 | 4) {
                        formations[width].push((row.monsters, (row.weight as f32).to_bits()));
                    } else if !(1..=4).contains(&width) {
                        return Err("invalid Farm formation width".into());
                    }
                }
                Ok(formations)
            })();
            MashSource { formations, prefer_front_bits }
        });
        sources.insert(index, source);
    }
    Ok(sources)
}

/// The raid save keeps the expedition default even inside a colored room.
/// Match the ordered live Hero Buff IDs against the original active settings.
pub(crate) fn active_light<'a>(
    lights: &'a BTreeMap<String, Light>, actors: &[serde_json::Value],
) -> Result<&'a Light, String> {
    let hero = actors.iter().find(|actor| actor["side"] == 0 && actor["native_hero"] == true)
        .ok_or("农庄灯光缺少实机英雄。")?;
    let ids = hero["buffs"].as_array().ok_or("农庄灯光缺少实机效果记录。")?
        .iter().filter(|row| row["source"] == LIGHT_SOURCE)
        .map(|row| row["id"].as_str().ok_or("农庄灯光效果编号无效。"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut matching = lights.values().filter(|light| {
        ids.iter().copied().eq(light.hero_buffs.iter().map(|buff| buff.id.as_str()))
    });
    let light = matching.next().ok_or_else(|| format!("无法识别农庄实机灯光（{}）。", ids.join("、")))?;
    // The Farmstead and its pre-transition settings have the same Buffs.
    if matching.any(|other| light.hero_buffs != other.hero_buffs
        || light.monster_buffs != other.monster_buffs)
    {
        return Err("农庄实机灯光对应多套战斗效果。".into());
    }
    Ok(light)
}

pub(crate) fn bind(state: &mut BattleState, game: &GameData, raw: Option<&serde_json::Value>, light: Option<&Light>) -> Result<(), String> {
    let saved = state.properties.value(RAID, &format!("{ROOT}/completeGoal")).ok();
    let live = raw.filter(|raw| !raw.is_null());
    let (complete, live) = match (saved, live) {
        (None, None) => return Ok(()),
        (Some(Value::Bool(complete)), Some(live)) => (*complete, live),
        _ => return Err("农场波次控制器与当前远征存档未对齐。".into()),
    };
    let mut wave: Wave = serde_json::from_value(live.clone()).map_err(|error| format!("农场波次记录无效。{error}"))?;
    if complete != wave.complete || wave.buffered_empty_ranks.iter().any(|slots| *slots > 4) {
        return Err("农场波次完成状态或可补位数未对齐。".into());
    }
    for (key, expected) in [
        ("currWaveState", Value::Uint32(wave.state)),
        ("nextWaveActionType", Value::Uint32(wave.next_action)),
        ("wavesCompleted", Value::Uint32(wave.waves_completed)),
        ("bossSpawned", Value::Bool(wave.boss_spawned)),
        ("bossAdded", Value::Bool(wave.boss_added)),
        ("bufferedSpawningSlotsAvailable", Value::Words(wave.buffered_empty_ranks.clone())),
    ] {
        if state.properties.value(RAID, &format!("{ROOT}/{key}"))? != &expected {
            return Err(format!("农场波次的实机和存档字段 {key} 未对齐。"));
        }
    }
    for class in wave.crystal_classes.iter().chain(wave.gate_classes.iter()).flatten() {
        crate::prepared_data::monster(game, class)?;
    }
    wave.goals = Arc::new(game.farm_goals(&state.context.quest_id)?);
    wave.threshold_rewards = Arc::new(game.farm_threshold_rewards(&state.context.quest_id)?);
    wave.mash_sources = Arc::new(mash_sources(state, game)?);
    wave.monster_light_buffs = Arc::new(light.ok_or("农庄灯光状态缺失。")?
        .monster_buffs.iter().map(|buff| buff.id.clone()).collect());
    state.input_context.farm_wave = Some(wave);
    state.input_context.steam_boss_rules = true;
    Ok(())
}

pub(crate) fn add_spawned_lighting(
    state: &BattleState, game: &GameData, actor: &mut Node,
) -> Result<(), String> {
    let Some(wave) = state.input_context.farm_wave.as_ref() else {
        return Ok(());
    };
    if wave.monster_light_buffs.is_empty() {
        return Ok(());
    }
    let Value::Uint32(mut guid) = *actor.at("buff_group_next_guid")?.value()? else {
        return Err("invalid Farmstead lighting Buff allocator".into());
    };
    let rows = actor.at_mut("buff_group")?.children_mut()?;
    for id in wave.monster_light_buffs.iter() {
        rows.push(crate::skill_buffs::permanent_runtime_node(game, id, guid, LIGHT_SOURCE, 0)?);
        guid = guid.checked_add(1).ok_or("Farmstead lighting Buff GUID overflow")?;
    }
    actor.at_mut("buff_group_next_guid")?.set(Value::Uint32(guid))?;
    Ok(())
}

pub(crate) fn checkpoint(state: &BattleState) -> Option<serde_json::Value> {
    let wave = state.input_context.farm_wave.as_ref()?;
    let field = |name| state.properties.value(RAID, &format!("{ROOT}/{name}")).ok();
    Some(serde_json::json!({
        "state": wave.state, "action": wave.next_action, "waves": wave.waves_completed,
        "boss_spawned": wave.boss_spawned, "boss_added": wave.boss_added,
        "completed": wave.complete, "available_ranks": wave.buffered_empty_ranks,
        "kills": field("killCount"), "area_kills": field("areaKillCount"),
        "target": field("spawnsUntilCurio"), "dungeon": field("currWaveDungeon"),
        "next_curio": wave.next_curio,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BossSearch {
    targets: Vec<ActorKey>,
    deaths: Vec<ActorKey>,
    defeated: bool,
}

impl BossSearch {
    fn record_death(&mut self, key: ActorKey) {
        if self.targets.contains(&key) && !self.deaths.contains(&key) {
            self.deaths.push(key);
        }
    }

    fn settle(&mut self, still_present: impl FnMut(&ActorKey) -> bool) {
        self.defeated |= self.deaths.len() == self.targets.len()
            && !self.targets.iter().any(still_present);
    }

    pub(crate) fn contains(&self, key: ActorKey) -> bool {
        self.targets.contains(&key)
    }

    pub(crate) fn target_guids(&self) -> impl Iterator<Item = u32> + '_ {
        self.targets.iter().map(|key| key.guid)
    }
}

pub(crate) fn boss_search(state: &BattleState) -> Option<BossSearch> {
    let wave = state.input_context.farm_wave.as_ref()?;
    if wave.complete || wave.state > 1 || wave.boss_spawned && !wave.boss_added {
        return None;
    }
    let living_bosses = state.actors.iter().filter(|actor| {
        actor.key.side == Side::Monsters && actor.hero.is_none() && !actor.is_corpse()
            && is_boss(actor)
            && (state.hp(actor.key).is_ok_and(|hp| hp > 0.0)
                || crate::monster_life::awaits_death_skill(state, actor))
    }).collect::<Vec<_>>();
    let targets = living_bosses.iter().filter(|actor| {
        // The native death dispatch settles invulnerable life-linked actors
        // when their master dies, even if they also have the Boss tag.
        !(actor.definition.mechanics.boss.restrictions.no_direct_damage
            && actor.definition.mechanics.life_link.as_deref().is_some_and(|family| {
                living_bosses.iter().any(|master| master.key != actor.key
                    && crate::monster_ai::matches_base_class(state, master, family))
            }))
    }).map(|actor| actor.key).collect::<Vec<_>>();
    (!targets.is_empty()).then_some(BossSearch { targets, deaths: Vec::new(), defeated: false })
}

pub(crate) fn boss_search_defeated(state: &BattleState) -> bool {
    state.input_context.farm_boss_search.as_ref().is_some_and(|search| search.defeated)
}

#[cfg(test)]
mod boss_search_tests {
    use super::*;

    #[test]
    fn tracks_confirmed_deaths_until_all_original_bosses_are_gone() {
        let first = ActorKey { side: Side::Monsters, guid: 4 };
        let second = ActorKey { side: Side::Monsters, guid: 5 };
        let minion = ActorKey { side: Side::Monsters, guid: 6 };
        let mut search = BossSearch { targets: vec![first, second], deaths: vec![], defeated: false };
        search.record_death(minion);
        search.settle(|_| false);
        assert!(!search.defeated);
        search.record_death(first);
        search.record_death(first);
        search.settle(|_| false);
        assert!(!search.defeated);
        search.record_death(second);
        search.settle(|key| *key == second);
        assert!(!search.defeated, "a successor under the same GUID is still the current boss");
        search.settle(|_| false);
        assert!(search.defeated);
    }
}

fn is_boss(actor: &Actor) -> bool {
    actor.definition.mechanics.boss.tags.iter().any(|tag| tag == "boss")
}

fn excludes(state: &BattleState, class: &str, exceptions: &[String]) -> Result<bool, String> {
    exceptions.iter().try_fold(false, |found, entry| {
        match state.properties.value(RAID, &format!("{ROOT}/killExceptions/{entry}"))? {
            Value::String(excluded) => Ok(found || excluded == class),
            _ => Err("农场击杀排除表的怪物类型无效。".into()),
        }
    })
}

/// WaveLogic's MonsterDeathEvent listener at 515770 ignores non-Bosses
/// during the Boss wave, expendable ranks, and explicitly excepted classes.
pub(crate) fn record_death(state: &mut BattleState, actor: &Actor) -> Result<(), String> {
    let Some(wave) = &state.input_context.farm_wave else { return Ok(()); };
    if let Some(search) = state.input_context.farm_boss_search.as_mut() {
        search.record_death(actor.key);
    }
    if actor.hero.is_some() || (wave.boss_spawned && !is_boss(actor))
        || actor.definition.mechanics.lifecycle.can_be_summon_rank
        || excludes(state, &actor.class, &state.properties.children(RAID, &format!("{ROOT}/killExceptions"))?)?
    {
        return Ok(());
    }
    for field in ["killCount", "areaKillCount"] {
        let path = format!("{ROOT}/{field}");
        let Value::Uint32(count) = *state.properties.value(RAID, &path)? else {
            return Err("农场击杀计数的存档类型无效。".into());
        };
        state.properties.set(RAID, &path, Value::Uint32(count.wrapping_add(1)))?;
    }
    let path = format!("{ROOT}/monsterKills");
    let mut kills = state.properties.subtree(RAID, &path)?;
    let rows = kills.children_mut()?;
    rows.push(Node::primitive(&rows.len().to_string(), Value::String(actor.class.clone())));
    state.properties.replace_subtree(RAID, &path, kills)?;
    Ok(())
}

pub(crate) fn death_counts(state: &BattleState) -> Result<(u32, u32), String> {
    Ok((saved_u32(state, &format!("{ROOT}/killCount"))?,
        saved_u32(state, &format!("{ROOT}/areaKillCount"))?))
}

pub(crate) fn finish_after_deaths(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    if state.input_context.farm_wave.is_some() {
        crate::raid_modifier011::sync_farm_deaths(state, game)?;
    }
    // Class changes can keep the original GUID. Observe the settled death,
    // with no living replacement under that GUID, before stopping a search.
    if let Some(search) = state.input_context.farm_boss_search.as_mut() {
        search.settle(|key| state.actors.iter().any(|actor| actor.key == *key && !actor.is_corpse()));
    }
    let Some(wave) = &state.input_context.farm_wave else { return Ok(()); };
    if wave.complete {
        return Ok(());
    }
    let Value::Uint32(kills) = *state.properties.value(RAID, &format!("{ROOT}/killCount"))? else {
        return Err("农场击杀计数的存档类型无效。".into());
    };
    let complete = wave.goals.iter().try_fold(!wave.goals.is_empty(), |complete, goal| {
        let fulfilled = match goal {
            // Native Survival::CheckCompletion (Linux ab5d10) treats 0 as endless.
            Goal::Survival(target) => *target != 0 && kills >= *target,
            Goal::KillMonster { classes, amount } => {
                let log = state.properties.subtree(RAID, &format!("{ROOT}/monsterKills"))?;
                let matching = log.children()?.iter().try_fold(0u32, |count, row| match row.value()? {
                    Value::String(class) => Ok(count + u32::from(classes.contains(class))),
                    _ => Err("农场击杀记录的怪物类型无效。".to_string()),
                })?;
                matching >= *amount
            }
        };
        Ok::<_, String>(complete && fulfilled)
    })?;
    if complete {
        state.input_context.farm_wave.as_mut().unwrap().complete = true;
        state.properties.set(RAID, &format!("{ROOT}/completeGoal"), Value::Bool(true))?;
        crate::victory::finish_farm_goal(state, game)?;
    }
    Ok(())
}

fn saved_mash(row: &Node) -> Result<Vec<String>, String> {
    row.children()?.iter().map(|node| match node.value()? {
        Value::String(class) => Ok(class.clone()),
        _ => Err("农场预选阵容的怪物类型无效。".into()),
    }).collect()
}

fn write_mash(row: &mut Node, classes: &[String]) -> Result<(), String> {
    *row.children_mut()? = classes.iter().enumerate().map(|(index, class)| {
        Node::primitive(&index.to_string(), Value::String(class.clone()))
    }).collect();
    Ok(())
}

/// GetNextMash returns the saved lookahead and rolls its replacement from
/// this rank-width table. Rules supplies one uniform for RollAndErase.
fn next_mash(state: &mut BattleState, width: u32) -> Result<Vec<String>, String> {
    let index = saved_u32(state, &format!("{ROOT}/currWaveDungeon"))?;
    let path = format!("{ROOT}/waveDungeons/{index}");
    let lookahead_path = format!("{path}/nextMashes/{width}");
    let mut lookahead = state.properties.subtree(RAID, &lookahead_path)?;
    let next = saved_mash(&lookahead)?;
    if width == 0 {
        return Ok(next);
    }
    let table_path = format!("{path}/mashTables/{}", width - 1);
    let mut table = state.properties.subtree(RAID, &table_path)?;
    let mut chances: Vec<f32> = table.at("chances")?.children()?.iter().map(|row| {
        match row.value()? {
            Value::Float32 { bits, .. } => Ok(f32::from_bits(*bits)),
            _ => Err("农场阵容权重类型无效。".to_string()),
        }
    }).collect::<Result<_, _>>()?;
    let Value::Float32 { bits, .. } = *table.at("chance_sum")?.value()? else {
        return Err("农场阵容权重和类型无效。".into());
    };
    let mut total = f32::from_bits(bits);
    let mut rows = table.at("entries")?.children()?.to_vec();
    if rows.len() != chances.len() {
        return Err("农场阵容和权重表长度不同。".into());
    }
    if rows.is_empty() {
        let source = state.input_context.farm_wave.as_ref().unwrap().mash_sources.get(&index)
            .ok_or("农场补位的原版地图配置缺失。")?.as_ref().map_err(Clone::clone)?;
        let formations = source.formations.as_ref().map_err(Clone::clone)?
            .get(width as usize).ok_or("农场补位宽度无效。")?;
        total = 0.0;
        for (classes, bits) in formations {
            let mut row = Node::object(&rows.len().to_string(), vec![]);
            write_mash(&mut row, classes)?;
            let chance = f32::from_bits(*bits);
            total += chance;
            chances.push(chance);
            rows.push(row);
        }
    }
    let replacement = if rows.is_empty() {
        Vec::new()
    } else {
        let pick = state.rng.draw("Rules", "Farm wave next monster group", Call::Uniform)?.parse::<f32>()? * total;
        let mut cumulative = 0.0f32;
        let picked = chances.iter().position(|chance| {
            cumulative += *chance;
            cumulative > pick
        }).unwrap_or(rows.len() - 1);
        total -= chances.remove(picked);
        saved_mash(&rows.remove(picked))?
    };
    for (index, row) in rows.iter_mut().enumerate() {
        row.name = index.to_string();
    }
    *table.at_mut("entries")?.children_mut()? = rows;
    *table.at_mut("chances")?.children_mut()? = chances.iter().enumerate().map(|(index, chance)| {
        Node::primitive(&index.to_string(), Value::Float32 { bits: chance.to_bits(), value: f64::from(*chance) })
    }).collect();
    table.at_mut("chance_sum")?.set(Value::Float32 { bits: total.to_bits(), value: f64::from(total) })?;
    write_mash(&mut lookahead, &replacement)?;
    state.properties.replace_subtree(RAID, &table_path, table)?;
    state.properties.replace_subtree(RAID, &lookahead_path, lookahead)?;
    Ok(next)
}

fn wave_group_rows(group: &[WaveInfo], index: usize) -> Node {
    Node::object(&index.to_string(), vec![Node::object("wave_infos", group.iter().enumerate().map(|(index, row)| {
        Node::object(&index.to_string(), vec![
            Node::primitive("killRange", Value::Bits64(u64::from(row.kill_range[0]) | u64::from(row.kill_range[1]) << 32)),
            Node::primitive("curio", Value::String(row.curio.clone())),
            Node::primitive("background", Value::String(row.background.clone())),
            Node::primitive("type", Value::Uint32(row.kind)),
        ])
    }).collect())])
}

/// 511d50 resolves a flat wave index, extending the list from the
/// no-repeat recurring group bag only when it reaches the end.
fn wave_info(state: &mut BattleState, wave_index: u32) -> Result<Option<(usize, bool, Node)>, String> {
    let wave = state.input_context.farm_wave.as_ref().unwrap();
    match wave.has_plot {
        Some(false) => return Ok(None),
        Some(true) => (),
        None => return Err("无法预测: 农场原版波次配置未采集。".into()),
    };
    let path = format!("{ROOT}/waveInfoGroups");
    let mut groups = state.properties.subtree(RAID, &path)?;
    let mut remaining = usize::try_from(wave_index).map_err(|e| e.to_string())?;
    for (index, group) in groups.children()?.iter().enumerate() {
        let entries = group.at("wave_infos")?.children()?;
        if remaining < entries.len() {
            return Ok(Some((index, remaining + 1 == entries.len(), entries[remaining].clone())));
        }
        remaining -= entries.len();
    }
    let table_path = format!("{ROOT}/waveInfoGroupTable");
    let mut table = state.properties.subtree(RAID, &table_path)?;
    loop {
        let stock = table.children_mut()?;
        if stock.is_empty() {
            let wave = state.input_context.farm_wave.as_ref().unwrap();
            *stock = wave.recurring_groups.iter().enumerate().map(|(index, entry)| wave_group_rows(entry, index)).collect();
        }
        if stock.is_empty() {
            return Err("无法预测: 农场后续波次组为空。".into());
        }
        // 512040 fills with weight 1. 512e30 draws a weighted float
        // from Rules, copies the selected group, and erases the entry.
        let roll = state.rng.draw("Rules", "Farm recurring wave group (512e6a)", Call::Uniform)?.parse::<f32>()?;
        let index = ((roll * stock.len() as f32) as usize).min(stock.len() - 1);
        let mut selected = stock.remove(index);
        for (i, entry) in stock.iter_mut().enumerate() {
            entry.name = i.to_string();
        }
        let used = groups.children_mut()?;
        let position = used.len();
        selected.name = position.to_string();
        let entries = selected.at("wave_infos")?.children()?;
        if entries.is_empty() {
            return Err("无法预测: 农场原版波次组无阵容。".into());
        }
        let result = if remaining < entries.len() {
            Some((position, remaining + 1 == entries.len(), entries[remaining].clone()))
        } else {
            remaining -= entries.len();
            None
        };
        used.push(selected);
        if let Some(result) = result {
            state.properties.replace_subtree(RAID, &table_path, table)?;
            state.properties.replace_subtree(RAID, &path, groups)?;
            return Ok(Some(result));
        }
    }
}

fn prepare_curio(state: &mut BattleState, name: &str) -> Result<u32, String> {
    if name.is_empty() { return Ok(0); }
    let key = dd_data::dson013::hash(name);
    let wave = state.input_context.farm_wave.as_mut().unwrap();
    let Some(pool) = Arc::make_mut(&mut wave.curio_groups).get_mut(name) else {
        return Ok(key);
    };
    if pool.available.is_empty() {
        pool.available.clone_from(&pool.original);
    }
    if pool.available.is_empty() {
        return Err("无法预测: 农场原版奇物组为空。".into());
    }
    // 5118f0 passes the current unit-weight curio table to RollAndErase.
    let roll = state.rng.draw("Rules", "Farm curio group selection (5118f0)", Call::Uniform)?.parse::<f32>()?;
    let picked = ((roll * pool.available.len() as f32) as usize).min(pool.available.len() - 1);
    Ok(pool.available.remove(picked))
}

pub(crate) fn finish_room(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let wave = state.input_context.farm_wave.as_ref().ok_or("Farm room controller absent")?;
    let current = wave.waves_completed;
    let room_count = wave.room_count.filter(|count| *count != 0).ok_or("农场房间表未采集。")?;
    let from = wave_info(state, current)?;
    let curio = match from.as_ref().map(|(_, _, row)| row.at("curio").and_then(Node::value)) {
        Some(Ok(Value::String(name))) => prepare_curio(state, name)?,
        None => 0,
        _ => return Err("农场原版波次奇物类型无效。".into()),
    };
    let next_flat = current.checked_add(1).ok_or("Farm wave count overflow")?;
    let next = wave_info(state, next_flat)?;
    let next_quota = match next.as_ref().map(|(_, _, row)| row.at("killRange").and_then(Node::value)) {
        Some(Ok(Value::Bits64(bits))) => {
            let lo = *bits as u32;
            let high = (*bits >> 32) as u32;
            let width = high.checked_sub(lo).and_then(|v| v.checked_add(1)).ok_or("invalid Farm wave kill range")?;
            let rolled = state.rng.draw("Rules", "Farm next-wave kill count (50d49d)", Call::IntN(width))?.parse::<u32>()?;
            i32::try_from(lo + rolled).map_err(|e| e.to_string())?
        }
        None => 6 + state.rng.draw("Rules", "Farm default kill count (50d503)", Call::IntN(3))?.parse::<i32>()?,
        _ => return Err("农场原版波次击杀范围无效。".into()),
    };
    // Both native quota branches log the Rules seed immediately after
    // the integer draw (50d4b1 / 50d517), before the room transition.
    state.rng.draw("Rules", "Farm next-wave kill count log", Call::GetSeed)?;
    let last_group = saved_u32(state, &format!("{ROOT}/lastWaveGroupRewarded"))?;
    let just_finished_group = from.is_some_and(|(_, last, _)| last);
    let group_index = next.map_or(last_group, |(index, _, _)| index as u32);
    let room = saved_u32(state, &format!("{ROOT}/currRoom"))?;
    let Value::Bool(entered_starting_room) =
        *state.properties.value(RAID, &format!("{ROOT}/hasEnteredStartingRoom"))?
    else {
        return Err("农场起始房间标记类型无效。".into());
    };
    let wave = state.input_context.farm_wave.as_mut().unwrap();
    wave.state = 2;
    wave.next_action = 3;
    wave.waves_completed = next_flat;
    wave.boss_spawned = false;
    wave.next_curio = Some(curio);
    wave.buffered_empty_ranks.fill(0);
    for (name, value) in [
        ("currWaveState", Value::Uint32(wave.state)),
        ("nextWaveActionType", Value::Uint32(wave.next_action)),
        ("currRoom", Value::Uint32(room.wrapping_add(1) % room_count)),
        ("wavesCompleted", Value::Uint32(next_flat)),
        ("bossSpawned", Value::Bool(false)),
        ("spawnsUntilCurio", Value::Int32(next_quota)),
        ("areaKillCount", Value::Uint32(0)),
        ("applyTorchEffects", Value::Bool(true)),
        ("shouldSwapRoomBgs", Value::Bool(false)),
        ("bufferedSpawningSlotsAvailable", Value::Words(wave.buffered_empty_ranks.clone())),
    ] {
        state.properties.set(RAID, &format!("{ROOT}/{name}"), value)?;
    }
    crate::raid_modifier011::sync_farm_deaths(state, game)?;
    crate::victory::finish_farm_room(state, game, just_finished_group, entered_starting_room)?;
    if group_index > last_group {
        state.properties.set(RAID, &format!("{ROOT}/lastWaveGroupRewarded"), Value::Uint32(group_index))?;
        let mut trial = state.clone();
        match threshold_rewards(&mut trial, game, group_index) {
            Ok(()) => *state = trial,
            Err(reason) => state.route_loot_error = Some(reason),
        }
    }
    if !entered_starting_room {
        state.properties.set(RAID, &format!("{ROOT}/hasEnteredStartingRoom"), Value::Bool(true))?;
    }
    Ok(())
}

/// 50de50 caps the completed group's reward at the last authored row.
fn threshold_rewards(state: &mut BattleState, game: &GameData, group: u32) -> Result<(), String> {
    use crate::loot::{Generated, Item};

    let wave = state.input_context.farm_wave.as_ref().unwrap();
    let Some(index) = (group as usize).min(wave.threshold_rewards.len()).checked_sub(1) else {
        return Ok(());
    };
    let rewards = Arc::clone(&wave.threshold_rewards);
    let reward = &rewards[index];
    let mut items = Vec::new();
    let resolver = crate::combat_stats::Resolver::new(game)?;
    for item in reward.items.iter().filter(|item| item.amount > 0) {
        let amount = if item.kind == "shard" {
            // Raid 6098b0 adds the current actor stat, the Hero class
            // bonus, then the active reflection entries in source order.
            let mut multiplier = 1.0f32;
            for hero in state.actors.iter().filter(|hero| hero.hero.is_some() && hero.key.side == Side::Heroes) {
                if !crate::lifecycle::hero_is_dead(state, hero)? {
                    multiplier += resolver.contextless_modifier(state, hero, "shard_reward_percent")?;
                    multiplier += f32::from_bits(*wave.hero_class_shards.get(&hero.class)
                        .ok_or("农场英雄的职业水晶加成未采集。")?);
                }
            }
            for bits in &wave.shard_modifiers {
                multiplier += f32::from_bits(*bits);
            }
            let amount = (item.amount as f32) * multiplier + 0.5;
            if !amount.is_finite() || amount < 0.0 || amount >= i32::MAX as f32 {
                return Err("农场水晶奖励数值无效。".into());
            }
            amount as i32
        } else {
            item.amount
        };
        if amount > 0 {
            items.push(Item { table: "threshold".into(), kind: item.kind.clone(), id: item.id.clone(), amount });
        }
    }
    for reward in &reward.trinkets {
        let sample = state.rng.draw("Rules", "Farm threshold trinket chance (50e242)", Call::FloatRange(0.0, 1.0))?
            .parse::<f32>()?;
        if f32::from_bits(reward.chance_bits) <= sample {
            continue;
        }
        let total = reward.rarities.iter().fold(0.0f32, |sum, (_, bits)| sum + f32::from_bits(*bits));
        let sample = state.rng.draw("Rules", "Farm threshold trinket rarity (458d8f)", Call::Uniform)?
            .parse::<f32>()? * total;
        let mut cumulative = 0.0f32;
        let rarity = reward.rarities.iter().find(|(_, bits)| {
            cumulative += f32::from_bits(*bits);
            cumulative > sample
        }).or_else(|| reward.rarities.last()).ok_or("农场额外饰品稀有度表为空。")?;
        let bound = state.steam_qualification.as_ref().ok_or("农场饰品的实机目录未采集。")?;
        let fallen = bound.fallen_equipment(&state.party.heroes)?;
        let pool = crate::trinket_loot::candidates(game, &state.context.saved_dlc_metadata, &rarity.0, "",
            bound.trinket_catalog(), bound.trinket_ownership(), &fallen)?;
        if !pool.is_empty() {
            // Quest::TrinketReward uses the raid catalog with an unrestricted
            // dungeon and runs this draw only when the candidate list exists.
            let sample = state.rng.draw("Rules", "Farm threshold trinket index (458f99)", Call::Uniform)?.parse::<f32>()?;
            let index = ((sample * pool.len() as f32) as usize).min(pool.len() - 1);
            items.push(Item { table: "threshold".into(), kind: "trinket".into(), id: pool[index].id.clone(), amount: 1 });
        }
    }
    if state.route_loot != Some(false) {
        crate::loot_inventory::apply_threshold(state, game, &Generated { codes: vec![], items, darkness_bonus: false })?;
    }
    Ok(())
}

pub(crate) enum RoundEnd {
    None,
    Refill { slots: u32, replaceable: u32 },
    Gate { empty: u32, replaceable: u32 },
    FinishRoom,
}
pub(crate) fn prepare_round_end(state: &mut BattleState, game: &GameData) -> Result<RoundEnd, String> {
    let Some(wave) = &state.input_context.farm_wave else { return Ok(RoundEnd::None); };
    // 50ccb7–50ccee does nothing beyond Battle/StartingBattle, after the
    // goal completes, or until the queued boss is added to its formation.
    if wave.state > 1 || wave.complete || (wave.boss_spawned && !wave.boss_added) {
        return Ok(RoundEnd::None);
    }
    let mut occupied = 0u32;
    let mut emptyable = 0u32;
    let mut has_boss = false;
    for actor in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters) {
        occupied |= actor.formation_mask;
        if actor.hero.is_some() {
            continue;
        }
        has_boss |= is_boss(actor);
        if can_replenish_rank(state, actor, wave)? {
            emptyable |= actor.formation_mask;
        }
    }
    // 609780/6097f0 count physical slots. 50cd2c appends this round's
    // availability, trims the oldest history, then caps all retained values.
    let physical_empty = 4 - (occupied & 0xf).count_ones();
    let replaceable = (emptyable & 0xf).count_ones();
    let slots = physical_empty + replaceable;
    let wave = state.input_context.farm_wave.as_mut().unwrap();
    wave.buffered_empty_ranks.push(slots);
    let keep = usize::try_from(wave.respawn_delay).unwrap_or(usize::MAX).saturating_add(1);
    let old = wave.buffered_empty_ranks.len().saturating_sub(keep);
    wave.buffered_empty_ranks.drain(..old);
    for buffered in &mut wave.buffered_empty_ranks {
        *buffered = (*buffered).min(slots);
    }
    state.properties.set(RAID, &format!("{ROOT}/bufferedSpawningSlotsAvailable"),
        Value::Words(wave.buffered_empty_ranks.clone()))?;
    if wave.boss_spawned {
        return Ok(if slots == 4 && !has_boss { RoundEnd::FinishRoom } else { RoundEnd::None });
    }
    let available = wave.buffered_empty_ranks.first().copied().unwrap_or(0);
    if available == 0 && physical_empty != 4 {
        // Crystal replacements are in place before the new round's lifetime and DOT hooks.
        crystallize_corpses(state, game, physical_empty, replaceable)?;
        return Ok(RoundEnd::None);
    }
    let area = state.properties.value(RAID, &format!("{ROOT}/areaKillCount"))?;
    let goal = state.properties.value(RAID, &format!("{ROOT}/spawnsUntilCurio"))?;
    if let (Value::Uint32(kills), Value::Int32(goal)) = (area, goal)
        && (*kills as i32) < *goal
    {
        // 50cfbb passes current physical capacity, not the historical gate.
        return Ok(RoundEnd::Refill { slots, replaceable });
    }
    Ok(RoundEnd::Gate { empty: physical_empty, replaceable })
}

pub(crate) fn settle_round_end(state: &mut BattleState, game: &GameData, end: RoundEnd) -> Result<(), String> {
    match end {
        RoundEnd::None => Ok(()),
        RoundEnd::Refill { slots, replaceable } => {
            let classes = next_mash(state, slots)?;
            if classes.is_empty() {
                state.input_context.farm_wave.as_mut().unwrap().state = 0;
                state.properties.set(RAID, &format!("{ROOT}/currWaveState"), Value::Uint32(0))?;
            } else {
                spawn_mash(state, game, &classes, replaceable)?;
            }
            // 50cfea queues str_wave_spawn_mash after requesting the refill,
            // even with an empty lookahead. Phase 12 drains the queue after
            // inserting the new monsters and picks the speaker at 76105f.
            let party_size = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes).count();
            if party_size != 0 {
                state.rng.draw("Rules", "Farm refill bark speaker (76105f)", Call::IntN(party_size as u32))?;
            }
            Ok(())
        }
        RoundEnd::Gate { empty, replaceable } => spawn_gate(state, game, empty, replaceable),
        RoundEnd::FinishRoom => finish_room(state, game),
    }
}

fn spawn_gate(state: &mut BattleState, game: &GameData, empty: u32, replaceable: u32) -> Result<(), String> {
    let wave = state.input_context.farm_wave.as_ref().unwrap();
    let gates = wave.gate_classes.as_ref().filter(|classes| !classes.is_empty())
        .ok_or("无法预测: 缺少农场原版传送门阵容。")?;
    // 50ced3 chooses from the authored teleport pool. The normal wave
    // refill's front/back roll and buffer reset do not run on this path.
    let roll = state.rng.draw("Rules", "Farm gatekeeper selection (50ced3)", Call::Uniform)?.parse::<f32>()?;
    let index = ((roll * gates.len() as f32) as usize).min(gates.len() - 1);
    let class = gates[index].clone();
    state.rng.draw("Rules", "Farm gatekeeper selection log (50cf05)", Call::GetSeed)?;
    let width = u32::from(crate::prepared_data::monster(game, &class)?.size);
    let clear_ranks = if empty < width && replaceable >= width { width } else { 0 };
    place_mash(state, game, &[class], &[false], clear_ranks)
}


pub(crate) fn is_crystal(state: &BattleState, actor: &Actor) -> bool {
    state.input_context.farm_wave.as_ref().and_then(|wave| wave.crystal_classes.as_ref())
        .is_some_and(|classes| classes.contains(&actor.class))
}

/// The crystal's original on-kill reaction heals the hero who broke it.
pub(crate) fn crystal_kill_heal(
    state: &mut BattleState, game: &GameData, killer: ActorKey, crystal: &Actor,
) -> Result<Option<crate::effects::Applied>, String> {
    if !is_crystal(state, crystal) || killer.side != Side::Heroes {
        return Ok(None);
    }
    // 5fcc00 uses the killer's actor pointer. The shadow's formation-indexed
    // paths can have changed already when the killing skill moved its user.
    let killer = state.actors.iter().find(|actor| actor.key == killer)
        .ok_or("Farm crystal killer absent after movement")?.clone();
    if killer.hero.is_none() {
        return Ok(None);
    }
    let doc = game.monster_document(&crystal.class)?;
    let reactions = doc.records_keyed("skill_reaction").collect::<Vec<_>>();
    let [reaction] = reactions.as_slice() else { return Err("农庄水晶的击杀反应定义无效。".into()); };
    let name = dd_data::combat::text(reaction, "was_killed_by_hero_effects")?;
    let raw = game.effect_source(name)?;
    let amount = crate::native_number::darkest(dd_data::combat::text(raw, "heal")?)?;
    let allowed = ["name", "target", "curio_result_type", "chance", "heal", "on_hit", "on_miss", "queue"];
    if !matches!(name, "Crystal Heal Hero A" | "Crystal Heal Hero B" | "Crystal Heal Hero C")
        || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        || dd_data::combat::text(raw, "target")? != "target"
        || dd_data::combat::text(raw, "curio_result_type")? != "positive"
        || crate::native_number::darkest(dd_data::combat::text(raw, "chance")?)? != 1.0
        || !crate::effects::flag(raw, "queue")? || !crate::effects::flag(raw, "on_hit")?
        || crate::effects::flag(raw, "on_miss")? || !amount.is_finite() || amount <= 0.0
    {
        return Err("无法预测: alternate Farm crystal kill heal".into());
    }
    let roll = state.rng.draw("Rules", "Farm crystal killer reaction (5fcc0a)", Call::Uniform)?
        .parse::<f32>()?;
    // The queued no-skill effect uses its supplied Rules generator for
    // the Hero trait gate in 4c52d8, even with a zero block chance.
    crate::effects::trait_acceptance(state, raw, &killer, "Rules")?;
    if roll < 1.0 {
        let resolver = crate::combat_stats::Resolver::new(game)?;
        let stats = crate::combat_stats::HealingStats {
            maximum_hp: resolver.hp_reaction_maximum(state, &killer)?,
            percent: 1.0 + resolver.contextless_modifier(state, &killer, "hp_heal_received_percent")?,
            flat: 0.0,
            can_crit: true,
            source: "effect".into(),
        };
        let healed = crate::healing::apply_amount_with_stream(
            state, &game.rules, &killer, stats, amount, "Rules", name,
        )?;
        if healed.recovery_unavailable {
            crate::death_door::recover(state, game, &killer)?;
        }
        crate::hp_reaction011::cleanup_actor(state, game, &killer)?;
        if let Some(critical_roll) = healed.critical_stress_roll {
            crate::effects::self_stress_heal_without_skill(
                state, game, killer.key, "crit_heal_stress_heal", critical_roll,
            )?;
        }
    }
    Ok(Some(crate::effects::Applied {
        name: name.into(), target: killer.key, cached_roll: roll, threshold: 1.0,
        accepted: roll < 1.0, stress_before: None, stress_after: None, buff: None,
    }))
}

fn can_replenish_rank(state: &BattleState, actor: &Actor, wave: &Wave) -> Result<bool, String> {
    let dead = state.hp(actor.key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, actor);
    let crystal = wave.crystal_classes.as_ref().is_some_and(|classes| classes.contains(&actor.class));
    Ok(dead || actor.definition.mechanics.lifecycle.can_be_summon_rank || crystal)
}

fn crystallize_corpses(
    state: &mut BattleState, game: &GameData, empty: u32, replaceable: u32,
) -> Result<(), String> {
    let wave = state.input_context.farm_wave.as_ref().unwrap();
    if replaceable == 0 && empty <= wave.min_crystals.unwrap_or(4) {
        return Ok(());
    }
    let actors = Arc::clone(&state.actors);
    // 510f26 visits the physical party in order. 6097f0 also counts living
    // crystals for refill, but 510f42–510f59 does not crystallize them again.
    let mut replacements = Vec::new();
    for (index, actor) in actors.iter().filter(|actor| actor.key.side == Side::Monsters).enumerate() {
        if actor.hero.is_none() && (actor.definition.mechanics.lifecycle.can_be_summon_rank
            || state.hp(actor.key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, actor))
        {
            replacements.push((index, actor.key));
        }
    }
    if replacements.is_empty() {
        return Ok(());
    }
    let classes = wave.crystal_classes.as_ref().filter(|classes| !classes.is_empty())
        .ok_or("无法预测: 缺少原版农场水晶阵容。")?.clone();
    let mut selected = Vec::new();
    for (index, key) in replacements {
        let class = state.rng.draw("Rules", "Farm corpse crystal type (511078)", Call::IntN(classes.len() as u32))?
            .parse::<u32>()? as usize;
        selected.push((index, class));
        crate::guarding::clear(state, key, Some(key.guid))?;
    }
    let mut rows = crate::reinforcements::enemy_rows(state)?;
    let mut extra_rows = Vec::new();
    for (index, selected_class) in selected {
        let (actor, row) = &mut rows[index];
        let class = classes.get(selected_class).ok_or("Farm crystal table index invalid")?;
        let definition = crate::prepared_data::monster(game, class)?;
        let original_width = actor.formation_mask.count_ones();
        *row = crate::monster_spawn::farm_crystal_replacement(state, game, actor, row, class)?;
        actor.class.clone_from(class);
        actor.definition = definition;
        state.live_runtime_buffs.remove(&actor.key);

        if original_width == 2 {
            // 511518 chooses the additional crystal during the reset.
            let class = state.rng.draw("Rules", "Farm large corpse additional crystal (511518)", Call::IntN(classes.len() as u32))?
                .parse::<u32>()? as usize;
            let class = classes.get(class).ok_or("Farm extra crystal table index invalid")?;
            extra_rows.push((index + 1, spawn_row(state, game, class)?));
        }
    }
    for (index, row) in extra_rows.into_iter().rev() {
        rows.insert(index, row);
    }
    crate::reinforcements::store_enemies(state, rows)
}

fn spawn_mash(state: &mut BattleState, game: &GameData, classes: &[String], replaceable: u32) -> Result<(), String> {
    let wave = state.input_context.farm_wave.as_ref().unwrap();
    let mut front = Vec::with_capacity(classes.len());
    for class in classes {
        let authored = game.monster_document(class)?;
        let prefers = authored.records_keyed("wave_spawning").next().and_then(|row| {
            dd_data::combat::text(row, "prefers_front").ok()
        }).is_some_and(|value| value.eq_ignore_ascii_case("true"));
        front.push(classes.len() <= 2 && prefers);
    }
    if classes.len() == 1 {
        let main = wave.mash_sources.keys().find(|index| {
            state.properties.value(RAID, &format!("{ROOT}/waveDungeons/{index}/isMain")) == Ok(&Value::Bool(true))
        }).ok_or("农场主地图的布阵概率缺失。")?;
        let chance = f32::from_bits(wave.mash_sources[main].as_ref().map_err(Clone::clone)?.prefer_front_bits);
        let roll = state.rng.draw("Rules", "Farm single monster preferred position", Call::FloatRange(0.0, 1.0))?.parse::<f32>()?;
        front[0] ^= chance <= roll;
    }
    place_mash(state, game, classes, &front, replaceable)?;
    let wave = state.input_context.farm_wave.as_mut().unwrap();
    wave.state = 0;
    wave.buffered_empty_ranks.fill(0);
    state.properties.set(RAID, &format!("{ROOT}/currWaveState"), Value::Uint32(0))?;
    state.properties.set(RAID, &format!("{ROOT}/bufferedSpawningSlotsAvailable"),
        Value::Words(wave.buffered_empty_ranks.clone()))
}

fn place_mash(
    state: &mut BattleState, game: &GameData, classes: &[String], front: &[bool], mut clear_ranks: u32,
) -> Result<(), String> {
    let mut replaced = Vec::new();
    // 5b3280 visits the battle-side array, using IsDead or the
    // class's can_be_summon_rank flag. The separate 6097f0 capacity
    // check counts special Farm crystal classes too.
    for actor in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none()) {
        if clear_ranks == 0 { break; }
        let dead = state.hp(actor.key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, actor);
        if dead || actor.definition.mechanics.lifecycle.can_be_summon_rank {
            replaced.push(actor.key);
            clear_ranks = clear_ranks.wrapping_sub(u32::from(actor.definition.size));
        }
    }
    for &key in &replaced {
        crate::guarding::clear(state, key, Some(key.guid))?;
        state.live_runtime_buffs.remove(&key);
        state.input_context.monster_damage_written.remove(&key);
    }
    let mut enemies = crate::reinforcements::enemy_rows(state)?;
    // Raid adds each body and applies its own spawn callbacks before
    // advancing to the next entry. A later Foreman isn't an earlier
    // Farmer's spawn target.
    enemies.retain(|(actor, _)| !replaced.contains(&actor.key));
    crate::reinforcements::store_enemies(state, enemies)?;
    for (class, &at_front) in classes.iter().zip(front) {
        let mut enemies = crate::reinforcements::enemy_rows(state)?;
        let width: u32 = enemies.iter().map(|(actor, _)| u32::from(actor.definition.size)).sum();
        let size = u32::from(crate::prepared_data::monster(game, class)?.size);
        if width + size > 4 {
            // 510cbb consumes the queued class but omits insertion.
            continue;
        }
        let row = spawn_row(state, game, class)?;
        let key = row.0.key;
        if at_front {
            enemies.insert(0, row);
        } else {
            enemies.push(row);
        }
        crate::reinforcements::store_enemies(state, enemies)?;
        let new = state.actors.iter().find(|actor| actor.key == key).ok_or("Farm spawn body absent")?.clone();
        crate::controlled_burn::cross_ranks(state, &new, 0, new.formation_mask)?;
        apply_wave_spawn_effects(state, game, key)?;
    }
    Ok(())
}

/// 5a53ac invokes the separate wave spawn vector. 5a54a0 traverses the
/// current Hero/Monster arrays by base-class match and draws Battle for
/// each target before applying the Effect directly.
fn apply_wave_spawn_effects(
    state: &mut BattleState, game: &GameData, key: crate::battle_state::ActorKey,
) -> Result<(), String> {
    let source = state.actors.iter().find(|actor| actor.key == key).ok_or("Farm spawn body absent")?.clone();
    for spawn in &source.definition.mechanics.lifecycle.wave_spawn {
        let targets = state.actors.iter().filter(|actor| match spawn.target_family.as_deref() {
            Some(family) => actor.definition.mechanics.family == family,
            None => actor.key == key,
        }).cloned().collect::<Vec<_>>();
        for target in targets {
            let roll = state.rng.draw("Battle", format_args!("{} wave spawn effect (5a5670)", spawn.effect.name),
                Call::Uniform)?.parse::<f32>()?;
            let pending = crate::effects::Pending { name: spawn.effect.name.clone(), performer: key,
                target: target.key, roll, critical: false, critical_multiplier: None };
            crate::stat_effect::positive_stats_with_skill(state, game, None, &pending, &source, &target)?;
        }
    }
    Ok(())
}


fn spawn_row(state: &mut BattleState, game: &GameData, class: &str) -> Result<(Actor, Node), String> {
    let guid = crate::reinforcements::allocate_monster_guid(state)?.guid;
    // The shared Steam spawn path already installs lighting and quest Buffs.
    let row = crate::monster_spawn::steam_ordinary_spawn_node(state, game, class, guid)?;
    let definition = crate::prepared_data::monster(game, class)?;
    Ok((Actor {
        key: crate::battle_state::ActorKey { side: Side::Monsters, guid },
        class: class.into(),
        formation_mask: 0,
        document: "battle-heroes".into(),
        actor_path: String::new(),
        path: String::new(),
        hero_skill_rank_override: None,
        immobilized: Some(false),
        death_wildfire_spread: Some(false),
        skip_combined_burn: Some(false),
        hero: None,
        definition,
    }, row))
}
