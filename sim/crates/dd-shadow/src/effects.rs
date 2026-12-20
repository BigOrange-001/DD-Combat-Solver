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
    /// Later members of an individually rolled native target group draw on application.
    pub individual_roll: bool,
    /// Effective chance captured once before a recipient's operation sequence.
    pub resolved_chance: Option<f32>,
    pub name: String,
    pub performer: ActorKey,
    pub target: ActorKey,
    pub roll: f32,
    pub critical: bool,
    pub critical_multiplier: Option<f32>,
}
impl Pending {
    pub(crate) fn base_chance(&self, raw: &Record) -> Result<f32, String> {
        if let Some(value) = self.resolved_chance { return Ok(value); }
        raw.param("chance").map(|_| number(raw, "chance")).transpose().map(|chance| chance.unwrap_or(1.0))
    }

    pub(crate) fn chance_in_context(
        &self, resolver: &Resolver<'_>, state: &BattleState, performer: &Actor, target: &Actor,
        skill: Option<&Skill>, raw: &Record,
    ) -> Result<f32, String> {
        if let Some(chance) = self.resolved_chance { return Ok(chance); }
        let base = self.base_chance(raw)?;
        match skill {
            Some(skill) => resolver.effect_chance(state, performer, target, skill, &self.name, base),
            None => resolver.effect_chance_without_skill(state, performer, target, &self.name, base),
        }
    }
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
    // Omitted scheduling flags use the original false defaults.
    let optional_capture_miss = name == "on_miss" && r.param("capture").is_some()
        && dd_data::combat::text(r, "name").ok() == Some("Burn Hero 1");
    if (optional_capture_miss || ["queue","apply_once","can_apply_on_death","can_apply_on_corpse"].contains(&name))
        && r.param(name).is_none()
    {
        return Ok(false);
    }
    match dd_data::combat::text(r, name)? {
        value if value.eq_ignore_ascii_case("true") || value == "1" => Ok(true),
        value if value.eq_ignore_ascii_case("false") || value == "0" => Ok(false),
        _ => Err(format!("无法预测: invalid effect flag {name}")),
    }
}

pub(crate) fn adjusted_roll(game: &GameData, raw: &Record, pending: &Pending) -> Result<f32, String> {
    let shifted = pending.critical && !(raw.param("crit_doesnt_apply_to_roll").is_some()
        && flag(raw, "crit_doesnt_apply_to_roll")?);
    Ok(pending.roll + if shifted { game.rules.effect_crit_roll_mod as f32 } else { 0.0 })
}

fn simple_cure(_skill: &Skill, raw: &Record) -> bool {
    ["cure", "cure_bleed", "cure_poison", "cure_burn", "clearDotStress"].iter().any(|key| raw.param(key).is_some())
        && raw.params.iter().all(|p| ["name","target","curio_result_type","chance","cure",
            "cure_bleed","cure_poison","cure_burn","clearDotStress","on_hit","on_miss","queue","apply_once",
            "crit_doesnt_apply_to_roll"].contains(&p.name.as_str()))
}

fn apply_simple_cure(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    performer: &Actor, target: &Actor, effect: &Record,
) -> Result<Applied, String> {
    let enabled = |key| -> Result<bool, String> {
        Ok(effect.param(key).is_some() && number(effect, key)? != 0.0)
    };
    let both = enabled("cure")?;
    let base = effect.param("chance").map(|_| number(effect, "chance")).transpose()?.unwrap_or(1.0);
    let (mut threshold, mut accepted) = cure_damage_dots(state, game, skill, p, performer, target, base,
        both || enabled("cure_poison")?, both || enabled("cure_bleed")?)?;
    let roll = adjusted_roll(game, effect, p)?;
    if enabled("cure_burn")? {
        let resolver = Resolver::new(game)?;
        let burn = (base + resolver.effect_modifier(state, performer, target, skill, "cure_burn_chance", "")?)
            + resolver.effect_modifier(state, target, performer, skill, "cure_burn_received_chance", "")?;
        threshold = burn;
        if burn > roll {
            crate::buffs::clear_burn(state, game, target)?;
            accepted = true;
        }
    }
    if enabled("clearDotStress")? && base > roll {
        crate::buffs::remove_matching(state, target, |row| Ok(
            row.at("stat_type")?.value()? == &Value::Uint32(34)
                && row.at("source")?.value()? == &Value::Uint32(1)
        ))?;
        accepted = true;
    }
    Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: p.roll,
        threshold, accepted, stress_before: None, stress_after: None, buff: None })
}

pub(crate) fn cure_poison_and_bleed(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    performer: &Actor, target: &Actor, base: f32,
) -> Result<(f32, bool), String> {
    cure_damage_dots(state, game, skill, p, performer, target, base, true, true)
}

fn cure_damage_dots(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    performer: &Actor, target: &Actor, base: f32, poison: bool, bleed: bool,
) -> Result<(f32, bool), String> {
    let resolver = Resolver::new(game)?;
    // Separate thresholds use the same TargetData roll. Removing a matching
    // row from either the saved or runtime Buff group consumes no new draw.
    let chance = |enabled: bool, given, received| -> Result<Option<f32>, String> {
        if !enabled { return Ok(None); }
        Ok(Some((base + resolver.effect_modifier(state, performer, target, skill, given, "")?)
            + resolver.effect_modifier(state, target, performer, skill, received, "")?))
    };
    let poison = chance(poison, "cure_poison_chance", "cure_poison_received_chance")?;
    let bleed = chance(bleed, "cure_bleed_chance", "cure_bleed_received_chance")?;
    let raw = game.effect_source(&p.name)?;
    let roll = adjusted_roll(game, raw, p)?;
    let remove_poison = poison.is_some_and(|value| value > roll);
    let remove_bleed = bleed.is_some_and(|value| value > roll);
    if remove_poison || remove_bleed {
        crate::buffs::remove_matching(state, target, |row| match row.at("stat_type")?.value()? {
            Value::Uint32(stat) => Ok(*stat == 4 && remove_poison || *stat == 5 && remove_bleed),
            _ => Err("无法预测: invalid cure Buff stat".into()),
        })?;
    }
    Ok((poison.into_iter().chain(bleed).reduce(f32::max).unwrap_or(base), remove_poison || remove_bleed))
}

