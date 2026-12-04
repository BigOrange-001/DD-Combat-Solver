//! Import a live schema-3 decision from its Battle/Hero and I2/H2 captures.
//! Campaign definitions and inventory support come from the pre-battle backup.
use crate::{
    battle_state::{ActorKey, BattleState, Side},
    content004,
    native_archive::{Archive, File},
    native_dson::Document,
    native_runtime::{
        Actor as RuntimeActor, Float32, NativeVector, QueueActor, QueueSlot, RuntimeInput,
    },
    native_schema::{Kind, Known, Projection, Schema, Value, decode},
    native_tree::{Node, Tree},
};
use dd_data::{combat::GameData, content::ContentConfig};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

#[derive(Deserialize)]
struct Boundary {
    birth: String,
    id: u32,
    pid: u32,
    phase: u32,
    round: u32,
    cursor: u32,
    actor_guid: u32,
    rules: u32,
    battle: u32,
    torch_bits: u32,
    ambush_torch_bits: u32,
    sample_schema: u32,
    serialized: bool,
    serialization_unchanged: bool,
    actors: Vec<LiveActor>,
    monster_guid_input: Option<MonsterGuidInput>,
    detached_complete: Option<bool>,
    detached_heroes: Option<Vec<crate::captor011::DetachedHero>>,
    auxiliary_seed: Option<u32>,
    controlled_complete: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MonsterGuidInput {
    next_guid: u32,
    offset: u32,
}

#[derive(Deserialize)]
struct LiveActor {
    side: usize,
    index: usize,
    address: String,
    guid: u32,
    mask: u32,
    hp: f32,
    stress: Option<f32>,
    native_hero: bool,
    stunned: f32,
    controlling_actor_guid: u32,
    controlling_duration: u32,
    runtime_buffs_hex: Option<String>,
}

pub(crate) struct ControlledSource {
    pub guid: u32,
    pub party: Vec<u32>,
    pub battle: Document,
    pub record: Node,
}

fn controlled_source(
    point: &Path,
    boundary: &Boundary,
    current: &LiveActor,
    current_battle: &Document,
) -> Result<ControlledSource, String> {
    let folder = point
        .parent()
        .ok_or("controlled Hero capture directory absent")?;
    let mut candidates = fs::read_dir(folder)
        .map_err(|error| error.to_string())?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|file| {
            file.as_path() < point
                && file.extension().is_some_and(|ext| ext == "json")
                && file.file_stem().is_some_and(|name| {
                    let name = name.to_string_lossy();
                    name.starts_with("live-")
                        && ["-hero", "-monster", "-turnstart"]
                            .iter()
                            .any(|suffix| name.ends_with(suffix))
                })
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable_by(|a, b| b.cmp(a));
    let mut witness = None;
    for candidate in candidates {
        let old: Boundary =
            serde_json::from_slice(&read(&candidate)?).map_err(|error| error.to_string())?;
        if !old.serialized
            || !old.serialization_unchanged
            || old.id >= boundary.id
            || old.pid != boundary.pid
            || old.birth != boundary.birth
        {
            continue;
        }
        if let Some(hero) = old.actors.iter().find(|hero| {
            hero.native_hero
                && hero.side == 0
                && hero.guid == current.guid
                && hero.address == current.address
        }) {
            let index = hero.index;
            let party = old
                .actors
                .iter()
                .filter(|hero| hero.side == 0)
                .map(|hero| hero.guid)
                .collect::<Vec<_>>();
            witness = Some((candidate, index, party));
            break;
        }
    }
    let (path, index, party) = witness.ok_or("no earlier full same-process Hero snapshot")?;
    let battle = Document::parse(&read(&path.with_extension("dson"))?)?;
    let schema = Schema::registered()?;
    if let Some(complete) = boundary.controlled_complete {
        if !complete || current_battle.children("/base_root/controlled_hero_snapshots")?.len() != 1 {
            return Err("无法预测: incomplete same-boundary controlled Hero writer observation".into());
        }
        let tree = Tree::import(current_battle, &schema.project(current_battle))?;
        let mut record = tree.at("/base_root/controlled_hero_snapshots/0")?.clone();
        record.name = "hero".into();
        let hp = Value::Float32 {
            bits: current.hp.to_bits(), value: f64::from(current.hp),
        };
        if record.at("actor/current_hp")?.value()? != &hp
            || record.at("actor/controlling_actor_guid")?.value()? != &Value::Uint32(current.controlling_actor_guid) {
            return Err("same-boundary controlled Hero data differs from the enemy-side observation".into());
        }
        return Ok(ControlledSource { guid: current.guid, party, battle, record });
    }
    let tree = Tree::import(&battle, &schema.project(&battle))?;
    let mut record = tree
        .at(&format!("/base_root/hero_snapshots/{index}"))?
        .clone();
    record.name = "hero".into();
    let float = |value: f32| Value::Float32 {
        bits: value.to_bits(),
        value: f64::from(value),
    };
    record.at_mut("actor/current_hp")?.set(float(current.hp))?;
    record
        .at_mut("actor/stunned")?
        .set(float(current.stunned))?;
    record.at_mut("m_Stress")?.set(float(
        current.stress.ok_or("controlled Hero stress absent")?,
    ))?;
    record
        .at_mut("actor/controlling_actor_guid")?
        .set(Value::Uint32(current.controlling_actor_guid))?;
    record
        .at_mut("actor/controlling_duration")?
        .set(Value::Uint32(current.controlling_duration))?;
    for field in ["rounds_in_ranks", "check_round_ranks"] {
        record
            .at_mut(&format!("actor/{field}"))?
            .set(Value::Uint32(0))?;
    }
    let encoded = current
        .runtime_buffs_hex
        .as_deref()
        .ok_or("controlled Hero runtime Buffs absent")?;
    if encoded.len() % (2 * 0x1d8) != 0 || !encoded.is_ascii() {
        return Err("invalid controlled Hero runtime Buff length".into());
    }
    let raw = encoded
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16)
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut next_guid = match record.at("actor/buff_group_next_guid")?.value()? {
        Value::Uint32(n) => *n,
        _ => return Err("controlled Hero Buff counter type".into()),
    };
    let buffs = record.at_mut("actor/buff_group")?.children_mut()?;
    let mut known = Vec::new();
    for row in raw.chunks_exact(0x1d8) {
        let word = |offset| u32::from_le_bytes(row[offset..offset + 4].try_into().unwrap());
        let text = |offset: usize| {
            let bytes = row[8 + offset..8 + offset + 65]
                .split(|byte| *byte == 0)
                .next()
                .unwrap();
            std::str::from_utf8(bytes).map_err(|error| error.to_string())
        };
        let guid = word(0);
        let source = word(8 + 0x54);
        if matches!(source, 5 | 6 | 16 | 18 | 21 | 26) {
            continue;
        }
        let name = guid.to_string();
        let mut node = if let Some(node) = buffs.iter().find(|node| node.name == name) {
            node.clone()
        } else if matches!(source, 1 | 30)
            && matches!(word(8), 2 | 3)
            && word(8 + 0x50) == 9
            && [0x58, 0x5c, 0xa8, 0xb0, 0x13c, 0x140, 0x144, 0x148]
                .iter().all(|offset| word(8 + offset) == 0)
            && [0x60, 0xac, 0xb4, 0xf8].iter().all(|offset| row[8 + offset] == 0)
            && !text(0x61)?.is_empty()
        {
            // A controlled Hero can gain ordinary named self/critical Buffs.
            // Their current instance is captured even when the friendly
            // Hero save has no row for this GUID.
            let mut node = crate::skill_buffs::stat_buff_node(
                word(8), text(4)?, 0.0, 0, source, 0, "",
            );
            node.name = name;
            node.at_mut("id")?.set(Value::String(text(0x61)?.to_owned()))?;
            node.at_mut("is_clear_debuff_valid")?.set(Value::Bool(row[8 + 0x150] != 0))?;
            node.at_mut("remove_on_battle_complete")?.set(Value::Bool(row[8 + 0xad] != 0))?;
            node
        } else if source == 2
            && matches!(word(8), 2 | 3)
            && word(8 + 0x50) == 9
            && [0x58, 0xa8, 0xb0, 0x13c, 0x140, 0x144, 0x148]
                .iter()
                .all(|offset| word(8 + offset) == 0)
            && [0x60, 0x61, 0xac, 0xad, 0xf8]
                .iter()
                .all(|offset| row[8 + offset] == 0)
            && matches!((word(8 + 0x5c), text(0xb4)?), (0, "") | (13, "tagged"))
            && row[8 + 0x150] == 1
        {
            // The instant skill row can have been refreshed after the last
            // friendly save. Its live instance specifies every saved field.
            let mut node = crate::skill_buffs::stat_buff_node(
                word(8),
                text(4)?,
                0.0,
                0,
                source,
                word(8 + 0x5c),
                text(0xb4)?,
            );
            node.name = name;
            node
        } else {
            return Err("controlled Hero gained an unsaved Buff without a source snapshot".into());
        };
        if node.at("stat_type")?.value()? != &Value::Uint32(word(8))
            || node.at("source")?.value()? != &Value::Uint32(source)
        {
            return Err("controlled Hero Buff identity differs from source snapshot".into());
        }
        node.at_mut("duration")?
            .set(Value::Int32(word(8 + 0x4c) as i32))?;
        node.at_mut("amount")?
            .set(float(f32::from_bits(word(8 + 0x48))))?;
        next_guid = next_guid.max(
            guid.checked_add(1)
                .ok_or("controlled Hero Buff GUID overflow")?,
        );
        known.push(node);
    }
    *buffs = known;
    record
        .at_mut("actor/buff_group_next_guid")?
        .set(Value::Uint32(next_guid))?;
    Ok(ControlledSource {
        guid: current.guid,
        party,
        battle,
        record,
    })
}

struct PriorInput {
    runtime: RuntimeInput,
    history: crate::native_history::Input,
}

#[derive(Deserialize)]
pub struct PriorDeath {
    point: PathBuf,
    enemy_index: usize,
    guid: u32,
}

pub fn restore_pending_loot(
    state: &mut BattleState,
    game: &GameData,
    decision: &Path,
    deaths: &[PriorDeath],
) -> Result<(), String> {
    if deaths.is_empty() {
        return Ok(());
    }
    if state
        .properties
        .value("persist.raid.json", "/base_root/raid_instance/type")?
        == &Value::String("wave".into())
    {
        return Err("live pending loot restoration is outside wave battles".into());
    }
    let mut codes = Vec::new();
    for death in deaths {
        if death.point.parent() != decision.parent()
            || death.point.as_path() >= decision
            || death.point.extension().is_none_or(|ext| ext != "json")
        {
            return Err("pending loot history is not earlier in this scene".into());
        }
        let old = Document::parse(&read(&death.point.with_extension("dson"))?)?;
        let path = format!("/base_root/battle/enemies/{}", death.enemy_index);
        if old.byte(&format!("{path}/is_hero"))? != 0
            || old.u32(&format!("{path}/data/battle_guid"))? != death.guid
        {
            return Err("pending loot history actor identity differs".into());
        }
        if old.byte(&format!("{path}/data/can_spawn_loot"))? == 1 {
            let class = old.string(&format!("{path}/data/monster_class"))?;
            codes.extend(crate::loot::class_codes(game, &class)?);
        }
    }
    if !codes.is_empty() {
        crate::loot::append_battle_codes(&mut state.properties, codes)?;
    }
    Ok(())
}

pub fn restore_monster_guid_base(
    state: &mut BattleState,
    decision: &Path,
    opening: &Path,
    source: &Path,
) -> Result<(), String> {
    if opening.parent() != decision.parent()
        || opening > decision
        || opening.extension().is_none_or(|ext| ext != "json")
    {
        return Err("Monster GUID history has no same-scene opening boundary".into());
    }
    let boundary: Boundary = serde_json::from_slice(&read(decision)?).map_err(|error| error.to_string())?;
    if let Some(input) = boundary.monster_guid_input {
        if !boundary.serialized || !boundary.serialization_unchanged
            || state.current_actor()?.key.side != Side::Monsters
            || state.properties.value("battle-heroes", "/base_root/battle/monster_actor_guid_offset")?
                != &Value::Uint32(input.offset)
        {
            return Err("无法预测: live Campaign GUID input differs from decision boundary".into());
        }
        return state.properties.set("persist.roster.json", "/base_root/nextGuid", Value::Uint32(input.next_guid));
    }
    let opening = Document::parse(&read(&opening.with_extension("dson"))?)?;
    let offset = opening.u32("/base_root/battle/monster_actor_guid_offset")?;
    let mut guids = Vec::new();
    for row in opening.children("/base_root/battle/enemies")? {
        if opening.byte(&format!("{}/is_hero", row.path))? != 0 {
            return Err("Monster GUID opening has a controlled Hero".into());
        }
        guids.push(opening.u32(&format!("{}/data/battle_guid", row.path))?);
    }
    guids.sort_unstable();
    let Some(&last) = guids.last() else {
        return Err("Monster GUID opening is empty".into());
    };
    let inferred = last.checked_sub(offset).filter(|base| {
        offset as usize == guids.len() && guids.iter().copied().eq(*base + 1..=last)
    });
    let base = if let Some(base) = inferred {
        base
    } else {
        // A resumed fight may have consumed allocations for enemies that
        // already died. Its saved roster carries the original base.
        let raid = Document::parse(&read(&source.join("profile_0/persist.raid.json"))?)?;
        let saved_offset = raid.u32("/base_root/battle/monster_actor_guid_offset")?;
        let mut saved_guids = raid.children("/base_root/battle/enemies")?.iter()
            .map(|row| raid.u32(&format!("{}/data/battle_guid", row.path)))
            .collect::<Result<Vec<_>, _>>()?;
        saved_guids.sort_unstable();
        let roster = Document::parse(&read(&source.join("profile_0/persist.roster.json"))?)?;
        let base = roster.u32("/base_root/nextGuid")?;
        if saved_offset != offset || saved_guids != guids
            || guids.iter().any(|guid| !guid.checked_sub(base).is_some_and(|slot| (1..=offset).contains(&slot)))
        {
            return Err("Monster GUID history does not match resumed battle".into());
        }
        state.input_context.uncertain_resumed_monster_guid_base = true;
        base
    };
    state.properties.set(
        "persist.roster.json",
        "/base_root/nextGuid",
        Value::Uint32(base),
    )
}

/// EffectApply calls Battle::UpdateControl after assigning the controller.
/// The enemy serializer stores only the roster reference for that Hero.
pub(crate) fn take_control(
    state: &mut BattleState,
    game: &GameData,
    target: ActorKey,
    controller: ActorKey,
    duration: u32,
) -> Result<bool, String> {
    let mut actor = state
        .actors
        .iter()
        .find(|actor| actor.key == target)
        .ok_or("control target absent")?
        .clone();
    if target.side != Side::Heroes
        || controller.side != Side::Monsters
        || actor.hero.is_none()
        || state.hp(target)? <= 0.0
        || state
            .actors
            .iter()
            .any(|a| a.key.side == Side::Monsters && a.hero.is_some())
    {
        return Err(
            "无法预测: control requires the original living Hero and single control slot"
                .into(),
        );
    }
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    let mut enemies = crate::reinforcements::enemy_rows(state)?;
    let mut removed_body = false;
    let insertion = if steam {
        // 5b273f counts replaceable ranks as available for control.
        // 5b301c cancels the newly assigned controller when there is no room.
        let occupied = enemies.iter().filter(|(member, _)| {
            member.hero.is_some() || !member.definition.mechanics.lifecycle.can_be_summon_rank
        }).map(|(member, _)| u32::from(member.definition.size)).sum::<u32>();
        if occupied + u32::from(actor.definition.size) > 4 {
            return Ok(false);
        }
        crate::guarding::clear_control_links(state, target)?;
        // Re-read enemy rows after clearing guard links.
        enemies = crate::reinforcements::enemy_rows(state)?;
        let mut replacements = Vec::new();
        let mut freed = 0;
        for (index, (member, _)) in enemies.iter().enumerate() {
            if member.hero.is_none() && (member.definition.mechanics.lifecycle.can_be_summon_rank
                || crate::monster_life::guard_is_dead(state, member)?)
            {
                replacements.push(index);
                freed += member.definition.size;
                if freed >= actor.definition.size {
                    break;
                }
            }
        }
        removed_body = !replacements.is_empty();
        for index in replacements.into_iter().rev() {
            crate::reinforcements::remove_summon_body(state, &mut enemies, index);
        }
        // 5b2938 takes the class's controlled target mask. 5afa40 inserts
        // a new actor with no prior rank before a body spanning that rank.
        let rank = game.hero_document(&actor.class)?.records_keyed("controlled").next()
            .map(|row| dd_data::combat::text(row, "target_rank").and_then(|text| {
                text.parse::<usize>().map_err(|error| error.to_string())
            })).transpose()?.unwrap_or(1);
        if !(1..=4).contains(&rank) {
            return Err("invalid original controlled Hero rank".into());
        }
        let mut width = 0;
        actor.formation_mask = 0;
        enemies.iter().position(|(member, _)| {
            width += usize::from(member.definition.size);
            rank <= width
        }).unwrap_or(enemies.len())
    } else {
        0
    };
    let snapshots = "/base_root/hero_snapshots";
    let mut snapshots = state.properties.subtree("battle-heroes", snapshots)?;
    let index = actor.hero.as_ref().unwrap().snapshot_index;
    let mut character = snapshots.children_mut()?.remove(index);
    character.name = "hero".into();
    character
        .at_mut("actor/controlling_actor_guid")?
        .set(Value::Uint32(controller.guid))?;
    character
        .at_mut("actor/controlling_duration")?
        .set(Value::Uint32(duration))?;
    for field in ["rounds_in_ranks", "check_round_ranks"] {
        character
            .at_mut(&format!("actor/{field}"))?
            .set(Value::Uint32(0))?;
    }
    actor.key.side = Side::Monsters;
    actor.document = format!("live-controlled-hero-{}", target.guid);
    actor.path = "/base_root/hero".into();
    actor.actor_path = format!("{}/actor", actor.path);
    state
        .properties
        .insert_live_actor(&actor.document, character)?;
    enemies.insert(
        insertion,
        (
            actor,
            Node::object(
                "0",
                vec![
                    Node::primitive("is_hero", Value::Bool(true)),
                    Node::object(
                        "data",
                        vec![Node::primitive("roster_guid", Value::Uint32(target.guid))],
                    ),
                ],
            ),
        ),
    );
    let previous = Arc::clone(&state.actors);
    let friends = Arc::make_mut(&mut state.actors);
    friends.retain(|candidate| candidate.key != target);
    let mut guids = Vec::new();
    for (index, hero) in friends
        .iter_mut()
        .filter(|a| a.key.side == Side::Heroes)
        .enumerate()
    {
        let node = &mut snapshots.children_mut()?[index];
        node.name = index.to_string();
        let rank = 1 << index;
        if hero.formation_mask != rank {
            for field in ["rounds_in_ranks", "check_round_ranks"] {
                node.at_mut(&format!("actor/{field}"))?
                    .set(Value::Uint32(0))?;
            }
        }
        hero.formation_mask = rank;
        hero.path = format!("/base_root/hero_snapshots/{index}");
        hero.actor_path = format!("{}/actor", hero.path);
        Arc::make_mut(
            hero.hero
                .as_mut()
                .ok_or("live friendly Hero record absent")?,
        )
        .snapshot_index = index;
        guids.push(hero.key.guid);
    }
    state
        .properties
        .replace_subtree("battle-heroes", "/base_root/hero_snapshots", snapshots)?;
    state.properties.set(
        "persist.raid.json",
        "/base_root/party/heroes",
        Value::Words(guids.clone()),
    )?;
    let party = Arc::make_mut(&mut state.party);
    party.heroes = guids.clone();
    party
        .fields
        .known
        .get_mut("/base_root/party/heroes")
        .ok_or("live Party list absent")?
        .value = Value::Words(guids);
    for slot in &mut state.queue {
        if slot.actor == Some(target) {
            slot.actor = Some(ActorKey {
                side: Side::Monsters,
                guid: target.guid,
            });
        }
    }
    crate::reinforcements::store_enemies(state, enemies)?;
    let controlled = ActorKey { side: Side::Monsters, guid: target.guid };
    rekey_hero_state(state, target, controlled);
    let hero = state.actors.iter().find(|actor| actor.key == controlled).ok_or("controlled Hero absent")?.clone();
    if steam {
        for after in state.actors.iter().filter(|actor| actor.key.side == Side::Heroes).cloned().collect::<Vec<_>>() {
            if let Some(before) = previous.iter().find(|actor| actor.key == after.key)
                && before.formation_mask != after.formation_mask
            {
                crate::hp_reaction011::cleanup_actor(state, game, &after)?;
                crate::controlled_burn::cross_ranks(state, &after, before.formation_mask, after.formation_mask)?;
            }
        }
        crate::hp_reaction011::cleanup_actor(state, game, &hero)?;
        crate::controlled_burn::cross_ranks(state, &hero, 0, hero.formation_mask)?;
    }
    if removed_body {
        crate::initiative::save_queue_side(state, Side::Monsters)?;
    }
    Ok(true)
}

/// Return the actual Hero to the rear of the original party and keep their
/// current Hero initiative entry. The enemy row only held a roster reference.
pub(crate) fn return_controlled_hero(state: &mut BattleState, key: ActorKey) -> Result<ActorKey, String> {
    if state.steam_qualification.is_some() && state.route_loot.is_some() {
        crate::guarding::clear_control_links(state, key)?;
    }
    let mut enemies = crate::reinforcements::enemy_rows(state)?;
    let index = enemies.iter().position(|(actor, _)| actor.key == key && actor.hero.is_some())
        .ok_or("controlled Hero reference absent")?;
    let (mut actor, _) = enemies.remove(index);
    let mut root = state.properties.subtree("battle-heroes", "/base_root")?;
    if root.at("controlled_hero_snapshots/0").is_err() && !state.input_context.steam_boss_rules {
        return Err("无法预测: controlled Hero return requires its full current native snapshot".into());
    }
    let mut record = state.properties.subtree(&actor.document, &actor.path)?;
    let snapshots = root.at_mut("hero_snapshots")?.children_mut()?;
    let rank = snapshots.len();
    if rank >= 4 { return Err("controlled Hero has no rear party position".into()); }
    record.name = rank.to_string();
    for field in ["controlling_actor_guid", "controlling_duration"] {
        record.at_mut(&format!("actor/{field}"))?.set(Value::Uint32(0))?;
    }
    snapshots.push(record);
    root.children_mut()?.retain(|node| node.name != "controlled_hero_snapshots");
    state.properties.replace_subtree("battle-heroes", "/base_root", root)?;
    crate::reinforcements::store_enemies(state, enemies)?;

    actor.key.side = Side::Heroes;
    actor.document = "battle-heroes".into();
    actor.path = format!("/base_root/hero_snapshots/{rank}");
    actor.actor_path = format!("{}/actor", actor.path);
    let restored = actor.key;
    let mut order = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes)
        .map(|actor| actor.key).collect::<Vec<_>>();
    Arc::make_mut(&mut state.actors).insert(rank, actor);
    order.push(restored);
    crate::movement::store_hero_order(state, &order, &[restored], None)?;
    for slot in state.queue.iter_mut().filter(|slot| slot.actor == Some(key)) {
        slot.actor = Some(restored);
    }
    rekey_hero_state(state, key, restored);
    if state.input_context.steam_boss_rules {
        // UpdateControl invokes SelectCombatAbility(-1) on the returned
        // Hero (Linux acee29), dropping the retained selection and its Buffs.
        crate::skill_buffs::clear_retained_skill(state, restored);
        let hero = state.actors.iter().find(|actor| actor.key == restored).ok_or("returned Hero absent")?;
        let path = format!("{}/buff_group", hero.actor_path);
        let mut group = state.properties.subtree(&hero.document, &path)?;
        group.children_mut()?.retain(|row| row.at("source").and_then(Node::value) != Ok(&Value::Uint32(2)));
        state.properties.replace_subtree(&hero.document, &path, group)?;
    }
    Ok(restored)
}

