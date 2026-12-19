//! Native stat effects through original4af184/4af276.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    skill_buffs::stat_buff_node,
};
use dd_data::combat::{GameData, Skill};
use dd_data::darkest::Record;

const INLINE_COMBAT_STATS: [&str; 10] = [
    "damage_low", "damage_high", "defense_rating", "protection_rating", "speed_rating",
    "attack_rating", "crit_chance", "max_hp", "riposte_on_hit_chance", "riposte_on_miss_chance",
];

pub(crate) fn inline_combat_stat_field(field: &str) -> bool {
    field.strip_suffix("_add").or_else(|| field.strip_suffix("_multiply"))
        .is_some_and(|stat| INLINE_COMBAT_STATS.contains(&stat))
}

// Use the current sides of both actors while controlled,
// then check the authored target category.
fn debuff_selector(scope: &str) -> bool {
    matches!(scope, "target" | "target_group" | "target_adjacent_random"
        | "target_adjacent_front" | "target_adjacent_behind" | "target_adjacents")
}

fn on_hero_side(state: &BattleState, actor: &Actor) -> Result<bool, String> {
    let field = |name| state.properties.value(&actor.document, &format!("{}/{name}", actor.actor_path));
    match (field("controlling_actor_guid")?, field("controlling_duration")?) {
        (crate::native_schema::Value::Uint32(guid), crate::native_schema::Value::Uint32(duration)) =>
            Ok(actor.hero.is_some() != (*guid != 0 && *duration > 0)),
        _ => Err("无法预测: invalid Buff recipient control state".into()),
    }
}

fn buff_passes(resisted: bool, threshold: f32, roll: f32) -> bool {
    if resisted { threshold >= roll } else { threshold > roll }
}

#[cfg(test)]
mod buff_probability_cases {
    use super::{buff_passes, debuff_selector};

    #[test]
    fn target_mask_is_distinct_from_the_recipient_side() {
        for scope in ["target", "target_group", "target_adjacent_random", "target_adjacent_front",
            "target_adjacent_behind", "target_adjacents"] {
            assert!(debuff_selector(scope), "{scope}");
        }
        for scope in ["performer", "target_enemy_random", "target_group_other", "target_enemy_group",
            "target_enemy_rank", "target_hero_random"] {
            assert!(!debuff_selector(scope), "{scope}");
        }
    }

    #[test]
    fn equality_accepts_only_the_resistance_branch() {
        assert!(buff_passes(true, 0.5, 0.5));
        assert!(!buff_passes(false, 0.5, 0.5));
        assert!(!buff_passes(true, 0.5, f32::from_bits(0.5f32.to_bits() + 1)));
        assert!(buff_passes(false, -1.0, f32::MIN));
    }
}

/// Called only for a nonempty named list, a nonzero stat type or a
/// positive combat_stat_buff. The common force-resist gate ran earlier.
pub(crate) fn steam_buff_gate(
    resolver: &Resolver<'_>, state: &BattleState, performer: &Actor, target: &Actor,
    skill: Option<&Skill>, p: &Pending, raw: &Record, roll: f32,
) -> Result<(f32, bool), String> {
    let resisted = debuff_selector(dd_data::combat::text(raw, "target")?)
        && performer.key != target.key && on_hero_side(state, performer)? != on_hero_side(state, target)?;
    let mut threshold = p.chance_in_context(resolver, state, performer, target, skill, raw)?;
    if resisted {
        let (bonus, resistance) = match skill {
            Some(skill) => (
                resolver.effect_modifier(state, performer, target, skill, "debuff_chance", "")?,
                resolver.effect_resistance(state, performer, target, skill, "debuff")?,
            ),
            None => (
                resolver.stat_without_skill(state, performer, Some(target), "debuff_chance", "")?,
                resolver.effect_resistance_without_skill(state, performer, target, "debuff")?,
            ),
        };
        threshold = (threshold + bonus) - resistance;
    }
    Ok((threshold, buff_passes(resisted, threshold, roll)))
}

