//! Original effect queue semantics. Cached effect rolls are inputs from the
//! actual skill execution; no expected outcome or extra RNG draw is accepted.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    combat_stats::Resolver,
    native_schema::Value,
};
use dd_data::{
    combat::{GameData, Skill},
    darkest::Record,
};
use dd_rng_exact::trace::Call;
use serde::Serialize;

#[derive(Debug, Clone)]
pub struct Pending {
    pub name: String,
    pub performer: ActorKey,
    pub target: ActorKey,
    pub roll: f32,
    pub critical: bool,
    pub critical_multiplier: Option<f32>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Applied {
    pub name: String,
    pub target: ActorKey,
    pub cached_roll: f32,
    pub threshold: f32,
    pub accepted: bool,
    pub stress_before: Option<f32>,
    pub stress_after: Option<f32>,
    pub buff: Option<crate::buffs::Attached>,
}
fn number(r: &Record, name: &str) -> Result<f32, String> {
    let p = r
        .param(name)
        .filter(|p| p.values.len() == 1)
        .ok_or_else(|| format!("无法预测: original effect .{name} absent/ambiguous"))?;
    let text = &p.values[0].text;
    crate::native_number::darkest(text)
}
pub(crate) fn flag(r: &Record, name: &str) -> Result<bool, String> {
    // Original Effect constructor4d8586 zeroes2cc (.queue). Explicit
    // on_hit/on_miss and other flags retain their existing strict checks.
    if ["queue","can_apply_on_death","can_apply_on_corpse"].contains(&name) && r.param(name).is_none() {
        return Ok(false);
    }
    match dd_data::combat::text(r, name)? {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("无法预测: invalid effect flag {name}")),
    }
}

fn battlefield_cure(skill: &Skill, effect: &str) -> bool {
    skill.id == "battlefield_medicine"
        && skill.target.friendly
        && !skill.target.multi
        && !skill.target.random
        && matches!(effect, "Cure" | "Cureself")
}

fn apply_battlefield_cure(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
    effect: &Record,
) -> Result<Applied, String> {
    let self_cure = p.name == "Cureself";
    if performer.class != "plague_doctor"
        || performer.key.side != Side::Heroes
        || target.key.side != Side::Heroes
        || p.critical
        || number(effect, "cure")? != 1.0
        || dd_data::combat::text(effect, "target")? != if self_cure { "performer" } else { "target" }
        || flag(effect, "queue")? != self_cure
        || (self_cure && performer.key != target.key)
        || effect.params.iter().any(|param| {
            !["name", "target", "curio_result_type", "chance", "cure", "on_hit", "on_miss",
                "queue", "apply_once"].contains(&param.name.as_str())
        })
    {
        return Err("无法预测: Battlefield Medicine cure shape differs from the original".into());
    }
    let base = number(effect, "chance")?;
    let resolver = Resolver::new(game)?;
    // EffectApplyInternal uses separate poison and bleed thresholds with the
    // same cached roll, then removes matching Buff entries without a draw.
    let chance = |given, received| -> Result<f32, String> {
        Ok((base + resolver.effect_modifier(state, performer, target, skill, given, "")?)
            + resolver.effect_modifier(state, target, performer, skill, received, "")?)
    };
    let poison = chance("cure_poison_chance", "cure_poison_received_chance")?;
    let bleed = chance("cure_bleed_chance", "cure_bleed_received_chance")?;
    let remove_poison = poison > p.roll;
    let remove_bleed = bleed > p.roll;
    if remove_poison || remove_bleed {
        let path = format!("{}/buff_group", target.actor_path);
        let mut group = state.properties.subtree(&target.document, &path)?;
        let mut kept = Vec::new();
        for row in group.children()? {
            match row.at("stat_type")?.value()? {
                Value::Uint32(4) if remove_poison => {},
                Value::Uint32(5) if remove_bleed => {},
                Value::Uint32(_) => kept.push(row.clone()),
                _ => return Err("无法预测: invalid cure Buff stat".into()),
            }
        }
        *group.children_mut()? = kept;
        state.properties.replace_subtree(&target.document, &path, group)?;
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold: poison.max(bleed),
        accepted: remove_poison || remove_bleed,
        stress_before: None,
        stress_after: None,
        buff: None,
    })
}

// The supported hit has a single TargetData and one instance of each listed effect.
// Linux edff30 deduplicates Effect pointers before immediate/queued dispatch.
fn disorienting_blast(skill: &Skill, performer: ActorKey, target: ActorKey) -> bool {
    let [shuffle, clear, stun] = skill.effects.as_slice() else { return false };
    if skill.id != "disorienting_blast" || skill.target.multi || performer.side != Side::Heroes
        || target.side != Side::Monsters || !shuffle.apply_once || clear.name != "clear_corpses"
        || !clear.conditions.is_empty() { return false }
    matches!(shuffle.name.as_str(), "Disorient 1" | "Disorient 2" | "Disorient 3" | "Disorient 4" | "Disorient 5")
        && shuffle.name.strip_prefix("Disorient ") == stun.name.strip_prefix("PD Disorienting Stun ")
}

fn clears_corpse_group(skill: &Skill, performer: ActorKey, target: ActorKey) -> bool {
    !skill.target.multi && !skill.target.friendly
        && performer.side == Side::Heroes && target.side == Side::Monsters
        && skill.effects.iter().filter(|effect| effect.name == "clear_corpses").count() == 1
}

