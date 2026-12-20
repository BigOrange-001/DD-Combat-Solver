//! Ordinary Monster base initialization and class spawn effects.
//! This component does not insert the actor, clear corpses, apply raid rules,
//! or construct an initiative queue. Those remain distinct original steps.
use crate::{
    battle_state::{BattleState, Side},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;

fn float(value: f32) -> Value {
    Value::Float32 {
        bits: value.to_bits(),
        value: f64::from(value),
    }
}

///58967c zeroes the allocation before5dd760/462500 initialize it. Reuse
/// only the input's original serializer layout; reset every admitted field
/// from those initializers and the selected original class definition.
pub fn ordinary_class_spawn_node(
    state: &mut BattleState,
    game: &GameData,
    class: &str,
    guid: u32,
) -> Result<Node, String> {
    if crate::monster_life::available(state) {
        return Err("无法预测: new Monster private death initialization not aligned".into());
    }
    class_spawn_node(state, game, class, guid, false)
}

pub(crate) fn steam_ordinary_spawn_node(
    state: &mut BattleState, game: &GameData, class: &str, guid: u32,
) -> Result<Node, String> {
    if state.steam_qualification.is_none() || !crate::monster_life::available(state) {
        return ordinary_class_spawn_node(state, game, class, guid);
    }
    // A fresh summon starts with the life-link death bit clear even when
    // its master is present. This bit is set by the later death event.
    let mut node = class_spawn_node(state, game, class, guid, true)?;
    let hash = match node.at("data/death_class/monster_class_id") {
        Ok(value) => match value.value()? {
            Value::Uint32(hash) => *hash,
            _ => return Err("无法预测: Steam reinforcement death class type".into()),
        },
        Err(_) => 0,
    };
    crate::monster_life::initialize_steam_spawn(state, guid, hash)?;
    crate::farm_wave::add_spawned_lighting(state, game, node.at_mut("data/actor")?)?;
    crate::raid_modifier011::add_spawned(state, game, crate::battle_state::ActorKey {
        side: Side::Monsters, guid,
    }, node.at_mut("data/actor")?)?;
    Ok(node)
}

fn class_spawn_node(
    state: &mut BattleState, game: &GameData, class: &str, guid: u32, steam_stall: bool,
) -> Result<Node, String> {
    let scale_steam_hp = steam_stall && game.overlay.is_new_game_plus;
    if !scale_steam_hp && !["base", "normal", "radiant"].contains(&state.context.game_mode.as_str()) {
        return Err("无法预测: Monster birth in an unaligned game mode".into());
    }
    let definition = crate::prepared_data::monster(game, class)?;
    let doc = game.monster_document_ref(class)?;
    let crystal = state.input_context.boss_rules()
        && matches!(class, "corpse_crystal_A" | "corpse_crystal_B" | "corpse_crystal_C");
    if definition.hero
        || definition.size > 4 || definition.size == 0 && !steam_stall
        || class.starts_with("corpse_") && !crystal
        || doc.records.iter().any(|r| {
            ![
                "display",
                "enemy_type",
                "stats",
                "skill",
                "personality",
                "loot",
                "initiative",
                "monster_brain",
                "death_class",
                "life_link",
                "life_time",
                "battle_modifier",
                "wave_spawning",
                "spawn",
            ]
            .contains(&r.key.as_str())
                && !(state.input_context.boss_rules()
                    && ["tag", "captor_empty", "companion", "mode", "riposte_skill", "battle_backdrop",
                        "skill_reaction", "death_damage", "audio_modifier"].contains(&r.key.as_str()))
            && !(steam_stall && matches!(r.key.as_str(), "tag" | "mode" | "riposte_skill"
                | "shared_health" | "shape_shifter"))
                && !(steam_stall && (r.key == "crit" && r.params.iter().all(|p| p.name == "is_valid_effects_target")
                    || r.key == "additional_effect" && crate::monster_life::only_trinket_exclusions(&doc)
                    || r.key == "skill_reaction" && r.params.iter().all(|p| matches!(p.name.as_str(),
                        "was_hit_performer_effects" | "was_killed_by_hero_effects"))))
                && !(crystal && (r.key == "crit"
                    || r.key == "additional_effect" && crate::monster_life::only_trinket_exclusions(&doc)))
        })
        || doc
            .records_keyed("display")
            .any(|r| r.params.iter().any(|p| p.name != "size"))
    {
        return Err(format!("无法预测: special Monster birth/layout mechanism ({class})"));
    }
    let mut start_mode = None;
    for mode in doc.records_keyed("mode") {
        if mode.params.iter().any(|param| !["id", "is_raid_default", "keep_rounds_in_ranks"].contains(&param.name.as_str())
            && !(steam_stall && param.name == "is_targetable")
            && !(state.input_context.boss_rules() && param.name == "always_guard_actor_base_class_ids")) {
            return Err(format!("无法预测: Monster birth mode hooks ({class})"));
        }
        if mode.param("keep_rounds_in_ranks").is_some() {
            crate::effects::flag(mode, "keep_rounds_in_ranks")?;
        }
        if mode.param("is_raid_default").is_some() && crate::effects::flag(mode, "is_raid_default")? {
            let mode_id = crate::mode_effect::monster_mode_id(mode).ok_or("invalid Monster birth mode ID")?;
            if start_mode.replace(mode_id).is_some() {
                return Err("无法预测: multiple Monster birth modes".into());
            }
        }
    }
    let prototype = state.actors.iter().find(|actor| {
        actor.key.side == Side::Monsters && actor.hero.is_none() && !actor.is_corpse()
    });
    let mut row = if let Some(prototype) = prototype {
        state.properties.subtree(
            &prototype.document, prototype.path.strip_suffix("/data").ok_or("invalid Monster source path")?,
        )?
    } else if let Some(wave) = &state.input_context.farm_wave {
        state.properties.original_battle_monster_layout(wave.crystal_classes.as_deref().unwrap_or_default())?
    } else if state.input_context.combat_teleport_destination.is_some() {
        state.properties.original_battle_monster_layout(&[])?
    } else {
        return Err("无法预测: original ordinary Monster serializer layout absent".into());
    };
    if row
        .children()?
        .iter()
        .any(|n| !["is_hero", "data"].contains(&n.name.as_str()))
    {
        return Err("无法预测: unaligned original Monster wrapper layout".into());
    }
    row.name = "unattached".into();
    row.at_mut("is_hero")?.set(Value::Bool(false))?;
    let data = row.at_mut("data")?;
    if data.children()?.iter().any(|n| {
        ![
            "actor",
            "battle_guid",
            "monster_class",
            "previous_monster_class",
            "previous_monster_class_hp",
            "monster_class_check_counter",
            "monster_brain",
            "death_class",
            "can_spawn_loot",
            "shape_shifter",
        ]
        .contains(&n.name.as_str())
    }) {
        return Err(format!("无法预测: unaligned original Monster-specific save layout ({class})"));
    }
    data.at_mut("battle_guid")?.set(Value::Uint32(guid))?;
    data.at_mut("monster_class")?
        .set(Value::String(class.into()))?;
    data.at_mut("previous_monster_class")?
        .set(Value::Uint32(0))?;
    data.children_mut()?.retain(|node| !matches!(node.name.as_str(),
        "previous_monster_class_hp" | "monster_class_check_counter" | "shape_shifter"));
    if definition.mechanics.lifecycle.lifetime.is_some_and(|rounds| rounds > 0) {
        let children = data.children_mut()?;
        let actor = children.iter().position(|node| node.name == "actor").ok_or("Lifetime actor absent")?;
        children.insert(actor + 1, Node::primitive("monster_class_check_counter", Value::Uint32(0)));
    }
    if definition.mechanics.boss.shifter.is_some() {
        let children = data.children_mut()?;
        let actor = children.iter().position(|node| node.name == "actor").ok_or("shifter actor absent")?;
        children.insert(actor + 1, Node::object("shape_shifter",
            vec![Node::primitive("round_counter", Value::Uint32(0))]));
    }
    //599916 passes can_spawn_loot=false to the ordinary summoned instance.
    data.at_mut("can_spawn_loot")?.set(Value::Bool(false))?;
    let death = &definition.mechanics.boss.death;
    let random_cocoon = state.input_context.boss_rules() && matches!(class, "curtain_F" | "curtain_G");
    match (definition.corpse.is_some(), death.transform_instead || death.carry_min.is_some()
        || state.input_context.boss_rules() && death.previous_hp || random_cocoon) {
        (true, _) | (false, true) => {
            let deaths = doc.records_keyed("death_class").collect::<Vec<_>>();
            if deaths.len() != 1 || definition.corpse.is_some()
                && dd_data::combat::text(deaths[0], "type").ok() != Some("corpse")
            {
                return Err("无法预测: original death-class definition differs".into());
            }
            let death_class = if random_cocoon {
                let classes = &deaths[0].param("random_monster_class_ids").ok_or("cocoon hatching class table absent")?.values;
                let weights = &deaths[0].param("random_monster_class_chances").ok_or("cocoon hatching weights absent")?.values;
                if classes.is_empty() || classes.len() != weights.len() {
                    return Err("invalid cocoon hatching table".into());
                }
                let mut total = 0.0;
                let mut options = Vec::with_capacity(classes.len());
                for (class, weight) in classes.iter().zip(weights) {
                    let weight = crate::native_number::darkest(&weight.text)?;
                    if weight <= 0.0 { return Err("invalid cocoon hatching weight".into()); }
                    total += weight;
                    options.push((total, class.text.as_str()));
                }
                // SetClass samples the native auxiliary generator for the
                // authored weighted death-class table.
                let rng = state.input_context.auxiliary_rng.as_mut()
                    .ok_or("无法预测: missing pre-action auxiliary RNG for randomized Baron cocoon hatching")?;
                let roll = rng.uniform() * total;
                state.input_context.auxiliary_used = true;
                options.iter().find(|(bound, _)| *bound > roll).or_else(|| options.last())
                    .ok_or("cocoon hatching table empty")?.1
            } else {
                if matches!(class, "curtain_H" | "curtain_I" | "curtain_J")
                    && let Some(rng) = state.input_context.auxiliary_rng.as_mut()
                {
                    rng.uniform();
                    state.input_context.auxiliary_used = true;
                }
                dd_data::combat::text(deaths[0], "monster_class_id")?
            };
            if (state.input_context.boss_rules() || steam_stall)
                && !data.children()?.iter().any(|child| child.name == "death_class")
            {
                let children = data.children_mut()?;
                let brain = children.iter().position(|child| child.name == "monster_brain")
                    .ok_or("native Monster brain order absent")?;
                children.insert(brain, Node::object("death_class",
                    vec![Node::primitive("monster_class_id", Value::Uint32(0))]));
            }
            let death = data.at_mut("death_class")?;
            if death.children()?.len() != 1 {
                return Err("无法预测: special native death-class initializer".into());
            }
            death
                .at_mut("monster_class_id")?
                .set(Value::Uint32(dd_data::dson013::hash(death_class)))?;
        }
        (false, false) => data.children_mut()?.retain(|n| n.name != "death_class"),
    }
    let brain = data.at_mut("monster_brain")?;
    if brain.children()?.len() != 2
        || brain
            .children()?
            .iter()
            .any(|n| !["skill_cooldown_keys", "skill_cooldown_values"].contains(&n.name.as_str()))
    {
        return Err("无法预测: special native Monster brain initializer".into());
    }
    initialize_cooldowns(brain, &definition.skills)?;
    let actor = data.at_mut("actor")?;
    const FIELDS: [&str; 20] = [
        "name",
        "stunned",
        "current_hp",
        "current_mode_id",
        "buff_group",
        "buff_group_next_guid",
        "actor_dot",
        "performing_turn",
        "combat_ready",
        "damage_source_type",
        "damage_source_data",
        "damage_type",
        "colour_variation",
        "rounds_in_ranks",
        "check_round_ranks",
        "enemy_rank_targets",
        "friendly_rank_targets",
        "controlling_actor_guid",
        "controlling_duration",
        "health_damage_blocks",
    ];
    let expected_fields = FIELDS.len() + usize::from(steam_stall);
    if actor.children()?.len() != expected_fields
        || actor
            .children()?
            .iter()
            .any(|n| !(FIELDS.contains(&n.name.as_str()) || steam_stall && n.name == "dazed"))
    {
        return Err("无法预测: unaligned original base Actor save layout".into());
    }
    let name = crate::native_localization::monster_name(state, game, class)?;
    let hp = if scale_steam_hp {
        steam_scaled_class_hp(game, &doc)?
    } else {
        definition.stats.hp as f32
    };
    if !hp.is_finite() || hp <= 0.0 {
        return Err("无法预测: invalid original Monster initial HP".into());
    }
    for field in actor.children_mut()? {
        match field.name.as_str() {
            "name" => field.set(Value::String(name.clone()))?,
            "current_hp" => field.set(float(hp))?,
            "colour_variation" => field.set(Value::Int32(-1))?,
            "buff_group" | "actor_dot" => field.children_mut()?.clear(),
            "stunned" | "dazed" => field.set(float(0.0))?,
            "current_mode_id" => field.set(Value::Uint32(start_mode.unwrap_or_default()))?,
            "combat_ready" => field.set(Value::Bool(false))?,
            _ => field.set(Value::Uint32(0))?,
        }
    }
    let spawns = doc.records_keyed("spawn").collect::<Vec<_>>();
    if spawns.len() > 1 && !steam_stall
        || spawns
            .iter()
            .any(|r| r.params.iter().any(|p| p.name != "effects" && p.name != "wave_effects"))
    {
        return Err("无法预测: special original class spawn configuration".into());
    }
    let mut buff_guid = 0u32;
    for spawn in spawns.into_iter().filter_map(|spawn| spawn.param("effects")) {
        for effect in &spawn.values {
            let raw = game.effect_source(&effect.text)?;
            let steam = state.steam_qualification.is_some();
            if steam && runtime_spawn_effect(raw) {
                continue;
            }
            let rows = birth_effect_rows(state, game, class, raw, steam)?;
            // 5a54a0 runs the class-spawn list in order. A target with no
            // family selector is the newborn Actor. Each application gets
            // one sample from the controller's Battle generator (5a5670).
            let sample = state.rng.draw("Battle",
                format_args!("{class} birth {} (5a5670)", effect.text), Call::Uniform)?.parse::<f32>()?;
            if sample >= 1.0 {
                if steam {
                    continue;
                }
                return Err("无法预测: unaligned spawn effect chance equality boundary".into());
            }
            for mut buff in rows {
                buff.name = buff_guid.to_string();
                buff_guid = buff_guid.checked_add(1).ok_or("Monster birth Buff GUID overflow")?;
                let group = actor.at_mut("buff_group")?.children_mut()?;
                // 480540 removes the stealth-conditioned row after append
                // if the preceding stealth effect failed its strict roll.
                if buff.at("rule")?.value()? == &Value::Uint32(35) {
                    let mut stealthed = false;
                    for previous in group.iter() {
                        stealthed |= previous.at("stat_type")?.value()? == &Value::Uint32(43)
                            && matches!(previous.at("amount")?.value()?, Value::Float32 { value, .. } if *value > 0.0);
                    }
                    if !stealthed {
                        continue;
                    }
                }
                group.push(buff);
            }
        }
    }
    actor
        .at_mut("buff_group_next_guid")?
        .set(Value::Uint32(buff_guid))?;
    Ok(row)
}

fn runtime_spawn_effect(raw: &dd_data::darkest::Record) -> bool {
    ["kill_enemy_types", "tag", "spawn_target_actor_base_class_id", "summon_count",
        "heal", "buff_source_type", "buff_duration_type"].iter().any(|k| raw.param(k).is_some())
}

pub(crate) fn apply_spawn_effects(
    state: &mut BattleState, game: &GameData, key: crate::battle_state::ActorKey,
    skill: Option<&dd_data::combat::Skill>,
) -> Result<(), String> {
    let newborn = state.actors.iter().find(|actor| actor.key == key).ok_or("spawned Monster absent")?;
    let definition = newborn.definition.clone();
    for effect in &definition.mechanics.lifecycle.spawn {
        let raw = game.effect_source(&effect.name)?;
        if !runtime_spawn_effect(raw) {
            continue;
        }
        let skill = skill.ok_or("无法预测: spawn callback requires a combat skill context")?;
        // Snapshot matching references in native party order for this one
        // effect. Each provides a fresh opportunity, then its own .target
        // expansion runs to completion before the next opportunity is drawn.
        let family = raw.param("spawn_target_actor_base_class_id")
            .map(|_| dd_data::combat::text(raw, "spawn_target_actor_base_class_id"))
            .transpose()?.filter(|id| !id.is_empty());
        let targets = if let Some(family) = family {
            let mut matches = Vec::new();
            for side in [crate::battle_state::Side::Heroes, crate::battle_state::Side::Monsters] {
                matches.extend(state.actors.iter().filter(|actor|
                    actor.key.side == side && actor.definition.mechanics.family == family).map(|actor| actor.key));
            }
            matches
        } else {
            vec![key]
        };
        for target in targets {
            let roll = state.rng.draw("Battle", "spawn effect opportunity", Call::Uniform)?.parse::<f32>()?;
            crate::effect_dispatch::dispatch(state, game, skill, &crate::effects::Pending {
                name: effect.name.clone(), resolved_chance: None, individual_roll: false,
                performer: key, target, roll, critical: false, critical_multiplier: None,
            }, "Battle", true)?;
        }
    }
    Ok(())
}

fn birth_effect_rows(
    state: &BattleState, game: &GameData, class: &str, raw: &dd_data::darkest::Record, steam: bool,
) -> Result<Vec<Node>, String> {
    use dd_data::combat::text;
    let number = |key| crate::native_number::darkest(text(raw, key)?);
    let common = ["name", "target", "chance", "on_hit", "on_miss", "queue"];
    let target = text(raw, "target")?;
    if !matches!(target, "target" | "performer") || number("chance")? != 1.0 {
        return Err(format!("无法预测: {class} birth effect target/chance definition"));
    }
    if raw.param("riposte").is_some()
        && (steam || state.input_context.boss_rules() && class.starts_with("revenant_"))
    {
        let fields = ["riposte", "duration", "riposte_on_hit_chance_add", "riposte_on_miss_chance_add",
            "damage_low_multiply", "damage_high_multiply", "crit_chance_add"];
        if raw.params.iter().any(|param| !common.contains(&param.name.as_str())
            && !fields.contains(&param.name.as_str()))
            || number("riposte")? != 1.0 || number("duration")? != -1.0
        {
            return Err(format!("无法预测: {class} birth Riposte definition"));
        }
        return crate::riposte::buff_rows(raw, -1);
    }
    if steam && let Some(ids) = raw.param("buff_ids") {
        if raw.params.iter().any(|param| !common.contains(&param.name.as_str())
            && param.name != "buff_ids") || ids.values.is_empty()
        {
            return Err(format!("无法预测: {class} birth named Buff effect"));
        }
        return ids.values.iter().map(|id| birth_named_buff(game, &id.text)).collect();
    }
    if raw.params.iter().any(|param| !common.contains(&param.name.as_str())
        && !matches!(param.name.as_str(), "stealth" | "duration"))
        || target != "target" || number("stealth")? != 1.0
    {
        return Err(format!("无法预测: {class} birth effect definition"));
    }
    let duration = number("duration")?;
    if duration < 1.0 || duration.fract() != 0.0 || duration >= i32::MAX as f32 {
        return Err("无法预测: original birth stealth duration".into());
    }
    Ok(vec![crate::skill_buffs::stat_buff_node(43, "", 1.0, duration as i32, 1, 0, "")])
}

fn birth_named_buff(game: &GameData, id: &str) -> Result<Node, String> {
    let buff = dd_data::library::unique_json(&game.buffs, id, "original birth Buff")?;
    let fields = ["id", "stat_type", "stat_sub_type", "amount", "duration_type", "duration",
        "remove_if_not_active", "rule_type", "is_false_rule", "rule_data", "has_description",
        "is_clear_debuff_valid"];
    let (stat, subtype, rule, remove_inactive) = match (
        buff["stat_type"].as_str(), buff["stat_sub_type"].as_str(), buff["rule_type"].as_str(),
    ) {
        (Some("damage_received_percent"), Some(""), Some("always")) => (28, "", 0, false),
        (Some("combat_stat_add"), Some("crit_chance"), Some("is_stealthed")) => (2, "crit_chance", 35, true),
        _ => return Err(format!("无法预测: {id} birth named Buff type or rule")),
    };
    if buff.as_object().ok_or("invalid original birth Buff")?.keys()
        .any(|key| !fields.contains(&key.as_str()))
        || buff["is_false_rule"] != false || buff["remove_if_not_active"] != remove_inactive
        || buff["rule_data"] != serde_json::json!({"float": 0, "string": ""})
    {
        return Err(format!("无法预测: {id} birth named Buff flags"));
    }
    let amount = buff["amount"].as_f64().map(|amount| amount as f32)
        .filter(|amount| amount.is_finite()).ok_or("invalid original birth Buff amount")?;
    let duration = buff.get("duration").map(|v| v.as_i64().and_then(|n| i32::try_from(n).ok())
        .ok_or("invalid original birth Buff duration")).transpose()?.filter(|n| *n > 0).unwrap_or(3);
    let clock = buff.get("duration_type").map(|v| v.as_str().ok_or("invalid original birth Buff clock"))
        .transpose()?.unwrap_or("after_turn");
    if !matches!(clock, "after_turn" | "combat_end") {
        return Err(format!("无法预测: {id} birth named Buff clock"));
    }
    let mut row = crate::skill_buffs::stat_buff_node(stat, subtype, amount, duration, 1, rule, "");
    row.at_mut("id")?.set(Value::String(id.into()))?;
    row.at_mut("duration_type")?.set(Value::String(clock.into()))?;
    row.at_mut("remove_if_not_active")?.set(Value::Bool(remove_inactive))?;
    if let Some(value) = buff.get("is_clear_debuff_valid") {
        row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(value.as_bool().ok_or("invalid original birth Buff cleanse flag")?))?;
    }
    if let Some(value) = buff.get("has_description") {
        row.at_mut("has_description")?.set(Value::Bool(value.as_bool().ok_or("invalid original birth Buff description flag")?))?;
    }
    Ok(row)
}

