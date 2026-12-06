//! Ordinary Hero critical relief/class Buffs and per-target Monster
//! critical stress. Resolve reactions and special critical deaths stay unknown.
use crate::{
    action::TargetResult,
    battle_state::{BattleState, Side},
    combat_stats::Resolver,
    effects::Applied,
    native_schema::Value,
    skill_buffs::stat_buff_node,
};
use dd_data::combat::{GameData, Skill};
use dd_rng_exact::trace::Call;

/// Original59f350 critical-received branch: victim first, then companions,
/// using stress source9. This is distinct from Hero critical relief5a0c50.
pub fn monster_stress(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    target: &TargetResult,
) -> Result<Vec<Applied>, String> {
    let performer = state.current_actor()?.key;
    monster_stress_for_actor(state, game, skill, target, performer)
}

pub(crate) fn monster_stress_for_actor(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    target: &TargetResult,
    performer: crate::battle_state::ActorKey,
) -> Result<Vec<Applied>, String> {
    if !target.result.hit || !target.result.critical {
        return Ok(vec![]);
    }
    let performer = state.actors.iter().find(|actor| actor.key == performer)
        .ok_or("Monster critical performer absent")?.clone();
    monster_stress_from(state, game, &performer, skill, target)
}

pub(crate) fn monster_stress_from(
    state: &mut BattleState, game: &GameData, performer: &crate::battle_state::Actor,
    skill: &Skill, target: &TargetResult,
) -> Result<Vec<Applied>, String> {
    if !target.result.hit || !target.result.critical {
        return Ok(vec![]);
    }
    let victim = target.target;
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    let control_involved = steam && (performer.hero.is_some()
        || state.actors.iter().any(|actor| actor.key.side == Side::Monsters && actor.hero.is_some()));
    if !steam && (performer.key.side != Side::Monsters || victim.side != Side::Heroes) {
        return Err("无法预测: critical-received sides".into());
    }
    let mut heroes = state
        .actors
        .iter()
        .filter(|a| a.hero.is_some() && a.key.side == if control_involved { victim.side } else { Side::Heroes })
        .cloned()
        .collect::<Vec<_>>();
    let at = heroes
        .iter()
        .position(|a| a.key == victim)
        .ok_or("critical victim absent")?;
    let victim_actor = heroes.remove(at);
    // Steam 5bba7d dispatches a slain target to the kill branch before
    // checking the hit and critical flags. A living Hero at 0 HP stays eligible.
    if steam && crate::lifecycle::hero_is_dead(state, &victim_actor)? {
        return Ok(vec![]);
    }
    heroes.insert(0, victim_actor);
    let resolver = Resolver::new(game)?;
    let chance_light = resolver
        .critical_stress_light(state)?
        .stress_chance_increase as f32
        / 100.0;
    let rules = &game.rules.stress.monster_crit;
    let mut out = vec![];
    for actor in heroes {
        let dead = crate::lifecycle::hero_is_dead(state, &actor)?;
        if dead && !steam {
            return Err("无法预测: critical stress at death door".into());
        }
        let affliction = state.properties.value(
            &actor.document,
            &format!("{}/affliction_type_id", actor.path),
        )?;
        let afflicted = affliction != &Value::String(String::new());
        let aligned_affliction = matches!(affliction,
            Value::String(id) if crate::resolve::steam_affliction(state, game, id));
        let virtue = state
            .properties
            .value(&actor.document, &format!("{}/virtue_type_id", actor.path))?;
        // Native59f619/59f68d call the common46ae00 source9 wrapper;
        // Stalwart's permanent Buffs enter the same resolved arithmetic.
        // This is not an Effect4aae10 call and adds no trait-gate draw.
        let virtuous = virtue != &Value::String(String::new());
        if !dead && !state.input_context.stop_at_settlement && (afflicted && !aligned_affliction
            || virtuous && !matches!(virtue, Value::String(id) if crate::resolve::supports_virtue(state, game, id)))
        {
            return Err("无法预测: critical stress trait reaction".into());
        }
        let own = actor.key == victim;
        let chance = (if own {
            rules.relief_chance
        } else {
            rules.companion_relief_chance
        }) as f32
            + chance_light;
        let roll = state
            .rng
            .draw(
                "Rules",
                if own {
                    "critical victim stress gate (59f5f4)"
                } else {
                    "critical companion stress gate (59f668)"
                },
                Call::Uniform,
            )?
            .parse::<f32>()
            .map_err(|e| e.to_string())?;
        // 5bbd68 samples every other Hero still in the party vector.
        // A dead companion's stress callback returns without writing.
        let accepted = chance > roll && !dead;
        let path = format!("{}/m_Stress", actor.path);
        let before = state.properties.float(&actor.document, &path)?;
        let mut after = before;
        if accepted {
            let raw = if own {
                rules.stress_relief
            } else {
                rules.companion_stress_relief
            } as f32;
            let amount = resolver.skill_stress_from(state, performer, &actor, skill, raw, "monster_crit")?;
            after = crate::resolve::limit_pending_resolve_pressure(state, actor.key, before + amount);
            let onset = (state.input_context.stop_at_settlement || state.steam_qualification.is_some())
                && !afflicted && !virtuous
                && before < 100.0 && (100.0..200.0).contains(&after);
            let existing_affliction = (state.input_context.stop_at_settlement || aligned_affliction) && afflicted
                && !virtuous && after < 200.0;
            let already_resolving = after < 200.0 && crate::resolve::has_pending(state, actor.key);
            let max_stress = state.steam_qualification.is_some() && state.route_loot.is_some()
                && (aligned_affliction && !virtuous || virtuous && !afflicted)
                && before < 200.0 && after >= 200.0 && !crate::resolve::has_pending(state, actor.key);
            let existing_virtue = state.steam_qualification.is_some() && virtuous && after < 200.0;
            if !after.is_finite() || (after >= 100.0 && !onset && !existing_affliction && !already_resolving && !existing_virtue && !max_stress) {
                return Err("无法预测: critical stress resolve/heart-attack transition".into());
            }
            if max_stress {
                after = crate::resolve::settle_max_stress(state, game, &actor)?;
            } else {
                state.properties.set(&actor.document, &path, Value::Float32 {
                    bits: after.to_bits(), value: f64::from(after),
                })?;
                if onset {
                    crate::resolve::begin_pending(state, game, skill, &actor)?;
                    after = state.properties.float(&actor.document, &path)?;
                }
            }
        }
        out.push(Applied {
            name: "monster_critical_stress".into(),
            target: actor.key,
            cached_roll: roll,
            threshold: chance,
            accepted,
            stress_before: Some(before),
            stress_after: Some(after),
            buff: None,
        });
    }
    Ok(out)
}