fn rekey_hero_state(state: &mut BattleState, from: ActorKey, to: ActorKey) {
    fn move_row<T>(map: &mut std::collections::BTreeMap<ActorKey, T>, from: ActorKey, to: ActorKey) {
        if let Some(row) = map.remove(&from) {
            map.insert(to, row);
        }
    }
    move_row(&mut state.live_runtime_buffs, from, to);
    let ctx = &mut state.input_context;
    move_row(&mut ctx.tracked_supply_buffs, from, to);
    move_row(&mut ctx.shard_dust_uses, from, to);
    move_row(&mut ctx.retained_skills, from, to);
    if ctx.known_empty_selections.remove(&from) {
        ctx.known_empty_selections.insert(to);
    }
    let sources = ctx.horror_stress_sources
        .range((from, 0)..=(from, u32::MAX))
        .map(|(&(key, guid), &source)| ((key, guid), source))
        .collect::<Vec<_>>();
    for (key, source) in sources {
        ctx.horror_stress_sources.remove(&key);
        ctx.horror_stress_sources.insert((to, key.1), source);
    }
    if let Some(history) = &mut ctx.trait_history
        && let Some(hero) = history.heroes.iter_mut().find(|hero| hero.actor == from)
    {
        hero.actor = to;
    }
    crate::resolve::rekey_hero(state, from, to);
}