// Expose every native group member in the actual order *after* the shuffle.
// The current implementation can prove only an entirely living non-corpse group.
pub(crate) fn clear_corpse_group(
    state: &mut BattleState, game: &GameData, skill: &Skill, pending: &Pending,
) -> Result<Vec<Applied>, String> {
    let raw = game.effect_source(&pending.name)?;
    let allowed = ["name","target","chance","kill_enemy_types","on_hit","on_miss","queue","can_apply_on_death"];
    if pending.name != "clear_corpses" || !clears_corpse_group(skill, pending.performer, pending.target)
        || raw.params.len() != allowed.len()
        || !allowed.iter().all(|key| raw.params.iter().filter(|param| param.name == *key).count() == 1)
        || dd_data::combat::text(raw, "target")? != "target_group"
        || dd_data::combat::text(raw, "kill_enemy_types")? != "corpse"
        || number(raw,"chance")? != 1.0 || !flag(raw,"on_hit")? || flag(raw,"on_miss")?
        || flag(raw,"queue")? || !flag(raw,"can_apply_on_death")?
        || (state.steam_qualification.is_none()
            && (state.context.round != state.source_runtime.round || state.context.cursor != state.source_runtime.cursor))
        || state.current_actor()?.key != pending.performer {
        return Err("无法预测: clear_corpses outside original hostile single-target dispatch".into());
    }
    let has_native_before = state.input_context.private010.as_ref().is_some_and(|p| p.clear_corpses.is_some());
    if !has_native_before && !state.input_context.boss_rules() && state.steam_qualification.is_none() {
        return Err("无法预测: clear_corpses missing living non-corpse before fields".into());
    }
    let mut effects = Vec::new();
    let actors = state.actors.clone();
    for actor in actors.iter().filter(|a| a.key.side == Side::Monsters) {
        let mut accepted = false;
        if let Some(before) = state.input_context.private010.as_ref().and_then(|p| p.clear_corpses.as_ref()) {
            let member = before.get(&actor.key).ok_or("无法预测: clear_corpses group membership changed")?;
            if member.class != actor.class || member.hp_bits != state.hp(actor.key)?.to_bits()
                || crate::monster_life::guard_is_dead(state, actor)? {
                return Err("无法预测: clear_corpses enemy life or class changed before dispatch".into());
            }
        } else {
            // A class outside the effect's enemy-type filter cannot be
            // killed by this effect, regardless of the member's death flag.
            let types = &actor.definition.mechanics.enemy_types;
            let corpse = types.iter().any(|kind| kind == "corpse");
            let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
            if types.is_empty() || corpse != actor.class.starts_with("corpse_")
                || !steam && (corpse || state.hp(actor.key)? <= 0.0)
            {
                return Err("无法预测: clear_corpses matched an unaligned group member".into());
            }
            // kill_enemy_types uses the cached chance and marks a matching
            // Monster at -1 HP. The ordinary cleanup follows the effect queue.
            accepted = steam && corpse && state.hp(actor.key)? > 0.0 && 1.0 > pending.roll;
            if accepted {
                state.set_immobilized(actor.key, false)?;
                state.properties.set(&actor.document, &format!("{}/current_hp", actor.actor_path),
                    Value::Float32 { bits: (-1.0f32).to_bits(), value: -1.0 })?;
            }
        }
        effects.push(Applied { name: pending.name.clone(), target: actor.key, cached_roll: pending.roll,
            threshold: 1.0, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if state.input_context.private010.as_ref().and_then(|p| p.clear_corpses.as_ref())
        .is_some_and(|rows| effects.len() != rows.len())
    {
        return Err("无法预测: clear_corpses group membership changed".into());
    }
    Ok(effects)
}

pub fn plan(
    game: &GameData,
    skill: &Skill,
    performer: ActorKey,
    target: ActorKey,
    roll: f32,
    hit: bool,
    critical: bool,
    critical_multiplier: Option<f32>,
) -> Result<Vec<Pending>, String> {
    if critical != critical_multiplier.is_some() {
        return Err("无法预测: missing original critical effect duration multiplier".into());
    }
    let mut result = vec![];
    for effect in &skill.effects {
        let r = game.effect_source(&effect.name)?;
        let instant = crate::skill_buffs::instant(r)?;
        // Post-skill5a3aa0 runs the !apply_with_result part of the list.
        // Instant effects are also present here; their source2 rows were
        // cleared by the result builder, and are appended through5a3a42.
        if r.param("apply_with_result").is_some() && flag(r, "apply_with_result")? {
            if performer.side == Side::Monsters && matches!((skill.id.as_str(), effect.name.as_str()),
                ("sapper_detonate", "Clear Enemy Rank Target With Result") | ("kill_pill", "kill_target"))
            {
                continue;
            }
            return Err("无法预测: apply_with_result effect timing not aligned".into());
        }
        // Original5a38e0 selects on_hit or on_miss before enqueueing.
        // The stock TentacleBuffSelf line has ".on_miss true.queue true".
        // The game rejects that glued boolean while loading the effect:
        // a missed tentacle attack leaves its own Buff vector unchanged.
        if !flag(r, if hit { "on_hit" } else { "on_miss" })?
            || !hit && effect.name == "TentacleBuffSelf"
        {
            continue;
        }
        // Target expansion is independent of the operation. The applier
        // rejects unsupported performer operations at their actual dispatch
        // position, rather than discarding earlier effects in the list.
        let performer_effect = dd_data::combat::text(r, "target")? == "performer";
        let friendly_monster_group = performer.side == Side::Monsters && skill.target.friendly
            && dd_data::combat::text(r, "target")? == "performer_group_other";
        let global_light = dd_data::combat::text(r, "target")? == "global"
            && (r.param("torch_increase").is_some() || r.param("torch_decrease").is_some())
            && (!skill.target.multi || performer.side == Side::Monsters && effect.apply_once);
        let disorient = disorienting_blast(skill, performer, target);
        let clear_group = effect.name == "clear_corpses" && clears_corpse_group(skill, performer, target);
        if !performer_effect && !friendly_monster_group && !clear_group
            && !global_light
            && (dd_data::combat::text(r, "target")? != "target"
                || !(r.param("tag").is_some()
                    || r.param("disease").is_some()
                    || r.param("buff_ids").is_some()
                    || r.param("buff_type").is_some()
                    || r.param("combat_stat_buff").is_some()
                    || r.param("dotPoison").is_some()
                    || r.param("dotShuffle").is_some()
                    || r.param("daze").is_some()
                    || r.param("undaze").is_some()
                    || r.param("immobilize").is_some()
                    || r.param("unimmobilize").is_some()
                    || r.param("dotBleed").is_some()
                    || r.param("dotBurn").is_some()
                    || r.param("controlled_burn_amount").is_some()
                    || r.param("dotStress").is_some()
                    || r.param("dotHpHeal").is_some()
                    || r.param("clear_debuff").is_some()
                    || battlefield_cure(skill, &effect.name)
                    || r.param("stealth").is_some()
                    || r.param("riposte").is_some()
                    || r.param("unstealth").is_some()
                    || r.param("control").is_some()
                    || r.param("capture").is_some()
                    || skill.target.friendly && performer == target && r.param("set_mode").is_some()
                    || effect.name == "Tongue Hit"
                    || (performer.side == Side::Monsters && r.param("performer_rank_target").is_some())
                    || (effect.name=="Clear Marked Target" && r.param("untag").is_some()
                        && target.side==Side::Heroes && !flag(r,"queue")?)
                    || ["guard","clearguarding","clearguarded"].iter().any(|k|r.param(k).is_some())
                    || ["push", "pull", "shuffletarget", "shuffleparty", "instant_shuffle"]
                        .iter()
                        .any(|key| r.param(key).is_some())
                    || flag(r, "queue")?))
        {
            return Err(format!(
                "无法预测: effect {} target/queue expansion not implemented",
                effect.name
            ));
        }
        // Linux edff30 checks apply_once (+347) against the shared list of
        // already dispatched Effect pointers before queueing (+348). With
        // one TargetData this performer effect has exactly one dispatch.
        let summon_once = performer_effect && performer.side == Side::Monsters && r.param("summon_monsters").is_some();
        let single_performer_once=performer_effect && !skill.target.multi
            && (r.param("buff_ids").is_some() || instant || battlefield_cure(skill, &effect.name)
                || r.param("dotBurn").is_some()
                || (r.param("combat_stat_buff").is_some()
                    && (r.param("attack_rating_add").is_some() || r.param("speed_rating_add").is_some())));
        let single_shuffle_once = disorient && r.param("shuffletarget").is_some()
            && dd_data::combat::text(r, "target")? == "target";
        let party_shuffle = performer.side == Side::Monsters && target.side == Side::Heroes
            && r.param("shuffleparty").is_some() && dd_data::combat::text(r, "target")? == "target";
        // Monster dispatch tracks effect identity across its result vector.
        // Support for individual effect operations is checked at application.
        let ordinary_once = performer.side == Side::Monsters
            && (performer_effect || dd_data::combat::text(r, "target")? == "target");
        if (effect.apply_once && !(global_light || single_performer_once || single_shuffle_once || summon_once || party_shuffle || ordinary_once))
            || (!instant && !effect.conditions.is_empty())
        {
            return Err(format!(
                "无法预测: effect {} once/condition expansion not implemented",
                effect.name
            ));
        }
        result.push(Pending {
            name: effect.name.clone(),
            performer,
            target: if performer_effect || friendly_monster_group || global_light {
                performer
            } else {
                target
            },
            roll,
            critical,
            critical_multiplier,
        });
    }
    Ok(result)
}
/// Expand the original result vector in result/effect order. apply_once
/// belongs to the effect across that vector; it does not draw another roll
/// for each party member. Ordinary single-target callers keep using plan.
pub fn plan_vector(
    state: &BattleState,
    game: &GameData,
    skill: &Skill,
    performer: ActorKey,
    rolls: &[crate::action::EffectRoll],
) -> Result<Vec<Pending>, String> {
    Ok(plan_vector_results(state,game,skill,performer,rolls)?.into_iter().flatten().collect())
}
/// Preserve each original TargetData boundary. PostSkillSideEffects invokes
/// Actor_ApplySkillSideEffects once per result, and GetSkillEffects appends
/// that result's critical class effects before the next target is processed.
pub(crate) fn plan_vector_results(
    state:&BattleState,game:&GameData,skill:&Skill,performer:ActorKey,
    rolls:&[crate::action::EffectRoll],
) -> Result<Vec<Vec<Pending>>,String> {
    // The Eldritch condition belongs to the generated Buff. PostSkillSideEffects
    // dispatches its performer Effect once on the first on-hit TargetData.
    let abyssal_once = crate::skill_buffs::is_abyssal_once(skill);
    let grouped = abyssal_once || skill
        .effects
        .iter()
        .map(|e| {
            game.effect_source(&e.name).and_then(|r| {
                let target=dd_data::combat::text(r,"target")?;
                Ok(["performer_group_other", "global"].contains(&target)
                    || skill.target.multi && e.apply_once && target=="performer" && r.param("buff_ids").is_some())
            })
        })
        .collect::<Result<Vec<_>, String>>()?
        .into_iter()
        .any(|b| b);
    if !grouped {
        let mut out = vec![];
        for r in rolls {
            out.push(plan(
                game,
                skill,
                performer,
                r.target,
                r.roll,
                r.hit,
                r.critical,
                r.critical_multiplier,
            )?);
        }
        return Ok(out);
    }
    if performer.side != Side::Heroes {
        return Err("无法预测: grouped Monster effects".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = vec![];
    for roll in rolls {
        let mut batch=vec![];
        for effect in &skill.effects {
            let r = game.effect_source(&effect.name)?;
            if (!effect.conditions.is_empty() && !abyssal_once)
                || (r.param("apply_with_result").is_some() && flag(r, "apply_with_result")?)
            {
                return Err("无法预测: grouped conditional/result-timed effect".into());
            }
            if !flag(r, if roll.hit { "on_hit" } else { "on_miss" })? {
                continue;
            }
            if effect.apply_once && !seen.insert(effect.name.clone()) {
                continue;
            }
            let targets = match dd_data::combat::text(r, "target")? {
                "performer_group_other" => state
                    .actors
                    .iter()
                    .filter(|a| a.key.side == performer.side && a.key != performer)
                    .map(|a| a.key)
                    .collect::<Vec<_>>(),
                "global" => vec![performer],
                // One original Effect pointer is consumed on first eligible
                // TargetData, including a later failed cached chance test.
                "performer" if abyssal_once || effect.apply_once && r.param("buff_ids").is_some()
                    || state.input_context.boss_rules() && skill.tactical.continue_turn
                    || state.steam_qualification.is_some() && skill.target.friendly
                        && skill.target.ranks.is_empty() && roll.target == performer => vec![performer],
                // Illumination's immediate dodge debuff stays bound to the
                // hit target while its light effect is queued separately.
                "target" if r.param("unstealth").is_some() || r.param("unstun").is_some()
                    || r.param("daze").is_some() || r.param("undaze").is_some()
                    || r.param("immobilize").is_some() || r.param("unimmobilize").is_some()
                    || r.param("dotBurn").is_some() || r.param("controlled_burn_amount").is_some()
                    || flag(r,"queue")?
                    || (skill.target.friendly && roll.target.side == performer.side
                        && r.param("combat_stat_buff").is_some())
                    || (skill.id == "gods_illumination" && !skill.target.multi
                        && r.param("combat_stat_buff").is_some() && r.param("defense_rating_add").is_some())
                    || (effect.name=="Clear Marked Target" && r.param("untag").is_some()) => vec![roll.target],
                _ => return Err(format!("无法预测: grouped effect target shape ({}/{})", skill.id, effect.name)),
            };
            for target in targets {
                batch.push(Pending {
                    name: effect.name.clone(),
                    performer,
                    target,
                    roll: roll.roll,
                    critical: roll.critical,
                    critical_multiplier: roll.critical_multiplier,
                });
            }
        }
        out.push(batch);
    }
    Ok(out)
}
/// 479470 appends active Buff effects after the skill/class effect list,
/// using this TargetData's hit, crit, and cached effect chance.
pub(crate) fn plan_attack_buff_effects(
    state: &BattleState, game: &GameData, skill: &Skill, performer: ActorKey,
    target: ActorKey, result: &crate::combat_rolls::AttackResult,
) -> Result<Vec<Pending>, String> {
    if state.steam_qualification.is_none() || skill.target.friendly {
        return Ok(Vec::new());
    }
    let resolver = Resolver::new(game)?;
    let mut pending = Vec::new();
    for name in resolver.attack_buff_effects(state, performer, target, skill)? {
        let raw = game.effect_source(&name)?;
        let enabled = flag(raw, if result.hit { "on_hit" } else { "on_miss" })?;
        if !enabled {
            continue;
        }
        if dd_data::combat::text(raw, "target")? != "target"
            || ["apply_once", "apply_with_result", "requires_kill_target"].iter()
                .any(|flag| raw.param(flag).is_some())
            || flag(raw, "queue")?
        {
            return Err(format!("无法预测: alternate attack Buff effect dispatch ({name})"));
        }
        pending.push(Pending {
            name,
            performer,
            target,
            roll: result.target_roll,
            critical: result.critical,
            critical_multiplier: result.critical_multiplier,
        });
    }
    Ok(pending)
}

fn actor(state: &BattleState, key: ActorKey) -> Result<Actor, String> {
    state
        .actors
        .iter()
        .find(|a| a.key == key)
        .cloned()
        .ok_or("无法预测: queued effect actor absent".into())
}
///4aae10's independent trait gate, shared by direct/cached/instant effects.
/// The effect's result roll is separate from this provided-generator draw.
pub(crate) fn trait_acceptance(
    state: &mut BattleState,
    raw: &Record,
    target: &Actor,
    stream: &str,
) -> Result<(), String> {
    if let Some(kind) = trait_block_gate(state, raw, target, stream)? {
        return Err(format!("无法预测: triggered {kind} effect block reaction"));
    }
    Ok(())
}

fn trait_block_gate(
    state: &mut BattleState,
    raw: &Record,
    target: &Actor,
    stream: &str,
) -> Result<Option<&'static str>, String> {
    // Steam4c52d8 asks the physical Hero virtual, which stays true
    // when a controlled Hero has moved to the enemy formation.
    let hero = if state.steam_qualification.is_some() {
        target.hero.is_some()
    } else {
        target.key.side == Side::Heroes
    };
    if !hero {
        return Ok(None);
    }
    let trait_id = |field| -> Result<&str, String> {
        match state
            .properties
            .value(&target.document, &format!("{}/{field}", target.path))?
        {
            Value::String(id) => Ok(id),
            _ => Err("无法预测: queued effect trait field type".into()),
        }
    };
    let affliction = trait_id("affliction_type_id")?;
    let virtue = trait_id("virtue_type_id")?;
    if !affliction.is_empty() && !virtue.is_empty() {
        return Err("无法预测: queued effect conflicting traits".into());
    }
    let (field, kind, site) = if !affliction.is_empty() {
        if affliction != "depressed" && !state.input_context.boss_rules()
            && !crate::resolve::steam_affliction(state, affliction) {
            return Err("无法预测: queued effect on unaligned affliction".into());
        }
        ("affliction_blockable_chance", "affliction", "4ab021")
    } else {
        if virtue.is_empty() {
            return Ok(None);
        }
        if !crate::resolve::supports_virtue(state, virtue) && !state.input_context.boss_rules() {
            return Err("无法预测: queued effect on unaligned virtue".into());
        }
        ("virtue_blockable_chance", "virtue", "4ab041")
    };
    let chance = if raw.param(field).is_some() {
        number(raw, field)?
    } else {
        0.0 //Original4d85f5 clears both Effect+364/+368.
    };
    if !chance.is_finite() || !(0.0..=1.0).contains(&chance) {
        return Err(format!("无法预测: {kind} effect block chance"));
    }
    let sample = state
        .rng
        .draw(
            stream,
            format_args!(
                "{} -> {:?}: {kind} block gate ({site})",
                dd_data::combat::text(raw, "name")?,
                target.key
            ),
            Call::Uniform,
        )?
        .parse::<f32>()?;
    Ok((chance > sample).then_some(kind))
}
pub(crate) fn apply_immobilization(
    state: &mut BattleState, game: &GameData, raw: &Record, skill: Option<&Skill>, pending: &Pending,
    performer: &Actor, target: &Actor,
) -> Result<Applied, String> {
    let allowed = ["name", "target", "chance", "immobilize", "unimmobilize", "duration",
        "on_hit", "on_miss", "apply_once", "queue", "can_apply_on_death", "can_apply_on_corpse"];
    if raw.params.iter().any(|param| !allowed.contains(&param.name.as_str())) {
        return Err("无法预测: unaligned compound immobilization effect".into());
    }
    let enable = raw.param("immobilize").is_some() && number(raw, "immobilize")? > 0.0;
    let disable = raw.param("unimmobilize").is_some() && number(raw, "unimmobilize")? > 0.0;
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let modifier = match skill {
        Some(skill) => resolver.effect_modifier(state, performer, target, skill, "effect_chance", &pending.name)?,
        None => resolver.stat_without_skill(state, performer, Some(target), "effect_chance", &pending.name)?,
    };
    let threshold = number(raw, "chance")? + modifier;
    let roll = pending.roll + if pending.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let accepted = (enable || disable) && threshold > roll;
    if accepted {
        // 4c749e and 4c74b3 use the same strict gate. The second write wins.
        // These operations assign an Actor byte and never install a Buff clock.
        state.set_immobilized(target.key, !disable)?;
    }
    Ok(Applied {
        name: pending.name.clone(), target: target.key, cached_roll: roll, threshold,
        accepted, stress_before: None, stress_after: None, buff: None,
    })
}

pub(crate) fn apply_health_damage_blocks(
    state: &mut BattleState, game: &GameData, target: &Actor, r: &Record, roll: f32,
) -> Result<(f32, bool), String> {
    let allowed = ["name", "target", "chance", "health_damage_blocks", "on_hit", "on_miss", "queue"];
    let charges = number(r, "health_damage_blocks")?;
    if state.steam_qualification.is_none() || target.hero.is_none()
        || !matches!(dd_data::combat::text(r, "target")?, "performer" | "target")
        || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        || charges <= 0.0 || charges >= u32::MAX as f32 || charges.fract() != 0.0
    {
        return Err("无法预测: unaligned health damage block grant".into());
    }
    let threshold = number(r, "chance")?;
    let accepted = threshold > roll;
    if accepted {
        crate::health_damage_block::grant(state, target, charges as u32, game.rules.health_damage_blocks_max)?;
    }
    Ok((threshold, accepted))
}

pub(crate) fn target_excludes_buffs(state: &BattleState, target: &Actor) -> bool {
    state.steam_qualification.as_ref()
        .map_or_else(|| target.is_corpse(), |bound| bound.has_native_corpse_class(target))
}

pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
) -> Result<Applied, String> {
    apply_with_stream(state, game, skill, p, "Battle")
}
pub(crate) fn apply_with_stream(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    stream: &str,
) -> Result<Applied, String> {
    apply_internal(state, game, skill, p, stream, true)
}

pub(crate) fn consume_duelist_dodge(
    state: &mut BattleState,
    resolver: &Resolver<'_>,
    hero: &Actor,
) -> Result<(), String> {
    if hero.hero.is_none() || hero.class != "duelist" || resolver.status(state, hero, "stunned")? {
        return Ok(());
    }
    // Steam ApplyMiss 5baf0f removes every Buff with this prefix on a
    // successful dodge (positive defense, no stun).
    let path = format!("{}/buff_group", hero.actor_path);
    let mut buffs = state.properties.subtree(&hero.document, &path)?;
    let rows = buffs.children_mut()?;
    let before = rows.len();
    rows.retain(|row| !matches!(row.at("id").and_then(|id| id.value()),
        Ok(crate::native_schema::Value::String(id)) if id.starts_with("DUELIST_TOUCHE_DODGE")));
    if rows.len() != before {
        state.properties.replace_subtree(&hero.document, &path, buffs)?;
    }
    Ok(())
}

pub(crate) fn apply_in_battle_queue(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
) -> Result<Applied, String> {
    apply_internal(state, game, skill, p, "Battle", false)
}

/// EffectGetTargetActors4c41f0 checks death permission before dispatch.
pub(crate) fn target_eligible(
    state: &BattleState, game: &GameData, target: &Actor, r: &Record,
) -> Result<bool, String> {
    let dead = if target.hero.is_some() {
        crate::lifecycle::hero_is_dead(state, target)?
    } else {
        state.hp(target.key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, target)
    };
    let permitted = if dead {
        let death=flag(r,"can_apply_on_death")?;
        let corpse=flag(r,"can_apply_on_corpse")?;
        if !death {false}else if corpse {true}else{
            let has_class=state.properties.children(&target.document,&target.path)?.iter().any(|n|n=="death_class");
            if !has_class {false}else if target.key.side==Side::Monsters
                && crate::monster_life::known_critical_replacement_disabled(state,game,target)? {
                false
            }else if target.key.side==Side::Monsters && (crate::monster_life::available(state)
                || state.input_context.boss_rules() && state.input_context.monster_damage_written.contains_key(&target.key)){
                crate::monster_life::valid(state,game,target)?
            }else if target.key.side==Side::Monsters
                && crate::monster_life::ordinary_corpse_raid(state)?
                && game.monster_document(&target.class)?.records_keyed("death_class").any(|record|dd_data::combat::text(record,"type").is_ok_and(|kind|kind=="corpse"))
                && crate::victory::all_enemies_dead(state)? {
                // Linux Monster::GetIsDeathClassValid always returns false
                // without another living enemy in an ordinary non-wave raid,
                // irrespective of its earlier eligibility bytes. A permitted
                // on-death effect therefore gets no target, before any roll.
                false
            }else{
                // Other GetIsDeathClassValid inputs (1518/12e5, options and
                // class-specific rules) were not captured in old D1. Never
                // infer them from the prospective corpse class alone.
                return Err("无法预测: permitted dead-target effect needs original death-class eligibility flags".into());
            }
        }
    } else { true };
    Ok(permitted)
}

pub(crate) fn burn(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>, raw: &Record,
    performer: &Actor, target: &Actor, p: &Pending,
) -> Result<Applied, String> {
    let resolver = Resolver::new(game)?;
    let modifier = |owner, other, stat, sub| match skill {
        Some(skill) => resolver.effect_modifier(state, owner, other, skill, stat, sub),
        None => resolver.stat_without_skill(state, owner, Some(other), stat, sub),
    };
    let threshold = number(raw, "chance")?
        + modifier(performer, target, "effect_chance", &p.name)?;
    let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let mut accepted = false;
    if threshold >= roll {
        // 4c5c03 has no Burn resistance. 4c5d3f rounds the critical
        // base before applying the outgoing and received modifiers.
        let given = modifier(performer, target, "hp_dot_burn_amount_percent", "")?;
        let received = modifier(target, performer, "hp_dot_burn_amount_received_percent", "")?;
        let base = dd_data::combat::text(raw, "dotBurn")?.parse::<i32>()
            .map_err(|error| error.to_string())? as f32;
        let base = if p.critical { (base * 1.5).round() } else { base };
        accepted = crate::buffs::apply_burn_amount(state, performer, target, base, given + received)?;
    }
    Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
        threshold, accepted, stress_before: None, stress_after: None, buff: None })
}

fn apply_health_damage(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending, raw: &Record,
    performer: &Actor, target: &Actor, stream: &str,
) -> Result<Applied, String> {
    let resolver = Resolver::new(game)?;
    let threshold = number(raw, "chance")?
        + resolver.effect_modifier(state, performer, target, skill, "effect_chance", &p.name)?;
    let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
    let amount = number(raw, "health_damage")?;
    let eligible = amount > 0.0 && threshold > roll;
    let mut accepted = false;
    if eligible {
        let damage_type = match dd_data::combat::text(raw, "damage_type")? {
            "attack" => 4,
            "additionaleffect" => 18,
            name => return Err(format!("无法预测: authored HP damage kind {name}")),
        };
        let source_type = match dd_data::combat::text(raw, "damage_source_type")? {
            "monster" => 5,
            "trinket" => 13,
            name => return Err(format!("无法预测: authored HP damage source {name}")),
        };
        let source_id = dd_data::dson013::hash(dd_data::combat::text(raw, "damage_source_data")?);
        accepted = apply_direct_hero_damage(
            state, game, target, amount, damage_type, source_type, source_id,
            Some((performer, skill)), stream,
        )?;
    }
    Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll, threshold, accepted,
        stress_before: None, stress_after: None, buff: None })
}

