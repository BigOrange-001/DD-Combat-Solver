//! Native disease effects. Steam routes project ordinary named diseases into combat state.
//! Native save replay still requires the original constructor metadata.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::combat::{GameData, Skill};
use dd_rng_exact::trace::Call;

const PASSIVE: &str = "disease_vampire_passive";

fn eligible(state: &BattleState, resolver: &Resolver<'_>, target: &Actor) -> Result<(), String> {
    if target.key.side != Side::Heroes
        || target.hero_skill_rank_override != Some(0)
        || state.hp(target.key)? <= 0.0
    {
        return Err("无法预测: disease outside living normal Hero context".into());
    }
    for field in ["affliction_type_id", "virtue_type_id"] {
        if state
            .properties
            .value(&target.document, &format!("{}/{field}", target.path))?
            != &Value::String(String::new())
        {
            return Err("无法预测: disease constructor trait context not aligned".into());
        }
    }
    for id in state
        .properties
        .children(&target.document, &format!("{}/quirks", target.path))?
    {
        let class = resolver.quirk_definition(&id)?;
        if class["is_disease"]
            .as_bool()
            .ok_or("无法预测: quirk disease flag absent")?
        {
            return Err(
                "无法预测: existing disease/incompatibility/removal before AddQuirk".into(),
            );
        }
    }
    Ok(())
}

/// Every selectable disease in this pool shares the same resistance gate.
/// A resisted outcome needs no knowledge of the native library order.
fn draw_ordinary_selection(
    state: &mut BattleState,
    game: &GameData,
    target: &Actor,
) -> Result<(), String> {
    let library = dd_data::library::json_library_arc(
        &game.overlay, "shared/quirk/", "quirk_library.json", "quirks",
    )?;
    let (definitions, order) = &*library;
    let current = state
        .properties
        .children(&target.document, &format!("{}/quirks", target.path))?;
    let mut count = 0;
    for id in order {
        let disease = dd_data::library::unique_json(definitions, id, "random disease")?;
        if disease["is_disease"] != true {
            continue;
        }
        let weight = disease["random_chance"]
            .as_f64()
            .ok_or("random disease weight missing")?;
        if weight <= 0.0 {
            continue;
        }
        let incompatible = disease["incompatible_quirks"]
            .as_array()
            .ok_or("disease incompatibilities missing")?;
        let conflicts = incompatible.iter().any(|value| {
            value.as_str().is_none_or(|id| current.iter().any(|stored| stored == id))
        });
        if current.contains(id) || conflicts
            || disease.get("slot_size").is_some_and(|size| size.as_u64() != Some(1))
        {
            return Err("无法预测: ordinary disease candidate can alter an existing quirk before resistance".into());
        }
        count += 1;
    }
    if count == 0 {
        return Err("无法预测: no eligible ordinary disease candidate".into());
    }
    state.rng.draw("Rules", "weighted ordinary disease class", Call::Uniform)?;
    Ok(())
}