fn prior_input(point: &Path, boundary: &Boundary) -> Result<PriorInput, String> {
    let folder = point
        .parent()
        .ok_or("turn-start capture directory absent")?;
    let files = fs::read_dir(folder).map_err(|error| error.to_string())?;
    let stem = point.file_stem().ok_or("turn-start filename absent")?;
    let path = files
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "i2")
                && path.file_stem().is_some_and(|prior| prior < stem)
        })
        .max()
        .ok_or("turn-start capture has no earlier same-scene I2")?;
    let before: Boundary = serde_json::from_slice(&read(&path.with_extension("json"))?)
        .map_err(|error| error.to_string())?;
    if before.id >= boundary.id || before.pid != boundary.pid || before.birth != boundary.birth {
        return Err("prior I2 process or chronology differs".into());
    }
    let runtime = RuntimeInput::parse_live_decision(&read(&path)?)?;
    let history_bytes = read(&path.with_extension("h2"))?;
    let history = crate::native_history::Input::parse(
        &history_bytes,
        &runtime,
        u64::from_str_radix(&boundary.birth, 16).map_err(|error| error.to_string())?,
        hex_sha(&history_bytes),
    )?;
    Ok(PriorInput { runtime, history })
}

fn turn_runtime(
    boundary: &Boundary,
    battle: &Document,
    earlier: &RuntimeInput,
) -> Result<RuntimeInput, String> {
    let mut runtime = earlier.clone();
    let captured_float = |number: f32| Float32 {
        bits: number.to_bits(),
        value: f64::from(number),
    };
    let mut parties = [Vec::new(), Vec::new()];
    for unit in &boundary.actors {
        let side = parties
            .get_mut(unit.side)
            .ok_or("invalid turn-start faction")?;
        if unit.index != side.len() || (unit.side == 0 && !unit.native_hero) {
            return Err("turn-start capture has an unsupported controlled formation".into());
        }
        let address = u64::from_str_radix(
            unit.address
                .strip_prefix("0x")
                .ok_or("actor address prefix absent")?,
            16,
        )
        .map_err(|error| error.to_string())?;
        let override_rank = earlier
            .parties
            .iter()
            .flat_map(|party| party.slots.iter().flatten())
            .find(|actor| actor.guid == unit.guid && actor.address == address && actor.is_hero)
            .and_then(|actor| actor.skill_rank_override);
        side.push(Some(RuntimeActor {
            address,
            guid: unit.guid,
            is_hero: unit.native_hero,
            formation_mask: unit.mask,
            hp: captured_float(unit.hp),
            stress: unit.stress.map(captured_float),
            skill_rank_override: override_rank,
        }));
    }
    let mut saved = Vec::new();
    let mut has_daze_field = None;
    for (side, side_name, guid_field) in
        [(0, "heroes", "roster_guid"), (1, "monsters", "battle_guid")]
    {
        let path = format!("/base_root/battle/initiative/{side_name}");
        for field in battle.children(&path)? {
            let guid = battle.u32(&format!("{}/{guid_field}", field.path))?;
            let actor = parties
                .iter()
                .flatten()
                .flatten()
                .find(|actor| actor.guid == guid && actor.is_hero == (side == 0))
                .ok_or("saved initiative refers to an absent turn-start actor")?;
            let mut raw = vec![0; 24];
            raw[..8].copy_from_slice(&actor.address.to_le_bytes());
            raw[8..12].copy_from_slice(
                &battle
                    .u32(&format!("{}/initiative", field.path))?
                    .to_le_bytes(),
            );
            raw[12] = battle.byte(&format!("{}/is_bonus", field.path))?;
            let daze_flag = format!("{}/is_daze_deferred", field.path);
            let has_field = battle.field(&daze_flag).is_ok();
            if has_daze_field.replace(has_field).is_some_and(|old| old != has_field) {
                return Err("inconsistent saved daze initiative fields".into());
            }
            if has_field {
                raw[20] = battle.byte(&daze_flag)?;
            }
            raw[16..20].copy_from_slice(
                &battle
                    .u32(&format!("{}/combat_skill_id_override", field.path))?
                    .to_le_bytes(),
            );
            saved.push(QueueSlot {
                raw,
                actor: Some(QueueActor {
                    address: actor.address,
                    guid,
                }),
            });
        }
    }
    let revision = |row: &QueueSlot| u32::from_le_bytes(row.raw[8..12].try_into().unwrap());
    let queue = if earlier.round == boundary.round {
        let mut remaining = saved;
        let mut queue = Vec::new();
        for before in &earlier.queue {
            let position = before.actor.as_ref().and_then(|old| {
                remaining.iter().position(|row| {
                    row.actor
                        .as_ref()
                        .is_some_and(|actor| actor.guid == old.guid && actor.address == old.address)
                        && row.raw[8..20] == before.raw[8..20]
                        && (has_daze_field != Some(true) || row.raw[20] == before.raw[20])
                })
            });
            queue.push(match position {
                Some(position) => remaining.remove(position),
                None => QueueSlot {
                    raw: vec![0; 24],
                    actor: None,
                },
            });
        }
        if !remaining.is_empty() {
            return Err(
                "turn-start initiative has a new or changed slot since the previous I2".into(),
            );
        }
        queue
    } else {
        if earlier.round.checked_add(1) != Some(boundary.round) || boundary.cursor != 0 {
            return Err("turn-start queue lacks same-round or next-round evidence".into());
        }
        saved.sort_by(|a, b| f32::from_bits(revision(b)).total_cmp(&f32::from_bits(revision(a))));
        if saved
            .windows(2)
            .any(|pair| revision(&pair[0]) == revision(&pair[1]))
        {
            return Err("cross-round turn-start initiative has an ambiguous tie".into());
        }
        saved
    };
    runtime.phase = boundary.phase;
    runtime.round = boundary.round;
    runtime.cursor = boundary.cursor;
    runtime.battle_seed = boundary.battle;
    runtime.rules_seed = boundary.rules;
    runtime.torch = captured_float(f32::from_bits(boundary.torch_bits));
    runtime.ambush_torch_bits = boundary.ambush_torch_bits;
    runtime.queue = queue;
    runtime.queue_vector = NativeVector {
        begin: 0,
        end: 0,
        count: runtime.queue.len() as u32,
        stride: 24,
    };
    for (party, slots) in runtime.parties.iter_mut().zip(parties) {
        party.vector = NativeVector {
            begin: 0,
            end: 0,
            count: slots.len() as u32,
            stride: 8,
        };
        party.slots = slots;
    }
    Ok(runtime)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn hex_sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

type WriterTypes = BTreeMap<String, BTreeMap<String, (Kind, Vec<u32>)>>;

fn backup_path(path: &str) -> String {
    // The original Activate goal saver writes the same counter under its
    // goal ID, whether the goal belongs to the quest or town progression.
    if let Some((parent, "curios_activated_count")) = path.rsplit_once('/')
        && let Some((group, _goal_id)) = parent.rsplit_once('/')
        && matches!(group, "/base_root/raid_instance" | "/base_root/raid_instance/town_progression_goals")
    {
        return format!("{group}/@activate_goal/curios_activated_count");
    }
    let areas = path.starts_with("/base_root/map/static_dynamic/areas/");
    path.split('/')
        .enumerate()
        .map(|(index, part)| {
            let bytes = part.as_bytes();
            if part.starts_with("kill_") && path.starts_with("/base_root/raid_instance/") {
                "@kill_goal"
            } else if !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit) {
                "#"
            } else if areas && index == 5 {
                "@area"
            } else if bytes.starts_with(b"tile")
                && bytes.len() > 4
                && bytes[4..].iter().all(u8::is_ascii_digit)
            {
                "#tile"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn project_backup(schema: &Schema, name: &str, doc: &Document) -> Result<Projection, String> {
    static TYPES: OnceLock<WriterTypes> = OnceLock::new();
    let types = TYPES.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../schema/live-backup-writer-types-28063.json"
        ))
        .expect("registered backup writer declarations")
    });
    let mut projection = schema.project(doc);
    if let Some(rows) = types.get(name) {
        let mut admitted = Vec::new();
        for issue in &projection.unknown {
            if let Some((kind, callers)) = rows.get(&issue.path).or_else(|| rows.get(&backup_path(&issue.path))) {
                let value = decode(doc, doc.field(&issue.path)?, *kind)?;
                admitted.push((
                    issue.path.clone(),
                    Known {
                        kind: *kind,
                        value,
                        source_calls: callers.iter().map(|rva| format!("{rva:#x}")).collect(),
                    },
                ));
            }
        }
        projection.known.extend(admitted);
        projection
            .unknown
            .retain(|row| !projection.known.contains_key(&row.path));
    }
    Ok(projection)
}

