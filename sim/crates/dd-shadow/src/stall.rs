//! Original phase9 stall predicate (5933b0) and accelerated announcement.
//! Ordinary reinforcements use separately aligned creation components;
//! Steam's ordinary pressure penalty applies its queued effect in party order.
use crate::{
    battle_state::{BattleState, Side},
    native_schema::Value,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;

const COUNT: &str = "/base_root/battle/round_stall_count";
pub(crate) const REINFORCEMENTS_DISABLED: &str = "本场不刷增援：这条分支会因拖延战斗触发增援";
const PREVIOUS: &str = "/base_root/battle/previous_stall_accelerated";

fn enabled(state: &BattleState, game: &GameData) -> Result<bool, String> {
    let option = state.properties.value(
        "persist.game.json",
        "/base_root/profile_options/values/stall_penalty",
    )?;
    let enabled = match option {
        Value::Words(v) if v.as_slice() == [0] => false,
        Value::Words(v) if v.as_slice() == [1] => true,
        _ => return Err("无法预测: original stall option encoding".into()),
    };
    let plot = match state.properties.value(
        "persist.raid.json",
        "/base_root/raid_instance/is_plot_quest",
    )? {
        Value::Bool(v) => *v,
        _ => return Err("invalid original plot quest flag".into()),
    };
    let kind = state
        .properties
        .value("persist.raid.json", "/base_root/raid_instance/type")?;
    let Value::String(kind) = kind else {
        return Err("invalid original quest type".into());
    };
    // Initializers5ffa0/1475c0 bind the two native hashes to wave/tutorial.
    //7464cf..746594 does not reset saved counters when this gate is closed.
    if !enabled || kind == "wave" || (plot && state.context.quest_id == "tutorial") {
        return Ok(false);
    }
    if plot {
        let mut found = None;
        let libraries = crate::prepared_data::plots(game)?;
        for library in libraries.iter() {
            for row in library["plot_quests"]
                .as_array()
                .ok_or("invalid original plot quest library")?
            {
                if row["id"].as_str() != Some(&state.context.quest_id) {
                    continue;
                }
                let flag = match row.get("is_stall_enabled") {
                    None => true,
                    Some(v) => v.as_bool().ok_or("invalid plot quest stall flag")?,
                };
                if found.replace(flag).is_some_and(|previous| previous != flag) {
                    return Err("无法预测: conflicting original plot stall flags".into());
                }
            }
        }
        if found == Some(false) {
            return Ok(false);
        }
        if found.is_none() {
            return Err("无法预测: original plot quest stall definition absent".into());
        }
    }
    Ok(true)
}

fn predicate(
    state: &BattleState,
    game: &GameData,
    raw: &serde_json::Value,
) -> Result<bool, String> {
    let threshold = |name: &str| {
        raw[name]
            .as_u64()
            .ok_or_else(|| format!("missing stall rule {name}"))
    };
    let heroes = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .count();
    let mut enemies = 0u64;
    let mut surviving = false;
    for actor in state.actors.iter().filter(|a| a.key.side == Side::Monsters) {
        if actor.definition.mechanics.lifecycle.disable_stall {
            return Ok(false);
        }
        if actor.definition.mechanics.boss.restrictions.no_stall_count {
            continue;
        }
        enemies += 1;
        let mut dot = 0.0f32;
        for id in state
            .properties
            .children(&actor.document, &format!("{}/buff_group", actor.actor_path))?
        {
            let path = format!("{}/buff_group/{id}", actor.actor_path);
            let stat = state
                .properties
                .value(&actor.document, &format!("{path}/stat_type"))?;
            if ![4, 5, 36].iter().any(|n| stat == &Value::Uint32(*n)) {
                continue;
            }
            if state
                .properties
                .value(&actor.document, &format!("{path}/rule"))?
                != &Value::Uint32(0)
                || state
                    .properties
                    .value(&actor.document, &format!("{path}/is_false_rule"))?
                    != &Value::Bool(false)
            {
                return Err("无法预测: conditional DOT in original stall predicate".into());
            }
            let amount = state
                .properties
                .float(&actor.document, &format!("{path}/amount"))?;
            dot += if stat == &Value::Uint32(36) {
                -amount
            } else {
                amount
            };
        }
        surviving |= state.hp(actor.key)? > dot;
    }
    if (heroes as u64) < threshold("stall_party_size_threshold")?
        || enemies > threshold("stall_enemy_size_threshold")?
        || !surviving
    {
        return Ok(false);
    }
    // Skill4b3383 initializes459=false. Unlike Hero definitions, Monster
    // definitions do not apply47275e's hostile-Hero default.593520 counts
    // both sides, so prove the loaded NPC definitions cannot add a true flag.
    // An explicit true flag requires importing the original complete log.
    for document in game.info_documents(false) {
        for skill in document.records_keyed("skill") {
            if let Some(flag) = skill.param("is_stall_invalidating") {
                if flag.values.len() != 1 || !flag.values[0].text.eq_ignore_ascii_case("false") {
                    return Err("无法预测: complete native NPC stall skill history required".into());
                }
            }
        }
    }
    let uses = state
        .input_context
        .hero_skill_uses
        .as_ref()
        .ok_or("无法预测: original prior Hero stall skill history absent")?;
    //58aca0 has already incremented the round before phase9. The original
    // skill-use records store the actual current round, not a zero-based one.
    let completed_round = state
        .context
        .round
        .checked_sub(1)
        .ok_or("invalid stall round")?;
    let invalidating = uses
        .iter()
        .filter(|s| s.round == completed_round && s.invalidating)
        .count();
    Ok((invalidating as u64) < threshold("stall_number_of_invalidating_skills_threshold")?)
}

/// Called with the incremented native round before speed/initiative draws.
/// Commit the counter and its callbacks together.
pub fn round(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    if !enabled(state, game)? {
        return Ok(());
    }
    let raw = game.overlay.json("shared/rules.json")?;
    let number = |name: &str| {
        raw[name]
            .as_i64()
            .ok_or_else(|| format!("missing stall rule {name}"))
    };
    let old_count = match state.properties.value("battle-heroes", COUNT)? {
        Value::Int32(n) if *n >= 0 => i64::from(*n),
        _ => return Err("invalid original stall count".into()),
    };
    let previous = match state.properties.value("battle-heroes", PREVIOUS)? {
        Value::Bool(v) => *v,
        _ => return Err("invalid original accelerated stall flag".into()),
    };
    let stalls = predicate(state, game, &raw)?;
    let accelerated = stalls
        && state
            .actors
            .iter()
            .filter(|a| a.key.side == Side::Monsters)
            .all(|a| a.definition.mechanics.lifecycle.accelerate_stall);
    let mut count = if !stalls {
        0
    } else {
        old_count
            + if accelerated && previous {
                number("stall_round_accelerated_only_consecutive_increment")?
            } else if accelerated {
                number("stall_round_accelerated_only_increment")?
            } else {
                1
            }
    };
    let max_size = state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Monsters)
        .map(|a| i64::from(a.definition.size))
        .max()
        .unwrap_or(0);
    let effective = count
        - if max_size >= number("stall_extra_round_size_threshold")? {
            number("stall_extra_round_size_amount")?
        } else {
            0
        };
    let summons = count > 0 && effective >= number("stall_round_summon_effect_threshold")?;
    let stresses = count > 0 && !summons && !accelerated
        && effective >= number("stall_round_stress_effect_threshold")?;
    let mut next = state.clone();
    if summons {
        if next.avoid_stall_reinforcements {
            return Err(REINFORCEMENTS_DISABLED.into());
        }
        crate::reinforcements::apply_ordinary_stall(&mut next, game)?;
    } else if stresses {
        if next.steam_qualification.is_none() {
            return Err("无法预测: original stall stress callbacks not aligned".into());
        }
        let effect = raw["stall_stress_effect_name"].as_str().ok_or("missing stall effect name")?;
        apply_pressure(&mut next, game, effect)?;
    } else if count > 0 && accelerated {
        let party = next
            .actors
            .iter()
            .filter(|a| a.key.side == Side::Heroes)
            .count();
        next.rng.draw(
            "Rules",
            "accelerated stall bark Hero (5975d0/5e7d53)",
            Call::IntN(party.try_into().map_err(|_| "stall party count overflow")?),
        )?;
    }
    let mut accelerated = accelerated;
    if count > 0 && effective >= number("stall_round_reset_threshold")? {
        count = 0;
        accelerated = false;
    }
    next.properties.set(
        "battle-heroes",
        COUNT,
        Value::Int32(count.try_into().map_err(|_| "stall count overflow")?),
    )?;
    next.properties
        .set("battle-heroes", PREVIOUS, Value::Bool(accelerated))?;
    *state = next;
    Ok(())
}

