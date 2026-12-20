//! Isolated ordinary Monster choice component. This does not execute a turn
//! or certify a decision. Desires add weights without consuming randomness;
//! only the final skill/target selections sample the original Battle stream.
use crate::{
    battle_state::{Actor, ActorKey, BattleState, Side},
    combat_stats::Resolver,
    native_schema::Value,
};
use dd_data::{
    combat::{GameData, Skill},
    mechanics::{Brain, Desire},
};
use dd_rng_exact::trace::Call;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub struct Choice {
    pub actor: ActorKey,
    pub skill: String,
    pub target: ActorKey,
    #[serde(skip_serializing_if="Vec::is_empty")]
    pub additional_targets: Vec<ActorKey>,
    pub skill_weights: Vec<(String, f32)>,
    pub skill_desires_skipped: bool,
    pub target_weights: Vec<(ActorKey, f32)>,
    pub complete_decision: bool,
}
fn weight(d: &Desire, target: bool, round: u32) -> Result<f32, String> {
    let p = &d.data;
    let all_darkest_eye_traits = target && d.kind == "random_target" && p.specific_combat_skill_id == "darkest_eye"
        && p.can_target_not_overstressed && p.can_target_afflicted && p.can_target_virtued;
    let allowed_predicates: &[&str] = match d.kind.as_str() {
        "effect_key_status_skill" => &["effect_key_status"],
        "resistance_target" => &[
            "resistance_type_id",
            "can_target_deaths_door",
            "can_target_last_hero",
            "can_target_stunned",
        ],
        "stun_skill" => &[
            "marked_heroes_min",
            "marked_heroes_max",
            "non_stunned_heroes_min",
            "non_stunned_heroes_max",
        ],
        "specific_skill" | "performing_turn_skill" => &[
            "performing_turn_min",
            "performing_turn_max",
            "performer_rounds_in_rank_min",
            "per_round_chance",
            "is_valid_when_corpse_enabled",
            "marked_heroes_min",
            "marked_heroes_max",
            "non_marked_heroes_min",
            "non_stunned_heroes_min",
            "virtued_heroes_min",
            "virtued_heroes_max",
            "performer_health_ratio_min",
            "performer_health_ratio_max",
            "guarded_monsters_min",
            "guarded_monsters_max",
            "monsters_size_min",
            "monsters_size_max",
            "monsters_min",
            "monsters_max",
            "heroes_min",
            "heroes_max",
            "deaths_door_heroes_min",
            "deaths_door_heroes_max",
            "non_deaths_door_heroes_min",
            "non_deaths_door_heroes_max",
            "target_stress_min",
            "target_stress_heroes_min",
            "non_actor_dot_heroes_min",
            "non_actor_dot_heroes_max",
            "control_count_min",
            "control_count_max",
            "first_initiative_only",
        ],
        "heal_skill" => &["monsters_size_min", "monsters_size_max", "first_initiative_only"],
        "fill_ally_captor_empty_skill" => &["can_target_deaths_door", "can_target_last_hero", "first_initiative_only"],
        "ally_alive_skill" | "ally_dead_skill" => &["ally_base_class_id", "monsters_min", "monsters_max", "first_initiative_only",
            "monsters_size_min", "monsters_size_max", "guarded_monsters_min", "guarded_monsters_max"],
        "ally_hp_ratio_skill" => &["ally_base_class_id", "hp_ratio_min", "hp_ratio_max"],
        "performer_guard_skill" => &["is_guarded", "is_guarding", "non_guard_monsters_min", "monsters_min"],
        "performer_dot_skill" => &["performer_health_ratio_max", "has_bleed", "has_poison", "has_all_dots"],
        "health_target" => &["ally_base_class_id"],
        "ally_class_target" => &["ally_base_class_id", "is_guarded", "is_guarding"],
        "stress_target" => &["can_target_stunned"],
        "random_target" | "guard_target" | "fill_ally_captor_empty_target" | "vampire_target" => &["is_guarded", "is_guarding", "valid_ranks",
            "can_target_deaths_door", "can_target_last_hero", "can_target_stunned"],
        "actor_dot_target" => &["actor_dot_entry_id"],
        "trinket_target" => &["trinket_id"],
        _ => &[],
    };
    if p.predicates
        .keys()
            .any(|k| !allowed_predicates.contains(&k.as_str()) && !(target && k == "valid_ranks"))
        || (p.is_exclusive_desire && !target)
        // Native582df9 indexes the side flag using skill+90. A hostile
        // skill reads enemy+1d; enabling friendly+1e as well is harmless
        // here, and does not expand the hostile skill's legal targets.
        || (!target && p.is_friendly_target_desire)
        || (p.is_greater_comparison && !["stress_target","resistance_target","health_target"].contains(&d.kind.as_str()))
        || (p.hp_ratio_threshold.is_some() && !["heal_skill", "specific_skill"].contains(&d.kind.as_str()))
        || (p.performing_turn.is_some() && d.kind != "performing_turn_skill")
        || ((p.can_target_not_overstressed || p.can_target_afflicted || p.can_target_virtued)
            && d.kind != "stress_target" && !all_darkest_eye_traits)
        || (p.rank.is_some() && d.kind != "rank_target")
        || !p.resistance.is_empty()
        || (!target && !p.specific_combat_skill_id.is_empty())
        || (target && !p.is_enemy_target_desire && !p.is_friendly_target_desire)
        || (!target && p.is_enemy_target_desire)
        || (target && !p.combat_skill_id.is_empty())
    {
        return Err(format!(
            "无法预测: Monster desire predicates/side expansion not aligned: {} {:?}",
            d.kind, p.predicates
        ));
    }
    if d.kind == "resistance_target" {
        // The original488a30 function reads comparison+28/resistanceID+2c.
        // The callback does not read the base flags; SelectTargetIndexes
        // applies them through desire_targets before invoking the callback.
        for key in ["can_target_deaths_door", "can_target_last_hero", "can_target_stunned"] {
            if p.predicates.get(key).is_some_and(|v| v.as_bool().is_none()) {
                return Err("无法预测: invalid resistance-target authoring flag".into());
            }
        }
        if !matches!(p.predicates
            .get("resistance_type_id")
            .and_then(|v| v.as_str()),Some("stun" | "disease" | "bleed" | "blight" | "poison" | "debuff" | "move"))
        {
            return Err(format!("无法预测: AI resistance metric type not aligned: {:?}",p.predicates.get("resistance_type_id")));
        }
    }
    let per_round = dd_data::ai::number(d, "per_round_chance").unwrap_or(0.0) as f32;
    let n = p.base_chance as f32 + per_round * round as f32;
    if !n.is_finite() {
        return Err("无法预测: invalid Monster desire weight".into());
    }
    Ok(n)
}
fn desire_targets(
    state: &BattleState, game: &GameData, performer: &Actor, d: &Desire, skill: &Skill,
    targets: &[ActorKey],
) -> Result<Vec<ActorKey>,String> {
    // Linux dfde80 parses these base flags at1b/1c/1d, default true.
    // f4beb0 invokes f4cab0 both BEFORE exclusive-desire selection and
    // again for the selected desire. Empty eligible sets discard a desire.
    // Keep other desire families in their existing qualified domain.
    let has_guard_filter = matches!(d.kind.as_str(), "random_target" | "guard_target")
        && ["is_guarded", "is_guarding"].iter().any(|field| d.data.predicates.contains_key(*field));
    if has_guard_filter {
        if !state.input_context.boss_rules()
            && !(state.steam_qualification.is_some() && state.route_loot.is_some())
            && !crate::guarding::steam_snake_guard(state, state.current_actor()?, skill)
        {
            return Err("无法预测: Monster desire predicates/side expansion not aligned".into());
        }
        crate::guarding::require_existing(state)?;
    }
    let guard_flag = |field| -> Result<Option<bool>, String> {
        // AllyClassTargetData::Parse (Linux dfe060) reads only the base
        // class. GuardTargetData has distinct guard fields (dfe230).
        if d.kind == "ally_class_target" { return Ok(None); }
        d.data.predicates.get(field).map(|v| v.as_bool().ok_or_else(|| format!("invalid guard desire {field}"))).transpose()
    };
    let guarded = guard_flag("is_guarded")?;
    let guarding = guard_flag("is_guarding")?;
    let allowed_ranks = d.data.predicates.get("valid_ranks").map(dd_data::ai::rank_values).transpose()?;
    // HealthTargetData::Parse (Linux dfe080) reads is_greater_comparison
    // only. AllyClassTargetData::Parse (dfe060) owns ally_base_class_id.
    let family = if d.kind == "ally_class_target" {
        d.data.predicates.get("ally_base_class_id")
            .map(|value| value.as_str().ok_or("invalid ally target family")).transpose()?
    } else {
        None
    };
    let flag=|name:&str| -> Result<bool,String> {
        match d.data.predicates.get(name) {
            None=>Ok(true),
            Some(value)=>value.as_bool().ok_or_else(||format!("无法预测: invalid AI target flag {name}")),
        }
    };
    // f4cd22 checks the entire Hero party before target iteration, rather
    // than the already filtered target count; friendly skills skip this.
    if !skill.target.friendly && !flag("can_target_last_hero")?
        && state.actors.iter().filter(|a|a.key.side==Side::Heroes).count()<2 {
        return Ok(vec![])
    }
    let skip_death_door=!flag("can_target_deaths_door")?;
    let skip_stunned=!flag("can_target_stunned")?;
    let target_mask = if state.input_context.boss_rules() && d.kind == "rank_target" {
        let mask = match d.data.rank {
            Some(rank @ 1..=4) => 1 << (rank - 1),
            Some(_) => return Err("invalid rank target".into()),
            None => {
                let field = if skill.target.friendly { "friendly_rank_targets" } else { "enemy_rank_targets" };
                let path = format!("{}/{field}", performer.actor_path);
                let Value::Uint32(mask) = state.properties.value(&performer.document, &path)? else {
                    return Err("Monster rank targets type".into());
                };
                *mask
            }
        };
        if mask > 15 { return Err("Monster rank targets exceed formation".into()); }
        Some(mask)
    } else { None };
    if !skip_death_door && !skip_stunned && family.is_none() && allowed_ranks.is_none()
        && guarded.is_none() && guarding.is_none() && target_mask.is_none() {
        return Ok(targets.to_vec());
    }
    let resolver=Resolver::new(game)?;let mut eligible=vec![];
    for key in targets {
        let actor=state.actors.iter().find(|a|a.key==*key).ok_or("AI desire target absent")?;
        if target_mask.is_some_and(|mask| actor.formation_mask & mask == 0) { continue; }
        if let Some(expected) = guarded {
            if crate::guarding::is_guarded(state, actor)? != expected { continue; }
        }
        if let Some(expected) = guarding {
            if crate::guarding::is_guarding(state, *key)? != expected { continue; }
        }
        if family.is_some_and(|family| !matches_base_class(state, actor, family)) { continue; }
        if allowed_ranks.as_ref().is_some_and(|ranks| !ranks.iter().any(|rank| {
            actor.formation_mask & (1 << (rank - 1)) != 0
        })) { continue; }
        if skip_death_door && crate::monster_life::at_deaths_door(state,actor)? {continue}
        // d53d30 tests the serialized actor/stunned scalar >0, without a
        // Buff-cache update, field write or random call.
        if skip_stunned && resolver.status(state,actor,"stunned")? {continue}
        eligible.push(*key);
    }
    Ok(eligible)
}