fn load_archive(root: &Path) -> Result<Archive, String> {
    let schema = Schema::registered()?;
    let mut files = Vec::new();
    for name in [
        "persist.game.json",
        "persist.raid.json",
        "persist.roster.json",
        "persist.map.json",
    ] {
        let raw = read(&root.join(name))?;
        let document = Document::parse(&raw)?;
        files.push(File {
            name: name.into(),
            sha256: hex_sha(&raw),
            projection: project_backup(&schema, name, &document)?,
            document,
        });
    }
    Ok(Archive {
        files,
        observed_events: 0,
        unassigned_events: 0,
        field_events: vec![],
    })
}

pub(crate) fn teleport_destinations(map: &Document, raid: &Document) -> Result<Vec<String>, String> {
    let static_map = map.embedded("/base_root/map/static_dynamic/static_save")?;
    let areas = static_map.children("/base_root/areas")?;
    // RaidDisplay::Teleport asks for the current area's name plus "_dest".
    // The tags are authored on the destination areas, not on the caster.
    if static_map.fields.iter().any(|field| field.name == "tags") {
        let source = raid.payload("/base_root/in_area")?;
        let source = std::str::from_utf8(&source).map_err(|error| error.to_string())?;
        let name = static_map.string(&format!("/base_root/areas/{source}/name"))?;
        let tag = format!("{name}_dest");
        let tagged = areas.iter().filter(|area|
            static_map.field(&format!("{}/tags/{tag}", area.path)).is_ok())
            .map(|area| area.name.clone()).collect::<Vec<_>>();
        if !tagged.is_empty() {
            return Ok(tagged);
        }
    }
    let mut visited = Vec::new();
    for area in areas {
        if static_map.u32(&format!("{}/kind", area.path))? == 0
            && map.u32(&format!("/base_root/map/static_dynamic/areas/{}/knowledge", area.name))? == 3
        {
            visited.push(area.name.clone());
        }
    }
    Ok(visited)
}

