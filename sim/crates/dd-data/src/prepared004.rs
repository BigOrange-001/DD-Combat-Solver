//! Explicit immutable source generation for the independent shadow kernel.
//! Loading/validation may read files. Prepared lookup never probes the disk.
use crate::{combat::Result, overlay::Overlay};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub type InventoryStackFiles = BTreeMap<String, (PathBuf, Vec<u8>)>;

pub fn inventory_stack_path(relative: &str) -> bool {
    crate::overlay::combat_inventory_path(relative)
        && (relative.ends_with(".inventory.items.darkest")
            || relative.ends_with(".inventory.extra_stack_limits.darkest"))
}

fn inventory_stack_only(relative: &str, original: &[u8], modified: &[u8]) -> bool {
    use crate::darkest::{Record, parse_str};

    let (key, field, minimum) = if relative.ends_with(".inventory.items.darkest") {
        ("inventory_item", "base_stack_limit", 1)
    } else {
        ("extra_stack_limit", "amount", 0)
    };
    let without_limits = |raw: &[u8]| -> Option<Vec<Record>> {
        let mut doc = parse_str(std::str::from_utf8(raw).ok()?);
        if !doc.warnings.is_empty() || doc.records.is_empty() {
            return None;
        }
        for row in &mut doc.records {
            if row.key != key {
                return None;
            }
            row.line = 0;
            row.params.sort_by(|a, b| a.name.cmp(&b.name));
            if row.params.windows(2).any(|pair| pair[0].name == pair[1].name) {
                return None;
            }
            let limit = row.params.iter_mut().find(|param| param.name == field)?;
            let [value] = limit.values.as_mut_slice() else { return None };
            if value.quoted || !value.text.parse::<i32>().is_ok_and(|n| n >= minimum) {
                return None;
            }
            limit.values.clear();
        }
        Some(doc.records)
    };
    without_limits(original)
        .is_some_and(|original| without_limits(modified).as_ref() == Some(&original))
}

