//! Actor mode effects and their verified Steam Hero and Monster data.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    effects::{Applied, Pending},
    native_schema::Value,
};
use dd_data::{combat::{GameData, Skill}, darkest::Record};
use dd_rng_exact::trace::Call;

/// Both original Duelist stances have only battle-entry effects. A live
/// decision already includes those effects, and the stance has no round,
/// turn, or battle-end callback of its own.
pub(crate) fn duelist_stance(game: &GameData, class: &str, mode: u32) -> Result<bool, String> {
    if class != "duelist" {
        return Ok(false);
    }
    let doc = game.hero_document(class)?;
    let mut rows = doc.records_keyed("mode").filter(|row| {
        dd_data::combat::text(row, "id").ok().is_some_and(|id| {
            matches!(id, "stance_defensive" | "stance_aggressive")
                && dd_data::dson013::hash(id) == mode
        })
    });
    let Some(row) = rows.next() else { return Ok(false) };
    Ok(rows.next().is_none()
        && row.params.len() == 3
        && dd_data::combat::text(row, "is_raid_default").ok() == Some("true")
        && row.param("battle_start_effect_ids").is_some_and(|param| {
            param.values.iter().map(|value| value.text.as_str())
                .eq(["Duelist Combat Start Riposte", "Duelist Combat Start Debuff"])
        }))
}

/// Actor::OnStartRound d5a9a0 is the same Hero vtable slot as Actor. Its
/// rank/cooldown updates never query a mode; OnRoundEnd d5aba0 likewise
/// invokes ordinary Buff events without reading it. This admits only plain
/// modes or the exact original Abomination beast record. Phase26 stress,
/// affliction and battle-complete transformation keep their separate guards.
pub(crate) fn ordinary_hero_round_mode(game:&GameData,class:&str,mode:u32)->Result<(),String>{
    if mode == 0 || duelist_stance(game, class, mode)? {
        return Ok(());
    }
    let doc=game.hero_document(class)?;
    let rows=doc.records_keyed("mode").filter(|r|dd_data::combat::text(r,"id").ok()
        .is_some_and(|id|dd_data::dson013::hash(id)==mode)).collect::<Vec<_>>();
    if rows.len()!=1{return Err("无法预测: absent/ambiguous Hero round mode".into())}
    let row=rows[0];
    if row.params.iter().all(|p|["id","is_raid_default"].contains(&p.name.as_str())){
        return crate::turns::plain_hero_input_mode(game,class,mode);
    }
    if game.overlay.estimate_unmodeled && row.params.iter().all(|p| matches!(p.name.as_str(),
        "id" | "is_raid_default" | "bark_override_id" | "affliction_combat_skill_id"
        | "battle_complete_combat_skill_id" | "battle_complete_move_skill_id"
        | "stress_damage_per_turn" | "battle_start_effect_ids")) {
        return Ok(());
    }
    let expected=[("id","beast"),("bark_override_id","str_beast_bark"),
        ("affliction_combat_skill_id","transform"),("battle_complete_combat_skill_id","transform"),
        ("stress_damage_per_turn","6")];
    if class!="abomination" || row.params.len()!=expected.len()
        || expected.iter().any(|(key,value)|dd_data::combat::text(row,key).ok()!=Some(*value)){
        return Err("无法预测: Hero mode round transition".into());
    }
    Ok(())
}

/// The stock Abomination modes share the same trained skill object.
pub(crate) fn abomination_form(game: &GameData, class: &str, mode: u32) -> bool {
    class == "abomination"
        && ["human", "beast"].iter().any(|id| dd_data::dson013::hash(id) == mode)
        && ordinary_hero_round_mode(game, class, mode).is_ok()
}

pub(crate) enum ModeSkillEvent {
    BattleVictory,
    Affliction,
}

pub(crate) struct ForcedModeSkill {
    performer: ActorKey,
    skill: Skill,
    victory_move: bool,
}