pub(crate) fn steam_scaled_class_hp(
    game: &GameData, doc: &dd_data::darkest::Document,
) -> Result<f32, String> {
    // SetClass starts from the original stat, before difficulty scaling or
    // integer conversion in the prepared monster definition.
    let stats = doc.records_keyed("stats").next().ok_or("missing original Monster stats")?;
    let hp = crate::native_number::darkest(dd_data::combat::text(stats, "hp")?)?;
    steam_scaled_hp(game, doc, hp)
}

pub(crate) fn steam_scaled_hp(
    game: &GameData, doc: &dd_data::darkest::Document, hp: f32,
) -> Result<f32, String> {
    let flags = doc.records_keyed("battle_modifier")
        .filter(|row| row.param("ignore_hp_scale").is_some())
        .map(|row| dd_data::combat::text(row, "ignore_hp_scale"))
        .collect::<Result<Vec<_>, _>>()?;
    match flags.as_slice() {
        [] | ["False" | "false"] => Ok(hp + hp * game.rules.new_game_plus_monster_max_hp_modifier as f32),
        ["True" | "true"] => Ok(hp),
        _ => Err("无法预测: invalid Monster HP scaling flag".into()),
    }
}

pub(crate) fn carry_health_death(
    state: &mut BattleState, game: &GameData, key: crate::battle_state::ActorKey,
    scripted_death_hp: Option<f32>,
) -> Result<bool, String> {
    if !state.input_context.boss_rules() { return Ok(false); }
    let mut enemies = crate::reinforcements::enemy_rows(state)?;
    let Some((actor, row)) = enemies.iter_mut().find(|(actor, _)| actor.key == key
        && actor.definition.mechanics.boss.death.carry_min.is_some()) else { return Ok(false); };
    if state.hp(key)? > 0.0 || !crate::monster_life::valid(state, game, actor)? {
        return Ok(false);
    }
    let doc = game.monster_document_ref(&actor.class)?;
    let death = doc.records_keyed("death_class").next().ok_or("missing health-carrying death class")?;
    let class = dd_data::combat::text(death, "monster_class_id")?;
    let next = crate::prepared_data::monster(game, class)?;
    let next_doc = game.monster_document_ref(class)?;
    let minimum = crate::native_number::darkest(dd_data::combat::text(death, "carry_over_hp_min_percent")?)?;
    if next.size != actor.definition.size || next_doc.records_keyed("death_class").next().is_some()
        || !actor.definition.mechanics.boss.death.change_effects.is_empty()
        || !(0.0..=1.0).contains(&minimum) || minimum == 0.0
    {
        return Err("无法预测: alternate health-carrying death class".into());
    }
    let maximum = if game.overlay.is_new_game_plus {
        steam_scaled_class_hp(game, &next_doc)?
    } else { next.stats.hp as f32 };
    let ratio = match scripted_death_hp {
        Some(hp) => {
            let old_max = crate::combat_stats::Resolver::new(game)?.hp_reaction_maximum(state, actor)?;
            (hp / old_max).max(minimum).min(1.0)
        }
        None => minimum,
    };
    let old_class = dd_data::dson013::hash(&actor.class);
    let Value::Uint32(damage) = *row.at("data/actor/damage_type")?.value()? else {
        return Err("invalid pre-change Monster damage type".into());
    };
    row.at_mut("data/monster_class")?.set(Value::String(class.into()))?;
    row.at_mut("data/previous_monster_class")?.set(Value::Uint32(old_class))?;
    row.at_mut("data/actor/name")?.set(Value::String(crate::native_localization::monster_name(state, game, class)?))?;
    row.at_mut("data/actor/current_hp")?.set(float(maximum * ratio))?;
    if state.steam_qualification.is_some() {
        // Steam's death class reset clears non-status Buffs, including
        // temporary stun resistance, while the body keeps its Buff GUID clock.
        crate::buffs::retain_death_class_statuses(row.at_mut("data/actor/buff_group")?)?;
    }
    row.at_mut("data/actor/performing_turn")?.set(Value::Uint32(0))?;
    initialize_cooldowns(row.at_mut("data/monster_brain")?, &next.skills)?;
    row.at_mut("data")?.children_mut()?.retain(|field| field.name != "death_class");
    actor.class = class.into();
    actor.definition = next;
    crate::reinforcements::store_enemies(state, enemies)?;
    crate::monster_life::replace_death_class(state, key, 0, damage)?;
    crate::raid_modifier011::clear_from_replaced_body(state, key);
    for slot in state.queue.iter_mut().filter(|slot| slot.actor == Some(key)) {
        slot.actor = None;
        slot.raw[..8].fill(0);
    }
    crate::initiative::save_queue_side(state, Side::Monsters)?;
    Ok(true)
}

