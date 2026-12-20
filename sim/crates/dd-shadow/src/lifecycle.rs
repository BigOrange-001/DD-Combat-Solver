//! Original ordinary death handling. Replacement corpses, special death
//! effects, loot and victory remain separate, explicitly guarded mechanisms.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::combat::{GameData, Skill};
use dd_rng_exact::trace::Call;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Original Hero vslot158 ->4623b0: HP<0 OR Hero+1294. Zero HP is
/// death's door, not death. SaveHero5b531d/5b532e writes that exact byte.
pub(crate) fn hero_is_dead(state: &BattleState, actor: &Actor) -> Result<bool, String> {
    if actor.hero.is_none() {
        return Err("无法预测: Hero death predicate used for a non-Hero".into());
    }
    let completed = match state.properties.value(
        &actor.document,
        &format!("{}/is_death_heart_attack_completed", actor.path),
    )? {
        Value::Bool(value) => *value,
        _ => return Err("无法预测: original Hero death-completed flag type".into()),
    };
    Ok(state.hp(actor.key)? < 0.0 || completed)
}

/// SaveHero5418 and Load5b5c60 bind Hero+1280 to this already-imported u32.
/// No sidecar, secondary state, or inferred zero is needed.
pub fn hero_deathblows_survived(state: &BattleState, key: ActorKey) -> Result<u32, String> {
    let actor = state
        .actors
        .iter()
        .chain(&state.detached_actors)
        .find(|a| a.key == key)
        .ok_or("无法预测: death-blow counter Hero absent")?;
    if actor.hero.is_none() {
        return Err("无法预测: Hero death-blow counter requested for non-Hero".into());
    }
    match state
        .properties
        .value(&actor.document, &format!("{}/dd_test_survived", actor.path))?
    {
        Value::Uint32(value) => Ok(*value),
        _ => Err("无法预测: saved dd_test_survived type".into()),
    }
}

/// The death callbacks null the physical turn slot, remove the Hero's
/// serialized rows, and roll party stress for each surviving Hero.
pub(crate) fn finish_hero_death(
    state: &mut BattleState,
    game: &GameData,
    skill: Option<&Skill>,
    fallen: ActorKey,
) -> Result<(), String> {
    if state.steam_qualification.is_some() && state.route_loot.is_some() {
        if !state.actors.iter().any(|actor| actor.key == fallen) {
            return Err("fallen Hero party missing".into());
        }
        let removed = settle_steam_hero_deaths(state, game, skill)?;
        if !removed.contains(&fallen) {
            return Err("Hero death cleanup requested for a living Hero".into());
        }
        return Ok(());
    }
    let heroes = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes)
        .cloned().collect::<Vec<_>>();
    let dead = heroes.iter().find(|actor| actor.key == fallen).ok_or("fallen Hero party missing")?;
    if heroes.last().map(|actor| actor.key) != Some(fallen)
        || heroes.len() < 2 || !hero_is_dead(state, dead)?
        || heroes.iter().enumerate().any(|(i, actor)| actor.formation_mask != 1 << i
            || actor.hero_skill_rank_override != Some(0))
    {
        return Err("无法预测: death cleanup outside ordinary rear Hero removal".into());
    }
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let policy = &game.rules.stress;
    for actor in heroes.iter().filter(|actor| actor.key != fallen) {
        if hero_is_dead(state, actor)? {
            return Err("无法预测: multiple dead Heroes during party stress".into());
        }
        let roll = state.rng.draw("Battle", "party stress after Hero death", Call::Uniform)?
            .parse::<f32>()?;
        if roll <= policy.death_party_stress_chance as f32 {
            let path = format!("{}/m_Stress", actor.path);
            // The original death callback has no dealing Actor. Reusing
            // the recipient's stress cache is valid only without outgoing modifiers.
            if !game.overlay.steam_28385 && resolver.has_buff_stat(state, actor, "stress_dmg_percent")? {
                return Err("无法预测: outgoing modifier on unattributed Hero death stress".into());
            }
            let raw = policy.death_party_stress_damage as f32;
            let amount = if game.overlay.steam_28385 {
                resolver.received_stress_from(state, actor, raw, 0.0, "hero_death")?
            } else if let Some(skill) = skill {
                resolver.deathdoor_stress_amount(state, actor, actor, skill, raw)?
            } else {
                resolver.contextless_stress_amount(state, actor, actor, raw)?
            };
            let before = state.properties.float(&actor.document, &path)?;
            let after = before + amount;
            let afflicted = matches!(state.properties.value(&actor.document,
                &format!("{}/affliction_type_id", actor.path))?, Value::String(id) if !id.is_empty());
            let onset = after >= 100.0 && !afflicted && !crate::resolve::has_pending(state, actor.key);
            if !after.is_finite() || after >= 200.0 || onset {
                return Err("无法预测: Hero death party stress resolve/heart transition".into());
            }
            state.properties.set(&actor.document, &path,
                Value::Float32 { bits: after.to_bits(), value: f64::from(after) })?;
        }
    }
    detach_hero(state, fallen)?;
    if crate::resolve::has_pending_resolves(state) {
        let effects = crate::resolve::prepare_timeline(state, game)?;
        crate::resolve::finish_timeline_with(state, game, skill, effects)?;
    }
    Ok(())
}

pub(crate) fn unattributed_kill(state: &BattleState, target: &Actor) -> Result<bool, String> {
    if state.steam_qualification.is_none() {
        return Ok(false);
    }
    let value = |field| state.properties.value(&target.document, &format!("{}/{field}", target.actor_path));
    let kind = value("damage_type")?;
    let source = value("damage_source_type")?;
    if kind == &Value::Uint32(4) && source == &Value::Uint32(5)
        && value("damage_source_data")? == &Value::Uint32(dd_data::dson013::hash(&target.class))
    {
        return Ok(true);
    }
    // A heal clamped to a nonpositive maximum can remove a new actor
    // without any preceding damage event or credited attacker.
    if target.definition.size == 0 && kind == &Value::Uint32(0)
        && source == &Value::Uint32(0) && value("damage_source_data")? == &Value::Uint32(0)
    {
        return Ok(true);
    }
    // Reflection, Burn and flat effect damage can write no actor identity.
    Ok(value("damage_source_data")? == &Value::Uint32(0)
        && matches!((kind, source),
            (Value::Uint32(16), Value::Uint32(12)) | (Value::Uint32(19), Value::Uint32(0))
                | (Value::Uint32(14), Value::Uint32(10))))
}

