//! Per-campaign content comes from the captured original DLC list. Physical
//! availability is a separate full-content capability; never activate a DLC
//! just because its files are installed. Legacy arena metadata is retained by
//! the importer, but never selects multiplayer files or a multiplayer mode.
use crate::native_dson::Document;
use dd_data::content::{ContentConfig, PACKAGES};
use std::collections::BTreeSet;

pub(crate) fn battle_region_bound(campaign:&str,region:&str,quest:&str,plot:bool)->bool{
    let online=["arena","arena_mp","circus","butchers_circus"];
    if online.contains(&campaign)||online.contains(&region){return false}
    campaign==region || (campaign=="tutorial" && region=="weald" && quest=="tutorial" && plot)
}

pub(crate) fn configured_battle_region(campaign: &str, region: &str, registered: Option<&str>) -> bool {
    const REGIONS: &[&str] = &[
        "crypts", "weald", "warrens", "cove", "courtyard", "town", "darkestdungeon", "farm",
    ];
    registered == Some(region) && REGIONS.contains(&campaign) && REGIONS.contains(&region)
}

#[cfg(test)]
mod region_tests {
    use super::battle_region_bound as bound;
    #[test]
    fn tutorial_identity_is_narrow_and_never_admits_online_regions(){
        assert!(bound("crypts","crypts","regular_quest",false));
        assert!(bound("tutorial","weald","tutorial",true));
        for (campaign,region,quest,plot) in [("tutorial","weald","tutorial",false),("tutorial","weald","other",true),
            ("crypts","weald","tutorial",true),("tutorial","crypts","tutorial",true)] {
            assert!(!bound(campaign,region,quest,plot));
        }
        for online in ["arena","arena_mp","circus","butchers_circus"] {
            assert!(!bound(online,online,"tutorial",true));
            assert!(!bound("tutorial",online,"tutorial",true));
            assert!(!bound(online,"weald","tutorial",true));
        }
    }

    #[test]
    fn configured_region_requires_matching_single_player_registration() {
        use super::configured_battle_region as configured;
        assert!(configured("cove", "courtyard", Some("courtyard")));
        assert!(!configured("cove", "courtyard", Some("crypts")));
        assert!(!configured("cove", "courtyard", None));
        for online in ["arena", "arena_mp", "circus", "butchers_circus"] {
            assert!(!configured("cove", online, Some(online)));
            assert!(!configured(online, "courtyard", Some("courtyard")));
        }
    }
}

pub fn original(doc: &Document) -> Result<ContentConfig, String> {
    let rows = doc.children("/base_root/dlc")?;
    let mut active = BTreeSet::new();
    for row in rows {
        let name = doc.string(&format!("{}/name", row.path))?;
        let source = doc.string(&format!("{}/source", row.path))?;
        if source != "dlc"
            || name == "base"
            || (!PACKAGES.iter().any(|(id, _)| *id == name) && name != "arena_mp")
        {
            return Err(format!(
                "无法预测: unknown original content activation {source}:{name}"
            ));
        }
        if !active.insert(name.clone()) {
            return Err(format!(
                "无法预测: duplicate original DLC activation {name}"
            ));
        }
    }
    let mut config = ContentConfig::fixture();
    config.mode = doc.string("/base_root/game_mode")?;
    config.packages = PACKAGES
        .iter()
        .filter(|(id, _)| *id == "base" || active.contains(*id))
        .map(|(id, _)| id.to_string())
        .collect();
    config
        .validate()
        .map_err(|e| format!("无法预测: original content activation dependencies: {e}"))?;
    Ok(config)
}