/// Apply a set-monster-class effect that resets both HP and Buffs.
pub(crate) fn replace_class(
    state: &mut BattleState, game: &GameData, pending: &crate::effects::Pending,
) -> Result<crate::effects::Applied, String> {
    let raw = game.effect_source(&pending.name)?;
    let allowed = ["name", "target", "chance", "set_monster_class_id", "set_monster_class_reset_hp",
        "set_monster_class_ids", "set_monster_class_chances", "set_monster_class_reset_buffs",
        "on_hit", "on_miss", "queue", "apply_once"];
    let cocoon = state.input_context.boss_rules() && matches!(pending.name.as_str(),
        "baron_change_to_curtain" | "Cocoon Swap 1-3 baron" | "Cocoon Swap 2-3 baron" |
        "Cocoon Swap 1-3 group" | "Cocoon Swap 2-3 group");
    let class_flags = ["set_monster_class_clear_initative", "set_monster_class_reset_scale",
        "set_monster_class_clear_monster_brain_cooldowns"];
    let steam = state.steam_qualification.is_some();
    let set_flag = |key| -> Result<bool, String> {
        Ok(raw.param(key).is_some() && crate::effects::flag(raw, key)?)
    };
    let reset_hp = set_flag("set_monster_class_reset_hp")?;
    let reset_buffs = set_flag("set_monster_class_reset_buffs")?;
    let hero_change = steam && !cocoon && pending.performer.side == Side::Heroes
        && dd_data::combat::text(raw, "target")? == "target";
    let inline_change = hero_change || (steam && !cocoon && !reset_buffs
        && set_flag("set_monster_class_reset_scale")?
        && set_flag("set_monster_class_clear_monster_brain_cooldowns")?);
    if pending.target.side != Side::Monsters || pending.critical
        || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str())
            && !((cocoon || inline_change) && class_flags.contains(&param.name.as_str()))
            && !(inline_change && param.name == "set_monster_class_carry_over_hp_min_percent"))
    {
        return Err("无法预测: alternate Monster class replacement".into());
    }
    let threshold = pending.base_chance(raw)?;
    let accepted = threshold > pending.roll;
    if accepted {
        let class = if let Some(classes) = raw.param("set_monster_class_ids") {
            let chances = raw.param("set_monster_class_chances").ok_or("missing class change weights")?;
            if raw.param("set_monster_class_id").is_some()
                || classes.values.is_empty() || classes.values.len() != chances.values.len()
            {
                return Err("invalid Monster class change table".into());
            }
            let mut total = 0.0;
            let mut options = Vec::new();
            for (class, chance) in classes.values.iter().zip(&chances.values) {
                // The Steam class table reads scalars, including the numeric
                // prefix of a token with a percent suffix.
                let weight = if hero_change {
                    crate::native_number::darkest(chance.text.trim_end_matches('%'))?
                } else {
                    crate::native_number::darkest(&chance.text)?
                };
                if weight <= 0.0 { return Err("invalid Monster class change weight".into()); }
                total += weight;
                options.push((total, class.text.as_str()));
            }
            let sample = state.rng.draw("Battle", "Monster class change selection", Call::Uniform)?
                .parse::<f32>()? * if hero_change { 1.0 } else { total };
            options.iter().find(|(bound, _)| *bound > sample).or_else(|| options.last())
                .ok_or("Monster class draw outside table")?.1
        } else {
            if steam {
                // 4c8c53 samples the class vector even for a single authored ID.
                state.rng.draw("Battle", "Monster class change selection", Call::Uniform)?;
            }
            dd_data::combat::text(raw, "set_monster_class_id")?
        };
        let definition = crate::prepared_data::monster(game, class)?;
        let old_hp = state.hp(pending.target)?;
        let mut enemies = crate::reinforcements::enemy_rows(state)?;
        let (actor, old) = enemies.iter_mut().find(|(actor, _)| actor.key == pending.target)
            .ok_or("Monster class replacement actor absent")?;
        let old_size = actor.definition.size;
        if hero_change && definition.size > old_size && actor.hero.is_none() {
            // Even a replacement too large for the current body uses the
            // class selection draw above.
            return Ok(crate::effects::Applied { name: pending.name.clone(), target: pending.target,
                cached_roll: pending.roll, threshold, accepted: false,
                stress_before: None, stress_after: None, buff: None });
        }
        if (!hero_change && definition.size != old_size) || actor.hero.is_some() {
            return Err("无法预测: Monster class replacement changes formation layout".into());
        }
        let had_mode_guard = actor.definition.mechanics.boss.modes.iter()
            .any(|mode| !mode.guard_families.is_empty());
        let mode_guard = definition.mechanics.boss.modes.iter().find(|mode| mode.initial)
            .map(|mode| mode.guard_families.clone()).unwrap_or_default();
        let mut row = if reset_hp && !inline_change {
            if cocoon && let Some(rng) = state.input_context.auxiliary_rng.as_mut() {
                // The existing Actor queues class-change narration before
                // SetClass samples the new form's death class.
                rng.uniform();
            }
            let mut row = if steam {
                // 5fd930 reconfigures the existing body and reinitializes its
                // class/death-class fields. Its identity is never allocated again.
                class_spawn_node(state, game, class, actor.key.guid, true)?
            } else {
                ordinary_class_spawn_node(state, game, class, actor.key.guid)?
            };
            if steam {
                for field in ["buff_group_next_guid", "combat_ready"] {
                    let path = format!("data/actor/{field}");
                    row.at_mut(&path)?.set(old.at(&path)?.value()?.clone())?;
                }
            }
            for field in ["damage_source_type", "damage_source_data", "damage_type"] {
                let path = format!("data/actor/{field}");
                row.at_mut(&path)?.set(old.at(&path)?.value()?.clone())?;
            }
            if !reset_buffs {
                for field in ["buff_group", "actor_dot"] {
                    let path = format!("data/actor/{field}");
                    *row.at_mut(&path)? = old.at(&path)?.clone();
                }
                row.at_mut("data/actor/buff_group_next_guid")?
                    .set(old.at("data/actor/buff_group_next_guid")?.value()?.clone())?;
                for field in ["rounds_in_ranks", "check_round_ranks"] {
                    let path = format!("data/actor/{field}");
                    row.at_mut(&path)?.set(old.at(&path)?.value()?.clone())?;
                }
            }
            row
        } else if inline_change {
            let floor = raw.param("set_monster_class_carry_over_hp_min_percent")
                .map(|_| dd_data::combat::number(raw, "set_monster_class_carry_over_hp_min_percent"))
                .transpose()?.unwrap_or(0.0);
            let ordinary_corpse_definition = hero_change && actor.definition.corpse.is_some()
                && !actor.definition.mechanics.boss.death.transform_instead
                && actor.definition.mechanics.boss.death.carry_min.is_none();
            if !(0.0..=1.0).contains(&floor) || !old_hp.is_finite() || old_hp <= 0.0 || actor.is_corpse()
                || old.at("data/death_class").is_ok() && !ordinary_corpse_definition
            {
                return Err("无法预测: alternate living Monster class change".into());
            }
            if let Some(rng) = state.input_context.auxiliary_rng.as_mut() {
                rng.uniform();
            }
            let born = class_spawn_node(state, game, class, actor.key.guid, true)?;
            let Value::Float32 { bits, .. } = born.at("data/actor/current_hp")?.value()? else {
                return Err("Invalid replacement Monster maximum HP".into());
            };
            let mut form = actor.clone();
            form.class = class.to_owned();
            form.definition = definition.clone();
            let maximum = if !hero_change || reset_buffs || definition.skills.is_empty() {
                f32::from_bits(*bits)
            } else {
                crate::combat_stats::Resolver::new(game)?.hp_reaction_maximum(state, &form)?
            };
            // This flag combination retains absolute HP up to the new
            // maximum, or resets HP when explicitly requested.
            let hp = if reset_hp { maximum } else { old_hp.min(maximum) };
            let mut row = old.clone();
            row.at_mut("data/monster_class")?.set(Value::String(class.into()))?;
            row.at_mut("data/actor/current_hp")?.set(float(hp))?;
            for field in ["name", "current_mode_id"] {
                let path = format!("data/actor/{field}");
                row.at_mut(&path)?.set(born.at(&path)?.value()?.clone())?;
            }
            if reset_buffs {
                for field in ["buff_group", "actor_dot"] {
                    let path = format!("data/actor/{field}");
                    *row.at_mut(&path)? = born.at(&path)?.clone();
                }
            }
            if set_flag("set_monster_class_clear_monster_brain_cooldowns")? {
                initialize_cooldowns(row.at_mut("data/monster_brain")?, &definition.skills)?;
            }
            let fields = row.at_mut("data")?.children_mut()?;
            fields.retain(|node| node.name != "death_class");
            if let Ok(death_class) = born.at("data/death_class") {
                fields.push(death_class.clone());
            }
            row
        } else {
            if actor.definition.mechanics.family != definition.mechanics.family
                || actor.definition.corpse != definition.corpse || reset_hp || reset_buffs
            {
                return Err("无法预测: alternate retained Monster class state".into());
            }
            let mut row = old.clone();
            row.at_mut("data/monster_class")?.set(Value::String(class.into()))?;
            row.at_mut("data/actor/performing_turn")?.set(Value::Uint32(0))?;
            initialize_cooldowns(row.at_mut("data/monster_brain")?, &definition.skills)?;
            row
        };
        if cocoon {
            for field in ["buff_group_next_guid", "rounds_in_ranks", "check_round_ranks",
                "combat_ready", "colour_variation"] {
                let path = format!("data/actor/{field}");
                row.at_mut(&path)?.set(old.at(&path)?.value()?.clone())?;
            }
            let cooldown_flag = "set_monster_class_clear_monster_brain_cooldowns";
            if raw.param(cooldown_flag).is_some() && !crate::effects::flag(raw, cooldown_flag)? {
                let read = |row: &Node| -> Result<std::collections::BTreeMap<u32, u32>, String> {
                    let path = "data/monster_brain";
                    let Value::Words(keys) = row.at(&format!("{path}/skill_cooldown_keys"))?.value()? else {
                        return Err("cocoon cooldown keys type".into());
                    };
                    let Value::Words(values) = row.at(&format!("{path}/skill_cooldown_values"))?.value()? else {
                        return Err("cocoon cooldown values type".into());
                    };
                    if keys.len() != values.len() { return Err("cocoon cooldown column sizes differ".into()); }
                    Ok(keys.iter().copied().zip(values.iter().copied()).collect())
                };
                let mut values = read(old)?;
                values.extend(read(&row)?);
                let brain = row.at_mut("data/monster_brain")?;
                brain.at_mut("skill_cooldown_keys")?.set(Value::Words(values.keys().copied().collect()))?;
                brain.at_mut("skill_cooldown_values")?.set(Value::Words(values.values().copied().collect()))?;
            }
        }
        row.at_mut("data/can_spawn_loot")?.set(old.at("data/can_spawn_loot")?.value()?.clone())?;
        let fields = row.at_mut("data")?.children_mut()?;
        fields.retain(|field| field.name != "previous_monster_class_hp");
        let brain = fields.iter().position(|field| field.name == "monster_brain").ok_or("replacement brain absent")?;
        fields.insert(brain, Node::primitive("previous_monster_class_hp", float(old_hp)));
        if steam {
            let hash = match row.at("data/death_class/monster_class_id") {
                Ok(field) => match field.value()? {
                    Value::Uint32(hash) => *hash,
                    _ => return Err("invalid replacement Monster death class hash".into()),
                },
                Err(_) => 0,
            };
            let Value::Uint32(damage) = *row.at("data/actor/damage_type")?.value()? else {
                return Err("invalid replacement Monster damage type".into());
            };
            crate::monster_life::refresh_death_class(state, actor.key, hash, damage)?;
        }
        let shrink = definition.size < old_size;
        actor.definition = definition;
        actor.class = class.into();
        *old = row;
        if reset_buffs { state.live_runtime_buffs.remove(&pending.target); }
        if shrink {
            state.input_context.replacement_ranks_dirty = true;
        }
        if state.input_context.replacement_ranks_dirty {
            crate::reinforcements::store_enemies_at_current_ranks(state, enemies)?;
        } else {
            crate::reinforcements::store_enemies(state, enemies)?;
        }
        if (cocoon || inline_change) && set_flag("set_monster_class_clear_initative")? {
            // The in-flight action still owns the current slot. Steam's
            // after-turn mode/aura callback sees the transformed
            // Monster there, while its other initiatives are cleared.
            let cursor = state.context.cursor as usize;
            for (index, slot) in state.queue.iter_mut().enumerate() {
                if slot.actor == Some(pending.target) && !(steam && index == cursor) {
                    slot.actor = None;
                    slot.raw[..8].fill(0);
                }
            }
            crate::initiative::save_queue_side(state, Side::Monsters)?;
        }
        if had_mode_guard {
            crate::guarding::clear(state, pending.target, Some(pending.target.guid))?;
        }
        if !mode_guard.is_empty() {
            crate::guarding::install_mode_guards(state, pending.target, &mode_guard)?;
        }
        if !steam && raw.param("set_monster_class_ids").is_none() {
            state.rng.draw("Battle", "Monster class-change callback", Call::Uniform)?;
        }
    }
    Ok(crate::effects::Applied { name: pending.name.clone(), target: pending.target,
        cached_roll: pending.roll, threshold, accepted, stress_before: None, stress_after: None, buff: None })
}