/// Original constructor prefix up to its uninitialized mission_count read.
/// The five source18 Buffs are not serialized as buff_group rows; their IDs
/// are consumed before the Rules evolution draw. No quirk object is inserted
/// here, so callers cannot export an invented mission_count or use its stats.
pub fn passive_constructor_prefix(
    state: &mut BattleState,
    game: &GameData,
    target: &Actor,
) -> Result<i32, String> {
    let resolver = Resolver::new(game)?;
    eligible(state, &resolver, target)?;
    let class = resolver.quirk_definition(PASSIVE)?;
    if class["is_disease"] != true
        || class["slot_size"] != 3
        || class["evolution_class_id"] != "disease_vampire_crave"
    {
        return Err("无法预测: passive curse constructor definition not aligned".into());
    }
    let rules = game.overlay.json("shared/rules.json")?;
    if rules["quirks_max_diseases"] != 3 {
        return Err("无法预测: disease slot capacity differs from native evidence".into());
    }
    let minimum = class["evolution_duration_min"]
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .ok_or("无法预测: disease evolution minimum absent")?;
    let maximum = class["evolution_duration_max"]
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .ok_or("无法预测: disease evolution maximum absent")?;
    if minimum != 31 || maximum != 75 {
        return Err("无法预测: disease evolution range differs from native evidence".into());
    }
    let buffs = class["buffs"]
        .as_array()
        .ok_or("无法预测: disease Buff list absent")?;
    for id in buffs {
        let id = id.as_str().ok_or("无法预测: disease Buff ID type")?;
        dd_data::library::unique_json(&game.buffs, id, "native disease Buff")?;
    }
    let count = u32::try_from(buffs.len()).map_err(|_| "无法预测: disease Buff count overflow")?;
    if count != 5 {
        return Err(
            "无法预测: passive disease Buff allocation differs from native evidence".into(),
        );
    }
    let path = format!("{}/buff_group_next_guid", target.actor_path);
    let next = match state.properties.value(&target.document, &path)? {
        Value::Uint32(n) => n
            .checked_add(count)
            .ok_or("无法预测: disease Buff ID overflow")?,
        _ => return Err("无法预测: disease Buff ID type".into()),
    };
    state
        .properties
        .set(&target.document, &path, Value::Uint32(next))?;
    //5b3cc0..5b3d37: IntN emits its nested Uniform plus wrapper log.
    let offset = state
        .rng
        .draw(
            "Rules",
            format_args!("{PASSIVE}: original evolution duration (5b3cc0)"),
            Call::IntN((maximum - minimum) as u32),
        )?
        .parse::<i32>()?;
    Ok(minimum + offset)
}

fn incompatibilities(definition: &serde_json::Value) -> Result<&[serde_json::Value], String> {
    definition["incompatible_quirks"].as_array().map(Vec::as_slice)
        .ok_or_else(|| "disease incompatibilities missing".into())
}

fn choose_steam_disease(
    state: &mut BattleState, game: &GameData, resolver: &Resolver<'_>, current: &[String],
) -> Result<Option<String>, String> {
    let library = dd_data::library::json_library_arc(
        &game.overlay, "shared/quirk/", "quirk_library.json", "quirks",
    )?;
    let (definitions, order) = &*library;
    let mut excluded: std::collections::BTreeSet<&str> = current.iter().map(String::as_str).collect();
    for id in current {
        for item in incompatibilities(resolver.quirk_definition(id)?)? {
            excluded.insert(item.as_str().ok_or("invalid incompatible quirk ID")?);
        }
    }
    let mut choices = Vec::new();
    let mut total = 0.0f32;
    for id in order {
        let definition = dd_data::library::unique_json(definitions, id, "random disease")?;
        if definition["is_disease"] != true || excluded.contains(id.as_str()) {
            continue;
        }
        let weight = definition["random_chance"].as_f64().ok_or("random disease weight missing")? as f32;
        if !weight.is_finite() {
            return Err("nonfinite random disease weight".into());
        }
        if weight > 0.0 {
            total += weight;
            choices.push((id, total));
        }
    }
    if choices.is_empty() {
        return Ok(None);
    }
    // GetRandomClass adds entries in library order and rolls Rules even for
    // a single entry. Only then does Hero::AddQuirk check resistance.
    let roll = state.rng.draw("Rules", "weighted ordinary disease class", Call::Uniform)?
        .parse::<f32>()? * total;
    Ok(choices.iter().find(|(_, cumulative)| *cumulative > roll)
        .or_else(|| choices.last()).map(|(id, _)| (*id).clone()))
}

fn slot_size(definition: &serde_json::Value) -> Result<u64, String> {
    definition.get("slot_size").map_or(Some(1), serde_json::Value::as_u64)
        .filter(|size| *size > 0).ok_or_else(|| "invalid Steam quirk slot size".into())
}

fn can_replace(definition: &serde_json::Value, node: &Node) -> Result<bool, String> {
    match node.at("is_locked")?.value()? {
        Value::Bool(locked) => Ok(!locked && definition["can_be_replaced_by_new_quirk"] != false),
        _ => Err("invalid Steam quirk lock flag".into()),
    }
}