// Linux edff30 deduplicates Effect pointers before immediate/queued dispatch.
fn disorienting_blast(skill: &Skill, performer: ActorKey, target: ActorKey) -> bool {
    let [shuffle, clear, stun] = skill.effects.as_slice() else { return false };
    if skill.target.multi || performer.side != Side::Heroes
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
            return Err(format!("无法预测: apply_with_result effect timing not aligned {}/{}",
                skill.id, effect.name));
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
        let target_scope = if game.overlay.config.effect_choices.get(&effect.name).map(String::as_str) == Some("performer")
            && effect.target == dd_data::combat::EffectTarget::Performer
        {
            "performer"
        } else {
            dd_data::combat::text(r, "target")?
        };
        let performer_effect = target_scope == "performer";
        let friendly_monster_group = performer.side == Side::Monsters && skill.target.friendly
            && target_scope == "performer_group_other";
        let global_light = target_scope == "global"
            && (r.param("torch_increase").is_some() || r.param("torch_decrease").is_some())
            && (!skill.target.multi || performer.side == Side::Monsters && effect.apply_once);
        let disorient = disorienting_blast(skill, performer, target);
        let clear_group = effect.name == "clear_corpses" && clears_corpse_group(skill, performer, target);
        if !performer_effect && !friendly_monster_group && !clear_group
            && !global_light
            && (target_scope != "target"
                || !(r.param("stun").is_some() || r.param("stress").is_some() || r.param("tag").is_some()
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
                    || simple_cure(skill, r)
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
            && (r.param("buff_ids").is_some() || instant || simple_cure(skill, r)
                || r.param("dotBurn").is_some()
                || r.param("torch_increase").is_some() || r.param("torch_decrease").is_some()
                || (r.param("combat_stat_buff").is_some()
                    && (r.param("attack_rating_add").is_some() || r.param("speed_rating_add").is_some())));
        let single_shuffle_once = disorient && r.param("shuffletarget").is_some() && target_scope == "target";
        let party_shuffle = performer.side == Side::Monsters && target.side == Side::Heroes
            && r.param("shuffleparty").is_some() && target_scope == "target";
        // Monster dispatch tracks effect identity across its result vector.
        // Support for individual effect operations is checked at application.
        let ordinary_once = performer.side == Side::Monsters
            && (performer_effect || target_scope == "target");
        if (effect.apply_once && !(global_light || single_performer_once || single_shuffle_once || summon_once || party_shuffle || ordinary_once))
            || (!instant && !effect.conditions.is_empty())
        {
            return Err(format!(
                "无法预测: effect {} once/condition expansion not implemented",
                effect.name
            ));
        }
        result.push(Pending {
            resolved_chance: None, individual_roll: false,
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

pub(crate) fn queued_party_buff(raw: &Record) -> Result<bool, String> {
    Ok(dd_data::combat::text(raw, "target")? == "performer_group"
        && (raw.param("combat_stat_buff").is_some() || raw.param("buff_ids").is_some())
        && flag(raw, "apply_once")? && flag(raw, "queue")?)
}
/// Preserve each original TargetData boundary. PostSkillSideEffects invokes
/// Actor_ApplySkillSideEffects once per result, and GetSkillEffects appends
/// that result's critical class effects before the next target is processed.
pub(crate) fn plan_vector_results(
    state:&BattleState,game:&GameData,skill:&Skill,performer:ActorKey,
    rolls:&[crate::action::EffectRoll],
) -> Result<Vec<Vec<Pending>>,String> {
    if state.steam_qualification.is_some() {
        let mut seen = std::collections::BTreeSet::new();
        let mut result = Vec::with_capacity(rolls.len());
        for roll in rolls {
            let Some(pending) = crate::effect_dispatch::ordinary(state, game, skill, performer, roll, &mut seen)?
                else { break };
            result.push(pending);
        }
        if result.len() == rolls.len() { return Ok(result); }
    }
    // The Eldritch condition belongs to the generated Buff. PostSkillSideEffects
    // dispatches its performer Effect once on the first on-hit TargetData.
    let conditional_once = crate::skill_buffs::conditional_group_once(game, skill)?;
    let grouped = conditional_once || skill
        .effects
        .iter()
        .map(|e| {
            game.effect_source(&e.name).and_then(|r| {
                let target=dd_data::combat::text(r,"target")?;
                Ok(["performer_group_other", "global"].contains(&target)
                    || skill.target.multi && e.apply_once && target == "performer"
                        && (r.param("buff_ids").is_some() || state.steam_qualification.is_some()
                            && r.param("combat_stat_buff").is_some() && flag(r, "queue")?)
                    || state.steam_qualification.is_some() && skill.target.multi && queued_party_buff(r)?)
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
    let controlled = state.input_context.steam_boss_rules
        && state.actors.iter().any(|actor| actor.key == performer && actor.hero.is_some());
    if performer.side != Side::Heroes && !controlled {
        return Err("无法预测: grouped Monster effects".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = vec![];
    for roll in rolls {
        let mut batch=vec![];
        for effect in &skill.effects {
            let r = game.effect_source(&effect.name)?;
            if (!effect.conditions.is_empty() && !conditional_once)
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
                "performer_group" if state.steam_qualification.is_some() && queued_party_buff(r)? =>
                    vec![roll.target],
                "performer_group_other" if state.steam_qualification.is_some() => vec![roll.target],
                "performer_group_other" => state
                    .actors
                    .iter()
                    .filter(|a| a.key.side == performer.side && a.key != performer)
                    .map(|a| a.key)
                    .collect::<Vec<_>>(),
                "global" => vec![performer],
                // One original Effect pointer is consumed on first eligible
                // TargetData, including a later failed cached chance test.
                "performer" if conditional_once || effect.apply_once && r.param("buff_ids").is_some()
                    || state.steam_qualification.is_some() && effect.apply_once
                        && r.param("combat_stat_buff").is_some() && flag(r, "queue")?
                    || state.steam_qualification.is_some() && effect.apply_once
                        && (r.param("torch_increase").is_some() || r.param("torch_decrease").is_some())
                        && flag(r, "queue")?
                    || state.input_context.boss_rules() && skill.tactical.continue_turn
                    || state.steam_qualification.is_some() && skill.target.friendly
                        && skill.target.ranks.is_empty() && roll.target == performer => vec![performer],
                // Illumination's immediate dodge debuff stays bound to the
                // hit target while its light effect is queued separately.
                "target" if r.param("unstealth").is_some() || r.param("unstun").is_some()
                    || r.param("daze").is_some() || r.param("undaze").is_some()
                    || r.param("immobilize").is_some() || r.param("unimmobilize").is_some()
                    || r.param("dotBurn").is_some() || r.param("controlled_burn_amount").is_some()
                    || (state.steam_qualification.is_some()
                        && (r.param("dotBleed").is_some() || r.param("dotPoison").is_some()))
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
                    resolved_chance: None, individual_roll: false,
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
/// Freeze one TargetData's active Buff list before executing any entries.
/// The result pass and ordinary pass collect separately.
pub(crate) fn skill_buff_entries(
    state: &BattleState, game: &GameData, skill: &Skill, performer: ActorKey,
    roll: &crate::action::EffectRoll, result_stage: bool, counter: bool,
) -> Result<Vec<Pending>, String> {
    if state.steam_qualification.is_none() { return Ok(Vec::new()); }
    let resolver = if counter { Resolver::for_riposte(game, performer)? } else { Resolver::new(game)? };
    let mut pending = Vec::new();
    for name in resolver.attack_buff_effects(
        state, performer, roll.target, skill, roll.critical, counter && !result_stage,
    )? {
        let raw = game.effect_source(&name)?;
        let early = !skill.target.friendly && raw.param("apply_with_result").is_some()
            && flag(raw, "apply_with_result")?;
        if early != result_stage || !flag(raw, if roll.hit { "on_hit" } else { "on_miss" })? {
            continue;
        }
        if raw.param("requires_kill_target").is_some() && flag(raw, "requires_kill_target")? {
            return Err(format!("无法预测: kill-sensitive skill Buff effect ({name})"));
        }
        pending.push(Pending {
            resolved_chance: None, individual_roll: false,
            name, performer, target: roll.target, roll: roll.roll, critical: roll.critical,
            critical_multiplier: roll.critical_multiplier,
        });
    }
    Ok(pending)
}

/// The separate controlled-action shortcut only handles immediate single
/// targets. Keep rejecting other combinations until that route has a FIFO.
pub(crate) fn plan_attack_buff_effects(
    state: &BattleState, game: &GameData, skill: &Skill, performer: ActorKey,
    target: ActorKey, result: &crate::combat_rolls::AttackResult,
) -> Result<Vec<Pending>, String> {
    let roll = crate::action::EffectRoll::attack(target, result);
    let pending = skill_buff_entries(state, game, skill, performer, &roll, false, false)?;
    for p in &pending {
        let raw = game.effect_source(&p.name)?;
        if dd_data::combat::text(raw, "target")? != "target" || flag(raw, "queue")? || flag(raw, "apply_once")? {
            return Err(format!("无法预测: alternate attack Buff effect dispatch ({})", p.name));
        }
    }
    Ok(pending)
}

fn actor(state: &BattleState, key: ActorKey) -> Result<Actor, String> {
    state
        .actors
        .iter()
        .find(|a| a.key == key)
        .cloned()
        .ok_or_else(|| "无法预测: queued effect actor absent".into())
}
///4aae10's independent trait gate, shared by direct/cached/instant effects.
/// The effect's result roll is separate from this provided-generator draw.
pub(crate) fn trait_acceptance(
    state: &mut BattleState,
    game: &GameData,
    raw: &Record,
    target: &Actor,
    stream: &str,
) -> Result<(), String> {
    if let Some(kind) = trait_block_gate(state, game, raw, target, stream)? {
        return Err(format!("无法预测: triggered {kind} effect block reaction"));
    }
    Ok(())
}

fn trait_block_gate(
    state: &mut BattleState,
    game: &GameData,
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
            && !crate::resolve::steam_affliction(state, game, affliction) {
            return Err("无法预测: queued effect on unaligned affliction".into());
        }
        ("affliction_blockable_chance", "affliction", "4ab021")
    } else {
        if virtue.is_empty() {
            return Ok(None);
        }
        if !crate::resolve::supports_virtue(state, game, virtue) && !state.input_context.boss_rules() {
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
        "on_hit", "on_miss", "apply_once", "queue", "can_apply_on_death", "can_apply_on_corpse",
        "has_description", "curio_result_type"];
    if raw.params.iter().any(|param| !allowed.contains(&param.name.as_str())) {
        return Err("无法预测: unaligned compound immobilization effect".into());
    }
    let enable = raw.param("immobilize").is_some() && number(raw, "immobilize")? > 0.0;
    let disable = raw.param("unimmobilize").is_some() && number(raw, "unimmobilize")? > 0.0;
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let threshold = pending.chance_in_context(&resolver, state, performer, target, skill, raw)?;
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
    state: &mut BattleState, game: &GameData, target: &Actor, r: &Record, roll: f32, threshold: f32,
) -> Result<(f32, bool), String> {
    let allowed = ["name", "target", "chance", "health_damage_blocks", "on_hit", "on_miss",
        "queue", "apply_once", "crit_doesnt_apply_to_roll", "apply_with_result", "has_description"];
    let charges = number(r, "health_damage_blocks")?;
    if state.steam_qualification.is_none()
        || !crate::effect_dispatch::actor_scope(dd_data::combat::text(r, "target")?)
        || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        || charges <= 0.0 || charges >= u32::MAX as f32 || charges.fract() != 0.0
    {
        return Err("无法预测: unaligned health damage block grant".into());
    }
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

pub(crate) fn apply_hero_party_effect(
    state: &mut BattleState, game: &GameData, skill: &Skill, pending: &Pending,
) -> Result<Vec<Applied>, String> {
    crate::effect_dispatch::dispatch(state, game, skill, pending, "Battle", true)
}
pub(crate) fn apply_with_stream(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    stream: &str,
) -> Result<Applied, String> {
    apply_internal(state, game, skill, p, stream, true, false)
}

/// The dispatcher has already selected this actor and checked the native
/// death permissions against the pre-operation snapshot of the party.
pub(crate) fn apply_selected(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    stream: &str, settle_torch_barks: bool,
) -> Result<Applied, String> {
    apply_internal(state, game, skill, p, stream, settle_torch_barks, true)
}

pub(crate) fn consume_duelist_dodge(
    state: &mut BattleState,
    resolver: &Resolver<'_>,
    defender: &Actor,
) -> Result<(), String> {
    // Remove the prefix before checking the Hero interface.
    // Test only the beginning of the ID, without a trailing '_'.
    let consumes = |row: &crate::native_tree::Node| {
        matches!(row.field("id"), Some(crate::native_schema::Value::String(id))
            if id.starts_with("DUELIST_TOUCHE_DODGE"))
    };
    let live = state.live_runtime_buffs.get(&defender.key).into_iter().flatten();
    if state.properties.buff_rows(defender)?.iter().chain(live).any(consumes)
        && !resolver.status(state, defender, "stunned")?
    {
        crate::buffs::remove_status(state, resolver.game, defender, |row| Ok(consumes(row)))?;
    }
    Ok(())
}

pub(crate) fn apply_in_battle_queue(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
) -> Result<Applied, String> {
    apply_internal(state, game, skill, p, "Battle", false, false)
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
                && game.monster_document_ref(&target.class)?.records_keyed("death_class").any(|record|dd_data::combat::text(record,"type").is_ok_and(|kind|kind=="corpse"))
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
    let threshold = p.chance_in_context(&resolver, state, performer, target, skill, raw)?;
    let roll = adjusted_roll(game, raw, p)?;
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
    let threshold = p.chance_in_context(&resolver, state, performer, target, Some(skill), raw)?;
    let roll = adjusted_roll(game, raw, p)?;
    let amount = match (raw.param("health_damage"), raw.param("health_damage_percent")) {
        (Some(_), None) => number(raw, "health_damage")?,
        (None, Some(_)) => {
            let fraction = number(raw, "health_damage_percent")?;
            if fraction <= 0.0 || threshold <= roll {
                0.0
            } else {
                fraction * resolver.maximum_hp(state, target, performer, skill)?
            }
        }
        _ => return Err("无法预测: compound fixed and percentage HP damage".into()),
    };
    let eligible = amount > 0.0 && threshold > roll;
    let mut accepted = false;
    if eligible {
        let field = |name| raw.param(name).map(|_| dd_data::combat::text(raw, name)).transpose();
        let damage_type = match field("damage_type")? {
            None => 14,
            Some("attack") => 4,
            Some("additionaleffect") => 18,
            Some(name) => return Err(format!("无法预测: authored HP damage kind {name}")),
        };
        let source_type = match field("damage_source_type")? {
            None => 10,
            Some("monster") => 5,
            Some("trinket") => 13,
            Some(name) => return Err(format!("无法预测: authored HP damage source {name}")),
        };
        let source_id = field("damage_source_data")?.map_or(0, dd_data::dson013::hash);
        if target.hero.is_some() {
            accepted = apply_direct_hero_damage(
                state, game, target, amount, damage_type, source_type, source_id,
                Some((performer, skill)), stream,
            )?;
        } else {
            let self_attack = state.steam_qualification.is_some() && target.key == performer.key
                && (damage_type, source_type) == (4, 5)
                && field("damage_source_data")? == Some(performer.class.as_str());
            if (state.steam_qualification.is_none() && target.key != performer.key)
                || !self_attack && (damage_type, source_type, source_id) != (14, 10, 0)
            {
                return Err("无法预测: alternate Monster direct HP damage".into());
            }
            // The native Monster receiver rounds the incoming modifier,
            // checks blocks, then writes the source even for zero damage.
            let damage = (amount * resolver.dot_damage_factor(state, target)?).round().max(0.0);
            if !crate::health_damage_block::consume(state, target, damage, damage_type)? {
                let before = state.hp(target.key)?;
                let after = before - damage;
                crate::monster_life::damage(state, target.key, damage_type, false)?;
                for (field, value) in [("damage_source_data", source_id), ("damage_source_type", source_type),
                    ("damage_type", damage_type)]
                {
                    state.properties.set(&target.document, &format!("{}/{field}", target.actor_path), Value::Uint32(value))?;
                }
                crate::shared_health::write_hp(state, target, after)?;
                if before > 0.0 && after <= 0.0 && !crate::monster_life::awaits_death_skill(state, target) {
                    if crate::shared_health::member(target) {
                        crate::monster_life::local_death_reactions(state, game, None, target)?;
                        crate::shared_health::defer_death(state, target.key);
                    } else {
                        crate::monster_life::begin_damage_death(state, game, Some(performer.key), target)?;
                        state.input_context.monster_effect_deaths.push(target.key);
                        crate::dots::request_monster_death_wildfire(state, game, &resolver, target, 0)?;
                    }
                }
                accepted = true;
            }
        }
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

/// The original target gates run after source/target swapping and before
/// the optional trait roll. Unknown names are discarded by the content loader.
fn steam_requirements(
    state: &BattleState, game: &GameData, target: &Actor, raw: &Record,
) -> Result<bool, String> {
    if raw.param("requires_burning_target").is_some() || raw.param("requires_not_burning_target").is_some() {
        let burning = Resolver::new(game)?.status(state, target, "burning")?;
        if !burning && raw.param("requires_burning_target").is_some() && flag(raw, "requires_burning_target")?
            || burning && raw.param("requires_not_burning_target").is_some() && flag(raw, "requires_not_burning_target")? {
            return Ok(false);
        }
    }
    if let Some(status) = raw.param("requires_status").and_then(|param| param.values.first()) {
        let resolver = Resolver::new(game)?;
        let present = match status.text.as_str() {
            "tagged" | "bleeding" | "poisoned" | "burning" | "stunned" | "dazed" =>
                resolver.status(state, target, &status.text)?,
            "transformed" => state.properties.value(&target.document, &format!("{}/current_mode_id", target.actor_path))? != &Value::Uint32(0),
            "afflicted" | "virtued" if target.hero.is_none() => false,
            "afflicted" | "virtued" => {
                let field = if status.text == "afflicted" { "affliction_type_id" } else { "virtue_type_id" };
                matches!(state.properties.value(&target.document, &format!("{}/{field}", target.path))?, Value::String(id) if !id.is_empty())
            }
            _ => true,
        };
        if !present { return Ok(false); }
    }
    let Some(source) = raw.param("requires_bsrc").and_then(|param| param.values.first())
        .and_then(|v| crate::steam_buff_registry::SOURCES.iter().position(|&name| name == v.text))
    else { return Ok(true) };
    let source = source as u32;
    let group = format!("{}/buff_group", target.actor_path);
    for id in state.properties.children(&target.document, &group)? {
        if state.properties.value(&target.document, &format!("{group}/{id}/source"))? == &Value::Uint32(source) {
            return Ok(true);
        }
    }
    if state.live_runtime_buffs.get(&target.key).is_some_and(|rows| rows.iter().any(|row| {
        row.at("source").and_then(|field| field.value()).is_ok_and(|value| *value == Value::Uint32(source))
    })) { return Ok(true); }
    if matches!(source, 3 | 4) && target.hero.is_some() {
        let field = if source == 3 { "affliction_type_id" } else { "virtue_type_id" };
        let Value::String(id) = state.properties.value(&target.document, &format!("{}/{field}", target.path))? else {
            return Err("Invalid current hero trait ID".into());
        };
        if id.is_empty() { return Ok(false); }
        let trait_def = dd_data::library::unique_json(&game.traits, id, "Steam active trait")?;
        return Ok(trait_def["buff_ids"].as_array().is_some_and(|rows| !rows.is_empty()));
    }
    if source == 9 && target.hero.is_some() {
        return Ok(state.hp(target.key)? == 0.0 && !target.definition.mechanics.deaths_door.is_empty());
    }
    if source == 6 || source == 7 {
        return Ok(crate::trinket_events::passive_equipment(state, target.key.guid)
            .is_some_and(|rows| rows.iter().any(|row| u32::from(row.source) == source)));
    }
    Ok(state.steam_qualification.as_ref().is_some_and(|bound| bound.fixed_buff_source(target, source)))
}

fn forced_resistance(
    state: &BattleState, game: &GameData, performer: &Actor, target: &Actor,
    skill: &Skill, pending: &Pending, raw: &Record,
) -> Result<Option<(f32, f32)>, String> {
    let Some(kind) = raw.param("force_resist_type").and_then(|param| param.values.first()) else { return Ok(None) };
    let outgoing = match kind.text.as_str() {
        "stun" => "stun_chance", "move" => "move_chance", "poison" => "poison_chance",
        "bleed" => "bleed_chance", "debuff" => "debuff_chance", "death_blow" => "deathblow_chance",
        "disease" | "trap" => "", _ => return Ok(None),
    };
    let resolver = Resolver::new(game)?;
    let chance = pending.chance_in_context(&resolver, state, performer, target, Some(skill), raw)?;
    let bonus = if outgoing.is_empty() { 0.0 } else { resolver.effect_modifier(state, performer, target, skill, outgoing, "")? };
    let threshold = (bonus + chance) - resolver.effect_resistance(state, performer, target, skill, &kind.text)?;
    Ok(Some((adjusted_roll(game, raw, pending)?, threshold)))
}


/// Apply a death reaction invoked without a skill.
pub(crate) fn apply_death_reaction(
    state: &mut BattleState, game: &GameData, name: &str, source: ActorKey, target: ActorKey,
) -> Result<Vec<Applied>, String> {
    let raw = game.effect_source(name)?;
    let scope = dd_data::combat::text(raw, "target")?;
    let roll = state.rng.draw("Rules", format_args!("{name}: monster death reaction"), Call::Uniform)?
        .parse::<f32>()?;
    let allowed = ["name", "target", "chance", "clear_rank_target", "on_hit", "on_miss", "curio_result_type",
        "can_apply_on_death", "can_apply_on_corpse", "has_description"];
    if raw.param("clear_rank_target").is_none()
        || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
    {
        return Err(format!("无法预测: contextless monster death effect {name}"));
    }
    let mut recipients = Vec::new();
    if dd_data::combat::steam_random_effect_target(scope) {
        recipients.extend(crate::effect_dispatch::random_target(state, game, raw, scope, source, target)?);
    } else if matches!(scope, "target" | "performer" | "global")
        || crate::effect_dispatch::party_scope(scope) || dd_data::combat::steam_adjacent_target(scope)
    {
        crate::effect_dispatch::for_each_recipient(state, scope, source, target, |key| recipients.push(key));
    } else {
        return Err(format!("无法预测: monster death effect target {scope}"));
    }
    let threshold = number(raw, "chance")?;
    let mut applied = Vec::new();
    for key in recipients {
        let recipient = actor(state, key)?;
        if !target_eligible(state, game, &recipient, raw)? {
            continue;
        }
        trait_acceptance(state, game, raw, &recipient, "Rules")?;
        let accepted = threshold > roll;
        if accepted {
            crate::support_effect::clear_rank_targets(state, key, dd_data::combat::text(raw, "clear_rank_target")?)?;
        }
        applied.push(Applied { name: name.into(), target: key, cached_roll: roll, threshold,
            accepted, stress_before: None, stress_after: None, buff: None });
    }
    Ok(applied)
}

fn apply_internal(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    stream: &str, settle_torch_barks: bool, selected_recipient: bool,
) -> Result<Applied, String> {
    let r = game.effect_source(&p.name)?;
    let skipped = |p: &Pending| -> Result<Applied, String> {
        Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold: if r.param("chance").is_some() { number(r, "chance")? } else { 1.0 },
            accepted: false, stress_before: None, stress_after: None, buff: None })
    };
    let selected;
    let p = if !selected_recipient && state.steam_qualification.is_some() && let Ok(scope) = dd_data::combat::text(r, "target")
        && dd_data::combat::steam_random_effect_target(scope)
    {
        let Some(target) = crate::effect_dispatch::random_target(state, game, r, scope, p.performer, p.target)?
            else { return skipped(p); };
        selected = Pending { target, ..p.clone() };
        &selected
    } else { p };
    let mut performer = actor(state, p.performer)?;
    let mut target = actor(state, p.target)?;
    if !selected_recipient && !target_eligible(state, game, &target, r)? {
        return skipped(p);
    }
    let independent;
    let p = if p.individual_roll {
        let roll = state.rng.draw(stream, format_args!("{} separate recipient effect roll", p.name), Call::Uniform)?
            .parse::<f32>().map_err(|error| error.to_string())?;
        independent = Pending { roll, individual_roll: false, ..p.clone() };
        &independent
    } else { p };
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
        if !game.overlay.steam_28385 && (r.param("guard").is_none() || number(r,"guard")?!=1.0 || p.critical
            || !skill.target.friendly || skill.target.multi || skill.target.random
            || performer.key.side != target.key.side || performer.key==target.key || !living) {
            return Err("无法预测: swapped guard outside ordinary living noncritical context".into());
        }
        std::mem::swap(&mut performer,&mut target);
        swapped=Pending{performer:performer.key,target:target.key,..p.clone()};
        &swapped
    } else {p};
    apply_recipient(state, game, skill, p, stream, settle_torch_barks, r, performer, target)
}

fn apply_recipient(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending, stream: &str,
    settle_torch_barks: bool, r: &Record, performer: Actor, target: Actor,
) -> Result<Applied, String> {
    if game.overlay.steam_28385 && ["requires_status", "requires_bsrc", "requires_burning_target", "requires_not_burning_target"]
        .iter().any(|field| r.param(field).is_some()) && !steam_requirements(state, game, &target, r)? {
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold: 0.0, accepted: false, stress_before: None, stress_after: None, buff: None });
    }
    // Native4aae10 performs4ab041 before dispatching ANY operation. In
    // particular direct force-move and global-light effects must not bypass
    // this independent provided-generator sample on a virtuous Hero.
    // Actual T4 ordinal23 (push) and24 (light) prove the zero-chance draw.
    if let Some(kind) = trait_block_gate(state, game, r, &target, stream)? {
        let ordinary_steam_reaction = game.overlay.steam_28385 && state.steam_qualification.is_some()
            && stream == "Battle";
        if !ordinary_steam_reaction {
            return Err(format!("无法预测: triggered {kind} effect block reaction"));
        }
        if crate::trait_turns::blocks_skill_effect(state, game, &target)? {
            return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
                threshold: number(r, "chance")?, accepted: false,
                stress_before: None, stress_after: None, buff: None });
        }
    }
    let resolved;
    let p = if state.steam_qualification.is_some() && p.resolved_chance.is_none() {
        let chance = p.chance_in_context(&Resolver::new(game)?, state, &performer, &target, Some(skill), r)?;
        resolved = Pending { resolved_chance: Some(chance), ..p.clone() };
        &resolved
    } else { p };
    let forced_gate = if game.overlay.steam_28385 {
        forced_resistance(state, game, &performer, &target, skill, p, r)?
    } else { None };
    let forced;
    let p = if let Some((roll, threshold)) = forced_gate {
        if roll > threshold {
            return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll, threshold,
                accepted: false, stress_before: None, stress_after: None, buff: None });
        }
        // Also clear a separate AddQuirk resistance flag. Keep
        // this distinct from the sentinel and from an unknown selector.
        forced = Pending { roll: f32::MIN, ..p.clone() };
        &forced
    } else { p };
    let operations;
    let r = if game.overlay.steam_28385 && r.params.iter().any(|param| dd_data::combat::steam_effect_gate(&param.name) || param.name == "swap_source_and_target") {
        operations = dd_data::combat::steam_effect_operations(r);
        &operations
    } else { r };
    // Only the interactive planner can omit an unmodeled operation. Work on a
    // copy after eligibility/trait draws so a half-applied effect cannot leak
    // HP, Buff GUIDs or a guessed RNG draw into the remaining effect queue.
    if game.overlay.estimate_unmodeled {
        let mut candidate = state.clone();
        match apply_operation(&mut candidate, game, skill, p, stream, settle_torch_barks, r,
            forced_gate.is_some(), performer, target) {
            Ok(applied) => {
                *state = candidate;
                return Ok(applied);
            }
            Err(reason) if unmodeled_operation(&reason) => {
                state.input_context.note_assumption(format!(
                    "{} / {} 暂按无额外作用推演（{}）", skill.id, p.name,
                    reason.trim_start_matches("无法预测: ")));
                return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
                    threshold: r.param("chance").and_then(|_| number(r, "chance").ok()).unwrap_or(1.0),
                    accepted: false, stress_before: None, stress_after: None, buff: None });
            }
            Err(reason) => return Err(reason),
        }
    }
    apply_operation(state, game, skill, p, stream, settle_torch_barks, r,
        forced_gate.is_some(), performer, target)
}

fn unmodeled_operation(reason: &str) -> bool {
    let text = reason.to_ascii_lowercase();
    ["not implemented", "unimplemented", "unsupported", "unaligned", "not aligned", "not modeled",
     "outside", "nonordinary", "alternate", "compound", "additional operations",
     "尚未覆盖", "尚未接入"].iter().any(|part| text.contains(part))
}

fn apply_operation(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending, stream: &str,
    settle_torch_barks: bool, r: &Record, forced_passed: bool, performer: Actor, target: Actor,
) -> Result<Applied, String> {
    // The same enemy rank mask both filters the original reference and
    // clears the resolved recipient's marks. This happens after swapping
    // source/target and before named Buffs. Push/pull own their clear step.
    let mut rank_payload;
    let r = if state.steam_qualification.is_some() && r.param("clear_rank_target").is_some()
        && dd_data::combat::text(r, "target")? == "target_enemy_rank"
        && r.param("buff_ids").is_some() && r.param("push").is_none() && r.param("pull").is_none()
    {
        if p.base_chance(r)? > adjusted_roll(game, r, p)? {
            crate::support_effect::clear_rank_targets(state, target.key, dd_data::combat::text(r, "clear_rank_target")?)?;
        }
        rank_payload = r.clone();
        rank_payload.params.retain(|param| param.name != "clear_rank_target");
        &rank_payload
    } else { r };
    if game.overlay.steam_28385 && let Some(parts) = dd_data::combat::steam_status_operations(r)?
        .or(if state.steam_qualification.is_some() && state.route_loot.is_some() {
            dd_data::combat::steam_health_operations(r)?
        } else { None }) {
        let mut result = Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold: r.param("chance").map(|_| number(r, "chance")).transpose()?.unwrap_or(1.0),
            accepted: false, stress_before: None, stress_after: None, buff: None };
        for part in parts {
            let outcome = apply_operation(state, game, skill, p, stream, settle_torch_barks,
                &part, forced_passed, performer.clone(), target.clone())?;
            result.accepted |= outcome.accepted;
            result.threshold = outcome.threshold;
            if result.stress_before.is_none() { result.stress_before = outcome.stress_before; }
            if outcome.stress_after.is_some() { result.stress_after = outcome.stress_after; }
            if outcome.buff.is_some() { result.buff = outcome.buff; }
        }
        return Ok(result);
    }
    if state.steam_qualification.is_some() && dd_data::combat::steam_recovery_operation(r) {
        return crate::disease_effect::recovery_effect(state, game, &target, p, r);
    }
    if p.name == "red seed attack heal" && state.input_context.boss_rules()
        && !skill.tactical.boss.damage_heal.is_empty()
        && r.params.iter().all(|param| ["name", "target", "chance", "on_hit", "on_miss",
            "queue", "can_apply_on_death"].contains(&param.name.as_str()))
    {
        // The empty effect is presentation only. ApplyHit and native phase
        // 35 account for the skill's authored damage-to-healing mechanic.
        let threshold = p.base_chance(r)?;
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold, accepted: threshold > p.roll, stress_before: None, stress_after: None, buff: None });
    }
    if p.name == "Tongue Hit" && state.input_context.boss_rules()
        && r.params.iter().all(|param| ["name", "target", "chance", "on_hit", "on_miss",
            "can_apply_on_death"].contains(&param.name.as_str()))
    {
        let threshold = p.base_chance(r)?;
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
        let threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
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
    if state.steam_qualification.is_some() && r.param("gain_loot").is_some() {
        let envelope = ["name", "target", "chance", "on_hit", "on_miss", "queue", "apply_once",
            "can_apply_on_death", "can_apply_on_corpse", "crit_doesnt_apply_to_roll", "gain_loot"];
        if r.params.iter().any(|param| !envelope.contains(&param.name.as_str())) {
            return Err("无法预测: gain_loot has additional operations".into());
        }
        let table = dd_data::combat::text(r, "gain_loot")?;
        let roll = adjusted_roll(game, r, p)?;
        let threshold = p.base_chance(r)?;
        let accepted = state.context.phase != 0 && !table.is_empty() && threshold > roll;
        if accepted {
            crate::loot::append_battle_codes(&mut state.properties, vec![table.to_owned()])?;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll, threshold,
            accepted, stress_before: None, stress_after: None, buff: None });
    }
    if state.steam_qualification.is_some()
        && (r.param("health_damage").is_some() || r.param("health_damage_percent").is_some())
    {
        let allowed = ["name", "target", "chance", "health_damage", "health_damage_percent", "damage_type",
            "damage_source_type", "damage_source_data", "on_hit", "on_miss", "queue", "apply_once",
            "can_apply_on_death", "can_apply_on_corpse", "crit_doesnt_apply_to_roll",
            "has_description", "curio_result_type"];
        if r.params.iter().any(|param| !allowed.contains(&param.name.as_str())) {
            return Err("无法预测: authored HP damage has additional operations".into());
        }
        if r.param("health_damage").is_some() && r.param("health_damage_percent").is_some() {
            // The two independently authored amounts use the same chance.
            // Flat damage is applied first; the second handler reads max HP
            // after the flat hit and its ordinary damage callbacks.
            let mut flat = r.clone();
            flat.params.retain(|param| param.name != "health_damage_percent");
            let mut percent = r.clone();
            percent.params.retain(|param| param.name != "health_damage");
            let mut applied = apply_health_damage(state, game, skill, p, &flat, &performer, &target, stream)?;
            let second = apply_health_damage(state, game, skill, p, &percent, &performer, &target, stream)?;
            applied.accepted |= second.accepted;
            return Ok(applied);
        }
        return apply_health_damage(state, game, skill, p, r, &performer, &target, stream);
    }
    if r.param("dotHpHeal").is_some() {
        return crate::restoration011::attach_record(state,game,skill,p,&performer,&target,r);
    }
    if ["guard","clearguarding","clearguarded"].iter().any(|k|r.param(k).is_some()){
        return crate::guarding::apply(state,game,skill,p,&performer,&target,r);
    }
    if r.param("set_mode").is_some() {
        return crate::mode_effect::apply(state, game, p, &performer, &target, skill);
    }
    if r.param("initiative_change").is_some() && r.param("bonus_action_next_turn").is_some()
        && flag(r, "bonus_action_next_turn")? && number(r, "initiative_change")? > 0.0 {
        let allowed = ["name", "target", "chance", "initiative_change", "bonus_action_next_turn",
            "on_hit", "on_miss", "queue", "requires_kill_target", "apply_once", "has_description",
            "curio_result_type", "buff_source_type", "crit_doesnt_apply_to_roll"];
        let change = number(r, "initiative_change")?;
        if state.steam_qualification.is_none() || !change.is_finite() || change.fract() != 0.0
            || change >= i32::MAX as f32
            || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        {
            return Err("无法预测: unsupported immediate initiative effect".into());
        }
        let threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
        let accepted = threshold > roll;
        if accepted {
            crate::initiative::insert_next_turns(state, &target, change as u32)?;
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
        let threshold = p.base_chance(r)?;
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
        let threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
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
            let named = crate::named_buffs::apply_in_context(state, game, Some(skill), p, &performer, &target, r)?;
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
        let mut threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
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
        if r.param("undaze").is_some() && number(r, "undaze")? > 0.0 && p.base_chance(r)? >= roll {
            // 4c5aba tests the base threshold, even if the grant was resisted.
            crate::daze::clear(state, &target)?;
            accepted = true;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("health_damage_blocks").is_some() && state.steam_qualification.is_some() {
        let roll = adjusted_roll(game, r, p)?;
        let (threshold, accepted) = apply_health_damage_blocks(state, game, &target, r, roll, p.base_chance(r)?)?;
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("stealth").is_some()
        && (state.input_context.boss_rules() || state.steam_qualification.is_some())
    {
        let allowed = ["name", "target", "chance", "curio_result_type", "stealth", "on_hit", "on_miss",
            "queue", "apply_once", "duration", "buff_duration_type", "can_apply_on_death", "has_description"];
        let scope = dd_data::combat::text(r, "target")?;
        let steam_party = state.steam_qualification.is_some() && performer.key.side == target.key.side
            && (scope == "performer_group" || scope == "performer_group_other" && performer.key != target.key);
        if !(matches!(scope, "performer" | "target") || steam_party)
            || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
            || number(r, "stealth")? != 1.0
        {
            return Err("无法预测: nonordinary stealth effect".into());
        }
        let threshold = p.base_chance(r)?;
        let base = number(r, "duration")?;
        if base < 1.0 || base.fract() != 0.0 || base >= i32::MAX as f32 {
            return Err("无法预测: invalid self stealth duration".into());
        }
        let roll = adjusted_roll(game, r, p)?;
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
        && state.route_loot.is_some() && r.param("heal_percent").is_some()
    {
        return crate::feed_effects::heal(state, game, skill, p, &performer, &target, r, stream);
    }
    if simple_cure(skill, r) {
        return apply_simple_cure(state, game, skill, p, &performer, &target, r);
    }
    if (state.steam_qualification.is_some() || state.input_context.stop_at_settlement)
        && r.param("clear_debuff").is_some() && r.params.iter().all(|param| matches!(param.name.as_str(),
            "name" | "target" | "chance" | "curio_result_type" | "clear_debuff" | "on_hit" | "on_miss"
            | "queue" | "apply_once" | "can_apply_on_death" | "can_apply_on_corpse" | "has_description"))
    {
        let threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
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
        let threshold = p.base_chance(r)?;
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
    if r.param("kill").is_some() && state.steam_qualification.is_some()
        && performer.hero.is_some() && performer.key.side != target.key.side
    {
        return scripted_kill(state, game, p, &performer, &target);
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
        let threshold = p.base_chance(r)?;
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
        return crate::stress_effect::apply_horror_record(state, game, Some(skill), p, &performer, &target, r);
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
        let threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
        // The native 4c7402 gate uses the cached opportunity. Its 4ccfc0
        // predicate matches source 14 independently of Buff type or owner.
        let accepted = threshold > roll && crate::buffs::remove_status(state, game, &target,
            |row| Ok(row.at("source")?.value()? == &Value::Uint32(14)))?;
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if state.steam_qualification.is_some() && r.param("buff_type").is_some() && r.param("buff_amount").is_some() {
        return crate::stat_effect::steam_typed_buff(state, game, skill, p, &performer, &target, r);
    }
    if state.steam_qualification.is_some()
        && r.param("initiative_change").is_some() && number(r, "initiative_change")? > 0.0
    {
        let allowed = ["name", "target", "chance", "initiative_change", "on_hit", "on_miss", "queue",
            "apply_once", "has_description", "curio_result_type", "duration", "buff_source_type",
            "bonus_action_next_turn", "crit_doesnt_apply_to_roll", "requires_kill_target"];
        let change = number(r, "initiative_change")?;
        if !change.is_finite() || change.fract() != 0.0 || change > u32::MAX as f32
            || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        {
            return Err("无法预测: alternate positive initiative change".into());
        }
        let threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
        let accepted = threshold > roll;
        if accepted {
            crate::initiative::add_effect_turns(state, game, &target, change as u32)?;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if (state.input_context.boss_rules() || state.steam_qualification.is_some())
        && r.param("initiative_change").is_some() && number(r, "initiative_change")? < 0.0
    {
        let allowed = ["name", "target", "chance", "initiative_change", "on_hit", "on_miss", "queue",
            "apply_once", "has_description", "bonus_action_next_turn", "crit_doesnt_apply_to_roll"];
        let change = number(r, "initiative_change")?;
        let scope = dd_data::combat::text(r, "target")?;
        let monster_self = state.input_context.boss_rules()
            && performer.key == target.key && performer.hero.is_none()
            && scope == "performer" && flag(r, "queue")?;
        let hero_ally = state.steam_qualification.is_some()
            && performer.hero.is_some() && target.hero.is_some()
            && performer.key.side == target.key.side && performer.key != target.key
            && matches!(scope, "performer_group_other" | "performer_group" | "target")
            && state.current_actor()?.key != target.key;
        let steam_target = state.steam_qualification.is_some() && state.current_actor()?.key != target.key;
        if !(monster_self || hero_ally || steam_target) || !change.is_finite() || change > -1.0
            || change <= i32::MIN as f32 || change.fract() != 0.0
            || r.params.iter().any(|param| !allowed.contains(&param.name.as_str()))
        {
            return Err("无法预测: alternate queued initiative change".into());
        }
        let threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
        let accepted = threshold > roll;
        if accepted {
            crate::initiative::remove_turns(state, target.key, (-change) as u32)?;
        }
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("summon_monsters").is_some() && (state.input_context.boss_rules()
        || state.steam_qualification.is_some() && performer.key.side == Side::Heroes
        || state.steam_qualification.is_some() && performer.definition.mechanics.family == "shambler"
        || crate::reinforcements::ectoplasm_summon(state, &performer, skill)
        || crate::reinforcements::corpse_bonus_summon(state, game, &performer, skill)?
        || crate::reinforcements::collector_call(state, &performer, skill))
    {
        return crate::reinforcements::skill_summon(state, game, skill, p);
    }
    let steam_hero_replacement = state.steam_qualification.is_some() && performer.hero.is_some()
        && performer.key.side == Side::Heroes && target.hero.is_none() && target.key.side == Side::Monsters;
    if (state.input_context.boss_rules() || steam_hero_replacement)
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
        return crate::support_effect::apply_record(state, game, skill, p, &performer, &target, settle_torch_barks, r);
    }
    if r.param("tag").is_some() && (p.name=="Mark Self"
        || state.steam_qualification.is_some() && performer.key==target.key
        && target.hero.is_some() && r.param("combat_stat_buff").is_some()) {
        return crate::support_effect::skill_mark_self(state,game,skill,p,&performer,&target);
    }
    if (state.steam_qualification.is_some() || p.name=="Clear Marked Target") && r.param("untag").is_some() {
        return crate::support_effect::clear_mark_target(state,game,p,&performer,&target,r);
    }
    let hero_result_rank_clear = state.steam_qualification.is_some() && performer.hero.is_some()
        && r.param("clear_rank_target").is_some() && r.param("apply_with_result").is_some()
        && flag(r, "apply_with_result")?;
    if (state.input_context.boss_rules() || hero_result_rank_clear)
        && (r.param("performer_rank_target").is_some() || r.param("clear_rank_target").is_some())
    {
        return crate::support_effect::rank_target(state, game, p, &performer, &target);
    }
    if target.hero.is_none() && target.key.side == Side::Monsters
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
            threshold: p.base_chance(r)?,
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
        return crate::stat_effect::positive_stats(state,game,skill,p,&performer,&target,r);
    }
    if (state.input_context.boss_rules() || state.steam_qualification.is_some())
        && target.key == performer.key && target.hero.is_none() && r.param("combat_stat_buff").is_some()
        && dd_data::combat::text(r, "curio_result_type").ok() == Some("negative") {
        return crate::stat_effect::apply_record(state, game, skill, p, &performer, &target, r);
    }
    if target.key.side == Side::Monsters
        && (target.key == performer.key || state.input_context.boss_rules()
            && performer.key.side == Side::Monsters)
        && r.param("buff_ids").is_some()
    {
        if state.hp(target.key)? <= 0.0 {
            return Err("无法预测: self named Monster Buff after death".into());
        }
        return crate::named_buffs::apply_in_context(state, game, Some(skill), p, &performer, &target, r);
    }
    let steam_monster_status = state.steam_qualification.is_some()
        && target.key.side == Side::Monsters && target.hero.is_none()
        && (r.param("tag").is_some() || r.param("kill_enemy_types").is_some() || r.param("riposte").is_some()
            || target.key == performer.key && state.hp(target.key)? > 0.0
                && (r.param("dotPoison").is_some() || r.param("dotBleed").is_some()));
    let monster_status = steam_monster_status || performer.key.side == Side::Heroes
        && target.key.side == Side::Monsters
        && (r.param("tag").is_some() || r.param("dotBleed").is_some() || r.param("dotPoison").is_some() || r.param("stun").is_some()
            || r.param("buff_ids").is_some() || r.param("combat_stat_buff").is_some()
            || dd_data::combat::text(r,"buff_type").is_ok_and(|kind|kind=="crit_received_chance"));
    let controlled_relief = state.input_context.steam_boss_rules && target.key.side == Side::Monsters
        && performer.key.side == target.key.side && performer.hero.is_some()
        && r.param("healstress").is_some();
    if controlled_relief && target.hero.is_none() {
        // A charmed Hero may choose a native Monster for a friendly skill.
        // Its cached stress-relief effect has no recipient stress handler.
        return Ok(Applied { name: p.name.clone(), target: p.target, cached_roll: p.roll,
            threshold: p.base_chance(r)?, accepted: false, stress_before: None,
            stress_after: None, buff: None });
    }
    if !monster_status && ((!controlled_relief && target.key.side != Side::Heroes)
        || crate::lifecycle::hero_is_dead(state, &target)?) {
        return Err("无法预测: queued effect death/corpse/non-Hero context not implemented".into());
    }
    if r.param("steal_buff_stat_type").is_some() {
        return crate::feed_effects::empty_blight_transfer(state, game, p, &performer, &target);
    }
    if r.param("disease").is_some() {
        return crate::disease_effect::apply_record(state, game, skill, p, &performer, &target, r, forced_passed);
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
            threshold: p.base_chance(r)?,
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
                    || crate::stat_effect::steam_hero_positive_stats(state, &performer, &target, r)?)
                    && r.param("curio_result_type").is_none()) {
            return crate::stat_effect::positive_stats(state,game,skill,p,&performer,&target,r);
        }
        return crate::stat_effect::apply_record(state, game, skill, p, &performer, &target, r);
    }
    if r.param("buff_type").is_some() {
        if dd_data::combat::text(r,"buff_type")?=="crit_received_chance" {
            return crate::stat_effect::received_critical(state,game,skill,p,&performer,&target);
        }
        return crate::stat_effect::received_healing(state, game, skill, p, &performer, &target);
    }
    if r.param("buff_ids").is_some() {
        return crate::named_buffs::apply_in_context(state, game, Some(skill), p, &performer, &target, r);
    }
    if state.steam_qualification.is_some() && r.param("kill_enemy_types").is_some() {
        let filter = r.param("kill_enemy_types").ok_or("empty enemy-type filter")?;
        let threshold = p.base_chance(r)?;
        let roll = adjusted_roll(game, r, p)?;
        let accepted = target.hero.is_none() && threshold > roll && state.hp(target.key)? > 0.0
            && filter.values.iter().any(|kind| target.definition.mechanics.enemy_types.contains(&kind.text));
        if accepted {
            state.set_immobilized(target.key, false)?;
            state.properties.set(&target.document, &format!("{}/current_hp", target.actor_path),
                Value::Float32 { bits: (-1.0f32).to_bits(), value: -1.0 })?;
            state.input_context.monster_effect_deaths.push(target.key);
        }
        return Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: roll,
            threshold, accepted, stress_before: None, stress_after: None, buff: None });
    }
    if r.param("tag").is_some() || r.param("stun").is_some() || r.param("dotPoison").is_some()
        || r.param("dotShuffle").is_some()
    {
        return crate::status_effect::apply_record(state, game, skill, p, &performer, &target, r);
    }
    if r.param("stress").is_some() {
        if state.steam_qualification.is_some() && target.hero.is_none() && stream == "Rules" {
            let threshold = p.base_chance(r)?;
            return Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: p.roll,
                threshold, accepted: false, stress_before: None, stress_after: None, buff: None });
        }
        return crate::stress_effect::apply_record(state, game, Some(skill), p, &performer, &target, r, None);
    }
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "dotBleed",
        "dot_irresistible",
        "duration",
        "healstress",
        "has_description",
        "on_hit",
        "on_miss",
        "queue",
        "can_apply_on_death",
        "can_apply_on_corpse",
        "apply_once",
        "crit_doesnt_apply_to_roll",
    ];
    // The Hero attack dispatcher already tests this predicate against the
    // original TargetData before the self relief is appended to the FIFO.
    let kill_relief = r.param("healstress").is_some()
        && hero_attack_self_effect(state, Some(skill), &performer, &target, r)?;
    if r.params.iter().any(|v| !allowed.contains(&v.name.as_str())
        && !(v.name == "buff_duration_type" && r.param("dotBleed").is_some() && state.steam_qualification.is_some())
        && !(kill_relief && v.name == "requires_kill_target"))
        || r.param("dotBleed").is_some() == r.param("healstress").is_some()
    {
        return Err(format!(
            "无法预测: effect {} operation is not implemented",
            p.name
        ));
    }
    let resolver = Resolver::new(game)?;
    let mut threshold = p.base_chance(r)?;
    // 4b10a1 adds the original critical bonus to the roll, not to chance.
    let roll = adjusted_roll(game, r, p)?;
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
            threshold = p.chance_in_context(&resolver, state, &performer, &target, Some(skill), r)?;
        }
        // Steam 4c5c36: performer bleed chance + effect chance - resistance >= roll.
        let resistance = if steam && r.param("dot_irresistible").is_some() && flag(r, "dot_irresistible")? {
            0.0
        } else { resolver.bleed_resistance(state, &performer, &target, skill)? };
        threshold = (resolver.effect_modifier(state, &performer, &target, skill, "bleed_chance", "")? + threshold) - resistance;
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
            if !amount.is_finite() || !duration.is_finite() || (!steam && duration < 0.0)
                || duration >= i32::MAX as f32 {
                return Err("无法预测: DOT duration out of range".into());
            }
            if (amount > 0.0 || steam && amount < 0.0) && duration > 0.0 {
                result.buff = Some(crate::buffs::hp_dot_record(
                    state,
                    &performer,
                    &target,
                    amount,
                    duration as i32,
                    5,
                    r,
                )?);
            }
        }
        return Ok(result);
    }
    // Check the positive amount before calling the stress receiver.
    let raw = number(r, "healstress")?;
    if state.steam_qualification.is_some() && raw <= 0.0 { return Ok(result); }
    // Stress relief uses a strict > (4adc97), unlike DOT's >=.
    result.accepted = threshold > roll;
    if !result.accepted {
        return Ok(result);
    }
    // 46b0c1 imports roundf (c4af90), distinct from HP healing's ceilf.
    let amount = (resolver.stress_heal_factor(state, &performer, &target, skill)? * raw).round();
    finish_stress_heal(state, game, &target, &p.name, amount, result)
}

pub(crate) fn hero_attack_self_effect(
    state: &BattleState, skill: Option<&Skill>, performer: &Actor, target: &Actor, raw: &Record,
) -> Result<bool, String> {
    Ok(state.steam_qualification.is_some() && performer.key.side == Side::Heroes
        && performer.hero.is_some() && performer.key == target.key
        && skill.is_some_and(|skill| !skill.target.friendly)
        && dd_data::combat::text(raw, "target")? == "performer")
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
        "HealStressVirtued" => (if steam { None } else { Some("stalwart") }, "无法预测: self stress relief callback outside aligned Stalwart effect"),
        "HealStressVirtuedParty" if steam => (None, "无法预测: virtue party stress relief callback outside aligned context"),
        crate::trinket_events::MILLER_KILL_HEAL if steam =>
            (None, "无法预测: Miller Pipe stress relief outside original kill equipment"),
        "crit_heal_stress_heal" => (if steam { None } else { Some("") }, "无法预测: critical heal stress relief outside aligned context"),
        _ if steam && raw.param("healstress").is_some() =>
            (None, "无法预测: unsupported start-turn stress relief payload"),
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
    trait_acceptance(state, game, raw, &target, "Battle")?;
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
    trait_acceptance(state, game, raw, &target, "Battle")?;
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
        trait_acceptance(state, game, raw, target, "Battle")?;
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
                let result = trait_acceptance(&mut state, &capture.game, &raw, hero, stream);
                assert_eq!(trait_acceptance(&mut search, &capture.game, &raw, hero, stream), result);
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
            assert!(trait_acceptance(&mut state, &capture.game, &raw, hero, "Rules").is_err());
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
                trait_acceptance(&mut state, &capture.game, &raw, hero, "Battle")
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
    let hero_kill = state.steam_qualification.is_some() && performer.hero.is_some()
        && match (performer.key.side, target.key.side) {
            (Side::Heroes, Side::Monsters) => target.hero.is_none(),
            (Side::Monsters, Side::Heroes) => target.hero.is_some(),
            _ => false,
        }
        && raw.params.iter().all(|param| matches!(param.name.as_str(),
            "name" | "target" | "chance" | "kill" | "on_hit" | "on_miss" |
            "apply_once" | "apply_with_result" | "queue"));
    let valid_target = match dd_data::combat::text(raw, "target")? {
        "performer" => performer.key == target.key,
        "performer_group_other" => performer.key != target.key && performer.key.side == target.key.side,
        "target" => performer.key != target.key && performer.key.side != target.key.side
            && (pending.name == "kill_target" && target.hero.is_some() || hero_kill),
        _ => false,
    };
    if !valid_target || (performer.hero.is_some() && !hero_kill) || number(raw, "kill")? != 1.0 {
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
            crate::monster_life::dispatch_monster_death(state, game, target)?;
            if hero_kill && !state.input_context.steam_boss_rules {
                crate::monster_life::mark_linked_deaths(state, target);
            }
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
            if hero_kill && !(raw.param("apply_with_result").is_some() && flag(raw, "apply_with_result")?) {
                if crate::victory::all_enemies_dead(state)? {
                    // The end-of-battle pass still needs the final victim
                    // and its linked units for the remaining loot scan.
                    state.input_context.settled_result_deaths.insert(target.key);
                } else {
                    crate::effect_dispatch::clear_hero_effect_kill(state, game, target)?;
                }
            }
        }
    }
    Ok(Applied { name: pending.name.clone(), target: pending.target, cached_roll: pending.roll,
        threshold, accepted, stress_before: None, stress_after: None, buff: None })
}