pub(crate) fn initialize_cooldowns(brain: &mut Node, skills: &[dd_data::combat::Skill]) -> Result<(), String> {
    set_starting_cooldowns(brain, skills, true)
}

fn set_starting_cooldowns(
    brain: &mut Node, skills: &[dd_data::combat::Skill], clear: bool,
) -> Result<(), String> {
    let starting = skills.iter().filter_map(|skill| {
        let cooldown = skill.tactical.boss.starting_cooldown;
        (cooldown != 0).then(|| (dd_data::dson013::hash(&skill.id), cooldown))
    });
    update_cooldowns(brain, starting, clear)
}

fn update_cooldowns(
    brain: &mut Node, starting: impl Iterator<Item = (u32, u32)>, clear: bool,
) -> Result<(), String> {
    let mut cooldowns = std::collections::BTreeMap::new();
    if !clear {
        let (Value::Words(keys), Value::Words(values)) = (
            brain.at("skill_cooldown_keys")?.value()?,
            brain.at("skill_cooldown_values")?.value()?,
        ) else {
            return Err("invalid Monster cooldown columns".into());
        };
        if keys.len() != values.len() {
            return Err("mismatched Monster cooldown columns".into());
        }
        cooldowns.extend(keys.iter().copied().zip(values.iter().copied()));
    }
    cooldowns.extend(starting);
    brain.at_mut("skill_cooldown_keys")?.set(Value::Words(cooldowns.keys().copied().collect()))?;
    brain.at_mut("skill_cooldown_values")?.set(Value::Words(cooldowns.values().copied().collect()))
}

