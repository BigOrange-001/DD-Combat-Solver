//! Simulation state imported without running the legacy Battle constructor.
//! Every observed primitive and original object tree remains available to the
//! action kernel; no numeric truncation or inferred life/death default.
use crate::{
    native_archive::Archive,
    native_dson::Document,
    native_party,
    native_runtime::RuntimeInput,
    native_schema::{Projection, Schema, Value},
    native_tree::{Node, Tree},
    profile_support::{self, Hero},
};
use dd_data::{
    combat::{Blueprint, GameData},
    content::ContentConfig,
};
use dd_rng_exact::trace::TracedStreams;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, Clone)]
struct NativeDocument {
    document: Document,
    fields: Projection,
}
/// Canonical persistent memory blocks, plus shared export-only templates.
/// Unknown fields and type changes fail explicitly; execution never encodes.
#[derive(Debug, Clone)]
pub struct Properties {
    steam: bool,
    originals: Arc<BTreeMap<String, NativeDocument>>,
    memory: BTreeMap<Arc<str>, crate::memory_state::Document>,
    templates: Arc<BTreeMap<String, Tree>>,
    roster_mirrors: Arc<Vec<crate::roster_mirror::Mirror>>,
}
impl Properties {
    pub(crate) fn insert_live_actor(&mut self, name: &str, actor: Node) -> Result<(), String> {
        if self.memory.contains_key(name) { return Err("duplicate live Actor storage".into()); }
        self.memory.insert(name.into(), crate::memory_state::Document::new(
            Node::object("base_root", vec![actor]),
        ));
        Ok(())
    }