impl ForcedModeSkill {
    pub(crate) fn queue(
        state: &mut BattleState, game: &GameData, actor: &Actor, event: ModeSkillEvent,
    ) -> Result<Option<Self>, String> {
        let Some(bound) = state.steam_qualification.as_ref() else { return Ok(None); };
        let Value::Uint32(mode) = *state.properties.value(
            &actor.document, &format!("{}/current_mode_id", actor.actor_path),
        )? else { return Err("invalid Hero mode skill identifier".into()); };
        if mode == 0 {
            return Ok(None);
        }
        let doc = game.hero_document(&actor.class)?;
        let mut modes = doc.records_keyed("mode").filter(|row|
            dd_data::combat::text(row, "id").is_ok_and(|id| dd_data::dson013::hash(id) == mode));
        let record = modes.next().filter(|_| modes.next().is_none())
            .ok_or("absent or ambiguous Hero mode skill record")?;
        let field = match event {
            ModeSkillEvent::BattleVictory if record.param("battle_complete_combat_skill_id").is_none() =>
                "battle_complete_move_skill_id",
            ModeSkillEvent::BattleVictory => "battle_complete_combat_skill_id",
            ModeSkillEvent::Affliction => "affliction_combat_skill_id",
        };
        if record.param(field).is_none() {
            return Ok(None);
        }
        let id = dd_data::combat::text(record, field)?;
        if !game.overlay.estimate_unmodeled && (!abomination_form(game, &actor.class, mode) || id != "transform") {
            return Err("无法预测: unsupported original forced Hero mode skill".into());
        }
        let mut skill = actor.definition.skills.iter().find(|skill| skill.id == id)
            .or_else(|| actor.definition.mechanics.hero.forced.get(id))
            .ok_or("original forced mode skill missing from imported Hero")?.clone();
        let move_definition = doc.records_keyed("combat_move_skill")
            .any(|row| dd_data::combat::text(row, "id") == Ok(id));
        if !skill.target.friendly || skill.target.multi || skill.target.random
            || !skill.target.ranks.is_empty() || !skill.tactical.self_target_valid
            || (!move_definition && (skill.move_back != 0 || skill.move_forward != 0))
            || (move_definition && skill.move_back != skill.move_forward)
            || skill.heal.is_some()
            || (!move_definition
                && !bound.original_zero_heal_range(state, game, actor, id)?)
        {
            return Err("无法预测: unsupported original forced mode skill shape".into());
        }
        let old_mode = dd_data::combat::text(record, "id")?;
        if let Some(effects) = skill.tactical.mode_effects.get(old_mode) {
            if abomination_form(game, &actor.class, mode) { skill.effects.clear(); }
            skill.effects.extend(effects.iter().cloned());
        }
        // 47f573 writes the selected pointer directly. It does not call the
        // ordinary UI selection setter or write its two Hero slot indices.
        state.input_context.known_empty_selections.remove(&actor.key);
        state.input_context.retained_skills.insert(actor.key, id.to_string());
        crate::skill_buffs::refresh_for_actor(state, game, &skill, actor)?;
        crate::skill_buffs::refresh_execution_for(state, game, &skill, actor)?;
        let victory_move = move_definition && matches!(event, ModeSkillEvent::BattleVictory);
        if !victory_move {
            Self::roll_healing(state)?;
        }
        Ok(Some(Self { performer: actor.key, skill, victory_move }))
    }

    pub(crate) fn is_victory_move(&self) -> bool {
        self.victory_move
    }

    pub(crate) fn roll_healing(state: &mut BattleState) -> Result<(), String> {
        // The forced dispatcher uses the sole target directly but still
        // constructs the zero heal range before its effects.
        state.rng.draw("Battle", "forced mode skill heal range (5bf866)", Call::IntRange(0, 0))?;
        Ok(())
    }