pub(crate) fn validate_death_phase(
    actor: &crate::battle_state::Actor, skill: &dd_data::combat::Skill,
) -> Result<(), String> {
    let definition = &actor.definition.mechanics.boss.death;
    if !definition.transform_instead || definition.carry_min.is_some() || definition.previous_hp
        || !skill.target.friendly || !skill.target.ranks.is_empty()
        || skill.effects.iter().any(|effect| !["kill_self_queued", "kill_performer_group_other",
                 "Clear Marked Target"].contains(&effect.name.as_str()))
        || !skill.effects.iter().any(|effect| effect.name == "kill_self_queued")
        || !skill.effects.iter().any(|effect| effect.name == "kill_performer_group_other")
    {
        return Err("无法预测: alternate post-death phase action".into());
    }
    Ok(())
}

/// Replace the phase carrier under its original GUID. Steam settles the
/// other actors through their own death callbacks before this replacement.
pub(crate) fn death_phase(
    state: &mut BattleState, game: &GameData, actor: &crate::battle_state::Actor,
    skill: &dd_data::combat::Skill,
) -> Result<(), String> {
    use dd_data::combat::text;
    validate_death_phase(actor, skill)?;
    let definition = &actor.definition.mechanics.boss.death;
    let doc = game.monster_document_ref(&actor.class)?;
    let death = doc.records_keyed("death_class").next().ok_or("missing class transition definition")?;
    let class = text(death, "monster_class_id")?;
    let new_definition = crate::prepared_data::monster(game, class)?;
    let steam = state.input_context.steam_boss_rules;
    let mut enemies = crate::reinforcements::enemy_rows(state)?;
    let index = enemies.iter().position(|(target, _)| target.key == actor.key)
        .ok_or("phase carrier absent")?;
    let old = &enemies[index].1;
    for (other, row) in enemies.iter().filter(|(target, _)| !steam && target.key != actor.key) {
        let death_damage_hits_living = other.definition.mechanics.boss.death_damage.as_ref()
            .is_some_and(|(family, _)| enemies.iter().any(|(target, _)| target.key != other.key
                && target.definition.mechanics.family == *family
                && state.hp(target.key).is_ok_and(|hp| hp > 0.0)));
        if other.hero.is_some() || row.at("data/can_spawn_loot")?.value()? != &Value::Bool(false)
            || row.at("data")?.children()?.iter().any(|field| field.name == "death_class")
            || death_damage_hits_living
        {
            return Err("无法预测: phase action destroys linked enemies with further callbacks".into());
        }
    }
    if !steam && skill.effects.iter().any(|effect| effect.name == "Clear Marked Target")
        && crate::combat_stats::Resolver::new(game)?.status(state, actor, "tagged")?
    {
        return Err("无法预测: phase action clears an existing Monster mark".into());
    }
    let mut row = class_spawn_node(state, game, class, actor.key.guid, state.steam_qualification.is_some())?;
    if !steam {
        row.at_mut("data/previous_monster_class")?.set(Value::Uint32(dd_data::dson013::hash(&actor.class)))?;
    }
    for field in ["buff_group", "actor_dot"] {
        let path = format!("data/actor/{field}");
        *row.at_mut(&path)? = old.at(&path)?.clone();
    }
    if steam {
        crate::buffs::retain_death_class_statuses(row.at_mut("data/actor/buff_group")?)?;
    }
    for field in ["buff_group_next_guid", "rounds_in_ranks", "check_round_ranks"] {
        let path = format!("data/actor/{field}");
        row.at_mut(&path)?.set(old.at(&path)?.value()?.clone())?;
    }
    row.at_mut("data/can_spawn_loot")?.set(old.at("data/can_spawn_loot")?.value()?.clone())?;
    for (field, value) in [("damage_source_data", actor.key.guid), ("damage_source_type", 10), ("damage_type", 14)] {
        row.at_mut(&format!("data/actor/{field}"))?.set(Value::Uint32(value))?;
    }
    let death_hash = match row.at("data/death_class/monster_class_id") {
        Ok(field) => match field.value()? {
            Value::Uint32(hash) => *hash,
            _ => return Err("invalid replacement death class hash".into()),
        },
        Err(_) => 0,
    };
    crate::monster_life::replace_death_class(state, actor.key, death_hash, 14)?;
    let mut next = enemies[index].0.clone();
    next.definition = new_definition;
    next.class = class.to_owned();
    if steam {
        enemies[index] = (next, row);
    } else {
        enemies = vec![(next, row)];
    }
    crate::reinforcements::store_enemies(state, enemies)?;
    for slot in state.queue.iter_mut().filter(|slot| {
        slot.actor.is_some_and(|key| key == actor.key || !steam && key.side == Side::Monsters)
    }) {
        slot.actor = None;
        slot.raw[..8].fill(0);
    }
    crate::initiative::save_queue_side(state, Side::Monsters)?;
    for effect in &definition.change_effects {
        let raw = game.effect_source(&effect.name)?;
        if raw.param("summon_monsters").is_none() {
            return Err("无法预测: post-death phase effect outside group summon".into());
        }
        let roll = state.rng.draw("Rules", "Monster change-class effect chance", Call::Uniform)?.parse::<f32>()?;
        if crate::native_number::darkest(text(raw, "chance")?)? > roll {
            let count = text(raw, "summon_count")?.parse::<usize>().map_err(|error| error.to_string())?;
            if !(1..=4).contains(&count) { return Err("invalid phase summon count".into()); }
            crate::reinforcements::summon_many(state, game, actor.key, raw, count, false, None)?;
        }
    }
    Ok(())
}