fn insert_disease(
    state: &mut BattleState, game: &GameData, resolver: &Resolver<'_>,
    target: &Actor, quirks: &mut Node, disease: &str,
) -> Result<(), String> {
    let definition = resolver.quirk_definition(disease)?;
    let buffs = definition["buffs"].as_array().ok_or("disease Buff list absent")?;
    for buff in buffs {
        let id = buff.as_str().ok_or("disease Buff ID type")?;
        dd_data::library::unique_json(&game.buffs, id, "disease Buff")?;
    }
    let buff_count = u32::try_from(buffs.len()).map_err(|_| "disease Buff count overflow")?;
    let guid = format!("{}/buff_group_next_guid", target.actor_path);
    let next = match state.properties.value(&target.document, &guid)? {
        Value::Uint32(n) => n.checked_add(buff_count).ok_or("无法预测: disease Buff ID overflow")?,
        _ => return Err("无法预测: disease Buff ID type".into()),
    };

    // The active passives are projected from quirk membership. The native
    // constructor allocates their IDs before sampling the evolution timer.
    let mut fields = vec![Node::primitive("is_locked", Value::Bool(false))];
    if definition.get("evolution_duration_min").is_some() {
        let duration = |key: &str| -> Result<i32, String> {
            definition[key].as_i64().and_then(|n| i32::try_from(n).ok())
                .filter(|n| *n >= 0).ok_or_else(|| format!("invalid disease {key}"))
        };
        let minimum = duration("evolution_duration_min")?;
        let maximum = duration("evolution_duration_max")?;
        let range = maximum.checked_sub(minimum).and_then(|n| u32::try_from(n).ok())
            .ok_or("invalid disease evolution range")?;
        let offset = state.rng.draw("Rules", format_args!("{disease}: evolution duration"), Call::IntN(range))?
            .parse::<i32>()?;
        fields.push(Node::primitive("evolution_duration_remaining", Value::Int32(minimum + offset)));
    }
    let size = slot_size(definition)?;
    let mut index = quirks.children()?.len();
    for (at, node) in quirks.children()?.iter().enumerate() {
        if slot_size(resolver.quirk_definition(&node.name)?)? < size {
            index = at;
            break;
        }
    }
    quirks.children_mut()?.insert(index, Node::object(disease, fields));
    let path = format!("{}/quirks", target.path);
    state.properties.replace_subtree(&target.document, &path, quirks.clone())?;
    state.properties.set(&target.document, &guid, Value::Uint32(next))?;
    clamp_hero_hp_to_derived_maximum(state, resolver, target)
}

fn clamp_hero_hp_to_derived_maximum(
    state: &mut BattleState, resolver: &Resolver<'_>, target: &Actor,
) -> Result<(), String> {
    // Hero::CalculateDerivedStatsInternal caps current HP when the new
    // maximum drops. Raising the maximum does not grant current HP.
    let hp = state.hp(target.key)?;
    let maximum = resolver.hp_reaction_maximum(state, target)?;
    if hp > maximum {
        state.properties.set(&target.document, &format!("{}/current_hp", target.actor_path),
            Value::Float32 { bits: maximum.to_bits(), value: f64::from(maximum) })?;
    }
    Ok(())
}