fn inline_stat_rows(
    raw: &Record, duration: i32, duration_type: &str, clear: bool,
) -> Result<Vec<crate::native_tree::Node>, String> {
    use crate::native_schema::Value;
    let mut rows = Vec::new();
    // The original combat stat type order puts add before multiply.
    for stat in INLINE_COMBAT_STATS {
        for (suffix, kind) in [("add", 2), ("multiply", 3)] {
            let field = format!("{stat}_{suffix}");
            if raw.param(&field).is_none() {
                continue;
            }
            let amount = crate::native_number::darkest(dd_data::combat::text(raw, &field)?)?;
            if amount != 0.0 {
                let mut row = stat_buff_node(kind, stat, amount, duration, 1, 0, "");
                row.at_mut("duration_type")?.set(Value::String(duration_type.into()))?;
                row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(clear))?;
                rows.push(row);
            }
        }
    }
    Ok(rows)
}

fn attach_inline_stats(
    state: &mut BattleState,
    game: &GameData,
    target: &Actor,
    raw: &Record,
    rows: Vec<crate::native_tree::Node>,
) -> Result<Vec<crate::buffs::Attached>, String> {
    use crate::native_schema::Value;

    let attached = crate::buffs::append_rows(state, target, rows)?;
    if state.steam_qualification.is_some() && !attached.is_empty()
        && (raw.param("max_hp_add").is_some() || raw.param("max_hp_multiply").is_some())
    {
        let maximum = Resolver::new(game)?.hp_reaction_maximum(state, target)?;
        if state.hp(target.key)? > maximum {
            state.properties.set(&target.document, &format!("{}/current_hp", target.actor_path),
                Value::Float32 { bits: maximum.to_bits(), value: f64::from(maximum) })?;
        }
    }
    Ok(attached)
}

/// The native no-skill effect callback uses a single Rules result for both
/// stress (4c8140) and inline combat stats (4c9788).
pub(crate) fn apply_inventory_stats(
    state: &mut BattleState, game: &GameData, hero: &Actor, raw: &Record, roll: f32,
) -> Result<Vec<crate::buffs::Attached>, String> {
    let text = |name| dd_data::combat::text(raw, name);
    let allowed = ["name", "target", "curio_result_type", "chance", "stress", "combat_stat_buff",
        "on_hit", "on_miss", "queue"];
    if text("target")? != "performer" || !text("combat_stat_buff")?.parse::<i32>().is_ok_and(|value| value > 0)
        || raw.params.iter().any(|param| !allowed.contains(&param.name.as_str())
            && !INLINE_COMBAT_STATS.iter().any(|s| {
                param.name == format!("{s}_add") || param.name == format!("{s}_multiply")
            }))
    {
        return Err("无法预测: native inline item effect shape".into());
    }
    let name = text("name")?;
    let resolver = Resolver::new(game)?;
    let base = crate::native_number::darkest(text("chance")?)?;
    let threshold = resolver.effect_chance_without_skill(state, hero, hero, name, base)?;
    if raw.param("stress").is_some() {
        let pending = Pending {
            resolved_chance: None, individual_roll: false,
            name: name.into(), performer: hero.key, target: hero.key, roll, critical: false,
            critical_multiplier: None,
        };
        crate::stress_effect::apply_inventory_pressure(state, game, &pending, hero, threshold)?;
    }
    if threshold <= roll {
        return Ok(Vec::new());
    }
    let duration = (4.0 * (1.0 + resolver.attachment_duration_modifier(state, hero, hero, None, 0)?)).round();
    if !(1.0..i32::MAX as f32).contains(&duration) {
        return Err("无法预测: inline item effect duration".into());
    }
    attach_inline_stats(state, game, hero, raw, inline_stat_rows(raw, duration as i32, "after_turn", true)?)
}

// The native combat-stat effect does not require a curio result classification.
pub(crate) fn steam_monster_ally_buff(state: &BattleState, actor: &Actor, target: &Actor) -> bool {
    state.steam_qualification.is_some() && actor.key.side == Side::Monsters
        && target.key.side == Side::Monsters
}

pub(crate) fn steam_hero_positive_stats(
    state: &BattleState, actor: &Actor, target: &Actor, raw: &dd_data::darkest::Record,
) -> Result<bool, String> {
    Ok(state.steam_qualification.is_some() && actor.hero.is_some() && target.hero.is_some()
        && actor.key.side == target.key.side
        && match dd_data::combat::text(raw, "target")? {
            "performer" => actor.key == target.key,
            "performer_group_other" => actor.key != target.key,
            "target" | "performer_group" | "target_group" => true,
            _ => false,
        })
}