pub(crate) fn farm_crystal_replacement(
    state: &mut BattleState, game: &GameData, actor: &crate::battle_state::Actor,
    old: &Node, class: &str,
) -> Result<Node, String> {
    let mut row = class_spawn_node(state, game, class, actor.key.guid, true)?;
    for field in ["damage_source_type", "damage_source_data", "damage_type", "combat_ready",
        "buff_group_next_guid", "rounds_in_ranks", "check_round_ranks"] {
        let path = format!("data/actor/{field}");
        row.at_mut(&path)?.set(old.at(&path)?.value()?.clone())?;
    }
    row.at_mut("data/can_spawn_loot")?.set(old.at("data/can_spawn_loot")?.value()?.clone())?;
    let data = row.at_mut("data")?.children_mut()?;
    let brain = data.iter().position(|field| field.name == "monster_brain").ok_or("Farm crystal brain absent")?;
    data.insert(brain, Node::primitive("previous_monster_class_hp", float(state.hp(actor.key)?)));
    let Value::Uint32(damage) = *row.at("data/actor/damage_type")?.value()? else {
        return Err("invalid Farm crystal damage source".into());
    };
    // The Farm corpse conversion calls SetClass on the existing Monster.
    // The old damage kind and critical hit flag are still Actor state.
    crate::monster_life::refresh_death_class(state, actor.key, 0, damage)?;
    state.input_context.monster_death_class_changes += 1;
    Ok(row)
}

