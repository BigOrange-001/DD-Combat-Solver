//! Native ordinary-victory map transition. No save parser, IO or random calls.
use crate::{battle_state::BattleState, native_schema::Value};

pub(crate) fn clear_tile(state: &mut BattleState) -> Result<(), String> {
    //5ef7f4 saves the current Area+18 identifier.5ef89d and74a57b
    //derive the tile index from the same float and the same two constants.
    let Value::Bytes4(area) = state
        .properties
        .value("persist.raid.json", "/base_root/in_area")?
    else {
        return Err("无法预测: victory map area identifier type".into());
    };
    if !area.iter().all(u8::is_ascii_alphanumeric) {
        return Err("无法预测: victory map area identifier encoding".into());
    }
    let area = std::str::from_utf8(area).map_err(|e| e.to_string())?;
    let Value::Int32(index) = state
        .properties
        .value("persist.raid.json", "/base_root/areatile")?
    else {
        return Err("无法预测: victory map tile index type".into());
    };
    let parent = format!("/base_root/map/static_dynamic/areas/{area}/tiles");
    let tiles = state.properties.children("persist.map.json", &parent)?;
    if tiles.is_empty()
        || tiles.len() > i32::MAX as usize
        || tiles
            .iter()
            .enumerate()
            .any(|(i, name)| *name != format!("tile{i}"))
    {
        return Err("无法预测: victory map tile vector order".into());
    }
    //74a608 clamps the signed index exactly before Area::SetContent.
    let index = (*index).clamp(0, tiles.len() as i32 - 1);
    let path = format!("{parent}/tile{index}");
    let mut tile = state.properties.subtree("persist.map.json", &path)?;
    let Value::Uint32(old) = *tile.at("content")?.value()? else {
        return Err("无法预测: victory map content type".into());
    };
    //74a5dc..74a608: retain the nonbattle half of special content.
    let new = match old {
        10 | 12 => 9,
        6 | 11 => 7,
        _ => 0,
    };
    if old == new {
        return Ok(());
    }
    //584d10 changes content, then clears mash metadata when an encounter
    //bit in mask1c46 disappears. All three victory outputs lack that bit.
    tile.at_mut("content")?.set(Value::Uint32(new))?;
    if old <= 12 && (0x1c46_u32 & (1 << old)) != 0 {
        tile.at_mut("mash_index")?.set(Value::Int32(-1))?;
        tile.at_mut("mash_type")?.set(Value::Uint32(7))?;
        //584ddc clears both override indexes.585dcb omits each when -1;
        //585c3a omits mash_name whenever mash_type is no longer3.
        tile.children_mut()?.retain(|n| {
            ![
                "conditionalMashOverrideTypeIndex",
                "additionalMashOverrideIndex",
                "mash_name",
            ]
            .contains(&n.name.as_str())
        });
    }
    state
        .properties
        .replace_subtree("persist.map.json", &path, tile)
}