fn apply_pressure(state: &mut BattleState, game: &GameData, effect: &str) -> Result<(), String> {
    use dd_data::combat::text;
    let raw = game.effect_source(effect)?;
    let fields = ["name", "target", "chance", "stress", "on_hit", "on_miss", "queue"];
    if raw.params.len() != fields.len() || raw.params.iter().any(|p| !fields.contains(&p.name.as_str()))
        || text(raw, "target")? != "target" || text(raw, "queue")? != "true"
        || text(raw, "on_hit")? != "true" || text(raw, "on_miss")? != "false"
    {
        return Err("无法预测: special stall pressure effect".into());
    }
    let amount = crate::native_number::darkest(text(raw, "stress")?)?;
    let chance = crate::native_number::darkest(text(raw, "chance")?)?;
    if !amount.is_finite() || amount <= 0.0 || !chance.is_finite() || !(0.0..=1.0).contains(&chance) {
        return Err("无法预测: invalid stall pressure effect".into());
    }
    let party = state.actors.iter().filter(|actor| actor.key.side == Side::Heroes)
        .cloned().collect::<Vec<_>>();
    if party.is_empty() { return Ok(()); }
    // Steam 5b3a42 chooses the bark speaker, then 60b5a0 caches one
    // Rules roll per recipient. 60bd40 drains the queue with Battle.
    state.rng.draw("Rules", "stall pressure bark Hero", Call::IntN(party.len() as u32))?;
    let rolls = party.iter().map(|_| {
        state.rng.draw("Rules", "stall pressure cached effect", Call::Uniform)?.parse::<f32>()
            .map_err(|error| error.to_string())
    }).collect::<Result<Vec<_>, String>>()?;
    let resolver = crate::combat_stats::Resolver::new(game)?;
    for (hero, roll) in party.iter().zip(rolls) {
        if crate::lifecycle::hero_is_dead(state, hero)? {
            continue;
        }
        crate::effects::trait_acceptance(state, game, raw, hero, "Battle")?;
        if chance <= roll {
            continue;
        }
        let delta = resolver.contextless_self_stress_amount(state, hero, amount)?;
        crate::resolve::add_contextless_pressure(state, game, hero, delta)?;
    }
    let pending = crate::resolve::prepare_timeline(state, game)?;
    crate::resolve::finish_timeline_with(state, game, None, pending)?;
    Ok(())
}