#[test]
fn shape_keeps_previous_cooldowns_and_birth_resets_them() {
    let mut brain = Node::object("monster_brain", vec![
        Node::primitive("skill_cooldown_keys", Value::Words(vec![1, 2])),
        Node::primitive("skill_cooldown_values", Value::Words(vec![3, 4])),
    ]);
    let starting = [(2, 6), (3, 5)];
    update_cooldowns(&mut brain, starting.into_iter(), false).unwrap();
    assert_eq!(brain.at("skill_cooldown_keys").unwrap().value().unwrap(), &Value::Words(vec![1, 2, 3]));
    assert_eq!(brain.at("skill_cooldown_values").unwrap().value().unwrap(), &Value::Words(vec![3, 6, 5]));
    update_cooldowns(&mut brain, starting.into_iter(), true).unwrap();
    assert_eq!(brain.at("skill_cooldown_keys").unwrap().value().unwrap(), &Value::Words(vec![2, 3]));
    assert_eq!(brain.at("skill_cooldown_values").unwrap().value().unwrap(), &Value::Words(vec![6, 5]));
}

pub(crate) fn pre_round_shapes(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    if !state.actors.iter().any(|actor| actor.definition.mechanics.boss.shifter.is_some()) {
        return crate::shared_health::synchronize(state);
    }
    if !state.input_context.steam_boss_rules && state.steam_qualification.is_none() {
        return Err("无法预测: shape change outside the Steam Boss round".into());
    }
    let mut enemies = crate::reinforcements::enemy_rows(state)?;
    let mut replacements = Vec::new();
    for (index, (actor, row)) in enemies.iter_mut().enumerate() {
        let Some(shifter) = &actor.definition.mechanics.boss.shifter else { continue; };
        if actor.hero.is_some() || state.hp(actor.key)? <= 0.0 {
            return Err("无法预测: shape change of nonliving or controlled Monster".into());
        }
        let field = row.at_mut("data/shape_shifter/round_counter")?;
        let Value::Uint32(counter) = field.value()? else {
            return Err("invalid native shape-shifter counter".into());
        };
        let elapsed = counter.checked_add(1).ok_or("native shape-shifter counter overflow")?;
        field.set(Value::Uint32(elapsed))?;
        if elapsed < shifter.frequency {
            continue;
        }
        let mut total = 0.0f32;
        let mut choices = Vec::new();
        for form in &shifter.forms {
            if !form.ranks.iter().any(|rank| actor.formation_mask & (1 << (rank - 1)) != 0) {
                continue;
            }
            total += form.choice.weight as f32;
            choices.push((total, form.choice.class.as_str()));
        }
        if choices.is_empty() {
            continue;
        }
        let roll = state.rng.draw("Battle", "pre-round shape choice (5fede2)", Call::Uniform)?
            .parse::<f32>()? * total;
        let class = choices.iter().find(|(bound, _)| *bound > roll).or_else(|| choices.last())
            .ok_or("shape choice missing")?.1;
        field.set(Value::Uint32(0))?;
        if dd_data::dson013::hash(class) != dd_data::dson013::hash(&actor.class) {
            replacements.push((index, class.to_owned()));
        }
    }
    // Finish every rank-filtered selection against the original party first.
    for (index, class) in replacements {
        let (actor, row) = &mut enemies[index];
        let class = class.as_str();
        let definition = crate::prepared_data::monster(game, class)?;
        let old = &actor.definition;
        if definition.size != old.size || definition.mechanics.lifecycle.turns != old.mechanics.lifecycle.turns
            || definition.corpse.is_some() || row.at("data/death_class").is_ok()
            || !definition.mechanics.boss.modes.is_empty() || !definition.mechanics.lifecycle.spawn.is_empty()
            || definition.mechanics.lifecycle.lifetime != old.mechanics.lifecycle.lifetime
            || game.monster_document_ref(class)?.records_keyed("death_class").next().is_some()
        {
            return Err("无法预测: alternate native body shape replacement".into());
        }
        let hp = state.hp(actor.key)?;
        actor.class = class.into();
        actor.definition = definition;
        let maximum = crate::combat_stats::Resolver::new(game)?.hp_reaction_maximum(state, actor)?;
        row.at_mut("data/actor/current_hp")?.set(float(hp.min(maximum)))?;
        set_starting_cooldowns(row.at_mut("data/monster_brain")?, &actor.definition.skills, false)?;
        row.at_mut("data/monster_class")?.set(Value::String(class.into()))?;
        row.at_mut("data/actor/name")?.set(Value::String(crate::native_localization::monster_name(state, game, class)?))?;
        row.at_mut("data/actor/performing_turn")?.set(Value::Uint32(0))?;
        let data = row.at_mut("data")?.children_mut()?;
        data.retain(|child| child.name != "previous_monster_class_hp"
            && (child.name != "shape_shifter" || actor.definition.mechanics.boss.shifter.is_some()));
        let brain = data.iter().position(|child| child.name == "monster_brain")
            .ok_or("shape replacement brain absent")?;
        data.insert(brain, Node::primitive("previous_monster_class_hp", float(hp)));
    }
    crate::reinforcements::store_enemies_at_current_ranks(state, enemies)?;
    crate::shared_health::synchronize(state)
}

