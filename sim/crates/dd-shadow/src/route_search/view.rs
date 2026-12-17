use super::{Route, Settings};
use crate::{
    action::{DamageChange, TargetResult},
    battle_state::{Actor, ActorKey, BattleState, Side},
    combat_stats::Resolver,
    effects::Applied,
    healing::HealResult,
    native_schema::Value,
};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

// A candidate is scored many times but only published once. Keep values in
// their native representation until the plan formatter serializes the party.
#[derive(Clone, PartialEq, serde::Serialize)]
pub(super) struct HeroView {
    guid: u32,
    slot: Option<u32>,
    hero: String,
    name: String,
    hp: Json,
    pub hp_max: Option<f64>,
    stress: f64,
    alive: bool,
    deaths_door: bool,
    affliction: Option<String>,
    afflicted: bool,
    virtue: Option<String>,
    statuses: Vec<Status>,
    captured: bool,
    controlled: bool,
}

#[derive(Clone, PartialEq)]
pub(super) struct Hero {
    pub key: ActorKey,
    pub view: HeroView,
    pub(super) deficit: i32,
    pub stress: i32,
    pub hp_tenths: i32,
    pub remaining_dot_tenths: i64,
    pub dead: bool,
    pub door: bool,
    pub affliction: bool,
    pub lasting: BTreeSet<String>,
}

#[derive(Clone, PartialEq)]
pub(super) struct Summary {
    pub heroes: Vec<Hero>,
    pub loot_safe: bool,
    pub enemies: usize,
    pub enemy_hp: i32,
    // Remaining bodies, bodies that still need a death-class transition, and HP.
    pub farm_boss_progress: Option<(usize, usize, i32)>,
    pub teleport_threat: (usize, i32),
    pub round: u32,
}
impl Summary {
    pub(super) fn preserves_heroes(&self, old: &Self) -> bool {
        self.heroes.len() == old.heroes.len() && old.heroes.iter().all(|before| self.heroes.iter()
            .find(|after| after.key == before.key).is_some_and(|after|
                after.hp_tenths >= before.hp_tenths && after.stress <= before.stress
                && after.remaining_dot_tenths <= before.remaining_dot_tenths
                && after.lasting.is_subset(&before.lasting)
                && (!after.dead || before.dead) && (!after.door || before.door)
                && (!after.affliction || before.affliction)
                && (!after.view.controlled || before.view.controlled)
                && (!after.view.captured || before.view.captured)))
    }

    // Summary uses tenths for both HP and stress. A prisoner or a critically
    // injured hero takes precedence over a seemingly healthy party total.
    pub fn exposed(&self) -> bool {
        self.heroes.iter().any(|h| h.dead || h.door || h.affliction || h.view.captured
            || h.view.controlled || h.stress >= 850 || h.view.hp_max.is_none_or(|max|
                f64::from(h.hp_tenths) <= max * 10.0 / 3.0))
    }

