//! Native ActorDot instances, separate from HP and stress Buffs.
use crate::{
    battle_state::{Actor, BattleState},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
    native_tree::Node,
};
use dd_data::{combat::{GameData, Skill, text}, darkest::Record};

pub(crate) fn attach(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    pending: &Pending,
    raw: &Record,
    source: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    let allowed = ["name", "target", "chance", "actor_dot", "on_hit", "on_miss", "queue", "apply_once"];
    if raw.params.iter().any(|item| !allowed.contains(&item.name.as_str())) {
        return Err("无法预测: ActorDot attachment has additional operations".into());
    }
    let authored = game.actor_dot(text(raw, "actor_dot")?)?;
    let entry_id = dd_data::dson013::hash(&authored.id);
    let base = crate::native_number::darkest(text(raw, "chance")?)?;
    let threshold = Resolver::new(game)?.effect_chance(state, source, target, skill, &pending.name, base)?;
    let roll = pending.roll + if pending.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let mut accepted = false;
    if threshold > roll {
        let path = format!("{}/actor_dot", target.actor_path);
        let mut group = state.properties.subtree(&target.document, &path)?;
        let mut duplicate = false;
        for row in group.children()? {
            duplicate |= row.at("entry_id")?.value()? == &Value::Uint32(entry_id);
        }
        if !duplicate {
            // 4c945a and 490f30 append one duration-zero instance. The
            // source's class and virtual Hero subtype are independent of
            // its current allegiance. 4c9452 leaves a duplicate untouched.
            let index = group.children()?.len().to_string();
            group.children_mut()?.push(Node::object(&index, vec![
                Node::primitive("entry_id", Value::Uint32(entry_id)),
                Node::primitive("source_actor_class_id", Value::Uint32(dd_data::dson013::hash(&source.class))),
                Node::primitive("source_is_hero", Value::Bool(source.hero.is_some())),
                Node::primitive("duration", Value::Uint32(0)),
            ]));
            state.properties.replace_subtree(&target.document, &path, group)?;
            accepted = true;
        }
    }
    Ok(Applied { name: pending.name.clone(), target: target.key, cached_roll: roll, threshold,
        accepted, stress_before: None, stress_after: None, buff: None })
}

fn word(row: &Node, field: &str) -> Result<u32, String> {
    match row.at(field)?.value()? {
        Value::Uint32(value) => Ok(*value),
        _ => Err(format!("invalid ActorDot field {field}")),
    }
}

pub(crate) fn finish_turn(state: &mut BattleState, game: &GameData, actor: &Actor) -> Result<(), String> {
    use crate::action_context::ActorDotClock;
    use dd_rng_exact::trace::Call;

    let path = format!("{}/actor_dot", actor.actor_path);
    if state.properties.children(&actor.document, &path)?.is_empty() {
        return Ok(());
    }
    if state.steam_qualification.is_none() {
        return Err("无法预测: ActorDot upkeep needs the Steam skill-result clock".into());
    }
    let history = state.input_context.hero_skill_uses.as_ref().ok_or("ActorDot skill-result history absent")?;
    let Some(last) = history.last().filter(|entry|
        entry.round == state.context.round && entry.cursor == Some(state.context.cursor))
    else {
        return Ok(());
    };
    let clock = last.actor_dot_clock.ok_or("unknown native ActorDot skill-result clock")?;
    let skill_hash = last.skill_hash.ok_or("ActorDot skill-result ID absent")?;
    // 76a742 draws before dispatching to any row, including a turn with
    // a different clock. All rows share this first Rules value.
    let completion_roll = state.rng.draw("Rules", "ActorDot completion (76a742)", Call::Uniform)?
        .parse::<f32>()?;
    let mut group = state.properties.subtree(&actor.document, &path)?;
    for row in group.children_mut()? {
        let hash = word(row, "entry_id")?;
        let id = game.effects.records_keyed("effect").filter_map(|effect| text(effect, "actor_dot").ok())
            .find(|id| dd_data::dson013::hash(id) == hash).ok_or("unknown original ActorDot ID")?;
        let definition = game.actor_dot(id)?;
        // The installed ActorDot definitions parsed by GameData have
        // update_duration_type=after_turn_attack (type 1).
        if clock != ActorDotClock::Attack {
            continue;
        }
        let duration = word(row, "duration")?;
        let Some(stage) = definition.stages.get(duration as usize) else { continue; };
        let skill = actor.definition.skills.iter().find(|skill| dd_data::dson013::hash(&skill.id) == skill_hash)
            .ok_or("ActorDot turn skill definition absent")?;
        let completed = stage.chance as f32 > completion_roll;
        // 49126c samples a second Rules value per eligible row, even
        // if its chosen effect list is empty. Every effect in it reuses it.
        let roll = state.rng.draw("Rules", "ActorDot stage effects (49126c)", Call::Uniform)?
            .parse::<f32>()?;
        let effects = if completed { &stage.completion } else { &stage.increment };
        for effect in effects {
            let raw = game.effect_source(&effect.name)?;
            let targets = match text(raw, "target")? {
                "target" | "performer" => vec![actor.key],
                "target_enemy_group" => state.actors.iter().filter(|target| target.key.side != actor.key.side)
                    .map(|target| target.key).collect(),
                selector => return Err(format!("无法预测: ActorDot stage target {selector}")),
            };
            let individual = raw.param("individual_target_actor_rolls").is_some()
                && crate::effects::flag(raw, "individual_target_actor_rolls")?;
            for (index, target) in targets.into_iter().enumerate() {
                crate::effects::apply_with_stream(state, game, skill, &Pending {
                    resolved_chance: None, individual_roll: individual && index > 0,
                    name: effect.name.clone(), performer: actor.key, target, roll,
                    critical: false, critical_multiplier: None,
                }, "Rules")?;
            }
        }
        if completed {
            // 4915e5 marks completion in the Timeline. The row no longer
            // exists in the next saved action point.
            row.name.clear();
        } else {
            row.at_mut("duration")?.set(Value::Uint32(duration.checked_add(1).ok_or("ActorDot duration overflow")?))?;
        }
    }
    let rows = group.children_mut()?;
    rows.retain(|row| !row.name.is_empty());
    for (index, row) in rows.iter_mut().enumerate() {
        row.name = index.to_string();
    }
    state.properties.replace_subtree(&actor.document, &path, group)
}