pub(crate) fn cooldowns(state: &BattleState, actor: &Actor) -> Result<BTreeMap<u32, u32>, String> {
    let words = |name: &str| -> Result<Vec<u32>, String> {
        match state.properties.value(
            &actor.document,
            &format!("{}/monster_brain/{name}", actor.path),
        )? {
            Value::Words(v) => Ok(v.clone()),
            _ => Err("无法预测: native Monster cooldown vector encoding".into()),
        }
    };
    let keys = words("skill_cooldown_keys")?;
    let values = words("skill_cooldown_values")?;
    if keys.len() != values.len() || keys.windows(2).any(|p| p[0] >= p[1]) {
        return Err("无法预测: native Monster cooldown key/value order or length".into());
    }
    // Live class transitions can preserve a cooldown from the prior form.
    // The map still ticks it, but eligibility only looks up current skills.
    if !state.input_context.boss_rules() && keys.iter().any(|key| {
        !actor
            .definition
            .skills
            .iter()
            .any(|s| dd_data::dson013::hash(&s.id) == *key)
    }) && !(state.steam_qualification.is_some()
        && (actor.definition.mechanics.boss.shifter.is_some()
            || matches!(state.properties.value(&actor.document,
                &format!("{}/previous_monster_class_hp", actor.path)),
                Ok(Value::Float32 { value, .. }) if *value > 0.0)))
    {
        return Err("无法预测: Monster cooldown references an unknown skill".into());
    }
    Ok(keys.into_iter().zip(values).collect())
}
fn authored_skill_id<'a>(state: &BattleState, brain: &Brain, id: &'a str) -> &'a str {
    // The farm brain authors base skill IDs. The content loader aliases the
    // names for the configured data model. Native selection looks up the
    // unaliased IDs against the actor's com_-prefixed skills.
    if state.input_context.boss_rules() && brain.id == "com_crocodile_A" {
        id.strip_prefix("com_").unwrap_or(id)
    } else {
        id
    }
}

fn tick_cooldowns(values: &mut BTreeMap<u32, u32>, selected: u32) -> bool {
    let mut changed = false;
    for (key, value) in values {
        if *key != selected && *value > 0 {
            *value -= 1;
            changed = true;
        }
    }
    changed
}

#[test]
fn empty_selection_ticks_existing_cooldowns_without_installing_a_skill() {
    let mut counts = BTreeMap::from([(1, 0), (4, 1), (7, 2)]);
    assert!(tick_cooldowns(&mut counts, 0));
    assert_eq!(counts, BTreeMap::from([(1, 0), (4, 0), (7, 1)]));
    assert!(!tick_cooldowns(&mut counts, 7));
    assert_eq!(counts[&7], 1);
}

pub(crate) fn update_cooldowns(
    state: &mut BattleState,
    actor: &Actor,
    mut values: BTreeMap<u32, u32>,
    selected: &str,
) -> Result<(), String> {
    // Update the cooldown after skill selection, before target selection.
    // 59f179 ->59f890 applies the same update when granting an override.
    // Existing non-selected positive entries decrement; the selected entry
    // then receives the class cooldown. Zero-valued map entries remain saved.
    let original = values.clone();
    let selected = dd_data::dson013::hash(selected);
    tick_cooldowns(&mut values, selected);
    let brain = actor
        .definition
        .mechanics
        .brain
        .as_ref()
        .ok_or("Monster brain absent")?;
    for c in &brain.skill_cooldowns {
        if dd_data::dson013::hash(authored_skill_id(state, brain, &c.combat_skill_id)) == selected {
            values.insert(selected, c.amount);
        }
    }
    if values == original {
        return Ok(());
    }
    save_cooldowns(state, actor, &values)
}