    pub fn stress(&self) -> i32 {
        self.heroes.iter().map(|h| h.stress).sum()
    }
    pub fn deficit(&self) -> i32 {
        self.heroes.iter().map(|h| h.deficit).sum()
    }
    pub fn hp(&self) -> i32 {
        self.heroes.iter().map(|h| h.hp_tenths).sum()
    }
    pub fn battle_loss(&self) -> i32 {
        self.stress() - self.hp()
    }
    pub fn remaining_dot_tenths(&self) -> i64 {
        self.heroes.iter().map(|h| h.remaining_dot_tenths).sum()
    }
    pub fn dead(&self) -> usize {
        self.heroes.iter().filter(|h| h.dead).count()
    }
    pub fn health(&self) -> Vec<i32> {
        let mut health = self
            .heroes
            .iter()
            .map(|h| h.deficit + h.stress)
            .collect::<Vec<_>>();
        health.sort_unstable_by(|a, b| b.cmp(a));
        health
    }
}
pub(super) fn slot(a: &Actor) -> u32 {
    a.formation_mask.trailing_zeros() + 1
}
pub(super) fn actor(state: &BattleState, key: ActorKey) -> Option<&Actor> {
    state.actors.iter().find(|a| a.key == key)
}
pub(super) fn number(v: f32) -> f64 {
    (f64::from(v) * 10.0).round() / 10.0
}
fn field<'a>(state: &'a BattleState, a: &Actor, path: &str, name: &str) -> Option<&'a Value> {
    state
        .properties
        .value(&a.document, &format!("{path}/{name}"))
        .ok()
}
fn string(v: Option<&Value>) -> Option<&str> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}
fn buffs(state: &BattleState, a: &Actor) -> Result<Vec<String>, String> {
    state
        .properties
        .children(&a.document, &format!("{}/buff_group", a.actor_path))
}
#[derive(Clone, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub(super) enum Status {
    Stack { id: &'static str, rounds: Option<i32>, amount: f64 },
    Timer { id: &'static str, rounds: f64 },
    Flag { id: &'static str },
}

pub(super) fn statuses(
    state: &BattleState,
    a: &Actor,
    resolver: &Resolver<'_>,
) -> Result<Vec<Status>, String> {
    let mut result = Vec::new();
    for row in state.properties.buff_rows(a)? {
        let id = match row.field("stat_type") {
            Some(Value::Uint32(4)) => "blight",
            Some(Value::Uint32(5)) => "bleed",
            Some(Value::Uint32(36)) => "restoration",
            Some(Value::Uint32(88)) => "burn",
            _ => continue,
        };
        let rounds = match row.field("duration") {
            Some(Value::Int32(n)) if id != "burn" => Some(*n),
            _ => None,
        };
        let amount = match row.field("amount") {
            Some(Value::Float32 { bits, .. }) => f32::from_bits(*bits),
            _ => state.properties.float(&a.document, &format!("{}/buff_group/{}/amount", a.actor_path, row.name))?,
        };
        result.push(Status::Stack { id, rounds, amount: number(amount) });
    }
    if let Ok(timer) = state
        .properties
        .float_under(&a.document, &a.actor_path, "stunned")
        && timer > 0.0
    {
        result.push(Status::Timer { id: "stun", rounds: number(timer) });
    }
    for (name, id) in [("tagged", "mark"), ("stealthed", "stealth")] {
        if resolver.status(state, a, name)? {
            result.push(Status::Flag { id });
        }
    }
    Ok(result)
}
fn remaining_dot_tenths(statuses: &[Status]) -> i64 {
    let remaining: f64 = statuses.iter().filter_map(|status| match status {
        Status::Stack { id: "bleed" | "blight", rounds: Some(rounds), amount }
            if *rounds > 0 && *amount > 0.0 => Some(amount * f64::from(*rounds)),
        _ => None,
    }).sum();
    (remaining * 10.0).round() as i64
}

// Accumulate native values before the HUD rounds them to tenths.
#[derive(Default)]
struct LootHealth {
    count: usize,
    invalid: bool,
    hp: f64,
    maximum: f64,
    stress: f64,
}
impl LootHealth {
    fn observe(&mut self, hp: f32, maximum: Option<f32>, stress: f32) {
        let Some(max) = maximum.filter(|v| v.is_finite() && *v > 0.0) else {
            self.invalid = true;
            return;
        };
        let (hp, max) = (f64::from(hp), f64::from(max));
        if hp.is_finite() && hp * 5.0 > max * 3.0 && stress.is_finite() {
            self.count += 1;
            self.hp += hp;
            self.maximum += max;
            self.stress += f64::from(stress);
        } else {
            self.invalid = true;
        }
    }
    fn safe(&self) -> bool {
        !self.invalid && self.count == 4 && self.hp * 5.0 >= self.maximum * 4.0 && self.stress < 40.0
    }
}

pub(crate) fn safe_at_final_blow(state: &BattleState, game: &dd_data::combat::GameData) -> bool {
    let Ok(resolver) = Resolver::new(game) else { return false };
    let mut health = LootHealth::default();
    for hero in state.actors.iter().chain(&state.detached_actors).filter(|actor| actor.hero.is_some()) {
        if crate::lifecycle::hero_is_dead(state, hero) != Ok(false)
            || string(field(state, hero, &hero.path, "affliction_type_id")).is_some() {
            return false;
        }
        let Ok(hp) = state.hp(hero.key) else { return false };
        let Ok(stress) = state.properties.float(&hero.document, &format!("{}/m_Stress", hero.path))
            else { return false };
        health.observe(hp, resolver.hp_reaction_maximum(state, hero).ok(), stress);
    }
    health.safe()
}

pub(super) fn summary(
    state: &BattleState,
    resolver: &Resolver<'_>,
    prior: Option<&Summary>,
) -> Result<Summary, String> {
    let mut heroes = Vec::new();
    let mut health = LootHealth::default();
    let mut enemies = 0;
    let mut enemy_hp = 0;
    let mut teleport_threat = (0, 0);
    let farm_boss = state.input_context.farm_boss_search.as_ref();
    let mut farm_boss_progress = farm_boss.map(|_| (0, 0, 0));
    for a in state.actors.iter().chain(state.detached_actors.iter()) {
        let hp = state.hp(a.key)?;
        if a.key.side == Side::Monsters {
            if let Some(progress) = &mut farm_boss_progress
                && !a.is_corpse() && farm_boss.is_some_and(|scope| scope.contains(a.key))
            {
                progress.0 += 1;
                progress.1 += usize::from(crate::monster_life::awaits_death_skill(state, a));
                progress.2 += (hp.max(0.0) * 10.0).round() as i32;
            }
            if hp > 0.0 && !a.is_corpse() {
                enemies += 1;
                enemy_hp += (hp * 10.0).round() as i32;
                if a.definition.skills.iter().any(|skill| skill.tactical.boss.teleport) {
                    teleport_threat.0 += 1;
                    teleport_threat.1 += (hp * 10.0).round() as i32;
                }
            }
            continue;
        }
        let hero = a.hero.as_ref().ok_or("缺少英雄名称")?;
        let stress = state
            .properties
            .float(&a.document, &format!("{}/m_Stress", a.path))?;
        let dead = crate::lifecycle::hero_is_dead(state, a)?;
        let affliction = string(field(state, a, &a.path, "affliction_type_id"));
        let virtue = string(field(state, a, &a.path, "virtue_type_id"));
        let door = hp == 0.0 && !dead;
        let maximum = (!dead).then(|| resolver.hp_reaction_maximum(state, a).ok()).flatten();
        if !dead && affliction.is_none() {
            health.observe(hp, maximum, stress);
        }
        let mut lasting = BTreeSet::new();
        if field(state, a, &a.path, "visited_deaths_door") == Some(&Value::Bool(true)) {
            lasting.insert("visited_deaths_door".into());
        }
        if field(state, a, &a.path, "has_had_heart_attack") == Some(&Value::Bool(true)) {
            lasting.insert("has_had_heart_attack".into());
        }
        for id in state
            .properties
            .children(&a.document, &format!("{}/quirks", a.path))?
        {
            if let Ok(definition) = resolver.quirk_definition(&id)
                && definition["is_disease"] == true
            {
                // Evolving an existing Curse does not infect the Hero again.
                let vampire = definition["tags"].as_array().is_some_and(|tags| tags.iter().any(|tag| tag == "vampire"));
                lasting.insert(if vampire { "disease_vampire_passive".into() } else { id });
            }
        }
        let conditions = if dead { vec![] } else { statuses(state, a, resolver)? };
        // Only the stacks surviving the native victory cleanup count here.
        // This is a ranking measure. No further ticks change HP or stress.
        let remaining_dot_tenths = if state.context.phase == 0 {
            remaining_dot_tenths(&conditions)
        } else {
            0
        };
        let captured = state.detached_actors.iter().any(|prisoner| prisoner.key == a.key);
        let controlled = a.key.side == Side::Monsters;
        let view = HeroView {
            guid: a.key.guid, slot: (!captured && !controlled).then(|| slot(a)),
            hero: a.class.clone(), name: hero.name.clone(), hp: json!(number(hp.max(0.0))),
            hp_max: maximum.map(number), stress: number(stress), alive: !dead, deaths_door: door,
            affliction: affliction.or(virtue).map(str::to_owned), afflicted: affliction.is_some(),
            virtue: virtue.map(str::to_owned), statuses: conditions, captured, controlled,
        };
        heroes.push(Hero {
            key: ActorKey { side: Side::Heroes, guid: a.key.guid },
            view,
            deficit: maximum.map_or(0, |max| ((max - hp).max(0.0) * 10.0).round() as i32),
            stress: (stress * 10.0).round() as i32,
            hp_tenths: (hp * 10.0).round() as i32,
            remaining_dot_tenths,
            dead,
            door,
            affliction: affliction.is_some(),
            lasting,
        });
    }
    if let Some(prior) = prior {
        for hero in &prior.heroes {
            if heroes.iter().all(|h| h.key != hero.key) {
                let mut dead = hero.clone();
                dead.view.hp = json!(0);
                dead.view.alive = false;
                dead.view.deaths_door = false;
                dead.view.captured = false;
                dead.view.controlled = false;
                dead.dead = true;
                dead.hp_tenths = 0;
                dead.remaining_dot_tenths = 0;
                dead.door = false;
                heroes.push(dead);
            }
        }
    }
    heroes.sort_by_key(|h| (h.dead, h.view.slot));
    Ok(Summary {
        loot_safe: heroes.len() == 4 && health.safe(),
        heroes,
        enemies,
        enemy_hp,
        farm_boss_progress,
        teleport_threat,
        round: state.context.round,
    })
}
pub(super) fn unit_target(before: &BattleState, after: &BattleState, key: ActorKey) -> Json {
    let a = actor(before, key).or_else(|| actor(after, key));
    json!({"side":if key.side==Side::Heroes{"hero"}else{"enemy"},"slot":a.map(slot),
        "unit":a.or_else(|| before.detached_actors.iter().find(|a| a.key == key)).map(|a|a.class.as_str()),
        "guid":key.guid,"result":"none"})
}
pub(super) fn step(a: &Actor, round: u32, kind: &str, id: &str, targets: Vec<Json>) -> Json {
    json!({"round":round,"side":if a.key.side==Side::Heroes{"hero"}else{"enemy"},"slot":slot(a),
        "actor":a.class,"actor_guid":a.key.guid,"kind":kind,"id":id,"free":false,"targets":targets})
}
pub(super) fn automatic_steps(
    before: &BattleState,
    after: &BattleState,
    monsters: &[crate::monster_combat::Turn],
    dots: &[crate::dots::Tick],
    summary: &Summary,
) -> Vec<Json> {
    let mut automatic = Vec::new();
    for m in monsters {
        let c = &m.results.choice;
        if let Some(a) = actor(before, c.actor).or_else(|| actor(after, c.actor)) {
            let mut targets = skill_targets(
                before, after, c.target, &m.results.targets, &[], &m.healing, &m.effects,
            );
            for target in &mut targets {
                if m.fallen.iter().any(|actor| target["guid"] == json!(actor.guid) && target["side"] == "hero") {
                    target["killed"] = json!(true);
                }
            }
            let mut step = step(
                a,
                m.route_order.0,
                if c.actor.side == Side::Heroes { "auto" } else { "skill" },
                &c.skill,
                targets,
            );
            if c.skill == "kill_pill" || [actor(before, c.actor), actor(after, c.actor)].into_iter().flatten().any(|performer| {
                performer.definition.skills.iter().any(|skill| skill.id == c.skill && skill.tactical.boss.user_selected)
            }) {
                step["player_target_guid"] = json!(c.target.guid);
                step["player_target_cursor"] = json!(m.route_order.1);
                step["player_target_name"] = summary.heroes.iter().find(|hero| hero.key == c.target)
                    .map_or(Json::Null, |hero| json!(hero.view.name));
            }
            automatic.push((m.route_order.0, m.route_order.1, 1, step));
        }
    }
    for d in dots {
        if let Some(a) = actor(before, d.actor).or_else(|| actor(after, d.actor)) {
            let mut target = unit_target(before, after, d.actor);
            target["hp"] = json!(number(d.hp_after.max(0.0) - d.hp_before));
            target["killed"] =
                json!(if d.actor.side == Side::Monsters { d.hp_before > 0.0 && d.hp_after <= 0.0 }
                    else { d.hp_after < 0.0 });
            let id = if d.hp_after > d.hp_before {
                "restoration_tick"
            } else {
                "dot_tick"
            };
            automatic.push((
                d.route_order.0,
                d.route_order.1,
                0,
                step(a, d.route_order.0, "auto", id, vec![target]),
            ));
        }
    }
    automatic.sort_by_key(|(r, c, k, _)| (*r, *c, *k));
    automatic.into_iter().map(|(_, _, _, step)| step).collect()
}

pub(super) fn skill_targets(
    before: &BattleState,
    after: &BattleState,
    fallback: ActorKey,
    rolls: &[TargetResult],
    damage: &[DamageChange],
    healing: &[HealResult],
    effects: &[Applied],
) -> Vec<Json> {
    let mut targets = BTreeMap::new();
    for r in rolls {
        let mut t = unit_target(before, after, r.target);
        t["result"] = json!(if r.result.critical {
            "crit"
        } else if r.result.hit {
            "hit"
        } else {
            "miss"
        });
        targets.insert(r.target, t);
    }
    for d in damage {
        let t = targets
            .entry(d.target)
            .or_insert_with(|| unit_target(before, after, d.target));
        t["hp"] = json!(number(d.hp_after - d.hp_before));
        t["killed"] = json!(d.pending_death && d.target.side == Side::Monsters);
        t["deaths_door"] = json!(
            d.target.side == Side::Heroes
                && d.hp_before > 0.0
                && d.hp_after == 0.0
                && !d.pending_death
        );
    }
    for h in healing {
        let t = targets
            .entry(h.target)
            .or_insert_with(|| unit_target(before, after, h.target));
        t["result"] = json!(if h.critical { "crit" } else { "heal" });
        t["hp"] = json!(number(h.hp_after - h.hp_before));
    }
    for e in effects {
        let t = targets
            .entry(e.target)
            .or_insert_with(|| unit_target(before, after, e.target));
        if let (Some(b), Some(a)) = (e.stress_before, e.stress_after) {
            t["stress"] = json!(number(t["stress"].as_f64().unwrap_or(0.0) as f32 + a - b));
        }
        if e.accepted && e.buff.is_some() {
            let list = t
                .as_object_mut()
                .unwrap()
                .entry("applied")
                .or_insert_with(|| json!([]));
            list.as_array_mut().unwrap().push(json!(e.name));
        }
    }
    if targets.is_empty() {
        targets.insert(fallback, unit_target(before, after, fallback));
    }
    targets.into_values().collect()
}
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminalHero {
    pub guid: u32,
    pub formation: u32,
    pub hp_bits: u32,
    pub stress_bits: u32,
}
impl TerminalHero {
    pub fn valid(&self) -> bool {
        self.guid != 0
            && matches!(self.formation, 1 | 2 | 4 | 8)
            && f32::from_bits(self.hp_bits).is_finite()
            && f32::from_bits(self.stress_bits).is_finite()
    }
}

pub(super) fn terminal_party(state: &BattleState) -> Result<Vec<TerminalHero>, String> {
    state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .map(|a| {
            let stress = state
                .properties
                .float(&a.document, &format!("{}/m_Stress", a.path))?;
            Ok(TerminalHero {
                guid: a.key.guid,
                formation: a.formation_mask,
                hp_bits: state.hp(a.key)?.to_bits(),
                stress_bits: stress.to_bits(),
            })
        })
        .collect()
}

pub(super) fn checkpoint(state: &BattleState) -> Json {
    let steam = state.steam_qualification.is_some();
    let active = state.current_actor().ok().filter(|_| state.context.phase != 0).map(|a| a.key);
    let mut units = BTreeMap::new();
    for a in state.actors.iter().chain(state.detached_actors.iter()) {
        let key = format!("{:?}/{}", a.key.side, a.key.guid);
        let mut row = BTreeMap::new();
        for name in [
            "current_hp",
            "current_mode_id",
            "stunned",
            "controlling_actor_guid",
            "controlling_duration",
        ] {
            if let Some(v) = field(state, a, &a.actor_path, name) {
                row.insert(name, json!(v));
            }
        }
        for name in [
            "m_Stress",
            "affliction_type_id",
            "virtue_type_id",
            "visited_deaths_door",
            "has_had_heart_attack",
        ] {
            if let Some(v) = field(state, a, &a.path, name) {
                row.insert(name, json!(v));
            }
        }
        if let Ok(rows) = buffs(state, a) {
            let mut b = BTreeMap::new();
            for id in rows {
                let path = format!("{}/buff_group/{id}", a.actor_path);
                // Aiming only replaces the active hero's selection Buffs.
                // Fresh skill/target qualification still uses those live rows.
                if steam && Some(a.key) == active && a.key.side == Side::Heroes
                    && field(state, a, &path, "source") == Some(&Value::Uint32(2)) {
                    continue;
                }
                if let Ok(fields) = state.properties.children(&a.document, &path) {
                    let mut fields = fields.into_iter()
                        .filter_map(|k| field(state, a, &path, &k).map(|v| (k, json!(v))))
                        .collect::<BTreeMap<_, _>>();
                    if steam && field(state, a, &path, "stat_type") == Some(&Value::Uint32(34))
                        && let Ok(guid) = id.parse::<u32>()
                        && let Some(source) = state.input_context.horror_stress_sources.get(&(a.key, guid))
                    {
                        fields.insert("horror_stress_source".into(), json!(source));
                    }
                    b.insert(id, fields);
                }
            }
            row.insert("buffs", json!(b));
        }
        if steam {
            row.insert("immobilized", json!(a.immobilized));
            if a.hero.is_none() && a.definition.mechanics.lifecycle.lifetime.is_some()
                && let Some(age) = field(state, a, &a.path, "monster_class_check_counter")
            {
                row.insert("monster_class_check_counter", json!(age));
            }
            for name in ["enemy_rank_targets", "friendly_rank_targets"] {
                if let Some(value @ Value::Uint32(1..)) = field(state, a, &a.actor_path, name) {
                    row.insert(name, json!(value));
                }
            }
            if let Some(skip) = a.skip_combined_burn {
                row.insert("skip_combined_burn", json!(skip));
            }
            if let Some(spread) = a.death_wildfire_spread {
                row.insert("death_wildfire_spread", json!(spread));
            }
            if a.hero.is_some() {
                for name in [
                    "dd_test_survived",
                    "deaths_door_enter_effect_round_cooldown",
                    "is_death_heart_attack_completed",
                ] {
                    if let Some(value) = field(state, a, &a.path, name) {
                        row.insert(name, json!(value));
                    }
                }
            }
            if let Some(rows) = state.live_runtime_buffs.get(&a.key) {
                let modifiers = rows.iter().filter(|row| crate::raid_modifier011::is_modifier_row(row))
                    .map(|row| (row.name.as_str(), checkpoint_values(row)))
                    .collect::<Vec<_>>();
                if !modifiers.is_empty() {
                    row.insert("quest_modifier_buffs", json!(modifiers));
                }
                let companions = rows.iter().filter(|row| crate::captor011::is_companion_row(row))
                    .map(|row| (row.name.as_str(), checkpoint_values(row)))
                    .collect::<Vec<_>>();
                if !companions.is_empty() {
                    row.insert("companion_buffs", json!(companions));
                }
            }
            if let Some(dazed) = field(state, a, &a.actor_path, "dazed") {
                row.insert("dazed", json!(dazed));
            }
            if let Some(charges) = field(state, a, &a.actor_path, "health_damage_blocks") {
                row.insert("health_damage_blocks", json!(charges));
            }
            if let Some(active) = super::supplies::checkpoint_active_supplies(state, a) {
                row.insert("active_tracked_supplies", json!(active));
            }
            if let Some(count) = state.input_context.shard_dust_uses.get(&a.key) {
                row.insert("shard_dust_uses", json!(count));
            }
            if a.definition.mechanics.boss.full.is_some() {
                if let Ok(Some(guid)) = crate::captor011::attached_prisoner(state, a)
                    && state.input_context.fallen_attached_prisoners.contains(&guid)
                {
                    row.insert("prisoner_fallen_off_party", json!(true));
                }
                for (key, path) in [
                    ("prisoner_guid", "captor_full/prisoner_hero_roster_guid"),
                    ("prisoner_removed_from_party", "captor_full/did_remove_hero_from_party"),
                    ("prisoner_overstressed_at_capture", "captor_full/was_prisoner_overstressed_when_captured"),
                    ("previous_monster_class_hp", "previous_monster_class_hp"),
                ] {
                    if let Some(value) = field(state, a, &a.path, path) {
                        row.insert(key, json!(value));
                    }
                }
            }
            if a.hero.is_some()
                && let Some(buffs) = crate::trinket_events::passive_equipment(state, a.key.guid)
                    .filter(|buffs| !buffs.is_empty())
            {
                row.insert("passive_trinkets", json!(buffs.as_ref()));
            }
            if a.hero.is_some() {
                if Some(a.key) != active
                    && let Some(targets) = state.input_context.round_trinket_targets.get(&a.key.guid)
                {
                    let resolved = targets.iter().map(|key| {
                        key.filter(|key| state.actors.iter().any(|actor| actor.key == *key))
                    }).collect::<Vec<_>>();
                    row.insert("round_trinket_targets", json!(resolved));
                }
                let trinkets = format!("{}/trinkets/items", a.path);
                if let Ok(slots) = state.properties.children(&a.document, &trinkets) {
                    let equipped = slots.iter().filter_map(|slot| {
                        field(state, a, &format!("{trinkets}/{slot}"), "id")
                    }).collect::<Vec<_>>();
                    row.insert("trinkets", json!(equipped));
                    let counts = slots.iter().filter_map(|slot| {
                        field(state, a, &format!("{trinkets}/{slot}"), "triggers_remaining")
                            .map(|value| (slot, json!(value)))
                    }).collect::<BTreeMap<_, _>>();
                    if !counts.is_empty() {
                        row.insert("trinket_trigger_counts", json!(counts));
                    }
                    let transformed = slots.iter().filter_map(|slot| {
                        let path = format!("{trinkets}/{slot}");
                        (field(state, a, &path, "did_transform") == Some(&Value::Bool(true))).then(|| {
                            (slot, json!({
                                "hero_name": field(state, a, &path, "hero_name"),
                                "previous": field(state, a, &path, "previous_trinket_id"),
                            }))
                        })
                    }).collect::<BTreeMap<_, _>>();
                    if !transformed.is_empty() {
                        row.insert("trinket_transformations", json!(transformed));
                    }
                    let quest = slots.iter().filter_map(|slot| {
                        let path = format!("{trinkets}/{slot}");
                        let remaining = field(state, a, &path, "quest_uses_remaining");
                        let added_buffs = field(state, a, &path, "added_buffs");
                        if remaining.is_none() && !matches!(added_buffs, Some(Value::Words(ids)) if !ids.is_empty()) {
                            return None;
                        }
                        Some((slot, json!({
                            "remaining": remaining,
                            "used": field(state, a, &path, "used_during_quest"),
                            "added_buffs": added_buffs,
                            "gained": field(state, a, &path, "trinkets_gained_count"),
                        })))
                    }).collect::<BTreeMap<_, _>>();
                    if !quest.is_empty() {
                        row.insert("trinket_quest_state", json!(quest));
                    }
                }
            }
            if a.key.side == Side::Heroes {
                let path = format!("{}/quirks", a.path);
                if let Ok(ids) = state.properties.children(&a.document, &path) {
                    let clocks = ids.iter().filter_map(|id| {
                        field(state, a, &format!("{path}/{id}"), "evolution_duration_remaining")
                            .map(|value| (id, json!(value)))
                    }).collect::<BTreeMap<_, _>>();
                    if !clocks.is_empty() {
                        row.insert("quirk_evolution_clocks", json!(clocks));
                    }
                    row.insert("quirks", json!(ids));
                }
            }
            for collection in ["actor_dot", "battle_limited_combat_skill_uses"] {
                let path = format!("{}/{collection}", a.actor_path);
                let data = state.properties.subtree(&a.document, &path).ok()
                    .and_then(|node| checkpoint_values(&node));
                row.insert(collection, data.unwrap_or_else(|| json!({})));
            }
        }
        let rank = (!state.detached_actors.iter().any(|actor| actor.key == a.key)).then(|| slot(a));
        units.insert(key, json!({"class":a.class,"rank":rank,"values":row}));
    }
    let phase = if steam && state.context.phase == 30 { 29 } else { state.context.phase };
    let queue = if steam {
        // Store initiative semantics independently of native pointers/padding.
        json!(state.queue.iter().map(|row| (row.actor, row.priority_bits, row.is_bonus,
            row.skill_override, row.daze_deferred())).collect::<Vec<_>>())
    } else {
        json!(state.queue)
    };
    let battle_history = steam.then(|| {
        ["consecutive_monster_crits", "consecutive_monster_dodges",
            "current_hero_consecutive_miss_acc_buff"].into_iter().map(|name| {
            let value = state.properties.value("battle-heroes", &format!("/base_root/battle/{name}")).ok();
            (name, json!(value))
        }).collect::<BTreeMap<_, _>>()
    });
    let mut checkpoint = json!({"actor":active,
        "round":state.context.round,"cursor":state.context.cursor,"phase":phase,
        "battle_history":battle_history,
        "last_combat_actout":if steam {state.input_context.last_combat_actout} else {None},
        "last_combat_reaction":if steam {state.input_context.attack_comment_history()} else {None},
        "torch":state.context.torch_bits,"queue":queue,"units":units,"rng":state.rng.snapshot(),
        "plain_torch":state.input_context.plain_torch,
        "bloodlight_torch":state.input_context.bloodlight_torch,
        "torch_burn_down_enabled":state.input_context.torch_burn_down_enabled,
        "monster_death":if steam {crate::monster_life::describe(state)} else {Json::Null},
        "quest_modifier":crate::raid_modifier011::checkpoint(state),
        "farm_wave":crate::farm_wave::checkpoint(state),
        "controlled_burn_entries":state.input_context.controlled_burns,
        "inventory":inventory(state),
        "inventory_trinket_triggers":state.party.slots.iter().filter_map(|slot| {
            let item = slot.item.as_ref()?;
            crate::trinket_events::depletes_in_bag(&item.item_type, &item.id)
                .then(|| (&item.id, item.fields.get("triggers_remaining")))
        }).collect::<Vec<_>>(),
        "retained":state.input_context.retained_skills.iter()
            .filter(|(key,_)| !steam || Some(**key) != active
                && !state.detached_actors.iter().any(|hero| hero.key == **key))
            .collect::<Vec<_>>(),
        "prior_uses":state.input_context.hero_skill_uses.as_ref().map(|rows|rows.iter().map(|u|
            (u.round,u.cursor,u.actor,u.skill_hash,u.invalidating)).collect::<Vec<_>>())});
    if let Some(bound) = &state.steam_qualification {
        let mut statuses: Vec<_> = state.actors.iter().filter_map(|actor| {
            let keys = bound.friendly_target_status_keys(state, actor.key)?;
            (!keys.is_empty()).then_some((actor.key, keys))
        }).collect();
        if !statuses.is_empty() {
            statuses.sort_unstable_by_key(|(actor, _)| *actor);
            checkpoint["friendly_target_status_keys"] = json!(statuses);
        }
    }
    checkpoint
}

#[derive(Clone)]
pub(super) struct ExecutionCheckpoint {
    pub exact: String,
    pub playback: String,
    pub details: Json,
    phase: u32,
}

fn digest(value: &Json) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn normalize_playback_state(battle: &BattleState, state: &mut Json) {
    if battle.steam_qualification.is_some() {
        // Native Buff keys are local allocation IDs. Rebuilding selection
        // Buffs can advance the allocator even after those rows are gone.
        // Compare all still-active rows in native storage order, including
        // source, rules and durations. Checkpoint construction already
        // resolves the GUID-indexed Horror source to its owning row.
        for actor in battle.actors.iter().chain(battle.detached_actors.iter()) {
            let key = format!("{:?}/{}", actor.key.side, actor.key.guid);
            let values = state["units"][&key]["values"].as_object_mut().unwrap();
            let Some(rows) = values.get_mut("buffs").and_then(Json::as_object_mut) else {
                continue;
            };
            let Ok(ids) = buffs(battle, actor) else { continue };
            if rows.keys().any(|id| id.parse::<u32>().is_err()) {
                continue;
            }
            let ordered = ids.into_iter().filter_map(|id| rows.remove(&id)).collect::<Vec<_>>();
            debug_assert!(rows.is_empty());
            values.insert("buffs".into(), json!(ordered));
        }
    }
}

pub(super) fn playback_hash(battle: &BattleState) -> String {
    let mut state = checkpoint(battle);
    normalize_playback_state(battle, &mut state);
    digest(&state)
}

pub(super) fn execution_checkpoint(battle: &BattleState) -> ExecutionCheckpoint {
    let mut state = checkpoint(battle);
    let exact = digest(&state);
    normalize_playback_state(battle, &mut state);
    let playback = digest(&state);
    let supplies = state.as_object_mut().unwrap().remove("inventory");
    let details = json!({"combat":digest(&state), "supplies":supplies, "rng":state["rng"],
        "units":digest(&state["units"]), "queue":digest(&state["queue"])});
    ExecutionCheckpoint { exact, playback, details, phase: battle.context.phase }
}

fn checkpoint_values(node: &crate::native_tree::Node) -> Option<Json> {
    if let Ok(value) = node.value() {
        return Some(json!(value));
    }
    let fields = node.children().ok()?.iter()
        .map(|child| Some((child.name.clone(), checkpoint_values(child)?)))
        .collect::<Option<serde_json::Map<String, Json>>>()?;
    Some(Json::Object(fields))
}
pub(super) fn inventory(state: &BattleState) -> Vec<Json> {
    let mut counts = BTreeMap::new();
    for item in state
        .party
        .slots
        .iter()
        .filter_map(|s| s.item.as_ref())
        .filter(|i| i.item_type == "supply" || super::supplies::is_combat_supply(&i.item_type, &i.id))
    {
        *counts.entry(&item.id).or_insert(0) += item.amount;
    }
    counts
        .into_iter()
        .map(|(item, count)| json!({"item":item,"count":count}))
        .collect()
}
pub(super) type Loot = BTreeMap<(String, String), i64>;

pub(super) fn newly_earned_loot<'a>(loot: &'a Loot, transferred: &Loot) -> Cow<'a, Loot> {
    if transferred.is_empty() {
        return Cow::Borrowed(loot);
    }
    let mut earned = loot.clone();
    earned.retain(|key, amount| {
        *amount -= transferred.get(key).copied().unwrap_or(0);
        *amount > 0
    });
    Cow::Owned(earned)
}