pub(crate) fn install_battle<'a>(
    archive: &'a mut Archive,
    battle: &Document,
    runtime: &RuntimeInput,
) -> Result<&'a mut File, String> {
    let raid = archive.file("persist.raid.json")?;
    let tree = Tree::import(&raid.document, &raid.projection)?;
    install_battle_with_raid_tree(archive, battle, runtime, tree)
}

pub(crate) fn install_battle_with_raid_tree<'a>(
    archive: &'a mut Archive,
    battle: &Document,
    runtime: &RuntimeInput,
    mut tree: Tree,
) -> Result<&'a mut File, String> {
    let schema = Schema::registered()?;
    let battle_tree = Tree::import(battle, &schema.project(battle))?;
    let raid = archive
        .files
        .iter_mut()
        .find(|f| f.name == "persist.raid.json")
        .ok_or("missing pre-battle Raid support")?;
    let ids = runtime.parties[0]
        .slots
        .iter()
        .map(|row| {
            row.as_ref()
                .map(|actor| actor.guid)
                .ok_or("missing live Party member")
        })
        .collect::<Result<Vec<_>, _>>()?;
    tree.at_mut("/base_root/party/heroes")?
        .set(Value::Words(ids))?;
    tree.at_mut("/base_root/inbattle")?.set(Value::Bool(true))?;
    tree.at_mut("/base_root/ambush_start_torchlight")?
        .set(Value::Float32 {
            bits: runtime.ambush_torch_bits,
            value: f64::from(f32::from_bits(runtime.ambush_torch_bits)),
        })?;
    let children = tree.root.children_mut()?;
    children.retain(|node| node.name != "battle");
    children.push(battle_tree.at("/base_root/battle")?.clone());
    raid.document = tree.document(&tree.root)?;
    raid.projection = project_backup(&schema, &raid.name, &raid.document)?;
    Ok(raid)
}