pub(crate) fn has_fallen_heroes(state: &BattleState) -> Result<bool, String> {
    for hero in state.actors.iter().filter(|actor| actor.hero.is_some()) {
        if hero_is_dead(state, hero)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn queue_class_death_effects(
    state: &mut BattleState, source: &Actor, queue: &mut Vec<crate::effects::Pending>,
) -> Result<(), String> {
    let reactions = &source.definition.mechanics.hero.death;
    if reactions.is_empty() {
        return Ok(());
    }
    if source.hero_skill_rank_override != Some(0) {
        return Err("无法预测: Hero death reaction requires the original team predicate".into());
    }
    // 47e97e visits the roster, then the Raid enemies. 47ebb0 iterates
    // class records within each recipient, excludes the dead and the
    // triggering Hero, and flips the recipient class during active control.
    let party = state.actors.clone();
    for target in party.iter().filter(|target| target.key.guid != source.key.guid) {
        let property = |field| state.properties.value(
            &target.document, &format!("{}/{field}", target.actor_path),
        );
        let controlled = match (property("controlling_actor_guid")?, property("controlling_duration")?) {
            (Value::Uint32(guid), Value::Uint32(duration)) => *guid != 0 && *duration > 0,
            _ => return Err("无法预测: invalid death-reaction control state".into()),
        };
        let ally = target.hero.is_some() != controlled;
        let eligible = reactions.iter().filter(|reaction| if ally { reaction.allies } else { reaction.enemies });
        if eligible.clone().next().is_none() {
            continue;
        }
        let dead = if target.hero.is_some() {
            hero_is_dead(state, target)?
        } else {
            crate::monster_life::is_dead_for_death_reaction(state, target)?
        };
        if dead {
            continue;
        }
        for effect in eligible.flat_map(|reaction| &reaction.effects) {
            let roll = state.rng.draw("Rules",
                format_args!("class death effect {} (47ed00)", effect.name), Call::Uniform)?
                .parse::<f32>()?;
            // 47ed16/47ed1b passes the living recipient in both Actor slots.
            queue.push(crate::effects::Pending {
                resolved_chance: None, individual_roll: false,
                name: effect.name.clone(), performer: target.key, target: target.key,
                roll, critical: false, critical_multiplier: None,
            });
        }
    }
    Ok(())
}

/// CheckForDeath removes the dead from back to front, then runs a single
/// party stress callback on the remaining heroes in their new formation.
pub(crate) fn settle_steam_hero_deaths(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>,
) -> Result<Vec<ActorKey>, String> {
    let mut removed = Vec::new();
    loop {
        let mut controlled = Vec::new();
        for actor in state.actors.iter().rev().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_some()) {
            if hero_is_dead(state, actor)? {
                controlled.push(actor.key);
            }
        }
        for key in controlled {
            if state.route_loot == Some(true) && state.route_loot_error.is_none()
                && !state.party.heroes.is_empty()
                && let Err(reason) = crate::loot_inventory::recover_fallen_equipment(state, key)
            {
                state.route_loot_error = Some(reason);
            }
            crate::guarding::clear_control_links(state, key)?;
            detach_hero(state, key)?;
            clear_fallen_hero_input(state, key);
            removed.push(key);
        }
        let mut batch = Vec::new();
        for actor in state.actors.iter().rev().filter(|actor| actor.key.side == Side::Heroes) {
            if hero_is_dead(state, actor)? {
                batch.push(actor.key);
            }
        }
        if batch.is_empty() {
            break;
        }
        let can_recover_equipment = state.route_loot == Some(true) && batch.len() < state.party.heroes.len();
        let mut death_effects = Vec::new();
        for &key in &batch {
            let source = state.actors.iter().find(|actor| actor.key == key)
                .ok_or("fallen Hero absent before class death reaction")?.clone();
            queue_class_death_effects(state, &source, &mut death_effects)?;
            crate::trinket_events::on_wearer_killed(state, game, key, &mut death_effects)?;
            if can_recover_equipment && state.route_loot_error.is_none()
                && let Err(reason) = crate::loot_inventory::recover_fallen_equipment(state, key)
            {
                state.route_loot_error = Some(reason);
            }
            crate::guarding::clear(state, key, Some(key.guid))?;
            crate::captor011::remember_attached_prisoner_death(state, key.guid)?;
            detach_hero(state, key)?;
            clear_fallen_hero_input(state, key);
        }
        removed.extend(batch);
        let party = state.actors.clone();
        let policy = &game.rules.stress;
        let resolver = crate::combat_stats::Resolver::new(game)?;
        for hero in party.iter().filter(|hero| hero.key.side == Side::Heroes) {
            let roll = state.rng.draw("Battle", "party stress after Hero death", Call::Uniform)?
                .parse::<f32>()?;
            if roll <= policy.death_party_stress_chance as f32 && !hero_is_dead(state, hero)? {
                let amount = resolver.received_stress_from(
                    state, hero, policy.death_party_stress_damage as f32, 0.0, "hero_death",
                )?;
                crate::resolve::add_pressure(state, game, skill, hero, amount)?;
            }
        }
        // 604f33 appends the ordinary Hero's death callback before
        // 6050df appends party pressure. The death callback in turn appends
        // the 4868e0 class/equipment FIFO drain, behind the pressure callback.
        crate::trinket_events::settle_death_effects(state, game, death_effects)?;
        if state.party.heroes.is_empty() {
            crate::controlled_burn::clear(state)?;
            state.context.phase = 0;
            break;
        }
        if crate::resolve::has_pending_resolves(state) {
            let effects = crate::resolve::prepare_timeline(state, game)?;
            crate::resolve::finish_timeline_with(state, game, skill, effects)?;
        }
    }
    Ok(removed)
}

pub(crate) fn detach_hero(state: &mut BattleState, fallen: ActorKey) -> Result<(), String> {
    if let Some(offset) = state.input_context.roster_kill_offsets.as_ref()
        .and_then(|offsets| offsets.get(&fallen.guid)).copied().flatten()
    {
        let actor = state.actors.iter().find(|actor| actor.key == fallen).ok_or("fallen Hero absent")?;
        let Value::Uint32(count) = state.properties.value(&actor.document, &format!("{}/enemies_killed", actor.path))?
        else { return Err("invalid fallen Hero kill counter".into()); };
        let count = *count;
        update_roster_kills(&mut state.properties, fallen.guid, offset, |_| count)?;
    }
    let path = "/base_root/battle/initiative/heroes";
    let mut initiative = state.properties.subtree("battle-heroes", path)?;
    let rows = initiative.children_mut()?;
    let mut keep = Vec::with_capacity(rows.len());
    for mut row in std::mem::take(rows) {
        if row.at("roster_guid")?.value()? != &Value::Uint32(fallen.guid) {
            row.name = keep.len().to_string();
            keep.push(row);
        }
    }
    *rows = keep;
    state.properties.replace_subtree("battle-heroes", path, initiative)?;
    for slot in state.queue.iter_mut().filter(|slot| slot.actor == Some(fallen)) {
        slot.raw.get_mut(..8).ok_or("invalid physical Hero initiative record")?.fill(0);
        slot.actor = None;
    }
    if fallen.side == Side::Monsters {
        crate::controlled011::remove_fallen(state, fallen)
    } else {
        crate::movement::remove_fallen_hero(state, fallen)
    }
}

fn clear_fallen_hero_input(state: &mut BattleState, key: ActorKey) {
    state.live_runtime_buffs.remove(&key);
    state.input_context.round_trinket_targets.remove(&key.guid);
    state.input_context.passive_trinket_changes.insert(key.guid, Default::default());
    state.input_context.retained_skills.remove(&key);
    state.input_context.fallen_at_deaths_door.remove(&key);
}

/// Shared Raid death credit for victory, corpse replacement and DOT deaths.
pub(crate) fn credit_monster_deaths(
    state: &mut BattleState, game: &GameData, dead: &[ActorKey], no_credit: &[ActorKey],
) -> Result<(), String> {
    let mut properties = state.properties.clone();
    let mut equipment = Vec::new();
    for key in dead.iter().filter(|key| !no_credit.contains(key)) {
        if state.input_context.settled_result_deaths.contains(key) {
            // The scripted death and any corpse conversion already ran at
            // Result time. The terminal scan must not credit the corpse.
            continue;
        }
        let victim = state.actors.iter().find(|actor| actor.key == *key)
            .ok_or("original death credit victim absent")?.clone();
        if unattributed_kill(state, &victim)? {
            continue;
        }
        let field = |name| state.properties.value(&victim.document, &format!("{}/{name}", victim.actor_path));
        if field("damage_source_type")? != &Value::Uint32(6) {
            return Err("无法预测: non-Hero kill credit not aligned".into());
        }
        let Value::Uint32(guid) = *field("damage_source_data")? else {
            return Err("original kill credit source identity absent".into());
        };
        record_hero_kill(state, &mut properties, guid)?;
        crate::trinket_events::queue_kill(state, game, guid, &victim, &mut equipment)?;
    }
    state.properties = properties;
    crate::trinket_events::settle_death_effects(state, game, equipment)
}

pub(crate) fn record_hero_kill(
    state: &BattleState, properties: &mut crate::battle_state::Properties, guid: u32,
) -> Result<(), String> {
    if let Some(hero) = state.actors.iter().chain(&state.detached_actors)
        .find(|actor| actor.key.guid == guid && actor.hero.is_some())
    {
        if state.steam_qualification.is_some() && hero.hero_skill_rank_override.is_some_and(|value| value != 0) {
            return Ok(()); // 613e38 also guards the native credit counter.
        }
        let counter = format!("{}/enemies_killed", hero.path);
        let Value::Uint32(count) = properties.value(&hero.document, &counter)? else {
            return Err("invalid native Hero kill counter".into());
        };
        return properties.set(&hero.document, &counter, Value::Uint32(count.wrapping_add(1)));
    }
    let offsets = state.input_context.roster_kill_offsets.as_ref()
        .ok_or("无法预测: kill credit Hero missing without a qualified roster")?;
    match offsets.get(&guid) {
        // Steam 613dbb..613e55 looks up the Hero in the Campaign roster,
        // even after death removes the Hero from the battle party.
        Some(Some(offset)) => update_roster_kills(properties, guid, *offset, |count| count.wrapping_add(1)),
        Some(None) => Err("无法预测: missing native roster Hero kill counter".into()),
        None => Ok(()),
    }
}

fn update_roster_kills(
    properties: &mut crate::battle_state::Properties, guid: u32, offset: usize,
    update: impl FnOnce(u32) -> u32,
) -> Result<(), String> {
    let path = format!("/base_root/heroes/{guid}/hero_file_data/raw_data");
    let Value::Blob(mut bytes) = properties.value("persist.roster.json", &path)?.clone() else {
        return Err("invalid native Roster Hero blob".into());
    };
    let counter = bytes.get_mut(offset..offset + 4).ok_or("invalid Roster Hero kill counter offset")?;
    let count = u32::from_le_bytes(counter.try_into().unwrap());
    counter.copy_from_slice(&update(count).to_le_bytes());
    properties.set("persist.roster.json", &path, Value::Blob(bytes))
}

/// Native59f350 runs after damage, before the deferred death/class change.
pub fn killing_blow(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    performer: ActorKey,
    target: ActorKey,
) -> Result<(), String> {
    let victim = state
        .actors
        .iter()
        .find(|a| a.key == target)
        .cloned()
        .ok_or("native dead target absent")?;
    killing_blow_against(state, game, skill, performer, &victim)
}

pub(crate) fn killing_blow_against(
    state: &mut BattleState, game: &GameData, skill: &Skill, performer: ActorKey, victim: &Actor,
) -> Result<(), String> {
    if victim.key.side != Side::Monsters || performer.side != Side::Heroes {
        return Err("无法预测: nonordinary killing-blow source/target".into());
    }
    if crate::captor011::steam_death_release_captor(state, victim) {
        // Breaking an occupied captor releases its prisoner and switches
        // class before the ordinary killing-blow relief gate.
        return Ok(());
    }
    let doc = game.monster_document_ref(&victim.class)?;
    let modifiers = doc.records_keyed("battle_modifier").collect::<Vec<_>>();
    if modifiers.len() > 1 {
        return Err("无法预测: ambiguous Monster battle modifiers".into());
    }
    // MonsterClass ctor4bd357 writes01010001 at+f90: the first byte is1.
    // Parser4bfc0d replaces it only when this specific field is present.
    let enabled = match modifiers
        .first()
        .and_then(|r| r.param("can_relieve_stress_from_killing_blow"))
    {
        None => true,
        Some(p) if p.values.len() == 1 => match p.values[0].text.to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => return Err("无法预测: invalid killing-blow relief flag".into()),
        },
        _ => return Err("无法预测: ambiguous killing-blow relief flag".into()),
    };
    if !enabled {
        return Ok(());
    }
    killing_blow_relief(state, game, skill, performer)
}

