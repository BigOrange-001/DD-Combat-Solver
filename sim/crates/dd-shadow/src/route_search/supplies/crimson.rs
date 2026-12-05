//! Crimson Court estate consumables used on a Hero during battle.
use super::Supply;
use crate::{
    battle_state::{Actor, BattleState},
    combat_stats::Resolver,
    disease_effect, effects,
};
use dd_data::combat::{GameData, text};
use dd_rng_exact::trace::Call;

pub(super) fn apply(
    supply: Supply, state: &mut BattleState, game: &GameData, hero: &Actor,
) -> Result<(), String> {
    let resolver = Resolver::new(game)?;
    let quirks = state.properties.children(&hero.document, &format!("{}/quirks", hero.path))?;
    let definitions = quirks.iter().map(|id| resolver.quirk_definition(id))
        .collect::<Result<Vec<_>, _>>()?;
    // Hero::GetUseItemForQuirkChangeResult scans Quirk class item changes
    // before the dungeon effect list and ordinary inventory callback.
    for (id, definition) in quirks.iter().zip(&definitions) {
        for usage in item_rows(definition, "use_item_changes", supply)? {
            let next = usage["change_quirk_class_id"].as_str()
                .ok_or("invalid original item-driven Quirk replacement")?;
            return disease_effect::evolve_steam_curse(state, game, &resolver, hero, id, next);
        }
    }
    let mut dungeon_effects = Vec::new();
    for definition in definitions {
        for usage in item_rows(definition, "use_item_dungeon_effects", supply)? {
            dungeon_effects.push(usage["effect"].as_str()
                .ok_or("invalid original Quirk dungeon item effect")?);
        }
    }
    if !dungeon_effects.is_empty() {
        for name in dungeon_effects {
            apply_inline(supply, state, game, hero, name)?;
        }
    } else if matches!(supply, Supply::TheCure) {
        let raw = game.effect_source(supply.id())?;
        let fields = ["name", "target", "curio_result_type", "chance", "remove_vampire",
            "on_hit", "on_miss", "queue"];
        if text(raw, "target")? != "performer" || !text(raw, "remove_vampire")?.parse::<i32>().is_ok_and(|value| value != 0)
            || raw.params.iter().any(|param| !fields.contains(&param.name.as_str()))
        {
            return Err("无法预测: native Cure item effect shape".into());
        }
        let roll = state.rng.draw("Rules", supply.id(), Call::Uniform)?.parse::<f32>()?;
        effects::trait_acceptance(state, game, raw, hero, "Rules")?;
        let base = crate::native_number::darkest(text(raw, "chance")?)?;
        let chance = resolver.effect_chance_without_skill(state, hero, hero, supply.id(), base)?;
        if chance > roll {
            disease_effect::remove_steam_curse(state, &resolver, hero)?;
        }
    } else {
        // 432590 applies item-source damage before the 42a940 effect.
        let maximum = resolver.hp_reaction_maximum(state, hero)?;
        let amount = (maximum * game.rules.the_blood_item_health_damage_percent as f32).round();
        effects::apply_direct_hero_damage(state, game, hero, amount, 13, 9, 0, None, "Rules")?;
        apply_inline(supply, state, game, hero, supply.id())?;
    }
    let pending = crate::resolve::prepare_timeline(state, game)?;
    crate::resolve::finish_timeline_with(state, game, None, pending)?;
    Ok(())
}

fn apply_inline(
    supply: Supply, state: &mut BattleState, game: &GameData, hero: &Actor, name: &str,
) -> Result<(), String> {
    let raw = game.effect_source(name)?;
    let roll = state.rng.draw("Rules", name, Call::Uniform)?.parse::<f32>()?;
    if effects::target_eligible(state, game, hero, raw)? {
        effects::trait_acceptance(state, game, raw, hero, "Rules")?;
        let attached = crate::stat_effect::apply_inventory_stats(state, game, hero, raw, roll)?;
        if !attached.is_empty() {
            supply.track(state, hero, &attached);
        }
    }
    Ok(())
}

fn item_rows<'a>(
    quirk: &'a serde_json::Value, field: &str, supply: Supply,
) -> Result<impl Iterator<Item = &'a serde_json::Value>, String> {
    let rows = quirk.get(field).map(|value| value.as_array()
        .ok_or_else(|| format!("invalid original Quirk {field}"))).transpose()?;
    Ok(rows.into_iter().flatten().filter(move |row| {
        row["item_type"] == supply.item_type() && row["item_id"] == supply.id()
    }))
}
