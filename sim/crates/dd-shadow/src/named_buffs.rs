//! Ordinary self Buffs and hostile named debuffs, with explicit duration.
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    effects::{Applied, Pending},
    native_schema::Value,
    skill_buffs::stat_buff_node,
};
use dd_data::combat::{GameData, Skill};

// Copy the template's clock and count together when the
// definition has no positive count. Only the Effect's none (7)
// means "keep that clock". round is the second name of after_turn.
pub(crate) fn named_clock<'a>(
    effect: Option<&'a str>, definition_duration: i64, definition: Option<&'a str>,
) -> &'a str {
    match effect.filter(|clock| *clock != "none")
        .or(definition.filter(|_| definition_duration > 0))
    {
        None | Some("round") => "after_turn",
        Some(clock) => clock,
    }
}

#[test]
fn named_buff_clock_follows_the_template_then_the_effect() {
    assert_eq!(named_clock(None, -1, Some("combat_end")), "after_turn");
    assert_eq!(named_clock(None, 0, Some("before_turn")), "after_turn");
    assert_eq!(named_clock(Some("none"), 3, Some("combat_end")), "combat_end");
    assert_eq!(named_clock(Some("before_turn"), 0, Some("combat_end")), "before_turn");
    assert_eq!(named_clock(Some("round"), 3, Some("combat_end")), "after_turn");
    assert_eq!(named_clock(None, 3, Some("round")), "after_turn");
    assert_eq!(named_clock(None, 3, Some("none")), "none");
}

// Only drop zero magnitude for these six stats.
// Burn is exempt from the positive-duration test.
pub(crate) fn skip_dot(stat: u32, amount: f32, duration: f32) -> bool {
    match stat {
        4 | 5 | 34 | 35 | 36 => amount == 0.0 || duration <= 0.0,
        88 => amount == 0.0,
        _ => false,
    }
}

#[test]
fn signed_dot_and_burn_duration_gates() {
    for stat in [4, 5, 34, 35, 36] {
        assert!(!skip_dot(stat, -1.0, 2.0));
        assert!(skip_dot(stat, 0.0, 2.0));
        assert!(skip_dot(stat, 1.0, -1.0));
    }
    assert!(!skip_dot(88, 1.0, -1.0));
    assert!(!skip_dot(2, 0.0, -1.0));
}

pub fn apply(
    state: &mut BattleState,
    game: &GameData,
    skill: &Skill,
    p: &Pending,
    actor: &Actor,
    target: &Actor,
) -> Result<Applied, String> {
    apply_in_context(state, game, Some(skill), p, actor, target, game.effect_source(&p.name)?)
}

pub(crate) fn apply_kill_equipment(
    state: &mut BattleState, game: &GameData, p: &Pending, actor: &Actor, target: &Actor,
) -> Result<Applied, String> {
    apply_in_context(state, game, None, p, actor, target, game.effect_source(&p.name)?)
}

pub(crate) fn apply_in_context(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>,
    p: &Pending, actor: &Actor, target: &Actor, raw: &dd_data::darkest::Record,
) -> Result<Applied, String> {
    apply_named(state, game, skill, p, actor, target, raw, false)
}

pub(crate) fn apply_turn_buff(
    state: &mut BattleState, game: &GameData, actor: &Actor, target: &Actor,
    p: &Pending, raw: &dd_data::darkest::Record,
) -> Result<Applied, String> {
    apply_named(state, game, None, p, actor, target, raw, true)
}

