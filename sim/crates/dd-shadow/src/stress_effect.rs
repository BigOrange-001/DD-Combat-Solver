//! Native source7 stress attacks with the original cached effect roll.
//! Steam pressure thresholds use the common Hero stress callback.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
};
use dd_data::combat::{GameData, Skill};

pub(crate) fn apply_horror(
    state: &mut BattleState,
    game: &GameData,
    skill: Option<&Skill>,
    pending: &Pending,
    performer: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    apply_horror_record(state, game, skill, pending, performer, target, game.effect_source(&pending.name)?)
}

pub(crate) fn apply_horror_record(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>,
    pending: &Pending, performer: &Actor, target: &Actor, record: &dd_data::darkest::Record,
) -> Result<Applied, String> {
    let source = match record.param("dotSource") {
        None => 1,
        Some(_) if dd_data::combat::text(record, "dotSource")? == "bsrc_flashback_start" => 28,
        Some(_) => return Err("无法预测: unregistered Horror attachment source".into()),
    };
    let number = |field| crate::native_number::darkest(dd_data::combat::text(record, field)?);
    let resolver = Resolver::new(game)?;
    let modifier = |owner, other, stat, sub| match skill {
        Some(skill) => resolver.effect_modifier(state, owner, other, skill, stat, sub),
        None => resolver.contextless_stat(state, owner, stat, sub),
    };
    let given = |stat, sub| modifier(performer, target, stat, sub);
    let received = |stat| modifier(target, performer, stat, "");
    let threshold = pending.chance_in_context(&resolver, state, performer, target, skill, record)?;
    let roll = crate::effects::adjusted_roll(game, record, pending)?;
    // The Steam EffectApplyInternal DOT branch accepts equality and excludes corpses.
    let accepted = threshold >= roll && !target.class.starts_with("corpse_");
    let mut buff = None;
    if accepted {
        // Native 4c5d7d/4ca310. These are distinct from the pressure modifiers
        // applied when the attached status ticks.
        let base = number("dotStress")?;
        let amount = (base * (given("stress_dot_amount_percent", "")?
            + received("stress_dot_amount_received_percent")?) + base).round();
        let duration_bonus = given("stress_dot_duration_percent", "")?
            + received("stress_dot_duration_received_percent")?;
        let buff_rule = 0;
        let generic_duration = resolver.attachment_duration_modifier(state, performer, target, skill, buff_rule)?;
        let duration_factor = (pending.critical_multiplier.unwrap_or(1.0) + duration_bonus)
            + generic_duration;
        let duration = (number("duration")? * duration_factor).round();
        if !amount.is_finite() || !duration.is_finite() || duration >= i32::MAX as f32 {
            return Err("无法预测: Horror amount or duration exceeds native range".into());
        }
        if amount != 0.0 && duration > 0.0 {
            let mut row = crate::skill_buffs::stat_buff_node(34, "", amount, duration as i32, source, buff_rule, "");
            row.at_mut("duration_type")?.set(Value::String(crate::buffs::dot_clock(record)?.into()))?;
            row.at_mut("source_guid")?.set(Value::Uint32(performer.key.guid))?;
            row.at_mut("source_class_id")?.set(Value::Uint32(dd_data::dson013::hash(&performer.class)))?;
            buff = crate::buffs::append_rows(state, target, vec![row])?.into_iter().next();
            if state.steam_qualification.is_some() && let Some(attached) = &buff {
                state.input_context.horror_stress_sources.insert((target.key, attached.guid), 7);
            }
        }
    }
    // The same original effect can do both; immediate pressure is handled
    // after attachment and uses its own chance comparison (4c8140).
    if record.param("stress").is_some() {
        let mut immediate = apply_record(state, game, skill, pending, performer, target, record, None)?;
        immediate.accepted |= buff.is_some();
        immediate.buff = buff;
        return Ok(immediate);
    }
    let accepted = buff.is_some();
    Ok(Applied { name: pending.name.clone(), target: target.key, cached_roll: pending.roll,
        threshold, accepted, stress_before: None, stress_after: None, buff })
}

pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    apply_with_skill(state, game, Some(skill), p, performer, target)
}

pub(crate) fn apply_with_skill(
    state: &mut BattleState,
    game: &GameData,
    skill: Option<&Skill>,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    apply_record(state, game, skill, p, performer, target, game.effect_source(&p.name)?, None)
}

pub(crate) fn apply_inventory_pressure(
    state: &mut BattleState, game: &GameData, p: &Pending, hero: &Actor, effect_chance: f32,
) -> Result<Applied, String> {
    apply_record(state, game, None, p, hero, hero, game.effect_source(&p.name)?, Some(effect_chance))
}

pub(crate) fn apply_record(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>,
    p: &Pending, performer: &Actor, target: &Actor, r: &dd_data::darkest::Record, inventory_chance: Option<f32>,
) -> Result<Applied, String> {
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "stress",
        "on_hit",
        "on_miss",
        "queue",
        "apply_once",
        "has_description",
        "can_apply_on_death",
        "can_apply_on_corpse",
        "crit_doesnt_apply_to_roll",
    ];
    // Linux EffectApplyInternal d88a03..d88a42 uses the same light-chance
    // test and source7 virtual stress-damage call for performer and target
    // expansion; no hostile-side test exists in that dispatch branch.
    // Admit only the witnessed ordinary Hero self-cost beside Monster hits.
    let self_cost=performer.hero.is_some() && performer.key==target.key
        && dd_data::combat::text(r,"target")?=="performer";
    let monster_hit=performer.key.side==Side::Monsters
        && dd_data::combat::text(r,"target")?=="target";
    let mode_cost = skill.is_some_and(|skill| skill.tactical.continue_turn
        && (state.input_context.stop_at_settlement
            || state.steam_qualification.is_some() && performer.class == "abomination" && skill.id == "transform"))
        && performer.hero.is_some() && performer.key != target.key
        && dd_data::combat::text(r, "target")? == "performer_group_other";
    let attack_comment = (state.input_context.stop_at_settlement
        || state.steam_qualification.is_some() && state.input_context.attack_comment_history.is_some())
        && p.name == "BarkStress"
        && performer.key.side == Side::Heroes && performer.key != target.key
        && dd_data::combat::text(r, "target")? == "target" && !p.critical;
    let actout_cost = skill.is_none() && p.name == "Stress 2"
        && performer.key == target.key && !p.critical;
    let dust_cost = state.steam_qualification.is_some() && skill.is_none()
        && matches!(p.name.as_str(), "spice_0" | "spice_1" | "spice_2")
        && performer.key == target.key && !p.critical;
    let equipment_cost = state.steam_qualification.is_some() && skill.is_none()
        && performer.key == target.key && !p.critical
        && crate::trinket_events::farm_death_effect(r)?;
    let resolved_skill = state.steam_qualification.is_some() && skill.is_some()
        && crate::effect_dispatch::actor_scope(dd_data::combat::text(r, "target")?);
    if !(resolved_skill || self_cost || monster_hit || mode_cost || attack_comment || actout_cost || dust_cost || equipment_cost)
        || target.hero.is_none()
        || inventory_chance.is_none() && r.params.iter().any(|p| !allowed.contains(&p.name.as_str())
            && !(r.param("dotStress").is_some() && ["dotStress", "dotSource", "duration"].contains(&p.name.as_str()))
            && !(dust_cost && ["buff_ids", "refreshes_skill_uses"].contains(&p.name.as_str()))
            && !((state.input_context.stop_at_settlement || state.steam_qualification.is_some())
                && r.param("combat_stat_buff").is_some()
                && ["combat_stat_buff", "attack_rating_add", "duration"].contains(&p.name.as_str())))
    {
        return Err("无法预测: nonordinary stress attack effect".into());
    }
    let number = |name| crate::native_number::darkest(dd_data::combat::text(r, name)?);
    let raw = number("stress")?;
    if raw <= 0.0 && state.steam_qualification.is_some() {
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold: p.base_chance(r)?, accepted: false,
            stress_before: None, stress_after: None, buff: None });
    }
    if raw <= 0.0 {
        return Err("无法预测: nonpositive stress attack effect".into());
    }
    let resolver = Resolver::new(game)?;
    // Original4adb75 adds the lighting chance before strict comparison.
    // EffectApplyInternal adds the critical modifier unless the effect overrides it.
    let chance = if let Some(chance) = inventory_chance {
        chance
    } else {
        if equipment_cost || state.steam_qualification.is_some() && skill.is_some() {
            p.chance_in_context(&resolver, state, performer, target, skill, r)?
        } else {
            p.base_chance(r)?
        }
    };
    let threshold = chance + resolver.critical_stress_light(state)?.stress_chance_increase as f32 / 100.0;
    let critical_bonus = p.critical && (r.param("crit_doesnt_apply_to_roll").is_none()
        || !crate::effects::flag(r, "crit_doesnt_apply_to_roll")?);
    let roll = p.roll
        + if critical_bonus {
            game.rules.effect_crit_roll_mod as f32
        } else {
            0.0
        };
    let accepted = threshold > roll;
    let path = format!("{}/m_Stress", target.path);
    let before = state.properties.float(&target.document, &path)?;
    let mut after = before;
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    if accepted && !(steam && crate::lifecycle::hero_is_dead(state, target)?) {
        let amount = if let Some(skill) = skill {
            resolver.monster_stress_amount(state, performer, target, skill, raw)?
        } else {
            resolver.contextless_stress_amount(state, performer, target, raw)?
        };
        if !amount.is_finite() || amount < 0.0 {
            return Err("无法预测: stress attack amount outside native range".into());
        }
        if steam {
            crate::resolve::add_pressure(state, game, skill, target, amount)?;
            after = state.properties.float(&target.document, &path)?;
        } else {
            after = before + amount;
            let affliction = state.properties.value(
                &target.document, &format!("{}/affliction_type_id", target.path),
            )?;
            let virtue = state.properties.value(
                &target.document, &format!("{}/virtue_type_id", target.path),
            )?;
            let afflicted = matches!(affliction, Value::String(id) if id == "depressed"
                || crate::resolve::steam_affliction(state, game, id)
                || state.input_context.stop_at_settlement && !id.is_empty())
                && virtue == &Value::String(String::new());
            let virtued = matches!(virtue, Value::String(id) if !id.is_empty());
            let onset = after >= 100.0 && !afflicted && !virtued
                && !crate::resolve::has_pending(state, target.key);
            if !after.is_finite() || after >= 200.0 || before >= 100.0 && onset {
                return Err("无法预测: stress attack resolve/heart-attack transition".into());
            }
            if onset {
                crate::resolve::require_history(state, target)?;
            }
            //46ac35's50/75/90 bark gate uses the separate unlogged2a35cf0
            // presentation generator. Both branches join46ad4f without changing
            // Battle/Rules or combat fields:750460 queues text atRoot+3180,
            //730360 builds that text, and42b100 only resolves localization.
            // The shadow has no rendering queue; do not invent a Rules draw for
            // this presentation-only branch. Source7 numerical effects remain.
            state.properties.set(
                &target.document,
                &path,
                Value::Float32 {
                    bits: after.to_bits(),
                    value: f64::from(after),
                },
            )?;
            //48d865 returns immediately for an already-afflicted Hero. The
            //second source7 hit in original36 raises100 to121, without another
            //onset/severity draw. Heart attacks and other traits still refuse.
            if onset {
                crate::resolve::begin_pending_with(state, game, skill, target)?;
                after = state.properties.float(&target.document, &path)?;
            }
        }
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted,
        stress_before: Some(before),
        stress_after: Some(after),
        buff: None,
    })
}