pub(crate) fn apply_direct_hero_damage(
    state: &mut BattleState, game: &GameData, target: &Actor, amount: f32,
    damage_type: u32, source_type: u32, source_id: u32,
    skill_context: Option<(&Actor, &Skill)>, stream: &str,
) -> Result<bool, String> {
    if target.hero.is_none() {
        return Err("无法预测: authored HP damage to a non-Hero callback".into());
    }
    // 483743 applies received damage before the protection and HP gates.
    let before = state.hp(target.key)?;
    let damage = (amount * Resolver::new(game)?.dot_damage_factor(state, target)?).round();
    if damage <= 0.0 || crate::health_damage_block::consume(state, target, damage, damage_type)? {
        return Ok(false);
    }
    if target.key.side != Side::Heroes && damage >= before {
        return Err("无法预测: lethal direct HP damage on a controlled Hero".into());
    }
    let entered = if before == 0.0 {
        if let Some((performer, skill)) = skill_context {
            crate::death_door::survive_effect_damage(state, game, performer, target, skill, stream)?;
        } else {
            crate::death_door::survive_contextless(state, game, target, stream)?;
        }
        None
    } else if damage >= before {
        let plan = crate::death_door::plan_entry(state, game, target)?;
        Some(crate::death_door::commit_entry(state, game, &plan)?)
    } else {
        let after = before - damage;
        state.properties.set(&target.document, &format!("{}/current_hp", target.actor_path),
            Value::Float32 { bits: after.to_bits(), value: f64::from(after) })?;
        None
    };
    for (field, value) in [("damage_source_data", source_id), ("damage_source_type", source_type),
        ("damage_type", damage_type)]
    {
        state.properties.set(&target.document, &format!("{}/{field}", target.actor_path), Value::Uint32(value))?;
    }
    crate::hp_reaction011::after_damage(state, game, target, before, true)?;
    if let Some(entered) = entered {
        crate::death_door::apply_dot_pressure(state, game, &entered)?;
    }
    Ok(true)
}