pub(crate) fn killing_blow_relief(
    state: &mut BattleState, game: &GameData, skill: &Skill, performer: ActorKey,
) -> Result<(), String> {
    let rules = game.overlay.json("shared/rules.json")?;
    let number = |key: &str| -> Result<f32, String> {
        let n = rules
            .get(key)
            .and_then(|v| v.as_f64())
            .ok_or_else(|| format!("无法预测: missing original {key}"))? as f32;
        if !n.is_finite() {
            return Err("nonfinite original killing-blow rule".into());
        }
        Ok(n)
    };
    let chance = number("killing_blow_relief_chance")?;
    let roll = state
        .rng
        .draw(
            "Rules",
            "killing-blow stress relief gate (59f3f8)",
            Call::Uniform,
        )?
        .parse::<f32>()
        .map_err(|e| e.to_string())?;
    if chance <= roll {
        return Ok(());
    }
    let hero = state
        .actors
        .iter()
        .find(|a| a.key == performer)
        .cloned()
        .ok_or("native killing-blow Hero absent")?;
    let depressed = state
        .properties
        .value(&hero.document, &format!("{}/affliction_type_id", hero.path))?
        == &Value::String("depressed".into());
    let mut aligned_affliction = false;
    for field in ["affliction_type_id", "virtue_type_id"] {
        let value = state
            .properties
            .value(&hero.document, &format!("{}/{field}", hero.path))?;
        aligned_affliction |= field == "affliction_type_id"
            && matches!(value, Value::String(id) if crate::resolve::steam_affliction(state, game, id));
        //59f422 dispatches Hero+128 to46b050, as critical relief does.
        //Fixed ordinal16 proves ordinary Stalwart relief on this path;
        //the two following Battle calls belong to the later class effect.
        if value != &Value::String(String::new())
            && !(field == "virtue_type_id" && matches!(value, Value::String(id) if crate::resolve::supports_virtue(state, game, id)))
            && !(field == "affliction_type_id" && (depressed || aligned_affliction))
        {
            return Err("无法预测: killing-blow trait stress reaction".into());
        }
    }
    if (depressed || aligned_affliction)
        && state
            .properties
            .value(&hero.document, &format!("{}/virtue_type_id", hero.path))?
            != &Value::String(String::new())
    {
        return Err("无法预测: killing-blow conflicting traits".into());
    }
    let amount = (crate::combat_stats::Resolver::new(game)?
        .stress_relief_from(state, &hero, &hero, skill, "hero_killing_blow")?
        * number("killing_blow_stress_relief")?)
    .round();
    let path = format!("{}/m_Stress", hero.path);
    let before = state.properties.float(&hero.document, &path)?;
    //46b100 compares the resulting pressure with100 (42c80000). At or
    //above it, the pending-trait clear is skipped regardless of11e8/11ec;
    //positive pressure also bypasses46b130 and affliction recovery. The
    //original43 branch needs no additional draw or invented pending flag.
    if depressed && !aligned_affliction
        && (!before.is_finite()
            || !amount.is_finite()
            || before < 100.0
            || (amount > 0.0 && before - amount < 100.0))
    {
        return Err("无法预测: depressed killing-blow recovery below100 not aligned".into());
    }
    let after = if amount > 0.0 {
        crate::resolve::settle_stress_relief(state, game, &hero, before - amount,
            "killing-blow stress relief reached zero (46b130)")?
    } else {
        before
    };
    state.properties.set(
        &hero.document,
        &path,
        Value::Float32 {
            bits: after.to_bits(),
            value: f64::from(after),
        },
    )?;
    crate::hp_reaction011::cleanup_actor(state,game,&hero)?;
    Ok(())
}