#[cfg(test)]
mod steam_threshold_tests {
    use crate::{battle_state::{Actor, BattleState, Side}, native_schema::Value};
    use dd_rng_exact::trace::TracedStreams;

    fn capture() -> crate::capture004::Capture {
        let folder = std::path::PathBuf::from(std::env::var_os("DD_STEAM_BEAST_WITNESS").unwrap());
        let game = std::path::PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
        let bytes = |name| std::fs::read(folder.join(name)).unwrap();
        crate::steam_battle::Importer::new(game).load(1, 1, &folder.join("profile"),
            &bytes("decision.i2"), &bytes("decision.h2"), &bytes("decision.json")).unwrap()
    }
    fn float(value: f32) -> Value { Value::Float32 { bits: value.to_bits(), value: f64::from(value) } }
    fn set(state: &mut BattleState, hero: &Actor, field: &str, value: Value) {
        state.properties.set(&hero.document, &format!("{}/{field}", hero.path), value).unwrap();
    }
    fn text(state: &BattleState, hero: &Actor, field: &str) -> String {
        match state.properties.value(&hero.document, &format!("{}/{field}", hero.path)).unwrap() {
            Value::String(value) => value.clone(),
            other => panic!("{field}: {other:?}"),
        }
    }
    fn stress(state: &BattleState, hero: &Actor) -> f32 {
        state.properties.float(&hero.document, &format!("{}/m_Stress", hero.path)).unwrap()
    }
    fn seeded(state: &BattleState, seed: u32) -> BattleState {
        let mut state = state.clone();
        let mut seeds = state.rng.snapshot();
        seeds.insert("Battle".into(), seed);
        seeds.insert("Rules".into(), (u64::from(seed) * 48271 % 2_147_483_646 + 1) as u32);
        state.rng = TracedStreams::from_states(seeds).unwrap();
        state
    }