pub struct Importer {
    game_root: PathBuf,
    games: Vec<(ContentConfig, Arc<GameData>)>,
    profiles: BTreeMap<PathBuf, CampaignSupport>,
}

struct CampaignSupport {
    archive: Archive,
    upgrades: crate::upgrade_source::Source,
    game: Arc<GameData>,
    district: crate::district_light011::Context,
    town: crate::town_activity011::Context,
    configured_region: Option<String>,
}

impl Importer {
    pub fn new(game_root: PathBuf) -> Self {
        Self {
            game_root,
            games: vec![],
            profiles: BTreeMap::new(),
        }
    }

    fn campaign(&mut self, source: &Path) -> Result<CampaignSupport, String> {
        let support = source.join("profile_0");
        let archive = load_archive(&support)?;
        let game_doc = &archive.file("persist.game.json")?.document;
        let content = content004::original(game_doc)?.with_enabled_boss_candidates()?;
        let activation_order = game_doc
            .children("/base_root/dlc")?
            .iter()
            .map(|row| game_doc.string(&format!("{}/name", row.path)))
            .collect::<Result<Vec<_>, _>>()?;
        let game = if let Some((_, game)) = self.games.iter().find(|(key, _)| key == &content) {
            Arc::clone(game)
        } else {
            let loaded = GameData::load_frozen004(&self.game_root, content.clone())?;
            crate::prepared_data::prepare(&loaded)?;
            let game = Arc::new(loaded);
            self.games.push((content, Arc::clone(&game)));
            game
        };
        crate::trinket_loot::catalog(&game, &activation_order)?;
        let upgrades = crate::upgrade_source::Source::parse_development010(&read(
            &support.join("persist.upgrades.json"),
        )?)?;
        let town_save = read(&support.join("persist.town.json"))?;
        let district = crate::district_light011::Context::from_before_save(&game, &town_save)?;
        let town = crate::town_activity011::Context::from_before_save(&town_save)?;
        let configured_region = if source.join("source.json").is_file() {
            let registration: serde_json::Value = serde_json::from_slice(&read(&source.join("source.json"))?)
                .map_err(|error| format!("invalid pre-battle source registration: {error}"))?;
            // The controlled Boss room setup changes RaidInstance's dungeon
            // while retaining the embarkation region in persist.game.
            (registration["source_type"].as_str() == Some("011-live-configured")
                && registration["boss"].is_string()
                && registration["raid_changes"]["/base_root/raid_instance/dungeon"].is_string())
                .then(|| registration["dungeon"].as_str().map(str::to_owned))
                .flatten()
        } else {
            None
        };
        Ok(CampaignSupport {
            archive,
            upgrades,
            game,
            district,
            town,
            configured_region,
        })
    }