#[test]
#[ignore = "requires the Steam Cove capture and copied profile"]
fn steam_stall_pressure_updates_each_hero_and_the_rules_stream() {
    use std::path::PathBuf;

    let witness = PathBuf::from(std::env::var_os("DD_STEAM_SUPPLY_WITNESS").unwrap());
    let game = PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
    let read = |name| std::fs::read(witness.join(name)).unwrap();
    let capture = crate::steam_battle::Importer::new(game).load(
        1, 1, &witness.join("profile"), &read("decision.i2"),
        &read("decision.h2"), &read("decision.json"),
    ).unwrap();
    let mut state = capture.state;
    let before = state.clone();
    apply_pressure(&mut state, &capture.game, "stall_stress").unwrap();
    let mut expected_rules = u64::from(before.rng.state("Rules").unwrap());
    for _ in 0..=before.party.heroes.len() {
        expected_rules = (expected_rules * 16807) % 2147483647;
    }
    assert_eq!(u64::from(state.rng.state("Rules").unwrap()), expected_rules);
    for hero in before.actors.iter().filter(|actor| actor.key.side == Side::Heroes) {
        let path = format!("{}/m_Stress", hero.path);
        assert!(state.properties.float(&hero.document, &path).unwrap()
            > before.properties.float(&hero.document, &path).unwrap());
    }
}