pub(crate) fn save_cooldowns(
    state: &mut BattleState, actor: &Actor, values: &BTreeMap<u32, u32>,
) -> Result<(), String> {
    // A first cooldown appends a map entry. Use the typed tree writer so the
    // two vector payloads and their offsets grow together in both SaveBattle
    // copies; fixed-length primitive overrides cannot represent that change.
    let path = format!("{}/monster_brain", actor.path);
    let mut saved = state.properties.subtree(&actor.document, &path)?;
    saved
        .at_mut("skill_cooldown_keys")?
        .set(Value::Words(values.keys().copied().collect()))?;
    saved
        .at_mut("skill_cooldown_values")?
        .set(Value::Words(values.values().copied().collect()))?;
    state
        .properties
        .replace_subtree(&actor.document, &path, saved)
}
fn target_desire_weights(
    state: &BattleState, resolver: &Resolver<'_>, actor: &Actor, skill: &Skill,
    d: &Desire, desire_keys: &[ActorKey],
) -> Result<Vec<f32>, String> {
    let w = weight(d, true, state.context.round)?;
    if ![
        "random_target",
        "marked_target",
        "stunned_target",
        "stress_target",
        "resistance_target",
        "health_target",
        "ally_class_target",
        "guard_target",
        "rank_target",
        "vampire_target",
        "fill_ally_captor_empty_target",
        "actor_dot_target",
        "trinket_target",
    ]
    .contains(&d.kind.as_str())
    {
        return Err(format!("无法预测: Monster target desire {}", d.kind));
    }
    let mut local_weights=vec![0.0f32;desire_keys.len()];
    if d.kind == "trinket_target" {
        let id = d.data.predicates["trinket_id"].as_str().ok_or("missing target trinket ID")?;
        for key in desire_keys {
            let owner = state.actors.iter().find(|unit| unit.key == *key)
                .ok_or("AI equipped-trinket target absent")?;
            for slot in crate::trinket_events::matching_slots(state, owner, id)? {
                // 49fc18 writes the weight using the equipped item slot
                // (EBX), while 49fb4b uses R14 for the candidate index.
                if let Some(weight) = local_weights.get_mut(slot) {
                    *weight += w;
                }
            }
        }
        return Ok(local_weights);
    }
    if d.kind == "resistance_target" || d.kind=="health_target" {
        //488a30 calls489b10 once per desire. In contrast488570 loops
        //over candidates for stress targeting. Equal metric values retain
        //the first index; resistance adds w only once to that index.
        let mut extreme = if d.data.is_greater_comparison {
            0.0
        } else {
            f32::MAX
        };
        let mut best = None;
        for (at, key) in desire_keys.iter().enumerate() {
            let target = state
                .actors
                .iter()
                .find(|a| a.key == *key)
                .ok_or("AI resistance target absent")?;
            let value=if d.kind=="health_target" {
                // Linuxa07690 uses max(0,currentHP/currentMaximumHP).
                // The ordinary Monster component refuses Hero ratios.
                resolver.ai_hp_fraction(state,target)?
            }else{
                let kind=d.data.predicates.get("resistance_type_id").and_then(|v|v.as_str()).ok_or("无法预测: AI resistance type absent")?;
                resolver.ai_hero_resistance(state, actor, target, skill, kind)?
            };
            if if d.data.is_greater_comparison {
                value > extreme
            } else {
                value < extreme
            } {
                extreme = value;
                best = Some(at);
            }
        }
        if let Some(at) = best {
            local_weights[at] += w;
        }
        return Ok(local_weights);
    }
    if d.kind == "stress_target" {
        //488570 repeats489b10 for every eligible candidate, each time
        // adding to the first strict extreme across the entire vector.
        // Ties do not share the weight. A greater comparison starts at0.
        let mut extreme = if d.data.is_greater_comparison {
            0.0
        } else {
            f32::MAX
        };
        let mut best = None;
        for (at, key) in desire_keys.iter().enumerate() {
            let a = state
                .actors
                .iter()
                .find(|a| a.key == *key)
                .ok_or("stress target absent")?;
            let stress = state
                .properties
                .float(&a.document, &format!("{}/m_Stress", a.path))?;
            if if d.data.is_greater_comparison {
                stress > extreme
            } else {
                stress < extreme
            } {
                extreme = stress;
                best = Some(at);
            }
        }
        for key in desire_keys {
            let a = state
                .actors
                .iter()
                .find(|a| a.key == *key)
                .ok_or("stress target absent")?;
            let eligible = if hero_flag(state, a, "affliction_type_id")? {
                d.data.can_target_afflicted
            } else if hero_flag(state, a, "virtue_type_id")? {
                d.data.can_target_virtued
            } else {
                d.data.can_target_not_overstressed
            };
            if eligible {
                if let Some(at) = best {
                    local_weights[at] += w;
                }
            }
        }
    } else {
        for (key, local) in desire_keys.iter().zip(&mut local_weights) {
            let target = state
                .actors
                .iter()
                .find(|a| a.key == *key)
                .ok_or("AI target absent")?;
            let qualifies = match d.kind.as_str() {
                "vampire_target" => target.hero.is_some() && resolver.hero_vampire(state, target)?,
                "actor_dot_target" => {
                    let id = d.data.predicates["actor_dot_entry_id"].as_str().ok_or("missing actor DOT desire ID")?;
                    let mut matched = false;
                    let path = format!("{}/actor_dot", target.actor_path);
                    for entry in state.properties.children(&target.document, &path)? {
                        matched |= state.properties.value(&target.document, &format!("{path}/{entry}/entry_id"))?
                            == &Value::Uint32(dd_data::dson013::hash(id));
                    }
                    matched
                }
                "stunned_target" => resolver.status(state, target, "stunned")?,
                "marked_target" => resolver.status(state, target, "tagged")?,
                _ => true,
            };
            if qualifies {
                *local += w;
            }
        }
    }
    Ok(local_weights)
}