    fn import(
        documents: BTreeMap<String, NativeDocument>,
        mut roster_mirrors: Vec<crate::roster_mirror::Mirror>,
        steam: bool,
    ) -> Result<Self, String> {
        let mut templates = BTreeMap::new();
        let mut memory = BTreeMap::new();
        for (name, source) in &documents {
            if steam && name == "persist.map.json" && (source.document.fields.iter().any(|field|
                field.name_hash != dd_data::dson013::hash(&field.name)
                    || field.object && field.name == "content_list"))
            {
                // Search only mutates battle tile fields. Keep the original
                // map and populate its battle view without an export template.
                let root = Tree::steam_route_map(&source.document, &source.fields)?;
                memory.insert(Arc::from(name.as_str()), crate::memory_state::Document::new(root));
                continue;
            }
            if !source.fields.unknown.is_empty()
                || !source.fields.invalid.is_empty()
                || source.fields.known.len()
                    != source.document.fields.iter().filter(|f| !f.object).count()
                || source.fields.export(&source.document)? != source.document.rebuild()?
            {
                return Err(format!(
                    "无法预测: incomplete native properties in {name}: unknown={:?}, invalid={:?}",
                    source.fields.unknown, source.fields.invalid
                ));
            }
            let tree = Tree::import(&source.document, &source.fields)?;
            memory.insert(Arc::from(name.as_str()), crate::memory_state::Document::new(tree.root.clone()));
            templates.insert(name.clone(), tree);
        }
        for mirror in &mut roster_mirrors {
            mirror.bind_source(
                memory
                    .get(mirror.source_document.as_str())
                    .ok_or("missing mirror source")?
                    .at(&mirror.source_path)?,
            )?;
        }
        Ok(Self {
            steam,
            originals: Arc::new(documents),
            memory,
            templates: Arc::new(templates),
            roster_mirrors: Arc::new(roster_mirrors),
        })
    }
    pub fn value(&self, document: &str, path: &str) -> Result<&Value, String> {
        #[cfg(feature = "timing-profile")]
        let _profile = dd_data::telemetry024c::scope("memory_property_value");
        self.require_current_serialized_view(document, path)?;
        self.memory
            .get(document)
            .ok_or_else(|| format!("无法预测: absent native document {document}"))?
            .at(path)?
            .value()
    }
    /// Borrow from a known parent without allocating a joined path. The full
    /// reader still handles mirrors, missing fields and their diagnostics.
    pub(crate) fn value_under(&self, document: &str, parent: &str, field: &str) -> Result<&Value, String> {
        if self.mirrors_at(document, parent).next().is_none()
            && let Some(doc) = self.memory.get(document)
            && let Ok(node) = doc.at(parent)
            && let Ok(value) = node.at(field).and_then(Node::value)
        {
            return Ok(value);
        }
        self.value(document, &format!("{parent}/{field}"))
    }
    pub(crate) fn float_under(&self, document: &str, parent: &str, field: &str) -> Result<f32, String> {
        match self.value_under(document, parent, field)? {
            Value::Float32 { bits, .. } => Ok(f32::from_bits(*bits)),
            _ => Err(format!("无法预测: non-float property {document}:{parent}/{field}")),
        }
    }
    pub fn set(&mut self, document: &str, path: &str, value: Value) -> Result<(), String> {
        #[cfg(feature = "timing-profile")]
        let _profile = dd_data::telemetry024c::scope("memory_property_set");
        self.require_writable_view(document, path)?;
        let previous = self.value(document, path)?;
        if previous.kind() != value.kind() {
            return Err(format!(
                "无法预测: native property type change at {document}:{path}"
            ));
        }
        if let Value::Float32 {
            bits,
            value: decimal,
        } = &value
        {
            let number = f32::from_bits(*bits);
            if !number.is_finite() || f64::from(number).to_bits() != decimal.to_bits() {
                return Err("无法预测: inconsistent/non-finite native float".into());
            }
        }
        // SaveBattle is embedded identically in the complete Raid and the
        // standalone Battle/Hero document. Keep one logical mutable value.
        let other = match document {
            "battle-heroes" => Some("persist.raid.json"),
            "persist.raid.json" => Some("battle-heroes"),
            _ => None,
        }
        .filter(|_| path.starts_with("/base_root/battle/"));
        if let Some(other) = other && self.value(other, path)? != previous {
            return Err("无法预测: duplicate native Battle property diverged".into());
        }
        // Skip repeated combat resets after validating both views. Archive
        // qualification and campaign option writes use storage identity as
        // an invalidation signal, even if the assigned value is unchanged.
        if self.steam && matches!(document, "battle-heroes" | "persist.raid.json") && previous == &value {
            return Ok(());
        }
        if let Some(other) = other {
            self.set_one(other, path, value.clone())?;
        }
        self.set_one(document, path, value)?;
        Ok(())
    }
    fn set_one(&mut self, document: &str, path: &str, value: Value) -> Result<(), String> {
        self.memory
            .get_mut(document)
            .ok_or("无法预测: native document missing")?
            .at_mut(path)?
            .set(value)
    }
    pub fn children(&self, document: &str, path: &str) -> Result<Vec<String>, String> {
        #[cfg(feature = "timing-profile")]
        let _profile = dd_data::telemetry024c::scope("memory_property_children");
        Ok(self.child_names_source(document, path)?.iter().map(|n| n.name.clone()).collect())
    }
    pub(crate) fn child_nodes(&self, document: &str, path: &str) -> Result<&[Node], String> {
        self.require_current_serialized_view(document, path)?;
        self.child_names_source(document, path)
    }
    pub(crate) fn buff_group(&self, actor: &Actor) -> Result<&Node, String> {
        // The common case needs neither a formatted subpath nor a cloned
        // node. Keep the full diagnostics and mirror checks on slow paths.
        if self.mirrors_at(&actor.document, &actor.actor_path).next().is_none()
            && let Some(doc) = self.memory.get(actor.document.as_str())
            && let Ok(parent) = doc.at(&actor.actor_path)
            && let Ok(group) = parent.at("buff_group")
        {
            return Ok(group);
        }
        let path = format!("{}/buff_group", actor.actor_path);
        self.require_current_serialized_view(&actor.document, &path)?;
        self.memory.get(actor.document.as_str()).ok_or("无法预测: native document missing")?.at(&path)
    }
    pub(crate) fn buff_rows(&self, actor: &Actor) -> Result<&[Node], String> {
        self.buff_group(actor)?.children()
    }
    fn child_names_source(&self, document: &str, path: &str) -> Result<&[Node], String> {
        self.memory
            .get(document)
            .ok_or("无法预测: native document missing")?
            .at(path)?
            .children()
    }
    pub(crate) fn object_block(&self, document: &str, path: &str) -> Option<&Arc<Vec<Node>>> {
        self.require_current_serialized_view(document, path).ok()?;
        match &self.memory.get(document)?.at(path).ok()?.body {
            crate::memory_state::Body::Object(children) => Some(children),
            _ => None,
        }
    }
    pub fn subtree(&self, document: &str, path: &str) -> Result<Node, String> {
        self.require_current_serialized_view(document, path)?;
        Ok(self
            .memory
            .get(document)
            .ok_or("无法预测: native document missing")?
            .at(path)?
            .clone())
    }
    /// Structural edits are explicit and transactional. The caller supplies
    /// typed nodes; absent paths and renamed roots are errors.
    pub fn replace_subtree(
        &mut self,
        document: &str,
        path: &str,
        node: Node,
    ) -> Result<(), String> {
        #[cfg(feature = "timing-profile")]
        let _timing = dd_data::telemetry024c::scope("shadow_replace_subtree");
        self.require_writable_view(document, path)?;
        let count = node.validate(path.trim_matches('/').split('/').count() - 1)?;
        let size = |doc: &str, error| self.memory.get(doc).ok_or("native document missing")?
            .replacement_size(path, &node, count, error);
        let total = size(document, "无法预测: replacement native node name differs")?;
        let other = match document {
            "battle-heroes" => Some("persist.raid.json"),
            "persist.raid.json" => Some("battle-heroes"),
            _ => None,
        }.filter(|_| path.starts_with("/base_root/battle/"));
        if let Some(other) = other {
            let duplicate = size(other, "无法预测: duplicate native subtree missing")?;
            self.memory.get_mut(other).unwrap().install_replacement(path, node.clone(), duplicate);
        }
        self.memory.get_mut(document).unwrap().install_replacement(path, node, total);
        Ok(())
    }
    /// Export boundary only. The executor never calls this codec.
    pub fn export(&self, name: &str) -> Result<Vec<u8>, String> {
        let state = self.export_memory(name)?;
        self.templates
            .get(name)
            .ok_or("无法预测: native template absent")?
            .encode_root(&state.root)
    }
    /// Export-boundary typed values, including derived Roster Hero blobs.
    /// Unlike `value`, this may encode nested saves and is forbidden in execution.
    pub fn export_values(&self, name: &str) -> Result<BTreeMap<String, Value>, String> {
        dd_data::execution004::outside("native property export values")?;
        fn collect(
            node: &Node,
            parent: &str,
            values: &mut BTreeMap<String, Value>,
        ) -> Result<(), String> {
            let path = format!("{parent}/{}", node.name);
            match &node.body {
                crate::memory_state::Body::Primitive(value) => {
                    values.insert(path, value.clone());
                }
                crate::memory_state::Body::Object(children) => {
                    for child in children.iter() {
                        collect(child, &path, values)?;
                    }
                }
            }
            Ok(())
        }
        let state = self.export_memory(name)?;
        let mut values = BTreeMap::new();
        collect(&state.root, "", &mut values)?;
        Ok(values)
    }
    fn export_memory(&self, name: &str) -> Result<crate::memory_state::Document, String> {
        dd_data::execution004::outside("native property export")?;
        let mut state = self
            .memory
            .get(name)
            .ok_or("无法预测: native document absent")?
            .clone();
        for mirror in self
            .roster_mirrors
            .iter()
            .filter(|m| m.target_document == name)
        {
            let source = self.mirror_source(mirror)?;
            if mirror.dirty(source) {
                state
                    .at_mut(&mirror.target_path)?
                    .set(Value::Blob(mirror.encode(source)?))?;
            }
        }
        Ok(state)
    }
    fn mirrors_at<'a>(
        &'a self,
        document: &'a str,
        path: &'a str,
    ) -> impl Iterator<Item = &'a crate::roster_mirror::Mirror> {
        self.roster_mirrors.iter().filter(move |m| {
            m.target_document == document
                && (m.target_path == path
                    || m.target_path
                        .strip_prefix(path)
                        .is_some_and(|s| s.starts_with('/')))
        })
    }
    fn require_current_serialized_view(&self, document: &str, path: &str) -> Result<(), String> {
        for mirror in self.mirrors_at(document, path) {
            let source = self.mirror_source(mirror)?;
            if mirror.dirty(source) {
                return Err("无法预测: Roster serialized mirror changed; use live Hero fields or export boundary".into());
            }
        }
        Ok(())
    }
    fn mirror_source(&self, mirror: &crate::roster_mirror::Mirror) -> Result<&Node, String> {
        // SaveHero indices follow Party order. A fixed index would silently
        // write another Hero into this Roster GUID after skill/push movement.
        let Value::Words(guids) = self
            .memory
            .get("persist.raid.json")
            .ok_or("无法预测: Roster mirror Party absent")?
            .at("/base_root/party/heroes")?
            .value()?
        else {
            return Err("无法预测: Roster mirror Party GUID type".into());
        };
        let indices = guids
            .iter()
            .enumerate()
            .filter(|(_, g)| **g == mirror.hero_guid)
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        if indices.len() != 1 {
            return Err("无法预测: Roster mirror Hero absent/ambiguous in current Party".into());
        }
        self.memory
            .get(mirror.source_document.as_str())
            .ok_or("无法预测: Roster mirror source absent")?
            .at(&format!("/base_root/hero_snapshots/{}", indices[0]))
    }
    fn require_writable_view(&self, document: &str, path: &str) -> Result<(), String> {
        if self.mirrors_at(document, path).next().is_some() {
            return Err(
                "无法预测: Roster serialized mirror is derived from live Hero fields".into(),
            );
        }
        Ok(())
    }
    pub fn coverage(&self) -> BTreeMap<String, (usize, usize)> {
        self.originals
            .iter()
            .map(|(name, source)| {
                (
                    name.clone(),
                    (source.document.fields.len(), source.fields.known.len()),
                )
            })
            .collect()
    }
    pub(crate) fn original_battle_monster_layout(&self, crystal_classes: &[String]) -> Result<Node, String> {
        let tree = self.templates.get("battle-heroes").ok_or("original battle layout absent")?;
        let enemies = tree.at("/base_root/battle/enemies")?;
        let monsters = enemies.children()?.iter().filter_map(|row| {
            if row.at("is_hero").and_then(Node::value) != Ok(&Value::Bool(false)) {
                return None;
            }
            match row.at("data/monster_class").and_then(Node::value) {
                Ok(Value::String(class)) => Some((row, class)),
                _ => None,
            }
        });
        // A wave can be captured after all ordinary enemies have gone.
        // The same native Monster wrapper is then available on a crystal.
        monsters.clone().find(|(_, class)| !class.starts_with("corpse_"))
            .or_else(|| monsters.into_iter().find(|(_, class)| crystal_classes.contains(class)))
            .map(|(row, _)| row.clone())
            .ok_or_else(|| "original ordinary Monster layout absent".into())
    }

    pub fn original(&self, name: &str) -> Result<&Document, String> {
        self.originals
            .get(name)
            .map(|v| &v.document)
            .ok_or_else(|| "无法预测: native document absent".into())
    }
    /// Exact copy-on-write identity, not value hashing or DSON encoding.
    pub(crate) fn same_storage(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.originals, &other.originals)
            && Arc::ptr_eq(&self.roster_mirrors, &other.roster_mirrors)
            && self.memory.len() == other.memory.len()
            && self
                .memory
                .iter()
                .zip(&other.memory)
                .all(|((a, x), (b, y))| a == b && Arc::ptr_eq(&x.root, &y.root))
    }
    pub(crate) fn same_values(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.originals, &other.originals)
            && Arc::ptr_eq(&self.roster_mirrors, &other.roster_mirrors)
            && Arc::ptr_eq(&self.templates, &other.templates)
            && self.memory.len() == other.memory.len()
            && self.memory.iter().zip(&other.memory)
                .all(|((a, x), (b, y))| a == b && x.root.same_values(&y.root))
    }

    pub fn float(&self, document: &str, path: &str) -> Result<f32, String> {
        match self.value(document, path)? {
            Value::Float32 { bits, .. } => Ok(f32::from_bits(*bits)),
            _ => Err(format!("无法预测: non-float property {document}:{path}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Side {
    Heroes,
    Monsters,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ActorKey {
    pub side: Side,
    pub guid: u32,
}
#[derive(Debug, Clone, Serialize)]
pub struct Actor {
    pub key: ActorKey,
    pub class: String,
    pub formation_mask: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) immobilized: Option<bool>,
    /// Actor+489, set by Wildfire and consumed by the combined HP DOT.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) skip_combined_burn: Option<bool>,
    /// Actor+8a2, preventing a second Wildfire request for the same death.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) death_wildfire_spread: Option<bool>,
    /// Actual source paths are kept for all buffs, DOTs, AI and life flags.
    pub document: String,
    pub path: String,
    pub actor_path: String,
    pub hero_skill_rank_override: Option<u32>,
    pub hero: Option<Arc<Hero>>,
    pub definition: Arc<Blueprint>,
}
impl Actor {
    pub(crate) fn is_corpse(&self) -> bool {
        self.definition.mechanics.lifecycle.role == dd_data::lifecycle::EntityRole::Corpse
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueSlot {
    pub actor: Option<ActorKey>,
    pub priority_bits: u32,
    pub is_bonus: u8,
    pub skill_override: u32,
    /// Imported bytes are retained. Shadow-created rows have no native
    /// address/padding witness and use opaque zero storage, never an address.
    pub raw: Vec<u8>,
}
impl QueueSlot {
    // Steam 28385 uses byte 20 for the per-slot flag; the old kernel has
    // padding at the same offset.
    pub(crate) fn daze_deferred(&self) -> bool {
        self.actor.is_some() && self.raw[20] == 1
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Context {
    pub quest_id: String,
    pub quest_map_name: String,
    pub game_mode: String,
    pub dungeon: String,
    pub difficulty: u32,
    pub phase: u32,
    pub round: u32,
    pub cursor: u32,
    pub original_saved_cursor: u32,
    pub torch_bits: u32,
    pub ambush_torch_bits: u32,
    pub saved_dlc_metadata: Arc<[String]>,
    /// Historical arena metadata never enables its data or simulation.
    pub loaded_singleplayer_content: Arc<ContentConfig>,
}
#[derive(Debug, Clone)]
pub struct BattleState {
    // Search's terminal display scope. The strict native/archive path uses None.
    pub(crate) route_loot: Option<bool>,
    pub(crate) avoid_stall_reinforcements: bool,
    pub(crate) loot_rolls: Option<Arc<crate::loot::RollCache>>,
    pub(crate) safe_final_blow: bool,
    pub(crate) route_loot_error: Option<String>,
    pub live_runtime_buffs: BTreeMap<ActorKey, Vec<Node>>,
    pub(crate) clear_on_activation: Arc<crate::conditional_buffs::ClearOnActivation>,
    pub(crate) detached_actors: Vec<Actor>,
    pub district_light011: crate::district_light011::Context,
    pub(crate) town_activity011: crate::town_activity011::Context,
    pub input_context: crate::action_context::InputContext,
    /// Native D1 guards, mutable per simulation. Legacy absence is unknown.
    pub death_stages: Option<crate::death_stages::State>,
    pub properties: Properties,
    pub actors: Arc<Vec<Actor>>,
    pub queue: Vec<QueueSlot>,
    pub party: Arc<native_party::Party>,
    pub context: Context,
    pub rng: TracedStreams,
    pub game_sources: Option<Arc<dd_data::prepared004::Sources>>,
    pub source_runtime: Arc<RuntimeInput>,
    pub source_upgrades: Arc<crate::upgrade_source::Source>,
    pub qualification: Option<Arc<crate::native_qualification::Bound>>,
    pub(crate) steam_qualification: Option<Arc<crate::steam_qualification::Bound>>,
}
fn word(raw: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(raw[at..at + 4].try_into().unwrap())
}
impl BattleState {
    pub(crate) fn set_immobilized(&mut self, key: ActorKey, enabled: bool) -> Result<(), String> {
        let actor = Arc::make_mut(&mut self.actors).iter_mut().chain(&mut self.detached_actors)
            .find(|actor| actor.key == key)
            .ok_or("native immobilization target absent")?;
        actor.immobilized = Some(enabled);
        Ok(())
    }

    pub fn import(
        archive: Archive,
        runtime: RuntimeInput,
        battle: Document,
        upgrades_document: impl Into<crate::upgrade_source::Source>,
        game: &GameData,
    ) -> Result<Self, String> {
        Self::import_with_support(archive, runtime, battle, upgrades_document.into(), game, false, None, None, None)
    }

    pub(crate) fn import_with_support(
        archive: Archive,
        runtime: RuntimeInput,
        battle: Document,
        upgrades_document: crate::upgrade_source::Source,
        game: &GameData,
        live_support: bool,
        controlled: Option<crate::live_decision011::ControlledSource>,
        configured_region: Option<&str>,
        steam: Option<&crate::steam_qualification::Observation>,
    ) -> Result<Self, String> {
        let raid = archive.file("persist.raid.json")?;
        let native_game = archive.file("persist.game.json")?;
        let roster = archive.file("persist.roster.json")?;
        archive.file("persist.map.json")?;
        runtime.check_battle_mode(&battle, controlled.is_some() && live_support)?;
        if runtime.version < 2
            || runtime.parties[0]
                .slots
                .iter()
                .flatten()
                .any(|hero| hero.skill_rank_override != Some(0))
        {
            return Err("无法预测: missing/unverified original Hero skill-rank override".into());
        }
        if raid.document.byte("/base_root/inbattle")? != 1
            || native_game.document.byte("/base_root/inraid")? != 1
        {
            return Err("无法预测: capture is not an active single-player battle".into());
        }
        let game_mode = native_game.document.string("/base_root/game_mode")?;
        let dungeon = raid.document.string("/base_root/raid_instance/dungeon")?;
        let campaign_dungeon=native_game.document.string("/base_root/raiddungeon")?;
        let quest_id=raid.document.string("/base_root/raid_instance/id")?;
        let plot=if campaign_dungeon!=dungeon{raid.document.byte("/base_root/raid_instance/is_plot_quest")?==1}else{false};
        if !(crate::content004::battle_region_bound(&campaign_dungeon,&dungeon,&quest_id,plot)
            || crate::content004::configured_battle_region(&campaign_dungeon, &dungeon, configured_region))
            || game.overlay.config.mode != game_mode
        {
            return Err("无法预测: unsupported campaign/content mode or dungeon mismatch".into());
        }
        let difficulty = raid.document.u32("/base_root/raid_instance/difficulty")?;
        if raid.document.u32("/base_root/ambush_start_torchlight")? != runtime.ambush_torch_bits {
            return Err("无法预测: ambush torch/runtime bits differ".into());
        }
        let party = native_party::Party::import_raid(&raid.document, &runtime, &raid.projection)?;
        let identities = profile_support::roster_identities(&roster.document)?;
        let upgrades = upgrades_document.import()?;
        let heroes = profile_support::heroes_for_observed_party(
            &battle,
            &identities,
            &upgrades,
            game,
            &party.heroes,
            steam,
        )?;
        let mut actors = Vec::new();
        let mut extra_actor = None;
        let mut addresses = BTreeMap::new();
        for (index, (raw, hero)) in runtime.parties[0].slots.iter().zip(heroes).enumerate() {
            let raw = raw.as_ref().ok_or("无法预测: absent friendly Hero")?;
            let key = ActorKey {
                side: Side::Heroes,
                guid: raw.guid,
            };
            let path = format!("/base_root/hero_snapshots/{index}");
            if hero.guid != raw.guid {
                return Err("无法预测: Hero GUID order differs".into());
            }
            addresses.insert(raw.address, key);
            actors.push(Actor {
                key,
                class: hero.class.clone(),
                formation_mask: raw.formation_mask,
                immobilized: None,
                skip_combined_burn: None,
                death_wildfire_spread: None,
                actor_path: format!("{path}/actor"),
                path,
                document: "battle-heroes".into(),
                hero_skill_rank_override: raw.skill_rank_override,
                definition: Arc::new(hero.definition.clone()),
                hero: Some(Arc::new(hero)),
            });
        }
        let enemies = raid.document.children("/base_root/battle/enemies")?;
        if enemies.len() != runtime.parties[1].slots.len() {
            return Err("无法预测: enemy Party/save count differs".into());
        }
        for (index, (field, raw)) in enemies.iter().zip(&runtime.parties[1].slots).enumerate() {
            let raw = raw.as_ref().ok_or("无法预测: absent native enemy actor")?;
            if raw.is_hero && live_support {
                let before = controlled.as_ref().filter(|before| before.guid == raw.guid)
                    .ok_or("controlled Hero support for the live enemy is missing")?;
                if extra_actor.is_some() || field.name != index.to_string()
                    || raid.document.byte(&format!("{}/is_hero", field.path))? != 1
                    || raid.document.u32(&format!("{}/data/roster_guid", field.path))? != raw.guid
                    || raw.skill_rank_override != Some(0)
                {
                    return Err("invalid controlled Hero reference".into());
                }
                let hero = profile_support::heroes_for_party(&before.battle, &identities, &upgrades, game, &before.party)?
                    .into_iter().find(|hero| hero.guid == raw.guid).ok_or("earlier Hero record absent")?;
                let binary = format!("live-controlled-hero-{}", raw.guid);
                let key = ActorKey { side: Side::Monsters, guid: raw.guid };
                addresses.insert(raw.address, key);
                actors.push(Actor { key, class: hero.class.clone(), formation_mask: raw.formation_mask,
                    immobilized: None,
                    skip_combined_burn: None,
                    death_wildfire_spread: None,
                    actor_path: "/base_root/hero/actor".into(), path: "/base_root/hero".into(),
                    document: binary.clone(), hero_skill_rank_override: raw.skill_rank_override,
                    definition: Arc::new(hero.definition.clone()), hero: Some(Arc::new(hero)) });
                extra_actor = Some((binary, before.record.clone()));
                continue;
            }
            if field.name != index.to_string()
                || raid.document.byte(&format!("{}/is_hero", field.path))? != 0
                || raw.is_hero
            {
                return Err("无法预测: unverified enemy Hero/array layout".into());
            }
            let path = format!("{}/data", field.path);
            let class = raid.document.string(&format!("{path}/monster_class"))?;
            if raid.document.u32(&format!("{path}/battle_guid"))? != raw.guid
                || raid.document.u32(&format!("{path}/actor/current_hp"))? != raw.hp.bits
            {
                return Err("无法预测: native enemy identity/HP bits differ".into());
            }
            let key = ActorKey {
                side: Side::Monsters,
                guid: raw.guid,
            };
            addresses.insert(raw.address, key);
            actors.push(Actor {
                key,
                class: class.clone(),
                formation_mask: raw.formation_mask,
                immobilized: None,
                skip_combined_burn: None,
                death_wildfire_spread: None,
                actor_path: format!("{path}/actor"),
                path,
                document: "persist.raid.json".into(),
                hero_skill_rank_override: None,
                hero: None,
                definition: crate::prepared_data::monster(game, &class)?,
            });
        }
        let unique: BTreeSet<_> = actors.iter().map(|v| v.key).collect();
        if unique.len() != actors.len() {
            return Err("无法预测: duplicate native Actor GUID on same side".into());
        }
        let queue = runtime
            .queue
            .iter()
            .map(|slot| {
                Ok(QueueSlot {
                    actor: slot
                        .actor
                        .as_ref()
                        .map(|entry| {
                            addresses
                                .get(&entry.address)
                                .copied()
                                .ok_or("无法预测: queue Actor has no imported state")
                        })
                        .transpose()?,
                    priority_bits: word(&slot.raw, 8),
                    is_bonus: slot.raw[12],
                    skill_override: word(&slot.raw, 16),
                    raw: slot.raw.clone(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let saved_dlc_metadata = native_game
            .document
            .children("/base_root/dlc")?
            .iter()
            .map(|row| native_game.document.string(&format!("{}/name", row.path)))
            .collect::<Result<Vec<_>, _>>()?;
        let context = Context {
            quest_id,
            quest_map_name: raid.document.string("/base_root/raid_instance/map_name")?,
            game_mode,
            dungeon,
            difficulty,
            phase: runtime.phase,
            round: runtime.round,
            cursor: runtime.cursor,
            original_saved_cursor: runtime.serialized_cursor(),
            torch_bits: runtime.torch.bits,
            ambush_torch_bits: runtime.ambush_torch_bits,
            // A fork can move the cursor or change the torch, but the campaign
            // and its content selection are fixed for this entire capture.
            saved_dlc_metadata: saved_dlc_metadata.into(),
            loaded_singleplayer_content: Arc::new(game.overlay.config.clone()),
        };
        let rng = TracedStreams::from_states(BTreeMap::from([
            ("Rules".into(), runtime.rules_seed),
            ("Battle".into(), runtime.battle_seed),
        ]))?;
        let battle_fields = Schema::registered()?.project(&battle);
        let battle_template = Tree::import(&battle, &battle_fields)?;
        let roster_mirrors = if live_support {
            // The live writer provides the current Hero objects directly.
            // The backup Roster supplies identities, without live mirrors.
            vec![]
        } else {
            crate::roster_mirror::import(&archive, &battle_template, &actors)?
        };
        let mut documents = BTreeMap::new();
        for file in archive.files {
            if documents
                .insert(
                    file.name,
                    NativeDocument {
                        document: file.document,
                        fields: file.projection,
                    },
                )
                .is_some()
            {
                return Err("无法预测: duplicate imported document".into());
            }
        }
        documents.insert(
            "battle-heroes".into(),
            NativeDocument {
                document: battle,
                fields: battle_fields,
            },
        );
        let mut properties = Properties::import(documents, roster_mirrors, steam.is_some())?;
        if let Some((name, actor)) = extra_actor {
            properties.insert_live_actor(&name, actor)?;
        }
        Ok(Self {
            route_loot: None,
            avoid_stall_reinforcements: false,
            route_loot_error: None,
            loot_rolls: None,
            safe_final_blow: false,
            live_runtime_buffs: BTreeMap::new(),
            clear_on_activation: Arc::default(),
            detached_actors: Vec::new(),
            input_context: Default::default(),
            district_light011: Default::default(),
            town_activity011: Default::default(),
            properties,
            actors: Arc::new(actors),
            queue,
            party: Arc::new(party),
            context,
            rng,
            game_sources: game.overlay.frozen004.clone(),
            source_runtime: Arc::new(runtime),
            source_upgrades: Arc::new(upgrades_document),
            qualification: None,
            steam_qualification: None,
            death_stages: None,
        })
    }
    pub fn current_actor(&self) -> Result<&Actor, String> {
        let key = self
            .queue
            .get(self.context.cursor as usize)
            .and_then(|v| v.actor)
            .ok_or("无法预测: no current native queue actor")?;
        self.actors
            .iter()
            .find(|actor| actor.key == key)
            .ok_or_else(|| "无法预测: current actor has no state".into())
    }
    pub fn hp(&self, key: ActorKey) -> Result<f32, String> {
        let actor = self
            .actors
            .iter()
            .chain(self.detached_actors.iter())
            .find(|a| a.key == key)
            .ok_or("无法预测: unknown Actor")?;
        self.properties
            .float_under(&actor.document, &actor.actor_path, "current_hp")
    }
}

#[cfg(test)]
mod property_fork_tests {
    use super::*;

    const BATTLE: &str = "battle-heroes";
    const RAID: &str = "persist.raid.json";
    const HP: &str = "/base_root/battle/current_hp";

    fn hp(number: f32) -> Value {
        Value::Float32 { bits: number.to_bits(), value: f64::from(number) }
    }

    fn properties(steam: bool) -> Properties {
        let mut properties = Properties::import(BTreeMap::new(), Vec::new(), steam).unwrap();
        for doc in [BATTLE, RAID] {
            let battle = Node::object("battle", vec![Node::primitive("current_hp", hp(0.0))]);
            properties.memory.insert(doc.into(),
                crate::memory_state::Document::new(Node::object("base_root", vec![battle])));
        }
        properties
    }

    #[test]
    fn steam_resets_keep_storage_but_still_validate_both_views_and_float_bits() {
        let original = properties(true);
        let mut fork = original.clone();
        fork.set(BATTLE, HP, hp(0.0)).unwrap();
        assert!(fork.same_storage(&original));
        assert!(fork.set(RAID, HP, Value::Int32(0)).is_err());
        assert!(fork.set(RAID, HP, Value::Float32 { bits: 0, value: -0.0 }).is_err());
        fork.set(RAID, HP, hp(-0.0)).unwrap();
        assert!(!fork.same_storage(&original));
        for doc in [BATTLE, RAID] {
            assert_eq!(fork.value(doc, HP).unwrap(), &hp(-0.0));
            assert_eq!(original.value(doc, HP).unwrap(), &hp(0.0));
        }
        fork.set_one(RAID, HP, hp(1.0)).unwrap();
        assert!(fork.set(BATTLE, HP, hp(-0.0)).is_err());
        assert_eq!(fork.value(RAID, HP).unwrap(), &hp(1.0));
    }

    #[test]
    fn archive_writes_invalidate_qualification_even_for_the_same_value() {
        let original = properties(false);
        let mut fork = original.clone();
        fork.set(RAID, HP, hp(0.0)).unwrap();
        assert!(!fork.same_storage(&original));
        assert!(fork.same_values(&original));
    }
}