pub fn party_relief(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    results: &[TargetResult],
) -> Result<Vec<Applied>, String> {
    let performer = state.current_actor()?.key;
    party_relief_for_actor(state, game, skill, results, performer)
}
/// A Riposte result belongs to the counterattacker, while the physical
/// scheduler still points to the incoming Monster. Never move that cursor
/// merely to reuse critical relief's actor context (native594810/5a0c50).
pub fn party_relief_for_actor(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    results: &[TargetResult],
    performer: crate::battle_state::ActorKey,
) -> Result<Vec<Applied>, String> {
    if !results.iter().any(|r| r.result.critical) {
        return Ok(vec![]);
    }
    let performer = state
        .actors
        .iter()
        .find(|a| a.key == performer)
        .ok_or("critical performer absent")?
        .clone();
    let controlled_battle = state.steam_qualification.is_some() && state.route_loot.is_some()
        && state.actors.iter().any(|actor| actor.key.side == Side::Monsters && actor.hero.is_some());
    if performer.hero.is_none() || (performer.key.side != Side::Heroes && !controlled_battle) {
        return Err("无法预测: Monster critical stress".into());
    }
    //5a0c90 ORs every result's critical flag. Then5a0d86 scans all targets
    //for the first class allowing relief;5a0db2 samples the party once.
    //Eligibility is not restricted to the particular critical recipient.
    let mut eligible=false;
    for result in results {
        let target = state
            .actors
            .iter()
            .find(|a| a.key == result.target)
            .ok_or("critical target absent")?;
        if controlled_battle && target.hero.is_some() {
            eligible = true;
            break;
        }
        if target.key.side != Side::Monsters {
            return Err("无法预测: special critical target effects".into());
        }
        if state.steam_qualification.is_some() && target.hero.is_some() {
            eligible = true;
            break;
        }
        // MonsterClass ctor4bd350 writes1 to+f8f. Parser4bfbd5 replaces it
        // only for an explicit .can_relieve_stress_from_crit field.
        let doc = game.monster_document(&target.class)?;
        let modifiers = doc.records_keyed("battle_modifier").collect::<Vec<_>>();
        if modifiers.len() > 1 {
            return Err("无法预测: ambiguous critical battle modifier".into());
        }
        let enabled = match modifiers
            .first()
            .and_then(|r| r.param("can_relieve_stress_from_crit"))
        {
            None => true,
            Some(p) if p.values.len() == 1 => match p.values[0].text.to_ascii_lowercase().as_str() {
                "true" => true,
                "false" => false,
                _ => return Err("invalid critical relief flag".into()),
            },
            _ => return Err("ambiguous critical relief flag".into()),
        };
        if !enabled {continue;}
        //5a0d9b checks MonsterClass+f8f before sampling the party. The separate
        //ActorClass+578 flag only filters class effects, not this relief gate.
        //A target disabling relief can therefore return before trait reactions.
        if target
            .definition
            .mechanics
            .boss
            .restrictions
            .no_crit_effects
        {
            return Err("无法预测: enabled critical relief with disabled class effects".into());
        }
        eligible=true;
        break;
    }
    if !eligible{return Ok(vec![])}
    let rules = game.overlay.json("shared/rules.json")?;
    let rules = rules
        .get("player_crit")
        .ok_or("missing original player_crit rules")?;
    let number = |key: &str| -> Result<f32, String> {
        let n = rules
            .get(key)
            .and_then(|v| v.as_f64())
            .ok_or_else(|| format!("missing player_crit.{key}"))? as f32;
        if !n.is_finite() {
            return Err("nonfinite critical rule".into());
        }
        Ok(n)
    };
    let actors = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .cloned()
        .collect::<Vec<_>>();
    for actor in &actors {
        if crate::lifecycle::hero_is_dead(state, actor)? {
            if state.steam_qualification.is_none() {
                return Err("无法预测: critical relief at death door".into());
            }
            continue;
        }
        let affliction = state.properties.value(
            &actor.document,
            &format!("{}/affliction_type_id", actor.path),
        )?;
        if affliction != &Value::String(String::new())
            && !matches!(affliction, Value::String(id) if crate::resolve::steam_affliction(state, game, id))
        {
            return Err("无法预测: critical relief resolve reaction".into());
        }
        let virtue = state
            .properties
            .value(&actor.document, &format!("{}/virtue_type_id", actor.path))?;
        //Hero+128 is the original46b050, including for Stalwart. It neither
        //blocks nor adds a trait draw; permanent trait Buffs still contribute
        //through the resolver. Affliction recovery stays unknown here.
        //The native46b14a zero-stress branch clears11dc/11e0, not11e4.
        if !matches!(virtue, Value::String(id) if id.is_empty() || crate::resolve::supports_virtue(state, game, id)) {
            return Err("无法预测: critical relief resolve reaction".into());
        }
    }
    let resolver = Resolver::new(game)?;
    let mut applied = vec![];
    // Native5a0c50 runs before59f350 but after a moving skill changes party
    // order. Every Hero is sampled, including the performer's100% gate.
    for actor in actors {
        let own = actor.key == performer.key;
        let chance = number(if own {
            "relief_chance"
        } else {
            "companion_relief_chance"
        })?;
        let roll = state
            .rng
            .draw(
                "Rules",
                format_args!("critical relief {:?} (5a0e04)", actor.key),
                Call::Uniform,
            )?
            .parse::<f32>()
            .map_err(|e| e.to_string())?;
        // Steam 5bd504 samples every party member still in the vector.
        // The Hero callback at 481728 returns before changing a dead actor.
        let accepted = chance > roll && !crate::lifecycle::hero_is_dead(state, &actor)?;
        let path = format!("{}/m_Stress", actor.path);
        let before = state.properties.float(&actor.document, &path)?;
        let mut after = before;
        if accepted {
            let amount = (resolver.stress_relief_from(state, &performer, &actor, skill, "hero_crit")?
                * number(if own {
                    "stress_relief"
                } else {
                    "companion_stress_relief"
                })?)
            .round();
            if amount > 0.0 {
                let next = before - amount;
                let steam_recovery = state.steam_qualification.is_some() && state.route_loot.is_some();
                if !steam_recovery && (next <= 0.0 || crate::resolve::has_pending(state, actor.key)) && state.properties.value(
                    &actor.document, &format!("{}/affliction_type_id", actor.path),
                )? != &Value::String(String::new()) {
                    return Err("无法预测: critical relief affliction recovery boundary".into());
                }
                after = crate::resolve::settle_stress_relief(state, game, &actor, next,
                    "critical relief reached zero (46b130)")?;
                state.properties.set(
                    &actor.document,
                    &path,
                    Value::Float32 {
                        bits: after.to_bits(),
                        value: f64::from(after),
                    },
                )?;
            }
            crate::hp_reaction011::cleanup_actor(state,game,&actor)?;
        }
        applied.push(Applied {
            name: "player_critical_relief".into(),
            target: actor.key,
            cached_roll: roll,
            threshold: chance,
            accepted,
            stress_before: Some(before),
            stress_after: Some(after),
            buff: None,
        });
    }
    Ok(applied)
}