/// Ordinary positive Hero inline combat-stat Buffs. The generic template3
/// at4aa9a6 is replaced by inline combat-stat duration4 at4aac24/4aac79
/// when no Effect duration override is present; normal upkeep follows.
pub(crate) fn positive_stats(
    state:&mut BattleState,game:&GameData,skill:&Skill,p:&Pending,actor:&Actor,target:&Actor,raw:&Record,
)->Result<Applied,String>{
    positive_stats_record(state, game, Some(skill), p, actor, target, raw)
}

pub(crate) fn positive_stats_with_skill(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>,
    p: &Pending, actor: &Actor, target: &Actor,
) -> Result<Applied, String> {
    positive_stats_record(state, game, skill, p, actor, target, game.effect_source(&p.name)?)
}

fn positive_stats_record(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>,
    p: &Pending, actor: &Actor, target: &Actor, raw: &Record,
) -> Result<Applied, String> {
    let allowed=["name","target","curio_result_type","chance","combat_stat_buff",
        "duration","buff_duration_type","on_hit","on_miss","apply_once","queue",
        "can_apply_on_death", "speed_rating", "crit_doesnt_apply_to_roll"];
    let stats = INLINE_COMBAT_STATS;
    let text=|key:&str|dd_data::combat::text(raw,key);
    let number=|key:&str|crate::native_number::darkest(text(key)?);
    let target_kind=text("target")?;
    let steam_friendly = steam_hero_positive_stats(state, actor, target, raw)?;
    let cure = (steam_friendly || state.input_context.stop_at_settlement) && raw.param("cure").is_some()
        && actor.key == target.key && target_kind == "performer";
    // The Farm wave callback has already selected its target from the
    // authored base class before delivering the ordinary stat effect.
    let wave_spawn = skill.is_none() && state.input_context.farm_wave.is_some()
        && steam_monster_ally_buff(state, actor, target) && target_kind == "target"
        && text("spawn_target_actor_base_class_id")
            .is_ok_and(|family| crate::monster_ai::matches_base_class(state, target, family));
    let tag = raw.param("tag").is_some()
        && (steam_friendly && target_kind == "performer" && actor.key == target.key
            || (state.input_context.stop_at_settlement || steam_monster_ally_buff(state, actor, target))
                && actor.key.side == Side::Monsters && target.key.side == Side::Monsters);
    let kill_buff = crate::effects::hero_attack_self_effect(state, skill, actor, target, raw)?;
    let supported_side=(actor.key.side==Side::Heroes&&target.key.side==Side::Heroes)
        ||(actor.key.side==Side::Monsters&&target.key.side==Side::Monsters);
    let combat_curio = steam_friendly && raw.param("curio").is_some() && number("curio")? == 1.0;
    if !supported_side
        || !(steam_friendly || target_kind == "target" || target_kind == "performer" && p.performer == p.target)
        || (text("curio_result_type").ok() != Some("positive")
            && !(raw.param("curio_result_type").is_none()
                && (steam_friendly
                    || (state.input_context.stop_at_settlement || steam_monster_ally_buff(state, actor, target))
                        && (actor.key.side == Side::Monsters
                            || actor.class == "abomination" && target_kind == "performer" && p.performer == p.target))))
        ||number("combat_stat_buff")?!=1.0
        ||raw.params.iter().any(|v|!allowed.contains(&v.name.as_str()) && !(cure && v.name == "cure")
            && !(combat_curio && v.name == "curio")
            && !(tag && v.name == "tag")
            && !(kill_buff && v.name == "requires_kill_target")
            && !(wave_spawn && v.name == "spawn_target_actor_base_class_id")
            && !stats.iter().any(|s|v.name==format!("{s}_add")||v.name==format!("{s}_multiply"))) {
        return Err(format!("无法预测: nonordinary performer stat Buff ({})", p.name));
    }
    let resolver = Resolver::new(game)?;
    if !steam_friendly {
        resolver.require_unmodified_buff_duration(state, actor)?;
        if actor.key != target.key {
            resolver.require_unmodified_buff_duration(state, target)?;
        }
    }
    let head_prep = state.input_context.stop_at_settlement && p.name == "Statue head prep buff"
        && actor.key == target.key && actor.definition.mechanics.family == "statue_head";
    let (threshold, accepted) = if state.steam_qualification.is_some() && skill.is_some() {
        let roll = crate::effects::adjusted_roll(game, raw, p)?;
        if crate::effects::target_excludes_buffs(state, target) {
            (p.base_chance(raw)?, false)
        } else {
            steam_buff_gate(&resolver, state, actor, target, skill, p, raw, roll)?
        }
    } else {
        let chance = if head_prep && raw.param("chance").is_none() { 1.0 } else { number("chance")? };
        (chance, chance > p.roll)
    };
    // Windows72490 registers both native stat kinds2/3 with the critical
    // duration flag disabled. Critical hits still use this same positive
    // strict chance test and unchanged duration, not a new multiplier draw.
    let duration = raw.params.iter().rev().find(|param| param.name == "duration")
        .map(|param| {
            let [value] = param.values.as_slice() else {
                return Err("invalid native stat Buff duration".into());
            };
            crate::native_number::darkest(&value.text)
        }).transpose()?.unwrap_or(4.0);
    let duration = if steam_friendly {
        let modifier = resolver.attachment_duration_modifier(state, actor, target, skill, 0)?;
        (duration * (1.0 + modifier)).round()
    } else {
        duration
    };
    if duration<1.0||duration.fract()!=0.0||duration>=i32::MAX as f32 {
        return Err("无法预测: performer accuracy Buff duration".into());
    }
    let duration_type=if raw.param("buff_duration_type").is_some(){text("buff_duration_type")?}else{"after_turn"};
    if !["after_turn","combat_end"].contains(&duration_type){return Err("无法预测: performer stat Buff duration event".into())}
    if cure && number("cure")? != 1.0 {
        return Err("无法预测: unaligned cure operation".into());
    }
    if cure && steam_friendly {
        let skill = skill.ok_or("无法预测: compound stat and cure effect without skill")?;
        crate::effects::cure_poison_and_bleed(state, game, skill, p, actor, target, number("chance")?)?;
    }
    let mut rows=vec![];
    let mut mark = None;
    if accepted {
        if tag {
            mark = crate::status_effect::apply_record(state, game,
                skill.ok_or("无法预测: compound stat effect without skill")?, p, actor, target, raw)?.buff;
        }
        if cure && !steam_friendly {
            let group = state.properties.subtree(&target.document, &format!("{}/buff_group", target.actor_path))?;
            if group.children()?.iter().any(|row| {
                matches!(row.at("stat_type").and_then(|field| field.value()),
                    Ok(crate::native_schema::Value::Uint32(4 | 5)))
            }) {
                return Err("无法预测: positive self stat effect with active cure targets".into());
            }
        }
        rows = inline_stat_rows(raw, if combat_curio { -1 } else { duration as i32 }, duration_type, true)?;
        if combat_curio {
            for row in &mut rows {
                row.at_mut("source")?.set(crate::native_schema::Value::Uint32(11))?;
            }
        }
    }
    let buff = attach_inline_stats(state, game, target, raw, rows)?.into_iter().next().or(mark);
    Ok(Applied{name:p.name.clone(),target:p.target,cached_roll:p.roll,threshold,accepted,
        stress_before:None,stress_after:None,buff})
}