#[derive(Debug)]
pub struct Sources {
    files: BTreeMap<(String, usize), Arc<Vec<u8>>>,
    pub hashes: BTreeMap<String, String>,
    pub sha256: String,
    inventory_stack_files: InventoryStackFiles,
    configuration: String,
    valid: AtomicBool,
}
impl Overlay {
    fn localization_paths004(&self) -> Result<std::collections::BTreeSet<std::path::PathBuf>> {
        let root = &self.layers[0].root;
        let mut dirs = std::collections::BTreeSet::from([
            root.join("localization"),
            root.join("localization/pc"),
        ]);
        for layer in &self.layers {
            dirs.insert(layer.root.join("localization"));
            if let Ok(relative) = layer.root.strip_prefix(root) {
                let parts = relative.components().collect::<Vec<_>>();
                if parts.len() >= 2 && parts[0].as_os_str() == "dlc" {
                    dirs.insert(root.join(parts[0]).join(parts[1]).join("localization"));
                }
            }
        }
        let mut paths = std::collections::BTreeSet::new();
        for dir in dirs {
            if !dir.exists() {
                continue;
            }
            for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry.file_type().map_err(|e| e.to_string())?.is_symlink() {
                    return Err("无法预测: linked localization source".into());
                }
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "loc2") {
                    paths.insert(path);
                }
            }
        }
        Ok(paths)
    }
    pub fn freeze004(&mut self) -> Result<()> {
        self.freeze_with_inventory_stacks004(&InventoryStackFiles::new())
    }
    pub fn freeze_with_inventory_stacks004(
        &mut self,
        stack_files: &InventoryStackFiles,
    ) -> Result<()> {
        if self.frozen004.is_some() {
            return Err("source generation already frozen".into());
        }
        let mut files = BTreeMap::new();
        let mut hashes = BTreeMap::new();
        for relative in self.paths.keys().filter(|p| {
            crate::overlay::combat_path(p)
                || crate::overlay::plot_quest_path(p)
                || crate::initial013::source_path(p)
                || p.as_str() == "campaign/roster/roster.variables.json"
                || p.as_str() == "campaign/quest/quest.types.json"
                || (p.starts_with("campaign/town/districts/")&&p.ends_with(".json"))
                || crate::overlay::combat_inventory_path(p)
        }) {
            for layer in self.sources(relative) {
                let path = self.layers[layer].root.join(relative);
                let bytes = crate::telemetry024c::read(&path).map_err(|e| e.to_string())?;
                hashes.insert(
                    path.to_string_lossy().into_owned(),
                    format!("{:x}", Sha256::digest(&bytes)),
                );
                files.insert((relative.clone(), layer), Arc::new(bytes));
            }
        }
        for path in self.localization_paths004()? {
            let bytes = crate::telemetry024c::read(&path).map_err(|e| e.to_string())?;
            hashes.insert(
                path.to_string_lossy().into_owned(),
                format!("{:x}", Sha256::digest(&bytes)),
            );
        }
        for (relative, (path, modified)) in stack_files {
            let layers = self.sources(relative);
            let [layer] = layers.as_slice() else {
                return Err(format!("创意工坊堆叠文件缺少唯一的原版定义：{relative}"));
            };
            let slot = files
                .get_mut(&(relative.clone(), *layer))
                .ok_or_else(|| format!("找不到堆叠文件的原版数据：{relative}"))?;
            if !inventory_stack_path(relative) || !inventory_stack_only(relative, slot, modified) {
                return Err(format!("创意工坊堆叠文件还有其他改动：{relative}"));
            }
            hashes.insert(
                path.to_string_lossy().into_owned(),
                format!("{:x}", Sha256::digest(modified)),
            );
            *slot = Arc::new(modified.clone());
        }
        let configuration = format!("{:?}:{:?}:{:?}", self.config, self.layers, self.paths);
        let sha256 = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&(&configuration, &hashes)).map_err(|e| e.to_string())?
            )
        );
        self.frozen004 = Some(Arc::new(Sources {
            files,
            hashes,
            sha256,
            inventory_stack_files: stack_files.clone(),
            configuration,
            valid: AtomicBool::new(true),
        }));
        Ok(())
    }
    pub fn matches_inventory_stack_files004(&self, stack_files: &InventoryStackFiles) -> bool {
        self.frozen004
            .as_ref()
            .is_some_and(|sources| sources.inventory_stack_files == *stack_files)
    }
    pub fn check_prepared004(&self) -> Result<()> {
        let sources = self
            .frozen004
            .as_ref()
            .ok_or("shadow data is not prepared")?;
        let result = (|| {
            if !sources.valid.load(Ordering::Relaxed)
                || sources.configuration
                    != format!("{:?}:{:?}:{:?}", self.config, self.layers, self.paths)
            {
                return Err("无法预测: prepared data generation invalidated".into());
            }
            // Re-inventory at the caller's load/import boundary: additions,
            // removals and mode changes invalidate, even with unchanged sizes.
            let current = Overlay::load(&self.layers[0].root, self.config.clone())?;
            if sources.configuration
                != format!(
                    "{:?}:{:?}:{:?}",
                    current.config, current.layers, current.paths
                )
            {
                return Err("无法预测: source inventory changed; reload required".into());
            }
            for path in self.localization_paths004()? {
                if !sources
                    .hashes
                    .contains_key(&path.to_string_lossy().into_owned())
                {
                    return Err("无法预测: localization inventory changed".into());
                }
            }
            for (path, hash) in &sources.hashes {
                let bytes = crate::telemetry024c::read(path).map_err(|e| e.to_string())?;
                if &format!("{:x}", Sha256::digest(&bytes)) != hash {
                    return Err(format!("无法预测: data source changed: {path}"));
                }
            }
            Ok(())
        })();
        if result.is_err() {
            sources.valid.store(false, Ordering::Relaxed);
        }
        result
    }
    pub fn prepared_valid004(&self) -> bool {
        self.frozen004
            .as_ref()
            .is_some_and(|s| s.valid.load(Ordering::Relaxed))
    }
    pub(crate) fn read_source004(&self, relative: &str, layer: usize) -> std::io::Result<Vec<u8>> {
        if let Some(sources) = &self.frozen004 {
            if !sources.valid.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("prepared data invalidated"));
            }
            return sources
                .files
                .get(&(relative.into(), layer))
                .map(|b| (**b).clone())
                .ok_or_else(|| {
                    std::io::Error::other(format!(
                        "source absent from prepared generation: {relative}"
                    ))
                });
        }
        crate::telemetry024c::read(self.layers[layer].root.join(relative))
    }
}

#[cfg(test)]
mod tests {
    use super::inventory_stack_only;

    #[test]
    fn inventory_overrides_only_change_stack_values() {
        let path = "inventory/base.supply.inventory.items.darkest";
        let stock = br#"inventory_item: .type "supply" .id "bandage" .base_stack_limit 6 .replace_buffs true"#;
        let larger = br#"inventory_item: .base_stack_limit 10000 .type "supply" .id "bandage" .replace_buffs true"#;
        let mixed = br#"inventory_item: .type "supply" .id "bandage" .base_stack_limit 10000"#;
        let invalid = br#"inventory_item: .type "supply" .id "bandage" .base_stack_limit 0 .replace_buffs true"#;
        assert!(inventory_stack_only(path, stock, larger));
        assert!(!inventory_stack_only(path, stock, mixed));
        assert!(!inventory_stack_only(path, stock, invalid));
    }

    #[test]
    fn extra_stack_overrides_keep_the_original_item() {
        let path = "inventory/base.inventory.extra_stack_limits.darkest";
        let stock = br#"extra_stack_limit: .id antiquarian_gold .item_type gold .item_id "" .amount 750"#;
        let larger = br#"extra_stack_limit: .id antiquarian_gold .item_type gold .item_id "" .amount 2000"#;
        let mixed = br#"extra_stack_limit: .id antiquarian_gold .item_type gem .item_id "" .amount 2000"#;
        assert!(inventory_stack_only(path, stock, larger));
        assert!(!inventory_stack_only(path, stock, mixed));
    }
}