pub fn class_effects(
    state: &mut BattleState,
    game: &GameData,
    result: &TargetResult,
) -> Result<Vec<Applied>, String> {
    let performer = state.current_actor()?.key;
    class_effects_for_result(state, game, performer, result)
}
///463922/46393d tests the target class's +578 before appending the
///performer's critical effects. Damage/multiplier and feedback stay separate.
pub(crate) fn class_effects_for_result(
    state: &mut BattleState,
    game: &GameData,
    performer: crate::battle_state::ActorKey,
    result: &TargetResult,
) -> Result<Vec<Applied>, String> {
    if !result.result.hit || !result.result.critical {
        return Ok(vec![]);
    }
    let target = state
        .actors
        .iter()
        .find(|a| a.key == result.target)
        .ok_or("无法预测: critical class target absent")?;
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    if !steam && target.key.side != Side::Monsters {
        return Err("无法预测: critical class target side not aligned".into());
    }
    if target
        .definition
        .mechanics
        .boss
        .restrictions
        .no_crit_effects
    {
        let doc = game.monster_document(&target.class)?;
        let rows = doc.records_keyed("crit").collect::<Vec<_>>();
        if rows.len() != 1
            || rows[0].params.len() != 1
            || dd_data::combat::text(rows[0], "is_valid_effects_target")? != "false"
        {
            return Err("无法预测: critical target effects flag lacks explicit source".into());
        }
        return Ok(vec![]);
    }
    class_effects_for_actor(state, game, performer, result.result.target_roll)
}
/// Dispatch class effects from the same TargetData as the ordinary skill queue.
pub(crate) fn steam_class_events(
    state: &mut BattleState, game: &GameData, skill: &Skill, performer: crate::battle_state::ActorKey,
    result: &TargetResult, seen: &mut std::collections::BTreeSet<String>,
) -> Result<(Vec<Applied>, Vec<crate::effects::Pending>), String> {
    let mut applied = Vec::new();
    let mut queued = Vec::new();
    if !result.result.hit || !result.result.critical { return Ok((applied, queued)); }
    let target = state.actors.iter().find(|a| a.key == result.target).ok_or("critical target absent")?;
    if target.definition.mechanics.boss.restrictions.no_crit_effects { return Ok((applied, queued)); }
    let actor = state.actors.iter().find(|a| a.key == performer).ok_or("critical performer absent")?;
    if actor.hero.is_none() || crate::lifecycle::hero_is_dead(state, actor)? { return Ok((applied, queued)); }
    let doc = game.hero_document(&actor.class)?;
    let Some(crit) = doc.records_keyed("crit").next() else { return Ok((applied, queued)) };
    let Some(names) = crit.param("effects") else { return Ok((applied, queued)) };
    for value in &names.values {
        let raw = game.effect_source(&value.text)?;
        if raw.param("on_hit").is_some() && !crate::effects::flag(raw, "on_hit")? { continue; }
        if raw.param("apply_once").is_some() && crate::effects::flag(raw, "apply_once")?
            && !seen.insert(value.text.clone()) { continue; }
        let scope = dd_data::combat::text(raw, "target")?;
        let recipients = match scope {
            "performer" | "global" => vec![performer],
            "target" => vec![result.target],
            "performer_group" | "performer_group_other" => state.actors.iter().filter(|actor|
                actor.key.side == performer.side && (scope == "performer_group" || actor.key != performer))
                .map(|actor| actor.key).collect(),
            "target_group" | "target_enemy_group" => state.actors.iter().filter(|actor|
                (actor.key.side == result.target.side) == (scope == "target_group"))
                .map(|actor| actor.key).collect(),
            _ if game.overlay.estimate_unmodeled => {
                state.input_context.prediction_assumptions.insert(format!("{} 暴击效果 {} 的目标 {} 尚未建模", skill.id, value.text, scope));
                continue;
            }
            _ => return Err(format!("unsupported critical class target {scope}")),
        };
        let individual = raw.param("individual_target_actor_rolls").is_some() && crate::effects::flag(raw, "individual_target_actor_rolls")?;
        for (index, recipient) in recipients.into_iter().enumerate() {
            let pending = crate::effects::Pending { resolved_chance: None, individual_roll: individual && index > 0, name: value.text.clone(), performer, target: recipient,
                roll: result.result.target_roll, critical: true, critical_multiplier: result.result.critical_multiplier };
            if crate::effects::flag(raw, "queue")? { queued.push(pending); }
            else { applied.push(crate::effects::apply(state, game, skill, &pending)?); }
        }
    }
    Ok((applied, queued))
}