/// Steam builds a typed Buff from the effect fields before the same attachment
/// path used by named Buffs. Its subtype is copied even for flat stat kinds.
pub(crate) fn steam_typed_buff(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending,
    performer: &Actor, target: &Actor, raw: &Record,
) -> Result<Applied, String> {
    let allowed = ["name", "target", "chance", "curio_result_type", "buff_type", "buff_amount",
        "buff_sub_type", "duration", "buff_source_type", "buff_duration_type", "buff_is_clear_debuff_valid",
        "queue", "on_hit", "on_miss", "apply_once", "can_apply_on_death", "can_apply_on_corpse",
        "crit_doesnt_apply_to_roll"];
    if raw.params.iter().any(|param| !allowed.contains(&param.name.as_str())) {
        return Err("unsupported compound inline Buff".into());
    }
    let text = |field| dd_data::combat::text(raw, field);
    let number = |field| crate::native_number::darkest(text(field)?);
    let stat = crate::steam_buff_registry::index(crate::steam_buff_registry::STATS, text("buff_type")?)?;
    let amount = number("buff_amount")?;
    let subtype = text("buff_sub_type").unwrap_or("");
    let resolver = Resolver::new(game)?;
    let roll = crate::effects::adjusted_roll(game, raw, p)?;
    let (threshold, accepted) = if crate::effects::target_excludes_buffs(state, target) {
        (p.base_chance(raw)?, false)
    } else {
        steam_buff_gate(&resolver, state, performer, target, Some(skill), p, raw, roll)?
    };
    let mut first = None;
    if accepted {
        let duration = raw.param("duration").map(|_| number("duration")).transpose()?.unwrap_or(3.0);
        let base = if duration == 0.0 { 3.0 } else { duration };
        let critical = if crate::steam_buff_registry::critical_duration(stat) { p.critical_multiplier.unwrap_or(1.0) } else { 1.0 };
        let modifier = resolver.attachment_duration_modifier(state, performer, target, Some(skill), 0)?;
        let duration = if base < 0.0 { -1.0 } else { (base * (critical + modifier)).round() };
        if !duration.is_finite() || duration >= i32::MAX as f32 || !amount.is_finite() {
            return Err("invalid Steam inline Buff values".into());
        }
        let source = raw.param("buff_source_type").map(|_| crate::steam_buff_registry::index(
            crate::steam_buff_registry::SOURCES, text("buff_source_type")?)).transpose()?.unwrap_or(1);
        let mut row = stat_buff_node(stat, subtype, amount, duration as i32, source, 0, "");
        if raw.param("buff_duration_type").is_some() {
            row.at_mut("duration_type")?.set(crate::native_schema::Value::String(text("buff_duration_type")?.into()))?;
        }
        if raw.param("buff_is_clear_debuff_valid").is_some() {
            row.at_mut("is_clear_debuff_valid")?.set(crate::native_schema::Value::Bool(crate::effects::flag(raw,"buff_is_clear_debuff_valid")?))?;
        }
        first = crate::buffs::append_rows(state, target, vec![row])?.into_iter().next();
        crate::conditional_buffs::refresh(state, target, None)?;
    }
    Ok(Applied { name: p.name.clone(), target: target.key, cached_roll: roll, threshold, accepted,
        stress_before: None, stress_after: None, buff: first })
}