    pub(crate) fn settle(self, state: &mut BattleState, game: &GameData) -> Result<Vec<Applied>, String> {
        let Self { performer, skill, .. } = self;
        let roll = state.rng.draw("Battle", "forced mode skill effect roll (5c0cb5)", Call::Uniform)?
            .parse::<f32>().map_err(|error| error.to_string())?;
        let result = crate::action::EffectRoll {
            hit: true, target: performer, roll, critical: false, critical_multiplier: None,
        };
        let mut trinkets = crate::trinket_events::SkillEffects::collect(state, game, performer, &skill)?;
        let mut pending = crate::effects::plan_vector(state, game, &skill, performer, std::slice::from_ref(&result))?;
        pending.extend(trinkets.plan(performer, performer, &result)?);
        let mut applied = Vec::new();
        let mut deferred = Vec::new();
        for effect in pending {
            if crate::effects::flag(game.effect_source(&effect.name)?, "queue")? {
                deferred.push(effect);
            } else if trinkets.includes(&effect.name) {
                applied.extend(trinkets.settle(state, game, &skill, &effect)?);
            } else {
                applied.extend(crate::effect_dispatch::dispatch(state, game, &skill, &effect, "Battle", false)?);
            }
        }
        // 5c0ee8 increments the use count without checking UI allowance.
        // 5c105c records the performer before the later 5c3104 FIFO drain.
        crate::action_context::finish_limited_use(state, performer, &skill)?;
        crate::action_context::record_use_for(state, Some(performer), &skill);
        for effect in deferred {
            if trinkets.includes(&effect.name) {
                applied.extend(trinkets.settle(state, game, &skill, &effect)?);
            } else {
                applied.extend(crate::effect_dispatch::dispatch(state, game, &skill, &effect, "Battle", false)?);
            }
        }
        Ok(applied)
    }
}

/// Plain input has no phase26 cost. Only the exact original beast record
/// admits raw6; its affliction/battle-complete hooks remain separately gated.
pub(crate) fn hero_input_stress(game:&GameData,class:&str,mode:u32)->Result<f32,String>{
    if crate::turns::plain_hero_input_mode(game,class,mode).is_ok()
        || duelist_stance(game, class, mode)?
    {
        return Ok(0.0);
    }
    ordinary_hero_round_mode(game,class,mode)?;
    if game.overlay.estimate_unmodeled {
        let row = game.hero_document(class)?.records_keyed("mode").find(|row|
            dd_data::combat::text(row, "id").is_ok_and(|id| dd_data::dson013::hash(id) == mode))
            .ok_or("missing active Hero mode")?;
        let stress = row.param("stress_damage_per_turn").map(|_| dd_data::combat::text(row, "stress_damage_per_turn")
            .and_then(crate::native_number::darkest)).transpose()?.unwrap_or(0.0);
        if !stress.is_finite() || stress < 0.0 { return Err("invalid Hero mode stress".into()); }
        return Ok(stress);
    }
    if class!="abomination" || mode!=dd_data::dson013::hash("beast") {
        return Err("无法预测: Hero mode phase26 stress outside exact original record".into());
    }
    crate::combat_config::require_mode_stress_policy()?;
    Ok(6.0)
}

/// Monster forms without separate selection or initiative rules. Persistent
/// mode guards are managed on mode entry, replacement and death.
pub(crate) fn plain_monster_mode(game: &GameData, class: &str, mode: u32) -> Result<bool, String> {
    let rows = crate::prepared_data::monster_modes(game, class)?;
    if rows.is_empty() {
        return Ok(mode == 0);
    }
    let mut matching = rows.iter().filter(|row| monster_mode_id(row) == Some(mode));
    Ok(matching.next().is_some_and(plain_monster_mode_record) && matching.next().is_none())
}

pub(crate) fn steam_mode_with_targetability(
    game: &GameData, class: &str, mode: u32,
) -> Result<bool, String> {
    let modes = crate::prepared_data::monster_modes(game, class)?;
    let mut matching = modes.iter().filter(|row| monster_mode_id(row) == Some(mode));
    Ok(matching.next().is_some_and(|row| {
        crate::effects::flag(row, "is_targetable").is_ok()
            && simple_mode(row, true).is_ok()
    }) && matching.next().is_none())
}