pub(super) fn loot(state: &BattleState) -> Result<Loot, String> {
    let doc = "persist.raid.json";
    let path = "/base_root/loot/result/inventory_system/items";
    let mut items = Loot::new();
    for row in state.properties.children(doc, path)? {
        let field = |name| state.properties.value(doc, &format!("{path}/{row}/{name}"));
        let (Value::String(kind), Value::String(id), Value::Int32(amount)) =
            (field("type")?, field("id")?, field("amount")?)
        else {
            return Err("战利品条目类型未知".into());
        };
        if *amount <= 0 {
            return Err("战利品数量无效".into());
        }
        *items.entry((kind.clone(), id.clone())).or_default() += i64::from(*amount);
    }
    Ok(items)
}
pub(super) fn display(
    route: &Route,
    initial: &Summary,
    rank: usize,
    settings: &Settings,
    tags: &[&str],
    execution_root: Option<&ExecutionCheckpoint>,
) -> Json {
    let mut steps = Vec::new();
    let mut decision_steps = Vec::new();
    let mut checkpoint = execution_root;
    // Leg counters include any already consumed prefix of a reused route.
    let last = route.legs.last().map(|leg| leg.harm).unwrap_or_default();
    let mut previous = (initial.dead(), last.2.saturating_sub(route.doors),
                        last.4.saturating_sub(route.afflictions));
    for leg in route.legs.ordered() {
        let mut decision = json!({
            "round": leg.round, "cursor": leg.cursor, "actor_guid": leg.actor.guid,
            "step": steps.len(),
        });
        let mut risks = Vec::new();
        if leg.harm.0 > previous.0 { risks.push("death"); }
        if leg.harm.2 > previous.1 { risks.push("door"); }
        if leg.harm.4 > previous.2 { risks.push("affliction"); }
        if !risks.is_empty() { decision["risks"] = json!(risks); }
        previous = (leg.harm.0, leg.harm.2, leg.harm.4);
        if let Some(current) = checkpoint.take() {
            let after = leg.playback().checkpoint();
            decision["checkpoint"] = json!(current.playback);
            decision["exact_checkpoint"] = json!(current.exact);
            decision["checkpoint_details"] = current.details.clone();
            decision["after_action_checkpoint"] = json!(after.playback);
            decision["keep_selected"] = json!(matches!(leg.choice, super::Choice::Skill(_, _, true, _)));
            if matches!(leg.choice, super::Choice::Skill(..)) {
                decision["selection_phase"] = json!(current.phase);
            }
            checkpoint = Some(after);
        }
        decision_steps.push(decision);
        for step in &leg.playback().steps {
            let mut step = step.clone();
            step["n"] = json!(steps.len());
            if step["n"] == 0 && matches!(leg.choice, super::Choice::Skill(_, _, true, _)) {
                step["keep_selected"] = json!(true);
            }
            if !steps.is_empty() && step["kind"] == "pass" {
                step["confirm_dispatch"] = json!(true);
            }
            steps.push(step);
        }
    }
    let mut used = BTreeMap::new();
    for step in steps.iter().filter(|step| step["kind"] == "item") {
        if let Some(item) = step["id"].as_str() {
            *used.entry(item).or_insert(0) += 1;
        }
    }
    let used = used.into_iter().map(|(item, count)| json!({"item":item,"count":count})).collect::<Vec<_>>();
    let boss_boundary_only = route.state().context.phase != 0 && crate::farm_wave::boss_search_defeated(route.state());
    let loot_reason = (settings.loot_preview && route.loot.is_none() && !boss_boundary_only).then(|| {
        route
            .state()
            .route_loot_error
            .as_deref()
            .unwrap_or("尚未取得可预测的战利品结算")
    });
    let loot = route.loot.as_ref().map(|items| {
        items
            .iter()
            .map(|(key @ (kind, id), amount)| json!({
                "kind":kind,"item":id,"amount":amount,
                "recovered_amount":route.state().input_context.transferred_loot.get(key).copied().unwrap_or(0),
            }))
            .collect::<Vec<_>>()
    });
    let mut casualties = Vec::new();
    let diseases = route.summary.heroes.iter().flat_map(|hero| {
        let before = initial.heroes.iter().find(|old| old.key == hero.key);
        hero.lasting.iter().filter(move |id| {
            !matches!(id.as_str(), "visited_deaths_door" | "has_had_heart_attack")
                && !before.is_some_and(|old| old.lasting.contains(*id))
        }).map(move |id| json!({"hero":hero.view.name,"id":id}))
    }).collect::<Vec<_>>();
    let mut listed = std::collections::BTreeSet::new();
    for step in &steps {
        for target in step["targets"].as_array().into_iter().flatten() {
            if target["side"] != "hero" || target["killed"] != true {
                continue;
            }
            let Some(guid) = target["guid"].as_u64() else { continue };
            if listed.insert(guid) {
                let hero = route.summary.heroes.iter().find(|hero| u64::from(hero.key.guid) == guid);
                casualties.push(json!({"guid":guid,"round":step["round"],"step":step["n"],
                    "name":hero.map(|hero| hero.view.name.as_str()),"hero":target["unit"]}));
            }
        }
    }
    let mut row = json!({"id":format!("r{rank}"),"rank":rank,"tags":tags,
        "continued_from":route.continued_from,
        "assumptions":route.state().input_context.prediction_assumptions,
        "coverage":if route.ended{"complete"}else{"partial"},"loot":loot,"loot_reason":loot_reason,
        "casualties":casualties,"new_diseases":diseases,
        "stop":route.stop.as_ref().map(|r|json!({"after_step":steps.len().saturating_sub(1),"reason":r})),
        "totals":{"rounds":route.summary.round.saturating_sub(initial.round)+1,"deaths":route.summary.dead(),
            "deaths_door":route.doors,"deathblow_checks":route.deathblow_checks,
            "afflictions":route.afflictions,"lasting":route.lasting,
            "battle_loss":number((route.summary.battle_loss()-initial.battle_loss()) as f32/10.0),
            "hp_lost":number((initial.hp()-route.summary.hp()) as f32/10.0),
            "remaining_dot":route.ended.then(||route.summary.remaining_dot_tenths() as f64 / 10.0),
            "stress":number((route.summary.stress()-initial.stress()) as f32/10.0),"supplies_used":used},
        "party_end":route.summary.heroes.iter().map(|h|&h.view).collect::<Vec<_>>()});
    row["steps"] = Json::Array(steps);
    row["decision_steps"] = Json::Array(decision_steps);
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loot_health_checks_weighted_party_hp_each_hero_and_unrounded_stress() {
        let allows = |rows: &[(f32, f32, f32)]| {
            let mut health = LootHealth::default();
            for &(hp, max, stress) in rows { health.observe(hp, Some(max), stress); }
            health.safe()
        };
        let mut party = [(65.0, 100.0, 10.0), (19.0, 20.0, 10.0),
            (36.0, 40.0, 10.0), (40.0, 40.0, 9.99)];
        // Exactly 80% pooled HP; lower the current HP without relying on HUD rounding.
        assert!(allows(&party));
        party[0].0 -= 0.01;
        assert!(!allows(&party));
        party[0].0 = 100.0;
        party[1].0 = 12.0;
        assert!(!allows(&party));
        party[1].0 += 0.01;
        assert!(allows(&party));
        party[3].2 = 10.0;
        assert!(!allows(&party));
        assert!(!allows(&party[..3]));
    }

}
