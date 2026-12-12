//! Original overstress generation and bounded Resolve Timelines.
//! No native result is an input. Other transitions explicitly refuse.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
    trait_history::PermanentBuff,
};
use dd_data::combat::{GameData, Skill};
use dd_rng_exact::trace::Call;

pub(crate) fn supports_virtue(state: &BattleState, game: &GameData, id: &str) -> bool {
    id == "stalwart" || steam_trait_kind(state, game, id, "virtue")
}

fn steam_trait_kind(state: &BattleState, game: &GameData, id: &str, kind: &str) -> bool {
    state.steam_qualification.is_some()
        && game.traits.get(id).is_some_and(|row| row["overstress_type"] == kind)
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingVirtue {
    hero: crate::battle_state::ActorKey,
    kind: String,
    buffs: Vec<String>,
    // Legacy internal name; an affliction uses its own pending callbacks.
    affliction: bool,
    severity: u32,
}

pub(crate) fn has_pending(state: &BattleState, hero: crate::battle_state::ActorKey) -> bool {
    (state.input_context.stop_at_settlement || state.steam_qualification.is_some())
        && pending_trait(state, hero).is_some()
}

fn pending_trait(state: &BattleState, hero: crate::battle_state::ActorKey) -> Option<&PendingVirtue> {
    state.input_context.pending_virtue.iter().chain(&state.input_context.queued_resolves)
        .find(|pending| pending.hero == hero)
}

fn clear_pending(state: &mut BattleState, hero: crate::battle_state::ActorKey) {
    if state.input_context.pending_virtue.as_ref().is_some_and(|plan| plan.hero == hero) {
        state.input_context.pending_virtue = None;
    }
    state.input_context.queued_resolves.retain(|plan| plan.hero != hero);
}

pub(crate) fn has_pending_resolves(state: &BattleState) -> bool {
    state.input_context.pending_virtue.is_some() || !state.input_context.queued_resolves.is_empty()
}

fn uniform(
    state: &mut BattleState,
    stream: &str,
    label: impl std::fmt::Display,
) -> Result<f32, String> {
    state
        .rng
        .draw(stream, label, Call::Uniform)?
        .parse::<f32>()
        .map_err(|e| e.to_string())
}
fn set_stress(state: &mut BattleState, hero: &Actor, value: f32) -> Result<(), String> {
    state.properties.set(
        &hero.document,
        &format!("{}/m_Stress", hero.path),
        Value::Float32 {
            bits: value.to_bits(),
            value: f64::from(value),
        },
    )
}

fn expire_virtue(state: &mut BattleState, hero: &Actor) -> Result<(), String> {
    let history = state.input_context.trait_history.as_mut()
        .and_then(|state| state.heroes_mut().iter_mut().find(|entry| entry.actor == hero.key))
        .ok_or("无法预测: expiring virtue lacks history")?;
    history.permanent_virtue_buffs.clear();
    clear_pending(state, hero.key);
    state.properties.set(
        &hero.document, &format!("{}/virtue_type_id", hero.path), Value::String(String::new()),
    )?;
    set_stress(state, hero, 0.0)
}
/// Pass and stall pressure have no incoming Skill. Reuse the native
/// Resolve scheduler when their pressure crosses the same Hero boundary.
pub(crate) fn add_contextless_pressure(
    state: &mut BattleState, game: &GameData, hero: &Actor, amount: f32,
) -> Result<(), String> {
    add_pressure(state, game, None, hero, amount)
}

pub(crate) fn add_pressure(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, hero: &Actor, amount: f32,
) -> Result<(), String> {
    if state.steam_qualification.is_some() && state.route_loot.is_some() {
        return add_steam_pressure(state, game, skill, hero, amount);
    }
    let before = state.properties.float(&hero.document, &format!("{}/m_Stress", hero.path))?;
    let after = before + amount;
    if !after.is_finite() || amount < 0.0 {
        return Err("无法预测: invalid Hero pressure".into());
    }
    if after >= 200.0 {
        return Err("无法预测: Hero pressure heart-attack boundary".into());
    }
    let mut has_trait = false;
    for field in ["affliction_type_id", "virtue_type_id"] {
        let Value::String(id) = state.properties.value(&hero.document, &format!("{}/{field}", hero.path))? else {
            return Err("invalid Hero stress trait field".into());
        };
        has_trait |= !id.is_empty();
    }
    let onset = after >= 100.0 && !has_trait && !has_pending(state, hero.key);
    if onset && before >= 100.0 {
        return Err("无法预测: unresolved Hero already at the stress threshold".into());
    }
    set_stress(state, hero, after)?;
    if onset {
        begin_pending_with(state, game, skill, hero)?;
    }
    Ok(())
}

fn add_steam_pressure(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, hero: &Actor, amount: f32,
) -> Result<(), String> {
    if !amount.is_finite() || amount < 0.0 {
        return Err("无法预测: invalid Hero pressure".into());
    }
    if amount == 0.0 || crate::lifecycle::hero_is_dead(state, hero)? {
        return Ok(());
    }
    let before = state.properties.float(&hero.document, &format!("{}/m_Stress", hero.path))?;
    let after = before + amount;
    if !after.is_finite() {
        return Err("无法预测: invalid Hero pressure".into());
    }
    let Value::String(affliction) = state.properties.value(
        &hero.document, &format!("{}/affliction_type_id", hero.path),
    )? else { return Err("invalid Hero affliction field".into()); };
    let Value::String(virtue) = state.properties.value(
        &hero.document, &format!("{}/virtue_type_id", hero.path),
    )? else { return Err("invalid Hero virtue field".into()); };
    let afflicted = !affliction.is_empty();
    let virtued = !virtue.is_empty();
    if afflicted && virtued {
        return Err("无法预测: simultaneous Hero affliction and virtue".into());
    }
    let pending = pending_trait(state, hero.key);
    // The virtue branch checks both the active and pending slots before the
    // Resolve cap. With virtue loss disabled those slots instead hold at 100.
    if game.rules.stress.virtue_can_lose_from_stress
        && (virtued || pending.is_some_and(|trait_plan| !trait_plan.affliction))
    {
        if after < 200.0 {
            return set_stress(state, hero, after);
        }
        if hero.hero_skill_rank_override != Some(0) || virtued && !supports_virtue(state, game, virtue) {
            return Err("无法预测: unsupported virtue expiration at maximum stress".into());
        }
        return expire_virtue(state, hero);
    }
    if virtued || pending.is_some() {
        return set_stress(state, hero, after.min(100.0));
    }
    if afflicted && after >= 200.0 {
        set_stress(state, hero, 200.0)?;
        return if before < 200.0 { crate::death_door::heart_attack(state, game, hero) } else { Ok(()) };
    }
    set_stress(state, hero, after)?;
    let after = if !afflicted && after >= 100.0 {
        // Resolve reads the incoming pressure before its pending trait caps it.
        begin_pending_with(state, game, skill, hero)?;
        100.0
    } else {
        after
    };
    if hero.key.side == Side::Monsters
        && [50.0, 75.0, 90.0].into_iter().any(|threshold| before < threshold && after > threshold)
        && let Some(rng) = state.input_context.auxiliary_rng.as_mut()
    {
        rng.uniform();
    }
    Ok(())
}

/// Counts absent from SaveHero remain unknown. Return a choice only when all
/// nonnegative history allocations within the proved bound select that row.
fn certain_choice(weights: &[f32], unknown: u32, sample: f32) -> Result<usize, String> {
    if weights.is_empty()
        || !sample.is_finite()
        || !(0.0..=1.0).contains(&sample)
        || weights.iter().any(|w| !w.is_finite() || *w <= 0.0)
    {
        return Err("无法预测: invalid bounded virtue selection".into());
    }
    let sum: f32 = weights.iter().sum();
    if unknown == 0 {
        let threshold = sum * sample;
        let mut cumulative = 0.0;
        for (i, weight) in weights.iter().enumerate() {
            cumulative += weight;
            if cumulative > threshold {
                return Ok(i);
            }
        }
        return Ok(weights.len() - 1);
    }
    // Integral positive weights and totals <=2^24 make native f32 additions
    // exact for every permitted allocation. Multiplication is monotone, so
    // these rounded native thresholds enclose every possible threshold.
    let max_sum = f64::from(sum) + f64::from(unknown);
    if weights.iter().any(|w| w.fract() != 0.0) || max_sum > 16_777_216.0 {
        return Err("无法预测: nonintegral or oversized bounded virtue weights".into());
    }
    let min_threshold = sum * sample;
    let max_threshold = max_sum as f32 * sample;
    let mut prefix = 0.0;
    for (i, weight) in weights.iter().enumerate() {
        let max_before = if i == 0 { 0.0 } else { prefix + unknown as f32 };
        prefix += weight;
        if max_before <= min_threshold && (prefix > max_threshold || i == weights.len() - 1) {
            return Ok(i);
        }
    }
    Err("无法预测: virtue choice depends on uncaptured trait history".into())
}
pub(crate) fn require_history(state: &BattleState, hero: &Actor) -> Result<(), String> {
    let histories = state
        .input_context
        .trait_history
        .as_ref()
        .ok_or("无法预测: resolve requires proved unsaved trait history")?;
    let entry = histories
        .heroes
        .iter()
        .find(|h| h.actor == hero.key)
        .ok_or("无法预测: resolve Hero absent from trait history")?;
    if !entry.permanent_virtue_buffs.is_empty() {
        return Err("无法预测: repeated virtue permanent-Buff removal not aligned".into());
    }
    Ok(())
}

fn begin_affliction(state: &mut BattleState, game: &GameData, hero: &Actor) -> Result<(), String> {
    let history = state.input_context.trait_history.as_ref().unwrap();
    if history.unobserved_count_upper_bound != 0 {
        return Err("无法预测: generated affliction transition not aligned".into());
    }
    let observed = &history
        .heroes
        .iter()
        .find(|h| h.actor == hero.key)
        .unwrap()
        .afflictions;
    let library = dd_data::library::json_library_arc(
        &game.overlay,
        "shared/trait/",
        "trait_library.json",
        "traits",
    )?;
    let (definitions, order) = &*library;
    let mut choices = vec![];
    for id in order {
        let raw = dd_data::library::unique_json(definitions, id, "affliction generation")?;
        if raw["overstress_type"] != "affliction" || raw["is_generated"] == false {
            continue;
        }
        if raw["is_generated"] != true {
            return Err("无法预测: affliction generation flag".into());
        }
        if let Some(required) = raw.get("required_dungeon_history") {
            let required = required
                .as_array()
                .ok_or("无法预测: affliction dungeon history list")?;
            if !required.is_empty() {
                // Windows Hero::Save5b5290 writes this set only when1528
                // (node count) is nonzero; Linuxaf1780 checks1578 likewise.
                // A complete native Hero save omits an empty set. A present
                // field of another type is still unavailable, never coerced.
                let history:&[u32]=if state.properties.children(&hero.document,&hero.path)?
                    .iter().any(|name|name=="dungeon_history") {
                    match state.properties.value(&hero.document,&format!("{}/dungeon_history",hero.path))? {
                        Value::Words(history)=>history,
                        _=>return Err("无法预测: Hero dungeon history shape".into()),
                    }
                }else{&[]};
                //Hero+178 ->5b9bf0 tests membership in the saved1520 set.
                let mut all_present = true;
                for dungeon in required {
                    let dungeon = dungeon
                        .as_str()
                        .ok_or("无法预测: affliction dungeon history key")?;
                    all_present &= history.contains(&dd_data::dson013::hash(dungeon));
                }
                if !all_present {
                    continue;
                }
            }
        }
        //48dc80/48dc93 adds signed integers before conversion to float.
        let base = game.rules.base_affliction_history_wf;
        if !base.is_finite() || base.fract() != 0.0 || !(0.0..=i32::MAX as f64).contains(&base) {
            return Err("无法预测: native affliction history base".into());
        }
        let total = observed
            .get(id)
            .copied()
            .unwrap_or(0)
            .checked_add(base as u32)
            .filter(|v| *v <= i32::MAX as u32)
            .ok_or("无法预测: affliction history weight overflow")?;
        let mut weight = total as f32;
        if weight <= 0.0 {
            continue;
        }
        let modifier = raw["generate_chance_modifier"]
            .as_f64()
            .ok_or("affliction modifier missing")? as f32;
        weight += modifier;
        if !weight.is_finite() || weight <= 0.0 {
            return Err("无法预测: final affliction weight".into());
        }
        choices.push((id.clone(), weight));
    }
    let sample = uniform(
        state,
        "Rules",
        format_args!("{:?}: weighted affliction type (48dd74)", hero.key),
    )?;
    let weights = choices.iter().map(|(_, w)| *w).collect::<Vec<_>>();
    let selected = &choices[certain_choice(&weights, 0, sample)?].0;
    if !matches!(selected.as_str(), "depressed" | "abusive")
        && !(state.input_context.stop_at_settlement && matches!(selected.as_str(), "masochistic" | "selfish"))
        && !steam_affliction(state, game, selected) {
        return Err(format!(
            "无法预测: generated affliction {selected} Timeline not aligned"
        ));
    }
    queue_affliction(state, game, hero, selected)
}

fn queue_affliction(
    state: &mut BattleState, game: &GameData, hero: &Actor, selected: &str,
) -> Result<(), String> {
    let rules = game.overlay.json("shared/rules.json")?;
    let table = rules["affliction_severity_table"]
        .as_array()
        .ok_or("affliction severity table missing")?;
    let mut weights = vec![];
    let mut values = vec![];
    for row in table {
        let weight = row["chance"].as_f64().ok_or("affliction severity chance")? as f32;
        if !weight.is_finite() || weight <= 0.0 {
            return Err("无法预测: affliction severity weight".into());
        }
        weights.push(weight);
        values.push(
            row["value"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .ok_or("affliction severity value")?,
        );
    }
    let sample = uniform(
        state,
        "Rules",
        format_args!("{:?}: weighted affliction severity (48de80)", hero.key),
    )?;
    let severity = values[certain_choice(&weights, 0, sample)?];
    if severity != 1 {
        return Err("无法预测: affliction severity transition not aligned".into());
    }
    let raw = dd_data::library::unique_json(&game.traits, selected, "generated affliction")?;
    let ids = raw["buff_ids"]
        .as_array()
        .ok_or("affliction Buff IDs")?
        .iter()
        .map(|id| {
            id.as_str()
                .map(String::from)
                .ok_or("affliction Buff ID".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    for id in &ids {
        if state.steam_qualification.is_some() {
            crate::skill_buffs::permanent_runtime_node(game, id, 0, 3, 0)?;
            continue;
        }
        let raw = dd_data::library::unique_json(&game.buffs, id, "permanent affliction Buff")?;
        if !matches!(raw["stat_type"].as_str(), Some("resistance" | "combat_stat_add" | "combat_stat_multiply"))
            || raw["rule_type"] != "always"
            || raw["is_false_rule"] != false
            || raw["remove_if_not_active"] != false
            || raw["amount"].as_f64().is_none_or(|value| !value.is_finite())
        {
            return Err("无法预测: permanent affliction Buff operation not aligned".into());
        }
    }
    //Actor::SetPendingAffliction48df7e/48df8c, before its Timeline callback.
    state.properties.set(
        &hero.document,
        &format!("{}/affliction_severity", hero.path),
        Value::Int32(severity as i32),
    )?;
    set_stress(state, hero, 100.0)?;
    let pending = PendingVirtue {
        hero: hero.key,
        kind: selected.to_owned(),
        buffs: ids,
        affliction: true,
        severity,
    };
    if has_pending_resolves(state) {
        state.input_context.queued_resolves.push(pending);
    } else {
        state.input_context.pending_virtue = Some(pending);
    }
    Ok(())
}

pub(crate) fn steam_affliction(state: &BattleState, game: &GameData, id: &str) -> bool {
    steam_trait_kind(state, game, id, "affliction")
}

/// Steam Hero::ApplyStressHeal (481700) cancels a pending resolve below
/// 100 before rolling for zero-stress recovery. The active virtue survives.
pub(crate) fn settle_stress_relief(
    state: &mut BattleState,
    game: &GameData,
    hero: &Actor,
    pressure: f32,
    semantic: impl std::fmt::Display,
) -> Result<f32, String> {
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    let severity = format!("{}/affliction_severity", hero.path);
    if steam && pressure < 100.0 && has_pending(state, hero.key) {
        clear_pending(state, hero.key);
        state.properties.set(&hero.document, &severity, Value::Int32(0))?;
    }
    if pressure > 0.0 {
        return Ok(pressure);
    }
    let roll = uniform(state, "Rules", semantic)?;
    if !steam || roll >= 1.0 {
        return Ok(0.0);
    }
    let recovery = game.rules.stress_affliction_deactivated as f32;
    if !recovery.is_finite() || !(0.0..100.0).contains(&recovery) {
        return Err("无法预测: invalid pressure after affliction recovery".into());
    }
    let affliction = format!("{}/affliction_type_id", hero.path);
    state.properties.set(&hero.document, &affliction, Value::String(String::new()))?;
    state.properties.set(&hero.document, &severity, Value::Int32(0))?;
    if let Some(rows) = state.live_runtime_buffs.get_mut(&hero.key) {
        rows.retain(|row| row.at("source").and_then(|field| field.value()) != Ok(&Value::Uint32(3)));
    }
    Ok(recovery)
}

///46a930 calls48d810 once pressure crosses100. Pending trait animation is
/// drained before the remaining original effect Timeline resumes.
pub(crate) fn begin_pending(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    hero: &Actor,
) -> Result<(), String> {
    begin_pending_with(state, game, Some(skill), hero)
}

pub(crate) fn begin_pending_with(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, hero: &Actor,
) -> Result<(), String> {
    require_history(state, hero)?;
    if has_pending_resolves(state)
        && (state.steam_qualification.is_none() || has_pending(state, hero.key))
    {
        return Err("无法预测: simultaneous pending resolves not aligned".into());
    }
    let pressure = state
        .properties
        .float(&hero.document, &format!("{}/m_Stress", hero.path))?;
    let hp = state.hp(hero.key)?;
    // Linux9749b0 excludes the corpse class, not a living zero-HP Hero.
    // Heart attacks and unidentified zero-HP states remain unavailable.
    let ordinary_zero_hp = hp == 0.0
        && state.properties.value(
            &hero.document,
            &format!("{}/visited_deaths_door", hero.path),
        )? == &Value::Bool(true)
        && state.properties.value(
            &hero.document,
            &format!("{}/has_had_heart_attack", hero.path),
        )? == &Value::Bool(false)
        && !crate::lifecycle::hero_is_dead(state, hero)?;
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    if !pressure.is_finite() || pressure < 100.0 || (pressure >= 200.0 && !steam)
        || (hp <= 0.0 && !ordinary_zero_hp)
    {
        return Err("无法预测: resolve heart-attack/life boundary".into());
    }
    for actor in state.actors.iter().filter(|a| a.key.side == Side::Heroes) {
        if state.input_context.stop_at_settlement && actor.key != hero.key {
            continue;
        }
        for field in ["affliction_type_id", "virtue_type_id"] {
            let value = state
                .properties
                .value(&actor.document, &format!("{}/{field}", actor.path))?;
            if value != &Value::String(String::new())
                && !(actor.key != hero.key
                    && (field == "virtue_type_id"
                        && matches!(value, Value::String(id) if supports_virtue(state, game, id))
                        || field == "affliction_type_id"
                            && matches!(value, Value::String(id) if steam_affliction(state, game, id))))
            {
                return Err(format!("无法预测: {} Resolve with {} {} {:?} at {} stress",
                    hero.class, actor.class, field, value, pressure));
            }
        }
    }
    let class = game.hero_document(&hero.class)?;
    let overrides = &hero.definition.mechanics.hero.resolve_override;
    if state.steam_qualification.is_some() && state.route_loot.is_some() && !overrides.is_empty() {
        let candidates = overrides.iter().filter(|(_, weight)| *weight > 0.0).collect::<Vec<_>>();
        let weights = candidates.iter().map(|(_, weight)| *weight as f32).collect::<Vec<_>>();
        if !weights.iter().sum::<f32>().is_finite() {
            return Err("无法预测: class Resolve override weight overflow".into());
        }
        // The authored table replaces the ordinary onset and history-weighted
        // choice. The engine still rolls even if only one entry is eligible.
        let sample = uniform(state, "Rules", format_args!("{:?}: weighted Resolve override", hero.key))?;
        let (selected, _) = candidates[certain_choice(&weights, 0, sample)?];
        let definition = dd_data::library::unique_json(&game.traits, selected, "class Resolve override")?;
        return match definition["overstress_type"].as_str() {
            Some("affliction") => queue_affliction(state, game, hero, selected),
            Some("virtue") => queue_virtue(state, game, hero, selected, definition),
            _ => Err(format!("无法预测: invalid Resolve override type {selected}")),
        };
    }
    if class.records.iter().any(|record| record.key.contains("trait") || record.key.contains("overstress")) {
        return Err("无法预测: unsupported class-specific Resolve configuration".into());
    }
    let resolver = Resolver::new(game)?;
    let chance = resolver.affliction_chance(state, hero, skill)?;
    let library = dd_data::library::json_library_arc(
        &game.overlay,
        "shared/trait/",
        "trait_library.json",
        "traits",
    )?;
    let (definitions, order) = &*library;
    let history_state = state.input_context.trait_history.as_ref().unwrap();
    let unknown_history = history_state.unobserved_count_upper_bound;
    let history = history_state
        .heroes
        .iter()
        .find(|h| h.actor == hero.key)
        .unwrap();
    let mut candidates = vec![];
    let mut sum = 0.0f32;
    for id in order {
        let raw = dd_data::library::unique_json(&definitions, &id, "overstress trait")?;
        let generated = raw["is_generated"]
            .as_bool()
            .ok_or("trait generation flag missing")?;
        if !generated {
            continue;
        }
        // Dungeon-history predicates are pure; a different overstress kind
        // is excluded regardless of that predicate. In particular CoM's
        // Refracted affliction must not create a missing-input requirement
        // for the virtue-only selection branch.
        if raw["overstress_type"] != "virtue" {
            continue;
        }
        if raw
            .get("required_dungeon_history")
            .is_some_and(|v| v.as_array().is_none_or(|v| !v.is_empty()))
        {
            return Err("无法预测: required dungeon history for trait generation".into());
        }
        let base = game.rules.base_virtue_history_wf as f32;
        let n = history.virtues.get(id).copied().unwrap_or(0);
        if unknown_history > 0 && (base <= 0.0 || base.fract() != 0.0 || n > 16_777_216) {
            return Err("无法预测: bounded virtue candidate inclusion/weight not proved".into());
        }
        let mut weight = n as f32 + base;
        if weight <= 0.0 {
            continue;
        }
        let modifier = raw["generate_chance_modifier"]
            .as_f64()
            .ok_or("trait generation modifier missing")? as f32;
        if unknown_history > 0 && (!modifier.is_finite() || modifier.fract() != 0.0) {
            return Err("无法预测: bounded virtue fractional modifier not proved".into());
        }
        weight += modifier;
        if !weight.is_finite() || weight <= 0.0 {
            return Err("无法预测: nonpositive final virtue weight".into());
        }
        sum += weight;
        candidates.push((id.clone(), weight));
    }
    if candidates.is_empty() || !sum.is_finite() {
        return Err("无法预测: empty/nonfinite virtue generation table".into());
    }
    let sample = uniform(
        state,
        "Rules",
        format_args!("{:?}: affliction onset chance (48daad)", hero.key),
    )?;
    if chance > sample {
        return begin_affliction(state, game, hero);
    }
    let sample = uniform(
        state,
        "Rules",
        format_args!("{:?}: weighted virtue type (48dd74)", hero.key),
    )?;
    let weights = candidates.iter().map(|(_, w)| *w).collect::<Vec<_>>();
    let selected = &candidates[certain_choice(&weights, unknown_history, sample)?].0;
    let powerful = state.input_context.stop_at_settlement && selected == "powerful";
    if !supports_virtue(state, game, selected) && !powerful {
        return Err(format!(
            "无法预测: generated virtue {selected} Timeline not aligned"
        ));
    }
    let definition = dd_data::library::unique_json(&definitions, selected, "selected virtue")?;
    queue_virtue(state, game, hero, selected, definition)
}

fn queue_virtue(
    state: &mut BattleState, game: &GameData, hero: &Actor,
    selected: &str, definition: &serde_json::Value,
) -> Result<(), String> {
    let ids = definition["buff_ids"]
        .as_array()
        .ok_or("virtue Buff IDs missing")?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or("virtue Buff ID invalid".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    // The allocator advances even though SaveBuffGroup excludes these rows.
    for id in &ids {
        crate::skill_buffs::permanent_runtime_node(game, id, 0, 4, 0)?;
    }
    let pending = PendingVirtue {
        hero: hero.key,
        kind: selected.to_owned(),
        buffs: ids,
        affliction: false,
        severity: 0,
    };
    if has_pending_resolves(state) {
        state.input_context.queued_resolves.push(pending);
    } else {
        state.input_context.pending_virtue = Some(pending);
    }
    if state.steam_qualification.is_some() && state.route_loot.is_some() {
        // The native pressure callback clamps after choosing and queuing
        // either trait, before any earlier Resolve can relieve this Hero.
        set_stress(state, hero, 100.0)?;
    }
    Ok(())
}

pub(crate) fn prepare_timeline(
    state: &mut BattleState,
    game: &GameData,
) -> Result<Vec<Pending>, String> {
    if state.input_context.pending_virtue.is_none() {
        return Ok(vec![]);
    }
    if state
        .input_context
        .pending_virtue
        .as_ref()
        .unwrap()
        .affliction
    {
        return Ok(vec![]);
    }
    let effect = game.effect_source("HealStressVirtuedParty")?;
    if dd_data::combat::text(effect, "target")? != "target"
        || dd_data::combat::text(effect, "queue")? != "true"
        || dd_data::combat::text(effect, "on_hit")? != "true"
        || dd_data::combat::text(effect, "on_miss")? != "false"
        || crate::native_number::darkest(dd_data::combat::text(effect, "chance")?)? != 1.0
    {
        return Err("无法预测: virtue party effect shape changed".into());
    }
    let party = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .map(|a| a.key)
        .collect::<Vec<_>>();
    let mut pending = vec![];
    //48e4a3 builds all four entries first; the callback's own RNG follows.
    for target in party {
        let roll = uniform(
            state,
            "Rules",
            format_args!("HealStressVirtuedParty -> {target:?}: cached effect roll (5edbb3)"),
        )?;
        pending.push(Pending {
            resolved_chance: None, individual_roll: false,
            name: "HealStressVirtuedParty".into(),
            performer: target,
            target,
            roll,
            critical: false,
            critical_multiplier: None,
        });
    }
    Ok(pending)
}
pub(crate) fn finish_timeline(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    pending: Vec<Pending>,
) -> Result<Vec<Applied>, String> {
    finish_timeline_with(state, game, Some(skill), pending)
}

pub(crate) fn finish_timeline_with(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, pending: Vec<Pending>,
) -> Result<Vec<Applied>, String> {
    let mut applied = finish_one(state, game, skill, pending)?;
    while !state.input_context.queued_resolves.is_empty() {
        let plan = state.input_context.queued_resolves.remove(0);
        let hero = state.actors.iter().find(|actor| actor.key == plan.hero)
            .ok_or("pending Resolve Hero disappeared")?;
        if state.properties.float(&hero.document, &format!("{}/m_Stress", hero.path))? < 100.0 {
            // The original stress-relief callback clears pending trait IDs
            // below 100 before the later Resolve Timeline reaches that Hero.
            continue;
        }
        state.input_context.pending_virtue = Some(plan);
        let pending = prepare_timeline(state, game)?;
        applied.extend(finish_one(state, game, skill, pending)?);
    }
    Ok(applied)
}

fn finish_one(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, pending: Vec<Pending>,
) -> Result<Vec<Applied>, String> {
    let Some(plan) = state.input_context.pending_virtue.clone() else {
        return Ok(vec![]);
    };
    let hero = &state
        .actors
        .iter()
        .find(|a| a.key == plan.hero)
        .ok_or("pending virtue Hero disappeared")?
        .clone();
    let selected = &plan.kind;
    let ids = plan.buffs;
    if plan.affliction {
        if !pending.is_empty() {
            return Err("无法预测: affliction with virtue party effects".into());
        }
        let rules = game.overlay.json("shared/rules.json")?;
        let increment = rules["affliction_history_increment"]
            .as_array()
            .and_then(|v| v.get(plan.severity as usize))
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .ok_or("无法预测: affliction history severity increment")?;
        let counter = format!("{}/buff_group_next_guid", hero.actor_path);
        let start = match state.properties.value(&hero.document, &counter)? {
            Value::Uint32(value) => *value,
            _ => return Err("affliction Buff GUID type".into()),
        };
        let next = start
            .checked_add(ids.len().try_into().map_err(|_| "affliction Buff count")?)
            .ok_or("affliction Buff GUID overflow")?;
        let existing = state
            .properties
            .children(&hero.document, &format!("{}/buff_group", hero.actor_path))?;
        if (start..next).any(|guid| existing.contains(&guid.to_string())) {
            return Err("无法预测: permanent affliction Buff GUID collision".into());
        }
        // 4a4ffa constructs the separate mode skill timeline. 4a9730
        // applies the trait in the earlier timeline before that skill executes.
        let mode_skill = crate::mode_effect::ForcedModeSkill::queue(
            state, game, hero, crate::mode_effect::ModeSkillEvent::Affliction,
        )?;
        let history = state
            .input_context
            .trait_history
            .as_mut()
            .unwrap()
            .heroes_mut()
            .iter_mut()
            .find(|h| h.actor == hero.key)
            .unwrap();
        let previous = history.afflictions.get(selected).copied().unwrap_or(0);
        let count = previous
            .checked_add(increment)
            .ok_or("affliction history overflow")?;
        //492ba0 ->Hero+138 ->5ba8f0 ->Hero+188 ->5bb360, source3 Buffs.
        state.properties.set(
            &hero.document,
            &format!("{}/affliction_type_id", hero.path),
            Value::String(selected.clone()),
        )?;
        state
            .properties
            .set(&hero.document, &counter, Value::Uint32(next))?;
        history.afflictions.insert(selected.clone(), count);
        state.input_context.loot_harm_seen |= state.loot_rolls.is_some();
        state.input_context.pending_virtue = None;
        if state.input_context.stop_at_settlement {
            let mut rows = Vec::with_capacity(ids.len());
            for (guid, id) in (start..next).zip(&ids) {
                rows.push(crate::skill_buffs::permanent_runtime_node(game, id, guid, 3, 0)?);
            }
            state.live_runtime_buffs.entry(hero.key).or_default().extend(rows);
        }
        if state.input_context.stop_at_settlement || steam_affliction(state, game, selected) {
            let maximum = crate::combat_stats::Resolver::new(game)?.hp_reaction_maximum(state, hero)?;
            let hp = state.hp(hero.key)?;
            if maximum < hp {
                state.properties.set(&hero.document, &format!("{}/current_hp", hero.actor_path),
                    Value::Float32 { bits: maximum.to_bits(), value: f64::from(maximum) })?;
            }
        }
        crate::town_goals::trait_applied(state, game, true)?;
        return match mode_skill {
            Some(skill) => skill.settle(state, game),
            None => Ok(Vec::new()),
        };
    }
    if skill.is_none() && state.steam_qualification.is_none() {
        return Err("无法预测: DOT Death-door virtue party effects".into());
    }
    let sample = uniform(
        state,
        "Rules",
        format_args!(
            "{:?}: resisted/critically resisted stress (492a4e)",
            hero.key
        ),
    )?;
    let stress = if (game.rules.affliction_critical_success_chance as f32) > sample {
        game.rules.stress_affliction_critically_resisted as f32
    } else {
        game.rules.stress.stress_affliction_resisted as f32
    };
    if !stress.is_finite() || !(0.0..100.0).contains(&stress) {
        return Err("无法预测: virtue reset pressure range".into());
    }
    set_stress(state, hero, stress)?;
    // Hero virtual130 ->5bacb0. No random call and no saved source4 rows.
    state.properties.set(
        &hero.document,
        &format!("{}/virtue_type_id", hero.path),
        Value::String(selected.clone()),
    )?;
    let counter = format!("{}/buff_group_next_guid", hero.actor_path);
    let mut guid = match state.properties.value(&hero.document, &counter)? {
        Value::Uint32(n) => *n,
        _ => return Err("virtue Buff allocator missing".into()),
    };
    let mut attached = vec![];
    let existing = state
        .properties
        .children(&hero.document, &format!("{}/buff_group", hero.actor_path))?;
    for id in ids {
        if existing.contains(&guid.to_string()) {
            return Err("无法预测: permanent virtue Buff GUID collision".into());
        }
        if state.input_context.stop_at_settlement {
            let row = crate::skill_buffs::permanent_runtime_node(game, &id, guid, 4, 0)?;
            state.live_runtime_buffs.entry(hero.key).or_default().push(row);
        }
        attached.push(PermanentBuff { guid, id });
        guid = guid.checked_add(1).ok_or("virtue Buff GUID overflow")?;
    }
    state
        .properties
        .set(&hero.document, &counter, Value::Uint32(guid))?;
    let history = state
        .input_context
        .trait_history
        .as_mut()
        .unwrap()
        .heroes_mut()
        .iter_mut()
        .find(|h| h.actor == hero.key)
        .unwrap();
    let count = history.virtues.entry(selected.clone()).or_default();
    *count = count.checked_add(1).ok_or("virtue history overflow")?;
    history.permanent_virtue_buffs = attached;
    crate::town_goals::trait_applied(state, game, false)?;
    let mut applied = vec![];
    for p in pending {
        applied.push(if let Some(skill) = skill {
            crate::effects::apply_with_stream(state, game, skill, &p, "Battle")?
        } else {
            crate::effects::self_stress_heal_without_skill(state, game, p.target, &p.name, p.roll)?
        });
    }
    state.input_context.pending_virtue = None;
    Ok(applied)
}

pub(crate) fn rekey_hero(state: &mut BattleState, from: crate::battle_state::ActorKey, to: crate::battle_state::ActorKey) {
    let context = &mut state.input_context;
    for pending in context.pending_virtue.iter_mut().chain(&mut context.queued_resolves) {
        if pending.hero == from {
            pending.hero = to;
        }
    }
}