///Original42's positive inline hp_heal_received_percent, not a named Buff.
///4aa9a6 supplies default3;4aab49/4aabb0 sets type/amount;4af1e9 uses >.
pub(crate) fn received_healing(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    let raw = game.effect_source(&p.name)?;
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "buff_type",
        "buff_amount",
        "on_hit",
        "on_miss",
        "queue",
        "duration",
    ];
    let text = |key| dd_data::combat::text(raw, key);
    let steam = state.steam_qualification.is_some();
    let hostile = (state.input_context.stop_at_settlement || steam)
        && performer.key.side == Side::Monsters
        && (raw.param("curio_result_type").is_none() || text("curio_result_type")? == "negative");
    if target.key.side != Side::Heroes
        || text("target")? != "target"
        || (!hostile && (performer.key.side != Side::Heroes
            || text("curio_result_type")? != "positive" || raw.param("duration").is_some()
            || !crate::effects::flag(raw, "on_miss")? || p.critical))
        || text("buff_type")? != "hp_heal_received_percent"
        || raw
            .params
            .iter()
            .any(|r| !allowed.contains(&r.name.as_str()))
        || !crate::effects::flag(raw, "queue")?
        || !crate::effects::flag(raw, "on_hit")?
    {
        return Err("无法预测: inline received-healing Buff context not aligned".into());
    }
    let resolver = Resolver::new(game)?;
    if !steam {
        resolver.require_unmodified_buff_duration(state, target)?;
        resolver.require_unmodified_buff_duration(state, performer)?;
    }
    let amount = crate::native_number::darkest(text("buff_amount")?)?;
    if !amount.is_finite() || (hostile && amount >= 0.0) || (!hostile && amount <= 0.0) {
        return Err("无法预测: received-healing Buff amount disagrees with effect type".into());
    }
    let duration = if hostile && raw.param("duration").is_some() {
        crate::native_number::darkest(text("duration")?)?
    } else { 3.0 };
    // The stat 8 registration at 75c32 disables critical duration scaling.
    let duration = if steam {
        (duration * (1.0 + resolver.attachment_duration_modifier(state, performer, target, Some(skill), 0)?)).round()
    } else { duration };
    if !duration.is_finite() || duration < 1.0 || duration.fract() != 0.0 || duration >= i32::MAX as f32 {
        return Err("无法预测: received-healing Buff duration outside native bounds".into());
    }
    let mut chance = crate::native_number::darkest(text("chance")?)?;
    if steam {
        chance += resolver.effect_modifier(state, performer, target, skill, "effect_chance", &p.name)?;
    }
    let (threshold, accepted) = if hostile {
        let threshold = chance + resolver.effect_modifier(state, performer, target, skill, "debuff_chance", "")?
            - resolver.effect_resistance(state, performer, target, skill, "debuff")?;
        let roll = p.roll + if p.critical { game.rules.effect_crit_roll_mod as f32 } else { 0.0 };
        (threshold, threshold >= roll)
    } else { (chance, chance > p.roll) };
    let buff = if accepted {
        crate::buffs::append_rows(
            state,
            target,
            vec![stat_buff_node(8, "", amount, duration as i32, 1, 0, "")],
        )?
        .into_iter()
        .next()
    } else {
        None
    };
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted,
        stress_before: None,
        stress_after: None,
        buff,
    })
}