fn apply_internal(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    stream: &str, settle_torch_barks: bool,
) -> Result<Applied, String> {
    let r = game.effect_source(&p.name)?;
    let mut performer = actor(state, p.performer)?;
    let mut target = actor(state, p.target)?;
    if !target_eligible(state, game, &target, r)? {
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold: if r.param("chance").is_some() { number(r, "chance")? } else { 1.0 },
            accepted: false, stress_before: None, stress_after: None, buff: None });
    }
    // Original target expansion/death permission precedes Internal. Its
    // first instructions then swap the source and recipient, before the
    // burn/status/Buff/trait gates (Linux d859ae; Windows 4aae9f).
    let swapped;
    let p = if r.param("swap_source_and_target").is_some() && flag(r,"swap_source_and_target")? {
        let living = if performer.hero.is_some() && target.hero.is_some() {
            !crate::lifecycle::hero_is_dead(state, &performer)? && !crate::lifecycle::hero_is_dead(state, &target)?
        } else {
            state.input_context.boss_rules() && performer.hero.is_none() && target.hero.is_none()
                && state.hp(performer.key)? > 0.0 && state.hp(target.key)? > 0.0
        };
        if r.param("guard").is_none() || number(r,"guard")?!=1.0 || p.critical
            || !skill.target.friendly || skill.target.multi || skill.target.random
            || performer.key.side != target.key.side || performer.key==target.key || !living {
            return Err("无法预测: swapped guard outside ordinary living noncritical context".into());
        }
        std::mem::swap(&mut performer,&mut target);
        swapped=Pending{performer:performer.key,target:target.key,..p.clone()};
        &swapped
    } else {p};
    // Native4aae10 performs4ab041 before dispatching ANY operation. In
    // particular direct force-move and global-light effects must not bypass
    // this independent provided-generator sample on a virtuous Hero.
    // Actual T4 ordinal23 (push) and24 (light) prove the zero-chance draw.
    if let Some(kind) = trait_block_gate(state, r, &target, stream)? {
        if state.steam_qualification.is_none() || state.route_loot.is_none() || stream != "Battle"
            || p.name != "CaptureBosun" || performer.hero.is_some() || skill.id != "anchor_grapple"
            || flag(r, "queue")?
        {
            return Err(format!("无法预测: triggered {kind} effect block reaction"));
        }
        if crate::trait_turns::blocks_capture_effect(state, game, &target)? {
            return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
                threshold: number(r, "chance")?, accepted: false,
                stress_before: None, stress_after: None, buff: None });
        }
    }
    if p.name == "red seed attack heal" && state.input_context.boss_rules()
        && !skill.tactical.boss.damage_heal.is_empty()
        && r.params.iter().all(|param| ["name", "target", "chance", "on_hit", "on_miss",
            "queue", "can_apply_on_death"].contains(&param.name.as_str()))
    {
        // The empty effect is presentation only. ApplyHit and native phase
        // 35 account for the skill's authored damage-to-healing mechanic.
        let threshold = number(r, "chance")?;
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold, accepted: threshold > p.roll, stress_before: None, stress_after: None, buff: None });
    }
    if p.name == "Tongue Hit" && state.input_context.boss_rules()
        && r.params.iter().all(|param| ["name", "target", "chance", "on_hit", "on_miss",
            "can_apply_on_death"].contains(&param.name.as_str()))
    {
        let threshold = number(r, "chance")?;
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold, accepted: threshold > p.roll, stress_before: None, stress_after: None, buff: None });
    }
    if state.steam_qualification.is_some() && r.param("bark").is_some()
        && r.params.iter().all(|param| ["name", "target", "chance", "bark", "on_hit", "on_miss", "queue", "apply_once"]
            .contains(&param.name.as_str()))
    {
        // 4c9398 dispatches the named presentation. The cached opportunity
        // and pre-dispatch trait gate have already been modeled here.
        let _line = dd_data::combat::text(r, "bark")?;
        let threshold = Resolver::new(game)?.effect_chance(
            state, &performer, &target, skill, &p.name, number(r, "chance")?,
        )?;
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll, threshold,
            accepted: threshold > roll && target.hero.is_some(),
            stress_before: None, stress_after: None, buff: None });
    }
    if state.steam_qualification.is_some()
        && ["steal_buff_stat_type", "steal_buff_source_type"].iter().any(|field| r.param(field).is_some())
    {
        return crate::buff_transfer::apply_effect(state, game, skill, p, &performer, &target);
    }
    if state.steam_qualification.is_some() && r.param("actor_dot").is_some() {
        return crate::actor_dot::attach(state, game, skill, p, r, &performer, &target);
    }
    if state.steam_qualification.is_some() && r.param("health_damage").is_some() {
        let allowed = ["name", "target", "chance", "health_damage", "damage_type",
            "damage_source_type", "damage_source_data", "on_hit", "on_miss", "queue", "apply_once"];
        if r.params.iter().any(|param| !allowed.contains(&param.name.as_str())) {
            return Err("无法预测: authored HP damage has additional operations".into());
        }
        return apply_health_damage(state, game, skill, p, r, &performer, &target, stream);
    }
    if r.param("dotHpHeal").is_some() {
        return crate::restoration011::attach(state,game,skill,p,&performer,&target);
    }
    if ["guard","clearguarding","clearguarded"].iter().any(|k|r.param(k).is_some()){
        return crate::guarding::apply(state,game,skill,p,&performer,&target);
    }
    if r.param("set_mode").is_some() {
        return crate::mode_effect::apply(state, game, p, &performer, &target, skill);
    }
    if r.param("initiative_change").is_some() && r.param("bonus_action_next_turn").is_some() {
        let allowed = ["name", "target", "chance", "initiative_change", "bonus_action_next_turn",
            "on_hit", "on_miss", "queue", "requires_kill_target"];
        if state.steam_qualification.is_none() || target.key.side != Side::Heroes
            || target.key != performer.key || dd_data::combat::text(r, "target")? != "performer"
            || number(r, "initiative_change")? != 1.0 || !flag(r, "bonus_action_next_turn")?
            || !flag(r, "requires_kill_target")? || !flag(r, "queue")?
            || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        {
            return Err("无法预测: unsupported immediate initiative effect".into());
        }
        let threshold = number(r, "chance")?;
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        let accepted = threshold > roll;
        if accepted {
            crate::initiative::insert_next_hero_turn(state, target.key)?;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("capture").is_some() && state.input_context.boss_rules() {
        if r.param("capture_remove_from_party").is_some()
            && number(r, "capture_remove_from_party")? == 1.0
        {
            return crate::captor011::capture_detached(state, game, p, &performer, &target);
        }
        return crate::captor011::capture(state, game, p, &performer, &target);
    }
    if r.param("control").is_some() && state.input_context.boss_rules() {
        // Linux d87c73 first compares the Effect chance with the cached
        // result roll. The failed case does not call SetControl or rerank.
        let allowed = ["name", "target", "chance", "control", "on_hit", "on_miss"];
        if p.critical || target.hero.is_none() || performer.hero.is_some()
            || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
            || number(r, "control")? <= 0.0
        {
            return Err("无法预测: nonordinary control effect".into());
        }
        let threshold = number(r, "chance")?;
        let mut accepted = threshold > p.roll;
        if accepted && state.steam_qualification.is_some() && state.route_loot.is_some() && state.hp(target.key)? <= 0.0 {
            accepted = false;
        }
        if accepted {
            let duration = number(r, "control")?;
            if duration < 1.0 || duration.fract() != 0.0 || duration >= u32::MAX as f32 {
                return Err("无法预测: invalid control duration".into());
            }
            accepted = crate::live_decision011::take_control(state, game, target.key, performer.key, duration as u32)?;
        }
        return Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: p.roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if state.steam_qualification.is_some() && r.param("controlled_burn_amount").is_some() {
        let allowed = ["name", "target", "chance", "on_hit", "on_miss", "queue",
            "controlled_burn_amount", "controlled_burn_duration"];
        if r.params.iter().any(|param| !allowed.contains(&param.name.as_str())) {
            return Err("无法预测: compound Controlled Burn effect".into());
        }
        let stacks = dd_data::combat::text(r, "controlled_burn_amount")?.parse::<i32>().map_err(|error| error.to_string())?;
        let rounds = r.param("controlled_burn_duration").map(|_| {
            dd_data::combat::text(r, "controlled_burn_duration")?.parse::<i32>().map_err(|error| error.to_string())
        }).transpose()?.unwrap_or(0);
        let threshold = number(r, "chance")?;
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        let accepted = stacks > 0 && threshold > roll;
        if accepted {
            crate::controlled_burn::place(state, &performer, &target, stacks, rounds)?;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if state.steam_qualification.is_some() && r.param("dotBurn").is_some() {
        let allowed = ["name", "target", "chance", "on_hit", "on_miss", "queue",
            "dotBurn", "dot_irresistible", "curio_result_type", "can_apply_on_death",
            "can_apply_on_corpse", "apply_once", "is_trigger_effect"];
        let named_burn = r.param("buff_ids").is_some();
        if r.params.iter().any(|param| !allowed.contains(&param.name.as_str())
            && !(named_burn && matches!(param.name.as_str(), "buff_ids" | "duration")))
        {
            return Err("无法预测: compound Burn effect".into());
        }
        let mut applied = burn(state, game, Some(skill), r, &performer, &target, p)?;
        if named_burn {
            let named = crate::named_buffs::apply(state, game, skill, p, &performer, &target)?;
            applied.accepted |= named.accepted;
            applied.buff = named.buff;
        }
        return Ok(applied);
    }
    if state.steam_qualification.is_some() && (r.param("daze").is_some() || r.param("undaze").is_some()) {
        let allowed = ["name", "target", "chance", "daze", "undaze", "on_hit", "on_miss",
            "queue", "curio_result_type", "can_apply_on_death"];
        if r.params.iter().any(|param| !allowed.contains(&param.name.as_str())) {
            return Err("无法预测: compound Daze effect".into());
        }
        let mut threshold = number(r, "chance")?;
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        let mut accepted = false;
        if r.param("daze").is_some() {
            let duration = number(r, "daze")?;
            let stunned = state.properties.float(&target.document, &format!("{}/stunned", target.actor_path))?;
            if duration > 0.0 && state.context.phase != 0 && stunned <= 0.0 {
                let resolver = Resolver::new(game)?;
                // 4c57c9 uses the cached outgoing stun chance and native
                // stun resistance. It consumes no separate random roll.
                threshold = (threshold + resolver.effect_modifier(
                    state, &performer, &target, skill, "stun_chance", "",
                )?) - resolver.effect_resistance(state, &performer, &target, skill, "stun")?;
                if threshold >= roll {
                    let remaining = crate::daze::timer(state, &target)?;
                    crate::daze::set(state, &target, remaining.max(duration))?;
                    accepted = true;
                }
            }
        }
        if r.param("undaze").is_some() && number(r, "undaze")? > 0.0 && number(r, "chance")? >= roll {
            // 4c5aba tests the base threshold, even if the grant was resisted.
            crate::daze::clear(state, &target)?;
            accepted = true;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("health_damage_blocks").is_some() && state.steam_qualification.is_some() {
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        let (threshold, accepted) = apply_health_damage_blocks(state, game, &target, r, roll)?;
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("stealth").is_some()
        && (state.input_context.boss_rules() || state.steam_qualification.is_some())
    {
        let allowed = ["name", "target", "chance", "curio_result_type", "stealth", "on_hit", "on_miss",
            "queue", "apply_once", "duration", "buff_duration_type", "can_apply_on_death"];
        if !matches!(dd_data::combat::text(r, "target")?, "performer" | "target")
            || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
            || number(r, "stealth")? != 1.0
        {
            return Err("无法预测: nonordinary stealth effect".into());
        }
        let threshold = number(r, "chance")?;
        let base = number(r, "duration")?;
        if base < 1.0 || base.fract() != 0.0 || base >= i32::MAX as f32 {
            return Err("无法预测: invalid self stealth duration".into());
        }
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        let accepted = threshold > roll;
        let buff = if accepted {
            let resolver = Resolver::new(game)?;
            // 4c8f39 attaches stat43 through the ordinary duration path.
            // The registration at 76b9f gives it no critical duration scale.
            let attachment = resolver.attachment_duration_modifier(state, &performer, &target, Some(skill), 0)?;
            let duration = (base * (1.0 + attachment)).round();
            if !duration.is_finite() || duration >= i32::MAX as f32 || duration <= i32::MIN as f32 {
                return Err("无法预测: invalid modified stealth duration".into());
            }
            let mut row = crate::skill_buffs::stat_buff_node(43, "", 1.0, duration as i32, 1, 0, "");
            if r.param("buff_duration_type").is_some() {
                let event = dd_data::combat::text(r, "buff_duration_type")?;
                if !matches!(event, "before_turn" | "after_turn" | "combat_end") {
                    return Err("无法预测: unsupported stealth clock".into());
                }
                row.at_mut("duration_type")?.set(Value::String(event.into()))?;
            }
            let prior_stealth = crate::conditional_buffs::prior_stealth(state, &target)?;
            let attached = crate::buffs::append_rows(state, &target, vec![row])?;
            // 4c90c6 appends with the native refresh flag set.
            crate::conditional_buffs::refresh(state, &target, prior_stealth)?;
            attached.into_iter().next()
        } else { None };
        return Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff });
    }
    if r.param("heal").is_some() || state.steam_qualification.is_some()
        && state.route_loot.is_some() && skill.id == "redeem" && r.param("heal_percent").is_some()
    {
        return crate::feed_effects::heal(state, game, skill, p, &performer, &target);
    }
    if battlefield_cure(skill, &p.name) {
        return apply_battlefield_cure(state, game, skill, p, &performer, &target, r);
    }
    if (state.steam_qualification.is_some() || state.input_context.stop_at_settlement)
        && r.param("clear_debuff").is_some() && r.params.iter().all(|param| matches!(param.name.as_str(),
            "name" | "target" | "chance" | "curio_result_type" | "clear_debuff" | "on_hit" | "on_miss"
            | "queue" | "apply_once" | "can_apply_on_death" | "can_apply_on_corpse"))
    {
        let threshold = number(r, "chance")?;
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        // The dispatcher calls the same Buff removal predicate as herbs
        // after the cached chance gate (Steam 4c956f..4c95c5).
        let accepted = number(r, "clear_debuff")? != 0.0 && threshold > roll
            && crate::buffs::clear_debuffs(state, game, &target)?;
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if state.input_context.boss_rules() && target.hero.is_none()
        && performer.key == target.key && r.param("cure").is_some()
        && r.param("combat_stat_buff").is_none()
    {
        let threshold = number(r, "chance")?;
        let accepted = threshold > p.roll;
        if accepted {
            let path = format!("{}/buff_group", target.actor_path);
            let mut group = state.properties.subtree(&target.document, &path)?;
            let mut remove = std::collections::BTreeSet::new();
            for row in group.children()? {
                if matches!(row.at("stat_type")?.value()?, Value::Uint32(4 | 5))
                {
                    remove.insert(row.name.clone());
                }
            }
            group.children_mut()?.retain(|row| !remove.contains(&row.name));
            state.properties.replace_subtree(&target.document, &path, group)?;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("kill").is_some() && state.input_context.boss_rules() {
        if state.input_context.steam_boss_rules {
            return scripted_kill(state, game, p, &performer, &target);
        }
        let target_kind = dd_data::combat::text(r, "target")?;
        // Steam 4c892f writes the kill result to the dispatched target.
        // The group-other form is expanded by the phase skill before the
        // ordinary mark removal and before the queued self kill.
        let supported_target = match target_kind {
            "performer" => performer.key == target.key,
            "performer_group_other" => state.input_context.steam_boss_rules
                && skill.target.friendly && performer.key.side == target.key.side
                && performer.key != target.key && flag(r, "apply_with_result")?,
            _ => false,
        };
        if !supported_target || performer.hero.is_some() || target.hero.is_some()
            || number(r, "kill")? != 1.0
        {
            return Err("无法预测: alternate Monster self-death effect".into());
        }
        let threshold = number(r, "chance")?;
        let accepted = threshold > p.roll;
        if accepted {
            crate::monster_life::damage(state, target.key, 14, false)?;
            if state.steam_qualification.is_some() {
                state.set_immobilized(target.key, false)?;
            }
            for (field, value) in [("damage_source_data", performer.key.guid), ("damage_source_type", 10), ("damage_type", 14)] {
                state.properties.set(&target.document, &format!("{}/{field}", target.actor_path), Value::Uint32(value))?;
            }
            state.properties.set(
                &target.document, &format!("{}/current_hp", target.actor_path),
                Value::Float32 { bits: (-1.0f32).to_bits(), value: -1.0 },
            )?;
            if state.steam_qualification.is_some()
                && !crate::monster_life::awaits_death_skill(state, &target)
            {
                // 4c892f writes damage kind 14. The ordinary death entry
                // uses the same Wildfire handler as other eligible kinds.
                let resolver = Resolver::new(game)?;
                crate::dots::request_monster_death_wildfire(state, game, &resolver, &target, 0)?;
            }
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("dotStress").is_some() && (state.input_context.boss_rules()
        || state.steam_qualification.is_some() && state.route_loot.is_some())
    {
        return crate::stress_effect::apply_horror(state, game, Some(skill), p, &performer, &target);
    }
    if r.param("riposte").is_some() && (state.input_context.boss_rules()
        || p.name == "Rattler Riposte" && performer.key == target.key
            && crate::guarding::steam_snake_guard(state, &performer, skill))
    {
        return crate::riposte::apply(state, game, skill, p, &performer, &target);
    }
    if r.param("clear_riposte").is_some()
        && (state.steam_qualification.is_some() || state.input_context.boss_rules() && performer.key == target.key)
    {
        let allowed = ["name", "target", "chance", "clear_riposte", "on_hit", "on_miss", "queue"];
        if number(r, "clear_riposte")? != 1.0 || r.params.iter().any(|param| !allowed.contains(&param.name.as_str())) {
            return Err("无法预测: alternate clear-riposte operation".into());
        }
        let threshold = number(r, "chance")?;
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        // The native 4c7402 gate uses the cached opportunity. Its 4ccfc0
        // predicate matches source 14 independently of Buff type or owner.
        let accepted = threshold > roll && crate::buffs::remove_status(state, game, &target,
            |row| Ok(row.at("source")?.value()? == &Value::Uint32(14)))?;
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if state.input_context.boss_rules() && r.param("initiative_change").is_some() {
        let allowed = ["name", "target", "chance", "initiative_change", "on_hit", "on_miss", "queue"];
        let change = number(r, "initiative_change")?;
        if performer.key != target.key || performer.hero.is_some()
            || dd_data::combat::text(r, "target")? != "performer"
            || !flag(r, "queue")? || !change.is_finite() || change > -1.0
            || change <= i32::MIN as f32 || change.fract() != 0.0
            || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        {
            return Err("无法预测: alternate queued initiative change".into());
        }
        let threshold = number(r, "chance")?;
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        let accepted = threshold > roll;
        if accepted {
            crate::initiative::remove_monster_turns(state, target.key, (-change) as u32)?;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("summon_monsters").is_some() && (state.input_context.boss_rules()
        || state.steam_qualification.is_some() && performer.definition.mechanics.family == "shambler"
        || crate::reinforcements::ectoplasm_summon(state, &performer, skill)
        || crate::reinforcements::corpse_bonus_summon(state, game, &performer, skill)?
        || crate::reinforcements::collector_call(state, &performer, skill))
    {
        return crate::reinforcements::skill_summon(state, game, skill, p);
    }
    if state.input_context.boss_rules()
        && (r.param("set_monster_class_id").is_some() || r.param("set_monster_class_ids").is_some())
    {
        return crate::monster_spawn::replace_class(state, game, p);
    }
    if state.steam_qualification.is_some()
        && (r.param("immobilize").is_some() || r.param("unimmobilize").is_some())
    {
        return apply_immobilization(state, game, r, Some(skill), p, &performer, &target);
    }
    if ["push", "pull", "shuffletarget", "shuffleparty", "instant_shuffle"]
        .iter()
        .any(|key| r.param(key).is_some())
    {
        return crate::force_effect::apply(state, game, skill, p, &performer, &target, stream);
    }
    if r.param("unstealth").is_some()
        || r.param("unstun").is_some()
        || r.param("torch_increase").is_some()
        || r.param("torch_decrease").is_some()
    {
        return crate::support_effect::apply(state, game, skill, p, &performer, &target, settle_torch_barks);
    }
    if p.name=="Mark Self" && r.param("tag").is_some() {
        return crate::support_effect::skill_mark_self(state,game,skill,p,&performer,&target);
    }
    if (state.steam_qualification.is_some() || p.name=="Clear Marked Target") && r.param("untag").is_some() {
        return crate::support_effect::clear_mark_target(state,game,p,&performer,&target);
    }
    if state.input_context.boss_rules()
        && (r.param("performer_rank_target").is_some() || r.param("clear_rank_target").is_some())
    {
        return crate::support_effect::rank_target(state, game, p, &performer, &target);
    }
    if target.key.side == Side::Monsters
        && crate::skill_buffs::instant(r)?
        && performer.key == target.key
    {
        if state.hp(target.key)? <= 0.0 {
            return Err("无法预测: Monster instant result after death".into());
        }
        crate::skill_buffs::apply_result_effect(state, game, skill, &p.name)?;
        return Ok(Applied {
            name: p.name.clone(),
            target: target.key,
            cached_roll: p.roll,
            threshold: number(r, "chance")?,
            accepted: true,
            stress_before: None,
            stress_after: None,
            buff: None,
        });
    }
    if target.key.side==Side::Monsters && performer.key.side==Side::Monsters && r.param("combat_stat_buff").is_some()
        && (dd_data::combat::text(r,"curio_result_type").ok()==Some("positive")
            || (state.input_context.boss_rules()
                || crate::stat_effect::steam_monster_ally_buff(state, &performer, &target))
                && r.param("curio_result_type").is_none()) {
        return crate::stat_effect::positive_stats(state,game,skill,p,&performer,&target);
    }
    if state.input_context.boss_rules() && target.key == performer.key
        && target.hero.is_none() && r.param("combat_stat_buff").is_some()
        && dd_data::combat::text(r, "curio_result_type").ok() == Some("negative") {
        return crate::stat_effect::apply(state, game, skill, p, &performer, &target);
    }
    if target.key.side == Side::Monsters
        && (target.key == performer.key || state.input_context.boss_rules()
            && performer.key.side == Side::Monsters)
        && r.param("buff_ids").is_some()
    {
        if state.hp(target.key)? <= 0.0 {
            return Err("无法预测: self named Monster Buff after death".into());
        }
        return crate::named_buffs::apply(state, game, skill, p, &performer, &target);
    }
    let monster_status = performer.key.side == Side::Heroes
        && target.key.side == Side::Monsters
        && (r.param("tag").is_some() || r.param("dotBleed").is_some() || r.param("dotPoison").is_some() || r.param("stun").is_some()
            || r.param("buff_ids").is_some() || r.param("combat_stat_buff").is_some()
            || dd_data::combat::text(r,"buff_type").is_ok_and(|kind|kind=="crit_received_chance"));
    if !monster_status && (target.key.side != Side::Heroes || crate::lifecycle::hero_is_dead(state, &target)?) {
        return Err("无法预测: queued effect death/corpse/non-Hero context not implemented".into());
    }
    if r.param("steal_buff_stat_type").is_some() {
        return crate::feed_effects::empty_blight_transfer(state, game, p, &performer, &target);
    }
    if r.param("disease").is_some() {
        return crate::disease_effect::apply(state, game, skill, p, &performer, &target);
    }
    if r.param("riposte").is_some() {
        return crate::riposte::apply(state, game, skill, p, &performer, &target);
    }
    if crate::skill_buffs::instant(r)? {
        if performer.key != target.key {
            return Err("无法预测: instant result effect target expansion".into());
        }
        crate::skill_buffs::apply_result_effect(state, game, skill, &p.name)?;
        return Ok(Applied {
            name: p.name.clone(),
            target: target.key,
            cached_roll: p.roll,
            threshold: number(r, "chance")?,
            accepted: true,
            stress_before: None,
            stress_after: None,
            buff: None,
        });
    }
    if r.param("combat_stat_buff").is_some() {
        if performer.key.side==Side::Heroes && target.key.side==Side::Heroes
            && (dd_data::combat::text(r,"curio_result_type").ok()==Some("positive")
                || (state.input_context.boss_rules() && skill.tactical.continue_turn
                    || crate::stat_effect::steam_hero_self_stats(state, &performer, &target, r)?)
                    && r.param("curio_result_type").is_none()) {
            return crate::stat_effect::positive_stats(state,game,skill,p,&performer,&target);
        }
        return crate::stat_effect::apply(state, game, skill, p, &performer, &target);
    }
    if r.param("buff_type").is_some() {
        if dd_data::combat::text(r,"buff_type")?=="crit_received_chance" {
            return crate::stat_effect::received_critical(state,game,skill,p,&performer,&target);
        }
        return crate::stat_effect::received_healing(state, game, skill, p, &performer, &target);
    }
    if r.param("buff_ids").is_some() {
        return crate::named_buffs::apply(state, game, skill, p, &performer, &target);
    }
    if r.param("tag").is_some() || r.param("stun").is_some() || r.param("dotPoison").is_some()
        || r.param("dotShuffle").is_some()
    {
        return crate::status_effect::apply(state, game, skill, p, &performer, &target);
    }
    if r.param("stress").is_some() {
        return crate::stress_effect::apply(state, game, skill, p, &performer, &target);
    }
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "dotBleed",
        "duration",
        "healstress",
        "on_hit",
        "on_miss",
        "queue",
        "can_apply_on_death",
        "apply_once",
    ];
    if r.params.iter().any(|v| !allowed.contains(&v.name.as_str()))
        || r.param("dotBleed").is_some() == r.param("healstress").is_some()
    {
        return Err(format!(
            "无法预测: effect {} operation is not implemented",
            p.name
        ));
    }
    let resolver = Resolver::new(game)?;
    let mut threshold = number(r, "chance")?;
    // 4b10a1 adds the original critical bonus to the roll, not to chance.
    let roll = p.roll
        + if p.critical {
            game.rules.effect_crit_roll_mod as f32
        } else {
            0.0
        };
    let mut result = Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted: false,
        stress_before: None,
        stress_after: None,
        buff: None,
    };
    if r.param("dotBleed").is_some() {
        let steam = state.steam_qualification.is_some();
        if steam {
            threshold += resolver.effect_modifier(state, &performer, &target, skill, "effect_chance", &p.name)?;
        }
        // Steam 4c5c36: performer bleed chance + effect chance - resistance >= roll.
        threshold =
            (resolver.effect_modifier(state, &performer, &target, skill, "bleed_chance", "")?
                + threshold)
                - resolver.bleed_resistance(state, &performer, &target, skill)?;
        result.threshold = threshold;
        result.accepted = threshold >= roll;
        if result.accepted {
            // Both DOT stat kinds4/5 opt into the native critical duration
            // multiplier (72490). Reuse the attack's already sampled value;
            // no extra roll is made when the queued effect is applied.
            let multiplier=if p.critical {
                if !steam {
                    resolver.require_unmodified_buff_duration(state,&performer)?;
                    resolver.require_unmodified_buff_duration(state,&target)?;
                }
                p.critical_multiplier.ok_or("无法预测: critical bleed duration multiplier absent")?
            }else{1.0};
            if !multiplier.is_finite()||multiplier<1.0 {
                return Err("无法预测: invalid critical bleed duration multiplier".into());
            }
            let amount_modifier = resolver.effect_modifier(
                state,
                &performer,
                &target,
                skill,
                "hp_dot_bleed_amount_percent",
                "",
            )? + resolver.effect_modifier(
                state,
                &target,
                &performer,
                skill,
                "hp_dot_bleed_amount_received_percent",
                "",
            )?;
            let given = resolver.effect_modifier(
                state, &performer, &target, skill, "hp_dot_bleed_duration_percent", "",
            )?;
            let received = resolver.effect_modifier(
                state, &target, &performer, skill, "hp_dot_bleed_duration_received_percent", "",
            )?;
            let duration_factor = if steam {
                // 4c5cfd and 4c5eac combine the two bleed modifiers first,
                // then add the cached critical factor and the source's cc8.
                (multiplier + (given + received))
                    + resolver.attachment_duration_modifier(state, &performer, &target, Some(skill), 0)?
            } else {
                (given + multiplier) + received
            };
            // Original4ab9a3 and4afd37 both import roundf, not ceilf.
            let base = number(r, "dotBleed")?;
            //4ab99b computes base*(performer+received)+base before roundf.
            let amount = (base * amount_modifier + base).round();
            let duration = (duration_factor * number(r, "duration")?).round();
            if duration < 0.0 || duration > i32::MAX as f32 {
                return Err("无法预测: DOT duration out of range".into());
            }
            if amount > 0.0 && duration > 0.0 {
                result.buff = Some(crate::buffs::bleed(
                    state,
                    &performer,
                    &target,
                    amount,
                    duration as i32,
                )?);
            }
        }
        return Ok(result);
    }
    // Stress relief uses a strict > (4adc97), unlike DOT's >=.
    result.accepted = threshold > roll;
    if !result.accepted {
        return Ok(result);
    }
    let raw = number(r, "healstress")?;
    // 46b0c1 imports roundf (c4af90), distinct from HP healing's ceilf.
    let amount = (resolver.stress_heal_factor(state, &performer, &target, skill)? * raw).round();
    finish_stress_heal(state, game, &target, &p.name, amount, result)
}

/// The native named self-effect callback has no Skill argument.
pub(crate) fn self_stress_heal_without_skill(
    state: &mut BattleState,
    game: &GameData,
    key: ActorKey,
    name: &str,
    roll: f32,
) -> Result<Applied, String> {
    stress_heal_without_skill(state, game, key, key, name, roll)
}

pub(crate) fn stress_heal_without_skill(
    state: &mut BattleState, game: &GameData, performer: ActorKey, recipient: ActorKey,
    name: &str, roll: f32,
) -> Result<Applied, String> {
    let source = actor(state, performer)?;
    let target = actor(state, recipient)?;
    let raw = game.effect_source(name)?;
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "healstress",
        "on_hit",
        "on_miss",
        "queue",
    ];
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    let (expected_virtue, reason) = match name {
        "HealStressVirtued" => (Some("stalwart"), "无法预测: self stress relief callback outside aligned Stalwart effect"),
        "HealStressVirtuedParty" if steam => (None, "无法预测: virtue party stress relief callback outside aligned context"),
        crate::trinket_events::MILLER_KILL_HEAL if steam =>
            (None, "无法预测: Miller Pipe stress relief outside original kill equipment"),
        "crit_heal_stress_heal" => (if steam { None } else { Some("") }, "无法预测: critical heal stress relief outside aligned context"),
        _ => return Err("无法预测: unknown named self stress relief effect".into()),
    };
    if raw
            .params
            .iter()
            .any(|p| !allowed.contains(&p.name.as_str()))
        || dd_data::combat::text(raw, "target")? != "target"
        || !flag(raw, "queue")?
        || !flag(raw, "on_hit")?
        || flag(raw, "on_miss")? != (name == crate::trinket_events::MILLER_KILL_HEAL)
        || target.key.side != Side::Heroes
    {
        return Err(reason.into());
    }
    let resolver = Resolver::new(game)?;
    let mut threshold = number(raw, "chance")?;
    if name == crate::trinket_events::MILLER_KILL_HEAL {
        threshold += resolver.stat_without_skill(state, &source, Some(&target), "effect_chance", name)?;
    }
    if crate::lifecycle::hero_is_dead(state, &target)? {
        if name != "HealStressVirtuedParty" {
            return Err(reason.into());
        }
        // The already-queued party callback reaches Hero::ApplyStressHeal,
        // which returns immediately for a dead target (481725).
        return Ok(Applied {
            name: name.into(), target: recipient, cached_roll: roll, threshold,
            accepted: false, stress_before: None, stress_after: None, buff: None,
        });
    }
    if let Some(expected) = expected_virtue {
        let virtue = state.properties.value(&target.document, &format!("{}/virtue_type_id", target.path))?;
        let affliction = state.properties.value(&target.document, &format!("{}/affliction_type_id", target.path))?;
        if virtue != &Value::String(expected.into()) || affliction != &Value::String(String::new()) {
            return Err(reason.into());
        }
    }
    trait_acceptance(state, raw, &target, "Battle")?;
    let result = Applied {
        name: name.into(),
        target: recipient,
        cached_roll: roll,
        threshold,
        accepted: threshold > roll,
        stress_before: None,
        stress_after: None,
        buff: None,
    };
    if !result.accepted {
        return Ok(result);
    }
    let amount = (resolver.stress_heal_factor_without_skill(state, &source, &target)?
        * number(raw, "healstress")?)
    .round();
    finish_stress_heal(state, game, &target, name, amount, result)
}

///The shared492440 callback invokes Mark Self through5eda80 without Skill.
///Keep its cached Rules roll and separate target-trait Battle gate.
pub(crate) fn self_mark_without_skill(
    state: &mut BattleState,
    game: &GameData,
    key: ActorKey,
    name: &str,
    roll: f32,
) -> Result<Applied, String> {
    let target = actor(state, key)?;
    let raw = game.effect_source(name)?;
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "tag",
        "combat_stat_buff",
        "duration",
        "on_hit",
        "on_miss",
        "queue",
    ];
    if name != "Mark Self"
        || raw
            .params
            .iter()
            .any(|p| !allowed.contains(&p.name.as_str()))
        || dd_data::combat::text(raw, "target")? != "performer"
        || dd_data::combat::text(raw, "curio_result_type")? != "positive"
        || number(raw, "tag")? != 1.0
        || number(raw, "combat_stat_buff")? != 1.0
        || !flag(raw, "queue")?
        || !flag(raw, "on_hit")?
        || !flag(raw, "on_miss")?
        || target.key.side != Side::Heroes
        || crate::lifecycle::hero_is_dead(state, &target)?
    {
        return Err("无法预测: self mark callback outside aligned effect".into());
    }
    let duration = number(raw, "duration")?;
    if duration < 1.0 || duration.fract() != 0.0 || duration >= i32::MAX as f32 {
        return Err("无法预测: self mark duration outside native range".into());
    }
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    let resolver = Resolver::new(game)?;
    if !steam {
        resolver.require_unmodified_self_mark(state, &target)?;
    }
    trait_acceptance(state, raw, &target, "Battle")?;
    let threshold = number(raw, "chance")?;
    let accepted = threshold > roll
        && (!steam || resolver.contextless_modifier(state, &target, "tag_blocked")? <= 0.0);
    let buff = if accepted {
        if steam {
            resolver.require_unmodified_buff_duration(state, &target)?;
        }
        crate::buffs::append_rows(
            state,
            &target,
            vec![crate::skill_buffs::stat_buff_node(
                1,
                "",
                1.0,
                duration as i32,
                1,
                0,
                "",
            )],
        )?
        .into_iter()
        .next()
    } else {
        None
    };
    Ok(Applied {
        name: name.into(),
        target: key,
        cached_roll: roll,
        threshold,
        accepted,
        stress_before: None,
        stress_after: None,
        buff,
    })
}

fn finish_stress_heal(
    state: &mut BattleState,
    game: &GameData,
    target: &Actor,
    name: &str,
    amount: f32,
    mut result: Applied,
) -> Result<Applied, String> {
    let path = format!("{}/m_Stress", target.path);
    let before = state.properties.float(&target.document, &path)?;
    let after = if amount > 0.0 {
        crate::resolve::settle_stress_relief(state, game, target, before - amount,
            format_args!("{name}: stress relief reached zero (46b130)"))?
    } else {
        before
    };
    state.properties.set(
        &target.document,
        &path,
        Value::Float32 {
            bits: after.to_bits(),
            value: f64::from(after),
        },
    )?;
    result.stress_before = Some(before);
    result.stress_after = Some(after);
    // Linux d5d0af rebuilds the recipient even when the relief amount is0.
    crate::hp_reaction011::cleanup_actor(state,game,target)?;
    Ok(result)
}

pub(crate) fn settle_effect_refusal(
    state: &mut BattleState,
    game: &GameData,
    source: ActorKey,
) -> Result<Vec<Applied>, String> {
    let source = actor(state, source)?;
    let raw = game.effect_source("BarkStressHeal")?;
    if dd_data::combat::text(raw, "target")? != "target" || !flag(raw, "on_hit")? || !flag(raw, "on_miss")?
        || !flag(raw, "queue")? || raw.params.iter().any(|param|
            !["name", "target", "chance", "healstress", "on_hit", "on_miss", "queue"].contains(&param.name.as_str()))
    {
        return Err("无法预测: BarkStressHeal refusal effect definition differs".into());
    }
    let threshold = number(raw, "chance")?;
    let amount = number(raw, "healstress")?;
    let resolver = Resolver::new(game)?;
    let party = state.actors.clone();
    let mut applied = vec![];
    // 76ee2d expands self reactions to the other members of that party.
    // 77ebe4 draws from the provided generator in each queued callback.
    for target in party.iter().filter(|actor| actor.key.side == source.key.side && actor.key != source.key) {
        let roll = state.rng.draw("Battle", "BarkStressHeal refusal callback (Steam 77ebe4)", Call::Uniform)?
            .parse::<f32>()?;
        if crate::lifecycle::hero_is_dead(state, target)? {
            continue;
        }
        trait_acceptance(state, raw, target, "Battle")?;
        if threshold > roll {
            let relief = (resolver.stress_heal_factor_without_skill(state, &source, target)? * amount).round();
            applied.push(finish_stress_heal(state, game, target, "BarkStressHeal", relief, Applied {
                name: "BarkStressHeal".into(), target: target.key, cached_roll: roll, threshold, accepted: true,
                stress_before: None, stress_after: None, buff: None,
            })?);
        }
    }
    Ok(applied)
}

#[cfg(test)]
mod affliction_gate_tests {
    use super::*;
    use crate::capture004::Capture;
    use dd_rng_exact::{Minstd, trace::Recording};
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires retained original43 prestate and read-only data"]
    fn affliction_gate_keeps_provided_stream_zero_draw_and_strict_threshold_boundaries() {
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
        let before = capture
            .state
            .properties
            .coverage()
            .keys()
            .map(|name| (name.clone(), capture.state.properties.export(name).unwrap()))
            .collect::<Vec<_>>();
        let seeds = capture.state.rng.snapshot();
        let violations = dd_data::execution004::violations();
        for stream in ["Rules", "Battle"] {
            let mut expected = Minstd::from_state(seeds[stream]).unwrap();
            let sample = expected.uniform();
            for chance in [None, Some(0.0), Some(sample), Some(1.0)] {
                let text = format!(
                    "effect: .name \"boundary\" .virtue_blockable_chance 1 {}",
                    chance
                        .map(|v| format!(".affliction_blockable_chance {v:.10}"))
                        .unwrap_or_default()
                );
                let raw = dd_data::darkest::parse_str(&text).records.remove(0);
                let mut state = capture.state.clone();
                let mut search = state.clone();
                search.rng.set_recording(Recording::Search);
                let result = trait_acceptance(&mut state, &raw, hero, stream);
                assert_eq!(trait_acceptance(&mut search, &raw, hero, stream), result);
                assert_eq!(result.is_err(), chance == Some(1.0));
                if let Err(reason) = result {
                    assert!(reason.contains("triggered affliction effect block reaction"));
                }
                let mut next = seeds.clone();
                next.insert(stream.into(), expected.state());
                assert_eq!(state.rng.snapshot(), next);
                assert_eq!(search.rng.snapshot(), next);
                assert_eq!(state.rng.message_count(), 1);
                assert_eq!(search.rng.message_count(), 1);
                assert!(search.rng.records().is_empty());
                assert_eq!(state.rng.records().len(), 1);
                assert_eq!(state.rng.records()[0].stream, stream);
                assert!(
                    state.rng.records()[0]
                        .semantic
                        .contains("affliction block gate (4ab021)")
                );
                for (name, raw) in &before {
                    assert_eq!(&state.properties.export(name).unwrap(), raw);
                    assert_eq!(&search.properties.export(name).unwrap(), raw);
                }
            }
        }
        for value in ["-0.1", "1.1", "nan"] {
            let raw = dd_data::darkest::parse_str(&format!(
                "effect: .name \"invalid\" .affliction_blockable_chance {value}"
            ))
            .records
            .remove(0);
            let mut state = capture.state.clone();
            assert!(trait_acceptance(&mut state, &raw, hero, "Rules").is_err());
            assert_eq!(state.rng.snapshot(), seeds);
            assert_eq!(state.rng.message_count(), 0);
        }
        let raw = dd_data::darkest::parse_str("effect: .name \"default\"")
            .records
            .remove(0);
        for (affliction, virtue, reason) in [
            ("paranoid", "", "unaligned affliction"),
            ("unrecorded", "", "unaligned affliction"),
            ("depressed", "stalwart", "conflicting traits"),
        ] {
            let mut state = capture.state.clone();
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
            assert!(
                trait_acceptance(&mut state, &raw, hero, "Battle")
                    .unwrap_err()
                    .contains(reason)
            );
            assert_eq!(state.rng.snapshot(), seeds);
            assert_eq!(state.rng.message_count(), 0);
        }
        assert_eq!(capture.state.rng.snapshot(), seeds);
        for (name, raw) in before {
            assert_eq!(capture.state.properties.export(&name).unwrap(), raw);
        }
        assert_eq!(dd_data::execution004::violations(), violations);
    }
}

fn scripted_kill(
    state: &mut BattleState, game: &GameData, pending: &Pending,
    performer: &crate::battle_state::Actor, target: &crate::battle_state::Actor,
) -> Result<Applied, String> {
    let raw = game.effect_source(&pending.name)?;
    let valid_target = match dd_data::combat::text(raw, "target")? {
        "performer" => performer.key == target.key,
        "performer_group_other" => performer.key != target.key && performer.key.side == target.key.side,
        "target" => performer.key != target.key && performer.key.side != target.key.side
            && pending.name == "kill_target" && target.hero.is_some(),
        _ => false,
    };
    if !valid_target || performer.hero.is_some() || number(raw, "kill")? != 1.0 {
        return Err("无法预测: alternate scripted death effect".into());
    }
    let threshold = number(raw, "chance")?;
    let accepted = threshold > pending.roll;
    if accepted {
        // EffectApplyInternal writes zero for a Monster, broadcasts the death
        // event, then writes scripted attribution (4c6301–4c642e).
        if target.hero.is_none() {
            crate::monster_life::set_scripted_death_override(state, target.key);
        }
        let hp = if target.hero.is_none() { 0.0f32 } else { -1.0f32 };
        state.properties.set(&target.document, &format!("{}/current_hp", target.actor_path),
            Value::Float32 { bits: hp.to_bits(), value: f64::from(hp) })?;
        if target.hero.is_none() {
            crate::monster_life::dispatch_monster_death(state, target)?;
            crate::monster_life::damage(state, target.key, 14, false)?;
        }
        for (field, value) in [("damage_source_data", performer.key.guid), ("damage_source_type", 10), ("damage_type", 14)] {
            state.properties.set(&target.document, &format!("{}/{field}", target.actor_path), Value::Uint32(value))?;
        }
        // The death-entry callback (47e7d6–47e7dd) clears immobilization.
        state.set_immobilized(target.key, false)?;
        if target.hero.is_none() {
            crate::loot::start_monster_death(state, game, target);
            if !crate::monster_life::awaits_death_skill(state, target) {
                let resolver = Resolver::new(game)?;
                crate::dots::request_monster_death_wildfire(state, game, &resolver, target, 0)?;
            }
        }
    }
    Ok(Applied { name: pending.name.clone(), target: pending.target, cached_roll: pending.roll,
        threshold, accepted, stress_before: None, stress_after: None, buff: None })
}