    #[test]
    #[ignore = "requires a frozen ordinary Steam combat snapshot"]
    fn steam_pressure_enters_resolve_before_the_heart_attack_cap() {
        let folder = std::path::PathBuf::from(std::env::var_os("DD_STEAM_STRESS_WITNESS").unwrap());
        let game = std::path::PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
        let bytes = |name| std::fs::read(folder.join(name)).unwrap();
        let capture = crate::steam_battle::Importer::for_live_prediction(game).load(
            1, 1, &folder.join("profile"), &bytes("decision.i2"),
            &bytes("decision.h2"), &bytes("decision.json"),
        ).unwrap();
        let hero = capture.state.current_actor().unwrap().clone();
        let mut root = capture.state;
        root.route_loot = Some(false);
        assert!(text(&root, &hero, "affliction_type_id").is_empty());
        assert!(text(&root, &hero, "virtue_type_id").is_empty());
        let heart = format!("{}/has_had_heart_attack", hero.path);

        for (before, gain) in [(99.0, 102.0), (105.0, 10.0)] {
            let mut state = root.clone();
            set(&mut state, &hero, "m_Stress", float(before));
            crate::resolve::add_contextless_pressure(&mut state, &capture.game, &hero, gain).unwrap();
            assert_eq!(stress(&state, &hero), 100.0);
            assert!(crate::resolve::has_pending(&state, hero.key));
            assert_eq!(state.properties.value(&hero.document, &heart).unwrap(), &Value::Bool(false));
        }

        for (before, gain) in [(199.0, 1.0), (200.0, 10.0)] {
            let mut state = root.clone();
            set(&mut state, &hero, "affliction_type_id", Value::String("fearful".into()));
            set(&mut state, &hero, "m_Stress", float(before));
            let rng_before = state.rng.snapshot();
            crate::resolve::add_contextless_pressure(&mut state, &capture.game, &hero, gain).unwrap();
            if before < 200.0 {
                assert_eq!(state.hp(hero.key).unwrap(), 0.0);
                assert_eq!(state.properties.value(&hero.document, &heart).unwrap(), &Value::Bool(true));
            } else {
                assert_eq!(state.hp(hero.key).unwrap(), root.hp(hero.key).unwrap());
                assert_eq!(state.properties.value(&hero.document, &heart).unwrap(), &Value::Bool(false));
                assert_eq!(state.rng.snapshot(), rng_before);
                assert_eq!(stress(&state, &hero), 200.0);
            }
        }

        let mut state = root;
        set(&mut state, &hero, "virtue_type_id", Value::String("stalwart".into()));
        set(&mut state, &hero, "m_Stress", float(199.0));
        crate::resolve::add_contextless_pressure(&mut state, &capture.game, &hero, 1.0).unwrap();
        assert_eq!(stress(&state, &hero), 0.0);
        assert!(text(&state, &hero, "virtue_type_id").is_empty());
    }

