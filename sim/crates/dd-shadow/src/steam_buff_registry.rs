//! Combat stat and condition names in Steam save order.
pub(crate) const STATS: &[&str] = &[
    "status", "tag", "combat_stat_add", "combat_stat_multiply", "hp_dot_poison", "hp_dot_bleed",
    "hp_heal_amount", "hp_heal_percent", "hp_heal_received_percent", "stress_dmg_percent",
    "stress_heal_percent", "resistance", "poison_chance", "bleed_chance", "stun_chance",
    "move_chance", "debuff_chance", "resolve_check_percent", "resolve_xp_bonus_percent",
    "scouting_chance", "remove_negative_quirk_chance", "food_consumption_percent",
    "starving_damage_percent", "upgrade_discount", "party_surprise_chance",
    "monsters_surprise_chance", "riposte", "guarded", "damage_received_percent",
    "stress_heal_received_percent", "stress_dmg_received_percent", "vampire",
    "activity_side_effect_chance", "disable_combat_skill_attribute", "stress_dot",
    "shuffle_dot", "hp_dot_heal", "torchlight_burn_percent", "quirk_evolution_death_immune",
    "vampire_evolution_duration", "ambush_chance", "tag_blocked", "ignore_protection",
    "stealth", "guard_blocked", "crit_received_chance", "damage_reflect_percent",
    "shard_reward_percent", "shard_consume_percent", "cure_poison_chance", "cure_bleed_chance",
    "cure_poison_received_chance", "cure_bleed_received_chance", "hp_dot_poison_amount_percent",
    "hp_dot_poison_amount_received_percent", "hp_dot_poison_duration_percent",
    "hp_dot_poison_duration_received_percent", "hp_dot_bleed_amount_percent",
    "hp_dot_bleed_amount_received_percent", "hp_dot_bleed_duration_percent",
    "hp_dot_bleed_duration_received_percent", "stress_dot_amount_percent",
    "stress_dot_amount_received_percent", "stress_dot_duration_percent",
    "stress_dot_duration_received_percent", "shuffle_dot_duration_percent",
    "shuffle_dot_duration_received_percent", "hp_heal_dot_amount_percent",
    "hp_heal_dot_amount_received_percent", "hp_heal_dot_duration_percent",
    "hp_heal_dot_duration_received_percent", "torch_decrease_percent", "torch_increase_percent",
    "ignore_stealth", "transfer_buff_from_attacker_chance",
    "transfer_debuff_from_attacker_chance", "random_target_friendly_chance",
    "random_target_attack_chance", "guard_duration_percent", "guard_duration_received_percent",
    "stress_on_miss", "stress_from_idle_in_town", "quirk_tag_evolution_duration",
    "deathblow_chance", "heartattack_stress_heal_percent", "riposte_duration_percent",
    "buff_duration_percent", "ignore_guard", "hp_dot_burn", "hp_dot_burn_amount_percent",
    "hp_dot_burn_amount_received_percent", "wildfire_apply_adjacent_targets",
    "hp_dot_burn_decay_percent", "cure_burn_chance", "cure_burn_received_chance",
    "effect_chance", "crit_dmg_multiply", "crit_dmg_add", "hp_heal_amount_received",
    "heal_crit_chance_add", "heal_crit_chance_multiply", "disable_combat_skill",
];

pub(crate) const RULES: &[&str] = &[
    "always", "monsterSize", "lightbelow", "lightabove", "hpbelow", "hpabove", "stress_below",
    "stress_above", "afflicted", "virtued", "meleeonly", "rangedonly", "firstroundonly",
    "actorStatus", "monsterType", "at_deaths_door", "in_rank", "target_in_rank", "has_buff",
    "in_camp", "in_dungeon", "in_room", "in_corridor", "walking_backwards", "in_activity",
    "riposte", "skill", "in_mode", "actor_base_class", "is_vampire", "target_is_vampire",
    "has_quirk", "monster_type_count_min", "is_guarded", "target_is_guarded", "is_stealthed",
    "target_is_stealthed", "has_item_id", "has_item_type", "is_guarding", "target_is_guarding",
    "torch_setting", "is_actor_status", "target_hpbelow", "target_hpabove",
    "attacking_monster_type", "no_trinkets", "activated_first", "activated_last",
    "ondeathsdoorenter", "negative_quirk_above", "quest_uses_remaining_above",
    "target_is_burning", "any_is_burning", "is_target_corpse",
];

pub(crate) const SOURCES: &[&str] = &[
    "bsrc_notspecified", "bsrc_skill", "bsrc_instantSkill", "bsrc_affliction", "bsrc_virtue",
    "bsrc_quirk", "bsrc_trinket", "bsrc_trinket_set", "bsrc_campingskill", "bsrc_deathsdoor",
    "bsrc_town", "bsrc_curio", "bsrc_stun", "bsrc_guard", "bsrc_riposte", "bsrc_item",
    "bsrc_disease", "bsrc_companion", "bsrc_deathsdoor_recovery",
    "bsrc_deathsdoor_recovery_heart_attack", "bsrc_quest_failure",
    "bsrc_completed_darkest_dungeon_quest_party_hero", "bsrc_town_event", "bsrc_vampire",
    "bsrc_never_again", "bsrc_battle_modifier", "bsrc_district", "bsrc_torchsettings",
    "bsrc_flashback_start", "bsrc_flashback_result", "bsrc_crit",
    "bsrc_trinket_additional_effect", "bsrc_quest_modifier", "bsrc_last_hero",
];

pub(crate) fn index(table: &[&str], value: &str) -> Result<u32, String> {
    table.iter().position(|entry| *entry == value).map(|i| i as u32)
        .ok_or_else(|| format!("未登记的 Steam Buff 类型或条件 {value}"))
}

/// Steam writes one-past-the-registry for an unregistered rule attached
/// to a permanent trait. The engine reports the invalid rule and the
/// entry has no active condition.
pub(crate) fn permanent_trait_rule(rule: &str, inverted: bool) -> Result<u32, String> {
    index(RULES, rule).or_else(|error| {
        if rule.is_empty() || inverted {
            Err(error)
        } else {
            Ok(RULES.len() as u32)
        }
    })
}

/// These stats have separate values for each subtype.
/// Every other stat accumulates by numeric ID, irrespective of authored subtype.
pub(crate) fn subtyped(stat: &str) -> bool {
    matches!(stat, "combat_stat_add" | "combat_stat_multiply" | "hp_heal_amount" | "hp_heal_percent"
        | "hp_heal_received_percent" | "stress_dmg_percent" | "stress_heal_percent" | "resistance"
        | "upgrade_discount" | "stress_heal_received_percent" | "stress_dmg_received_percent"
        | "activity_side_effect_chance" | "disable_combat_skill_attribute" | "quirk_tag_evolution_duration"
        | "hp_heal_amount_received" | "disable_combat_skill")
}

// Only these six stat types
// multiply a newly attached duration by the critical result multiplier.
pub(crate) fn critical_duration(stat: u32) -> bool {
    matches!(stat, 4 | 5 | 34 | 35 | 36 | 88)
}