/// Original inline-single-stat template: default3 (4aa9a6), stat45 and
/// amount (4aab49/4aabb0), hostile chance wrapper4af184. Stat45's native
/// registration disables critical duration scaling; the cached roll still
/// receives the ordinary hostile critical offset before resistance.
pub(crate) fn received_critical(
    state:&mut BattleState,game:&GameData,skill:&Skill,p:&Pending,performer:&Actor,target:&Actor,
)->Result<Applied,String>{
    let raw=game.effect_source(&p.name)?;
    let allowed=["name","target","curio_result_type","chance","buff_type","buff_amount","duration","on_hit","on_miss","queue"];
    let text=|name:&str|dd_data::combat::text(raw,name);
    let number=|name:&str|crate::native_number::darkest(text(name)?);
    if performer.key.side!=Side::Heroes||target.key.side!=Side::Monsters
        ||text("target")?!="target"||text("curio_result_type")?!="negative"
        ||text("buff_type")?!="crit_received_chance"
        ||raw.params.iter().any(|v|!allowed.contains(&v.name.as_str())) {
        return Err("无法预测: inline received-critical Buff context not aligned".into());
    }
    if crate::effects::target_excludes_buffs(state, target) {
        return Ok(Applied{name:p.name.clone(),target:p.target,cached_roll:p.roll,
            threshold:number("chance")?,accepted:false,stress_before:None,stress_after:None,buff:None});
    }
    let amount=number("buff_amount")?;
    if !amount.is_finite()||amount<=0.0{return Err("无法预测: inline received-critical Buff amount".into())}
    let resolver=Resolver::new(game)?;
    let threshold=(number("chance")?+resolver.effect_modifier(state,performer,target,skill,"debuff_chance","")?)
        -resolver.effect_resistance(state,performer,target,skill,"debuff")?;
    let roll=p.roll+if p.critical{game.rules.effect_crit_roll_mod as f32}else{0.0};
    let accepted=threshold>=roll;
    let buff=if accepted {
        resolver.require_unmodified_buff_duration(state,target)?;
        resolver.require_unmodified_buff_duration(state,performer)?;
        // Linux98b280 / Windows4afcc0: nonzero Effect.duration replaces
        // the instance template; zero keeps template3. Stat45 does not
        // receive the critical duration multiplier. Modifiers stay guarded.
        let duration=if raw.param("duration").is_some(){number("duration")?}else{0.0};
        let duration=if duration==0.0{3.0}else{duration};
        if !duration.is_finite()||duration<1.0||duration.fract()!=0.0||duration>=i32::MAX as f32 {
            return Err("无法预测: inline received-critical Buff duration".into());
        }
        crate::buffs::append_rows(state,target,vec![stat_buff_node(45,"",amount,duration as i32,1,0,"")])?.into_iter().next()
    }else{None};
    Ok(Applied{name:p.name.clone(),target:p.target,cached_roll:p.roll,threshold,accepted,
        stress_before:None,stress_after:None,buff})
}