    /// Beast-form Abomination pressure at phase26 uses the shared Steam
    /// boundary: onset at 100, accumulation under a trait and a heart attack
    /// at 200. The archive path still refuses the beast-mode entry hook.
    #[test]
    #[ignore = "requires the Steam beast-form Abomination battle and copied profile"]
    fn steam_beast_turn_pressure_crosses_resolve_and_heart_boundaries() {
        let capture = capture();
        let hero = capture.state.actors.iter().find(|actor| actor.class == "abomination").unwrap().clone();
        let mut base = capture.state.clone();
        base.route_loot = Some(false);
        base.context.cursor = base.queue.iter().position(|slot| slot.actor == Some(hero.key)).unwrap() as u32;
        base.context.phase = 22;
        // The capture's Abomination has returned to human form. Phase26
        // pressure depends only on the class and the beast mode identifier.
        base.properties.set(&hero.document, &format!("{}/current_mode_id", hero.actor_path),
            Value::Uint32(dd_data::dson013::hash("beast"))).unwrap();
        let mut archive = base.clone();
        archive.route_loot = None;
        assert_eq!(crate::death_door::plan_entry(&archive, &capture.game, &hero).err().as_deref(),
            Some("无法预测: Death-door mode entry hook"));
        for (affliction, start) in [("", 96.0), ("fearful", 50.0), ("fearful", 197.0)] {
            let mut prepared = base.clone();
            set(&mut prepared, &hero, "affliction_type_id", Value::String(affliction.into()));
            set(&mut prepared, &hero, "m_Stress", float(start));
            // Other start-turn act-outs may take the turn or refuse; only a
            // seed that reaches phase26 tests the pressure boundary.
            let mut settled = None;
            let mut refusals = std::collections::BTreeSet::new();
            for seed in 1..200 {
                let mut state = seeded(&prepared, seed);
                match crate::turns::ready_ordinary_hero(&mut state, &capture.game) {
                    Ok(false) if stress(&state, &hero) != start => { settled = Some(state); break; }
                    Ok(_) => {}
                    Err(reason) => { refusals.insert(reason); }
                }
            }
            let state = settled.unwrap_or_else(|| panic!("{affliction} {start}: phase26 never reached {refusals:?}"));
            assert_eq!(state.context.phase, 29);
            assert!(state.input_context.pending_virtue.is_none() && state.input_context.queued_resolves.is_empty());
            let after = stress(&state, &hero);
            let heart = state.properties.value(&hero.document, &format!("{}/has_had_heart_attack", hero.path)).unwrap();
            match (affliction, start) {
                ("", _) => {
                    let trait_set = !text(&state, &hero, "affliction_type_id").is_empty()
                        || !text(&state, &hero, "virtue_type_id").is_empty();
                    assert!(trait_set, "onset produced no trait at {after}");
                }
                (_, 50.0) => {
                    assert!(after > 50.0 && after < 100.0, "{after}");
                    assert_eq!(text(&state, &hero, "affliction_type_id"), "fearful");
                }
                (_, 197.0) => {
                    assert_eq!(heart, &Value::Bool(true));
                    assert_eq!(state.hp(hero.key).unwrap(), 0.0);
                    // The heart attack resets stress, then entry at Death's Door
                    // rolls party pressure (including the entering Hero).
                    let resolver = crate::combat_stats::Resolver::new(&capture.game).unwrap();
                    let mut expected = resolver.heart_attack_stress_after(&prepared, &hero).unwrap();
                    let label = format!("Death-door pressure {:?} (46c940)", hero.key);
                    let mut rolls = state.rng.records().iter().filter(|r| r.semantic == label);
                    let roll = rolls.next().expect("missing self-pressure draw");
                    assert_eq!(roll.stream, "Rules");
                    assert!(rolls.next().is_none());
                    let rules = &capture.game.rules.stress;
                    let light = resolver.critical_stress_light(&state).unwrap().stress_chance_increase;
                    let chance = rules.deaths_door_self_stress_chance_repeat as f32 + light as f32 / 100.0;
                    if chance > roll.value.parse::<f32>().unwrap() {
                        expected += resolver.contextless_stress_from(&state, &hero, &hero,
                            rules.deaths_door_self_stress_dmg_repeat as f32, "deaths_door").unwrap();
                    }
                    assert_eq!(after, expected);
                    assert_eq!(state.properties.value(&hero.document,
                        &format!("{}/current_mode_id", hero.actor_path)).unwrap(),
                        &Value::Uint32(dd_data::dson013::hash("beast")));
                    continue;
                }
                _ => unreachable!(),
            }
            assert_eq!(heart, &Value::Bool(false));
        }
    }