    pub fn load(
        &mut self,
        source: &Path,
        point: &Path,
    ) -> Result<(BattleState, Arc<GameData>), String> {
        let raw = read(point)?;
        let boundary: Boundary = serde_json::from_slice(&raw).map_err(|error| error.to_string())?;
        if boundary.sample_schema != 3 || !boundary.serialized || !boundary.serialization_unchanged
        {
            return Err("unsupported or incomplete live decision capture".into());
        }
        let battle = Document::parse(&read(&point.with_extension("dson"))?)?;
        let runtime_path = point.with_extension("i2");
        let earlier = if boundary.phase == 17 {
            Some(prior_input(point, &boundary)?)
        } else {
            None
        };
        let runtime = if let Some(prior) = &earlier {
            turn_runtime(&boundary, &battle, &prior.runtime)?
        } else {
            RuntimeInput::parse_live_decision(&read(&runtime_path)?)?
        };
        if (
            boundary.phase,
            boundary.round,
            boundary.cursor,
            boundary.rules,
            boundary.battle,
            boundary.torch_bits,
            boundary.ambush_torch_bits,
        ) != (
            runtime.phase,
            runtime.round,
            runtime.cursor,
            runtime.rules_seed,
            runtime.battle_seed,
            runtime.torch.bits,
            runtime.ambush_torch_bits,
        ) {
            return Err("live boundary disagrees with same-point I2".into());
        }
        let controlled = boundary
            .actors
            .iter()
            .find(|actor| actor.native_hero && actor.side == 1)
            .map(|actor| controlled_source(point, &boundary, actor, &battle))
            .transpose()?;
        if !self.profiles.contains_key(source) {
            let profile = self.campaign(source)?;
            self.profiles.insert(source.to_owned(), profile);
        }
        let profile = &self.profiles[source];
        let game = Arc::clone(&profile.game);
        let mut archive = profile.archive.clone();
        install_battle(&mut archive, &battle, &runtime)?;
        let mut state = BattleState::import_with_support(
            archive,
            runtime,
            battle,
            profile.upgrades.clone(),
            &game,
            true,
            controlled,
            profile.configured_region.as_deref(),
            None,
        )?;
        state.district_light011 = profile.district.clone();
        state.town_activity011 = profile.town.clone();
        state.input_context.auxiliary_rng = boundary.auxiliary_seed.map(dd_rng_exact::Minstd::from_state).transpose()?;
        if let Some(complete) = boundary.detached_complete {
            if !complete { return Err("incomplete detached hero observation".into()); }
            let rows = boundary.detached_heroes.clone().ok_or("missing detached hero observation")?;
            let definitions = if rows.is_empty() { Vec::new() } else {
                let roster = &profile.archive.file("persist.roster.json")?.document;
                let identities = crate::profile_support::roster_identities(roster)?;
                let guids = rows.iter().map(|row| row.roster_guid).collect::<Vec<_>>();
                crate::profile_support::detached_heroes_for_roster(state.properties.original("battle-heroes")?,
                    &identities, &profile.upgrades.import()?, &game, &guids)?
            };
            crate::captor011::attach_detached(&mut state, rows, definitions)?;
        }
        if state.current_actor()?.key.guid != boundary.actor_guid {
            return Err("live boundary active actor differs from I2 queue".into());
        }
        if let Some(prior) = earlier {
            let active = state.current_actor()?.key;
            let old_active = prior
                .runtime
                .queue
                .get(prior.runtime.cursor as usize)
                .and_then(|row| row.actor.as_ref())
                .map(|actor| actor.guid);
            if active.side == Side::Heroes && old_active != Some(active.guid) {
                let original = prior
                    .history
                    .heroes
                    .iter()
                    .find(|hero| hero.guid == active.guid)
                    .ok_or("earlier H2 lacks turn-start Hero")?;
                if let Some(skill) = &original.selected_skill {
                    state
                        .input_context
                        .retained_skills
                        .insert(active, skill.clone());
                } else {
                    state.input_context.known_empty_selections.insert(active);
                }
            }
        } else {
            attach_same_boundary_history(&mut state, &game, point, &boundary)?;
        }
        let lifecycle = point.with_extension("d1");
        if lifecycle.is_file() {
            let decoded = crate::native_lifecycle::Input::parse_payload(
                &read(&lifecycle)?,
                &state.source_runtime,
                boundary.pid,
                boundary.birth,
                boundary.id,
            )?;
            state.death_stages = Some(crate::death_stages::State::import(&decoded)?);
        }
        state.input_context.stop_at_settlement = true;
        if state.current_actor()?.definition.skills.iter().any(|skill| skill.tactical.boss.teleport) {
            let map = &profile.archive.file("persist.map.json")?.document;
            let raid = &profile.archive.file("persist.raid.json")?.document;
            state.input_context.teleport_destinations = Some(teleport_destinations(map, raid)?);
        }
        Ok((state, game))
    }
}