/// Hero::AddQuirk checks duplicate and incompatibility constraints, removes
/// replaceable conflicts, and only then rolls resistance and capacity.
fn apply_steam_disease(
    state: &mut BattleState, game: &GameData, target: &Actor, disease: &str,
    critical: bool, mut result: Applied,
) -> Result<Applied, String> {
    let resolver = Resolver::new(game)?;
    let path = format!("{}/quirks", target.path);
    let mut quirks = state.properties.subtree(&target.document, &path)?;
    let current = quirks.children()?.iter().map(|node| node.name.clone()).collect::<Vec<_>>();
    let chosen = if disease == "any" {
        let Some(id) = choose_steam_disease(state, game, &resolver, &current)? else { return Ok(result) };
        id
    } else {
        disease.to_owned()
    };
    let definition = resolver.quirk_definition(&chosen)?;
    if definition["is_disease"] != true {
        return Err(format!("无法预测: {chosen} does not define a disease"));
    }
    let mut conflicts = Vec::new();
    for (index, node) in quirks.children()?.iter().enumerate() {
        let existing = resolver.quirk_definition(&node.name)?;
        if node.name == chosen || incompatibilities(existing)?.iter().any(|id| id == &chosen) {
            return Ok(result);
        }
        if incompatibilities(definition)?.iter().any(|id| id == &node.name) {
            if !can_replace(existing, node)? {
                return Ok(result);
            }
            conflicts.push(index);
        }
    }
    if !conflicts.is_empty() {
        for index in conflicts.into_iter().rev() {
            quirks.children_mut()?.remove(index);
        }
        state.properties.replace_subtree(&target.document, &path, quirks.clone())?;
    }

    let resistance = resolver.disease_resistance(state, target)?;
    let bonus = if critical { game.rules.effect_crit_disease_resist_roll_mod as f32 } else { 0.0 };
    if resistance >= draw_resistance(state, &result)? + bonus {
        return Ok(result);
    }

    let mut slots = 0u64;
    let mut removable = Vec::new();
    for (index, node) in quirks.children()?.iter().enumerate() {
        let existing = resolver.quirk_definition(&node.name)?;
        if existing["is_disease"] == true {
            let size = slot_size(existing)?;
            slots += size;
            if can_replace(existing, node)? {
                removable.push((index, size));
            }
        }
    }
    let mut needed = (slots + slot_size(definition)?).saturating_sub(game.rules.quirks_max_diseases.into());
    let mut removed = Vec::new();
    while needed > 0 {
        if removable.is_empty() {
            return Ok(result);
        }
        let roll = state.rng.draw("Rules", format_args!("{chosen}: replace existing disease"), Call::Uniform)?
            .parse::<f32>()?;
        let index = ((roll * removable.len() as f32) as usize).min(removable.len() - 1);
        let (index, size) = removable.remove(index);
        removed.push(index);
        needed = needed.saturating_sub(size);
    }
    removed.sort_unstable();
    for index in removed.into_iter().rev() {
        quirks.children_mut()?.remove(index);
    }
    insert_disease(state, game, &resolver, target, &mut quirks, &chosen)?;
    result.accepted = true;
    Ok(result)
}

pub(crate) fn evolve_steam_curse(
    state: &mut BattleState, game: &GameData, resolver: &Resolver<'_>,
    hero: &Actor, current: &str, next: &str,
) -> Result<(), String> {
    let path = format!("{}/quirks", hero.path);
    let mut quirks = state.properties.subtree(&hero.document, &path)?;
    // TransitionQuirks removes the source stage before calling AddQuirk with
    // resistance and replacement disabled.
    quirks.children_mut()?.retain(|row| row.name != current);
    insert_disease(state, game, resolver, hero, &mut quirks, next)
}

