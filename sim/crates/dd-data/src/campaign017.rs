//! Campaign source index. Cross-file alternatives stay ambiguous until an explicit selection.
use crate::{
    combat::{GameData, Result},
    content::ContentConfig,
    library,
    overlay::Overlay,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
pub const PROFILE: &str = "candidate-campaign-017";
pub const EFFECTS: &[&str] = &[
    "embark_party_buff",
    "idle_resolve_level",
    "bonus_recruit",
    "in_activity_buff",
    "activity_lock",
    "activity_cost_change",
    "provision_item_type_cost_change",
    "provision_item_type_amount_change",
    "upgrade_tag_discount",
    "free_activity",
    "dead_recruit",
    "remove_quest_hero_level_restriction",
    "upgrade_tag_free",
    "idle_buff",
    "plot_quest",
    "trinket_retention_add_from_storage",
    "stage_coach_bonus_recruits",
    "remove_vampire",
    "stress_treatment_debuff",
    "districts_unlocked",
    "bonus_currency",
    "shard_buff",
    "quirked_recruit",
    "event_cost",
    "roster_disease_heal",
    "roster_stress_heal",
    "trinket_sell_multiplier",
    "idle_negative_quirk_remove",
    "heirloom_gain_multiplier",
    "nomad_wagon_trinket_discount",
    "bonus_recruit_stage_coach_level",
];
pub fn source_path(p: &str) -> bool {
    crate::town016::source_path(p)
        || p.starts_with("trinkets/") && p.ends_with(".rarities.trinkets.json")
        || p == "campaign/roster/roster.contagion.json"
        || p == "dungeons/_shared/shared.json"
        || p == "scripts/raid_settings.json"
        || p.starts_with("campaign/town_events/")
            && p.ends_with(".json")
            && !p.starts_with("campaign/town_events/arena.")
        || p.starts_with("campaign/progression/") && p.ends_with(".json")
}
pub fn fields(v: &Value, allowed: &[&str], kind: &str) -> Result<()> {
    for k in v
        .as_object()
        .ok_or_else(|| format!("{kind} requires object"))?
        .keys()
    {
        if !allowed.contains(&k.as_str()) {
            return Err(format!("unknown {kind} field {k}"));
        }
    }
    Ok(())
}
pub fn uint(v: &Value, k: &str) -> Result<u32> {
    crate::town016::uint(v, k)
}
pub fn array<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>> {
    v[k].as_array()
        .ok_or_else(|| format!("missing campaign array {k}"))
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Candidates {
    pub version: String,
    pub source: String,
    pub semantics: BTreeMap<String, String>,
    pub parameters: BTreeMap<String, f64>,
    pub protected_award_categories: BTreeSet<String>,
    pub protected_rarities: BTreeSet<String>,
}
impl Candidates {
    pub fn documented() -> Result<Self> {
        serde_json::from_str(include_str!("../../../data/campaign-candidates-017.json"))
            .map_err(|e| e.to_string())
    }
    pub fn validate(&self) -> Result<()> {
        if self != &Self::documented()? {
            return Err("unknown/modified campaign candidates".into());
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Data {
    #[serde(default)]
    pub rarities: Option<crate::retention017::Rarities>,
    pub content: ContentConfig,
    pub candidates: Candidates,
    pub events: BTreeMap<String, Value>,
    pub settings: BTreeMap<String, Value>,
    pub guarantees: BTreeMap<String, Value>,
    pub tables: BTreeMap<String, Value>,
    pub modifiers: BTreeMap<String, Value>,
    pub quests: BTreeMap<String, Value>,
    pub goals: BTreeMap<String, Value>,
    pub types: BTreeMap<String, Value>,
    pub goal_groups: BTreeMap<String, Value>,
    pub resolved_conflicts: BTreeMap<String, Value>,
    pub town_goal_ids: BTreeSet<String>,
    pub wave_modifiers: BTreeMap<String, Value>,
    #[serde(default)]
    pub prisoner: Value,
    pub infestation: Value,
    pub contagion: Value,
    pub exit: Value,
    pub restrictions: Value,
    pub sources: BTreeMap<String, Vec<String>>,
}
fn put(m: &mut BTreeMap<String, Value>, id: &str, v: Value) {
    library::insert_json(m, id.into(), v)
}
fn leaf(m: &mut BTreeMap<String, Value>, id: &str, v: Value) {
    put(m, id, json!({"value":v}))
}
impl Data {
    pub fn load(g: &GameData, candidates: Candidates) -> Result<Self> {
        Self::load_overlay(&g.overlay, candidates)
    }
    pub fn load_overlay(o: &Overlay, candidates: Candidates) -> Result<Self> {
        candidates.validate()?;
        let mut d = Self {
            rarities: crate::retention017::Rarities::load(o)?,
            content: o.config.clone(),
            candidates,
            events: BTreeMap::new(),
            settings: BTreeMap::new(),
            guarantees: BTreeMap::new(),
            tables: BTreeMap::new(),
            modifiers: BTreeMap::new(),
            quests: BTreeMap::new(),
            goals: BTreeMap::new(),
            types: BTreeMap::new(),
            goal_groups: BTreeMap::new(),
            resolved_conflicts: BTreeMap::new(),
            town_goal_ids: BTreeSet::new(),
            wave_modifiers: BTreeMap::new(),
            prisoner: Value::Null,
            infestation: Value::Null,
            contagion: Value::Null,
            exit: Value::Null,
            restrictions: Value::Null,
            sources: BTreeMap::new(),
        };
        for p in o
            .paths
            .keys()
            .filter(|p| p.starts_with("trinkets/") && p.ends_with(".rarities.trinkets.json"))
        {
            d.sources.insert(
                p.clone(),
                o.sources(p)
                    .iter()
                    .map(|i| o.layers[*i].id.clone())
                    .collect(),
            );
        }
        for p in o.paths.keys().filter(|p| {
            (p.starts_with("campaign/town_events/")
                && !p.starts_with("campaign/town_events/arena.")
                || p.starts_with("campaign/quest/")
                || p.starts_with("campaign/progression/")
                || p.as_str() == "campaign/roster/roster.contagion.json"
                || p.as_str() == "dungeons/_shared/shared.json")
                && p.ends_with(".json")
        }) {
            d.sources.insert(
                p.clone(),
                o.sources(p)
                    .iter()
                    .map(|i| o.layers[*i].id.clone())
                    .collect(),
            );
            for bytes in o.read_campaign_versions(p)? {
                let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{p}: {e}"))?;
                if p == "dungeons/_shared/shared.json" {
                    fields(&v, &["prisoner_spawn_data"], "shared dungeon spawning")?;
                    fields(
                        &v["prisoner_spawn_data"],
                        &["hero_spawn_difficulty_table"],
                        "prisoner spawn table",
                    )?;
                    merge_single(
                        &mut d.prisoner,
                        &v["prisoner_spawn_data"],
                        "prisoner spawning",
                    )?;
                } else if p.starts_with("campaign/town_events/") {
                    fields(
                        &v,
                        &["events", "settings", "quest_type_event_guarantees"],
                        "town event document",
                    )?;
                    if let Some(rows) = v["events"].as_array() {
                        for raw in rows {
                            validate_event(raw)?;
                            let mut event = raw.clone();
                            for k in [
                                "town_ambience_paramater_ids",
                                "tone",
                                "sprite",
                                "sprite_attachment",
                                "custom_frame_id",
                                "tutorial_ids",
                                "interaction_texture_id",
                                "interaction_click_sound",
                                "interaction_tooltip",
                            ] {
                                event.as_object_mut().unwrap().remove(k);
                            }
                            let id = event["id"].as_str().ok_or("event missing ID")?.to_string();
                            put(&mut d.events, &id, event);
                        }
                    }
                    if let Some(rows) = v["settings"].as_array() {
                        for row in rows {
                            fields(
                                row,
                                &["id", "event_chance_per_town_visits"],
                                "event setting",
                            )?;
                            put(
                                &mut d.settings,
                                row["id"].as_str().ok_or("setting missing ID")?,
                                row.clone(),
                            );
                        }
                    }
                    if let Some(rows) = v["quest_type_event_guarantees"].as_array() {
                        for row in rows {
                            fields(
                                row,
                                &["dungeon_type", "quest_type", "event_id"],
                                "quest event guarantee",
                            )?;
                            put(
                                &mut d.guarantees,
                                &format!(
                                    "{}:{}",
                                    row["dungeon_type"].as_str().ok_or("missing dungeon")?,
                                    row["quest_type"].as_str().ok_or("missing quest type")?
                                ),
                                row.clone(),
                            );
                        }
                    }
                } else if p.starts_with("campaign/quest/") {
                    fields(
                        &v,
                        &[
                            "generation",
                            "plot_quests",
                            "goals",
                            "town_progression_goal_ids",
                            "types",
                            "fail_penalty",
                            "regroup_penalty",
                            "restriction",
                            "modifiers",
                        ],
                        "quest document",
                    )?;
                    if let Some(rows) = v["modifiers"].as_array() {
                        for row in rows {
                            put(
                                &mut d.wave_modifiers,
                                row["id"].as_str().ok_or("missing wave modifier ID")?,
                                row.clone(),
                            );
                        }
                    }
                    if let Some(rows) = v["town_progression_goal_ids"].as_array() {
                        for id in rows {
                            d.town_goal_ids.insert(
                                id.as_str()
                                    .ok_or("invalid town progression goal ID")?
                                    .into(),
                            );
                        }
                    }
                    for (key, target) in [
                        ("plot_quests", &mut d.quests),
                        ("goals", &mut d.goals),
                        ("types", &mut d.types),
                    ] {
                        if let Some(rows) = v[key].as_array() {
                            for row in rows {
                                let id =
                                    row["id"].as_str().ok_or("quest library entry missing ID")?;
                                let mut functional = row.clone();
                                if key == "types" {
                                    if let Some(lists) = row["goal_lists"].as_array() {
                                        for list in lists {
                                            put(
                                                &mut d.goal_groups,
                                                &format!(
                                                    "{id}:{}",
                                                    list["dungeon"]
                                                        .as_str()
                                                        .ok_or("goal group dungeon missing")?
                                                ),
                                                json!({"groups":list["goals"]}),
                                            );
                                        }
                                    }
                                    functional.as_object_mut().unwrap().remove("goal_lists");
                                }
                                put(target, id, functional);
                            }
                        }
                    }
                    if let Some(groups) = v["generation"].as_object() {
                        for (group, values) in groups {
                            fields(
                                &json!({group:values}),
                                &["dungeon", "difficulty", "type", "rewards", "number"],
                                "quest generation group",
                            )?;
                            for (key, value) in
                                values.as_object().ok_or("invalid generation group")?
                            {
                                if key == "comment" {
                                    continue;
                                }
                                let id = format!("{group}.{key}");
                                match key.as_str() {
                                    "generated_dungeons"
                                    | "available_quests_table"
                                    | "heirloom_type_map"
                                    | "heirloom_amount_table"
                                    | "trinket_chance_table" => {
                                        for row in value
                                            .as_array()
                                            .ok_or("invalid keyed generation rows")?
                                        {
                                            let logical = match key.as_str() {
                                                "generated_dungeons" => row["id"].as_str(),
                                                "available_quests_table" | "heirloom_type_map" => {
                                                    row["dungeon"].as_str()
                                                }
                                                "heirloom_amount_table" => row["type"].as_str(),
                                                _ => row["rarity"].as_str(),
                                            }
                                            .ok_or("missing generation logical ID")?;
                                            let suffix = if key == "trinket_chance_table" {
                                                format!(
                                                    "{logical}:{}",
                                                    row["dungeon"].as_str().unwrap_or("*")
                                                )
                                            } else {
                                                logical.into()
                                            };
                                            let mut functional = row.clone();
                                            functional.as_object_mut().unwrap().remove("comment");
                                            put(
                                                &mut d.tables,
                                                &format!("{id}:{suffix}"),
                                                functional,
                                            );
                                        }
                                    }
                                    "number_of_quests_per_town_visit_table_modifier" => {
                                        leaf(&mut d.modifiers, &format!("{p}:{id}"), value.clone())
                                    }
                                    "generated_quests_max_threshold"
                                    | "generated_resolve_level_difficulties"
                                    | "item_table"
                                    | "resolve_xp_table"
                                    | "number_of_quests_per_town_visit_table" => {
                                        leaf(&mut d.tables, &id, value.clone())
                                    }
                                    _ => return Err(format!("unsupported generation table {id}")),
                                }
                            }
                        }
                    }
                    if v.get("fail_penalty").is_some() {
                        merge_single(&mut d.exit, &v, "quest exit penalties")?;
                    }
                    if v.get("restriction").is_some() {
                        merge_single(&mut d.restrictions, &v, "quest restrictions")?;
                    }
                } else if p == "campaign/roster/roster.contagion.json" {
                    fields(&v, &["idle", "building", "activity"], "town contagion")?;
                    for key in ["idle", "building", "activity"] {
                        for row in array(&v, key)? {
                            fields(
                                row,
                                &[
                                    "quirk_tag",
                                    "base_contraction_chance",
                                    "disease_resistance_addition_mod",
                                    "disease_resistance_multiplication_mod",
                                    "contraction_chance_per_infected_hero",
                                    "min_chance",
                                    "max_chance",
                                    "max_contraction_percent",
                                    "roster_infected_limit_percent",
                                ],
                                "town contagion row",
                            )?;
                            if row["quirk_tag"].as_str() != Some("vampire") {
                                return Err("unknown town contagion tag".into());
                            }
                            for k in [
                                "base_contraction_chance",
                                "disease_resistance_addition_mod",
                                "disease_resistance_multiplication_mod",
                                "contraction_chance_per_infected_hero",
                                "min_chance",
                                "max_chance",
                                "max_contraction_percent",
                                "roster_infected_limit_percent",
                            ] {
                                if !row[k].as_f64().is_some_and(f64::is_finite) {
                                    return Err(format!("invalid town contagion number {k}"));
                                }
                            }
                        }
                    }
                    merge_single(&mut d.contagion, &v, "town contagion")?;
                } else if p.ends_with("infestation.progression.json") {
                    fields(&v, &["infestation"], "infestation document")?;
                    merge_single(&mut d.infestation, &v["infestation"], "infestation")?;
                } else if p.ends_with("progression.json") {
                    fields(&v, &["dungeon"], "progression")?;
                    for (k, v) in v["dungeon"].as_object().ok_or("missing progression")? {
                        leaf(&mut d.tables, &format!("progression.{k}"), v.clone());
                    }
                } else {
                    return Err(format!("unsupported campaign source {p}"));
                }
            }
        }
        let key = "number.number_of_quests_per_town_visit_table";
        if d.tables.get(key).is_some_and(Value::is_array) {
            let path = "campaign/quest/number.quest.generation.json";
            let base = o
                .layers
                .iter()
                .position(|l| l.id == "base")
                .ok_or("missing explicit base count source")?;
            let raw: Value = serde_json::from_slice(&o.read_campaign_source(path, base)?)
                .map_err(|e| e.to_string())?;
            let original = &raw["generation"]["number"]["number_of_quests_per_town_visit_table"];
            let modifier=&d.modifiers.get("campaign/quest/crimson_court.quest.generation.json:number.number_of_quests_per_town_visit_table_modifier").ok_or("missing courtyard count delta for explicit selection")?["value"];
            let a = original
                .as_array()
                .ok_or("invalid original quest count table")?;
            let b = modifier
                .as_array()
                .filter(|b| b.len() == a.len())
                .ok_or("invalid courtyard count delta")?;
            let sum = a
                .iter()
                .zip(b)
                .map(|(a, b)| {
                    Ok(json!(
                        a.as_u64()
                            .ok_or("invalid quest count")?
                            .checked_add(b.as_u64().ok_or("invalid quest count delta")?)
                            .ok_or("quest count overflow")?
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            let variants = d.tables[key].as_array().unwrap();
            if variants.len() != 2
                || !variants.contains(&json!({"value":original}))
                || !variants.contains(&json!({"value":sum}))
            {
                return Err(
                    "unrecognized quest-count conflict; explicit candidate does not apply".into(),
                );
            }
            d.resolved_conflicts.insert(key.into(),json!({"alternatives":d.tables[key],"selection":"base_plus_distinct_modifiers","reason":"courtyard full table already includes its separate delta; avoid double count","source_layer":"base"}));
            leaf_replace(&mut d.tables, key, original.clone());
        }
        d.validate_field_campaign_sources()?;
        Ok(d)
    }
    pub fn event(&self, id: &str) -> Result<&Value> {
        library::unique_json(&self.events, id, "town event")
    }
    pub fn table(&self, id: &str) -> Result<&Value> {
        library::unique_json(&self.tables, id, "campaign table")
    }
    pub fn value(&self, id: &str) -> Result<&Value> {
        Ok(&self.table(id)?["value"])
    }
    fn validate_field_campaign_sources(&self) -> Result<()> {
        if !self.infestation.is_null() {
            fields(
                &self.infestation,
                &["activity_levels", "sequence_elements"],
                "infestation",
            )?;
            let mut activities = BTreeSet::new();
            for row in array(&self.infestation, "activity_levels")? {
                fields(
                    row,
                    &[
                        "id",
                        "infestation_curio",
                        "short_curio_count",
                        "med_curio_count",
                        "long_curio_count",
                        "dungeons",
                    ],
                    "infestation activity",
                )?;
                let id = row["id"].as_str().ok_or("missing activity ID")?;
                if !["none", "low", "medium", "high"].contains(&id) || !activities.insert(id) {
                    return Err("unknown/duplicate infestation activity".into());
                }
                if row["infestation_curio"].as_str().is_none_or(str::is_empty) {
                    return Err("missing infestation curio".into());
                }
                for key in ["short_curio_count", "med_curio_count", "long_curio_count"] {
                    let a = array(row, key)?;
                    if a.len() != 2
                        || a[0]
                            .as_u64()
                            .zip(a[1].as_u64())
                            .is_none_or(|(lo, hi)| lo > hi || hi > 10000)
                    {
                        return Err("invalid infestation curio count range".into());
                    }
                }
                for region in array(row, "dungeons")? {
                    if !["crypts", "weald", "warrens", "cove"]
                        .iter()
                        .any(|id| region == id)
                    {
                        return Err("unsupported infestation region".into());
                    }
                }
            }
            let mut ids = BTreeSet::new();
            for row in array(&self.infestation, "sequence_elements")? {
                fields(
                    row,
                    &[
                        "id",
                        "plot_quest_dependency",
                        "town_event_dependency",
                        "activity_level",
                        "minimum_duration_week",
                        "maximum_duration_week",
                        "show_ui",
                        "clear_additional_mashes",
                    ],
                    "infestation sequence",
                )?;
                let id = row["id"]
                    .as_str()
                    .ok_or("missing infestation sequence ID")?;
                if !ids.insert(id)
                    || !row["activity_level"]
                        .as_str()
                        .is_some_and(|id| activities.contains(id))
                    || uint(row, "minimum_duration_week")? > uint(row, "maximum_duration_week")?
                {
                    return Err("invalid infestation sequence reference/timing".into());
                }
                for field in ["show_ui", "clear_additional_mashes"] {
                    if !row[field].is_boolean() {
                        return Err("invalid infestation flag".into());
                    }
                }
                for (field, table) in [
                    ("plot_quest_dependency", &self.quests),
                    ("town_event_dependency", &self.events),
                ] {
                    let id = row[field]
                        .as_str()
                        .ok_or("missing infestation dependency")?;
                    if !id.is_empty() {
                        library::unique_json(table, id, "infestation dependency")?;
                    }
                }
            }
        }
        if !self.prisoner.is_null() {
            fields(
                &self.prisoner,
                &["hero_spawn_difficulty_table"],
                "prisoner spawning",
            )?;
            let mut keys = BTreeSet::new();
            for row in array(&self.prisoner, "hero_spawn_difficulty_table")? {
                fields(row, &["key", "data"], "prisoner difficulty")?;
                let key = uint(row, "key")?;
                if ![1, 3, 5, 6].contains(&key) || !keys.insert(key) {
                    return Err("unsupported/duplicate prisoner difficulty".into());
                }
                for choice in array(row, "data")? {
                    fields(choice, &["chance", "value"], "prisoner choice")?;
                    if choice["chance"]
                        .as_f64()
                        .is_none_or(|w| !w.is_finite() || w < 0.)
                    {
                        return Err("invalid prisoner choice weight".into());
                    }
                    let v = &choice["value"];
                    fields(
                        v,
                        &[
                            "level",
                            "hero_type_tags",
                            "starting_positive_quirks",
                            "starting_negative_quirks",
                            "starting_camping_skills",
                            "starting_shared_camping_skills",
                            "starting_combat_skills",
                        ],
                        "prisoner generation",
                    )?;
                    uint(v, "level")?;
                    array(v, "hero_type_tags")?;
                    for k in [
                        "starting_positive_quirks",
                        "starting_negative_quirks",
                        "starting_camping_skills",
                        "starting_shared_camping_skills",
                        "starting_combat_skills",
                    ] {
                        fields(&v[k], &["min", "max"], "prisoner count")?;
                        if uint(&v[k], "min")? > uint(&v[k], "max")? || uint(&v[k], "max")? > 100 {
                            return Err("invalid prisoner count range".into());
                        }
                    }
                }
            }
        }
        Ok(())
    }
    pub fn audit(&self) -> Value {
        let errors = self
            .events
            .keys()
            .filter_map(|id| self.event(id).err().map(|e| (id, e)))
            .collect::<BTreeMap<_, _>>();
        let effects = self
            .events
            .values()
            .filter_map(|v| v["data"].as_array())
            .flatten()
            .filter_map(|v| v["type"].as_str())
            .collect::<BTreeSet<_>>();
        let conflicts = self
            .tables
            .iter()
            .filter(|(_, v)| v.is_array())
            .map(|(k, _)| k)
            .collect::<Vec<_>>();
        json!({"profile":PROFILE,"content":self.content,"candidates":self.candidates,"counts":{"events":self.events.len(),"effect_types":effects.len(),"plot_quests":self.quests.len(),"goals":self.goals.len(),"tables":self.tables.len()},"events":self.events,"event_errors":errors,"effect_types":effects,"settings":self.settings,"guarantees":self.guarantees,"tables":self.tables,"table_conflicts":conflicts,"resolved_conflicts":self.resolved_conflicts,"goal_groups":self.goal_groups,"wave_modifiers":self.wave_modifiers,"town_goal_ids":self.town_goal_ids,"modifiers":self.modifiers,"quests":self.quests,"goals":self.goals,"types":self.types,"infestation":self.infestation,"rarities":self.rarities.as_ref().map(|r|r.audit()),"prisoner_spawn":self.prisoner,"contagion":self.contagion,"exit":self.exit,"restrictions":self.restrictions,"sources":self.sources})
    }
}
fn leaf_replace(m: &mut BTreeMap<String, Value>, id: &str, v: Value) {
    m.insert(id.into(), json!({"value":v}));
}
fn merge_single(target: &mut Value, v: &Value, kind: &str) -> Result<()> {
    if !target.is_null() && target != v {
        return Err(format!("ambiguous {kind}"));
    }
    *target = v.clone();
    Ok(())
}
pub fn validate_event(v: &Value) -> Result<()> {
    fields(
        v,
        &[
            "id",
            "base_chance",
            "per_not_rolled_additional_chance",
            "cooldown",
            "requirements",
            "data",
            "is_unique",
            "priority",
            "town_ambience_paramater_ids",
            "tone",
            "sprite",
            "sprite_attachment",
            "custom_frame_id",
            "tutorial_ids",
            "interaction_texture_id",
            "interaction_click_sound",
            "interaction_tooltip",
        ],
        "town event",
    )?;
    v["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("event needs ID")?;
    for k in ["base_chance", "per_not_rolled_additional_chance"] {
        if !v[k].as_f64().is_some_and(|x| x.is_finite() && x >= 0.) {
            return Err(format!("invalid event weight {k}"));
        }
    }
    if v.get("is_unique").is_some_and(|v| !v.is_boolean()) {
        return Err("invalid event unique flag".into());
    }
    uint(v, "cooldown")?;
    if let Some(p) = v.get("priority")
        && !["normal", "high", "higher", "highest"]
            .contains(&p.as_str().ok_or("invalid event priority")?)
    {
        return Err("unsupported event priority".into());
    }
    fields(
        &v["requirements"],
        &[
            "minimum_week",
            "dead_heroes",
            "hero_level_counts",
            "upgrades_purchased",
            "trinket_storage_count",
            "available_plot_quest",
            "finished_plot_quests",
            "infestation_sequences",
            "minimum_number_of_district_buildings",
            "building_unlocked",
        ],
        "event requirements",
    )?;
    for key in ["minimum_week", "dead_heroes", "trinket_storage_count"] {
        uint(&v["requirements"], key)?;
    }
    for key in ["available_plot_quest", "building_unlocked"] {
        if v["requirements"].get(key).is_some_and(|v| !v.is_string()) {
            return Err(format!("invalid event requirement {key}"));
        }
    }
    for key in [
        "hero_level_counts",
        "upgrades_purchased",
        "finished_plot_quests",
        "infestation_sequences",
    ] {
        if v["requirements"].get(key).is_some_and(|v| !v.is_array()) {
            return Err(format!("invalid event requirement {key}"));
        }
    }
    for key in ["hero_level_counts", "upgrades_purchased"] {
        for row in array(&v["requirements"], key)? {
            if key == "hero_level_counts" {
                fields(row, &["level", "count"], "hero count requirement")?;
                uint(row, "level")?;
                uint(row, "count")?;
            } else {
                fields(row, &["tree_id", "requirement_code"], "upgrade requirement")?;
                for field in ["tree_id", "requirement_code"] {
                    row[field]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or("invalid upgrade requirement identifier")?;
                }
            }
        }
    }
    for key in ["finished_plot_quests", "infestation_sequences"] {
        if let Some(rows) = v["requirements"][key].as_array()
            && rows.iter().any(|v| v.as_str().is_none_or(str::is_empty))
        {
            return Err(format!("invalid event requirement IDs {key}"));
        }
    }
    if v["requirements"]
        .get("minimum_number_of_district_buildings")
        .is_some()
    {
        uint(&v["requirements"], "minimum_number_of_district_buildings")?;
    }
    for row in array(v, "data")? {
        fields(
            row,
            &["type", "string_data", "number_data"],
            "town event effect",
        )?;
        let kind = row["type"].as_str().ok_or("missing event effect type")?;
        if !EFFECTS.contains(&kind) {
            return Err(format!("unsupported town event effect {kind}"));
        }
        row["string_data"]
            .as_str()
            .ok_or("invalid event effect string")?;
        if !row["number_data"].as_f64().is_some_and(f64::is_finite) {
            return Err("invalid event effect amount".into());
        }
    }
    Ok(())
}