#[cfg(test)]
mod depressed_relief_tests {
    use super::*;
    use crate::capture004::Capture;
    use dd_rng_exact::trace::{Recording, TracedStreams};
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires original43 and read-only development data"]
    fn depressed_killing_relief_preserves_the100_boundary_and_unknown_recovery() {
        let root = PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root.join("t4-continuous-200-v1/attempts/0047");
        let capture = Capture::load(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let hero = capture
            .state
            .actors
            .iter()
            .find(|a| {
                a.key
                    == ActorKey {
                        side: Side::Heroes,
                        guid: 1,
                    }
            })
            .unwrap();
        let skill = hero
            .definition
            .skills
            .iter()
            .find(|s| s.id == "smite")
            .unwrap();
        let victim = ActorKey {
            side: Side::Monsters,
            guid: 783,
        };
        let path = format!("{}/m_Stress", hero.path);
        let float = |v: f32| Value::Float32 {
            bits: v.to_bits(),
            value: f64::from(v),
        };
        let violations = dd_data::execution004::violations();
        for pressure in [156.0, 103.0, 102.5, 0.0] {
            let mut state = capture.state.clone();
            let mut seeds = state.rng.snapshot();
            seeds.insert("Rules".into(), 1);
            state.rng = TracedStreams::from_states(seeds).unwrap();
            state
                .properties
                .set(&hero.document, &path, float(pressure))
                .unwrap();
            let before = state.clone();
            let mut fast = state.clone();
            fast.rng.set_recording(Recording::Search);
            let result = killing_blow(&mut state, &capture.game, skill, hero.key, victim);
            assert_eq!(
                killing_blow(&mut fast, &capture.game, skill, hero.key, victim),
                result
            );
            let accepted = pressure >= 103.0;
            assert_eq!(result.is_ok(), accepted);
            if let Err(reason) = result {
                assert!(reason.contains("depressed killing-blow recovery"));
            }
            assert_eq!(state.rng.message_count(), 1);
            assert_eq!(fast.rng.message_count(), 1);
            assert!(fast.rng.records().is_empty());
            let mut next = before.rng.snapshot();
            next.insert("Rules".into(), 16807);
            assert_eq!(state.rng.snapshot(), next);
            assert_eq!(fast.rng.snapshot(), next);
            let mut expected = before.properties.clone();
            if accepted {
                expected
                    .set(&hero.document, &path, float(pressure - 3.0))
                    .unwrap();
            }
            for name in expected.coverage().keys() {
                assert_eq!(
                    state.properties.export(name).unwrap(),
                    expected.export(name).unwrap()
                );
                assert_eq!(
                    fast.properties.export(name).unwrap(),
                    expected.export(name).unwrap()
                );
            }
        }
        let mut invalid = capture.state.clone();
        let original = invalid.properties.clone();
        assert!(
            invalid
                .properties
                .set(&hero.document, &path, float(f32::NAN))
                .is_err()
        );
        assert_eq!(invalid.rng.message_count(), 0);
        for name in original.coverage().keys() {
            assert_eq!(
                invalid.properties.export(name).unwrap(),
                original.export(name).unwrap()
            );
        }
        for (affliction, virtue) in [
            ("paranoid", ""),
            ("", "powerful"),
            ("depressed", "stalwart"),
        ] {
            let mut state = capture.state.clone();
            let mut seeds = state.rng.snapshot();
            seeds.insert("Rules".into(), 1);
            state.rng = TracedStreams::from_states(seeds).unwrap();
            for (field, value) in [
                ("affliction_type_id", affliction),
                ("virtue_type_id", virtue),
            ] {
                state
                    .properties
                    .set(
                        &hero.document,
                        &format!("{}/{field}", hero.path),
                        Value::String(value.into()),
                    )
                    .unwrap();
            }
            let before = state.properties.clone();
            assert!(killing_blow(&mut state, &capture.game, skill, hero.key, victim).is_err());
            assert_eq!(state.rng.message_count(), 1);
            for name in before.coverage().keys() {
                assert_eq!(
                    state.properties.export(name).unwrap(),
                    before.export(name).unwrap()
                );
            }
        }
        assert_eq!(dd_data::execution004::violations(), violations);
    }
}

pub fn clear_corpses(
    state: &mut BattleState,
    game: &GameData,
    dead: &[ActorKey],
) -> Result<(), String> {
    clear_corpses_with_critical(state, game, dead, &[])
}
pub fn clear_corpses_with_critical(
    state: &mut BattleState,
    game: &GameData,
    dead: &[ActorKey],
    critical_dead: &[ActorKey],
) -> Result<(), String> {
    clear_after_damage(state, game, dead, critical_dead, None)
}

pub(crate) fn clear_after_damage(
    state: &mut BattleState,
    game: &GameData,
    dead: &[ActorKey],
    critical_dead: &[ActorKey],
    self_killed: Option<ActorKey>,
) -> Result<(), String> {
    let no_credit = self_killed.as_slice();
    clear_after_damage_with_credit_policy(state, game, dead, critical_dead, no_credit)
}

pub(crate) fn clear_monster_effect_kills(
    state: &mut BattleState, game: &GameData, dead: &[ActorKey],
) -> Result<(), String> {
    // A Monster's authored Kill effect writes damage kind 14 / source 10.
    // Its victims receive normal death cleanup without Hero kill credit.
    clear_after_damage_with_credit_policy(state, game, dead, &[], dead)
}

pub(crate) fn remove_cleared_corpses(
    state: &mut BattleState, game: &GameData, corpses: &[ActorKey],
) -> Result<(), String> {
    clear_after_damage_with_credit_policy(state, game, corpses, &[], corpses)
}

pub(crate) fn clear_round_deaths(
    state: &mut BattleState, game: &GameData, dead: &[ActorKey], expired: &[ActorKey],
) -> Result<(), String> {
    clear_after_damage_with_credit_policy(state, game, dead, &[], expired)
}

fn apply_monster_death_damage(state: &mut BattleState, game: &GameData, source: &Actor) -> Result<(), String> {
    let Some((family, amount)) = &source.definition.mechanics.boss.death_damage else {
        return Ok(());
    };
    let resolver = crate::combat_stats::Resolver::new(game)?;
    // Monster::OnDeathFinishInternal dispatches to living Monsters of the
    // authored base class, excluding the source GUID, with damage type 11.
    let targets = state.actors.clone();
    for target in targets.iter().filter(|target| target.key.side == Side::Monsters
        && target.hero.is_none() && target.key != source.key
        && target.definition.mechanics.family == *family)
    {
        let before = state.hp(target.key)?;
        if before <= 0.0 {
            continue;
        }
        let factor = resolver.dot_damage_factor(state, target)?;
        let amount = (*amount as f32 * factor).round().max(0.0);
        if crate::health_damage_block::consume(state, target, amount, 11)? {
            continue;
        }
        let after = before - amount;
        if after <= 0.0 && !crate::monster_life::awaits_death_skill(state, target) {
            return Err("无法预测: lethal Monster death damage and phase transition".into());
        }
        crate::monster_life::damage(state, target.key, 11, false)?;
        for (field, value) in [("damage_source_data", source.key.guid), ("damage_source_type", 5), ("damage_type", 11)] {
            state.properties.set(&target.document, &format!("{}/{field}", target.actor_path), Value::Uint32(value))?;
        }
        crate::shared_health::write_hp(state, target, after)?;
    }
    Ok(())
}

fn clear_after_damage_with_credit_policy(
    state: &mut BattleState, game: &GameData, dead: &[ActorKey], critical_dead: &[ActorKey],
    no_credit: &[ActorKey],
) -> Result<(), String> {
    let (all, exempt) = crate::shared_health::complete_deaths(state, dead, no_credit)?;
    let (dead, no_credit) = (all.as_ref(), exempt.as_ref());
    let awaiting_phase = |key: &ActorKey| state.actors.iter().find(|actor| actor.key == *key)
        .is_some_and(|actor| crate::monster_life::awaits_death_skill(state, actor));
    let mut dead: Vec<_> = dead.iter().copied().filter(|key| !awaiting_phase(key)).collect();
    crate::controlled011::release_after_death(state, game, &dead)?;
    let mut transformed = Vec::new();
    if state.input_context.boss_rules() {
        for &key in &dead {
            if crate::monster_spawn::hatch_after_death(state, game, key)? {
                transformed.push(key);
                continue;
            }
            if state.actors.iter().any(|actor| actor.key == key && actor.definition.mechanics.boss.death.carry_min.is_some())
                && crate::monster_spawn::carry_health_death(state, game, key, None)?
            {
                transformed.push(key);
            }
        }
    }
    dead.retain(|key| !transformed.contains(key));
    let critical_dead: Vec<_> = critical_dead.iter().copied().filter(|key| dead.contains(key)).collect();
    let (dead, critical_dead) = (dead.as_slice(), critical_dead.as_slice());
    if critical_dead.iter().any(|key| !dead.contains(key)) {
        return Err("无法预测: critical cleanup target was not killed".into());
    }
    if dead.is_empty() {
        return crate::farm_wave::finish_after_deaths(state, game);
    }
    let enemies = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Monsters)
        .cloned()
        .collect::<Vec<_>>();
    let contiguous = |omitted: &BTreeSet<ActorKey>| {
        let mut rank = 0u32;
        enemies.iter().filter(|actor| !omitted.contains(&actor.key)).all(|actor| {
            let size = u32::from(actor.definition.size);
            if size == 0 {
                return state.steam_qualification.is_some() && actor.formation_mask == 0
                    && (actor.definition.mechanics.lifecycle.turns == 0 || dead.contains(&actor.key));
            }
            if size > 4 || rank + size > 4 {
                return false;
            }
            let matches = actor.formation_mask == ((1u32 << size) - 1) << rank;
            rank += size;
            matches
        })
    };
    if !contiguous(&BTreeSet::new()) {
        // Forced movement can compact the living formation before the
        // cleared corpse leaves the physical list. Its old mask is retained.
        let mut omitted = BTreeSet::new();
        if state.steam_qualification.is_some() {
            omitted.extend(dead.iter().copied()
                .filter(|key| state.input_context.compacted_attack_deaths.contains(key)));
            for actor in enemies.iter().filter(|actor| actor.is_corpse()
                && dead.contains(&actor.key) && no_credit.contains(&actor.key))
            {
                if !crate::monster_life::pending_death_counts_for_rerank(state, game, actor)? {
                    omitted.insert(actor.key);
                }
            }
        }
        if omitted.is_empty() || !contiguous(&omitted) {
            return Err("无法预测: corpse removal outside contiguous native enemy order".into());
        }
    }
    let mut replacements = BTreeMap::new();
    for key in dead {
        let actor = enemies
            .iter()
            .find(|a| a.key == *key)
            .ok_or("native corpse absent")?;
        if state.hp(*key)? > 0.0 {
            return Err("无法预测: nondead actor in death cleanup".into());
        }
        if !actor.is_corpse() {
            let released = state.input_context.boss_rules() && crate::captor011::release_on_death(state, game, actor)?;
            let doc = game.monster_document_ref(&actor.class)?;
            // No inference from Blueprint.corpse=None: unknown death_class
            // types can produce that same legacy value.
            if [
                "shared_health",
                "controller",
                "companion",
                "captor_empty",
                "captor_full",
                "shape_shifter",
                "additional_effect",
            ]
            .iter()
            .any(|name| doc.records_keyed(name).next().is_some() && !(released && *name == "captor_full")
                && !(state.steam_qualification.is_some() && matches!(*name, "shared_health" | "shape_shifter"))
                && !(state.input_context.steam_boss_rules && match *name {
                    // The controller already returned its Heroes before this
                    // scan; the native death-class check is then shared.
                    "controller" => actor.definition.mechanics.boss.controller_stress.is_some(),
                    "companion" => actor.definition.mechanics.boss.companion.is_some(),
                    "captor_empty" => actor.definition.mechanics.boss.empty.is_some(),
                    "additional_effect" => crate::monster_life::only_trinket_exclusions(&doc),
                    _ => false,
                }))
                || (!state.input_context.boss_rules() && actor.definition.mechanics.boss.death_damage.is_some())
            {
                return Err(
                    format!("无法预测: living-monster death/replacement corpse special mechanism ({})", actor.class),
                );
            }
            // The class may name a potential master even in ordinary fights
            // (brigands->cannon, courtyard insects->baron). Native5e4a10
            // binds on a matching family/class event. A bound dependant
            // cannot remain alive at a stable decision after its last master
            // is removed. Refuse every context with an actual master present.
            if let Some(master) = &actor.definition.mechanics.life_link
                && !state.input_context.boss_rules()
                && !crate::reinforcements::collector_head(state, actor)
            {
                if enemies
                    .iter()
                    .any(|a| a.definition.mechanics.family == *master)
                {
                    return Err("无法预测: active life-link master/dependant death".into());
                }
            }
            let death = doc.records_keyed("death_class").collect::<Vec<_>>();
            if death.len() > 1 {
                return Err("无法预测: multiple death_class records".into());
            }
            if let Some(record) = death.first() {
                if crate::monster_life::dot_replacement_disabled(state,game,actor)? {continue;}
                if crate::monster_life::available(state) && !crate::monster_life::valid(state,game,actor)? {continue;}
                if dd_data::combat::text(record, "type")? != "corpse"
                    || record.params.iter().any(|p| {
                        !["type", "monster_class_id", "is_valid_on_crit"].contains(&p.name.as_str())
                    })
                {
                    return Err("无法预测: special death_class transformation".into());
                }
                // Native58bbac..58bbbc clears the death-class eligibility
                // for a critical death when the original class's ec1 flag
                // (is_valid_on_crit) is false.5e2bf6 then refuses transformation.
                let critical_removes = if critical_dead.contains(key) {
                    match dd_data::combat::text(record, "is_valid_on_crit")?
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "false" => true,
                        "true" => false,
                        _ => return Err("无法预测: invalid original critical corpse flag".into()),
                    }
                } else {
                    false
                };
                let class = dd_data::combat::text(record, "monster_class_id")?;
                let definition = crate::prepared_data::monster(game, class)?;
                let steam_scaled_corpse = state.steam_qualification.is_some()
                    && crate::monster_life::available(state)
                    && game.overlay.is_new_game_plus;
                if !class.starts_with("corpse_")
                    || definition.mechanics.lifecycle.turns != 0
                    || definition.size != actor.definition.size
                    || definition.skills.iter().any(|s| s.tactical.boss.starting_cooldown != 0)
                    || (game.overlay.is_new_game_plus && !steam_scaled_corpse)
                {
                    return Err("无法预测: nonordinary corpse definition/size/mode".into());
                }
                // Native death mask includes16384;46e32d dispatches470100,
                // whose predicate removes stat43 (stealth), independently
                // of the positive/negative stat-category clear flags.
                // Stat2/3's initializer writes a zero category flag at
                // registered name table+45;46f280 selects death-mask4's clear flag.
                // Their saved source2 condition is irrelevant to removal.
                // Other existing Buff types still need their own proof.
                let buffs = state
                    .properties
                    .subtree(&actor.document, &format!("{}/buff_group", actor.actor_path))?;
                let mode = state.properties.value(
                    &actor.document, &format!("{}/current_mode_id", actor.actor_path),
                )?;
                // SetMonsterClass clears the old mode and installs the new
                // class default. These source modes have no removal callbacks.
                let plain_mode = match *mode {
                    Value::Uint32(0) => true,
                    Value::Uint32(mode) if state.steam_qualification.is_some() =>
                        crate::mode_effect::plain_monster_mode(game, &actor.class, mode)?
                            && crate::prepared_data::monster_modes(game, class)?.is_empty(),
                    _ => false,
                };
                let unknown_buff = if critical_removes { None } else {
                    buffs.children()?.iter().find(|b| {
                        let stat = b.at("stat_type").and_then(Node::value);
                        let rule = b.at("rule").and_then(Node::value);
                        let stealth =
                            stat == Ok(&Value::Uint32(43)) && rule == Ok(&Value::Uint32(0));
                        let instant = matches!(stat, Ok(Value::Uint32(2 | 3)))
                            && b.at("source").and_then(Node::value) == Ok(&Value::Uint32(2))
                            && matches!(rule, Ok(Value::Uint32(13 | 14)));
                        // Windows72490 marks guard_blocked44 and
                        // crit_received_chance45 non-status as well. The
                        // same original death-mask reset removes them.
                        let ordinary_stat = b.at("source").and_then(Node::value) == Ok(&Value::Uint32(1))
                            && match (stat.clone(), rule.clone()) {
                                (Ok(Value::Uint32(2 | 3 | 11 | 14 | 30 | 44 | 45)), Ok(Value::Uint32(0))) => true,
                                // The Steam death reset removes poison chance and duration
                                // with the other non-status modifiers.
                                (Ok(Value::Uint32(12 | 55)), Ok(Value::Uint32(0))) =>
                                    state.steam_qualification.is_some(),
                                // The native predicate uses the stat
                                // category for both HP and target-status rules.
                                (Ok(Value::Uint32(2 | 3)), Ok(Value::Uint32(4 | 13))) =>
                                    state.steam_qualification.is_some()
                                    && b.at("remove_if_not_active").and_then(Node::value) == Ok(&Value::Bool(false)),
                                _ => false,
                            };
                        // The native death-reset predicate uses the stat
                        // category. Recovery stun resistance is non-status
                        // stat 11 as well, with the built-in source 12.
                        let stun_recovery = state.steam_qualification.is_some()
                            && stat == Ok(&Value::Uint32(11))
                            && b.at("source").and_then(Node::value) == Ok(&Value::Uint32(12))
                            && b.at("id").and_then(Node::value).is_ok_and(|v| {
                                matches!(v, Value::String(id) if id == "STUNRECOVERYBUFF")
                            })
                            && rule == Ok(&Value::Uint32(0));
                        let dot = matches!(stat,Ok(Value::Uint32(4 | 5)))
                            && b.at("source").and_then(Node::value)==Ok(&Value::Uint32(1))
                            && rule==Ok(&Value::Uint32(0))
                            && b.at("duration_type").and_then(Node::value)==Ok(&Value::String("before_turn".into()));
                        let regeneration = state.steam_qualification.is_some()
                            && stat == Ok(&Value::Uint32(36))
                            && b.at("source").and_then(Node::value) == Ok(&Value::Uint32(1))
                            && rule == Ok(&Value::Uint32(0))
                            && b.at("duration_type").and_then(Node::value) == Ok(&Value::String("before_turn".into()));
                        let mark = state.steam_qualification.is_some()
                            && stat == Ok(&Value::Uint32(1))
                            && b.at("source").and_then(Node::value) == Ok(&Value::Uint32(1))
                            && rule == Ok(&Value::Uint32(0));
                        let guard_link = crate::guarding::steam_guard_rules(state)
                            && matches!((b.at("source").and_then(Node::value), stat.clone(), rule.clone()),
                                (Ok(Value::Uint32(13)), Ok(Value::Uint32(27)), Ok(Value::Uint32(0)))
                                | (Ok(Value::Uint32(14)), Ok(Value::Uint32(26)), Ok(Value::Uint32(0)))
                                | (Ok(Value::Uint32(14)), Ok(Value::Uint32(2 | 3)), Ok(Value::Uint32(25))));
                        let ally_aura = state.steam_qualification.is_some()
                            && crate::buffs::is_living_monster_aura(b);
                        let cobra_crit = crate::hp_reaction011::cobra_stealth_crit(state, actor, b) == Ok(true);
                        let farm_light = state.input_context.farm_wave.is_some()
                            && b.at("source").and_then(Node::value) == Ok(&Value::Uint32(crate::farm_wave::LIGHT_SOURCE));
                        (!stealth && !instant && !ordinary_stat && !stun_recovery && !dot && !regeneration && !mark
                            && !guard_link && !ally_aura && !cobra_crit && !farm_light)
                            || b.at("is_false_rule").and_then(Node::value)
                                != Ok(&Value::Bool(false))
                    })
                };
                if let Some(buff) = unknown_buff {
                    return Err(format!("无法预测: corpse Buff {}: id={:?}, stat={:?}, source={:?}, rule={:?}",
                        actor.class, buff.at("id").and_then(Node::value), buff.at("stat_type").and_then(Node::value),
                        buff.at("source").and_then(Node::value), buff.at("rule").and_then(Node::value)));
                }
                if !state.properties.children(&actor.document, &format!("{}/actor_dot", actor.actor_path))?.is_empty()
                    || !plain_mode
                {
                    return Err(format!("无法预测: corpse transformation with existing DOT/mode ({})", actor.class));
                }
                let corpse_doc = game.monster_document_ref(class)?;
                let stat = corpse_doc
                    .records_keyed("stats")
                    .next()
                    .ok_or("missing corpse stats")?;
                let mut hp = crate::native_number::darkest(dd_data::combat::text(stat, "hp")?)?;
                if steam_scaled_corpse {
                    hp = crate::monster_spawn::steam_scaled_hp(game, &corpse_doc, hp)?;
                }
                let name = crate::native_localization::monster_name(state, game, class)?;
                if state.properties.value(
                    &actor.document,
                    &format!("{}/death_class/monster_class_id", actor.path),
                )? != &Value::Uint32(dd_data::dson013::hash(class))
                {
                    return Err(
                        "无法预测: runtime death class differs from original definition".into(),
                    );
                }
                if !critical_removes {
                    replacements.insert(*key, (class.to_owned(), definition, hp, name));
                }
            }
        } else if !no_credit.contains(key) && state.queue.iter().any(|q| q.actor == Some(*key)) {
            return Err("无法预测: corpse still present in physical initiative queue".into());
        }
        for field in ["controlling_actor_guid", "controlling_duration"] {
            if state
                .properties
                .value(&actor.document, &format!("{}/{field}", actor.actor_path))?
                != &Value::Uint32(0)
            {
                return Err("无法预测: controlled corpse cleanup not implemented".into());
            }
        }
    }
    for actor in enemies.iter().filter(|actor| dead.contains(&actor.key)) {
        // A dead provider's links end with it, whichever guard skill made them.
        if crate::guarding::steam_guard_rules(state) {
            crate::guarding::clear(state, actor.key, Some(actor.key.guid))?;
        }
    }
    let survivors = enemies
        .iter()
        .filter(|a| !dead.contains(&a.key) || replacements.contains_key(&a.key))
        .cloned()
        .collect::<Vec<_>>();
    if state.input_context.farm_wave.is_none() && survivors
        .iter()
        .all(|a| a.is_corpse() || replacements.contains_key(&a.key))
    {
        return Err(
            "无法预测: final living enemy absent; combat-end cleanup not implemented".into(),
        );
    }
    credit_monster_deaths(state, game, dead, no_credit)?;
    let path = "/base_root/battle/enemies";
    let mut group = state.properties.subtree("battle-heroes", path)?;
    if group.children()?.len() != enemies.len() {
        return Err("native enemy tree/order count differs".into());
    }
    let mut kept = vec![];
    for (row, actor) in group.children()?.iter().zip(&enemies) {
        let identity = if actor.hero.is_some() { "data/roster_guid" } else { "data/battle_guid" };
        if row.at(identity)?.value()? != &Value::Uint32(actor.key.guid) {
            return Err("无法预测: native enemy tree/identity order mismatch".into());
        }
        if let Some((class, _, hp, name)) = replacements.get(&actor.key) {
            let mut row = row.clone();
            row.at_mut("data/actor/current_hp")?.set(Value::Float32 {
                bits: hp.to_bits(),
                value: f64::from(*hp),
            })?;
            row.at_mut("data/actor/name")?
                .set(Value::String(name.clone()))?;
            row.at_mut("data/actor/performing_turn")?
                .set(Value::Uint32(0))?;
            row.at_mut("data/actor/current_mode_id")?.set(Value::Uint32(0))?;
            // Native corpse flags reset non-status Buffs, stun and stealth;
            // The native registry classifies marks and HP DOTs as statuses.
            row.at_mut("data/actor/buff_group")?.children_mut()?.retain(|buff|
                matches!(buff.at("stat_type").and_then(Node::value), Ok(Value::Uint32(1 | 4 | 5)))
                    || state.steam_qualification.is_some() &&
                        buff.at("stat_type").and_then(Node::value) == Ok(&Value::Uint32(88)));
            row.at_mut("data/actor/stunned")?.set(Value::Float32{bits:0,value:0.0})?;
            if state.steam_qualification.is_some() {
                // The same native transform mask clears stun and Daze (484abe).
                row.at_mut("data/actor/dazed")?.set(Value::Float32 { bits: 0, value: 0.0 })?;
            }
            // The supported ordinary corpse class change clears the old
            // MonsterBrain cooldown map before installing the corpse class.
            // Linux SetMonsterClass/ClearMonsterSkillCooldowns identifies the
            // hypothesis; native development samples judge its Windows path.
            for field in ["skill_cooldown_keys", "skill_cooldown_values"] {
                row.at_mut(&format!("data/monster_brain/{field}"))?
                    .set(Value::Words(vec![]))?;
            }
            row.at_mut("data/monster_class")?
                .set(Value::String(class.clone()))?;
            row.at_mut("data/previous_monster_class")?
                .set(Value::Uint32(dd_data::dson013::hash(&actor.class)))?;
            let data = row.at_mut("data")?.children_mut()?;
            let at = data
                .iter()
                .position(|n| n.name == "death_class")
                .ok_or("missing saved death class")?;
            data.remove(at);
            if data.iter().any(|n| n.name == "monster_class_check_counter") {
                return Err("无法预测: preexisting class check counter transformation".into());
            }
            let at = data
                .iter()
                .position(|n| n.name == "actor")
                .ok_or("missing saved Actor")?;
            data.insert(
                at + 1,
                Node::primitive("monster_class_check_counter", Value::Uint32(0)),
            );
            if state.steam_qualification.is_some() {
                state.set_immobilized(actor.key, false)?;
            }
            crate::monster_life::corpse_class(state,actor.key)?;
            kept.push(row);
        } else if !dead.contains(&actor.key) {
            kept.push(row.clone());
        }
    }
    for (index, row) in kept.iter_mut().enumerate() {
        row.name = index.to_string();
    }
    *group.children_mut()? = kept;
    let mut properties = state.properties.clone();
    let mut queue = state.queue.clone();
    for slot in &mut queue {
        if slot.actor.is_some_and(|key| dead.contains(&key)) {
            if slot.raw.len() < 8 {
                return Err("invalid physical queue record".into());
            }
            // Original59276/0051->0052 clears the actor pointer only. The
            // priority, flags and opaque tail stay in their physical slot.
            slot.raw[..8].fill(0);
            slot.actor = None;
        }
    }
    let initiative_path = "/base_root/battle/initiative/monsters";
    let mut initiative = properties.subtree("battle-heroes", initiative_path)?;
    let mut retained = Vec::new();
    for row in initiative.children()? {
        let guid = match row.at("battle_guid")?.value()? {
            Value::Uint32(n) => *n,
            _ => return Err("invalid native initiative GUID".into()),
        };
        if !dead
            .iter()
            .any(|key| key.side == Side::Monsters && key.guid == guid)
        {
            let mut row = row.clone();
            row.name = retained.len().to_string();
            retained.push(row);
        }
    }
    *initiative.children_mut()? = retained;
    properties.replace_subtree("battle-heroes", initiative_path, initiative)?;
    properties.replace_subtree("battle-heroes", path, group)?;
    let mut actors = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .cloned()
        .collect::<Vec<_>>();
    let mut rank = 0;
    for (index, mut actor) in survivors.into_iter().enumerate() {
        if let Some((class, definition, _, _)) = replacements.get(&actor.key) {
            actor.class = class.clone();
            actor.definition = definition.clone();
            if state.steam_qualification.is_some() {
                actor.death_wildfire_spread = Some(false);
            }
        }
        let mask = ((1u32 << actor.definition.size) - 1) << rank;
        rank += actor.definition.size as u32;
        if actor.hero.is_none() {
            actor.path = format!("{path}/{index}/data");
            actor.actor_path = format!("{}/actor", actor.path);
        }
        if actor.formation_mask != mask {
            // Actor::SetRanks468860 writes1018, then clears the qword
            //1064 (rounds_in_ranks and check_round_ranks) on a change.
            for field in ["rounds_in_ranks", "check_round_ranks"] {
                properties.set(
                    &actor.document,
                    &format!("{}/{field}", actor.actor_path),
                    Value::Uint32(0),
                )?;
            }
        }
        actor.formation_mask = mask;
        actors.push(actor);
    }
    if let Some(reason) = crate::loot::append_nonterminal_deaths(state, game, dead, &mut properties)? {
        state.route_loot_error = Some(reason.into());
    }
    state.properties = properties;
    let before = std::mem::replace(&mut state.actors, Arc::new(actors));
    state.queue = queue;
    crate::movement::after_rerank(state, &before, Side::Monsters)?;
    for source in enemies.iter().filter(|actor| dead.contains(&actor.key)) {
        if replacements.contains_key(&source.key) {
            crate::raid_modifier011::clear_from_replaced_body(state, source.key);
        } else {
            state.live_runtime_buffs.remove(&source.key);
        }
        apply_monster_death_damage(state, game, source)?;
    }
    if state.input_context.farm_wave.is_none() {
        crate::raid_modifier011::record_deaths(state, game, &enemies, dead)?;
    }
    crate::farm_wave::finish_after_deaths(state, game)
}
