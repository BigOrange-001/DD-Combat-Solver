//! A controlled Hero keeps native Hero stats and equipped abilities, but
//! chooses targets against its current faction through the AI dispatcher.
use crate::{
    battle_state::{ActorKey, BattleState, Side},
    combat_rolls::RollBatch,
    combat_stats::Resolver,
    native_schema::Value,
};
use dd_data::combat::GameData;
use dd_rng_exact::trace::Call;

pub struct Action {
    pub skill: String,
    pub selected: ActorKey,
    pub target: ActorKey,
}

pub fn execute(state: &mut BattleState, game: &GameData) -> Result<Action, String> {
    let actor = state.current_actor()?.clone();
    if !state.input_context.stop_at_settlement
        || state.context.phase != 17
        || actor.key.side != Side::Monsters
        || actor.hero.is_none()
        || state.hp(actor.key)? <= 0.0
        || state
            .properties
            .float(&actor.document, &format!("{}/stunned", actor.actor_path))?
            > 0.0
    {
        return Err("无法预测: controlled Hero turn outside ordinary eligibility".into());
    }
    let Value::Uint32(controller) = state.properties.value(
        &actor.document,
        &format!("{}/controlling_actor_guid", actor.actor_path),
    )?
    else {
        return Err("invalid controlled Hero provider".into());
    };
    let controller = state
        .actors
        .iter()
        .find(|source| {
            source.key.side == Side::Monsters
                && source.hero.is_none()
                && source.key.guid == *controller
        })
        .ok_or("controlled Hero provider absent")?
        .clone();
    let stress = controller
        .definition
        .mechanics
        .boss
        .controller_stress
        .filter(|n| *n > 0)
        .ok_or("controlled Hero provider has no ordinary stress event")?;
    let neutral = controller
        .definition
        .skills
        .first()
        .ok_or("controller skill context absent")?;
    let resolver = Resolver::new(game)?;
    let stress_path = format!("{}/m_Stress", actor.path);
    let before = state.properties.float(&actor.document, &stress_path)?;
    let amount =
        resolver.monster_stress_amount(state, &controller, &actor, neutral, stress as f32)?;
    if before + amount >= 100.0 {
        return Err("无法预测: control pressure reaches resolve".into());
    }
    // The two build 28063 controlled-turn traces establish the Battle
    // prefix for an ordinary turn and a round-opening turn. The individual
    // native source of the additional round-opening draw remains a candidate.
    if state.context.cursor == 0 {
        state
            .rng
            .draw("Battle", "controlled round-start callback", Call::Uniform)?;
    }
    state
        .rng
        .draw("Battle", "controlled before-turn callback", Call::Uniform)?;
    state
        .properties
        .set(&actor.document, &stress_path, float(before + amount))?;

    // Windows58ec90 walks the equipped slots, testing launch and target
    // validity before adding the default-weight skill entry. The command-line
    // control override starts at zero in this single-player configuration.
    let document = game.hero_document(&actor.class)?;
    let mut choices = Vec::new();
    for slot in &actor.hero.as_ref().unwrap().skills {
        let skill = actor
            .definition
            .skills
            .iter()
            .find(|skill| skill.id == slot.id)
            .ok_or("equipped controlled skill absent")?;
        let rank = slot.trained_rank.to_string();
        let record = document
            .records_keyed("combat_skill")
            .find(|record| {
                dd_data::combat::text(record, "id").ok() == Some(skill.id.as_str())
                    && dd_data::combat::text(record, "level").ok() == Some(rank.as_str())
            })
            .ok_or("original controlled skill definition absent")?;
        if record.param("ai_valid").is_some() && !crate::effects::flag(record, "ai_valid")? {
            continue;
        }
        let candidates = crate::monster_ai::targets(state, game, &actor, skill)?;
        if candidates.is_empty()
            || !crate::monster_eligibility::battle_valid(state, game, &actor, skill)?
        {
            continue;
        }
        if skill.target.friendly
            || skill.target.multi
            || skill.move_back != 0
            || skill.move_forward != 0
            || !skill.tactical.mode_effects.is_empty()
        {
            return Err("无法预测: alternate controlled Hero action".into());
        }
        choices.push((skill, candidates));
    }
    let index = select(state, choices.len(), "controlled Hero skill (58eea6)")?;
    let (skill, candidates) = &choices[index];
    crate::skill_buffs::refresh_selected(state, game, skill)?;
    let selected = candidates[select(state, candidates.len(), "controlled Hero target (5901d3)")?];
    crate::skill_buffs::refresh_execution(state, game, skill)?;
    let targets = crate::guarding::attack_targets(state, &resolver, actor.key, skill, &[selected])?;
    let [key] = targets.as_slice() else {
        return Err("controlled Hero result target count".into());
    };
    let target = state
        .actors
        .iter()
        .find(|target| target.key == *key)
        .ok_or("controlled Hero result target absent")?
        .clone();
    let stats = resolver.attack(state, actor.key, target.key, skill)?;
    let batch = RollBatch::begin(&mut state.rng, "controlled Hero")?;
    let result = batch.target(&mut state.rng, &game.rules, &stats, true, "controlled Hero")?;
    let does_damage = resolver.attack_does_damage(state, &actor, skill)?;
    crate::skill_buffs::clear_selected(state)?;
    if !result.hit || result.critical || !does_damage {
        return Err("无法预测: controlled Hero miss or critical lifecycle".into());
    }
    let before_hp = state.hp(target.key)?;
    let received =
        (result.damage * resolver.damage_received(state, &actor, &target, skill)?).round();
    let blocked = crate::health_damage_block::consume(state, &target, received, 4)?;
    if !blocked && (received <= 0.0 || before_hp <= received) {
        return Err("无法预测: controlled Hero lethal or blocked damage".into());
    }
    if !blocked {
        state.properties.set(
            &target.document,
            &format!("{}/current_hp", target.actor_path),
            float(before_hp - received),
        )?;
        for (field, value) in [
            ("damage_source_data", actor.key.guid),
            ("damage_source_type", 6),
            ("damage_type", 4),
        ] {
            state.properties.set(
                &target.document,
                &format!("{}/{field}", target.actor_path),
                Value::Uint32(value),
            )?;
        }
        crate::damage_reflect::accumulate(state, &resolver, &actor, &target, skill, result.damage, before_hp)?;
    }
    let declared = crate::effects::plan(
        game,
        skill,
        actor.key,
        target.key,
        result.target_roll,
        true,
        false,
        None,
    )?;
    let added = crate::effects::plan_attack_buff_effects(state, game, skill, actor.key, target.key, &result)?;
    crate::trinket_events::track_round_targets(state, actor.key, &[target.key]);
    let mut trinkets = crate::trinket_events::SkillEffects::collect(state, game, actor.key, skill)?;
    let roll = crate::action::EffectRoll::attack(target.key, &result);
    let trinket_pending = trinkets.plan(actor.key, target.key, &roll)?;
    let mut deferred = Vec::new();
    crate::movement::begin_forced_moves(state);
    for pending in declared {
        if crate::effects::flag(game.effect_source(&pending.name)?, "queue")? {
            deferred.push(pending);
        } else {
            crate::effects::apply(state, game, skill, &pending)?;
        }
    }
    let mut queued_equipment = Vec::new();
    for pending in trinket_pending {
        if crate::effects::flag(game.effect_source(&pending.name)?, "queue")? {
            queued_equipment.push(pending);
        } else {
            trinkets.settle(state, game, skill, &pending)?;
        }
    }
    for pending in added {
        crate::effects::apply(state, game, skill, &pending)?;
    }
    let reactions = crate::trinket_events::ReactiveEquipment::after_primary_target(
        state, game, &resolver, skill, actor.key, target.key, result.hit, stats.dodge,
    )?;
    for pending in deferred {
        crate::effects::apply(state, game, skill, &pending)?;
    }
    for pending in queued_equipment {
        trinkets.settle(state, game, skill, &pending)?;
    }
    let mut reactive_equipment = crate::trinket_events::ReactiveEquipment::default();
    let mut hit_healing = Vec::new();
    let mut effects = Vec::new();
    for reaction in reactions {
        hit_healing.extend(reactive_equipment.settle(state, game, skill, reaction, &mut effects)?);
    }
    crate::trinket_events::settle_equipment_heal_relief(state, game, &hit_healing)?;
    crate::movement::settle_forced_moves(state, game)?;
    let resolve = crate::resolve::prepare_timeline(state, game)?;
    crate::resolve::finish_timeline(state, game, skill, resolve)?;
    if !crate::damage_reflect::settle(state, game)?.is_empty() {
        return Err("无法预测: controlled Hero attack with reflected Monster death".into());
    }
    crate::turns::finish_actor(state, game, actor.key)?;
    Ok(Action {
        skill: skill.id.clone(),
        selected,
        target: target.key,
    })
}