pub(crate) fn monster_mode_id(row: &Record) -> Option<u32> {
    match row.param("id")?.values.as_slice() {
        [] => {
            // The native token reader takes the following token as the ID
            // even when it starts the next parameter (the Farm grey mode).
            let next = row.params.iter().skip_while(|p| p.name != "id").nth(1)?;
            let mut hash = u32::from(b'.');
            for byte in next.name.bytes() {
                hash = hash.wrapping_mul(53).wrapping_add(u32::from(byte));
            }
            Some(hash)
        }
        [id] => Some(dd_data::dson013::hash(&id.text)),
        _ => None,
    }
}

pub(crate) fn plain_monster_mode_record(row: &Record) -> bool {
    row.params.iter().all(|param| matches!(param.name.as_str(), "id" | "is_raid_default")
        || param.name == "keep_rounds_in_ranks" && crate::effects::flag(row, "keep_rounds_in_ranks").is_ok()
        || param.name == "always_guard_actor_base_class_ids" && !param.values.is_empty())
}

fn simple_mode(raw: &Record, live: bool) -> Result<bool, String> {
    if raw
        .params
        .iter()
        .any(|p| !["id", "is_raid_default", "keep_rounds_in_ranks"].contains(&p.name.as_str())
             && !(live && ["always_guard_actor_base_class_ids", "is_targetable"].contains(&p.name.as_str())))
    {
        return Err("无法预测: Monster mode Buff/guard/targetability side effects".into());
    }
    //474d65..474da0 clears the mode record, then keep_rounds_in_ranks
    //47512d optionally overwrites byte89. Missing means false.
    if raw.param("keep_rounds_in_ranks").is_none() {
        return Ok(false);
    }
    match dd_data::combat::text(raw, "keep_rounds_in_ranks")? {
        "true" | "True" => Ok(true),
        "false" | "False" => Ok(false),
        _ => Err("无法预测: invalid Monster mode rank-preservation flag".into()),
    }
}

pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
    skill: &Skill,
) -> Result<Applied, String> {
    let raw = game.effect_source(&p.name)?;
    let destination = dd_data::combat::text(raw, "set_mode")?;
    let steam = state.steam_qualification.is_some();
    let destination_mode = dd_data::dson013::hash(destination);
    let stance = steam && target.key.side == Side::Heroes
        && duelist_stance(game, &target.class, destination_mode)?;
    let hero = target.key.side == Side::Heroes && (stance
        || steam && game.overlay.estimate_unmodeled && target.hero.is_some()
            && ordinary_hero_round_mode(game, &target.class, destination_mode).is_ok()
        || steam && abomination_form(game, &target.class, destination_mode)
        || state.input_context.boss_rules() && target.class == "abomination");
    // EffectGetTargetActors already checks native Hero death. Death's Door
    // leaves a living Hero eligible for the mode setter at 4c8ae8.
    let unavailable = !(steam && hero) && state.hp(target.key)? <= 0.0;
    let allowed = [
        "name", "target", "set_mode", "chance", "on_hit", "on_miss", "queue", "apply_once",
        "has_description",
    ];
    if performer.key != target.key
        || (target.key.side != Side::Monsters && !hero)
        || unavailable
        || p.critical && !steam && !state.input_context.boss_rules()
        || !matches!((dd_data::combat::text(raw, "target")?, stance), ("performer", _) | ("target", true))
        || raw
            .params
            .iter()
            .any(|p| !allowed.contains(&p.name.as_str()))
    {
        return Err("无法预测: nonordinary self Monster mode effect".into());
    }
    let mut threshold = crate::native_number::darkest(dd_data::combat::text(raw, "chance")?)?;
    if steam {
        threshold = crate::combat_stats::Resolver::new(game)?
            .effect_chance(state, performer, target, skill, &p.name, threshold)?;
    }
    if !threshold.is_finite() || !p.roll.is_finite() {
        return Err("无法预测: nonfinite Monster mode chance/roll".into());
    }
    let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let accepted = threshold > roll; //4ae4b9 strict cached-roll comparison, no draw.
    if accepted {
        let id = destination;
        let hash = dd_data::dson013::hash(id);
        let path = format!("{}/current_mode_id", target.actor_path);
        let before = match state.properties.value(&target.document, &path)? {
            Value::Uint32(n) => *n,
            _ => return Err("无法预测: Monster mode field type".into()),
        };
        let modes = if hero {
            let doc = game.hero_document(&target.class)?;
            std::sync::Arc::new(doc.records_keyed("mode").cloned().collect())
        } else { crate::prepared_data::monster_modes(game, &target.class)? };
        let matches = modes
            .iter()
            .filter(|r| dd_data::combat::text(r, "id").ok() == Some(id))
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err("无法预测: missing/ambiguous Monster destination mode".into());
        }
        let keep = if hero {
            ordinary_hero_round_mode(game, &target.class, hash)?;
            false
        } else { simple_mode(matches[0], state.input_context.boss_rules())? };
        if before != hash {
            let old = modes
                .iter()
                .filter(|r| {
                    if hero {
                        dd_data::combat::text(r, "id").is_ok_and(|s| dd_data::dson013::hash(s) == before)
                    } else {
                        monster_mode_id(r) == Some(before)
                    }
                })
                .collect::<Vec<_>>();
            if old.len() != 1 {
                return Err("无法预测: missing/ambiguous Monster source mode".into());
            }
            if hero {
                ordinary_hero_round_mode(game, &target.class, before)?;
            } else {
                simple_mode(old[0], state.input_context.boss_rules())?;
            }
            let mut properties = state.properties.clone();
            if !keep {
                for field in ["rounds_in_ranks", "check_round_ranks"] {
                    properties.set(
                        &target.document,
                        &format!("{}/{field}", target.actor_path),
                        Value::Uint32(0),
                    )?;
                }
            }
            properties.set(&target.document, &path, Value::Uint32(hash))?;
            state.properties = properties;
            if steam && hero {
                crate::skill_buffs::clear_retained_skill(state, target.key);
            }
            if !hero && state.input_context.boss_rules() {
                if old[0].param("always_guard_actor_base_class_ids").is_some() {
                    crate::guarding::clear(state, target.key, Some(target.key.guid))?;
                }
                if let Some(guarded) = matches[0].param("always_guard_actor_base_class_ids") {
                    let families = guarded.values.iter().map(|value| value.text.clone()).collect::<Vec<_>>();
                    crate::guarding::install_mode_guards(state, target.key, &families)?;
                }
            }
        }
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted,
        stress_before: None,
        stress_after: None,
        buff: None,
    })
}

pub(crate) fn continuing_skill(
    state: &BattleState, actor: &Actor, skill: &dd_data::combat::Skill,
) -> Result<Option<dd_data::combat::Skill>, String> {
    let stock_transform = actor.class == "abomination" && skill.id == "transform";
    if state.steam_qualification.is_none() && !(state.input_context.boss_rules() && stock_transform) {
        return Ok(None);
    }
    if skill.tactical.mode_effects.is_empty() {
        return Ok(skill.tactical.continue_turn.then(|| skill.clone()));
    }
    let mode = state.properties.value(&actor.document, &format!("{}/current_mode_id", actor.actor_path))?;
    let effects = skill.tactical.mode_effects.iter()
        .find(|(id, _)| mode == &Value::Uint32(dd_data::dson013::hash(id)))
        .map(|(_, effects)| effects);
    let mut active = skill.clone();
    if stock_transform { active.effects.clear(); }
    if let Some(effects) = effects { active.effects.extend(effects.iter().cloned()); }
    active.tactical.mode_effects.clear();
    Ok(Some(active))
}