    /// A monster stress hit past 200 gives an aligned afflicted Hero a heart
    /// attack and ends a supported virtue, like the critical stress callback.
    #[test]
    #[ignore = "requires the Steam beast-form Abomination battle and copied profile"]
    fn steam_monster_stress_hit_settles_maximum_stress() {
        let capture = capture();
        let monster = capture.state.actors.iter().find(|actor| actor.key.side == Side::Monsters
            && capture.state.hp(actor.key).unwrap() > 0.0).unwrap().clone();
        let skill = monster.definition.skills.first().unwrap().clone();
        let heroes = capture.state.actors.iter().filter(|actor| actor.key.side == Side::Heroes)
            .cloned().collect::<Vec<_>>();
        for (affliction, virtue) in [("fearful", ""), ("", "stalwart")] {
          let mut settled = 0;
          let mut refusals = Vec::new();
          for hero in &heroes {
            let hero = hero.clone();
            let pending = crate::effects::Pending {
                resolved_chance: None, individual_roll: false,
                name: "Stress 2".into(), performer: monster.key, target: hero.key, roll: 0.0,
                critical: false, critical_multiplier: None,
            };
            let mut state = capture.state.clone();
            state.route_loot = Some(false);
            set(&mut state, &hero, "affliction_type_id", Value::String(affliction.into()));
            set(&mut state, &hero, "virtue_type_id", Value::String(virtue.into()));
            set(&mut state, &hero, "m_Stress", float(195.0));
            if !virtue.is_empty() {
                let history = state.input_context.trait_history.as_mut().unwrap()
                    .heroes_mut().iter_mut().find(|entry| entry.actor == hero.key).unwrap();
                history.permanent_virtue_buffs.clear();
            }
            let applied = match super::apply(&mut state, &capture.game, &skill, &pending, &monster, &hero) {
                Ok(applied) => applied,
                Err(reason) => {
                    // Refusals stay explicit; a Death's Door entry hook is one.
                    assert!(reason.starts_with("无法预测"), "{reason}");
                    refusals.push((hero.class.clone(), reason));
                    continue;
                }
            };
            assert!(applied.accepted && applied.stress_before == Some(195.0));
            let heart = state.properties.value(&hero.document, &format!("{}/has_had_heart_attack", hero.path)).unwrap();
            if virtue.is_empty() {
                assert_eq!(heart, &Value::Bool(true));
                assert_eq!(state.hp(hero.key).unwrap(), 0.0);
                assert!((170.0..200.0).contains(&stress(&state, &hero)));
            } else {
                assert_eq!(heart, &Value::Bool(false));
                assert_eq!(stress(&state, &hero), 0.0);
                assert_eq!(text(&state, &hero, "virtue_type_id"), "");
            }
            assert_eq!(applied.stress_after, Some(stress(&state, &hero)));
            settled += 1;
          }
          eprintln!("{affliction}{virtue}: {settled} settled, refused {refusals:?}");
          assert!(settled > 0, "{affliction}{virtue}: {refusals:?}");
        }
    }
}
