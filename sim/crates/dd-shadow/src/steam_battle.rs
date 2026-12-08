//! Solve from a stable Steam decision using the campaign's native support files.
use crate::{
    battle_state::{ActorKey, BattleState, Side},
    capture004::Capture,
    content004,
    live_decision011::{install_battle_with_raid_tree, project_backup},
    native_archive::{Archive, File},
    native_dson::{Document, FARM_BACKGROUND_FLAG, FARM_WAVE_PATH},
    native_history,
    native_runtime::RuntimeInput,
    native_schema::{Kind, Projection, Schema, Value},
    native_tree::{Node, Tree},
    steam_qualification::{Bound, Observation},
    trait_history::PermanentBuff,
    upgrade_source::Source,
};
use dd_data::{
    combat::GameData,
    overlay::{ModLayer, prediction_source_path},
};

use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

fn hash(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

const FILES: [&str; 4] = [
    "persist.game.json",
    "persist.raid.json",
    "persist.roster.json",
    "persist.map.json",
];

#[derive(Clone, PartialEq, Eq)]
struct Profile {
    archived: [Vec<u8>; 4],
    upgrades: Vec<u8>,
    town: Option<Vec<u8>>,
}

impl Profile {
    fn read(path: &Path) -> Result<Self, String> {
        let get = |name| read(&path.join(name));
        let game = get(FILES[0])?;
        let game_doc = Document::parse(&game)?;
        let saved = if game_doc.field("/base_root/raid_save").is_ok() {
            game_doc.string("/base_root/raid_save")?
        } else {
            String::new()
        };
        let relative = Path::new(&saved);
        if !relative.components().all(|part| matches!(part, Component::Normal(_))) {
            return Err("远征存档目录超出当前战役存档槽。".into());
        }
        let raid = path.join(relative);
        let town = path.join("persist.town.json");
        Ok(Self {
            archived: [
                game,
                read(&raid.join(FILES[1]))?,
                get(FILES[2])?,
                read(&raid.join(FILES[3]))?,
            ],
            upgrades: get("persist.upgrades.json")?,
            town: town.is_file().then(|| read(&town)).transpose()?,
        })
    }

    fn archive(
        &self,
        schema: &Schema,
        saved: &mut BTreeMap<&'static str, (Vec<u8>, File)>,
    ) -> Result<Archive, String> {
        let mut files = vec![];
        for (name, raw) in FILES.into_iter().zip(&self.archived) {
            if let Some((_, file)) = saved.get(name).filter(|(bytes, _)| bytes == raw) {
                files.push(file.clone());
                continue;
            }
            let document = if name == "persist.map.json" {
                Document::parse_map_support(raw)
            } else {
                Document::parse(raw)
            }.map_err(|error| format!("{name}: {error}"))?;
            let mut projection = project_backup(schema, name, &document)
                .map_err(|error| format!("{name}: {error}"))?;
            if name == "persist.map.json" {
                project_steam_fields(&document, &mut projection, conditional_mash_tile_writer)?;
            }
            if name == "persist.raid.json" {
                project_steam_raid_fields(&document, &mut projection)?;
            }
            let file = File {
                name: name.into(),
                sha256: hash(raw),
                document,
                projection,
            };
            if name != "persist.raid.json" {
                saved.insert(name, (raw.clone(), file.clone()));
            }
            files.push(file);
        }
        Ok(Archive {
            files,
            observed_events: 0,
            unassigned_events: 0,
            field_events: vec![],
        })
    }
}

fn camp_writer(path: &str) -> Option<(Kind, &'static str)> {
    let suffix = path.strip_prefix("/base_root/camp/")?;
    let mut parts = suffix.split('/');
    let log = parts.next()?;
    parts.next()?.parse::<u32>().ok()?;
    let field = parts.next()?;
    let source = match (log, field, parts.next()) {
        ("skill_log", "roster_id", None) => (Kind::U32, "28385:5c63ec"),
        ("skill_log", "skill_id", None) => (Kind::U32, "28385:5c6403"),
        ("skill_log", "level", None) => (Kind::U32, "28385:5c641a"),
        ("skill_log", "count", None) => (Kind::U32, "28385:5c6431"),
        ("party_skill_log", "party_skill_level", None) => (Kind::U32, "28385:5c6559"),
        ("party_skill_log", "party_skill_id", None) => (Kind::U32, "28385:5c6570"),
        ("party_skill_log", "party_skill_ambush", None) => (Kind::F32, "28385:5c6587"),
        ("party_skill_log", "party_buff_results", Some(index)) if index.parse::<u32>().is_ok() => {
            match (parts.next(), parts.next()) {
                (Some("actor_guid"), None) => (Kind::U32, "28385:5c65e4"),
                (Some("party_skill_ambush"), None) => (Kind::U32, "28385:5c65ff"),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(source)
}

fn steam_actout_count_writer(path: &str) -> Option<(Kind, &'static str)> {
    let name = path.strip_prefix("/base_root/combat_start_turn_act_out_counts/")?;
    // Build 28385 uses one unsigned writer for every entry in this map
    // at 60de9b, with the name from its start-turn act-out registry.
    matches!(name,
        "nothing" | "bark_stress" | "change_pos" | "ignore_command" | "random_command"
        | "retreat_from_combat" | "attack_friendly" | "attack_self" | "mark_self"
        | "stress_heal_self" | "stress_heal_party" | "buff_random_party_member"
        | "buff_party" | "heal_self" | "consume_item"
    ).then_some((Kind::U32, "28385:60de9b"))
}

fn conditional_mash_count_writer(path: &str) -> Option<(Kind, &'static str)> {
    let (index, field) = path
        .strip_prefix("/base_root/mash/conditional_entry_counts/")?
        .split_once('/')?;
    index.parse::<u32>().ok()?;
    match field {
        "mash_type" => Some((Kind::I32, "28385:60dc84")),
        "index" => Some((Kind::U32, "28385:60dc9b")),
        "count" => Some((Kind::U32, "28385:60dcb2")),
        _ => None,
    }
}

fn conditional_mash_tile_writer(path: &str) -> Option<(Kind, &'static str)> {
    let (area, suffix) = path.strip_prefix("/base_root/map/static_dynamic/areas/")?.split_once('/')?;
    let (tile, field) = suffix.strip_prefix("tiles/tile")?.split_once('/')?;
    tile.parse::<u32>().ok()?;
    if area.is_empty() { return None; }
    match field {
        "conditionalMashOverrideTypeIndex" => Some((Kind::I32, "Steam 28385 save")),
        "additionalMashOverrideIndex" => Some((Kind::I32, "Steam 28385 save")),
        _ => None,
    }
}

fn wave_writer(path: &str) -> Option<(Kind, &'static str)> {
    let path = path.strip_prefix("/base_root/wave_logic/")?;
    let parts = path.split('/').collect::<Vec<_>>();
    let index = |value: &str| value.parse::<u32>().is_ok();
    let writer = match parts.as_slice() {
        ["waveDungeons", "waveDungeonsCount"] => (Kind::U32, "28385:50e4bc"),
        ["currWaveDungeon" | "prevWaveDungeon"] => (Kind::U32, "28385:50e5ca/50e5e1"),
        ["shouldSwapRoomBgs" | "hasEnteredStartingRoom" | "canSkipCurio"] =>
            (Kind::Bool, "28385:50e5fb/50e861/50e87b"),
        ["lastBattleRoom" | "currRoom"] => (Kind::U32, "28385:50e70e/50e82d"),
        ["killCount" | "areaKillCount"] => (Kind::U32, "28385:50e728/50e742"),
        ["currWaveState" | "nextWaveActionType" | "wavesCompleted"] =>
            (Kind::U32, "28385:50e89c/50e8bd/50e8d7"),
        ["bufferedSpawningSlotsAvailable"] => (Kind::Words, "28385:50e9b3"),
        ["bossSpawned" | "bossAdded"] => (Kind::Bool, "28385:50e9ca/50e9e4"),
        ["spawnsUntilCurio"] => (Kind::I32, "28385:50ea5d"),
        ["curioSpawned" | "transitionToNewArea" | "completeGoal"] =>
            (Kind::Bool, "28385:50ea77/50ea91/50eaab"),
        ["timeUntilTransition" | "shardRewardMultiplier"] => (Kind::F32, "28385:50eac5/50ebc2"),
        ["lastWaveGroupRewarded"] => (Kind::U32, "28385:50ebf2"),
        ["applyTorchEffects"] => (Kind::Bool, "28385:50eebd"),
        ["torchColor"] => (Kind::String, "28385:50eea6"),
        ["roomBg0" | "roomBg1" | "lastDungeonBg" | "nextBackground", "backgroundName" | "dungeonName"] =>
            (Kind::String, "28385:50e63e/50e652/50eef4/50ef08"),
        ["killExceptions" | "rolledDungeons" | "dungeonTableEntries" | "monstersToAdd" | "monsterKills", entry]
            if index(entry) => (Kind::String, "28385:50e7f4/512b65/507b17"),
        ["positionsToAddMonsters", entry] if index(entry) => (Kind::Bool, "28385:50eb7e"),
        ["curioGroups", group, field] if index(group) => match *field {
            "name" => (Kind::String, "28385:513885"),
            "curios" => (Kind::Words, "28385:51389d"),
            "curio_table_entries" => (Kind::Words, "28385:5138b5"),
            _ => return None,
        },
        ["waveInfoGroups" | "waveInfoGroupTable", group, "wave_infos", entry, field]
            if index(group) && index(entry) => match *field {
                "killRange" => (Kind::Bits64, "28385:514f4d"),
                "curio" | "background" => (Kind::String, "28385:514f62/514f76"),
                "type" => (Kind::U32, "28385:514f92"),
                _ => return None,
            },
        ["waveDungeons", dungeon, field] if index(dungeon) => match *field {
            "loaded" | "isMain" => (Kind::Bool, "28385:506a0c/506a74"),
            "dungeon" | "curioBackgroundName" | "startingBackgroundName" => (Kind::String, "28385:506a49/506d35/506d97"),
            "difficulty" | "nextBackgroundIndex" => (Kind::U32, "28385:506a5d/506bff"),
            "randomChance" => (Kind::F32, "28385:506a8e"),
            "backgroundNames" => (Kind::Strings, "28385:506be8"),
            _ => return None,
        },
        ["waveDungeons", dungeon, "teleportMonsters" | "crystalCorpses", entry]
            if index(dungeon) && index(entry) => (Kind::String, "28385:506cbb/506cd1/507b17"),
        ["genericMinibossTable", "chance_sum"] => (Kind::F32, "28385:50ea3a"),
        ["genericMinibossTable", "chances", entry] if index(entry) => (Kind::F32, "28385:509e8e"),
        ["waveDungeons", dungeon, "curioTable", "entries"] if index(dungeon) => (Kind::Words, "28385:506b98"),
        ["waveDungeons", dungeon, table, "chance_sum"] if index(dungeon)
            && matches!(*table, "localMinibossTable" | "curioTable") => (Kind::F32, "28385:506bc5/506c6f"),
        ["waveDungeons", dungeon, table, "chances", entry] if index(dungeon) && index(entry)
            && matches!(*table, "localMinibossTable" | "curioTable") => (Kind::F32, "28385:509e8e"),
        ["waveDungeons", dungeon, "mashTables", table, "chance_sum"] if index(dungeon) && index(table) =>
            (Kind::F32, "28385:506b33"),
        ["waveDungeons", dungeon, "mashTables", table, "chances", entry] if index(dungeon) && index(table) && index(entry) =>
            (Kind::F32, "28385:509e8e"),
        ["waveDungeons", dungeon, "mashTables", table, "entries", entry, monster]
            if index(dungeon) && index(table) && index(entry) && index(monster) => (Kind::String, "28385:506b10/508391"),
        ["waveDungeons", dungeon, "bossMashes" | "localMinibossMashes" | "generalMinibossMashes", entry, field]
            if index(dungeon) && index(entry) => match *field {
                "chance" => (Kind::F32, "28385:5084fa"),
                "backgroundName" | "dungeonName" => (Kind::String, "28385:508515/508529"),
                _ => return None,
            },
        ["waveDungeons", dungeon, "bossMashes" | "localMinibossMashes" | "generalMinibossMashes", entry, "bossMash", monster]
            if index(dungeon) && index(entry) && index(monster) => (Kind::String, "28385:5084e3/507b17"),
        ["genericMinibossTable", "entries", entry, field] if index(entry) => match *field {
            "chance" => (Kind::F32, "28385:5084fa"),
            "backgroundName" | "dungeonName" => (Kind::String, "28385:508515/508529"),
            _ => return None,
        },
        ["genericMinibossTable", "entries", entry, "bossMash", monster]
            if index(entry) && index(monster) => (Kind::String, "28385:5084e3/507b17"),
        ["waveDungeons", dungeon, "localMinibossTable", "entries", entry, field]
            if index(dungeon) && index(entry) => match *field {
                "chance" => (Kind::F32, "28385:5084fa"),
                "backgroundName" | "dungeonName" => (Kind::String, "28385:508515/508529"),
                _ => return None,
            },
        ["waveDungeons", dungeon, "localMinibossTable", "entries", entry, "bossMash", monster]
            if index(dungeon) && index(entry) && index(monster) => (Kind::String, "28385:5084e3/507b17"),
        ["waveDungeons", dungeon, "nextMashes", entry, monster]
            if index(dungeon) && index(entry) && index(monster) => (Kind::String, "28385:506c16/508391"),
        _ => return None,
    };
    Some(writer)
}

fn stored_room_battle_writer(path: &str) -> Option<(Kind, &'static str)> {
    let (index, field) = path.strip_prefix("/base_root/battle_snapshots/")?.split_once('/')?;
    index.parse::<u32>().ok()?;
    match field {
        "area_id" => Some((Kind::Bytes4, "Steam 28385 save")),
        "tile_index" => Some((Kind::U32, "Steam 28385 save")),
        "data" => Some((Kind::Blob, "Steam 28385 save")),
        _ => None,
    }
}

fn project_steam_raid_fields(document: &Document, projection: &mut Projection) -> Result<(), String> {
    project_steam_fields(document, projection, |path| {
        steam_actout_count_writer(path)
            .or_else(|| camp_writer(path))
            .or_else(|| conditional_mash_count_writer(path))
            .or_else(|| stored_room_battle_writer(path))
            .or_else(|| wave_writer(path))
    })
}

fn project_steam_fields(
    document: &Document,
    projection: &mut Projection,
    writer: impl Fn(&str) -> Option<(Kind, &'static str)>,
) -> Result<(), String> {
    for issue in &projection.unknown {
        if let Some((kind, caller)) = writer(&issue.path) {
            let value = crate::native_schema::decode(document, document.field(&issue.path)?, kind)?;
            projection.known.insert(
                issue.path.clone(),
                crate::native_schema::Known {
                    kind,
                    value,
                    source_calls: vec![caller.into()],
                },
            );
        }
    }
    projection.unknown.retain(|issue| !projection.known.contains_key(&issue.path));
    Ok(())
}

#[path = "steam_source_watch.rs"]
mod source_watch;

struct LastImport {
    profile: Profile,
    runtime: Vec<u8>,
    history: Vec<u8>,
    observation: Vec<u8>,
    capture: Capture,
}

pub struct Importer {
    game_root: PathBuf,
    game: Option<Arc<GameData>>,
    watch: Option<source_watch::Watches>,
    checked_campaign: Option<Vec<u8>>,
    verified_mods: Option<Vec<(String, String)>>,
    mod_layers: Vec<ModLayer>,
    loaded_mods: Vec<ModLayer>,
    estimate_unmodeled: bool,
    mod_notes: Vec<String>,
    saved: BTreeMap<&'static str, (Vec<u8>, File)>,
    roster_kill_offsets: Option<(String, Arc<BTreeMap<u32, Option<usize>>>)>,
    schema: Result<Schema, String>,
    last: Option<LastImport>,
}

pub const SAVE_IN_PROGRESS: &str = "单机存档正在保存，请稍候。";
pub const SAVE_BEHIND_FARM_TRANSFORMATION: &str = "存档尚未写入当前行动点的农庄怪物变形。";

impl Importer {
    pub fn new(game_root: PathBuf) -> Self {
        Self {
            game_root,
            game: None,
            watch: None,
            checked_campaign: None,
            verified_mods: None,
            mod_layers: Vec::new(),
            loaded_mods: Vec::new(),
            estimate_unmodeled: false,
            mod_notes: Vec::new(),
            saved: BTreeMap::new(),
            roster_kill_offsets: None,
            schema: Schema::registered(),
            last: None,
        }
    }

    pub fn applied_mods(&self) -> &[(String, String)] {
        self.verified_mods.as_deref().unwrap_or_default()
    }

    pub fn for_live_prediction(game_root: PathBuf) -> Self {
        Self { estimate_unmodeled: true, ..Self::new(game_root) }
    }

    pub fn prewarm(&mut self, profile: &Path) -> Result<(), String> {
        let raw = read(&profile.join(FILES[0]))?;
        self.rules(&Document::parse(&raw)?, &raw).map(|_| ())
    }

    fn rules(&mut self, game_doc: &Document, raw: &[u8]) -> Result<Arc<GameData>, String> {
        let result = self.checked_rules(game_doc, raw);
        if result.is_err() {
            // A failed request may have consumed a pending directory change.
            // The next request must revalidate before any cached capture can hit.
            self.watch = None;
        }
        result
    }

    fn checked_rules(&mut self, game_doc: &Document, raw: &[u8]) -> Result<Arc<GameData>, String> {
        let mut config = content004::original(game_doc)?;
        // Steam 28385 attaches the later stock definition of the
        // camp-only disease modifier (-20% in the native decision).
        config.syntax_choices.insert("camp_hp_recovery_conflict".into(), "larger_original_penalty".into());
        config.syntax_choices.insert("difficulty_effect_source".into(), "mode_file".into());
        if config.packages.iter().any(|package| package == "crimson_court") {
            // Both stock Baron refill effects use rank zero for automatic placement.
            config.syntax_choices.insert("baron_rank_zero".into(), "auto".into());
            config.effect_choices.insert("Inject Self Damage".into(), "performer".into());
            // Sentence Rendered actually detaches a Hero into the pyre.
            // The later same-name placeholder contains no capture operation.
            config.effect_choices.insert("Burn Hero 1".into(), "capture".into());
        }
        if config.packages.iter().any(|package| package == "color_of_madness") {
            config.syntax_choices.insert("spire_target_backtick".into(), "strip".into());
            config.syntax_choices.insert("boss_inactive_refs".into(), "retain".into());
            config.syntax_choices.insert("farm_croc_skill_prefix".into(), "com".into());
        }
        let config = config.normalized()?;
        // Install new watches before verification. Changes during verification thus
        // invalidate its result on the next import, including directory replacements.
        let unchanged = self.watch.as_ref().is_some_and(|w| w.unchanged());
        if !unchanged {
            self.watch = source_watch::Watches::new(&self.game_root);
            self.checked_campaign = None;
            self.verified_mods = None;
        }
        if self.checked_campaign.as_deref() != Some(raw) {
            let manifests = applied_workshop_mods(game_doc)?;
            if self.verified_mods.as_ref() != Some(&manifests)
                || self.game.as_ref().is_none_or(|game| game.overlay.config != config)
            {
                (self.mod_layers, self.mod_notes) =
                    read_mod_layers(&manifests, &self.game_root, &mut self.watch)?;
                self.verified_mods = Some(manifests);
            }
            self.checked_campaign = Some(raw.to_vec());
        }
        // Overlay::load normalizes DLC order. Reuse the parsed tables only
        // while the current inventory and source bytes still match them.
        let cached_game = self.game.as_ref().filter(|game| {
            game.overlay.config == config
                && self.loaded_mods == self.mod_layers
                && (unchanged || game.overlay.mod_layers == self.mod_layers)
                && game.overlay.prepared_valid004()
                && (unchanged || game.overlay.check_prepared004().is_ok())
        });
        let verify_paths = !unchanged || cached_game.is_none();
        let game = if let Some(game) = cached_game {
            game.clone()
        } else {
            self.game = None;
            let prepare = |layers: &[ModLayer]| -> Result<Arc<GameData>, String> {
                let game = GameData::load_steam_28385(&self.game_root, config.clone(), layers,
                    self.estimate_unmodeled)?.share();
                crate::prepared_data::prepare(&game)?;
                Ok(game)
            };
            let game = match prepare(&self.mod_layers) {
                Ok(game) => game,
                Err(_) if self.estimate_unmodeled && !self.mod_layers.is_empty() => {
                    let mut active = Vec::new();
                    let mut last = prepare(&active)?;
                    for layer in &self.mod_layers {
                        active.push(layer.clone());
                        match prepare(&active) {
                            Ok(game) => last = game,
                            Err(reason) => {
                                active.pop();
                                let name = layer.root.file_name().unwrap_or_default().to_string_lossy();
                                let normalized = reason.replace('\\', "/");
                                let rejected: Vec<_> = layer.files.iter()
                                    .filter(|file| normalized.contains(file.as_str())).cloned().collect();
                                if !rejected.is_empty() && rejected.len() < layer.files.len() {
                                    let mut partial = layer.clone();
                                    partial.files.retain(|file| !rejected.contains(file));
                                    active.push(partial);
                                    if let Ok(game) = prepare(&active) {
                                        last = game;
                                        self.mod_notes.push(format!("模组 {name} 跳过无法读取的文件 {}，其余规则已载入", rejected.join(", ")));
                                        continue;
                                    }
                                    active.pop();
                                }
                                self.mod_notes.push(format!("模组 {name} 的规则读取失败，按其余已载入规则推演（{reason}）"));
                            }
                        }
                    }
                    last
                }
                Err(error) => return Err(error),
            };
            self.loaded_mods = self.mod_layers.clone();
            self.game = Some(game.clone());
            game
        };
        if verify_paths && let Some(watch) = &mut self.watch {
            let covered = game.overlay.layers.iter().all(|layer| {
                let settings = layer.root.join("mode_settings.json");
                let loc = layer.root.join("localization");
                watch.covers_dir(&layer.root)
                    && (!settings.exists() || watch.covers_file(&settings))
                    && (!loc.exists() || watch.covers_dir(&loc))
            }) && game.overlay.frozen004.as_ref().is_some_and(|sources| {
                sources
                    .hashes
                    .keys()
                    .all(|p| watch.covers_file(Path::new(p)))
            });
            if !covered {
                self.watch = None;
            }
        }
        let activation_order = game_doc
            .children("/base_root/dlc")?
            .iter()
            .map(|row| game_doc.string(&format!("{}/name", row.path)))
            .collect::<Result<Vec<_>, _>>()?;
        crate::trinket_loot::catalog(&game, &activation_order)?;
        Ok(game)
    }

    pub fn load(
        &mut self,
        pid: u32,
        sequence: u32,
        profile_path: &Path,
        runtime_raw: &[u8],
        history_raw: &[u8],
        observation_raw: &[u8],
    ) -> Result<Capture, String> {
        let runtime = RuntimeInput::parse_steam_decision(runtime_raw)?;
        let observed: Json = serde_json::from_slice(observation_raw).map_err(|e| e.to_string())?;
        let observation: Observation =
            serde_json::from_slice(observation_raw).map_err(|e| e.to_string())?;
        let birth = observed["process_birth"]
            .as_u64()
            .ok_or("Steam process identity missing")?;
        let history =
            native_history::Input::parse(history_raw, &runtime, birth, hash(history_raw))?;
        let qualification = observation.qualify(&runtime, &history, history_raw)?;
        if observed["selected_hero_ready"] != true {
            return Err("等待游戏交还当前英雄的操作。".into());
        }
        let profile = Profile::read(profile_path)?;
        if profile != Profile::read(profile_path)? {
            return Err(SAVE_IN_PROGRESS.into());
        }
        if let Some(last) = &self.last {
            if last.profile == profile && last.runtime == runtime_raw && last.history == history_raw
                && last.observation == observation_raw
                && self.checked_campaign.as_deref() == Some(profile.archived[0].as_slice())
                && self.game.as_ref().is_some_and(|g| Arc::ptr_eq(g, &last.capture.game) && g.overlay.prepared_valid004())
                && self.watch.as_ref().is_some_and(|w| w.unchanged())
            {
                let mut capture = last.capture.clone();
                capture.provenance["parent_pid"] = json!(pid);
                capture.provenance["original_probe_sequence"] = json!(sequence);
                return Ok(capture);
            }
        }
        let mut archive = profile.archive(self.schema.as_ref().map_err(Clone::clone)?,
                                          &mut self.saved)?;
        let game_doc = &archive.file(FILES[0])?.document;
        let raid = archive.file(FILES[1])?;
        let raid_doc = &raid.document;
        if game_doc.byte("/base_root/inraid")? != 1
            || raid_doc.byte("/base_root/inbattle")? != 1
            || raid_doc.string("/base_root/raid_instance/id")? != observation.quest_id
        {
            return Err("所选存档未对应当前的单机远征战斗。".into());
        }
        let tutorial = observation.quest_id == "tutorial"
            && game_doc.string("/base_root/raiddungeon")? == "tutorial";
        let game = self.rules(game_doc, &profile.archived[0])?;
        let schema = self.schema.as_ref().map_err(Clone::clone)?;
        let upgrades = Source::parse_development010(&profile.upgrades)?;
        let controlled_burns = crate::controlled_burn::read_live(&observed["battle"])?;
        let farm_lights = observed.get("farm_wave").is_some_and(|v| !v.is_null())
            .then(|| game.farm_lights()).transpose()?;
        let farm_light = farm_lights.as_ref().map(|lights| {
            crate::farm_wave::active_light(lights, array(&observed["actors"])?)
        }).transpose()?;
        let mut raid_tree = Tree::import(raid_doc, &raid.projection)?;
        if let Ok(wave) = raid_tree.at_mut(FARM_WAVE_PATH) {
            // The parser already checked that both original copies agree.
            let mut seen_background_flag = false;
            wave.children_mut()?.retain(|child| {
                child.name != FARM_BACKGROUND_FLAG || !std::mem::replace(&mut seen_background_flag, true)
            });
        }
        crate::native_party::reconcile_steam_consumables(&mut raid_tree, &runtime)?;
        let mut assumptions = BTreeSet::new();
        let (battle, virtue_buffs, passive_trinkets, controlled, prisoners) =
            battle_document(&archive, &raid_tree, &runtime, &observed, schema, &game, &controlled_burns, farm_light, &mut assumptions)?;
        let teleport_map = archive.file("persist.map.json")?.document.clone();
        let teleport_raid = raid_doc.clone();
        let detached = if prisoners.is_empty() {
            Vec::new()
        } else {
            let identities = crate::profile_support::roster_identities(&archive.file(FILES[2])?.document)?;
            let guids = prisoners.iter().map(|row| row.guid).collect::<Vec<_>>();
            crate::profile_support::detached_heroes_for_roster(
                &battle, &identities, &upgrades.import()?, &game, &guids,
            )?
        };
        let raid = install_battle_with_raid_tree(&mut archive, &battle, &runtime, raid_tree)?;
        project_steam_raid_fields(&raid.document, &mut raid.projection)?;
        let mut state = BattleState::import_with_support(
            archive, runtime, battle, upgrades, &game, true, controlled, None, Some(&observation),
        )?;
        state.input_context.steam_recovery_rows_observed = true;
        let roster = &self.saved.get("persist.roster.json").ok_or("missing Steam roster archive")?.1;
        if self.roster_kill_offsets.as_ref().is_none_or(|(hash, _)| hash != &roster.sha256) {
            let offsets = crate::profile_support::roster_kill_offsets(&roster.document)?;
            self.roster_kill_offsets = Some((roster.sha256.clone(), Arc::new(offsets)));
        }
        state.input_context.roster_kill_offsets = self.roster_kill_offsets.as_ref()
            .map(|(_, offsets)| Arc::clone(offsets));
        if !prisoners.is_empty() {
            crate::captor011::attach_detached(&mut state, prisoners, detached)?;
        }
        bind_fallen_attached_prisoners(&mut state, observed.get("fallen_attached_prisoners"))?;
        state.input_context.controlled_burns = controlled_burns;
        for row in array(&observed["actors"])?.iter()
            .chain(observed["detached_heroes"].as_array().into_iter().flatten())
        {
            let Some(targets) = row.get("round_trinket_targets") else { continue; };
            let side = |value| match uint(value)? {
                0 => Ok(Side::Heroes), 1 => Ok(Side::Monsters),
                _ => Err::<_, String>("invalid original round effect target side".into()),
            };
            let owner = uint(&row["guid"])?;
            let targets = array(targets)?.iter().map(|row| {
                if row.is_null() {
                    return Ok(None);
                }
                let [party, guid] = array(row)?.as_slice() else {
                    return Err("invalid original round effect target identity".into());
                };
                let target = ActorKey { side: side(party)?, guid: uint(guid)? };
                if !state.actors.iter().chain(state.detached_actors.iter()).any(|actor| actor.key == target) {
                    return Err("round effect target missing from observed battle".into());
                }
                Ok(Some(target))
            }).collect::<Result<Vec<_>, String>>()?;
            state.input_context.round_trinket_targets.insert(owner, targets);
        }
        let teleport_threat = crate::route_search::session::has_teleport_threat(&state, &game);
        state.input_context.steam_boss_rules = (crate::route_search::session::is_boss(&state, &game) || teleport_threat)
            && !state.actors.iter().any(|actor| matches!(actor.definition.mechanics.family.as_str(), "collector" | "shambler"));
        state.input_context.auxiliary_rng = observed.get("auxiliary_seed").filter(|value| !value.is_null())
            .map(|value| uint(value).and_then(dd_rng_exact::Minstd::from_state)).transpose()?;
        crate::farm_wave::bind(&mut state, &game, observed.get("farm_wave"), farm_light)?;
        crate::raid_modifier011::import(&mut state, &game, &observed)?;
        state.input_context.active_localization = observed
            .get("active_localization")
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_str()
                    .filter(|language| !language.is_empty() && language.bytes().all(|b| b.is_ascii_lowercase()))
                    .map(str::to_owned)
                    .ok_or("invalid original active localization")
            })
            .transpose()?;
        if state.input_context.farm_wave.is_some() && state.input_context.active_localization.is_none() {
            crate::native_localization::bind_steam_farm_locale(&mut state, &game)?;
        }
        if teleport_threat || state.input_context.farm_wave.is_some() {
            // A missing destination only affects the branch that casts the skill.
            state.input_context.teleport_destinations =
                crate::live_decision011::teleport_destinations(&teleport_map, &teleport_raid).ok();
        }
        if let Some(town) = &profile.town {
            state.district_light011 =
                crate::district_light011::Context::from_before_save(&game, town)?;
            let town_doc = Document::parse_town_support(town)?;
            let built = |name| -> Result<Option<bool>, String> {
                let path = format!("/base_root/districts/buildings/{name}");
                if town_doc.fields.iter().any(|field| field.path == path) {
                    Ok(match town_doc.byte(&format!("{path}/built"))? {
                        0 => Some(false),
                        1 => Some(true),
                        _ => None,
                    })
                } else {
                    Ok(Some(false))
                }
            };
            state.input_context.tainted_well = built("tainted_well")?;
            state.input_context.miasmal_orchard = built("miasmal_orchard")?;
            state.town_activity011 = crate::town_activity011::Context::from_before_save(town)?;
        } else if !tutorial {
            return Err("缺少本战役的城镇资料。".into());
        }
        let mut history = history;
        observation.append_special_hero_history(&mut history)?;
        history.apply_with_native_movement(&mut state, &game, |key, pointer| {
            observation.movement_selection(key, pointer)
        })?;
        observation.attach_controlled_selections(&mut state)?;
        state.input_context.combat_area_kind = observed.get("combat_area_kind")
            .filter(|kind| !kind.is_null()).map(uint).transpose()?;
        state.input_context.combat_party_walking_backwards = observed
            .get("combat_party_walking_backwards").and_then(serde_json::Value::as_bool);
        if let Some(history) = state.input_context.trait_history.as_mut() {
            for hero in &mut history.heroes {
                if let Some(buffs) = virtue_buffs.get(&hero.actor.guid) {
                    hero.permanent_virtue_buffs.clone_from(buffs);
                }
            }
        }
        if let Some(death) = observed.get("monster_death010") {
            let has_special_monster = array(&death["monsters"])?.iter().any(|row| {
                ["life_link_dead_1504", "override_is_dead_1511", "hero_or_networked_1296"]
                    .iter()
                    .any(|flag| row[*flag] == 1)
            });
            if !has_special_monster {
                let death = crate::monster_life::before(&state, death)?;
                state.input_context.private010 = Some(crate::private010::State {
                    death: Some(death),
                    ..Default::default()
                });
            }
        }
        state.input_context.last_combat_actout = Some(uint(&observed["last_combat_actout"])?);
        // Combat uses the raid rules even when the torch item is unavailable.
        // Bind the table before entering decision execution.
        if let Some(id) = crate::district_light011::raid_rules_override(&state) {
            game.raid_darkness_override(id)?;
        }
        if let Some(torch) = observed.get("plain_torch").filter(|value| !value.is_null()) {
            let [enabled, amount] = array(torch)?.as_slice() else {
                return Err("invalid Steam torch item settings".into());
            };
            let enabled = enabled.as_bool().ok_or("invalid Steam torch item gate")?;
            let amount = uint(amount)?;
            if !f32::from_bits(amount).is_finite() || f32::from_bits(amount) <= 0.0 {
                return Err("invalid Steam torch item increase".into());
            }
            state.input_context.plain_torch = Some((enabled, amount));
        }
        if let Some(gate) = observed.get("bloodlight_torch") {
            if state.input_context.plain_torch.is_some() {
                return Err("conflicting Steam torch item settings".into());
            }
            game.bloodlight()?;
            state.input_context.bloodlight_torch = Some(gate.as_bool().ok_or("invalid bloodlight torch gate")?);
        }
        state.input_context.torch_burn_down_enabled = observed.get("torch_burn_down_enabled")
            .map(|value| value.as_bool().ok_or("invalid Steam torch burn-down setting"))
            .transpose()?
            .or_else(|| state.input_context.plain_torch.map(|(enabled, _)| enabled))
            .or_else(|| state.input_context.bloodlight_torch.map(|_| false));
        let mut wildfire_flags = BTreeMap::new();
        let active = array(&observed["actors"])?;
        let detached = observed["detached_heroes"].as_array().into_iter().flatten();
        for actor in active.iter().chain(detached) {
            let side = if uint(&actor["side"])? == 0 { Side::Heroes } else { Side::Monsters };
            let key = ActorKey { side, guid: uint(&actor["guid"])? };
            if actor["native_hero"] == true {
                let recovered = array(&actor["buffs"])?.iter()
                    .filter(|buff| matches!(buff["source"].as_u64(), Some(18 | 19)))
                    .map(|buff| recovery_buff(&game, buff))
                    .collect::<Result<Vec<_>, _>>()?;
                if !recovered.is_empty() {
                    state.live_runtime_buffs.entry(key).or_default().extend(recovered);
                }
            }
            if actor["native_hero"] == false && let Some(word) = actor.get("base_class_hash") {
                let class = actor["class"].as_str().ok_or("invalid observed Monster class")?;
                let hash = uint(word)?;
                if let Some(previous) = state.input_context.monster_base_class_hashes.insert(class.to_owned(), hash)
                    && previous != hash
                {
                    return Err("conflicting original base-class hashes for one Monster class".into());
                }
            }
            let flag = |name| actor.get(name)
                .map(|value| value.as_bool().ok_or("invalid Steam Wildfire flag")).transpose();
            let flags = (flag("skip_combined_burn")?, flag("death_wildfire_spread")?);
            if wildfire_flags.insert(key, flags).is_some() {
                return Err("duplicate Steam Wildfire actor".into());
            }
            for (index, buff) in array(&actor["buffs"])?.iter().enumerate() {
                let consumes = buff["id"].as_str().is_some_and(|id| {
                    crate::conditional_buffs::consumes_on_activation(&game, id)
                });
                let offset = 2 * (index * crate::captor011::STEAM_BUFF_STRIDE + 0x411);
                let actual = actor["buff_storage_hex"].as_str()
                    .and_then(|hex| hex.get(offset..offset + 2))
                    .and_then(|byte| u8::from_str_radix(byte, 16).ok());
                // The save omits the flag. Steam 4aa4fe reattaches it
                // by the named definition when loading an existing Buff.
                if (consumes || actual.is_some_and(|value| value != 0))
                    && actual != Some(u8::from(consumes))
                {
                    return Err("无法预测: live Buff consumption flag differs from its original definition".into());
                }
                if buff["stat_type"] != 34 {
                    continue;
                }
                let offset = 2 * (index * crate::captor011::STEAM_BUFF_STRIDE + 0x154);
                let source = actor["buff_storage_hex"].as_str()
                    .and_then(|hex| hex.get(offset..offset + 8))
                    .and_then(|word| u32::from_str_radix(word, 16).ok())
                    .map(u32::swap_bytes)
                    .ok_or("无法预测: missing live Horror StressSource")?;
                let id = uint(&buff["guid"])?;
                if state.input_context.horror_stress_sources.insert((key, id), source).is_some() {
                    return Err("无法预测: duplicate live Horror Buff GUID".into());
                }
            }
            // A captured Hero is still the same roster object. Its native
            // supply maps survive removal from the party and release.
            if actor["native_hero"] != true {
                continue;
            }
            if let Some(counters) = actor.get("sequential_supplies") {
                let mut uses = None;
                for row in array(counters)? {
                    let [kind, id, count] = array(row)?.as_slice() else {
                        return Err("invalid Steam sequential supply counter".into());
                    };
                    if uint(kind)? == dd_data::dson013::hash("supply")
                        && uint(id)? == dd_data::dson013::hash("spice")
                        && uses.replace(uint(count)?).is_some()
                    {
                        return Err("duplicate Steam shard dust counter".into());
                    }
                }
                state.input_context.shard_dust_uses.insert(key, uses.unwrap_or(0));
            }
            let tracked: &[Json] = if let Some(raw) = actor.get("tracked_supply_buffs") {
                array(raw)?
            } else if actor["hero"]["supply_tracking_empty"] == true {
                // The earlier observer recorded the native map's size.
                &[]
            } else {
                continue;
            };
            let mut items = BTreeMap::new();
            for row in tracked {
                if array(row)?.len() != 2 {
                    return Err("invalid Steam tracked supply entry".into());
                }
                let guids = array(&row[1])?.iter().map(uint).collect::<Result<Vec<_>, _>>()?;
                if items.insert(uint(&row[0])?, guids).is_some() {
                    return Err("duplicate Steam tracked supply".into());
                }
            }
            state.input_context.tracked_supply_buffs.insert(key, items);
        }
        for actor in active.iter().chain(observed["detached_heroes"].as_array().into_iter().flatten()) {
            let side = if uint(&actor["side"])? == 0 { Side::Heroes } else { Side::Monsters };
            let key = ActorKey { side, guid: uint(&actor["guid"])? };
            bind_companion_buffs(&mut state, &game, key, actor)?;
        }
        if let Some(raw) = observed.get("last_combat_reaction") {
            use dd_data::mechanics::ReactionKind as Kind;
            // Build 28385's registration table puts the six attack comments
            // immediately after the six ordinary block reactions.
            let comment = match uint(raw)? {
                1 => Some(Kind::BlockMove),
                2 => Some(Kind::BlockHeal),
                3 => Some(Kind::BlockBuff),
                4 => Some(Kind::BlockItem),
                5 => Some(Kind::BlockCombatRetreat),
                6 => Some(Kind::BlockEffect),
                7 => Some(Kind::CommentSelfHit),
                8 => Some(Kind::CommentSelfMissed),
                9 => Some(Kind::CommentAllyHit),
                10 => Some(Kind::CommentAllyMissed),
                11 => Some(Kind::CommentAllyAttackHit),
                12 => Some(Kind::CommentAllyAttackMissed),
                13 => Some(Kind::CommentMove),
                14 => Some(Kind::CommentCurioInteraction),
                15 => Some(Kind::CommentTrapTriggered),
                16 => Some(Kind::BlockCampingMeal),
                17 => Some(Kind::BlockCampingSkillPerformer),
                18 => Some(Kind::BlockCampingSkillTarget),
                0 => None,
                _ => return Err("无法预测: native combat reaction marker out of range".into()),
            };
            state.input_context.attack_comment_history = Some(vec![comment]);
        }
        // Older captures do not establish the live allocator base after a reload.
        // A current capture reads the same Campaign member as the native spawn path.
        state.input_context.uncertain_resumed_monster_guid_base =
            observed["campaign_guid_base"].is_null();
        if !state.input_context.uncertain_resumed_monster_guid_base {
            state.properties.set(
                "persist.roster.json",
                "/base_root/nextGuid",
                Value::Uint32(uint(&observed["campaign_guid_base"])?),
            )?;
        }
        state.clear_on_activation = Arc::new(
            crate::conditional_buffs::ClearOnActivation::from_game(&game)?,
        );
        for actor in Arc::make_mut(&mut state.actors).iter_mut().chain(&mut state.detached_actors) {
            actor.immobilized = Some(observation.immobilized(actor.key)
                .ok_or("无法预测: live Actor immobilization evidence absent")?);
            (actor.skip_combined_burn, actor.death_wildfire_spread) =
                wildfire_flags.remove(&actor.key).ok_or("Steam Wildfire actor observation absent")?;
        }
        state.steam_qualification = Some(Arc::new(Bound::new(
            observation, qualification, &mut assumptions, &state, &game, &history, history_raw, passive_trinkets,
        )?));
        for unit in state.actors.iter().chain(&state.detached_actors) {
            assumptions.extend(unit.definition.mechanics.assumptions.iter()
                .map(|note| format!("{}：{note}", unit.class)));
        }
        state.input_context.prediction_assumptions.extend(assumptions);
        let mut hashes = BTreeMap::from([
            ("decision.i2", hash(runtime_raw)),
            ("decision.h2", hash(history_raw)),
            ("decision.json", hash(observation_raw)),
            ("persist.upgrades.json", hash(&profile.upgrades)),
        ]);
        hashes.extend(
            FILES
                .into_iter()
                .zip(profile.archived.iter().map(|raw| hash(raw))),
        );
        if let Some(town) = &profile.town {
            hashes.insert("persist.town.json", hash(town));
        }
        if self.estimate_unmodeled {
            state.input_context.prediction_assumptions.extend(self.mod_notes.iter().cloned());
        }
        let capture = Capture {
            state,
            game,
            native_history: Some(history),
            native_actout: None,
            native_lifecycle: None,
            provenance: json!({"parent_pid":pid,"original_probe_sequence":sequence,"source_sha256":hashes,"mod_notes":self.mod_notes}),
        };
        self.last = Some(LastImport {
            profile, runtime: runtime_raw.into(), history: history_raw.into(),
            observation: observation_raw.into(), capture: capture.clone(),
        });
        Ok(capture)
    }
}

fn uint(raw: &Json) -> Result<u32, String> {
    raw.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("Steam live u32 is missing or invalid".into())
}

fn is_presentation_file(relative: &Path) -> bool {
    let extension = relative.extension().and_then(|s| s.to_str());
    // Top-level text files are Workshop documentation, outside the game's data directories.
    if relative.components().count() == 1
        && extension.is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
    {
        return true;
    }
    extension.is_some_and(|ext| {
        ["png", "dds", "atlas", "skel", "psd", "xml"]
            .iter()
            .any(|asset| ext.eq_ignore_ascii_case(asset))
    }) || relative.file_name().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with(".art.darkest"))
        || relative == Path::new("scripts/layout/panel.map.darkest")
        || relative == Path::new("scripts/starting_save/persist.curio_tracker.json")
}

fn applied_workshop_mods(game_doc: &Document) -> Result<Vec<(String, String)>, String> {
    let Some(manifest) = game_doc.children("/base_root")?.into_iter()
        .find(|field| field.name == "applied_ugcs_1_0")
    else {
        return Ok(Vec::new());
    };
    game_doc.children(&manifest.path)?.iter().map(|row| {
        Ok((
            game_doc.string(&format!("{}/name", row.path))?,
            game_doc.string(&format!("{}/source", row.path))?,
        ))
    }).collect()
}

fn mod_relative_files(root: &Path, manifest: &Path) -> std::io::Result<Vec<String>> {
    match fs::read_to_string(manifest) {
        Ok(raw) => return Ok(raw.trim_start_matches('\u{feff}').lines().map(str::trim)
            .filter(|line| !line.is_empty()).map(|line| {
                line.rsplit_once(' ').filter(|(_, size)| size.parse::<u64>().is_ok())
                    .map_or(line, |(path, _)| path).replace('\\', "/")
            }).collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut paths = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() { continue; }
            let path = entry.path();
            if kind.is_dir() { dirs.push(path); }
            else if kind.is_file() {
                paths.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    paths.sort();
    Ok(paths)
}

fn read_mod_layers(
    manifests: &[(String, String)], game_root: &Path, watch: &mut Option<source_watch::Watches>,
) -> Result<(Vec<ModLayer>, Vec<String>), String> {
    let workshop = game_root.parent().and_then(Path::parent)
        .ok_or("Steam library root missing")?.join("workshop/content/262060");
    let mut layers = Vec::new();
    let mut notes = Vec::new();
    // Mount lower-priority files first so a higher entry can replace their paths.
    for (name, source) in manifests.iter().rev() {
        let root = if source == "Steam" && !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
            workshop.join(name)
        } else if Path::new(name).components().count() == 1
            && matches!(Path::new(name).components().next(), Some(std::path::Component::Normal(_))) {
            game_root.join("mods").join(name)
        } else {
            notes.push(format!("无法定位模组 {name}，按已载入定义推演"));
            continue;
        };
        let manifest = root.join("modfiles.txt");
        let paths = match mod_relative_files(&root, &manifest) {
            Ok(paths) => paths,
            Err(error) => {
                notes.push(format!("模组 {name} 目录无法读取，按已载入定义推演（{error}）"));
                continue;
            }
        };
        if watch.as_mut().is_some_and(|w| !w.covers_dir(&root)
            || manifest.exists() && !w.covers_file(&manifest)) { *watch = None; }
        let mut files = Vec::new();
        let mut unknown = Vec::new();
        for path in paths {
            let relative = Path::new(&path);
            if !relative.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
                unknown.push(path);
                continue;
            }
            if prediction_source_path(&path) {
                if root.join(relative).is_file() {
                    files.push(path);
                } else {
                    unknown.push(path);
                }
            } else if !is_presentation_file(relative) && !path.ends_with(".lnk")
                && !path.starts_with("localization/") && !path.starts_with("audio/")
                && !path.starts_with("fx/") {
                unknown.push(path);
            }
        }
        if !unknown.is_empty() {
            notes.push(format!("模组 {name} 有 {} 个文件未参与战斗建模，例如 {}", unknown.len(), unknown[0]));
        }
        if !files.is_empty() {
            files.sort();
            files.dedup();
            layers.push(ModLayer { root, files });
        }
    }
    Ok((layers, notes))
}

fn array(raw: &Json) -> Result<&Vec<Json>, String> {
    raw.as_array().ok_or("Steam live array is missing".into())
}

fn number(bits: u32) -> Value {
    Value::Float32 {
        bits,
        value: f64::from(f32::from_bits(bits)),
    }
}

fn apply_fields(node: &mut Node, live: &Json) -> Result<(), String> {
    for field in node.children_mut()? {
        let Some(value) = live.get(&field.name) else {
            continue;
        };
        if let Ok(old) = field.value() {
            let update = live_value(old.kind(), value)
                .map_err(|error| format!("{}: {error}", field.name))?;
            field.set(update)?;
        }
    }
    Ok(())
}

fn live_value(kind: Kind, value: &Json) -> Result<Value, String> {
    let error = || format!("Steam live value does not match {kind:?}");
    match kind {
        Kind::Bool => value.as_bool().map(Value::Bool).ok_or_else(error),
        Kind::U32 => Ok(Value::Uint32(uint(value)?)),
        Kind::I32 => value
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Value::Int32)
            .ok_or_else(error),
        Kind::F32 => value
            .as_f64()
            .map(|n| number((n as f32).to_bits()))
            .ok_or_else(error),
        Kind::String => value
            .as_str()
            .map(|s| Value::String(s.into()))
            .ok_or_else(error),
        _ => Err(error()),
    }
}

fn primitive(name: &str, value: u32) -> Node {
    Node::primitive(name, Value::Uint32(value))
}

fn fields(schema: &Schema, scope: &str, row: &Json) -> Result<Vec<Node>, String> {
    let map = row.as_object().ok_or("invalid Steam object")?;
    let mut kinds = BTreeMap::new();
    let mut nodes = Vec::with_capacity(map.len());
    // The retained-skill signature compares the serializer's field order.
    for declaration in schema.scalar_fields.iter().filter(|d| d.scope == scope) {
        let Some(name) = &declaration.name else {
            continue;
        };
        let Some(raw) = map.get(name) else { continue };
        let kind = declaration.kind;
        if let Some(previous) = kinds.insert(name, kind) {
            if previous != kind {
                return Err(format!("ambiguous Steam target field {scope}/{name}"));
            }
            continue;
        }
        nodes.push(Node::primitive(name, live_value(kind, raw)?));
    }
    if let Some(name) = map.keys().find(|name| !kinds.contains_key(name)) {
        return Err(format!("missing Steam target field {scope}/{name}"));
    }
    Ok(nodes)
}

fn replace(parent: &mut Node, child: Node) -> Result<(), String> {
    let children = parent.children_mut()?;
    if let Some(old) = children.iter_mut().find(|node| node.name == child.name) {
        *old = child;
    } else {
        children.push(child);
    }
    Ok(())
}

fn actor_state(
    node: &mut Node, row: &Json, schema: &Schema, game: &GameData,
    farm_light: Option<&dd_data::farm011::Light>, assumptions: &mut BTreeSet<String>,
) -> Result<(), String> {
    if row.get("pending_reflection_bits").map(uint).transpose()?.is_some_and(|bits| f32::from_bits(bits) != 0.0) {
        return Err("无法预测: Steam decision captured before pending reflection was drained".into());
    }
    apply_fields(node, &row["actor"])?;
    let dazed = row["actor"]["dazed"].as_f64().map(|value| value as f32)
        .filter(|value| value.is_finite() && *value >= 0.0).ok_or("实机恍惚计时无效。")?;
    if node.at("dazed").is_err() {
        let fields = node.children_mut()?;
        let stun = fields.iter().position(|field| field.name == "stunned")
            .ok_or("实机恍惚计时缺少 Actor 写入位置。")?;
        fields.insert(stun + 1, Node::primitive("dazed", number(dazed.to_bits())));
    }
    let buffs = array(&row["buffs"])?;
    let mut rows = vec![];
    for buff in buffs {
        let source = uint(&buff["source"])?;
        if source == crate::captor011::COMPANION_SOURCE && row["native_hero"] == false {
            // Rejoin runtime-only companion Buffs from a checked definition.
            continue;
        }
        let timed_companion_effect = source == crate::captor011::COMPANION_SOURCE
            && row["native_hero"] == true;
        if timed_companion_effect {
            check_timed_companion_effect(game, buff)?;
        }
        if source == crate::raid_modifier011::SOURCE {
            // Reconstructed and verified against original definitions after
            // the battle tree is built. This source is live, never saved.
            continue;
        }
        let ordinary_supply = source == 15 && row["native_hero"] == true
            && ((buff["stat_type"] == 11 && buff["id"].as_str().is_some_and(|id| id.starts_with("holy_water")))
                || (buff["stat_type"] == 11 && buff["id"] == "antivenom2_blight_resist_buff" && buff["stat_sub_type"] == "poison")
                || (buff["stat_type"] == 11 && buff["id"] == "medicinal_herbs2_disease_resist" && buff["stat_sub_type"] == "disease")
                || (buff["stat_type"] == 30 && buff["id"] == "laudanum2_stress_buff" && buff["stat_sub_type"] == "")
                || (buff["stat_type"] == 2 && buff["id"] == "courtyard_torch_acc_buff")
                || (row["class"] == "houndmaster" && buff["id"] == ""
                    && matches!(buff["stat_sub_type"].as_str(), Some("attack_rating" | "damage_low" | "damage_high"))));
        let bloodlight = source == 27 && buff["id"] == "courtyard_bloodtorch_bleedresist_debuff"
            && buff["stat_type"] == 11 && row["native_hero"] == true;
        // The native save omits these rows. Keep the verified live GUIDs and
        // their original positions among the other Buffs.
        let farm_light = source == crate::farm_wave::LIGHT_SOURCE && farm_light.is_some_and(|light| {
            let definitions = if row["native_hero"] == true { &light.hero_buffs } else { &light.monster_buffs };
            definitions.iter().any(|definition| buff["id"] == definition.id)
        });
        if farm_light {
            let id = buff["id"].as_str().ok_or("missing Farmstead lighting Buff ID")?;
            let expected = crate::skill_buffs::permanent_runtime_node(
                game, id, uint(&buff["guid"])?, source, 0,
            )?;
            if buff["saved"] != false || buff["duration_type_raw"] != 9
                || first_permanent_mismatch(buff, &expected)?.is_some()
            {
                return Err(format!("实机农庄灯光效果与原版定义不符（{id}）。"));
            }
        }
        if buff["saved"] != true && source != 2 && !ordinary_supply && !bloodlight && !farm_light
            && !timed_companion_effect
        {
            if row["native_hero"] == true && source == 21
                && buff["stat_type"] == 18 && buff["stat_sub_type"] == ""
            {
                // Steam 28385 (603817) grants the Darkest Dungeon completion
                // bonus as source 21. Stat 18 modifies resolve XP awards only.
                // The original battle save omits the row; keep next_guid from live.
                continue;
            }
            if row["native_hero"] == true && matches!(source, 3 | 4 | 5 | 6 | 7 | 9 | 16 | 18 | 19) {
                // hero_node verifies traits, trinkets, disease and recovery effects.
                // The resolver rebuilds those effects from their definitions.
                continue;
            }
            let id = buff["id"].as_str().filter(|id| !id.is_empty()).unwrap_or("无编号");
            if !game.overlay.estimate_unmodeled {
                return Err(format!("尚未支持的临时效果来源（{source}，效果 {id}）"));
            }
            assumptions.insert(format!("临时效果 {id} 的来源 {source} 尚待确认，按实机数值和持续时间推演"));
        }
        let name = uint(&buff["guid"])?.to_string();
        let mut raw = buff.as_object().ok_or("invalid Steam Buff")?.clone();
        raw.remove("guid");
        raw.remove("duration_type_raw");
        raw.remove("saved");
        let damage_source_type = raw
            .remove("damage_source_type")
            .ok_or("missing Buff damage source")?;
        raw.insert("damageSourceType".into(), damage_source_type);
        rows.push(Node::object(
            &name,
            fields(schema, "buff", &Json::Object(raw))?,
        ));
    }
    replace(node, Node::object("buff_group", rows))?;
    let mut dots = vec![];
    for (i, dot) in array(&row["dots"])?.iter().enumerate() {
        let mut raw = dot.as_object().ok_or("invalid Steam DOT")?.clone();
        match raw.remove("excluded_from_save") {
            Some(Json::Bool(false)) => {}
            Some(Json::Bool(true)) if game.overlay.estimate_unmodeled => {
                assumptions.insert("当前持续伤害仅存在于实机内存，按已观测到的来源和回合数推演".into());
            }
            _ => return Err("存在尚未支持的运行时持续伤害。".into()),
        }
        let nodes = [
            primitive("entry_id", uint(&raw["entry_id"])?),
            primitive(
                "source_actor_class_id",
                uint(&raw["source_actor_class_id"])?,
            ),
            Node::primitive(
                "source_is_hero",
                live_value(Kind::Bool, &raw["source_is_hero"])?,
            ),
            primitive("duration", uint(&raw["duration"])?),
        ];
        dots.push(Node::object(&i.to_string(), nodes.into()));
    }
    replace(node, Node::object("actor_dot", dots))?;
    let uses = array(&row["actor"]["battle_limited_combat_skill_uses"])?;
    if !uses.is_empty() || node.at("battle_limited_combat_skill_uses").is_ok() {
        let rows = uses
            .iter()
            .map(|entry| {
                Ok(primitive(
                    &(uint(&entry[0])? as i32).to_string(),
                    uint(&entry[1])?,
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        replace(node, Node::object("battle_limited_combat_skill_uses", rows))?;
    }
    Ok(())
}

fn active_trait<'a>(game: &'a GameData, kind: &str, hash: u32) -> Result<&'a str, String> {
    if hash == 0 {
        return Ok("");
    }
    let mut matches = game
        .traits
        .keys()
        .filter(|id| dd_data::dson013::hash(id) == hash);
    let id = matches.next().ok_or("实机折磨或美德编号尚未识别。")?;
    if matches.next().is_some()
        || dd_data::library::unique_json(&game.traits, id, "Steam active trait")?["overstress_type"] != kind
    {
        return Err("实机折磨或美德编号与原版定义不符。".into());
    }
    Ok(id)
}

fn first_permanent_mismatch<'a>(actual: &Json, expected: &'a Node) -> Result<Option<&'a str>, String> {
    for field in expected.children()? {
        let name = if field.name == "damageSourceType" { "damage_source_type" } else { field.name.as_str() };
        let value = field.value()?;
        if live_value(value.kind(), &actual[name]).as_ref() != Ok(value) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

fn check_timed_companion_effect(game: &GameData, raw: &Json) -> Result<(), String> {
    let id = raw["id"].as_str().ok_or("missing timed companion Buff ID")?;
    let source = crate::captor011::COMPANION_SOURCE;
    // An authored effect may select this source without a monster-provider
    // link. Its timer belongs in the actor's ordinary battle Buff list.
    if raw["saved"] != false || raw["sourcedata_number"] != 0
        || raw["duration"].as_i64().is_none_or(|n| n <= 0)
        || !matches!(raw["duration_type"].as_str(),
            Some("after_turn" | "before_turn" | "combat_end" | "quest_end"))
    {
        return Err(format!("无法预测: invalid timed companion effect ({id})"));
    }
    let mut template = crate::skill_buffs::permanent_runtime_node(
        game, id, uint(&raw["guid"])?, source, 0,
    )?;
    // The attaching effect may override these fields on the named template.
    template.children_mut()?.retain(|field| !matches!(field.name.as_str(),
        "duration" | "duration_type" | "fx" | "is_clear_debuff_valid" | "has_description"));
    if let Some(field) = first_permanent_mismatch(raw, &template)? {
        return Err(format!("无法预测: timed companion effect differs ({id}/{field})"));
    }
    Ok(())
}

fn bind_companion_buffs(state: &mut BattleState, game: &GameData, key: ActorKey, row: &Json) -> Result<(), String> {
    if row["native_hero"] == true {
        return Ok(());
    }
    let source = crate::captor011::COMPANION_SOURCE;
    let mut live = array(&row["buffs"])?.iter().filter(|buff| buff["source"] == source);
    let Some(first) = live.next() else { return Ok(()); };
    let actor = state.actors.iter().find(|actor| actor.key == key && actor.hero.is_none())
        .ok_or("无法预测: live companion Buff without a Monster owner")?;
    let companion = actor.definition.mechanics.boss.companion.as_ref()
        .ok_or("无法预测: live companion Buff without a companion definition")?;
    let actual = std::iter::once(first).chain(live).collect::<Vec<_>>();
    if companion.buffs.is_empty() || !actual.len().is_multiple_of(companion.buffs.len()) {
        return Err("无法预测: incomplete native companion Buff group".into());
    }
    let mut providers = BTreeSet::new();
    let mut nodes = Vec::new();
    for group in actual.chunks_exact(companion.buffs.len()) {
        // The original refresh identifies the matching family by class hash
        // but writes the individual provider's battle GUID into the Buff.
        let provider = uint(&group[0]["sourcedata_number"])?;
        if !providers.insert(provider) || !state.actors.iter().any(|other| {
            other.key.side == Side::Monsters && other.key.guid == provider && other.key != key
                && other.hero.is_none()
                && crate::monster_ai::matches_base_class(state, other, &companion.family)
        }) {
            return Err("无法预测: native companion Buff provider differs from original family".into());
        }
        for (buff, raw) in companion.buffs.iter().zip(group) {
            let guid = uint(&raw["guid"])?;
            let node = crate::skill_buffs::permanent_runtime_node(game, &buff.id, guid, source, provider)?;
            if raw["saved"] != false || first_permanent_mismatch(raw, &node)?.is_some() {
                return Err(format!("无法预测: companion Buff differs from original definition ({})", buff.id));
            }
            nodes.push(node);
        }
    }
    state.live_runtime_buffs.entry(key).or_default().extend(nodes);
    Ok(())
}

fn check_disease_buffs(row: &Json, game: &GameData, attached: &[Json]) -> Result<(), String> {
    let actual = attached.iter().filter(|buff| buff["source"] == 16);
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let mut expected = Vec::new();
    for quirk in array(&row["hero"]["quirks"])? {
        let id = quirk["id"].as_str().ok_or("实机怪癖编号无效。")?;
        let definition = resolver.quirk_definition(id)?;
        if definition["is_disease"] == true {
            for buff in array(&definition["buffs"])? {
                expected.push(buff.as_str().ok_or("原版疾病效果编号无效。")?);
            }
        }
    }
    for buff in actual {
        let id = buff["id"].as_str().ok_or("实机疾病效果编号无效。")?;
        let mismatch = || format!("实机疾病效果与原版定义不同（{id}）。");
        let index = expected.iter().position(|expected| *expected == id).ok_or_else(mismatch)?;
        let row = crate::skill_buffs::permanent_runtime_node(game, id, uint(&buff["guid"])?, 16, 0)?;
        if buff["saved"] != false || first_permanent_mismatch(buff, &row)?.is_some() {
            return Err(mismatch());
        }
        expected.remove(index);
    }
    if let Some(id) = expected.first() {
        return Err(format!("实机缺少疾病常驻效果（{id}）。"));
    }
    Ok(())
}

fn check_trait_buffs(
    row: &Json,
    game: &GameData,
    trait_id: &str,
    source: u32,
) -> Result<Vec<PermanentBuff>, String> {
    let mut actual = array(&row["buffs"])?.iter().filter(|buff| buff["source"] == source);
    let mut verified = Vec::new();
    if !trait_id.is_empty() {
        let definition = dd_data::library::unique_json(&game.traits, trait_id, "Steam active trait")?;
        for id in array(&definition["buff_ids"])? {
            let id = id.as_str().ok_or("原版折磨或美德效果编号无效。")?;
            let buff = actual.next().ok_or("实机尚未完成折磨或美德效果附着。")?;
            let guid = uint(&buff["guid"])?;
            let expected = crate::skill_buffs::permanent_runtime_node(game, id, guid, source, 0)?;
            if buff["saved"] != false || verified.last().is_some_and(|prior: &PermanentBuff| prior.guid >= guid) {
                return Err(format!("实机折磨或美德效果的保存标志或顺序异常（{trait_id}/{id}）。"));
            }
            if let Some(name) = first_permanent_mismatch(buff, &expected)? {
                return Err(format!("实机折磨或美德效果与原版定义不同（{trait_id}/{id}/{name}）。"));
            }
            verified.push(PermanentBuff { guid, id: id.into() });
        }
    }
    if actual.next().is_some() {
        return Err(format!("实机含有未匹配的折磨或美德效果（{source}）。"));
    }
    Ok(verified)
}

fn recovery_buff(game: &GameData, actual: &Json) -> Result<Node, String> {
    let source = uint(&actual["source"])?;
    let id = actual["id"].as_str().ok_or("缺少原版恢复效果编号。")?;
    let expected = crate::skill_buffs::permanent_runtime_node(game, id, uint(&actual["guid"])?, source, 0)?;
    if !matches!(source, 18 | 19) || actual["saved"] != false
        || first_permanent_mismatch(actual, &expected)?.is_some() {
        return Err(format!("实机恢复效果与原版定义不同（{id}）。"));
    }
    Ok(expected)
}

fn check_death_door_buffs(row: &Json, game: &GameData, attached: &[Json], recovery_option: Option<&Value>) -> Result<(), String> {
    for buff in attached.iter().filter(|buff| matches!(buff["source"].as_u64(), Some(18 | 19))) {
        recovery_buff(game, buff)?;
    }
    let mut actual = attached.iter().filter(|buff| buff["source"] == 9).peekable();
    let hero = &row["hero"];
    let hp = row["actor"]["current_hp"].as_f64().ok_or("缺少实机死亡之门生命值。")? as f32;
    let heart = hero["has_had_heart_attack"].as_bool().ok_or("缺少实机心脏病标志。")?;
    let visited = hero["visited_deaths_door"].as_bool().ok_or("缺少实机死门标志。")?;
    let completed = hero["is_death_heart_attack_completed"].as_bool()
        .ok_or("缺少实机死亡完成标志。")?;
    let expected = if hp < 0.0 || completed {
        // Death setup preserves the prior source until the party death
        // scan. The observed source determines the pre-death class list.
        actual.peek().and_then(|buff| match buff["source"].as_u64()? {
            9 => Some(("buffs", 9)),
            _ => None,
        })
    } else if hp == 0.0 {
        Some(("buffs", 9))
    } else if hp > 0.0 && (visited || heart) {
        let enabled = crate::death_door::recovery_debuffs_enabled(
            recovery_option.ok_or("无法预测: missing Death-door recovery option")?,
        )?;
        let _ = enabled;
        None
    } else {
        None
    };
    if let Some((field, source)) = expected {
        let class = row["class"].as_str().ok_or("缺少死亡之门效果的职业。")?;
        let doc = game.hero_document(class)?;
        let mut records = doc.records_keyed("deaths_door");
        let record = records.next().filter(|_| records.next().is_none())
            .ok_or("缺少唯一的职业死亡之门定义。")?;
        for id in &record.param(field).ok_or("缺少死亡之门效果定义。")?.values {
            let buff = actual.next().ok_or("实机死亡之门效果不完整。")?;
            let expected = crate::skill_buffs::permanent_runtime_node(game, &id.text, uint(&buff["guid"])?, source, 0)?;
            if buff["saved"] != false || first_permanent_mismatch(buff, &expected)?.is_some() {
                return Err(format!("实机死亡之门效果与原版定义不同（{}）。", id.text));
            }
        }
    }
    if actual.next().is_some() {
        return Err("实机含有未匹配的死亡之门效果。".into());
    }
    Ok(())
}

fn hero_node(
    roster: &Document,
    row: &Json,
    schema: &Schema,
    game: &GameData,
    passive_trinkets: &mut BTreeMap<u32, crate::trinket_events::EquippedBuffs>,
    assumptions: &mut BTreeSet<String>,
    recovery_option: Option<&Value>,
    farm_light: Option<&dd_data::farm011::Light>,
) -> Result<(Node, Vec<PermanentBuff>), String> {
    let guid = uint(&row["guid"])?;
    let original = roster.embedded(&format!("/base_root/heroes/{guid}/hero_file_data/raw_data"))?;
    let mut scoped = original.clone();
    for field in &mut scoped.fields {
        let suffix = field
            .path
            .strip_prefix("/base_root")
            .ok_or("invalid embedded Hero root")?;
        field.path = format!("/base_root/hero_snapshots/0{suffix}");
    }
    let mut projection = schema.project(&scoped);
    for field in original
        .fields
        .iter()
        .filter(|f| !f.object && f.name.starts_with("roster."))
    {
        let kind = match field.name.as_str() {
            "roster.building_name" => Kind::String,
            "roster.timestamp" => Kind::F32,
            "roster.status"
            | "roster.before_on_start_town_visit_status"
            | "roster.missing_duration"
            | "roster.missing_from"
            | "roster.story_variation" => Kind::U32,
            _ => return Err(format!("unknown Roster metadata {}", field.name)),
        };
        let new_path = format!("/base_root/hero_snapshots/0/{}", field.name);
        projection.known.insert(
            new_path,
            crate::native_schema::Known {
                kind,
                value: crate::native_schema::decode(&original, field, kind)?,
                source_calls: vec![],
            },
        );
    }
    projection.known = projection
        .known
        .into_iter()
        .map(|(path, value)| {
            (
                path.replacen("/base_root/hero_snapshots/0", "/base_root", 1),
                value,
            )
        })
        .collect();
    projection.unknown.retain(|issue| {
        !issue
            .path
            .starts_with("/base_root/hero_snapshots/0/roster.")
    });
    let mut hero = Tree::import(&original, &projection)?.root;
    hero.name = uint(&row["index"])?.to_string();
    hero.children_mut()?
        .retain(|field| !field.name.starts_with("roster."));
    if hero.at("heroClass")?.value()? != &live_value(Kind::String, &row["class"])?
        || hero.at("actor/name")?.value()? != &live_value(Kind::String, &row["actor"]["name"])?
    {
        return Err("存档英雄身份与当前游戏不同。".into());
    }
    let live = &row["hero"];
    let affliction = active_trait(game, "affliction", uint(&live["affliction_hash"])?)?;
    let virtue = active_trait(game, "virtue", uint(&live["virtue_hash"])?)?;
    if !affliction.is_empty() && !virtue.is_empty() {
        return Err("实机英雄同时出现折磨和美德。".into());
    }
    check_trait_buffs(row, game, affliction, 3)?;
    let virtue_buffs = check_trait_buffs(row, game, virtue, 4)?;
    // The roster can lag a completed Resolve. These fields come from the
    // same live decision as the original attached rows and H2 history.
    hero.at_mut("affliction_type_id")?.set(Value::String(affliction.into()))?;
    hero.at_mut("virtue_type_id")?.set(Value::String(virtue.into()))?;
    let equipped = array(&live["trinkets"])?;
    if equipped.iter().any(|id| id.as_str().is_some_and(crate::trinket_events::tracks_round_targets))
        && row.get("round_trinket_targets").is_none()
    {
        return Err("无法预测: 装备灰烬缺少原版回合末目标记录。".into());
    }
    let transformations = live.get("trinket_transformations").map(array).transpose()?;
    if transformations.is_some_and(|rows| rows.len() != equipped.len()) {
        return Err("实机饰品变形记录与装备栏不一致。".into());
    }
    crate::trinket_events::reconcile_equipment(
        game, hero.at_mut("trinkets/items")?, equipped, transformations.map(Vec::as_slice),
    )?;
    if let Some(quest) = live.get("trinket_quest_state") {
        let quest = array(quest)?;
        if quest.len() != equipped.len() {
            return Err("实机饰品远征状态与装备栏不一致。".into());
        }
        let rows = hero.at_mut("trinkets/items")?.children_mut()?;
        if rows.len() == quest.len() {
            for (item, live) in rows.iter_mut().zip(quest) {
                crate::trinket_events::import_quest_state(item, live)?;
            }
        }
    }
    let saved_trinkets = hero.at("trinkets/items")?.children()?;
    if saved_trinkets.len() != equipped.len()
        || saved_trinkets.iter().zip(equipped).any(|(item, id)| {
            item.at("id").and_then(Node::value).ok() != live_value(Kind::String, id).ok().as_ref()
        })
    {
        return Err("实机装备的饰品与当前战役记录不一致。".into());
    }
    let attached = array(&row["buffs"])?;
    check_disease_buffs(row, game, attached)?;
    check_death_door_buffs(row, game, attached, recovery_option)?;
    if !equipped.is_empty() || attached.iter().any(|buff| matches!(buff["source"].as_u64(), Some(6 | 7))) {
        let mut items = Vec::with_capacity(equipped.len());
        for (item, id) in saved_trinkets.iter().zip(equipped) {
            if item.at("type")?.value()? != &Value::String("trinket".into())
                || !matches!(item.at("amount")?.value()?, Value::Int32(1))
            {
                return Err("实机饰品类型或数量无效。".into());
            }
            let Value::Words(growth) = item.at("added_buffs")?.value()? else {
                return Err("原版饰品成长效果编码无效。".into());
            };
            items.push((id.as_str().ok_or("实机装备的饰品编号无效。")?, growth.as_slice()));
        }
        let ordered = crate::combat_stats::Resolver::new(game)?.steam_passive_trinkets(&items, attached, assumptions)?;
        passive_trinkets.insert(guid, ordered.into());
    }
    if let Some(counts) = live.get("trinket_trigger_counts") {
        let counts = array(counts)?;
        if counts.len() != equipped.len() {
            return Err("实机饰品触发次数与装备栏不一致。".into());
        }
        for (item, count) in hero.at_mut("trinkets/items")?.children_mut()?.iter_mut().zip(counts) {
            let count = count.as_i64().and_then(|n| i32::try_from(n).ok())
                .filter(|n| *n >= -1).ok_or("实机饰品触发次数无效。")?;
            match item.at_mut("triggers_remaining") {
                Ok(field) if count >= 0 => field.set(Value::Int32(count))?,
                Err(_) if count == -1 => (),
                _ => return Err("实机饰品触发次数类型与存档不一致。".into()),
            }
        }
    }
    // Supply-use bookkeeping in the roster can lag the current fight.
    // Combat imports the live counters, attached effects and inventory instead.
    apply_fields(&mut hero, live)?;
    actor_state(hero.at_mut("actor")?, row, schema, game, farm_light, assumptions)?;
    let mut quirks = vec![];
    for quirk in array(&live["quirks"])? {
        let mut raw = quirk.as_object().ok_or("invalid Steam quirk")?.clone();
        let name = raw
            .remove("id")
            .and_then(|s| s.as_str().map(str::to_owned))
            .ok_or("missing quirk id")?;
        quirks.push(Node::object(
            &name,
            fields(schema, "hero", &Json::Object(raw))?,
        ));
    }
    replace(&mut hero, Node::object("quirks", quirks))?;
    let selected = array(&row["equipped_skills"])?
        .iter()
        .map(|skill| {
            let id = skill["id"].as_str().ok_or("missing equipped skill name")?;
            Ok(Node::primitive(id, Value::Int32(0)))
        })
        .collect::<Result<Vec<_>, String>>()?;
    replace(
        hero.at_mut("skills")?,
        Node::object("selected_combat_skills", selected),
    )?;
    Ok((hero, virtue_buffs))
}

fn bind_fallen_attached_prisoners(state: &mut BattleState, observed: Option<&Json>) -> Result<(), String> {
    let mut missing = BTreeSet::new();
    for captor in state.actors.iter() {
        if let Some(guid) = crate::captor011::attached_prisoner(state, captor)?
            && !state.actors.iter().any(|actor| actor.hero.is_some() && actor.key.guid == guid)
        {
            missing.insert(guid);
        }
    }
    let mut proved = BTreeSet::new();
    for row in observed.map(array).transpose()?.into_iter().flatten() {
        let guid = uint(&row["guid"])?;
        let hp = row["current_hp"].as_f64().map(|value| value as f32)
            .filter(|value| value.is_finite()).ok_or("缺少离队被关押者的原版生命值。")?;
        let completed = row["is_death_heart_attack_completed"].as_bool()
            .ok_or("缺少离队被关押者的原版阵亡标志。")?;
        if !missing.remove(&guid) || !(hp < 0.0 || completed) {
            return Err("实机名册中的阵亡被关押者与当前战斗不符。".into());
        }
        proved.insert(guid);
    }
    if !missing.is_empty() {
        return Err("缺少离队被关押者的原版阵亡依据。".into());
    }
    state.input_context.fallen_attached_prisoners = proved;
    Ok(())
}

type BattleDocument = (
    Document,
    BTreeMap<u32, Vec<PermanentBuff>>,
    BTreeMap<u32, crate::trinket_events::EquippedBuffs>,
    Option<crate::live_decision011::ControlledSource>,
    Vec<crate::captor011::DetachedHero>,
);

fn battle_document(
    archive: &Archive,
    tree: &Tree,
    runtime: &RuntimeInput,
    observed: &Json,
    schema: &Schema,
    game: &GameData,
    controlled_burns: &[crate::controlled_burn::Entry],
    farm_light: Option<&dd_data::farm011::Light>,
    assumptions: &mut BTreeSet<String>,
) -> Result<BattleDocument, String> {
    let recovery_option = archive.file(FILES[0])?.projection.known
        .get(crate::death_door::RECOVERY_DEBUFFS_OPTION).map(|field| &field.value);
    let raid = archive.file(FILES[1])?;
    let roster = &archive.file(FILES[2])?.document;
    let mut battle = tree.at("/base_root/battle")?.clone();
    let live = &observed["battle"];
    replace(&mut battle, crate::controlled_burn::saved_rows(controlled_burns))?;
    let reported_deferred = array(&live["daze_deferred_slots"])?.iter()
        .map(uint).collect::<Result<Vec<_>, _>>()?;
    let mut deferred = Vec::new();
    for (index, slot) in runtime.queue.iter().enumerate().filter(|(_, slot)| slot.actor.is_some()) {
        match slot.raw[20] {
            0 => {}
            1 => deferred.push(index as u32),
            _ => return Err("实机恍惚延期标志无效。".into()),
        }
    }
    if deferred != reported_deferred {
        return Err("实机恍惚延期标志与行动队列不一致。".into());
    }
    // The stored battle is the source for scenario identity. Its mutable
    // combat fields below are all replaced with the observed values.
    if raid.document.u32("/base_root/ambush_start_torchlight")? != runtime.ambush_torch_bits {
        return Err("所选远征与当前战斗的突袭光照不同。".into());
    }
    apply_fields(&mut battle, live)?;
    battle
        .at_mut("seed")?
        .set(Value::Int32(runtime.battle_seed as i32))?;
    battle
        .at_mut("currentturn")?
        .set(Value::Uint32(runtime.serialized_cursor()))?;
    for group in [
        "consecutive_hero_stun_counts",
        "consecutive_monster_stun_counts",
    ] {
        let rows = array(&live[group])?
            .iter()
            .map(|entry| {
                Ok(Node::object(
                    &uint(&entry[0])?.to_string(),
                    vec![primitive("count", uint(&entry[1])?)],
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        replace(&mut battle, Node::object(group, rows))?;
    }
    let actors = array(&observed["actors"])?;
    let mut heroes = vec![];
    let mut virtue_buffs = BTreeMap::new();
    let mut passive_trinkets = BTreeMap::new();
    let mut enemies = vec![];
    let mut controlled = None;
    let saved_enemies = battle.at("enemies")?.children()?;
    for row in actors {
        let side = uint(&row["side"])?;
        let index = uint(&row["index"])?;
        if side == 0 && row["native_hero"] == true && index as usize == heroes.len() {
            let (hero, buffs) = hero_node(roster, row, schema, game, &mut passive_trinkets, assumptions, recovery_option, farm_light)?;
            if !buffs.is_empty() {
                virtue_buffs.insert(uint(&row["guid"])?, buffs);
            }
            heroes.push(hero);
        } else if side == 1 && row["native_hero"] == true && index as usize == enemies.len() {
            if controlled.is_some() || uint(&row["controlling_actor_guid"])? == 0
                || uint(&row["controlling_duration"])? == 0
            {
                return Err("当前魅惑英雄的控制者或剩余回合不一致。".into());
            }
            let guid = uint(&row["guid"])?;
            let (mut node, _) = hero_node(roster, row, schema, game, &mut passive_trinkets, assumptions, recovery_option, farm_light)?;
            node.name = "hero".into();
            controlled = Some((guid, node));
            enemies.push(Node::object(&index.to_string(), vec![
                Node::primitive("is_hero", Value::Bool(true)),
                Node::object("data", vec![primitive("roster_guid", guid)]),
            ]));
        } else if side == 1 && row["native_hero"] == false && index as usize == enemies.len() {
            let guid = uint(&row["guid"])?;
            let old = saved_enemies
                .iter()
                .find(|entry| {
                    entry.at("data/battle_guid").and_then(Node::value) == Ok(&Value::Uint32(guid))
                })
                .ok_or("当前怪物尚未出现在这份远征存档中。")?;
            let mut enemy = old.clone();
            enemy.name = index.to_string();
            let data = enemy.at_mut("data")?;
            let saved_class = data.at("monster_class")?.value()?;
            let live_class = live_value(Kind::String, &row["class"])?;
            if saved_class != &live_class {
                if let Ok(classes) = array(&observed["farm_wave"]["crystal_classes"]) {
                    let saved_round = raid.document.u32("/base_root/battle/round")?;
                    let saved_cursor = raid.document.u32("/base_root/battle/currentturn")?;
                    let save_behind = (saved_round, saved_cursor)
                        < (runtime.round, runtime.serialized_cursor());
                    let crystalized = classes.contains(&row["class"]);
                    let corpse = match (saved_class, &live_class) {
                        (Value::String(old), Value::String(new)) if !crystalized && save_behind =>
                            game.monster_document_ref(old).is_ok_and(|definition| {
                                definition.records_keyed("death_class").any(|death| {
                                    dd_data::combat::text(death, "type") == Ok("corpse")
                                        && dd_data::combat::text(death, "monster_class_id")
                                            .is_ok_and(|class| class == new)
                                })
                            }),
                        _ => false,
                    };
                    if save_behind && (crystalized || corpse) {
                        return Err(SAVE_BEHIND_FARM_TRANSFORMATION.into());
                    }
                }
                return Err("当前怪物类型与存档不同。".into());
            }
            let live = &row["monster"];
            apply_fields(data, live)?;
            let death_class = uint(&live["death_class_id"])?;
            if let Ok(field) = data.at_mut("death_class/monster_class_id") {
                field.set(Value::Uint32(death_class))?;
            } else if death_class != 0 {
                return Err("当前怪物的死亡类别尚未出现在远征存档中。".into());
            }
            for (i, name) in ["skill_cooldown_keys", "skill_cooldown_values"]
                .into_iter()
                .enumerate()
            {
                let vals = array(&live["skill_cooldowns"])?
                    .iter()
                    .map(|pair| uint(&pair[i]))
                    .collect::<Result<Vec<_>, String>>()?;
                data.at_mut(&format!("monster_brain/{name}"))?
                    .set(Value::Words(vals))?;
            }
            actor_state(data.at_mut("actor")?, row, schema, game, farm_light, assumptions)?;
            enemies.push(enemy);
        } else {
            return Err("当前队伍含有尚未支持的控制或行动槽位。".into());
        }
    }
    replace(&mut battle, Node::object("enemies", enemies))?;
    let mut sides = [Vec::new(), Vec::new()];
    for slot in &runtime.queue {
        let Some(entry) = &slot.actor else { continue };
        // The writer uses the original actor type even on the opposite side.
        let actor = runtime.parties.iter().flat_map(|party| party.slots.iter().flatten())
            .find(|actor| actor.address == entry.address).ok_or("行动队列中有尚未识别的单位。")?;
        let side = usize::from(!actor.is_hero);
        let rows = &mut sides[side];
        let word = |i| u32::from_le_bytes(slot.raw[i..i + 4].try_into().unwrap());
        rows.push(Node::object(
            &rows.len().to_string(),
            vec![
                primitive(
                    if side == 0 {
                        "roster_guid"
                    } else {
                        "battle_guid"
                    },
                    entry.guid,
                ),
                Node::primitive("initiative", number(word(8))),
                Node::primitive("is_bonus", Value::Bool(slot.raw[12] != 0)),
                primitive("combat_skill_id_override", word(16)),
                Node::primitive("is_daze_deferred", Value::Bool(slot.raw[20] == 1)),
            ],
        ));
    }
    let [friendly, hostile] = sides;
    replace(
        &mut battle,
        Node::object(
            "initiative",
            vec![
                Node::object("heroes", friendly),
                Node::object("monsters", hostile),
            ],
        ),
    )?;
    let mut root = Node::object("base_root", vec![battle, Node::object("hero_snapshots", heroes)]);
    let expected = actors.iter()
        .filter(|row| row["monster"]["did_remove_hero_from_party"] == true)
        .map(|row| uint(&row["monster"]["prisoner_hero_roster_guid"]))
        .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
    let mut prisoners = Vec::new();
    if !expected.is_empty() {
        let buff_stride = crate::captor011::STEAM_BUFF_STRIDE;
        if uint(&observed["buff_stride"])? as usize != buff_stride || uint(&observed["dot_stride"])? != 40 {
            return Err("被关押英雄的实机效果记录布局不匹配。".into());
        }
        let mut snapshots = Vec::new();
        let mut remaining = expected;
        for row in array(&observed["detached_heroes"])? {
            let guid = uint(&row["guid"])?;
            if guid == 0 || !remaining.remove(&guid) || row["native_hero"] != true
                || uint(&row["index"])? as usize != snapshots.len()
            {
                return Err("被关押英雄的运行状态与当前队伍不一致。".into());
            }
            let (node, buffs) = hero_node(roster, row, schema, game, &mut passive_trinkets, assumptions, recovery_option, farm_light)?;
            if !buffs.is_empty() {
                virtue_buffs.insert(guid, buffs);
            }
            snapshots.push(node);
            let maximum: crate::steam_qualification::MaximumHp =
                serde_json::from_value(row["maximum_hp_stat"].clone()).map_err(|error| error.to_string())?;
            let bits = |value: &Json| value.as_f64().map(|number| (number as f32).to_bits())
                .ok_or("被关押英雄缺少生命或压力状态。");
            let hex = |field| row[field].as_str().map(str::to_owned).ok_or("被关押英雄缺少运行效果。");
            prisoners.push(crate::captor011::DetachedHero {
                guid, roster_guid: guid, current_hp_bits: bits(&row["actor"]["current_hp"])?,
                max_hp_bits: maximum.stat()?.maximum_bits()?, stress_bits: bits(&row["hero"]["m_Stress"])?,
                mask: uint(&row["actor"]["formation_mask"])?,
                damage_received_percent_bits: row.get("damage_received_percent_bits").map(uint).transpose()?,
                release_death_flag: u8::try_from(uint(&row["release_death_flag"])?).map_err(|error| error.to_string())?,
                resolve_result: uint(&row["hero"]["virtue_hash"])?,
                affliction: uint(&row["hero"]["affliction_hash"])?,
                runtime_buff_stride: buff_stride,
                runtime_buffs_hex: hex("buff_storage_hex")?, runtime_dot_hex: hex("dot_storage_hex")?,
            });
        }
        if !remaining.is_empty() {
            return Err("缺少被关押英雄的运行状态。".into());
        }
        replace(&mut root, Node::object("detached_hero_snapshots", snapshots))?;
    }
    let controlled = if let Some((guid, record)) = controlled {
        let mut definition_source = root.clone();
        let mut row = record.clone();
        row.name = "0".into();
        replace(&mut definition_source, Node::object("hero_snapshots", vec![row]))?;
        Some(crate::live_decision011::ControlledSource {
            guid, party: vec![guid], record,
            battle: tree.document(&definition_source)?,
        })
    } else {
        None
    };
    Ok((tree.document(&root)?, virtue_buffs, passive_trinkets, controlled, prisoners))
}