fn select(state: &mut BattleState, len: usize, operation: &str) -> Result<usize, String> {
    if len == 0 {
        return Err("无法预测: empty controlled Hero selection".into());
    }
    let roll = state
        .rng
        .draw("Rules", operation, Call::Uniform)?
        .parse::<f32>()?;
    Ok(((roll * len as f32) as usize).min(len - 1))
}

fn float(n: f32) -> Value {
    Value::Float32 {
        bits: n.to_bits(),
        value: f64::from(n),
    }
}

pub(crate) fn release_after_death(state: &mut BattleState, _game: &GameData, dead: &[ActorKey]) -> Result<(), String> {
    if !state.input_context.steam_boss_rules {
        return Ok(());
    }
    let mut released = Vec::new();
    for hero in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_some()) {
        let provider = state.properties.value(&hero.document, &format!("{}/controlling_actor_guid", hero.actor_path))?;
        let Value::Uint32(guid) = *provider else {
            return Err("invalid controlled Hero provider on Monster death".into());
        };
        if dead.contains(&ActorKey { side: Side::Monsters, guid }) {
            released.push(hero.key);
        }
    }
    for hero in released {
        crate::live_decision011::return_controlled_hero(state, hero)?;
    }
    Ok(())
}

pub(crate) fn round_start(state: &mut BattleState, _game: &GameData) -> Result<(), String> {
    if !state.input_context.steam_boss_rules {
        return Ok(());
    }
    let mut expired = Vec::new();
    // 77f5a0 decrements all active controllers before UpdateControl.
    for hero in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_some()) {
        let path = format!("{}/controlling_duration", hero.actor_path);
        let Value::Uint32(duration) = *state.properties.value(&hero.document, &path)? else {
            return Err("invalid controlled Hero duration".into());
        };
        if duration > 0 {
            state.properties.set(&hero.document, &path, Value::Uint32(duration - 1))?;
        }
        if duration <= 1 {
            expired.push(hero.key);
        }
    }
    for hero in expired {
        crate::live_decision011::return_controlled_hero(state, hero)?;
    }
    Ok(())
}