/// 59ef17–59f070 tests each compatible target desire independently and
/// requires a positive sum before the brain grants an override initiative.
pub(crate) fn bonus_targets_available(
    state: &BattleState, game: &GameData, actor: &Actor, skill_id: &str,
) -> Result<bool, String> {
    let skill = actor.definition.skills.iter().find(|skill| skill.id == skill_id)
        .ok_or("original bonus skill not present in the class")?;
    let brain = actor.definition.mechanics.brain.as_ref().ok_or("Monster bonus brain absent")?;
    let targets = targets(state, game, actor, skill)?;
    let resolver = Resolver::new(game)?;
    for desire in &brain.target_selection_desires {
        if !desire.data.specific_combat_skill_id.is_empty() && desire.data.specific_combat_skill_id != skill_id {
            continue;
        }
        if skill.target.friendly && !desire.data.is_friendly_target_desire
            || !skill.target.friendly && !desire.data.is_enemy_target_desire
        {
            continue;
        }
        let eligible = desire_targets(state, game, actor, desire, skill, &targets)?;
        let weights = target_desire_weights(state, &resolver, actor, skill, desire, &eligible)?;
        if weights.into_iter().sum::<f32>() > 0.0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn hero_flag(state: &BattleState, actor: &Actor, field: &str) -> Result<bool, String> {
    match state
        .properties
        .value(&actor.document, &format!("{}/{field}", actor.path))?
    {
        Value::String(value) => Ok(!value.is_empty()),
        _ => Err("无法预测: native Hero trait encoding".into()),
    }
}
fn first_initiative_gate(state: &BattleState, required: bool) -> Result<bool, String> {
    if !required {
        return Ok(true);
    }
    let actor = state.current_actor()?.key;
    let uses = state.input_context.hero_skill_uses.as_ref()
        .ok_or("first-initiative AI requires current-round action history")?;
    // Steam 49e2bd..49e306 checks the current round and performer GUID
    // in the already-recorded skill history, not the initiative queue.
    Ok(!uses.iter().any(|action| action.round == state.context.round
        && action.actor.is_some_and(|source| source.guid == actor.guid)))
}

fn count_gate(state: &BattleState, game: &GameData, d: &Desire, performing: u32) -> Result<bool, String> {
    let resolver = Resolver::new(game)?;
    let performer = state.current_actor()?;
    let mut heroes = 0;
    let mut marked = 0u32;
    let mut unstunned = 0;
    let mut virtued = 0u32;
    for actor in state.actors.iter().filter(|a| a.key.side == Side::Heroes) {
        heroes += 1;
        marked += u32::from(resolver.status(state, actor, "tagged")?);
        unstunned += u32::from(!resolver.status(state, actor, "stunned")?);
        virtued += u32::from(hero_flag(state, actor, "virtue_type_id")?);
    }
    let mut guarded = 0u32;
    let mut unguarded = 0;
    let mut monster_size = 0u32;
    let mut monsters = 0u32;
    if d.data.predicates.keys().any(|k| k.starts_with("guarded_monsters_") || k.starts_with("monsters_")
        || k == "non_guard_monsters_min") {
        for actor in state.actors.iter().filter(|a| a.key.side == Side::Monsters) {
            let is_guarded = crate::guarding::is_guarded(state, actor)?;
            guarded += u32::from(is_guarded);
            if d.data.predicates.contains_key("non_guard_monsters_min") && !is_guarded
                && !crate::guarding::is_guarding(state, actor.key)? {
                unguarded += 1;
            }
            if actor.hero.is_some() && (state.input_context.boss_rules() || state.steam_qualification.is_some()) {
                monster_size += actor.formation_mask.count_ones();
                continue;
            }
            let doc = game.monster_document_ref(&actor.class)?;
            let rows = doc.records_keyed("battle_modifier").collect::<Vec<_>>();
            if rows.len() > 1 || rows.is_empty() && !state.input_context.boss_rules() {
                return Err("无法预测: Monster brain size qualification absent/ambiguous".into());
            }
            let counts = match rows.first().and_then(|row| row.param("does_count_as_monster_size_for_monster_brain")) {
                None => true,
                Some(_) => match dd_data::combat::text(rows[0], "does_count_as_monster_size_for_monster_brain")? {
                    "True" | "true" => true, "False" | "false" => false,
                    _ => return Err("无法预测: invalid Monster brain size flag".into()),
                }
            };
            if counts {
                monster_size += actor.formation_mask.count_ones();
                monsters += 1;
            }
        }
    }
    if d.kind == "performer_dot_skill" {
        let flags = &d.data.predicates;
        let mut statuses = Vec::new();
        for (key, status) in [("has_bleed", "bleeding"), ("has_poison", "poisoned")] {
            if flags.get(key).and_then(|flag| flag.as_bool()) == Some(true) {
                statuses.push(resolver.status(state, performer, status)?);
            }
        }
        let all = flags.get("has_all_dots").and_then(|flag| flag.as_bool()).unwrap_or(false);
        if statuses.is_empty() || !(if all { statuses.iter().all(|ok| *ok) } else { statuses.contains(&true) }) {
            return Ok(false);
        }
    }
    for (name, value) in &d.data.predicates {
        match name.as_str() {
            "ally_base_class_id" | "per_round_chance" | "has_bleed" | "has_poison" | "has_all_dots" => continue,
            "is_valid_when_corpse_enabled" => {
                let enabled = match state.properties.value("persist.game.json", "/base_root/profile_options/values/corpses")? {
                    Value::Words(words) if words.as_slice() == [0] => false,
                    Value::Words(words) if words.as_slice() == [1] => true,
                    _ => return Err("无法预测: live corpse option encoding".into()),
                };
                if enabled && !value.as_bool().ok_or("invalid corpse AI flag")? { return Ok(false); }
                continue;
            }
            "is_guarded" | "is_guarding" => {
                let actual = if name == "is_guarded" {
                    crate::guarding::is_guarded(state, performer)?
                } else {
                    crate::guarding::is_guarding(state, performer.key)?
                };
                if actual != value.as_bool().ok_or("invalid performer guard flag")? { return Ok(false); }
                continue;
            }
            _ => (),
        }
        if name == "first_initiative_only" {
            let required = value.as_bool().ok_or("invalid first-initiative AI flag")?;
            if !first_initiative_gate(state, required)? {
                return Ok(false);
            }
            continue;
        }
        if name.starts_with("performer_health_ratio_") {
            //47f83a/47f8bd converts JSON double bounds to f32.487d80
            //compares max(0, currentHP/currentMaximumHP), inclusively.
            let bound = value
                .as_f64()
                .ok_or("无法预测: Monster health ratio threshold")? as f32;
            if !bound.is_finite() {
                return Err("无法预测: nonfinite Monster health ratio threshold".into());
            }
            let actor = state.current_actor()?;
            let ratio = resolver.ai_hp_fraction(state, actor)?;
            if if name.ends_with("_min") {
                ratio < bound
            } else {
                ratio > bound
            } {
                return Ok(false);
            }
            continue;
        }
        let count = match name.as_str() {
            "performing_turn_min" | "performing_turn_max" => performing,
            "performer_rounds_in_rank_min" => match state.properties.value(&performer.document,
                &format!("{}/rounds_in_ranks", performer.actor_path))? {
                Value::Uint32(rounds) => *rounds,
                _ => return Err("invalid performer rank history".into()),
            },
            "marked_heroes_min" | "marked_heroes_max" => marked,
            "non_marked_heroes_min" => heroes - marked,
            "non_stunned_heroes_min" => unstunned,
            "virtued_heroes_min" | "virtued_heroes_max" => virtued,
            "guarded_monsters_min" | "guarded_monsters_max" => guarded,
            "non_guard_monsters_min" => unguarded,
            "monsters_size_min" | "monsters_size_max" => monster_size,
            // The native count filter is shared by all Monster brains.
            "monsters_min" | "monsters_max" if state.steam_qualification.is_some()
                || state.input_context.boss_rules()
                || crate::reinforcements::collector_head(state, performer) => monsters,
            // Native e02c0a checks both bounds against the length of the
            // current Hero vector, independently of the performer's class.
            "heroes_min" | "heroes_max" => heroes,
            "control_count_min" | "control_count_max" if state.input_context.boss_rules() =>
                state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_some()).count() as u32,
            "deaths_door_heroes_min" | "deaths_door_heroes_max"
            | "non_deaths_door_heroes_min" | "non_deaths_door_heroes_max" => {
                // Native e02b40 uses Hero::AtDeathsDoor and counts both
                // sides of that predicate over the same Hero vector.
                let count_at_door = name.starts_with("deaths_door_");
                let mut count = 0;
                for actor in state.actors.iter().filter(|actor| actor.key.side == Side::Heroes) {
                    count += u32::from(crate::monster_life::at_deaths_door(state, actor)? == count_at_door);
                }
                count
            }
            "target_stress_heroes_min" => {
                let minimum = dd_data::ai::number(d, "target_stress_min").ok_or("missing target stress threshold")? as f32;
                let mut count = 0;
                for hero in state.actors.iter().filter(|actor| actor.key.side == Side::Heroes) {
                    let stress = state.properties.float(&hero.document, &format!("{}/m_Stress", hero.path))?;
                    count += u32::from(stress >= minimum && !crate::lifecycle::hero_is_dead(state, hero)?);
                }
                count
            }
            "non_actor_dot_heroes_min" | "non_actor_dot_heroes_max" => {
                let mut count = 0;
                for hero in state.actors.iter().filter(|actor| actor.key.side == Side::Heroes) {
                    let dot = format!("{}/actor_dot", hero.actor_path);
                    count += u32::from(state.properties.children(&hero.document, &dot)?.is_empty()
                        && !crate::lifecycle::hero_is_dead(state, hero)?);
                }
                count
            }
            _ => return Err(format!("无法预测: Monster count predicate {name}")),
        };
        let bound = value
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or("无法预测: Monster count threshold")?;
        if if name.ends_with("_min") {
            count < bound
        } else {
            count > bound
        } {
            return Ok(false);
        }
    }
    Ok(true)
}
// Linux e037e0/e03a10 compare the base-class hash of another Monster.
// These callbacks add one weight, do not draw RNG, and do not test HP.
pub(crate) fn base_class_hash(state: &BattleState, actor: &Actor) -> u32 {
    state.input_context.monster_base_class_hashes.get(&actor.class).copied()
        .unwrap_or_else(|| dd_data::dson013::hash(&actor.definition.mechanics.family))
}

pub(crate) fn matches_base_class(state: &BattleState, actor: &Actor, wanted: &str) -> bool {
    base_class_hash(state, actor) == dd_data::dson013::hash(wanted)
}

fn ally_gate(state: &BattleState, game: &GameData, performer: &Actor, d: &Desire) -> Result<bool,String> {
    let wanted=d.data.predicates.get("ally_base_class_id").and_then(|v|v.as_str())
        .filter(|v|!v.is_empty()).ok_or("无法预测: Monster ally base-class predicate absent/invalid")?;
    if state.steam_qualification.is_some() && state.route_loot.is_some() {
        // 49ce30/49cf90 compare the occupied Monster's Class+0xd0
        // directly, independent of its class suffix or its current HP.
        let found = state.actors.iter().any(|other| other.key.side == performer.key.side
            && other.key != performer.key && other.hero.is_none() && matches_base_class(state, other, wanted));
        // The ordinary selection path applies the common count gate below.
        return Ok(found == (d.kind == "ally_alive_skill"));
    }
    let mut matching=false;
    let needs_count=d.data.predicates.keys().any(|k|matches!(k.as_str(),"monsters_min"|"monsters_max"));
    let mut count=0u32;
    for other in state.actors.iter().filter(|a|a.key.side==Side::Monsters
        && !(a.hero.is_some() && (state.input_context.boss_rules() || state.steam_qualification.is_some()))) {
        if needs_count {
            // e02844 gates both count and size with Class+fb2. The count
            // itself increments once; it is not formation-mask popcount.
            let doc=game.monster_document_ref(&other.class)?;
            let rows=doc.records_keyed("battle_modifier").collect::<Vec<_>>();
            if rows.len()!=1{return Err("无法预测: Monster ally count qualification absent/ambiguous".into())}
            let enabled=match rows[0].param("does_count_as_monster_size_for_monster_brain") {
                None=>true,
                Some(_)=>match dd_data::combat::text(rows[0],"does_count_as_monster_size_for_monster_brain")? {
                    "True"|"true"=>true,"False"|"false"=>false,
                    _=>return Err("无法预测: invalid Monster ally count flag".into()),
                },
            };
            count+=u32::from(enabled);
        }
        if other.key==performer.key {continue}
        // d9fd83 truncates a CreateVariant ID at length-2; the frozen
        // source folder family must independently agree. Other creation
        // paths remain unqualified, including arbitrary underscored IDs.
        let (base,variant)=other.class.rsplit_once('_').ok_or("无法预测: Monster ally nonvariant class")?;
        if (!matches!(variant,"A"|"B"|"C") && !((state.input_context.boss_rules() || crate::guarding::steam_guard_rules(state)) && variant == "D"))
            || base!=other.definition.mechanics.family {
            return Err("无法预测: Monster ally base-class creation path not aligned".into())
        }
        matching|=dd_data::dson013::hash(base)==dd_data::dson013::hash(wanted);
    }
    for name in ["monsters_min","monsters_max"] {
        if let Some(value)=d.data.predicates.get(name) {
            let bound=value.as_u64().and_then(|v|u32::try_from(v).ok()).ok_or("无法预测: Monster ally count threshold")?;
            if if name.ends_with("_min"){count<bound}else{count>bound}{return Ok(false)}
        }
    }
    Ok(if d.kind=="ally_alive_skill"{matching}else{!matching})
}
fn pick(
    state: &mut BattleState,
    weights: &[f32],
    label: impl std::fmt::Display,
) -> Result<usize, String> {
    let mut sum = 0.0f32;
    let entries = weights
        .iter()
        .enumerate()
        .filter(|(_, w)| **w > 0.0)
        .map(|(i, w)| {
            sum += *w;
            (i, *w)
        })
        .collect::<Vec<_>>();
    if entries.is_empty() || !sum.is_finite() {
        return Err("无法预测: empty/invalid Monster weighted choice".into());
    }
    let roll = state
        .rng
        .draw("Battle", label, Call::Uniform)?
        .parse::<f32>()
        .map_err(|e| e.to_string())?;
    let sample = sum * roll;
    let mut cumulative = 0.0f32;
    for (i, w) in &entries {
        cumulative += w;
        if cumulative > sample {
            return Ok(*i);
        }
    }
    Ok(entries.last().unwrap().0)
}
pub(crate) fn targets(
    state: &BattleState,
    game: &GameData,
    actor: &Actor,
    skill: &Skill,
) -> Result<Vec<ActorKey>, String> {
    let controlled = state.input_context.steam_boss_rules && actor.hero.is_some();
    // Native581b26/581b2c and581ce6/581cec intersect Skill+3a4 with
    // Actor+1018. A size-two actor can launch from either occupied rank.
    if !skill
        .launch
        .iter()
        .any(|rank| actor.formation_mask & (1 << (*rank - 1)) != 0)
    {
        // Native466700/581b1d and Linux HasAttacksUsableAnyPosition
        // override the mask when any Buff ID starts with this marker.
        // Do not infer its absence from stat type, duration or rule flags.
        if controlled {
            // 5aa9eb uses the same launch override as the Hero's own turn.
            if !Resolver::new(game)?.route_rank_overrides(state, actor)?.launch.known()
                .ok_or("controlled Hero launch override unavailable")?
            {
                return Ok(vec![]);
            }
        } else {
            for id in state.properties.children(&actor.document,&format!("{}/buff_group",actor.actor_path))? {
                match state.properties.value(&actor.document,&format!("{}/buff_group/{id}/id",actor.actor_path))? {
                    Value::String(name) if name.starts_with("ATTACKS_ANY_LAUNCH_RANK")=>
                        return Err("无法预测: Monster any-launch-rank qualification".into()),
                    Value::String(_)=>(),
                    _=>return Err("无法预测: Monster launch override Buff identity".into()),
                }
            }
            return Ok(vec![]);
        }
    }
    if skill.target.random && (!controlled || skill.target.friendly)
        || skill.tactical.extra_targets_count != 0 && (skill.target.friendly || skill.target.multi)
    {
        return Err(format!("无法预测: Monster special target eligibility {} / {}: random={}, extra={}",actor.class,skill.id,skill.target.random,skill.tactical.extra_targets_count));
    }
    // A movement-only skill with an empty mask can select its performer.
    // Keep it in the ordinary skill and target desire tables.
    if skill.target.ranks.is_empty(){
        if skill.target.friendly && (state.input_context.boss_rules()
            || crate::monster_eligibility::steam_targetless_movement(state, actor, skill)
            || crate::reinforcements::corpse_bonus_summon(state, game, actor, skill)?
            || crate::reinforcements::collector_call(state, actor, skill)) {
            // Battle's targetless NPC dispatch uses the performing actor as
            // the target, so the attached performer-effect can run normally.
            return Ok(vec![actor.key]);
        }
        return Err(format!("无法预测: reachable targetless Monster AI skill eligibility/dispatch not aligned: {} / {}",actor.class,skill.id));
    }
    if skill.target.friendly {
        return if skill.id=="octo_guard" || state.input_context.boss_rules() && skill.id=="shield_defend"
            || crate::reinforcements::collector_head(state, actor) && skill.id=="head_guard"
            || crate::guarding::steam_snake_guard(state, actor, skill)
            || actor.hero.is_none() && crate::guarding::steam_plain_guard(state, game, skill)? {
                crate::guarding::targets(state,game,actor,skill)
            }
            else{crate::monster_eligibility::friendly_targets(state,game,actor,skill)};
    }
    let resolver = Resolver::new(game)?;
    let mut result = vec![];
    for target in state.actors.iter().filter(|a| a.key.side == Side::Heroes) {
        if crate::lifecycle::hero_is_dead(state, target)? {
            if actor.hero.is_some() && state.input_context.steam_boss_rules {
                continue;
            }
            return Err("无法预测: Monster targets at death door".into());
        }
        if skill
            .target
            .ranks
            .iter()
            .any(|r| target.formation_mask & (1 << (*r - 1)) != 0)
        {
            if skill.tactical.requires_burning && !resolver.status(state, target, "burning")? {
                continue;
            }
            if !skill.ignore_stealth && resolver.status(state, target, "stealthed")? {
                // d6a850 handles single-target stealth; f4cab0 separately
                // filters multi-target *centers*. Keep the later attack
                // vector expansion unchanged, including secondary targets.
                // Actor ignore-stealth Buffs need their own active-context
                // proof and remain explicitly unsupported on this new path.
                if resolver.has_ignore_stealth_buff(state,actor)? {
                    return Err("无法预测: AI stealth with performer ignore-stealth Buff".into());
                }
                if resolver.ai_positive_stealth(state,target)? {continue;}
            }
            result.push(target.key);
        }
    }
    Ok(result)
}
pub(crate) fn mode_allows(state: &BattleState, actor: &Actor, skill: &Skill) -> Result<bool, String> {
    //583a4c..583a9e runs before cooldowns or targets. An excluded mode's
    //unimplemented extra-target/friendly/etc. fields are never evaluated.
    if skill.tactical.valid_modes.is_empty() {
        return Ok(true);
    }
    let mode = match state.properties.value(
        &actor.document,
        &format!("{}/current_mode_id", actor.actor_path),
    )? {
        Value::Uint32(mode) => *mode,
        _ => return Err("无法预测: Monster current mode encoding".into()),
    };
    Ok(skill
        .tactical
        .valid_modes
        .iter()
        .any(|id| dd_data::dson013::hash(id) == mode))
}
pub fn select(state: &mut BattleState, game: &GameData) -> Result<Choice, String> {
    select_or_pass(state, game)?.ok_or_else(|| "无法预测: Monster turn has no selected skill".into())
}

pub(crate) fn select_or_pass(state: &mut BattleState, game: &GameData) -> Result<Option<Choice>, String> {
    if state.steam_qualification.is_some() && state.context.phase == 17 {
        crate::daze::prepare_turn(state)?;
    }
    let actor = state.current_actor()?.clone();
    if actor.key.side != Side::Monsters
        || actor.is_corpse()
            && !(state.input_context.boss_rules() && actor.definition.mechanics.lifecycle.turns > 0
                && !actor.definition.skills.is_empty())
        || (state.hp(actor.key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, &actor))
    {
        return Err("无法预测: Monster choice outside living Monster turn".into());
    }
    if ![17, 25].contains(&state.context.phase) {
        return Err("无法预测: Monster choice component phase".into());
    }
    if state.steam_qualification.is_none() && game
        .effects
        .records
        .iter()
        .any(|r| r.param("daze").is_some())
    {
        return Err("无法预测: Monster Daze timer input absent".into());
    }
    // Steam ActorDot is advanced by finish_turn after a recorded skill use.
    if state.steam_qualification.is_none() && !state
        .properties
        .children(&actor.document, &format!("{}/actor_dot", actor.actor_path))?
        .is_empty()
    {
        return Err("无法预测: pending Monster Actor DOT".into());
    }
    for other in state.actors.iter() {
        for id in state
            .properties
            .children(&other.document, &format!("{}/buff_group", other.actor_path))?
        {
            let p = format!("{}/buff_group/{id}", other.actor_path);
            if state.context.phase == 17 && state
                .properties
                .value(&other.document, &format!("{p}/source"))?
                == &Value::Uint32(13)
                && state
                    .properties
                    .value(&other.document, &format!("{p}/source_guid"))?
                    == &Value::Uint32(actor.key.guid)
                && state
                    .properties
                    .value(&other.document, &format!("{p}/duration_type"))?
                    == &Value::String("before_turn".into())
            {
                return Err("无法预测: pending Monster caster-linked duration".into());
            }
        }
    }
    let performing = match state.properties.value(
        &actor.document,
        &format!("{}/performing_turn", actor.actor_path),
    )? {
        Value::Uint32(n) => {
            if state.context.phase == 17 {
                n.checked_add(1).ok_or("Monster performing-turn overflow")?
            } else {
                *n
            }
        }
        _ => return Err("invalid native Monster performing-turn counter".into()),
    };
    let slot = &state.queue[state.context.cursor as usize];
    // Ordinary size-two choice is covered by fixed T4 ordinal12. Larger
    // bodies and malformed/noncontiguous masks remain outside this proof.
    // Movement and special skill/brain branches have their own refusals.
    let size = actor.definition.size;
    let formation = actor.formation_mask;
    let skill_override = slot.skill_override;
    let corpse_bonus = crate::initiative::supports_corpse_bonus(state, &actor);
    let live_bonus = (state.input_context.boss_rules() || corpse_bonus
        || crate::initiative::registered_bonus_slot(state, &actor)) && state.context.phase == 25;
    if (!live_bonus && (slot.is_bonus != 0 || skill_override != 0))
        || (slot.is_bonus == 0 && skill_override != 0)
        || !(1..=if state.input_context.boss_rules() || state.steam_qualification.is_some() { 4 } else { 2 }).contains(&size)
        || formation == 0
        || formation & !15 != 0
        || formation.count_ones() != u32::from(size)
        || formation >> formation.trailing_zeros() != (1 << size) - 1
    {
        return Err("无法预测: Monster bonus/override/size choice".into());
    }
    for key in ["controlling_actor_guid", "controlling_duration"] {
        if state
            .properties
            .value(&actor.document, &format!("{}/{key}", actor.actor_path))?
            != &Value::Uint32(0)
        {
            return Err("无法预测: controlled Monster choice".into());
        }
    }
    let brain = actor.definition.mechanics.brain.as_ref().ok_or("无法预测: Monster brain absent")?;
    let authored_bonus_override = live_bonus && slot.is_bonus != 0 && skill_override != 0
        && brain.bonus_initiative_desires.iter().any(|desire| {
            desire.get("data").and_then(|data| data.get("combat_skill_id_override")).and_then(|id| id.as_str())
                .is_some_and(|id| dd_data::dson013::hash(id) == skill_override)
        });
    // Phase 17 routes every existing bonus slot directly to phase 24.
    // Stun eligibility belongs to bonus scheduling, not the executed skill.
    if !(live_bonus && slot.is_bonus != 0)
        && state.properties.float(&actor.document, &format!("{}/stunned", actor.actor_path))? > 0.0
    {
        return Err("无法预测: stunned Monster choice".into());
    }
    // A before-turn duration could change eligibility/marks. The isolated
    // component refuses that unfinished boundary rather than skipping it.
    for id in state
        .properties
        .children(&actor.document, &format!("{}/buff_group", actor.actor_path))?
    {
        let prefix = format!("{}/buff_group/{id}", actor.actor_path);
        if state.context.phase == 17 && state
            .properties
            .value(&actor.document, &format!("{prefix}/duration_type"))?
            == &Value::String("before_turn".into())
        {
            return Err("无法预测: pending Monster before-turn Buff event".into());
        }
    }
    if !brain.bonus_initiative_desires.is_empty() && !live_bonus {
        return Err("无法预测: Monster cooldown/bonus state".into());
    }
    let mut cooldowns = cooldowns(state, &actor)?;
    // The native -1 exit reaches the common cooldown update with hash zero.
    // Only a failed skill selection gets this tick. A later failed target
    // selection has already charged the chosen skill.
    let no_skill = |state: &mut BattleState, counts: &mut BTreeMap<u32, u32>| {
        if state.steam_qualification.is_some() && !authored_bonus_override && tick_cooldowns(counts, 0) {
            save_cooldowns(state, &actor, counts)?;
        }
        Ok(None)
    };
    let candidates = actor
        .definition
        .skills
        .iter()
        .map(|s| {
            if skill_override != 0 && dd_data::dson013::hash(&s.id) != skill_override {
                return Ok(Vec::new());
            }
            if !mode_allows(state, &actor, s)?
                || !crate::monster_eligibility::battle_valid(state,game,&actor,s)?
                || skill_override == 0 && cooldowns
                    .get(&dd_data::dson013::hash(&s.id))
                    .copied()
                    .unwrap_or(0)
                    > 0
            {
                Ok(vec![])
            } else {
                targets(state, game, &actor, s)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let valid = candidates
        .iter()
        .enumerate()
        .filter_map(|(i, t)| (!t.is_empty()).then_some(i))
        .collect::<Vec<_>>();
    if valid.is_empty() {
        return no_skill(state, &mut cooldowns);
    }
    let mut weights = vec![0.0f32; valid.len()];
    // Native48280e initializes BrainClass+44 to1. Only an explicit source
    // member overrides it;5818ad skips desire evaluation and its RNG then.
    let skill_desires_skipped =
        valid.len() == 1 && brain.ignore_desires_on_single_valid_skill.unwrap_or(true);
    let selected = if skill_desires_skipped {
        0
    } else {
        for d in &brain.skill_selection_desires {
            if state.input_context.boss_rules() && !d.data.combat_skill_id.is_empty()
                && !valid.iter().any(|index| actor.definition.skills[*index].id == d.data.combat_skill_id) {
                continue;
            }
            let w = weight(d, false, state.context.round)?;
            if ![
                "random_skill",
                "specific_skill",
                "preferred_skill",
                "performing_turn_skill",
                "heal_skill",
                "effect_key_status_skill",
                "stun_skill",
                "ally_alive_skill",
                "ally_dead_skill",
                "fill_ally_captor_empty_skill",
                "ally_hp_ratio_skill",
                "performer_guard_skill",
                "performer_dot_skill",
            ]
            .contains(&d.kind.as_str())
            {
                return Err(format!("无法预测: Monster skill desire {}", d.kind));
            }
            if d.kind == "preferred_skill" {
                if let Some(preferred) = actor.definition.mechanics.preferred_skill {
                    if preferred >= actor.definition.skills.len() {
                        return Err("无法预测: Monster preferred skill index outside skill table".into());
                    }
                    if let Some(at) = valid.iter().position(|index| *index == preferred) {
                        weights[at] += w;
                    }
                }
                continue;
            }
            if ["ally_alive_skill","ally_dead_skill"].contains(&d.kind.as_str()) && !ally_gate(state,game,&actor,d)? {
                continue;
            }
            if d.kind == "ally_hp_ratio_skill" {
                let family = d.data.predicates["ally_base_class_id"].as_str().ok_or("missing HP desire ally family")?;
                let low = dd_data::ai::number(d, "hp_ratio_min").ok_or("missing ally HP minimum")? as f32;
                let high = dd_data::ai::number(d, "hp_ratio_max").ok_or("missing ally HP maximum")? as f32;
                let resolver = Resolver::new(game)?;
                let mut eligible = false;
                for ally in state.actors.iter().filter(|ally| ally.key.side == actor.key.side && ally.key != actor.key
                    && matches_base_class(state, ally, family))
                {
                    eligible |= (low..=high).contains(&resolver.ai_hp_fraction(state, ally)?);
                }
                if !eligible { continue; }
            }
            if d.kind == "performing_turn_skill" && d.data.performing_turn != Some(performing) {
                continue;
            }
            if ["specific_skill", "performing_turn_skill", "heal_skill", "ally_alive_skill",
                "ally_dead_skill", "performer_guard_skill", "performer_dot_skill"].contains(&d.kind.as_str())
                && !count_gate(state, game, d, performing)?
            {
                continue;
            }
            let resolver = Resolver::new(game)?;
            if d.kind == "fill_ally_captor_empty_skill" {
                if let Some(value) = d.data.predicates.get("first_initiative_only") {
                    let required = value.as_bool().ok_or("invalid first-initiative captor AI flag")?;
                    if !first_initiative_gate(state, required)? {
                        continue;
                    }
                }
                let has_captor = state.actors.iter().any(|target| target.definition.mechanics.boss.empty
                    .as_ref().is_some_and(|def| def.performer == actor.definition.mechanics.family));
                if has_captor {
                    for (at, index) in valid.iter().enumerate() {
                        let skill = &actor.definition.skills[*index];
                        if skill.effects.iter().any(|effect| {
                            game.effect_source(&effect.name).is_ok_and(|raw| raw.param("capture").is_some())
                        }) && !desire_targets(state, game, &actor, d, skill, &candidates[*index])?.is_empty() {
                            weights[at] += w;
                        }
                    }
                }
                continue;
            }
            if d.kind=="heal_skill" {
                let threshold=d.data.hp_ratio_threshold.ok_or("无法预测: Monster heal desire HP threshold absent")? as f32;
                if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold){return Err("无法预测: Monster heal desire HP threshold bounds".into())}
                for (at,index) in valid.iter().enumerate(){
                    let s=&actor.definition.skills[*index];
                    if !s.heal.is_some_and(|range|range[0]>0){continue}
                    if !s.target.friendly{return Err("无法预测: Monster heal desire for hostile healing skill".into())}
                    let mut injured=false;
                    for key in &candidates[*index]{
                        let target=state.actors.iter().find(|a|a.key==*key).ok_or("Monster healing target absent")?;
                        injured|=resolver.ai_hp_fraction(state,target)?<threshold;
                    }
                    // Native heal_skill resets the existing weight to zero
                    // when no valid target lies strictly below its threshold.
                    if injured{weights[at]+=w}else{weights[at]=0.0}
                }
                continue;
            }
            if d.kind == "effect_key_status_skill" {
                let status = d
                    .data
                    .predicates
                    .get("effect_key_status")
                    .and_then(|v| v.as_str())
                    .ok_or("无法预测: missing AI effect key status")?;
                if status != "tagged" {
                    return Err("无法预测: AI effect key status outside tagged".into());
                }
                let mut best = None;
                let mut best_count = 0;
                for (at, index) in valid.iter().enumerate() {
                    let s = &actor.definition.skills[*index];
                    if !s.effects.iter().any(|e| {
                        e.conditions
                            .iter()
                            .any(|c| matches!(c,dd_data::combat::Condition::Status(v) if v==status))
                    }) {
                        continue;
                    }
                    let mut count = 0;
                    for key in &candidates[*index] {
                        let target = state
                            .actors
                            .iter()
                            .find(|a| a.key == *key)
                            .ok_or("AI effect-status target absent")?;
                        if resolver.status(state, target, status)? {
                            count += 1;
                        }
                    }
                    if s.target.multi != state.input_context.boss_rules() {
                        count = count.min(1);
                    }
                    // Native48608f retains the first strict maximum, then
                    //486103 adds this desire to that single skill only.
                    if count > best_count {
                        best = Some(at);
                        best_count = count;
                    }
                }
                if let Some(at) = best {
                    weights[at] += w;
                }
                continue;
            }
            if d.kind == "stun_skill" {
                let heroes = state
                    .actors
                    .iter()
                    .filter(|a| a.key.side == Side::Heroes)
                    .collect::<Vec<_>>();
                let mut marked = 0;
                let mut unstunned = 0;
                for target in &heroes {
                    if resolver.status(state, target, "tagged")? {
                        marked += 1;
                    }
                    if !resolver.status(state, target, "stunned")? {
                        unstunned += 1;
                    }
                }
                let mut enabled = true;
                for (name, value) in &d.data.predicates {
                    let bound = value
                        .as_u64()
                        .and_then(|v| u32::try_from(v).ok())
                        .ok_or("无法预测: AI Hero count threshold")?;
                    let count = if name.starts_with("marked_") {
                        marked
                    } else {
                        unstunned
                    };
                    enabled &= if name.ends_with("_min") {
                        count >= bound
                    } else {
                        count <= bound
                    };
                }
                if !enabled {
                    continue;
                }
                for (at, index) in valid.iter().enumerate() {
                    if actor.definition.skills[*index].id != d.data.combat_skill_id {
                        continue;
                    }
                    for key in &candidates[*index] {
                        let target = state
                            .actors
                            .iter()
                            .find(|a| a.key == *key)
                            .ok_or("AI stun target absent")?;
                        if !resolver.status(state, target, "stunned")? {
                            weights[at] += w;
                            break;
                        }
                    }
                }
                continue;
            }
            // SpecificSkill's original callback (e03530) reads +ec as a skill
            // ID. Only HealSkill's callback reads a recipient HP threshold.
            for (at, index) in valid.iter().enumerate() {
                if d.kind == "random_skill"
                    || actor.definition.skills[*index].id == authored_skill_id(state, brain, &d.data.combat_skill_id)
                {
                    weights[at] += w;
                }
            }
        }
        // SelectSkillIndex returns -1 without drawing when its weighted list is empty.
        if weights.iter().all(|weight| *weight <= 0.0) {
            return no_skill(state, &mut cooldowns);
        }
        pick(state, &weights, "Monster skill weighted selection (581c13)")?
    };
    let index = valid[selected];
    let skill = &actor.definition.skills[index];
    if skill.per_battle_limit.is_some()||skill.tactical.continue_turn {
        return Err(format!("无法预测: selected limited/continue-turn Monster skill execution {} / {}",actor.class,skill.id));
    }
    if !authored_bonus_override {
        update_cooldowns(state, &actor, cooldowns, &skill.id)?;
    }
    let target_keys = &candidates[index];
    if skill.tactical.boss.user_selected {
        if skill.target.multi || skill.tactical.extra_targets_count != 0 {
            return Err("无法预测: multiple player-selected Monster targets".into());
        }
        let prescribed = state.input_context.monster_user_target.take()
            .or_else(|| state.input_context.planned_monster_targets.pop_front());
        let Some(target) = prescribed else {
            state.input_context.pending_monster_targets.clone_from(target_keys);
            return Err("需要选择敌方技能的目标".into());
        };
        if !target_keys.contains(&target) {
            return Err("无法预测: player choice not permitted by original Monster skill".into());
        }
        // The original player confirmation tests the committed target on
        // Rules, before the attack constructor starts the Battle draws.
        state.rng.draw("Rules", "player Monster target confirmation", Call::Uniform)?;
        return Ok(Some(Choice {
            actor: actor.key, skill: skill.id.clone(), target, additional_targets: Vec::new(),
            skill_desires_skipped,
            skill_weights: valid.iter().zip(weights).map(|(i, w)| (actor.definition.skills[*i].id.clone(), w)).collect(),
            target_weights: Vec::new(), complete_decision: false,
        }));
    }
    let mut target_weights = vec![0.0f32; target_keys.len()];
    let resolver = Resolver::new(game)?;
    // Native first builds the eligible desire list. The first valid exclusive
    // desire discards preceding desires and stops collection, before weights.
    let mut desires=vec![];
    for d in brain.target_selection_desires.iter().filter(|d|
        (d.data.specific_combat_skill_id.is_empty()||d.data.specific_combat_skill_id==skill.id)
        && if skill.target.friendly{d.data.is_friendly_target_desire}else{d.data.is_enemy_target_desire}
    ) {
        let eligible=desire_targets(state,game,&actor,d,&skill,target_keys)?;
        if !eligible.is_empty(){desires.push((d,eligible))}
    }
    let selected=if let Some(at)=desires.iter().position(|(d,_)|d.data.is_exclusive_desire){&desires[at..at+1]}else{&desires[..]};
    for (d,desire_keys) in selected {
        if !d.data.specific_combat_skill_id.is_empty()
            && d.data.specific_combat_skill_id != skill.id
        {
            continue;
        }
        if if skill.target.friendly { !d.data.is_friendly_target_desire } else { !d.data.is_enemy_target_desire } {
            continue;
        }
        let local_weights = target_desire_weights(state, &resolver, &actor, skill, d, desire_keys)?;
        for (key, value) in desire_keys.iter().zip(local_weights) {
            let at = target_keys.iter().position(|candidate| candidate == key)
                .ok_or("AI desire target mapping absent")?;
            crate::monster_targets::accumulate(&mut target_weights[at..at + 1], &[value])?;
        }
    }
    let mut count = 1;
    if skill.tactical.extra_targets_count != 0 {
        let chance = skill.tactical.extra_targets_chance as f32;
        if !chance.is_finite() || !(0.0..=1.0).contains(&chance) {
            return Err("无法预测: Monster extra-target chance bounds".into());
        }
        // Test the skill chance before filtering the weighted table.
        let roll = state.rng.draw("Battle", "Monster extra-target gate", Call::Uniform)?
            .parse::<f32>().map_err(|error| error.to_string())?;
        if roll < chance {
            count = skill.tactical.extra_targets_count.wrapping_add(1);
        }
    }
    let (target, additional_targets) = if count != 1 {
        let selected = crate::monster_targets::without_replacement(&mut state.rng, &target_weights, count as usize)?;
        let Some((first, rest)) = selected.split_first() else {
            return Ok(None);
        };
        (target_keys[*first], rest.iter().map(|&i| target_keys[i]).collect())
    } else {
        // An empty weighted table never draws a target, including after a failed expansion roll.
        if state.steam_qualification.is_some() && target_weights.iter().all(|weight| *weight <= 0.0) {
            return Ok(None);
        }
        (target_keys[pick(state, &target_weights, "Monster target weighted selection")?], vec![])
    };
    Ok(Some(Choice {
        actor: actor.key,
        skill: skill.id.clone(),
        target,
        additional_targets,
        skill_desires_skipped,
        skill_weights: valid
            .iter()
            .zip(weights)
            .map(|(i, w)| (actor.definition.skills[*i].id.clone(), w))
            .collect(),
        target_weights: target_keys.iter().copied().zip(target_weights).collect(),
        complete_decision: false,
    }))
}
