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
    crate::buffs::append_rows(state, hero, inline_stat_rows(raw, duration as i32, "after_turn", true)?)
}

// The native combat-stat effect does not require a curio result classification.
pub(crate) fn steam_monster_ally_buff(state: &BattleState, actor: &Actor, target: &Actor) -> bool {
    state.steam_qualification.is_some() && actor.key.side == Side::Monsters
        && target.key.side == Side::Monsters
}

pub(crate) fn steam_hero_self_stats(
    state: &BattleState, actor: &Actor, target: &Actor, raw: &dd_data::darkest::Record,
) -> Result<bool, String> {
    Ok(state.steam_qualification.is_some() && actor.hero.is_some()
        && actor.key == target.key && dd_data::combat::text(raw, "target")? == "performer")
}

/// Ordinary positive Hero inline combat-stat Buffs. The generic template3
/// at4aa9a6 is replaced by inline combat-stat duration4 at4aac24/4aac79
/// when no Effect duration override is present; normal upkeep follows.
pub(crate) fn positive_stats(
    state:&mut BattleState,game:&GameData,skill:&Skill,p:&Pending,actor:&Actor,target:&Actor,
)->Result<Applied,String>{
    positive_stats_with_skill(state, game, Some(skill), p, actor, target)
}

pub(crate) fn positive_stats_with_skill(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>,
    p: &Pending, actor: &Actor, target: &Actor,
) -> Result<Applied, String> {
    let raw=game.effect_source(&p.name)?;
    let allowed=["name","target","curio_result_type","chance","combat_stat_buff",
        "duration","buff_duration_type","on_hit","on_miss","apply_once","queue",
        "can_apply_on_death", "speed_rating"];
    let stats = INLINE_COMBAT_STATS;
    let text=|key:&str|dd_data::combat::text(raw,key);
    let number=|key:&str|crate::native_number::darkest(text(key)?);
    let target_kind=text("target")?;
    let steam_self = steam_hero_self_stats(state, actor, target, raw)?;
    let cure = state.input_context.stop_at_settlement && raw.param("cure").is_some()
        && actor.key == target.key && target_kind == "performer";
    // The Farm wave callback has already selected its target from the
    // authored base class before delivering the ordinary stat effect.
    let wave_spawn = skill.is_none() && state.input_context.farm_wave.is_some()
        && steam_monster_ally_buff(state, actor, target) && target_kind == "target"
        && text("spawn_target_actor_base_class_id")
            .is_ok_and(|family| crate::monster_ai::matches_base_class(state, target, family));
    let tag = (state.input_context.stop_at_settlement || steam_monster_ally_buff(state, actor, target))
        && raw.param("tag").is_some()
        && actor.key.side == Side::Monsters && target.key.side == Side::Monsters;
    let supported_side=(actor.key.side==Side::Heroes&&target.key.side==Side::Heroes)
        ||(actor.key.side==Side::Monsters&&target.key.side==Side::Monsters);
    if !supported_side
        ||!(target_kind=="target"||(target_kind=="performer"&&p.performer==p.target))
        || (text("curio_result_type").ok() != Some("positive")
            && !(raw.param("curio_result_type").is_none()
                && (steam_self
                    || (state.input_context.stop_at_settlement || steam_monster_ally_buff(state, actor, target))
                        && (actor.key.side == Side::Monsters
                            || actor.class == "abomination" && target_kind == "performer" && p.performer == p.target))))
        ||number("combat_stat_buff")?!=1.0
        ||raw.params.iter().any(|v|!allowed.contains(&v.name.as_str()) && !(cure && v.name == "cure")
            && !(tag && v.name == "tag")
            && !(wave_spawn && v.name == "spawn_target_actor_base_class_id")
            && !stats.iter().any(|s|v.name==format!("{s}_add")||v.name==format!("{s}_multiply"))) {
        return Err(format!("无法预测: nonordinary performer stat Buff ({})", p.name));
    }
    let resolver = Resolver::new(game)?;
    if !steam_self {
        resolver.require_unmodified_buff_duration(state, actor)?;
        if actor.key != target.key {
            resolver.require_unmodified_buff_duration(state, target)?;
        }
    }
    let head_prep = state.input_context.stop_at_settlement && p.name == "Statue head prep buff"
        && actor.key == target.key && actor.definition.mechanics.family == "statue_head";
    let mut threshold = if head_prep && raw.param("chance").is_none() { 1.0 } else { number("chance")? };
    let mut roll = p.roll;
    if steam_self && let Some(skill) = skill {
        threshold = resolver.effect_chance(state, actor, target, skill, &p.name, threshold)?;
        if p.critical {
            roll += game.rules.effect_crit_roll_mod as f32;
        }
    }
    let accepted = threshold > roll;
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
    let duration = if steam_self {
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
    let mut rows=vec![];
    if accepted {
        if tag {
            crate::status_effect::apply(state, game,
                skill.ok_or("无法预测: compound stat effect without skill")?, p, actor, target)?;
        }
        if cure {
            if number("cure")? != 1.0 {
                return Err("无法预测: unaligned cure operation".into());
            }
            let group = state.properties.subtree(&target.document, &format!("{}/buff_group", target.actor_path))?;
            if group.children()?.iter().any(|row| {
                matches!(row.at("stat_type").and_then(|field| field.value()),
                    Ok(crate::native_schema::Value::Uint32(4 | 5)))
            }) {
                return Err("无法预测: positive self stat effect with active cure targets".into());
            }
        }
        rows = inline_stat_rows(raw, duration as i32, duration_type, true)?;
    }
    let buff=crate::buffs::append_rows(state,target,rows)?.into_iter().next();
    Ok(Applied{name:p.name.clone(),target:p.target,cached_roll:p.roll,threshold,accepted,
        stress_before:None,stress_after:None,buff})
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
    let self_target = state.steam_qualification.is_some() && performer.key == target.key
        && dd_data::combat::text(raw, "target")? == "target";
    let self_debuff = self_target || performer.key == target.key
        && (performer.key.side == Side::Heroes || state.input_context.stop_at_settlement)
        && dd_data::combat::text(raw, "target")? == "performer";
    // Original combat Buff application does not read the curio presentation
    // string. Do not invent "negative" as its default; admit only the new
    // all-negative inline scope when that optional string was omitted.
    let omitted_negative=if raw.param("curio_result_type").is_none(){
        let values=stats.iter().flat_map(|stat|[format!("{stat}_add"),format!("{stat}_multiply")])
            .filter(|key|raw.param(key).is_some()).map(|key|number(&key)).collect::<Result<Vec<_>,_>>()?;
        !values.is_empty() && values.iter().all(|n|n.is_finite()&&*n<=0.0) && values.iter().any(|n|*n<0.0)
    }else{false};
    let tag = state.input_context.stop_at_settlement && raw.param("tag").is_some()
        && performer.key.side == Side::Monsters && target.key.side == Side::Heroes;
    let steam = state.steam_qualification.is_some();
    let stress = (state.input_context.stop_at_settlement || steam) && raw.param("stress").is_some()
        && performer.key.side == Side::Monsters && target.key.side == Side::Heroes;
    let legacy_hostile = state.input_context.stop_at_settlement
        && performer.key.side == Side::Monsters && target.key.side == Side::Heroes
        && dd_data::combat::text(raw, "curio_result_type").ok() == Some("positive")
        && number("defense_rating_add").is_ok_and(|amount| amount < 0.0);
    if (!self_debuff && (performer.key.side == target.key.side
        || dd_data::combat::text(raw,"target")?!="target"))
        || dd_data::combat::text(raw, "curio_result_type").ok() != Some("negative")
            && !omitted_negative && !legacy_hostile
        || number("combat_stat_buff")? != 1.0
        || raw.params.iter().any(|v| {
            !allowed.contains(&v.name.as_str()) && !(tag && v.name == "tag")
                && !(stress && v.name == "stress")
                // Effect's Steam inline-stat loader registers .speed_rating_add
                // and .crit_chance_add, which are distinct from these asset tokens.
                && !(state.input_context.boss_rules() && matches!(v.name.as_str(), "speed_rating" | "critical_rating"))
                && !stats
                    .iter()
                    .any(|s| v.name == format!("{s}_add") || v.name == format!("{s}_multiply"))
        })
    {
        return Err("无法预测: nonordinary hostile stat Buff".into());
    }
    if self_debuff && !self_target && raw.params.iter().any(|p|
        stats.iter().any(|s|p.name==format!("{s}_add")||p.name==format!("{s}_multiply"))
        && !["defense_rating_add","speed_rating_add"].contains(&p.name.as_str())) {
        return Err("无法预测: negative self stat operation outside recorded defense/speed".into());
    }
    // The shared inline/named Buff branch excludes actual Monster corpses.
    if crate::effects::target_excludes_buffs(state, target) {
        return Ok(Applied{name:p.name.clone(),target:target.key,cached_roll:p.roll,
            threshold:number("chance")?,accepted:false,stress_before:None,stress_after:None,buff:None});
    }
    let resolver = Resolver::new(game)?;
    if !steam {
        resolver.require_unmodified_buff_duration(state, target)?;
        resolver.require_unmodified_buff_duration(state, performer)?;
    }
    let mut chance=if self_debuff && raw.param("chance").is_none(){1.0}else{number("chance")?};
    if steam && (!self_debuff || self_target) {
        chance += resolver.effect_modifier(state, performer, target, skill, "effect_chance", &p.name)?;
    }
    let threshold = if self_debuff {chance}else{(chance
        + resolver.effect_modifier(state, performer, target, skill, "debuff_chance", "")?)
        - resolver.effect_resistance(state, performer, target, skill, "debuff")?};
    if self_debuff && !self_target && chance != 1.0 {
        return Err("无法预测: nonguaranteed negative self stat chance".into());
    }
    let roll = p.roll
        + if p.critical {
            game.rules.effect_crit_roll_mod as f32
        } else {
            0.0
        };
    //4af13a applies resistance only across sides;4af1e9 uses strict>
    //for the ordinary self path.4b10a1 shifts the roll before either path.
    let accepted = if self_debuff {threshold>roll}else{threshold >= roll};
    if tag {
        crate::status_effect::apply(state, game, skill, p, performer, target)?;
    }
    let pressure = if stress {
        Some(crate::stress_effect::apply(state, game, skill, p, performer, target)?)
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
        buff = crate::buffs::append_rows(state, target, rows)?
            .into_iter()
            .next();
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold,
        accepted: accepted || pressure.as_ref().is_some_and(|effect| effect.accepted),
        stress_before: pressure.as_ref().and_then(|effect| effect.stress_before),
        stress_after: pressure.as_ref().and_then(|effect| effect.stress_after),
        buff,
    })
}