fn apply_named(
    state: &mut BattleState, game: &GameData, skill: Option<&Skill>,
    p: &Pending, actor: &Actor, target: &Actor, raw: &dd_data::darkest::Record, turn_event: bool,
) -> Result<Applied, String> {
    let ordinary = state.steam_qualification.is_some() && (skill.is_some() || turn_event) && {
        let scope = dd_data::combat::text(raw, "target")?;
        matches!(scope, "performer" | "target" | "performer_group" | "performer_group_other"
            | "target_group" | "target_group_other" | "target_enemy_group" | "target_enemy_rank")
            || dd_data::combat::steam_adjacent_target(scope) || dd_data::combat::steam_random_effect_target(scope)
    };
    let skill_id = skill.map_or(if turn_event { "turn event" } else { "equipment kill event" }, |skill| skill.id.as_str());
    let friendly_skill = skill.is_some_and(|skill| skill.target.friendly);
    let farm_equipment = !turn_event && skill.is_none() && crate::trinket_events::farm_equipment_named_buff(raw)?;
    let kill_equipment = !turn_event && skill.is_none() && actor.key.side == target.key.side
        && (farm_equipment || crate::trinket_events::kill_named_buff(raw)?
            && (actor.key == target.key) == (dd_data::combat::text(raw, "target")? == "performer"));
    if skill.is_none() && !kill_equipment && !turn_event {
        return Err("无法预测: unsupported standalone named Buff effect".into());
    }
    let data_driven = ordinary || state.steam_qualification.is_some() && kill_equipment && !farm_equipment;
    let allowed = [
        "name",
        "target",
        "curio_result_type",
        "chance",
        "buff_ids",
        "on_hit",
        "on_miss",
        "apply_once",
        "queue",
        "duration",
        "buff_duration_type",
        "buff_is_clear_debuff_valid",
        "crit_doesnt_apply_to_roll",
        "has_description",
    ];
    let presentation=raw.param("curio_result_type").map(|_|dd_data::combat::text(raw,"curio_result_type")).transpose()?;
    let burn = state.steam_qualification.is_some() && raw.param("dotBurn").is_some();
    let skill_equipment = !turn_event && state.steam_qualification.is_some() && actor.key == target.key
        && crate::trinket_events::skill_named_buff(raw, friendly_skill)?;
    let trinket_group = state.steam_qualification.is_some()
        && dd_data::combat::text(raw, "target").ok() == Some("target_group")
        && crate::trinket_events::is_trigger(raw)?;
    let enemy_group = state.steam_qualification.is_some() && actor.key.side != target.key.side
        && dd_data::combat::text(raw, "target").ok() == Some("target_enemy_group");
    let party_skill = state.steam_qualification.is_some() && skill.is_some()
        && actor.key.side == Side::Heroes && target.key.side == Side::Heroes
        && crate::effects::queued_party_buff(raw)?;
    let group = trinket_group || enemy_group || party_skill;
    let block_guard=raw.param("buff_ids").is_some_and(|ids|ids.values.len()==1&&ids.values[0].text=="block_guard");
    // Missing curio text is an empty presentation string in the original,
    // not a guessed negative category. Its combat side/target gate is shared.
    // Linux EffectApplyInternal985970 selects the opposing-side resistance
    // branch from the target enum (target=1 is in0xf0012), then9854e0 builds
    // the named list. Neither reads the optional curio string at2d0. Admit
    // only this ordinary target enum when presentation was omitted; preserve
    // every existing stat/condition/duration/critical gate below.
    let omitted_hostile=presentation.is_none()
        && raw.param("target").map(|_|dd_data::combat::text(raw,"target")).transpose()?==Some("target");
    let hostile = actor.key.side != target.key.side
        && (ordinary || presentation==Some("negative") || presentation.is_none()&&block_guard || omitted_hostile);
    let riposte_debuff = state.steam_qualification.is_some() && hostile
        && crate::trinket_events::riposte_crit_received(raw);
    let random_attack_debuff = state.steam_qualification.is_some() && hostile
        && raw.param("buff_ids").is_some_and(|ids| ids.values.iter().any(|id|
            game.buffs.get(&id.text).is_some_and(|buff| buff["stat_type"] == "random_target_attack_chance")));
    let effect_duration_type = raw.param("buff_duration_type")
        .map(|_| dd_data::combat::text(raw, "buff_duration_type")).transpose()?
        .filter(|clock| *clock != "none")
        .map(|clock| named_clock(Some(clock), 0, None));
    if effect_duration_type.is_some_and(|t|!["after_turn","combat_end"].contains(&t) && !(data_driven && matches!(t,"before_turn" | "quest_end"))) {
        return Err("无法预测: named Buff effect duration event".into());
    }
    let omitted_self=presentation.is_none() && actor.key==target.key
        && raw.param("target").map(|_|dd_data::combat::text(raw,"target")).transpose()?==Some("performer")
        && raw.param("apply_once").is_some() && crate::effects::flag(raw,"apply_once")?;
    // Cower queues one named performer Buff after its dodge and speed effects.
    // The original same-side branch uses the cached roll for this target.
    let cower_blight = if let Some(level) = p.name.strip_prefix("Antiq Blight Buff ") {
        actor.key.side == Side::Heroes && actor.key == target.key && actor.class == "antiquarian"
            && skill_id == "cower" && matches!(level, "1" | "2" | "3" | "4" | "5")
            && presentation.is_none() && dd_data::combat::text(raw, "target")? == "performer"
            && raw.param("apply_once").is_none() && effect_duration_type.is_none()
            && raw.param("buff_ids").is_some_and(|ids| ids.values.len() == 1
                && ids.values[0].text.strip_prefix("antiq_blight_buff_") == Some(level))
            && dd_data::combat::text(raw, "duration")? == "4"
            && dd_data::combat::text(raw, "chance")? == "100%"
            && crate::effects::flag(raw, "on_hit")? && crate::effects::flag(raw, "on_miss")?
            && crate::effects::flag(raw, "queue")?
    } else {
        false
    };
    let transform_blight = p.name.strip_prefix("beast_buff2_").is_some_and(|level| {
        (state.input_context.boss_rules() || state.steam_qualification.is_some())
            && actor.class == "abomination" && actor.key == target.key && skill_id == "transform"
            && matches!(level, "1" | "2" | "3" | "4" | "5")
            && raw.param("buff_ids").is_some_and(|ids| ids.values.len() == 1
                && ids.values[0].text.strip_prefix("beast_blight_buff_") == Some(level))
    });
    let command = if let Some(level) = p.name.strip_prefix("Command ") {
        let names = ["MAA_Command_ACC_", "MAA_Command_CRIT_", "MAA_Command_GuardedDMGL_", "MAA_Command_GuardedDMGH_"];
        actor.key.side == Side::Heroes && target.key.side == Side::Heroes && actor.class == "man_at_arms"
            && skill_id == "command" && friendly_skill && !p.critical
            && matches!(level, "1" | "2" | "3" | "4" | "5") && presentation == Some("negative")
            && dd_data::combat::text(raw, "target")? == "target"
            && raw.param("buff_ids").is_some_and(|ids| ids.values.len() == names.len()
                && ids.values.iter().zip(names).all(|(id, prefix)| id.text.strip_prefix(prefix) == Some(level)))
            && crate::effects::flag(raw, "on_hit")? && crate::effects::flag(raw, "on_miss")?
            && crate::effects::flag(raw, "queue")?
    } else {
        false
    };
    // The presentation label is optional. Ordinary self buffs from
    // performer or self-targeted friendly effects use the same cached gate.
    let steam_self = state.steam_qualification.is_some() && actor.key == target.key
        && presentation.is_none()
        && match dd_data::combat::text(raw, "target")? {
            "performer" => true,
            "target" => friendly_skill,
            _ => false,
        };
    let friendly = actor.key.side == target.key.side
        && actor.key.side == Side::Heroes
        && (presentation == Some("positive") || presentation.is_none()&&effect_duration_type==Some("combat_end") || omitted_self || cower_blight || command || transform_blight || steam_self);
    let monster_self = actor.key == target.key && actor.key.side == Side::Monsters;
    let monster_ally = state.input_context.boss_rules() && actor.key.side == Side::Monsters
        && target.key.side == Side::Monsters && presentation != Some("negative");
    // Existing same-party named-list arithmetic; only these original Grit
    // effects extend the resistance-kind shape, with its exact subtype.
    let grit_self=friendly && actor.key==target.key && !p.critical
        && matches!(p.name.as_str(),"Flag Grit 1"|"Flag Grit 2"|"Flag Grit 3"|"Flag Grit 4"|"Flag Grit 5")
        && dd_data::combat::text(raw,"target")?=="performer";
    let self_debuff=actor.key==target.key && actor.key.side==Side::Heroes
        && presentation==Some("negative") && !command;
    // d89f18 compares parties before debuff resistance; equal parties use
    // d8a02a's direct cached roll. The extension requires every new flag
    // explicitly present: legacy omitted fields do not become new queries.
    let self_exhaustion=self_debuff && dd_data::combat::text(raw,"target")?=="performer"
        && ["apply_once","queue","on_hit","on_miss"].iter().all(|key|raw.param(key).is_some())
        && crate::effects::flag(raw,"apply_once")? && crate::effects::flag(raw,"queue")?
        && crate::effects::flag(raw,"on_hit")? && crate::effects::flag(raw,"on_miss")?
        && raw.param("duration").is_none() && effect_duration_type.is_none();
    let revenge = self_debuff && !p.critical && actor.class == "leper" && skill_id == "revenge"
        && p.name == "Leper Vulnerability" && dd_data::combat::text(raw, "target")? == "performer"
        && effect_duration_type == Some("combat_end") && dd_data::combat::text(raw, "duration")? == "1"
        && raw.param("buff_ids").is_some_and(|ids| ids.values.iter().map(|id| id.text.as_str())
            .eq(["LeperDEFVuln", "LeperDMGVuln"]))
        && crate::effects::flag(raw, "apply_once")? && crate::effects::flag(raw, "queue")?
        && crate::effects::flag(raw, "on_hit")? && crate::effects::flag(raw, "on_miss")?;
    if (!ordinary && !friendly && !hostile && !monster_self && !self_debuff && !monster_ally && !group && !kill_equipment)
        || (!ordinary && p.critical && monster_self && !state.input_context.boss_rules() && !skill_equipment)
        || (!ordinary && monster_self
            && raw.param("curio_result_type").is_some()
            && dd_data::combat::text(raw, "curio_result_type")? != "positive")
        || raw
            .params
            .iter()
            .any(|p| !allowed.contains(&p.name.as_str()) && !(turn_event && p.name == "individual_target_actor_rolls")
                && !(ordinary && matches!(p.name.as_str(),
                    "buff_source_type" | "spawn_target_actor_base_class_id")) &&
                !(burn && matches!(p.name.as_str(), "dotBurn" | "dot_irresistible" | "can_apply_on_death"))
                && !(trinket_group && p.name == "is_trigger_effect"))
    {
        return Err(format!("无法预测: nonordinary named Buff list {}/{}", skill_id, p.name));
    }
    // The native named/inline Buff-list branch is inside !Actor::IsCorpse.
    // Do not allocate GUIDs or invent a resistance test for this skipped list.
    if crate::effects::target_excludes_buffs(state, target) {
        return Ok(Applied{name:p.name.clone(),target:target.key,cached_roll:p.roll,
            threshold:p.base_chance(raw)?,
            accepted:false,stress_before:None,stress_after:None,buff:None});
    }
    let number = |name: &str| crate::native_number::darkest(dd_data::combat::text(raw, name)?);
    let resolver = Resolver::new(game)?;
    let shifted_roll = crate::effects::adjusted_roll(game, raw, p)?;
    let (chance, accepted) = if state.steam_qualification.is_some() {
        crate::stat_effect::steam_buff_gate(&resolver, state, actor, target, skill, p, raw, shifted_roll)?
    } else if hostile {
        let skill = skill.ok_or("hostile named Buff skill absent")?;
        let chance = (number("chance")? + resolver.effect_modifier(state, actor, target, skill, "debuff_chance", "")?)
            - resolver.effect_resistance(state, actor, target, skill, "debuff")?;
        (chance, chance >= shifted_roll)
    } else {
        let chance = if kill_equipment { p.chance_in_context(&resolver, state, actor, target, skill, raw)? }
            else { p.base_chance(raw)? };
        (chance, chance > shifted_roll)
    };
    if !data_driven && self_debuff && chance!=1.0{return Err("无法预测: nonguaranteed negative self named Buff chance".into())}
    let mut first = None;
    if accepted {
        let override_duration=raw.param("duration").map(|_|number("duration")).transpose()?;
        let ids = raw.param("buff_ids").ok_or("named Buff ids missing")?;
        let source = if ordinary && raw.param("buff_source_type").is_some() {
            let name = dd_data::combat::text(raw, "buff_source_type")?;
            crate::steam_buff_registry::index(crate::steam_buff_registry::SOURCES, name)?
        } else { 1 };
        let weak_thing = state.input_context.boss_rules() && monster_self
            && matches!(p.name.as_str(), "Thing Dying Buffs 1" | "Thing Dying Buffs 3" | "Thing Dying Buffs 5")
            && actor.definition.mechanics.family == "thing"
            && ids.values.iter().map(|id| id.text.as_str()).eq(["THINGPROT", "THINGSPD", "THINGDMGL", "THINGDMGH", "THINGCRIT"]);
        let flagellant_exhaust = state.steam_qualification.is_some() && state.route_loot.is_some()
            && p.name == "Flagellant Exhaust" && omitted_self && skill_id == "redeem"
            && actor.class == "flagellant" && ids.values.iter().map(|id| id.text.as_str()).eq([
                "flag_exhaust_heal_done_debuff", "flag_exhaust_heal_recvd_debuff", "flag_exhaust_spd_debuff",
            ]);
        let bellow = hostile && !p.critical && actor.class == "man_at_arms"
            && skill_id == "bellow" && target.key.side == Side::Monsters
            && matches!(p.name.as_str(), "Bellow Crit 1" | "Bellow Crit 2" | "Bellow Crit 3" | "Bellow Crit 4" | "Bellow Crit 5")
            && ids.values.len() == 1 && ids.values[0].text == "MAA_Bellow_CritReceived_1";
        let mut checked_ordinary_duration = false;
        for id in &ids.values {
            let b = game
                .buffs
                .get(&id.text)
                .filter(|b| b.is_object())
                .ok_or("无法预测: ambiguous named Buff definition")?;
            let burning_group = trinket_group && b["rule_type"] == "is_actor_status"
                && b["rule_data"]["string"] == "burning";
            let burning_target = party_skill && b["rule_type"] == "actorStatus"
                && b["rule_data"]["string"] == "burning" && b["stat_type"] == "combat_stat_add"
                && b["stat_sub_type"] == "crit_chance";
            let consume_on_riposte = kill_equipment
                && crate::conditional_buffs::consumes_on_activation(game, &id.text)
                && b["stat_type"] == "combat_stat_add" && b["stat_sub_type"] == "crit_chance"
                && b["rule_type"] == "riposte";
            let clear_list = state.steam_qualification.is_some()
                && matches!(b["rule_type"].as_str(), Some("always" | "in_rank"))
                && b.get("clear_buffs_on_rule_active").is_some_and(|ids| ids.is_array());
            let steam_refresh = state.steam_qualification.is_some() && match (
                b["stat_type"].as_str(), b["rule_type"].as_str(),
            ) {
                (Some("stealth"), Some("always")) => true,
                (Some("tag_blocked"), Some("in_rank")) => b["clear_buffs_on_rule_active"]
                    .as_array().is_some_and(|ids| !ids.is_empty()),
                (Some("combat_stat_add" | "hp_dot_heal" | "hp_dot_burn_amount_percent"),
                    Some("is_stealthed")) => b["remove_if_not_active"] == true,
                (Some("combat_stat_add" | "crit_received_chance"), Some("is_actor_status")) => burning_group,
                (Some("combat_stat_add"), Some("actorStatus")) => burning_target,
                (Some("combat_stat_add"), Some("always")) => skill_equipment || kill_equipment || enemy_group || party_skill,
                (Some("stress_dmg_received_percent"), Some("always")) => farm_equipment,
                (Some("combat_stat_add"), Some("riposte")) => consume_on_riposte,
                (Some("crit_received_chance"), Some("always")) => riposte_debuff,
                (Some("random_target_attack_chance"), Some("always")) => random_attack_debuff,
                _ => false,
            };
            if !data_driven && !steam_refresh && !checked_ordinary_duration {
                resolver.require_unmodified_buff_duration(state, target)?;
                resolver.require_unmodified_buff_duration(state, actor)?;
                checked_ordinary_duration = true;
            }
            let allowed = [
                "id",
                "stat_type",
                "stat_sub_type",
                "amount",
                "duration",
                "duration_type",
                "is_clear_debuff_valid",
                "remove_on_battle_complete",
                "remove_if_not_active",
                "rule_type",
                "is_false_rule",
                "rule_data",
            ];
            let duelist_touche = state.steam_qualification.is_some()
                && actor.key == target.key && actor.class == "duelist" && skill_id == "touche"
                && id.text.strip_prefix("DUELIST_TOUCHE_DODGE_").is_some_and(|rank| {
                    matches!(rank, "1" | "2" | "3" | "4" | "5")
                })
                && b["stat_type"] == "combat_stat_add" && b["stat_sub_type"] == "defense_rating"
                && b["rule_type"] == "always"
                && b["description_tooltip_id"] == "buff_tooltip_duelist_touche";
            let presentation_only = |key: &str| match key {
                "description_tooltip_id" => b[key].is_string(),
                "suppress_apply_poptext" | "force_positive" | "force_negative" | "has_description" => b[key].is_boolean(),
                _ => false,
            };
            let ordinary_rank_override = friendly && [
                "ATTACKS_ANY_LAUNCH_RANK", "ATTACKS_ANY_TARGET_RANK",
            ].contains(&id.text.as_str()) && b["stat_type"] == "combat_stat_add"
                && b["stat_sub_type"] == "defense_rating" && b["amount"] == 0
                && b["rule_type"] == "always";
            // Index the JSON value, not its map. A missing optional field in a
            // workshop definition must never unwind the whole candidate search.
            if b.as_object().ok_or("invalid Buff definition")?.keys().any(|k| !allowed.contains(&k.as_str())
                && !(data_driven && state.steam_qualification.is_some()
                    && dd_data::mechanics::Activation::additional_effect_fields().any(|field| field == k.as_str())
                    && b[k].as_array().is_some_and(|ids| ids.iter()
                        .all(|id| id.as_str().is_some_and(|name| !name.is_empty()))))
                && !(duelist_touche && k == "description_tooltip_id")
                && !(consume_on_riposte && (k == "consume_on_rule_active" || presentation_only(k)))
                && !((ordinary_rank_override || data_driven) && presentation_only(k))
                && !(enemy_group && k == "fx" && b[k].is_string())
                && !(clear_list && k == "clear_buffs_on_rule_active")
                && !(steam_refresh && matches!(k.as_str(),
                    "clear_buffs_on_rule_active" | "has_description" | "description_tooltip_id")))
                || b.get("remove_if_not_active").is_some_and(|v| !v.is_boolean() || !steam_refresh && v != false)
                || b.get("is_false_rule").is_some_and(|v| !v.is_boolean() || !data_driven && v != false)
            {
                return Err(format!("无法预测: named Buff conditional removal/inversion {}/{}", skill_id, id.text));
            }
            let stat = match b["stat_type"].as_str() {
                Some("combat_stat_add") => 2,
                Some("combat_stat_multiply") => 3,
                Some("hp_dot_heal") if steam_refresh => 36,
                Some("stealth") if steam_refresh => 43,
                Some("tag_blocked") if steam_refresh => 41,
                Some("hp_dot_burn_amount_percent") if steam_refresh => 89,
                Some("resistance") if hostile || grit_self && b["stat_sub_type"]=="death_blow"
                    || transform_blight && b["stat_sub_type"] == "poison"
                    || monster_self && state.steam_qualification.is_some()
                        && matches!(b["stat_sub_type"].as_str(), Some("stun" | "poison" | "bleed" | "debuff" | "move"))
                    || friendly && b["rule_type"] == "always" && b["amount"].as_f64().is_some_and(|n| n >= 0.0) => 11,
                Some("stun_chance") if monster_self => 14,
                Some("poison_chance") if cower_blight && b["stat_sub_type"] == "" && b["rule_type"] == "always" => 12,
                Some("poison_chance") if monster_ally && b["stat_sub_type"] == "" && b["rule_type"] == "always" => 12,
                Some("hp_dot_poison_duration_percent") if monster_ally => 55,
                Some("hp_dot_burn_decay_percent") if burn && hostile
                    && b["stat_sub_type"] == "" && b["rule_type"] == "always" => 92,
                Some("hp_heal_percent") if flagellant_exhaust && id.text == "flag_exhaust_heal_done_debuff" => 7,
                Some("hp_heal_received_percent") if flagellant_exhaust && id.text == "flag_exhaust_heal_recvd_debuff" => 8,
                Some("stress_dmg_received_percent") if friendly || hostile || self_debuff => 30,
                Some("damage_received_percent") if revenge && id.text == "LeperDMGVuln"
                    && b["stat_sub_type"] == "" => 28,
                // Windows7387c writes stat44's crit-duration byte0x54=false;
                // the original4afcc0 callback therefore keeps multiplier1.
                Some("guard_blocked") if hostile && block_guard => 44,
                Some("random_target_attack_chance") if hostile && (state.input_context.boss_rules()
                    || random_attack_debuff && b["rule_type"] == "always" && b["stat_sub_type"] == "") => 77,
                Some("crit_received_chance") if (burning_group || riposte_debuff && b["rule_type"] == "always")
                    && b["stat_sub_type"] == "" => 45,
                Some("crit_received_chance") if bellow && b["stat_sub_type"] == ""
                    && b["rule_type"] == "is_actor_status" && b["rule_data"]["string"] == "tagged"
                    && b["amount"].as_f64() == Some(0.05) => 45,
                Some(stat) if data_driven => crate::steam_buff_registry::index(crate::steam_buff_registry::STATS, stat)?,
                _ => return Err(format!("无法预测: named Buff stat operation {skill_id}/{}: {}", id.text, b["stat_type"])),
            };
            let rule = match b["rule_type"].as_str() {
                Some("always") => 0,
                Some("skill") => 26,
                Some("actorStatus") if hostile && b["rule_data"] == serde_json::json!({"float":0,"string":"tagged"}) => 13,
                Some("actorStatus") if burning_target => 13,
                Some("in_rank") if friendly || steam_refresh => 16,
                Some("is_stealthed") if steam_refresh => 35,
                Some("riposte") if friendly || consume_on_riposte => 25,
                Some("has_buff") if friendly && b["rule_data"]["string"] == "riposte" => 18,
                Some("is_guarded") if command && stat == 3
                    && matches!(b["stat_sub_type"].as_str(), Some("damage_low" | "damage_high")) => 33,
                Some("is_actor_status") if bellow && stat == 45 || burning_group && [2, 45].contains(&stat) => 42,
                Some("hpbelow") if weak_thing && [2, 3].contains(&stat) => 4,
                Some(rule) if data_driven => crate::steam_buff_registry::index(crate::steam_buff_registry::RULES, rule)?,
                _ => return Err(format!("无法预测: named Buff condition {}/{} ({})", skill_id, id.text, b["rule_type"])),
            };
            let data = b["rule_data"]
                .as_object()
                .ok_or("missing named Buff rule data")?;
            let rule_number = b["rule_data"]["float"].as_f64().ok_or("invalid named Buff numeric rule data")?;
            let valid_number = match rule {
                4 => rule_number == 0.45,
                16 => rule_number.fract() == 0.0 && (0.0..=3.0).contains(&rule_number),
                _ => rule_number == 0.0,
            };
            if data.len() != 2 || !rule_number.is_finite() || !data_driven && !valid_number {
                return Err("无法预测: named Buff numeric rule data".into());
            }
            let text = b["rule_data"]["string"]
                .as_str()
                .ok_or("missing named Buff rule text")?;
            let amount = b["amount"].as_f64().ok_or("missing named Buff amount")? as f32;
            if !amount.is_finite() {
                return Err("nonfinite named Buff amount".into());
            }
            let revenge_stat = revenge && rule == 0 && ((stat == 2 && id.text == "LeperDEFVuln"
                && b["stat_sub_type"] == "defense_rating" && amount < 0.0)
                || (stat == 28 && amount > 0.0));
            if !data_driven && self_debuff && stat!=30 && !revenge_stat && !(self_exhaustion && [2,3].contains(&stat) && rule==0 && amount<0.0){
                return Err("无法预测: negative self named operation outside ordinary exhaustion".into());
            }
            if !ordinary && monster_self && amount < 0.0 && !(monster_ally && stat == 11) && !skill_equipment {
                return Err("无法预测: negative self Monster named Buff resistance".into());
            }
            let sub = b["stat_sub_type"]
                .as_str()
                .ok_or("missing named Buff subtype")?;
            // EffectGetBuffInstanceList keeps a positive named duration;
            // otherwise its ordinary template is3. A nonzero Effect override
            // takes precedence in4afcc0. Windows72490 registers crit-duration
            // flags2/3/11/14/30/44 as false, so these stats do not scale on crit.
            let definition_duration=match b.get("duration") {
                Some(v)=>v.as_i64().ok_or("无法预测: named Buff duration definition type")?,
                None=>0,
            };
            let base = override_duration.filter(|n|*n!=0.0 && stat != 88)
                .unwrap_or(if definition_duration>0{definition_duration as f32}else{3.0});
            let permanent_kill_buff = kill_equipment && data_driven && base == -1.0
                && effect_duration_type == Some("quest_end");
            let duration = if permanent_kill_buff {
                base
            } else if data_driven || steam_refresh {
                // Steam stat types 2 and 45 both register a zero critical
                // duration byte, so these burning modifiers only use the
                // generic duration cache even when the skill crits.
                // Stat 77 also has a zero critical-duration byte (77a80).
                if !ordinary && p.critical && !burning_group && !burning_target && !skill_equipment && !riposte_debuff && !random_attack_debuff {
                    return Err("无法预测: critical duration for a conditional named Buff".into());
                }
                // Select the two duration slots by DOT kind.
                let pair = match stat {
                    4 => Some(("hp_dot_poison_duration_percent", "hp_dot_poison_duration_received_percent")),
                    5 => Some(("hp_dot_bleed_duration_percent", "hp_dot_bleed_duration_received_percent")),
                    34 => Some(("stress_dot_duration_percent", "stress_dot_duration_received_percent")),
                    35 => Some(("shuffle_dot_duration_percent", "shuffle_dot_duration_received_percent")),
                    36 => Some(("hp_heal_dot_duration_percent", "hp_heal_dot_duration_received_percent")),
                    _ => None,
                };
                let specific = if let Some((given, received)) = pair {
                    if let Some(skill) = skill {
                        resolver.effect_modifier(state, actor, target, skill, given, "")?
                            + resolver.effect_modifier(state, target, actor, skill, received, "")?
                    } else if turn_event {
                        resolver.stat_without_skill(state, actor, Some(target), given, "")?
                            + resolver.stat_without_skill(state, target, Some(actor), received, "")?
                    } else {
                        return Err("DOT duration skill absent".into());
                    }
                } else {
                    0.0
                };
                let attachment = resolver.attachment_duration_modifier(state, actor, target, skill, rule)?;
                let critical = if ordinary && crate::steam_buff_registry::critical_duration(stat) {
                    p.critical_multiplier.unwrap_or(1.0)
                } else { 1.0 };
                (base * ((critical + specific) + attachment)).round()
            } else {
                base
            };
            if state.steam_qualification.is_some() && duration.is_finite() && skip_dot(stat, amount, duration) {
                continue;
            }
            let permanent = permanent_kill_buff || state.input_context.boss_rules() && duration == -1.0;
            if !duration.is_finite() || (!permanent && duration < 1.0)
                || duration.fract()!=0.0 || duration>=i32::MAX as f32 {
                return Err("无法预测: named Buff effect duration".into());
            }
            let mut row = stat_buff_node(stat, sub, amount, duration as i32, source, rule, text);
            let rule_number = rule_number as f32;
            row.at_mut("ruledata_number")?.set(Value::Float32 { bits: rule_number.to_bits(), value: f64::from(rule_number) })?;
            row.at_mut("id")?.set(Value::String(id.text.clone()))?;
            row.at_mut("is_false_rule")?.set(Value::Bool(b["is_false_rule"] == true))?;
            if state.steam_qualification.is_some() && let Some(fx) = b.get("fx").and_then(|value| value.as_str()) {
                row.at_mut("fx")?.set(Value::String(fx.into()))?;
            }
            let definition_clock = b.get("duration_type")
                .map(|v| v.as_str().ok_or("invalid named Buff duration event")).transpose()?;
            let duration_type = named_clock(effect_duration_type, definition_duration, definition_clock);
            if !["after_turn","combat_end","none"].contains(&duration_type)
                && !(data_driven && matches!(duration_type, "before_turn" | "quest_end"))
                && !(steam_refresh && stat == 36 && duration_type == "before_turn")
                && !(farm_equipment && duration_type == "quest_end")
            {
                return Err("无法预测: named Buff duration event".into());
            }
            row.at_mut("duration_type")?.set(Value::String(duration_type.into()))?;
            let definition_clear=b.get("is_clear_debuff_valid").map(|v|v.as_bool().ok_or("invalid named Buff clear flag")).transpose()?.unwrap_or(true);
            let effect_clear=if raw.param("buff_is_clear_debuff_valid").is_some(){crate::effects::flag(raw,"buff_is_clear_debuff_valid")?}else{true};
            row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(definition_clear&&effect_clear))?;
            let remove = b
                .get("remove_on_battle_complete")
                .map(|v| v.as_bool().ok_or("invalid named Buff combat removal"))
                .transpose()?
                .unwrap_or(false);
            row.at_mut("remove_on_battle_complete")?
                .set(Value::Bool(remove))?;
            if steam_refresh || data_driven {
                let described = b.get("has_description").map(|v| v.as_bool()
                    .ok_or("invalid native Buff description flag")).transpose()?.unwrap_or(true);
                row.at_mut("has_description")?.set(Value::Bool(described))?;
            }
            if steam_refresh {
                row.at_mut("remove_if_not_active")?.set(Value::Bool(b["remove_if_not_active"] == true))?;
            }
            let prior_stealth = if steam_refresh && stat == 43 {
                Some(crate::conditional_buffs::stealthed(state, target)?)
            } else {
                None
            };
            let attached = crate::buffs::append_rows(state, target, vec![row])?;
            crate::conditional_buffs::refresh(state, target, prior_stealth)?;
            if first.is_none() {
                first = attached.into_iter().next();
            }
        }
    }
    Ok(Applied {
        name: p.name.clone(),
        target: target.key,
        cached_roll: p.roll,
        threshold: chance,
        accepted,
        stress_before: None,
        stress_after: None,
        buff: first,
    })
}