pub(crate) fn remove_steam_curse(
    state: &mut BattleState, resolver: &Resolver<'_>, hero: &Actor,
) -> Result<(), String> {
    let path = format!("{}/quirks", hero.path);
    let mut quirks = state.properties.subtree(&hero.document, &path)?;
    let mut i = 0;
    while i < quirks.children()?.len() {
        let id = &quirks.children()?[i].name;
        if resolver.quirk_has_tag(id, "vampire")? {
            quirks.children_mut()?.remove(i);
            state.properties.replace_subtree(&hero.document, &path, quirks.clone())?;
            clamp_hero_hp_to_derived_maximum(state, resolver, hero)?;
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn draw_resistance(state: &mut BattleState, result: &Applied) -> Result<f32, String> {
    Ok(state.rng.draw(
        "Rules",
        format_args!("{} -> {:?}: disease resistance (5b2a63)", result.name, result.target),
        Call::Uniform,
    )?.parse::<f32>()?)
}

pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    let raw = game.effect_source(&p.name)?;
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "disease",
        "on_hit",
        "on_miss",
        "crit_doesnt_apply_to_roll",
        "queue",
    ];
    let disease = dd_data::combat::text(raw, "disease")?;
    let passive = disease == PASSIVE
        && (p.name == "Crimson Curse Weak" || state.input_context.boss_rules());
    let gnaw = state.input_context.boss_rules()
        && disease == "sky_taint"
        && matches!(p.name.as_str(), "Thing Disease 1" | "Thing Disease 3" | "Thing Disease 5")
        && raw.param("curio_result_type").is_none()
        && raw.param("crit_doesnt_apply_to_roll").is_none();
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    if (!steam && !passive && disease != "any"
            && !(state.input_context.boss_rules() && !disease.is_empty()))
        || disease.is_empty()
        || performer.key.side != Side::Monsters
        || target.key.side != Side::Heroes
        || dd_data::combat::text(raw, "target")? != "target"
        || (!steam && !gnaw && (dd_data::combat::text(raw, "curio_result_type")? != "negative"
            || dd_data::combat::text(raw, "crit_doesnt_apply_to_roll")? != "true"))
        || raw
            .params
            .iter()
            .any(|p| !allowed.contains(&p.name.as_str()))
    {
        return Err("无法预测: disease effect shape/critical branch not aligned".into());
    }
    let chance = crate::native_number::darkest(dd_data::combat::text(raw, "chance")?)?;
    if !chance.is_finite() || !p.roll.is_finite() {
        return Err("无法预测: nonfinite disease chance/roll".into());
    }
    let result = Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold: chance,
        accepted: false,
        stress_before: None,
        stress_after: None,
        buff: None,
    };
    //4abf69 uses strict chance>cached result, without another chance draw.
    let modified_roll = p.critical && (gnaw || steam && !crate::effects::flag(raw, "crit_doesnt_apply_to_roll")?);
    let roll = if modified_roll { p.roll + game.rules.effect_crit_roll_mod as f32 } else { p.roll };
    if chance <= roll {
        return Ok(result);
    }
    if steam {
        return apply_steam_disease(state, game, target, disease, p.critical, result);
    }
    // Linux EffectApplyInternal tests the cached chance before reading the
    // critical disease-resistance bonus or entering any disease pool. The
    // required crit_doesnt_apply_to_roll=true keeps this roll unshifted.
    // Only the no-application branch is newly admitted; a successful gate
    // still needs the exact critical pool/resistance/insertion path.
    if p.critical && !(passive && state.input_context.boss_rules()) {
        return Err("无法预测: critical disease pool/resistance after accepted chance".into());
    }
    let ordinary_pool = disease == "any" && state.input_context.boss_rules();
    if !passive && !ordinary_pool {
        return Err(format!("无法预测: disease {disease} selection/insertion not aligned after accepted chance"));
    }
    let resolver = Resolver::new(game)?;
    if gnaw && state.properties.children(&target.document, &format!("{}/quirks", target.path))?
        .iter().any(|id| id == disease) {
        // 4ac19c rejects the already present named quirk before resistance.
        return Ok(result);
    }
    eligible(state, &resolver, target)?;
    if ordinary_pool {
        draw_ordinary_selection(state, game, target)?;
    }
    let resistance = resolver.hero_resistance(state, performer, target, skill, "disease")?;
    //5b2a63 always draws Rules; equality is a resistance refusal.
    let roll = draw_resistance(state, &result)?;
    if resistance >= roll {
        return Ok(result);
    }
    if ordinary_pool {
        return Err("无法预测: ordinary disease passed resistance and requires exact class selection and constructor state".into());
    }
    let evolution = passive_constructor_prefix(state, game, target)?;
    Err(format!(
        "无法预测: new {PASSIVE} mission_count source absent before instance insertion (5b3db5); evolution_duration={evolution}"
    ))
}
