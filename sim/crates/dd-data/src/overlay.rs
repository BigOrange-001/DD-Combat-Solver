//! Layer inventory is metadata-only outside combat. Explicit collision audits
//! compare bytes without parsing non-combat data or selecting a winning layer.
use crate::{
    combat::Result,
    content::{ContentConfig, PACKAGES},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct Layer {
    pub id: String,
    pub package: String,
    pub root: PathBuf,
    pub mode: bool,
    pub folder_override: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModLayer {
    pub root: PathBuf,
    pub files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Overlay {
    pub(crate) cache024c: std::sync::Arc<crate::cache024c::Cache>,
    pub frozen004: Option<std::sync::Arc<crate::prepared004::Sources>>,
    pub config: ContentConfig,
    pub is_new_game_plus: bool,
    pub layers: Vec<Layer>,
    pub mod_layers: Vec<ModLayer>,
    pub estimate_unmodeled: bool,
    pub steam_28385: bool,
    /// All relative paths and sources, including ignored extensions and files
    /// shadowed by a mode. Inventory does not read file contents.
    pub paths: BTreeMap<String, Vec<usize>>,
    pub unknown_extensions: BTreeMap<String, usize>,
}
pub fn combat_inventory_path(path: &str) -> bool {
    (path.starts_with("inventory/") || inventory_dlc_root(path).is_some())
        && !path.contains("..") && !path.contains('\\')
        && [".inventory.items.darkest", ".inventory.system_configs.darkest", ".inventory.extra_stack_limits.darkest"]
            .iter().any(|suffix| path.ends_with(suffix))
}

fn inventory_dlc_root(path: &str) -> Option<&str> {
    let (root, _) = path.split_once("/inventory/")?;
    PACKAGES.iter().any(|(_, roots)| roots.contains(&root) && !root.is_empty()).then_some(root)
}

pub fn prediction_source_path(path: &str) -> bool {
    combat_path(path) || combat_inventory_path(path) || plot_quest_path(path)
        || crate::initial013::source_path(path)
        || matches!(path, "campaign/roster/roster.variables.json" | "campaign/quest/quest.types.json")
        || (path.starts_with("campaign/town/districts/") && path.ends_with(".json"))
}

pub fn combat_path(path: &str) -> bool {
    (path.starts_with("trinkets/")
        && (path.ends_with(".entries.trinkets.json") || path.ends_with(".sets.trinkets.json")))
        || (path.starts_with("shared/quirk/")
            && (path.ends_with("quirk_library.json") || path.ends_with("quirk_act_outs.json")))
        || (path.starts_with("inventory/")
            && (path.ends_with(".supply.inventory.items.darkest")
                || path.ends_with(".estate.inventory.items.darkest")))
        || (path.starts_with("effects/") && path.ends_with(".effects.darkest"))
        || (path.starts_with("shared/buffs/") && path.ends_with(".json"))
        || (path.starts_with("dungeons/")
            && (path.ends_with(".mash.darkest") || path.ends_with(".wavemash.darkest")))
        || (path.starts_with("raid/flashback/") && path.ends_with(".flashbacks.json"))
        || (path.starts_with("raid/actor_dot/") && path.ends_with(".actor_dot.json"))
        || (path.starts_with("raid/ai/") && path.ends_with(".monster_brains.json"))
        || (path.starts_with("campaign/quest/") && path.ends_with(".quest.modifiers.json"))
        || (path.starts_with("shared/trait/") && path.ends_with(".trait_library.json"))
        || path == "shared/trait/trait_library.json"
        || ((path.starts_with("heroes/") || path.starts_with("monsters/"))
            && path.ends_with(".info.darkest"))
        // A class art file can register a Riposte skill without an info record.
        || path.strip_prefix("heroes/").and_then(|path| path.split_once('/'))
            .is_some_and(|(class, file)| file.strip_suffix(".art.darkest") == Some(class))
        // Feeding changes the serialized Monster idle animation.
        || matches!(path,
            "monsters/viscount/viscount_A/viscount_A.art.darkest" |
            "monsters/viscount/viscount_B/viscount_B.art.darkest" |
            "monsters/viscount/viscount_C/viscount_C.art.darkest")
        || (path.starts_with("heroes/") && path.ends_with(".override.darkest"))
        || matches!(path, "shared/rules.json" | "scripts/raid_settings.json")
        || path.strip_prefix("shared/").is_some_and(|name|
            !name.contains('/') && name.ends_with(".rules.json"))
}
/// Plot definitions are loaded from the base library and enabled DLC libraries.
pub fn plot_quest_path(path: &str) -> bool {
    path.starts_with("campaign/quest/")
        && (path.ends_with(".quest.plot_quests.json")
            || path == "campaign/quest/quest.plot_quests.json")
}
impl Overlay {
    pub fn json(&self, relative: &str) -> Result<std::sync::Arc<Value>> {
        if relative == "shared/rules.json" && self.steam_28385 && !self.mod_layers.is_empty() {
            let files = if self.frozen004.is_some() {
                Vec::new()
            } else {
                self.combat_files("shared/", "rules.json")
            };
            return self.cached("json:steam-layered-rules", &files, || self.steam_rules(relative));
        }
        self.cached(&format!("json:{relative}"), &[relative.into()], || {
            serde_json::from_slice(&self.read(relative)?).map_err(|e| e.to_string())
        })
    }
    fn steam_rules(&self, base: &str) -> Result<Value> {
        let mut stock = self.sources(base).into_iter()
            .filter(|&layer| !self.layers[layer].id.starts_with("mod:"));
        let layer = stock.next().ok_or_else(|| format!("missing stock {base}"))?;
        if stock.next().is_some() {
            return Err(format!("unresolved same-path conflict {base}"));
        }
        let mut root: Value = serde_json::from_slice(&self.read_combat_source(base, layer)?)
            .map_err(|e| e.to_string())?;
        let rules = root.as_object_mut().ok_or("global rules must be an object")?;
        let mut patches = Vec::new();
        for path in self.combat_files("shared/", "rules.json") {
            if path != base && base != "shared/rules.json" { continue; }
            for layer in self.sources(&path) {
                if self.layers[layer].id.starts_with("mod:") {
                    patches.push((layer, path.clone()));
                }
            }
        }
        patches.sort_by_cached_key(|(layer, path)| (*layer, path.to_ascii_lowercase()));
        for (layer, path) in patches {
            let bytes = self.read_combat_source(&path, layer)?;
            let patch: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}"))?;
            // Missing keys retain their prior value. An explicit empty table clears it.
            let entries = patch.as_object().ok_or_else(|| format!("{path}: expected rule map"))?;
            for (key, value) in entries {
                rules.insert(key.clone(), value.clone());
            }
        }
        Ok(root)
    }
    pub fn load(root: &Path, config: ContentConfig) -> Result<Self> {
        config.validate_root(root)?;
        let config = config.normalized()?;
        let mut layers = vec![Layer {
            id: "base".into(),
            package: "base".into(),
            root: root.into(),
            mode: false,
            folder_override: false,
        }];
        for id in config.packages.iter().filter(|id| *id != "base") {
            for (index, path) in PACKAGES
                .iter()
                .find(|(p, _)| *p == id)
                .unwrap()
                .1
                .iter()
                .enumerate()
            {
                layers.push(Layer {
                    id: format!("package:{id}:{index}"),
                    package: id.clone(),
                    root: root.join(path),
                    mode: false,
                    folder_override: false,
                });
            }
        }
        let packages = layers.clone();
        let mut is_new_game_plus = false;
        let mode_root = if config.mode == "bloodmoon" {
            root.join("dlc/580100_crimson_court/features/crimson_court/modes/bloodmoon")
        } else {
            root.join("modes").join(&config.mode)
        };
        // The packaged fixture intentionally has no interface-only modes/base.
        if config.mode != "base" || mode_root.exists() {
            let settings: Value = serde_json::from_slice(
                &crate::telemetry024c::read(mode_root.join("mode_settings.json"))
                    .map_err(|e| format!("missing mode settings {}: {e}", mode_root.display()))?,
            )
            .map_err(|e| format!("mode settings: {e}"))?;
            is_new_game_plus = settings["mode_settings"]
                .get("is_new_game_plus")
                .map(|v| v.as_bool().ok_or("invalid is_new_game_plus mode flag"))
                .transpose()?
                .unwrap_or(false);
            let folder_override = settings["mode_settings"]["folder_override"]
                .as_bool()
                .ok_or("mode settings missing folder_override")?;
            let replacement = settings["mode_settings"]
                .get("replaces_default_mode")
                .map(|v| v.as_str().ok_or("invalid replaces_default_mode value"))
                .transpose()?;
            if (config.mode == "bloodmoon" && replacement != Some("new_game_plus"))
                || (config.mode != "bloodmoon" && replacement.is_some())
            {
                return Err("unsupported mode replacement declaration".into());
            }
            layers.push(Layer {
                id: format!("mode:{}", config.mode),
                package: "base".into(),
                root: mode_root.clone(),
                mode: true,
                folder_override,
            });
        }
        for package in packages.iter().filter(|p| p.package != "base") {
            let path = package.root.join("modes").join(&config.mode);
            if path.is_dir() && path != mode_root {
                let settings_path = path.join("mode_settings.json");
                let folder_override = if settings_path.is_file() {
                    let settings: Value = serde_json::from_slice(
                        &crate::telemetry024c::read(&settings_path).map_err(|e| e.to_string())?,
                    )
                    .map_err(|e| e.to_string())?;
                    if settings["mode_settings"]
                        .get("replaces_default_mode")
                        .is_some()
                    {
                        return Err("unsupported package mode replacement declaration".into());
                    }
                    settings["mode_settings"]["folder_override"]
                        .as_bool()
                        .ok_or("package mode settings missing folder_override")?
                } else {
                    true
                };
                layers.push(Layer {
                    id: format!("{}:mode:{}", package.id, config.mode),
                    package: package.package.clone(),
                    root: path,
                    mode: true,
                    folder_override,
                });
            }
        }
        let mut overlay = Self {
            cache024c: Default::default(),
            frozen004: None,
            is_new_game_plus,
            config,
            layers,
            mod_layers: Vec::new(),
            estimate_unmodeled: false,
            steam_28385: false,
            paths: BTreeMap::new(),
            unknown_extensions: BTreeMap::new(),
        };
        for index in 0..overlay.layers.len() {
            let root = overlay.layers[index].root.clone();
            overlay.scan(index, &root, &root)?;
        }
        Ok(overlay)
    }
    pub fn mount_mods(&mut self, mods: &[ModLayer]) -> Result<()> {
        if self.frozen004.is_some() || !self.mod_layers.is_empty() {
            return Err("combat sources already mounted".into());
        }
        let stock_layers = self.layers.len();
        for entry in mods {
            let index = self.layers.len();
            let id = format!("mod:{index}");
            self.layers.push(Layer {
                id: id.clone(), package: id, root: entry.root.clone(),
                mode: false, folder_override: false,
            });
            for path in &entry.files {
                if !prediction_source_path(path)
                    || !Path::new(path).components().all(|c| matches!(c, std::path::Component::Normal(_))) {
                    return Err(format!("invalid combat mod path {path}"));
                }
                if combat_inventory_path(path)
                    && let Some(root) = inventory_dlc_root(path)
                    && !self.layers[..stock_layers].iter().any(|layer| {
                        layer.root == self.layers[0].root.join(root)
                    })
                {
                    continue;
                }
                // Effect files are enumerated as a library. Keep every provider in the
                // frozen generation, even when a patch uses the same relative path.
                if path.starts_with("effects/") && path.ends_with(".effects.darkest")
                    || path == "shared/rules.json"
                    || path.starts_with("shared/") && path.ends_with(".rules.json") {
                    let sources = self.paths.entry(path.clone()).or_default();
                    if sources.last() != Some(&index) { sources.push(index); }
                } else {
                    self.paths.insert(path.clone(), vec![index]);
                }
            }
        }
        self.mod_layers = mods.to_vec();
        Ok(())
    }

    /// 017 adds the shared Courtyard CSV scope that lives above its feature directory.
    /// This is a separate enabled-content view: legacy combat/map/town inventories stay frozen.
    pub fn campaign_view(&self) -> Result<Self> {
        let mut view = self.clone();
        if !self.config.packages.iter().any(|p| p == "crimson_court") {
            return Ok(view);
        }
        if self
            .layers
            .iter()
            .any(|l| l.id == "package:crimson_court:shared017")
        {
            return Ok(view);
        }
        let root = self
            .layers
            .first()
            .ok_or("missing content base layer")?
            .root
            .join("dlc/580100_crimson_court");
        let index = view.layers.len();
        view.layers.push(Layer {
            id: "package:crimson_court:shared017".into(),
            package: "crimson_court".into(),
            root: root.clone(),
            mode: false,
            folder_override: false,
        });
        view.scan(index, &root, &root.join("curios"))?;
        let mode = root.join("modes").join(&self.config.mode);
        if mode.join("curios").is_dir() {
            let settings = mode.join("mode_settings.json");
            let folder_override = if settings.is_file() {
                let raw: Value = serde_json::from_slice(
                    &crate::telemetry024c::read(&settings).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
                if raw["mode_settings"].get("replaces_default_mode").is_some() {
                    return Err("unsupported shared-scope mode replacement".into());
                }
                raw["mode_settings"]["folder_override"]
                    .as_bool()
                    .ok_or("shared-scope mode missing folder_override")?
            } else {
                true
            };
            let index = view.layers.len();
            view.layers.push(Layer {
                id: format!("package:crimson_court:shared017:mode:{}", self.config.mode),
                package: "crimson_court".into(),
                root: mode.clone(),
                mode: true,
                folder_override,
            });
            view.scan(index, &mode, &mode.join("curios"))?;
        }
        Ok(view)
    }
    fn scan(&mut self, layer: usize, root: &Path, path: &Path) -> Result<()> {
        let mut entries = std::fs::read_dir(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            if path == root
                && ["dlc", "modes", "mods", "features"]
                    .iter()
                    .any(|name| entry.file_name() == *name)
            {
                continue;
            }
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_symlink() {
                return Err(format!("refusing linked content {}", p.display()));
            }
            if kind.is_dir() {
                self.scan(layer, root, &p)?;
            } else if kind.is_file() {
                let relative = p
                    .strip_prefix(root)
                    .map_err(|e| e.to_string())?
                    .to_str()
                    .ok_or("non-UTF8 data path")?
                    .replace('\\', "/");
                self.paths.entry(relative).or_default().push(layer);
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("<none>");
                if !["darkest", "json", "csv"].contains(&ext) {
                    *self.unknown_extensions.entry(ext.into()).or_default() += 1;
                }
            }
        }
        Ok(())
    }
    /// Zero for stock/DLC, positive in enabled mod priority order.
    pub(crate) fn mod_priority(&self, path: &str) -> usize {
        if self.mod_layers.is_empty() { return 0; }
        self.paths.get(path).and_then(|rows| rows.last())
            .and_then(|&i| self.layers[i].id.strip_prefix("mod:"))
            .and_then(|value| value.parse::<usize>().ok()).unwrap_or(0)
    }
    pub fn sources(&self, relative: &str) -> Vec<usize> {
        let all = self.paths.get(relative).map(Vec::as_slice).unwrap_or(&[]);
        all.iter()
            .copied()
            .filter(|index| {
                let layer = &self.layers[*index];
                layer.mode
                    || !all.iter().any(|i| {
                        let mode = &self.layers[*i];
                        mode.mode && mode.folder_override && mode.package == layer.package
                    })
            })
            .collect()
    }
    pub fn read(&self, relative: &str) -> Result<Vec<u8>> {
        let mut versions = self.read_versions(relative)?;
        if versions.len() != 1 {
            return Err(format!("unresolved same-path conflict {relative}"));
        }
        Ok(versions.remove(0))
    }
    /// Libraries merge these versions by logical ID; scalar files require read().
    pub fn read_versions(&self, relative: &str) -> Result<Vec<Vec<u8>>> {
        if !combat_path(relative) {
            return Err(format!("outside combat read scope: {relative}"));
        }
        self.read_active_versions(relative)
    }
    /// A shadow reader may need native file enumeration order rather than
    /// the legacy ID merge order. Keep the same combat and active-layer gate.
    pub fn read_combat_source(&self, relative: &str, layer: usize) -> Result<Vec<u8>> {
        if !combat_path(relative) || !self.sources(relative).contains(&layer) {
            return Err("outside enabled combat source".into());
        }
        self.read_source004(relative, layer)
            .map_err(|e| e.to_string())
    }
    /// Stage 013: explicit original templates/libraries, never player save paths.
    pub fn read_initial_versions(&self, relative: &str) -> Result<Vec<Vec<u8>>> {
        if !crate::initial013::source_path(relative) {
            return Err(format!("outside initial-level read scope: {relative}"));
        }
        self.read_active_versions(relative)
    }
    pub(crate) fn combat_inventory_sources(&self, suffix: &str) -> Vec<(&str, usize, usize)> {
        let mut sources = Vec::new();
        for path in self.paths.keys().filter(|path| combat_inventory_path(path) && path.ends_with(suffix)) {
            let priority = self.mod_priority(path);
            for layer in self.sources(path) {
                if priority == 0
                    && let Ok(root) = self.layers[layer].root.strip_prefix(&self.layers[0].root)
                    && !root.as_os_str().is_empty()
                    && self.mod_priority(&root.join(path).to_string_lossy().replace('\\', "/")) > 0
                {
                    // DLC sources are indexed under their package-local path.
                    // A mod can replace the full game-relative file.
                    continue;
                }
                sources.push((path.as_str(), layer, priority));
            }
        }
        sources.sort_by_key(|&(_, _, priority)| std::cmp::Reverse(priority));
        sources
    }
    /// Exact definitions for shadow quest-goal listeners, separate from the
    /// combat/opening readers and from arbitrary player save paths.
    pub fn read_shadow_quest_goals(&self) -> Result<Vec<Vec<u8>>> {
        self.read_active_versions("campaign/quest/quest.types.json")
    }
    pub fn read_initial_source(&self, relative: &str, layer: usize) -> Result<Vec<u8>> {
        if !crate::initial013::source_path(relative) || !self.sources(relative).contains(&layer) {
            return Err("source is outside enabled initial layers".into());
        }
        self.read_source004(relative, layer)
            .map_err(|e| e.to_string())
    }
    pub fn read_initial(&self, relative: &str) -> Result<Vec<u8>> {
        let mut versions = self.read_initial_versions(relative)?;
        if versions.len() != 1 {
            return Err(format!("unresolved same-path conflict {relative}"));
        }
        Ok(versions.remove(0))
    }
    pub fn read_map_versions(&self, relative: &str) -> Result<Vec<Vec<u8>>> {
        if !crate::maps014::source_path(relative) {
            return Err(format!("outside map read scope: {relative}"));
        }
        self.read_active_versions(relative)
    }
    pub fn read_map(&self, relative: &str) -> Result<Vec<u8>> {
        let mut v = self.read_map_versions(relative)?;
        if v.len() != 1 {
            return Err(format!("unresolved same-path map conflict {relative}"));
        }
        Ok(v.remove(0))
    }
    pub fn read_map_source(&self, relative: &str, index: usize) -> Result<Vec<u8>> {
        if !crate::maps014::source_path(relative) || !self.sources(relative).contains(&index) {
            return Err("outside enabled map source".into());
        }
        self.read_source004(relative, index)
            .map_err(|e| e.to_string())
    }
    pub fn read_opening_versions(&self, relative: &str) -> Result<Vec<Vec<u8>>> {
        if !crate::opening015::source_path(relative) {
            return Err(format!("outside opening read scope: {relative}"));
        }
        self.read_active_versions(relative)
    }
    pub fn read_opening(&self, relative: &str) -> Result<Vec<u8>> {
        let mut v = self.read_opening_versions(relative)?;
        if v.len() != 1 {
            return Err(format!("unresolved opening same-path conflict {relative}"));
        }
        Ok(v.remove(0))
    }
    pub fn read_town_versions(&self, relative: &str) -> Result<Vec<Vec<u8>>> {
        if !crate::town016::source_path(relative) {
            return Err(format!("outside town read scope: {relative}"));
        }
        self.read_active_versions(relative)
    }
    pub fn read_town(&self, relative: &str) -> Result<Vec<u8>> {
        let mut v = self.read_town_versions(relative)?;
        if v.len() != 1 {
            return Err(format!("unresolved town same-path conflict {relative}"));
        }
        Ok(v.remove(0))
    }
    /// Strictly scoped additional campaign inputs owned by task 019.
    pub fn read_content019(&self, relative: &str) -> Result<Vec<u8>> {
        if relative != "shared/com.rules.json"
            && !(relative.starts_with("campaign/provision/")
                && relative.ends_with(".json")
                && !relative.contains(".."))
        {
            return Err("outside content019 read scope".into());
        }
        if relative == "shared/com.rules.json"
            && !self.config.packages.iter().any(|p| p == "color_of_madness")
        {
            return Err("content019 CoM input requires enabled color_of_madness".into());
        }
        if relative == "shared/com.rules.json" && self.steam_28385 && !self.mod_layers.is_empty() {
            return serde_json::to_vec(&self.steam_rules(relative)?).map_err(|e| e.to_string());
        }
        let mut versions = self.read_active_versions(relative)?;
        if versions.len() != 1 {
            return Err(format!(
                "unresolved content019 same-path conflict {relative}"
            ));
        }
        Ok(versions.remove(0))
    }
    /// Task 023 reads only the selected quirk behaviour tables. Old profiles
    /// neither parse them nor change their source fingerprints.
    pub fn read_quirk_actouts023(&self, relative: &str) -> Result<Vec<Vec<u8>>> {
        if !crate::mechanisms023::enabled(&self.config, crate::mechanisms023::FIXES)
            || !relative.starts_with("shared/quirk/")
            || !relative.ends_with("quirk_act_outs.json")
            || relative.contains("..")
        {
            return Err("outside task 023 quirk behaviour scope".into());
        }
        self.read_active_versions(relative)
    }
    /// The 018 owner adds only this previously unconsumed roster setting.
    pub fn read_automation018(&self, relative: &str) -> Result<Vec<u8>> {
        if relative != "campaign/roster/roster.settings.json" {
            return Err("outside automation018 read scope".into());
        }
        let mut versions = self.read_active_versions(relative)?;
        if versions.len() != 1 {
            return Err(format!(
                "unresolved automation018 same-path conflict {relative}"
            ));
        }
        Ok(versions.remove(0))
    }
    pub fn read_campaign_versions(&self, relative: &str) -> Result<Vec<Vec<u8>>> {
        if !crate::campaign017::source_path(relative) {
            return Err(format!("outside campaign read scope: {relative}"));
        }
        self.read_active_versions(relative)
    }
    pub fn read_campaign_source(&self, relative: &str, layer: usize) -> Result<Vec<u8>> {
        if !crate::campaign017::source_path(relative) || !self.sources(relative).contains(&layer) {
            return Err("outside selected campaign source".into());
        }
        self.read_source004(relative, layer)
            .map_err(|e| e.to_string())
    }
    fn read_active_versions(&self, relative: &str) -> Result<Vec<Vec<u8>>> {
        let sources = self.sources(relative);
        let mut bytes = vec![];
        for index in sources {
            let path = self.layers[index].root.join(relative);
            let next = self
                .read_source004(relative, index)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if !bytes.contains(&next) {
                bytes.push(next);
            }
        }
        if bytes.is_empty() {
            return Err(format!("missing content file {relative}"));
        }
        Ok(bytes)
    }
    pub fn combat_files(&self, prefix: &str, suffix: &str) -> Vec<String> {
        self.paths
            .keys()
            .filter(|p| p.starts_with(prefix) && p.ends_with(suffix) && combat_path(p))
            .cloned()
            .collect()
    }
    /// Metadata only, including paths whose active sources may be identical.
    pub fn collisions(&self) -> Vec<(&str, Vec<usize>)> {
        self.paths
            .keys()
            .filter(|p| {
                Path::new(p)
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| ["darkest", "json", "csv"].contains(&ext))
            })
            .filter_map(|path| {
                let sources = self.sources(path);
                (sources.len() > 1).then_some((path.as_str(), sources))
            })
            .collect()
    }
    /// Audit only: group active sources by exact bytes, retaining every source.
    /// Non-combat bytes never escape this function for business parsing. Normal
    /// loading does not call it; only indexed text collisions are eligible.
    pub fn collision_content_groups(&self, relative: &str) -> Result<Vec<Vec<usize>>> {
        let sources = self
            .collisions()
            .into_iter()
            .find_map(|(path, sources)| (path == relative).then_some(sources))
            .ok_or_else(|| format!("not an indexed text collision: {relative}"))?;
        let mut groups: Vec<(Vec<u8>, Vec<usize>)> = vec![];
        for index in sources {
            let path = self.layers[index].root.join(relative);
            let bytes = crate::telemetry024c::read(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if let Some((_, members)) = groups.iter_mut().find(|(old, _)| *old == bytes) {
                members.push(index);
            } else {
                groups.push((bytes, vec![index]));
            }
        }
        Ok(groups.into_iter().map(|(_, sources)| sources).collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) struct Mini(pub PathBuf);
    impl Mini {
        pub(crate) fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dd-sim-content-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        pub(crate) fn put(&self, relative: &str, text: &str) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }
    impl Drop for Mini {
        fn drop(&mut self) {
            assert_eq!(self.0.parent(), Some(std::env::temp_dir().as_path()));
            assert!(
                self.0
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("dd-sim-content-")
            );
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn inventory_mods_resolve_by_file_and_item_identity() {
        let stock = Mini::new();
        let lower = Mini::new();
        let higher = Mini::new();
        let stock_file = "inventory/base.inventory.items.darkest";
        let lower_file = "inventory/changes.inventory.items.darkest";
        let higher_file = "inventory/override.inventory.items.darkest";
        let dlc_file = "dlc/702540_shieldbreaker/inventory/dlc.inventory.items.darkest";
        stock.put(stock_file, "inventory_item: .type provision .id \"\" .base_stack_limit 12");
        stock.put(dlc_file, concat!(
            "inventory_item: .type estate .id prize .base_stack_limit 4\n",
            "inventory_item: .type estate .id removed .base_stack_limit 1",
        ));
        lower.put(lower_file, concat!(
            "inventory_item: .type provision .id \"\" .base_stack_limit 999\n",
            "inventory_item: .type gem .id prize .base_stack_limit 10",
        ));
        higher.put(higher_file, "inventory_item: .type provision .id \"\" .base_stack_limit 10000");
        higher.put(dlc_file, "inventory_item: .type estate .id prize .base_stack_limit 7");
        let mods = [
            ModLayer { root: lower.0.clone(), files: vec![lower_file.into()] },
            ModLayer { root: higher.0.clone(), files: vec![higher_file.into(), dlc_file.into()] },
        ];

        let limits = |mut overlay: Overlay| {
            overlay.mount_mods(&mods).unwrap();
            overlay.freeze004().unwrap();
            crate::library::inventory_records(&overlay, ".inventory.items.darkest", "inventory_item")
                .unwrap().into_iter().map(|row| {
                    let field = |name| crate::combat::text(&row, name).unwrap().to_owned();
                    (field("type"), field("id"), field("base_stack_limit"))
                }).collect::<Vec<_>>()
        };
        let config = ContentConfig::fixture();
        let expected = |kind: &str, id: &str, limit: &str| (kind.to_owned(), id.to_owned(), limit.to_owned());
        assert_eq!(
            limits(Overlay::load(&stock.0, config.clone()).unwrap()),
            [expected("provision", "", "10000"), expected("gem", "prize", "10")],
        );
        let mut config = config;
        config.packages.push("shieldbreaker".into());
        assert_eq!(
            limits(Overlay::load(&stock.0, config).unwrap()),
            [
                expected("estate", "prize", "7"),
                expected("provision", "", "10000"),
                expected("gem", "prize", "10"),
            ],
        );
    }

    #[test]
    fn mode_replaces_whole_files_and_package_modes_only_match_selected_mode() {
        let mini = Mini::new();
        mini.put("shared/rules.json", "base");
        mini.put(
            "modes/radiant/mode_settings.json",
            r#"{"mode_settings":{"folder_override":true}}"#,
        );
        mini.put("modes/radiant/shared/rules.json", "radiant");
        let prefix = "dlc/702540_shieldbreaker";
        mini.put(&format!("{prefix}/heroes/x/x.info.darkest"), "package");
        mini.put(
            &format!("{prefix}/modes/radiant/heroes/x/x.info.darkest"),
            "mode-package",
        );
        mini.put(
            &format!("{prefix}/modes/bloodmoon/heroes/x/x.info.darkest"),
            "wrong-mode",
        );
        let mut c = ContentConfig::fixture();
        c.packages.push("shieldbreaker".into());
        c.mode = "radiant".into();
        let o = Overlay::load(&mini.0, c.clone()).unwrap();
        assert_eq!(o.read("shared/rules.json").unwrap(), b"radiant");
        assert_eq!(o.paths["shared/rules.json"].len(), 2);
        assert_eq!(o.read("heroes/x/x.info.darkest").unwrap(), b"mode-package");
        c.mode = "base".into();
        let o = Overlay::load(&mini.0, c).unwrap();
        assert_eq!(o.read("heroes/x/x.info.darkest").unwrap(), b"package");
    }
    #[test]
    fn bloodmoon_is_a_replacement_and_not_an_extra_new_game_plus_layer() {
        let mini = Mini::new();
        mini.put("shared/rules.json", "base");
        mini.put("modes/new_game_plus/shared/rules.json", "must-not-load");
        let prefix = "dlc/580100_crimson_court/features/crimson_court/modes/bloodmoon";
        mini.put(
            &format!("{prefix}/mode_settings.json"),
            r#"{"mode_settings":{"folder_override":true,"replaces_default_mode":"new_game_plus"}}"#,
        );
        mini.put(&format!("{prefix}/shared/rules.json"), "bloodmoon");
        mini.put(&format!("{prefix}/.private.0"), "ignored");
        let mut c = ContentConfig::fixture();
        c.packages.push("crimson_court".into());
        c.mode = "bloodmoon".into();
        let o = Overlay::load(&mini.0, c).unwrap();
        assert_eq!(o.read("shared/rules.json").unwrap(), b"bloodmoon");
        assert_eq!(o.layers.iter().filter(|l| l.mode).count(), 1);
        assert_eq!(o.unknown_extensions["0"], 1);
        assert_eq!(o.sources(".private.0").len(), 1);
    }
    #[test]
    fn collisions_are_lazy_identical_files_deduplicate_and_noncombat_stays_unread() {
        let mini = Mini::new();
        let p = "dlc/702540_shieldbreaker";
        mini.put("effects/x.effects.darkest", "same");
        mini.put(&format!("{p}/effects/x.effects.darkest"), "same");
        mini.put("scripts/raid_settings.json", "invalid-json-base");
        mini.put("scripts/noncombat.json", "invalid-json");
        mini.put(
            &format!("{p}/scripts/raid_settings.json"),
            "invalid-json-dlc",
        );
        let mut c = ContentConfig::fixture();
        c.packages.push("shieldbreaker".into());
        let o = Overlay::load(&mini.0, c).unwrap();
        assert_eq!(o.collisions().len(), 2);
        assert_eq!(o.read("effects/x.effects.darkest").unwrap(), b"same");
        mini.put(&format!("{p}/effects/x.effects.darkest"), "different");
        assert!(
            o.read("effects/x.effects.darkest")
                .unwrap_err()
                .contains("conflict")
        );
        // Farmstead combat reads raid_settings. Its conflicting sources are
        // a collision, whereas unrelated scripts stay outside read scope.
        assert!(o.read("scripts/raid_settings.json").unwrap_err().contains("conflict"));
        assert!(
            o.read("scripts/noncombat.json")
                .unwrap_err()
                .contains("outside combat")
        );
        let mut c = ContentConfig::fixture();
        c.packages.push("runaway".into());
        c.packages.push("fires_edge".into());
        c.packages.push("districts".into());
        assert!(
            Overlay::load(&mini.0, c)
                .unwrap_err()
                .contains("missing content directory")
        );
    }
    #[test]
    fn collision_audit_deduplicates_bytes_keeps_sources_and_rejects_unlisted_reads() {
        let mini = Mini::new();
        let first = "dlc/702540_shieldbreaker";
        let second = "dlc/735730_color_of_madness";
        for prefix in ["", first, second] {
            let prefix = if prefix.is_empty() {
                String::new()
            } else {
                format!("{prefix}/")
            };
            // Deliberately invalid JSON: the audit must not parse business data.
            mini.put(&format!("{prefix}scripts/equal.json"), "unparsed");
            mini.put(&format!("{prefix}.private.0"), "ignored");
        }
        mini.put("scripts/mixed.json", "base");
        mini.put(&format!("{first}/scripts/mixed.json"), "dlc");
        mini.put(&format!("{second}/scripts/mixed.json"), "dlc");
        mini.put("scripts/single.json", "single");
        mini.put("dlc/445700_musketeer/scripts/equal.json", "unselected");
        let mut c = ContentConfig::fixture();
        c.packages
            .extend(["shieldbreaker".into(), "color_of_madness".into()]);
        let o = Overlay::load(&mini.0, c).unwrap();
        let equal = o.collision_content_groups("scripts/equal.json").unwrap();
        assert_eq!(equal, vec![o.sources("scripts/equal.json")]);
        assert_eq!(equal[0].len(), 3, "unselected DLC must stay excluded");
        let mixed = o.collision_content_groups("scripts/mixed.json").unwrap();
        assert_eq!(mixed.iter().map(Vec::len).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(o.paths["scripts/mixed.json"].len(), 3);
        assert_eq!(o.collisions().len(), 2, "inventory keeps all provenance");
        assert!(
            o.read("scripts/equal.json")
                .unwrap_err()
                .contains("outside combat")
        );
        for path in [".private.0", "scripts/single.json", "../scripts/equal.json"] {
            assert!(
                o.collision_content_groups(path)
                    .unwrap_err()
                    .contains("not an indexed")
            );
        }
        std::fs::remove_file(mini.0.join(first).join("scripts/equal.json")).unwrap();
        assert!(o.collision_content_groups("scripts/equal.json").is_err());
    }
    #[test]
    fn collision_audit_uses_only_active_mode_sources() {
        let mini = Mini::new();
        mini.put("scripts/mode.json", "shadowed");
        mini.put(
            "modes/radiant/mode_settings.json",
            r#"{"mode_settings":{"folder_override":true}}"#,
        );
        mini.put("modes/radiant/scripts/mode.json", "active");
        mini.put("dlc/702540_shieldbreaker/scripts/mode.json", "active");
        let mut c = ContentConfig::fixture();
        c.packages.push("shieldbreaker".into());
        c.mode = "radiant".into();
        let o = Overlay::load(&mini.0, c).unwrap();
        std::fs::remove_file(mini.0.join("scripts/mode.json")).unwrap();
        assert_eq!(o.paths["scripts/mode.json"].len(), 3);
        let groups = o.collision_content_groups("scripts/mode.json").unwrap();
        assert_eq!(groups, vec![o.sources("scripts/mode.json")]);
        assert_eq!(groups[0].len(), 2, "the shadowed base must not be read");
    }
}