pub(crate) fn is_hatching_curtain(actor: &crate::battle_state::Actor) -> bool {
    matches!(actor.class.as_str(), "curtain_E" | "curtain_F" | "curtain_G"
        | "curtain_H" | "curtain_I" | "curtain_J")
}

pub(crate) fn can_hatch(
    state: &BattleState, game: &GameData, actor: &crate::battle_state::Actor,
) -> Result<bool, String> {
    if !state.input_context.steam_boss_rules || !is_hatching_curtain(actor)
        || state.input_context.linked_deaths.contains(&actor.key)
    {
        return Ok(false);
    }
    crate::monster_life::valid(state, game, actor)
}

pub(crate) fn pending_death_class(
    state: &BattleState, game: &GameData, actor: &crate::battle_state::Actor,
) -> Result<bool, String> {
    if can_hatch(state, game, actor)? {
        return Ok(true);
    }
    if state.input_context.boss_rules() && actor.definition.mechanics.boss.death.carry_min.is_some() {
        return crate::monster_life::valid(state, game, actor);
    }
    Ok(false)
}

pub(crate) fn hatch_after_death(
    state: &mut BattleState, game: &GameData, key: crate::battle_state::ActorKey,
) -> Result<bool, String> {
    let Some(actor) = state.actors.iter().find(|actor| actor.key == key) else {
        return Ok(false);
    };
    if !can_hatch(state, game, actor)? {
        return Ok(false);
    }
    let mut enemies = crate::reinforcements::enemy_rows(state)?;
    let (actor, old) = enemies.iter_mut().find(|(actor, _)| actor.key == key)
        .ok_or("hatching Monster missing from physical formation")?;
    let doc = game.monster_document_ref(&actor.class)?;
    let rule = doc.records_keyed("death_class").next().ok_or("curtain hatch rule absent")?;
    let Value::Uint32(hash) = *old.at("data/death_class/monster_class_id")?.value()? else {
        return Err("curtain hatch identity type".into());
    };
    let class = if let Some(options) = rule.param("random_monster_class_ids") {
        options.values.iter().find(|class| dd_data::dson013::hash(&class.text) == hash)
            .map(|class| class.text.as_str()).ok_or("curtain hatch class outside original table")?
    } else {
        dd_data::combat::text(rule, "monster_class_id")?
    };
    let definition = crate::prepared_data::monster(game, class)?;
    if definition.size != actor.definition.size {
        return Err("curtain hatch class changed formation width".into());
    }
    if let Some(rng) = state.input_context.auxiliary_rng.as_mut() {
        // OnDeathFinish requests the same class-change narration.
        rng.uniform();
    }
    let mut row = class_spawn_node(state, game, class, actor.key.guid, true)?;
    for field in ["combat_ready", "buff_group_next_guid", "rounds_in_ranks", "check_round_ranks",
        "damage_source_data", "damage_source_type", "damage_type"]
    {
        let path = format!("data/actor/{field}");
        row.at_mut(&path)?.set(old.at(&path)?.value()?.clone())?;
    }
    let path = "data/actor/buff_group";
    *row.at_mut(path)? = old.at(path)?.clone();
    crate::buffs::retain_death_class_statuses(row.at_mut(path)?)?;
    row.at_mut("data/can_spawn_loot")?.set(old.at("data/can_spawn_loot")?.value()?.clone())?;
    if actor.definition.mechanics.boss.death.previous_hp {
        row.at_mut("data/actor/current_hp")?.set(old.at("data/previous_monster_class_hp")?.value()?.clone())?;
    }
    if rule.param("clear_monster_brain_cooldowns").is_some()
        && !crate::effects::flag(rule, "clear_monster_brain_cooldowns")?
    {
        *row.at_mut("data/monster_brain")? = old.at("data/monster_brain")?.clone();
    }
    let death_hash = row.at("data/death_class/monster_class_id").ok()
        .map(|field| match field.value()? {
            Value::Uint32(hash) => Ok(*hash),
            _ => Err("invalid hatched Monster death class hash".to_string()),
        }).transpose()?.unwrap_or(0);
    let Value::Uint32(damage) = *row.at("data/actor/damage_type")?.value()? else {
        return Err("invalid curtain final damage type".into());
    };
    crate::monster_life::refresh_death_class(state, actor.key, death_hash, damage)?;
    state.input_context.monster_death_class_changes += 1;
    state.live_runtime_buffs.remove(&actor.key);
    actor.class = class.to_owned();
    actor.definition = definition;
    *old = row;
    crate::reinforcements::store_enemies(state, enemies)?;
    for slot in state.queue.iter_mut().filter(|slot| slot.actor == Some(key)) {
        slot.actor = None;
        slot.raw[..8].fill(0);
    }
    crate::initiative::save_queue_side(state, Side::Monsters)?;
    Ok(true)
}