/// Riposte594b57 ->5a3aa0 ->463922 includes the counterattacker's class
/// effects. Ordinary59495d uses that same result-cached5a3a42 path.
pub fn class_effects_for_actor(
    state: &mut BattleState,
    game: &GameData,
    performer: crate::battle_state::ActorKey,
    cached_roll: f32,
) -> Result<Vec<Applied>, String> {
    let actor = state
        .actors
        .iter()
        .find(|a| a.key == performer)
        .cloned()
        .ok_or("critical class performer absent")?;
    if actor.hero.is_none() {
        return Err("无法预测: non-Hero critical class effect".into());
    }
    if state.steam_qualification.is_some() && actor.key.side == Side::Monsters
        && crate::lifecycle::hero_is_dead(state, &actor)?
    {
        return Ok(vec![]);
    }
    let doc = game.hero_document(&actor.class)?;
    let records = doc.records_keyed("crit").collect::<Vec<_>>();
    if records.is_empty() {
        return Ok(vec![]);
    }
    if records.len() != 1 || records[0].params.iter().any(|p| p.name != "effects") {
        return Err("无法预测: unknown critical class definition".into());
    }
    let names = records[0]
        .param("effects")
        .ok_or("critical class effects missing")?;
    let mut applied = vec![];
    for value in &names.values {
        let r = game.effect_source(&value.text)?;
        let allowed = [
            "name",
            "target",
            "curio_result_type",
            "chance",
            "buff_source_type",
            "buff_ids",
            "on_hit",
            "on_miss",
            "apply_once",
            "duration",
        ];
        if r.params.iter().any(|p| !allowed.contains(&p.name.as_str()))
            || dd_data::combat::text(r, "target")? != "performer"
            || dd_data::combat::text(r, "buff_source_type")? != "bsrc_crit"
            || dd_data::combat::text(r, "on_hit")? != "true"
            || dd_data::combat::text(r, "on_miss")? != "false"
            || dd_data::combat::text(r, "apply_once")? != "true"
        {
            return Err("无法预测: critical class effect expansion".into());
        }
        Resolver::new(game)?.require_unmodified_buff_duration(state, &actor)?;
        let chance = crate::native_number::darkest(dd_data::combat::text(r, "chance")?)?;
        if !cached_roll.is_finite() || !(0.0..=1.0).contains(&cached_roll) {
            return Err("无法预测: invalid cached critical class roll".into());
        }
        //Both ordinary and Riposte class effects are in463922's result
        //list. The later Rules draw belongs to5a6bcc's critical bark gate,
        //not to their chance.4ab041 still samples Battle on a virtuous Hero.
        crate::effects::trait_acceptance(state, game, r, &actor, "Battle")?;
        let roll = cached_roll;
        let accepted = chance > roll + game.rules.effect_crit_roll_mod as f32;
        let mut first = None;
        if accepted {
            let ids = r.param("buff_ids").ok_or("critical Buff ids missing")?;
            for id in &ids.values {
                let b = game
                    .buffs
                    .get(&id.text)
                    .and_then(|v| v.as_object())
                    .ok_or("无法预测: ambiguous critical Buff definition")?;
                let allowed = [
                    "id",
                    "stat_type",
                    "stat_sub_type",
                    "amount",
                    "duration",
                    "remove_if_not_active",
                    "rule_type",
                    "is_false_rule",
                    "rule_data",
                ];
                if b.keys().any(|k| !allowed.contains(&k.as_str()))
                    || b["remove_if_not_active"] != false
                    || b["is_false_rule"] != false
                {
                    return Err("无法预测: critical Buff operation/defaults not aligned".into());
                }
                let stat = match b["stat_type"].as_str() {
                    Some("combat_stat_add") => 2,
                    Some("combat_stat_multiply") => 3,
                    // Original enum registration727bb, fixed T4 ordinal19:
                    // on_crit_healbuff uses the same native Buff constructor.
                    // This is a healing modifier, not a new healing/RNG event.
                    Some("hp_heal_percent") if b["stat_sub_type"] == "" => 7,
                    Some("stress_heal_percent") if b["stat_sub_type"] == "" => 10,
                    // Named instances copy the library's native stat unchanged
                    // (Linux984f30). Windows72490 registers this as30; the
                    // existing resolver already applies the received modifier.
                    Some("stress_dmg_received_percent") if b["stat_sub_type"] == "" => 30,
                    // Ordinary Plague Doctor critical class Buff. Native
                    // EffectApplyInternal uses the same named-Buff insertion;
                    // its poison chance modifies later resistance gates.
                    Some("poison_chance") if b["stat_sub_type"] == "" => 12,
                    // Original Windows72a59 enum, copied by Linux984f30.
                    Some("bleed_chance") if b["stat_sub_type"] == "" => 13,
                    _ => {
                        return Err("无法预测: critical Buff operation/defaults not aligned".into());
                    }
                };
                let (rule, ruletext) = match b["rule_type"].as_str() {
                    Some("always")
                        if b["rule_data"] == serde_json::json!({"float":0,"string":""}) =>
                    {
                        (0, "")
                    }
                    Some("actorStatus")
                        if b["rule_data"] == serde_json::json!({"float":0,"string":"tagged"}) =>
                    {
                        (13, "tagged")
                    }
                    Some("actorStatus")
                        if b["rule_data"] == serde_json::json!({"float":0,"string":"bleeding"}) =>
                    {
                        (13, "bleeding")
                    }
                    _ => return Err("无法预测: critical Buff condition not aligned".into()),
                };
                let amount = b["amount"].as_f64().ok_or("critical Buff amount absent")? as f32;
                let library_duration = b["duration"]
                    .as_i64()
                    .filter(|n| *n > 0 && *n <= i32::MAX as i64)
                    .ok_or("critical Buff duration absent/out of range")?
                    as i32;
                // 4afcde..4afcee uses Effect+154 when nonzero; the
                // library Buff's own duration is only the fallback. The
                // Arbalest's original on_crit_dmgmarked supplies three.
                let duration = if r.param("duration").is_some() {
                    let n = crate::native_number::darkest(dd_data::combat::text(r, "duration")?)?;
                    if !n.is_finite() || n < 0.0 || n.fract() != 0.0 || n >= i32::MAX as f32 {
                        return Err(
                            "无法预测: critical effect duration outside aligned bounds".into()
                        );
                    }
                    if n == 0.0 { library_duration } else { n as i32 }
                } else {
                    library_duration
                };
                if !amount.is_finite() {
                    return Err("无法预测: nonfinite critical Buff amount".into());
                }
                let sub = b["stat_sub_type"]
                    .as_str()
                    .ok_or("critical Buff subtype absent")?;
                let mut row = stat_buff_node(stat, sub, amount, duration, 30, rule, ruletext);
                row.at_mut("id")?.set(Value::String(id.text.clone()))?;
                let inserted = crate::buffs::append_rows(state, &actor, vec![row])?;
                if first.is_none() {
                    first = inserted.into_iter().next();
                }
            }
        }
        applied.push(Applied {
            name: value.text.clone(),
            target: actor.key,
            cached_roll: roll,
            threshold: chance,
            accepted,
            stress_before: None,
            stress_after: None,
            buff: first,
        });
    }
    Ok(applied)
}

/// The main Hero result samples the critical bark gate once, including when
/// the Hero acts for the opposing party. A standalone Riposte does not enter it.
pub(crate) fn hero_critical_feedback(state: &mut BattleState) -> Result<(), String> {
    state
        .rng
        .draw("Rules", "Hero critical bark gate", Call::Uniform)?;
    Ok(())
}