fn attach_same_boundary_history(
    state: &mut BattleState,
    game: &GameData,
    point: &Path,
    boundary: &Boundary,
) -> Result<(), String> {
    let runtime = &state.source_runtime;
    let history_bytes = read(&point.with_extension("h2"))?;
    let history = crate::native_history::Input::parse(
        &history_bytes,
        runtime,
        u64::from_str_radix(&boundary.birth, 16).map_err(|error| error.to_string())?,
        hex_sha(&history_bytes),
    )?;
    let actout = read(&point.with_extension("a1"))?;
    if actout.len() != 32 || actout[..8] != runtime.root.to_le_bytes() {
        return Err("invalid same-boundary A1 sidecar".into());
    }
    for (index, expected) in [
        runtime.phase,
        runtime.round,
        runtime.cursor,
        runtime.battle_seed,
    ]
    .into_iter()
    .enumerate()
    {
        if actout[8 + index * 4..12 + index * 4] != expected.to_le_bytes() {
            return Err("A1 disagrees with live boundary".into());
        }
    }
    history.apply(state, game)?;
    state.input_context.last_combat_actout =
        Some(u32::from_le_bytes(actout[24..28].try_into().unwrap()));
    Ok(())
}

pub fn hero_selection(
    state: &BattleState,
    actor: ActorKey,
    clicks: Vec<String>,
) -> Result<(String, crate::action::SkillSelection), String> {
    use crate::action::SkillSelection;
    let previous = state.input_context.retained_skills.get(&actor);
    match (clicks.as_slice(), previous) {
        ([skill], Some(previous)) => Ok((
            skill.clone(),
            SkillSelection::SelectSkillAfterAutomaticSelection {
                previous_skill: previous.clone(),
            },
        )),
        ([skill], None) => Ok((skill.clone(), SkillSelection::SelectSkill)),
        ([], Some(previous)) => Ok((previous.clone(), SkillSelection::KeepSelectedSkill)),
        ([], None) => Err("no retained Hero selection or player skill click".into()),
        (_, None) => Ok((
            clicks.last().unwrap().clone(),
            SkillSelection::SelectSkills(clicks),
        )),
        (_, Some(_)) => Err("multiple Hero skill clicks followed automatic selection".into()),
    }
}

pub fn move_or_pass(
    state: &mut BattleState,
    game: &GameData,
    destination: u32,
) -> Result<&'static str, String> {
    settle_move_or_pass(state, game, destination).map(|(gesture, _)| gesture)
}

pub(crate) fn settle_move_or_pass(
    state: &mut BattleState,
    game: &GameData,
    destination: u32,
) -> Result<(&'static str, Vec<crate::turns::DurationChange>), String> {
    let actor = state.current_actor()?.clone();
    let rank = actor.formation_mask.trailing_zeros();
    let steam_targeting_action = state.steam_qualification.is_some() && state.context.phase == 30;
    if (state.context.phase != 29 && !steam_targeting_action)
        || actor.key.side != Side::Heroes
        || actor.formation_mask.count_ones() != 1
    {
        return Err("movement/pass requires an ordinary one-rank Hero decision".into());
    }
    let gesture = if destination == rank {
        let resolver = crate::combat_stats::Resolver::new(game)?;
        let amount = resolver.contextless_stress_from(
            state, &actor, &actor, game.rules.passed_turn_stress_dmg as f32, "pass",
        )?;
        if state.steam_qualification.is_some() && state.route_loot.is_some() {
            crate::resolve::add_contextless_pressure(state, game, &actor, amount)?;
            let pending = crate::resolve::prepare_timeline(state, game)?;
            crate::resolve::finish_timeline_with(state, game, None, pending)?;
        } else {
            let path = format!("{}/m_Stress", actor.path);
            let stress = state.properties.float(&actor.document, &path)? + amount;
            if !stress.is_finite() || stress >= 100.0 || amount < 0.0 {
                return Err("pass stress crosses an unmodeled resolve threshold".into());
            }
            state.properties.set(&actor.document, &path,
                Value::Float32 { bits: stress.to_bits(), value: f64::from(stress) })?;
        }
        "pass"
    } else {
        if state.steam_qualification.is_some() {
            // 5ce02c installs the movement selection and 5ce056 refreshes
            // its empty instant-Buff set before the target callback.
            crate::skill_buffs::clear_selected(state)?;
            crate::skill_buffs::clear_retained_skill(state, actor.key);
        }
        if state.steam_qualification.is_some() && state.route_loot.is_some() {
            let mask = 1u32.checked_shl(destination).ok_or("invalid Hero movement rank")?;
            let target = state.actors.iter().find(|candidate| {
                candidate.key.side == Side::Heroes && candidate.formation_mask == mask
            }).ok_or("Hero movement target absent")?.clone();
            crate::trinket_events::track_round_targets(state, actor.key, &[target.key]);
            if crate::trait_turns::blocks_reaction(
                state, game, &target, &actor, dd_data::mechanics::ReactionKind::BlockMove,
            )? {
                // 5b9731 → 5b9a27 returns to the same Hero's selection;
                // only the accepted path reaches phase 34 and ends the turn.
                state.context.phase = 29;
                crate::skill_buffs::settle_automatic_selection(state, game)?;
                state.properties.set(
                    "battle-heroes",
                    "/base_root/battle/seed",
                    Value::Int32(state.rng.state("Battle")? as i32),
                )?;
                return Ok(("move", Vec::new()));
            }
        }
        crate::movement::hero_to_rank(state, actor.key, destination as usize)?;
        "move"
    };
    let durations = crate::turns::finish_actor(state, game, actor.key)?;
    Ok((gesture, durations))
}
