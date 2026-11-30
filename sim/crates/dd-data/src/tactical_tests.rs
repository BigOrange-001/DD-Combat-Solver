use crate::{
    combat::{GameData, Target},
    mechanics::{Brain, Desire, read_buff},
};
use serde_json::json;

#[test]
fn tactical_schema_rejects_unknown_misplaced_and_incomplete_data() {
    let mut g = GameData::load(&crate::default_game_dir()).unwrap();
    let brain = g
        .monster("skeleton_captain_A")
        .unwrap()
        .mechanics
        .brain
        .unwrap();
    for value in [
        json!({"type":"stun_skill","data":{"base_chance":1,"non_stunned_heroes_min":5}}),
        json!({"type":"random_skill","data":{"base_chance":1,"marked_heroes_min":2,"marked_heroes_max":1}}),
        json!({"type":"random_skill","data":{"base_chance":1,"heroes_min":true}}),
        json!({"type":"random_skill","data":{"base_chance":1,"future_predicate":0}}),
        json!({"type":"random_skill","data":{"base_chance":1,"has_bleed":true}}),
        json!({"type":"effect_key_status_skill","data":{"base_chance":1}}),
        json!({"type":"effect_key_status_skill","data":{"base_chance":1,"effect_key_status":"unknown"}}),
        json!({"type":"ally_alive_skill","data":{"base_chance":1}}),
        json!({"type":"performer_dot_skill","data":{"base_chance":1,"has_bleed":false,"has_poison":false}}),
        json!({"type":"specific_skill","data":{"base_chance":1,"combat_skill_id":"missing"}}),
        json!({"type":"next_initiative_target","data":{"base_chance":1}}),
    ] {
        let mut b = brain.clone();
        b.skill_selection_desires = vec![serde_json::from_value::<Desire>(value.clone()).unwrap()];
        assert!(b.validate(&["ground_pound".into()]).is_err(), "{value}");
    }
    let mut b: Brain = brain;
    b.skill_selection_desires[0].data.base_chance = f64::INFINITY;
    assert!(b.validate(&["ground_pound".into()]).is_err());
    for t in ["??1234", "~?1234", "@@1234", "1235", "~@~1234"] {
        assert!(Target::parse(t).is_err(), "{t}");
    }
    assert_eq!(Target::parse("@~1234"), Target::parse("~@1234"));
    assert!(Target::parse("?1234").unwrap().random);
    for parameters in [
        ".guard 1 .duration 0",
        ".riposte 1 .riposte_on_hit_chance_add 2 .riposte_on_miss_chance_add 1",
        ".cure 2",
        ".dotBurn 2 .unknown 1",
        ".dotHpHeal 2 .queue maybe",
        ".heal_percent 1.1",
        ".clear_tag 1 .riposte_on_hit_chance_add 1",
        ".health_damage_blocks 10001",
        ".buff_type damage_received_percent .buff_amount 0.1 .duration -2",
        ".clear_debuff 1 .swap_source_and_target true",
    ] {
        let raw =
            format!("effect: .name probe .target target .chance 100% .on_hit true {parameters}");
        g.effects
            .records
            .extend(crate::darkest::parse_str(&raw).records);
        assert!(g.effect("probe").is_err(), "{parameters}");
        g.effects.records.pop();
    }
    let original = g
        .buffs
        .values()
        .find(|v| v["rule_type"] == "always" && v["stat_type"] == "combat_stat_add")
        .unwrap()
        .clone();
    for (key, value) in [
        ("unknown", json!(false)),
        ("amount", json!("bad")),
        ("remove_if_not_active", json!("invalid")),
        ("consume_on_rule_active", json!("invalid")),
        ("attack_additional_effect_ids", json!("invalid")),
    ] {
        let mut v = original.clone();
        v[key] = value;
        let lib = [("probe".into(), v)].into_iter().collect();
        assert!(read_buff(&lib, "probe").is_err(), "{key}");
    }
}