pub fn apply(
    state: &mut BattleState, game: &GameData, skill: &Skill, p: &Pending, performer: &Actor, target: &Actor,
) -> Result<Applied, String> {
    apply_record(state, game, skill, p, performer, target, game.effect_source(&p.name)?)
}

pub(crate) fn apply_record(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    performer: &Actor,
    target: &Actor,
    raw: &Record,
) -> Result<Applied, String> {
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "combat_stat_buff",
        "duration",
        "on_hit",
        "on_miss",
        "queue",
        "buff_duration_type",
        "buff_is_clear_debuff_valid",
        "apply_once",
        "speed_rating",
    ];
    let stats = INLINE_COMBAT_STATS;
    let number = |name: &str| crate::native_number::darkest(dd_data::combat::text(raw, name)?);
    let steam = state.steam_qualification.is_some();
    let curio_result = dd_data::combat::text(raw, "curio_result_type").ok();
    let self_target = steam && performer.key == target.key
        && dd_data::combat::text(raw, "target")? == "target";
    let self_debuff = self_target || performer.key == target.key
        && (performer.key.side == Side::Heroes || state.input_context.stop_at_settlement
            || steam)
        && dd_data::combat::text(raw, "target")? == "performer";
    // Keep the legacy layout guards for compound effects. Steam's ordinary
    // inline stat gate does not inspect the sign or curio presentation.
    let values=stats.iter().flat_map(|stat|[format!("{stat}_add"),format!("{stat}_multiply")])
        .filter(|key|raw.param(key).is_some()).map(|key|number(&key)).collect::<Result<Vec<_>,_>>()?;
    let only_negative = !values.is_empty() && values.iter().all(|n| n.is_finite() && *n <= 0.0)
        && values.iter().any(|n| *n < 0.0);
    let omitted_negative = raw.param("curio_result_type").is_none() && only_negative;
    let steam_hostile_debuff = steam && performer.key.side != target.key.side
        && only_negative && curio_result == Some("positive");
    let allied_debuff = only_negative && steam_hero_positive_stats(state, performer, target, raw)?;
    let hostile_positive = steam && raw.param("debuff").is_none()
        && dd_data::combat::text(raw, "target")? == "target" && !values.is_empty()
        && values.iter().all(|&value| value >= 0.0) && values.iter().any(|&value| value > 0.0)
        && curio_result != Some("negative");
    let tag = raw.param("tag").is_some()
        && (steam && performer.key.side != target.key.side
            || state.input_context.stop_at_settlement
                && performer.key.side == Side::Monsters && target.key.side == Side::Heroes);
    let stress = (state.input_context.stop_at_settlement || steam) && raw.param("stress").is_some()
        && performer.key.side == Side::Monsters && target.key.side == Side::Heroes;
    let legacy_hostile = state.input_context.stop_at_settlement
        && performer.key.side == Side::Monsters && target.key.side == Side::Heroes
        && curio_result == Some("positive")
        && number("defense_rating_add").is_ok_and(|amount| amount < 0.0);
    let scope = dd_data::combat::text(raw, "target")?;
    let ordinary_steam = steam && !values.is_empty()
        && raw.param("tag").is_none() && raw.param("stress").is_none()
        && (matches!(scope, "target" | "target_group" | "target_group_other"
            | "target_enemy_group" | "target_enemy_rank" | "performer_group" | "performer_group_other")
            || dd_data::combat::steam_adjacent_target(scope) || dd_data::combat::steam_random_effect_target(scope));
    if !ordinary_steam && ((!self_debuff && !allied_debuff && (performer.key.side == target.key.side
        || dd_data::combat::text(raw,"target")?!="target"))
        || curio_result != Some("negative")
            && !omitted_negative && !steam_hostile_debuff && !legacy_hostile && !hostile_positive)
        || number("combat_stat_buff")? != 1.0
        || raw.params.iter().any(|v| {
            !allowed.contains(&v.name.as_str()) && !(tag && v.name == "tag")
                && !(stress && v.name == "stress")
                && !(steam && v.name == "crit_doesnt_apply_to_roll")
                // Effect's Steam inline-stat loader registers .speed_rating_add
                // and .crit_chance_add, which are distinct from these asset tokens.
                && !(state.input_context.boss_rules() && matches!(v.name.as_str(), "speed_rating" | "critical_rating"))
                && !inline_combat_stat_field(&v.name)
        })
    {
        return Err("无法预测: nonordinary hostile stat Buff".into());
    }
    if self_debuff && !self_target && raw.params.iter().any(|p|
        stats.iter().any(|s|p.name==format!("{s}_add")||p.name==format!("{s}_multiply"))
        && !["defense_rating_add", "speed_rating_add", "max_hp_add", "max_hp_multiply"].contains(&p.name.as_str())) {
        return Err("无法预测: negative self stat operation outside recorded defense/speed".into());
    }
    // The shared inline/named Buff branch excludes actual Monster corpses.
    if crate::effects::target_excludes_buffs(state, target) {
        return Ok(Applied{name:p.name.clone(),target:target.key,cached_roll:p.roll,
            threshold:p.base_chance(raw)?,accepted:false,stress_before:None,stress_after:None,buff:None});
    }
    let resolver = Resolver::new(game)?;
    if !steam {
        resolver.require_unmodified_buff_duration(state, target)?;
        resolver.require_unmodified_buff_duration(state, performer)?;
    }
    let roll = crate::effects::adjusted_roll(game, raw, p)?;
    let (threshold, accepted) = if steam {
        steam_buff_gate(&resolver, state, performer, target, Some(skill), p, raw, roll)?
    } else {
        let chance = if self_debuff && raw.param("chance").is_none(){1.0}else{number("chance")?};
        if self_debuff && chance != 1.0 {
            return Err("无法预测: nonguaranteed negative self stat chance".into());
        }
        let threshold = if self_debuff {chance}else{(chance
            + resolver.effect_modifier(state, performer, target, skill, "debuff_chance", "")?)
            - resolver.effect_resistance(state, performer, target, skill, "debuff")?};
        (threshold, buff_passes(!self_debuff, threshold, roll))
    };
    // The native mark runs before the stat attachment. It uses the same
    // cached effect roll, with its own chance and tag-block check.
    let mark = if tag {
        Some(crate::status_effect::apply_record(state, game, skill, p, performer, target, raw)?)
    } else {
        None
    };
    let pressure = if stress {
        Some(crate::stress_effect::apply_record(state, game, Some(skill), p, performer, target, raw, None)?)
    } else {
        None
    };
    let mut buff = None;
    if accepted {
        // The inline stat branch uses4, independently of positive/negative
        // application. The generic named/inline-single-stat default is3.
        //72490 disables critical duration scaling for stat kinds2/3.
        let duration = if raw.param("duration").is_some(){number("duration")?}else{4.0};
        let duration = if steam {
            (duration * (1.0 + resolver.attachment_duration_modifier(state, performer, target, Some(skill), 0)?)).round()
        } else { duration };
        if !duration.is_finite() || duration < 1.0 || duration.fract() != 0.0 || duration >= i32::MAX as f32 {
            return Err("无法预测: ordinary stat Buff duration".into());
        }
        let duration_type=if raw.param("buff_duration_type").is_some(){dd_data::combat::text(raw,"buff_duration_type")?}else{"after_turn"};
        if !["after_turn","combat_end"].contains(&duration_type){return Err("无法预测: inline negative stat duration event".into())}
        let clear=if raw.param("buff_is_clear_debuff_valid").is_some(){crate::effects::flag(raw,"buff_is_clear_debuff_valid")?}else{true};
        let rows = inline_stat_rows(raw, duration as i32, duration_type, clear)?;
        buff = attach_inline_stats(state, game, target, raw, rows)?.into_iter().next();
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted: accepted || mark.as_ref().is_some_and(|effect| effect.accepted)
            || pressure.as_ref().is_some_and(|effect| effect.accepted),
        stress_before: pressure.as_ref().and_then(|effect| effect.stress_before),
        stress_after: pressure.as_ref().and_then(|effect| effect.stress_after),
        buff: buff.or_else(|| mark.and_then(|effect| effect.buff)),
    })
}
