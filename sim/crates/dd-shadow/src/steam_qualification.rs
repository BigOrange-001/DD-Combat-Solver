//! Same-decision qualification inputs for the Steam 28385 reader.
//! This component does not certify UI readiness, group expansion or a BattleState.
use crate::{
    battle_state::{ActorKey, Side},
    hp_gate,
    legal_actions::{
        self, ActorFacts, Gates, QualificationMatrix, RankOverrides, Rule, StatusCache, Verdict,
    },
    native_history,
    native_runtime::RuntimeInput,
    usage_limits,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const EXE_SHA: &str = "f9d914ca1d7d9ad3ff4f151a46e4853e532ce1f5f109f700b0c1381a3f7e0d12";

fn supported_hero_mode(game: &dd_data::combat::GameData, class: &str, mode: u32) -> Result<bool, String> {
    Ok(mode != 0 && (crate::turns::plain_hero_input_mode(game, class, mode).is_ok()
        || crate::mode_effect::duelist_stance(game, class, mode)?
        || crate::mode_effect::abomination_form(game, class, mode)
        || game.overlay.estimate_unmodeled && crate::mode_effect::ordinary_hero_round_mode(game, class, mode).is_ok()))
}

#[derive(Debug, Deserialize)]
pub struct Observation {
    schema: u32,
    steam_build: String,
    engine_build: u32,
    exe_sha256: String,
    #[serde(alias = "mode")]
    pub(crate) quest_id: String,
    runtime_sha256: String,
    history_sha256: String,
    process_birth: u64,
    battle: Boundary,
    selection: Selection,
    actors: Vec<Actor>,
    #[serde(default)]
    detached_heroes: Vec<Actor>,
    pass_button: Option<PassButton>,
    journal: Option<crate::loot::Journal>,
    trinket_catalog: Option<Vec<crate::trinket_loot::NativeDefinition>>,
    trinket_ownership: Option<BTreeMap<u32, u32>>,
    random_command_priority_skill: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct PassButton {
    enabled: bool,
    selected_index: i32,
}

impl PassButton {
    fn dispatches(&self, phase: u32) -> bool {
        self.enabled && self.selected_index == -1 && matches!(phase, 29 | 30)
    }
}

#[cfg(test)]
#[test]
fn steam_pass_needs_an_enabled_unselected_action_boundary() {
    let ready = PassButton { enabled: true, selected_index: -1 };
    assert!(ready.dispatches(29));
    assert!(ready.dispatches(30));
    assert!(!ready.dispatches(34));
    assert!(!PassButton { selected_index: 0, ..ready }.dispatches(30));
    assert!(!PassButton { enabled: false, ..ready }.dispatches(29));
}

#[derive(Debug, Deserialize)]
struct Boundary {
    round: u32,
    cursor: u32,
}

#[derive(Debug, Deserialize)]
struct Selection {
    phase: u32,
    actor_guid: u32,
    stage: String,
    selected_skill: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Actor {
    #[serde(default)]
    class: String,
    side: usize,
    index: usize,
    guid: u32,
    native_hero: bool,
    #[serde(default)]
    pass_actor_clear: bool,
    is_corpse: bool,
    friendly_target: bool,
    can_be_random_target: Option<bool>,
    target_modes: Vec<(u32, bool)>,
    actor: ActorInput,
    buffs: Vec<Buff>,
    #[serde(default)]
    equipped_skills: Vec<Skill>,
    history: Option<native_history::Hero>,
    controlled_selection: Option<ControlledSelection>,
    movement_address: Option<u64>,
    maximum_hp_stat: Option<MaximumHp>,
    hero: Option<HeroEquipment>,
}

#[derive(Debug, Deserialize)]
struct ControlledSelection {
    pointer: u64,
    skill: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HeroEquipment {
    trinkets: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ActorInput {
    formation_mask: u32,
    current_hp: f32,
    controlling_actor_guid: u32,
    controlling_duration: u32,
    current_mode_id: u32,
    immobilized: bool,
    stealth_bits: u32,
    target_gate_stat_bits: u32,
    target_status_keys: BTreeSet<i32>,
    blocking_status_bits: [u32; 12],
    blocking_status_reasons: [u32; 12],
    individual_skill_blocks: Vec<(u32, u32, u32)>,
    battle_limited_combat_skill_uses: Vec<(u32, u32)>,
}

#[derive(Debug, Deserialize)]
struct Buff {
    id: String,
    #[serde(default)]
    source: Option<u32>,
    #[serde(default)]
    saved: Option<bool>,
    stat_type: u32,
    amount: f32,
    rule: Option<u32>,
    is_false_rule: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct MaximumHp {
    raw_hex: String,
    add_bits: Vec<u32>,
    multiply_bits: Vec<u32>,
}

impl MaximumHp {
    pub(crate) fn stat(&self) -> Result<hp_gate::Stat, String> {
        let raw = (0..self.raw_hex.len()).step_by(2).map(|i| {
            self.raw_hex.get(i..i + 2).and_then(|v| u8::from_str_radix(v, 16).ok())
                .ok_or("invalid Steam maximum HP stat hex")
        }).collect::<Result<Vec<_>, _>>()?;
        hp_gate::Stat::from_raw(raw, self.add_bits.clone(), self.multiply_bits.clone())
    }
}

#[derive(Debug, Deserialize)]
struct Skill {
    #[serde(default)]
    rank: u32,
    id: String,
    address: u64,
    launch_bits: u32,
    target_bits: u32,
    qualification: SkillInput,
}

#[derive(Debug, Deserialize)]
struct SkillInput {
    id_hash: u32,
    candidate_for_random_command: Option<bool>,
    non_attack: bool,
    random: bool,
    self_only: bool,
    self_target_valid: bool,
    ignore_stealth: bool,
    requires_burning: bool,
    dmg_per_burn_stack_bits: Option<u32>,
    copy_burn_behind: Option<bool>,
    movement: bool,
    move_back: u32,
    move_forward: u32,
    heal_range: Option<[i32; 2]>,
    turn_limit: u32,
    battle_limit: u32,
    hp_range_bits: Option<[u32; 2]>,
    blocking_masks: Vec<(u32, u32)>,
    target_status_requirements: Vec<(u32, Vec<u32>)>,
    base_effect_ratings: Vec<i32>,
}

impl SkillInput {
    fn burn_fields_match(&self, model: &dd_data::combat::Skill) -> bool {
        let damage = (model.tactical.dmg_per_burn_stack as f32).to_bits();
        let copy = model.tactical.copy_burn_behind;
        self.dmg_per_burn_stack_bits.map_or(damage == 0, |bits| bits == damage)
            && self.copy_burn_behind.map_or(!copy, |flag| flag == copy)
    }
}

fn sha256(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn unique_map<T: Clone>(rows: &[(u32, T)]) -> Result<BTreeMap<u32, T>, String> {
    let map = rows.iter().cloned().collect::<BTreeMap<_, _>>();
    if map.len() != rows.len() {
        return Err("Steam qualification contains repeated map keys".into());
    }
    Ok(map)
}

impl Actor {
    fn facts(&self) -> ActorFacts {
        let state = &self.actor;
        let ids = self
            .buffs
            .iter()
            .map(|buff| buff.id.clone())
            .collect::<Vec<_>>();
        let rank = RankOverrides::from_complete_buff_ids(Some(&ids));
        ActorFacts {
            key: ActorKey {
                side: if self.side == 0 {
                    Side::Heroes
                } else {
                    Side::Monsters
                },
                guid: self.guid,
            },
            formation_mask: state.formation_mask,
            controlled: Verdict::observed(
                state.controlling_actor_guid != 0 && state.controlling_duration != 0,
            ),
            immobilized: Verdict::observed(state.immobilized),
            stealthed: Verdict::observed(f32::from_bits(state.stealth_bits) > 0.0),
            ignores_stealth: {
                let mut unknown = false;
                let active = self.buffs.iter().filter(|buff| buff.stat_type == 0x49)
                    .any(|buff| match (buff.rule, buff.is_false_rule) {
                        (Some(0), Some(invert)) => !invert, // Native rule 0 is always.
                        _ => { unknown = true; false }
                    });
                if active || !unknown {
                    Verdict::observed(active)
                } else {
                    Verdict::unknown("Steam 28385 ignore-stealth Buff condition unverified")
                }
            },
            attacks_any_launch_rank: rank.launch,
            attacks_any_target_rank: rank.target,
            valid_friendly_target: Verdict::observed(self.friendly_target),
            target_mode_allowed: Verdict::observed(
                self.target_modes
                    .iter()
                    .find(|(id, _)| *id == state.current_mode_id)
                    .is_none_or(|(_, allowed)| *allowed),
            ),
            is_corpse: self.is_corpse,
        }
    }
}
impl Skill {
    fn rule(&self) -> Result<Rule, String> {
        if self.launch_bits & !15 != 0 || self.target_bits & !0x10f != 0 {
            return Err("Steam skill uses an unrecognized rank encoding".into());
        }
        let skill = &self.qualification;
        Ok(Rule {
            skill: self.id.clone(),
            source_sha256: EXE_SHA.into(),
            launch_mask: Some(self.launch_bits),
            target_mask: self.target_bits & 15,
            non_attack: skill.non_attack,
            self_only: skill.self_only,
            self_target_valid: skill.self_target_valid,
            random: skill.random,
            group: self.target_bits & 0x100 != 0,
            ignore_stealth: skill.ignore_stealth,
            movement: skill
                .movement
                .then_some((skill.move_back, skill.move_forward)),
            requires_burning: skill.requires_burning,
            per_turn_limit: (skill.turn_limit != 0).then_some(skill.turn_limit),
            per_battle_limit: (skill.battle_limit != 0).then_some(skill.battle_limit),
            required_hp_range_bits: skill.hp_range_bits,
            valid_modes: Vec::new(),
        })
    }
}

impl Observation {
    pub(crate) fn equipped_rank(&self, guid: u32, class: &str, id: &str) -> Option<i32> {
        let actor = self.actors.iter().find(|actor| actor.native_hero && actor.side == 0
            && actor.guid == guid && actor.class == class)?;
        let mut candidates = actor.equipped_skills.iter().filter(|skill| skill.id == id);
        let skill = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        i32::try_from(skill.rank).ok()
    }

    pub(crate) fn append_special_hero_history(&self, input: &mut native_history::Input) -> Result<(), String> {
        let controlled = self.actors.iter().filter(|actor| actor.side == 1 && actor.native_hero);
        for actor in self.detached_heroes.iter().chain(controlled) {
            let Some(history) = &actor.history else { continue };
            if !actor.native_hero || history.guid != actor.guid || history.address == 0
                || (history.selected_pointer == 0) != history.selected_skill.is_none()
                || input.heroes.iter().any(|hero| hero.guid == history.guid || hero.address == history.address)
            {
                return Err("受控制或被关押英雄的技能或特质历史与实机身份不一致。".into());
            }
            input.heroes.push(history.clone());
        }
        Ok(())
    }

    pub(crate) fn attach_controlled_selections(&self, state: &mut crate::battle_state::BattleState) -> Result<(), String> {
        for row in &self.actors {
            let Some(selection) = &row.controlled_selection else { continue; };
            let key = ActorKey { side: Side::Monsters, guid: row.guid };
            if row.side != 1 || !row.native_hero || row.actor.controlling_actor_guid == 0
                || (selection.pointer == 0) != selection.skill.is_none()
            {
                return Err("invalid controlled Hero selection observation".into());
            }
            let actor = state.actors.iter().find(|actor| actor.key == key && actor.hero.is_some())
                .ok_or("selected controlled Hero absent")?;
            if let Some(id) = &selection.skill {
                if id == "move" && row.movement_address == Some(selection.pointer) {
                    state.input_context.known_empty_selections.insert(key);
                } else if actor.definition.skills.iter().any(|skill| skill.id == *id)
                    || actor.definition.mechanics.riposte.as_ref().is_some_and(|skill| skill.id == *id)
                {
                    state.input_context.retained_skills.insert(key, id.clone());
                } else {
                    return Err("invalid controlled Hero selected skill".into());
                }
            } else {
                state.input_context.known_empty_selections.insert(key);
            }
        }
        Ok(())
    }

    fn actor(&self, key: ActorKey) -> Option<&Actor> {
        self.actors
            .iter()
            .chain(&self.detached_heroes)
            .find(|entry| entry.guid == key.guid && (entry.side == 0) == (key.side == Side::Heroes))
    }
    pub(crate) fn immobilized(&self, key: ActorKey) -> Option<bool> {
        self.actor(key).map(|row| row.actor.immobilized)
    }

    fn original_actor(&self, actor: &crate::battle_state::Actor) -> Option<&Actor> {
        if actor.hero.is_some() {
            // Control changes the party key, but the native Hero retains
            // its class, class target predicates, and equipped skill slots.
            self.actors.iter().chain(&self.detached_heroes)
                .find(|entry| entry.native_hero && entry.guid == actor.key.guid && entry.class == actor.class)
        } else {
            self.actor(actor.key).filter(|entry| entry.class == actor.class)
        }
    }

    pub(crate) fn movement_selection(&self, key: ActorKey, pointer: u64) -> bool {
        self.actor(key).is_some_and(|actor| actor.native_hero && pointer != 0
            && match actor.movement_address {
                Some(address) => address == pointer,
                // Older capture schema recorded the selected native skill ID
                // for inactive Heroes, before it carried the class move pointer.
                None => key.guid != self.selection.actor_guid || self.selection.phase == 29,
            })
    }

    pub fn qualify(
        &self,
        runtime: &RuntimeInput,
        history: &native_history::Input,
        history_raw: &[u8],
    ) -> Result<QualificationMatrix, String> {
        let current = runtime.queue[runtime.cursor as usize]
            .actor
            .as_ref()
            .ok_or("Steam decision has no queue actor")?;
        let hero = history
            .heroes
            .iter()
            .find(|hero| hero.address == current.address)
            .ok_or("Steam decision has no current Hero history")?;
        let valid_stage = match (runtime.phase, self.selection.stage.as_str()) {
            (29, "awaiting_skill") => true,
            // Using a torch can clear the selected skill without leaving phase 30.
            (30, "awaiting_skill") => hero.selected_pointer == 0,
            (30, "targeting") => hero.selected_pointer != 0,
            _ => false,
        };
        if self.schema != 1
            || !matches!(self.steam_build.as_str(), "26437048" | "27064903")
            || self.engine_build != 28385
            || self.exe_sha256 != EXE_SHA
            || self.quest_id.is_empty()
            || self.runtime_sha256 != sha256(runtime.source_bytes())
            || self.history_sha256 != sha256(history_raw)
            || self.process_birth != history.process_birth
            || (self.battle.round, self.battle.cursor) != (runtime.round, runtime.cursor)
            || self.selection.actor_guid != current.guid
            || self.selection.phase != runtime.phase
            || self.selection.selected_skill != hero.selected_skill
            || !valid_stage
        {
            return Err("Steam observation disagrees with its build, I2, or H2".into());
        }

        let mut current_index = None;
        let mut seen = BTreeSet::new();
        for (index, actor) in self.actors.iter().enumerate() {
            let slot = runtime
                .parties
                .get(actor.side)
                .and_then(|party| party.slots.get(actor.index))
                .and_then(Option::as_ref)
                .ok_or("Steam observation includes an absent actor")?;
            if !seen.insert((actor.side, actor.index))
                || (
                    actor.guid,
                    actor.native_hero,
                    actor.actor.formation_mask,
                    actor.actor.current_hp.to_bits(),
                ) != (slot.guid, slot.is_hero, slot.formation_mask, slot.hp.bits)
            {
                return Err("Steam actor does not match its I2 slot".into());
            }
            if slot.address == current.address {
                current_index = Some(index);
            }
        }
        if seen.len()
            != runtime
                .parties
                .iter()
                .flat_map(|p| p.slots.iter().flatten())
                .count()
        {
            return Err("Steam observation is missing actors".into());
        }

        let index = current_index.ok_or("Steam observation is missing the current Hero")?;
        let performer = &self.actors[index];
        if self.selection.stage == "targeting"
            && !hero.selected_skill.as_ref().is_some_and(|name| {
                performer.equipped_skills.iter()
                    .any(|skill| skill.id == *name && skill.address == hero.selected_pointer)
                    || (name == "move" && performer.movement_address == Some(hero.selected_pointer))
            })
        {
            return Err("Steam targeting input lacks an observed equipped skill".into());
        }
        let facts = self.actors.iter().map(Actor::facts).collect::<Vec<_>>();
        let mut matrix = legal_actions::matrix(&facts[index], &facts, &[]);
        if performer.actor.current_mode_id != 0
            || facts[index].controlled != Verdict::Denied
            || runtime.parties[0].slots[performer.index]
                .as_ref()
                .unwrap()
                .skill_rank_override
                != Some(0)
        {
            matrix
                .unavailable
                .push("无法预测：Steam 特殊英雄模式的按钮资格尚未验证".into());
            return Ok(matrix);
        }
        let rules = performer
            .equipped_skills
            .iter()
            .map(|skill| {
                let rule = skill.rule()?;
                let gates = self.skill_gates(skill, performer, &facts, history, history_raw)?;
                Ok((rule, gates))
            })
            .collect::<Result<Vec<_>, String>>()?;
        matrix.skills = rules
            .iter()
            .map(|(rule, gates)| legal_actions::qualify(rule, &facts[index], &facts, gates))
            .collect();
        matrix
            .unavailable
            .push("无法预测：Steam 原版界面空闲、分派资格和完整战斗状态仍待核对".into());
        Ok(matrix)
    }

    fn skill_gates(
        &self,
        skill: &Skill,
        performer: &Actor,
        facts: &[ActorFacts],
        history: &native_history::Input,
        history_raw: &[u8],
    ) -> Result<Gates, String> {
        let skill = &skill.qualification;
        let state = &performer.actor;
        let masks = unique_map(&skill.blocking_masks)?;
        let cache = StatusCache {
            value_bits: state.blocking_status_bits,
            reasons: state.blocking_status_reasons,
        };
        let blocked =
            legal_actions::skill_blocking(Some(state.current_mode_id), Some(&masks), Some(&cache))
                .blocked;
        let skill_block = state
            .individual_skill_blocks
            .iter()
            .any(|&(hash, value, _)| hash == skill.id_hash && f32::from_bits(value) >= 0.0);
        let uses = unique_map(&state.battle_limited_combat_skill_uses)?;
        let limits = usage_limits::single_player(
            Some(skill.turn_limit),
            Some(skill.battle_limit),
            Some(skill.id_hash),
            Some(self.battle.round),
            Some(self.battle.cursor),
            Some(history.checked_skill_rows(history_raw)?),
            Some(&uses),
        )?;
        let maximum_hp = if let Some(stat) = performer
            .maximum_hp_stat
            .as_ref()
            .filter(|_| skill.hp_range_bits.is_some())
        {
            Some(stat.stat()?)
        } else {
            None
        };
        let required = unique_map(&skill.target_status_requirements)?;
        let mut gates = Gates::unavailable();
        gates.blocked = if skill_block {
            Verdict::Allowed
        } else {
            blocked
        };
        gates.turn_uses_available = limits.turn.available;
        gates.battle_uses_available = limits.battle.available;
        gates.hp_requirement_met = hp_gate::requirement(
            Some(skill.hp_range_bits.is_some()),
            Some(state.current_hp.to_bits()),
            maximum_hp.as_ref(),
            skill.hp_range_bits,
        );
        for (target, fact) in self.actors.iter().zip(facts) {
            gates.friendly_status_requirements.insert(
                fact.key,
                legal_actions::target_status_requirement(
                    Some(state.current_mode_id),
                    Some(&required),
                    Some(&target.actor.target_status_keys),
                ),
            );
            gates.burning_requirement.insert(
                fact.key,
                Verdict::observed(
                    target
                        .buffs
                        .iter()
                        .any(|buff| buff.stat_type == 0x58 && buff.amount > 0.0),
                ),
            );
            gates.has_any_extra_gate.insert(
                fact.key,
                legal_actions::has_any_extra_requirement(
                    Some(false),
                    Some(target.actor.target_gate_stat_bits),
                    Some(&skill.base_effect_ratings),
                ),
            );
        }
        Ok(gates)
    }
}

#[derive(Debug)]
pub(crate) struct Bound {
    observation: Observation,
    initial: QualificationMatrix,
    passive_trinkets: BTreeMap<u32, crate::trinket_events::EquippedBuffs>,
}

impl Bound {
    pub(crate) fn fixed_buff_source(&self, actor: &crate::battle_state::Actor, source: u32) -> bool {
        // These unsaved campaign/character rows are reconstructed separately
        // by the live stat resolver. Temporary skill and item rows come from
        // the projected actor and can disappear between decisions.
        matches!(source, 5 | 16 | 18 | 19 | 21)
            && self.observation.original_actor(actor).is_some_and(|row| row.buffs.iter()
                .any(|buff| buff.source == Some(source) && buff.saved == Some(false)))
    }

    pub(crate) fn has_native_corpse_class(&self, actor: &crate::battle_state::Actor) -> bool {
        // Steam 4c9633–4c9663 tests Class+0x48 for the exact "corpse"
        // base class ID. A newly instantiated class uses its authored family.
        self.observation.original_actor(actor)
            .map_or_else(|| actor.definition.mechanics.family == "corpse", |row| row.is_corpse)
    }

    pub(crate) fn live_skill_unblocked(
        &self, state: &crate::battle_state::BattleState, resolver: &crate::combat_stats::Resolver<'_>,
        actor: &crate::battle_state::Actor, skill_id: &str,
    ) -> Result<Option<bool>, String> {
        if resolver.individually_disabled(state, actor, skill_id)? { return Ok(Some(false)); }
        let Some(disabled) = resolver.disabled_skill_attributes(state, actor)? else { return Ok(None) };
        if disabled == 0 { return Ok(Some(true)); }
        let Some(skill) = self.observation.original_actor(actor).and_then(|row| {
            row.equipped_skills.iter().find(|skill| skill.id == skill_id)
        }) else { return Ok(None) };
        let path = format!("{}/current_mode_id", actor.actor_path);
        let crate::native_schema::Value::Uint32(mode) = state.properties.value(&actor.document, &path)? else {
            return Err("invalid native skill blocking mode".into());
        };
        let masks = unique_map(&skill.qualification.blocking_masks)?;
        Ok(Some(disabled & masks.get(mode).copied().unwrap_or_default() == 0))
    }

    pub(crate) fn can_be_random_target(&self, actor: &crate::battle_state::Actor) -> Result<bool, String> {
        // 5abcf6 is a MonsterClass byte, not a per-instance state.
        // A controlled Hero passes this check without a MonsterClass.
        if actor.hero.is_some() {
            return Ok(true);
        }
        let authored = actor.definition.mechanics.lifecycle.random_targetable;
        if self.observation.actor(actor.key).filter(|row| row.class == actor.class)
            .and_then(|row| row.can_be_random_target).is_some_and(|observed| observed != authored)
        {
            return Err("无法预测: native Monster random-target flag differs from its class definition".into());
        }
        Ok(authored)
    }

    pub(crate) fn random_command_skills(&self, actor: &crate::battle_state::Actor, mode: u32) -> Result<Vec<(&str, f32)>, String> {
        let priority = self.observation.random_command_priority_skill
            .ok_or("无法预测: random command priority selection input missing")?;
        let observed = self.observation.original_actor(actor).ok_or("random command hero absent")?;
        let mut choices = Vec::new();
        for skill in &observed.equipped_skills {
            let native = &skill.qualification;
            if !legal_actions::mode_selects_skill(mode, &skill.rule()?.valid_modes) {
                continue;
            }
            if native.candidate_for_random_command.ok_or("无法预测: random command skill eligibility absent")? {
                choices.push((skill.id.as_str(), if native.id_hash == priority { f32::MAX } else { 1.0 }));
            }
        }
        Ok(choices)
    }
    pub(crate) fn random_move_weights(
        &self,
        actor: &crate::battle_state::Actor,
        mode: u32,
        matrix: &QualificationMatrix,
        ranks: &[u32],
        move_launch: u32,
    ) -> Result<Vec<f32>, String> {
        let observed = self.observation.original_actor(actor).ok_or("random move hero absent")?;
        let usable_move = matrix.skills.iter().find(|row| row.skill == "move")
            .and_then(|row| row.action_gate.known()).ok_or("unknown native move blocking gate")?;
        let mut weights = ranks.iter().map(|rank| f32::from(usable_move && move_launch & rank != 0))
            .collect::<Vec<_>>();
        for skill in &observed.equipped_skills {
            let rule = skill.rule()?;
            if rule.movement.is_some() || !legal_actions::mode_selects_skill(mode, &rule.valid_modes) {
                continue;
            }
            let launch = rule.launch_mask.ok_or("random move skill launch mask absent")?;
            if !ranks.iter().any(|rank| launch & rank != 0) {
                continue;
            }
            let gate = matrix.skills.iter().find(|row| row.skill == skill.id)
                .and_then(|row| row.action_gate.known())
                .ok_or_else(|| format!("无法预测: RandomCommand movement weight for {}", skill.id))?;
            if gate {
                for (weight, rank) in weights.iter_mut().zip(ranks) {
                    if launch & rank != 0 {
                        *weight += 1.0;
                    }
                }
            }
        }
        Ok(weights)
    }

    pub(crate) fn friendly_reaction_requirements(
        &self,
        state: &crate::battle_state::BattleState,
        actor: &crate::battle_state::Actor,
        skill: &str,
    ) -> Result<Vec<u32>, String> {
        use crate::native_schema::Value;
        let observed = self.observation.original_actor(actor)
            .filter(|row| row.native_hero)
            .ok_or("无法预测: friendly reaction performer missing from Steam skill data")?;
        let entry = observed.equipped_skills.iter().find(|entry| entry.id == skill)
            .ok_or("无法预测: friendly reaction skill missing from Steam skill data")?;
        let Value::Uint32(mode) = state.properties.value(
            &actor.document, &format!("{}/current_mode_id", actor.actor_path),
        )? else {
            return Err("无法预测: friendly reaction performer mode encoding".into());
        };
        Ok(unique_map(&entry.qualification.target_status_requirements)?
            .remove(mode).unwrap_or_default())
    }

    pub(crate) fn passive_trinkets(&self, guid: u32) -> Option<&crate::trinket_events::EquippedBuffs> {
        self.passive_trinkets.get(&guid)
    }

    pub(crate) fn journal(&self) -> Option<&crate::loot::Journal> {
        self.observation.journal.as_ref()
    }

    pub(crate) fn trinket_catalog(&self) -> Option<&[crate::trinket_loot::NativeDefinition]> {
        self.observation.trinket_catalog.as_deref()
    }

    pub(crate) fn trinket_ownership(&self) -> Option<&BTreeMap<u32, u32>> {
        self.observation.trinket_ownership.as_ref()
    }

    pub(crate) fn fallen_equipment(&self, state: &crate::battle_state::BattleState) -> Result<BTreeMap<u32, u32>, String> {
        let living: BTreeSet<_> = state.actors.iter().chain(&state.detached_actors)
            .filter(|actor| actor.hero.is_some()).map(|actor| actor.key.guid).collect();
        let mut counts = BTreeMap::new();
        for actor in self.observation.actors.iter().chain(&self.observation.detached_heroes).filter(|actor|
            actor.native_hero && !living.contains(&actor.guid))
        {
            let hero = actor.hero.as_ref().ok_or("无法预测: fallen Hero equipment unavailable")?;
            for id in &hero.trinkets {
                *counts.entry(dd_data::dson013::hash(id)).or_default() += 1;
            }
        }
        Ok(counts)
    }

    pub(crate) fn original_zero_heal_range(
        &self,
        state: &crate::battle_state::BattleState,
        game: &dd_data::combat::GameData,
        actor: &crate::battle_state::Actor,
        skill: &str,
    ) -> Result<bool, String> {
        use crate::native_schema::Value;
        let observed = self
            .observation
            .original_actor(actor)
            .filter(|row| row.native_hero)
            .ok_or("缺少该英雄的原版技能数据")?;
        let slot = observed
            .equipped_skills
            .iter()
            .find(|entry| entry.id == skill)
            .ok_or("缺少已装备技能的原版定义")?;
        let trained = actor
            .hero
            .as_ref()
            .and_then(|hero| hero.skills.iter().find(|s| s.id == skill));
        let current = state.properties.value(
            &actor.document, &format!("{}/current_mode_id", actor.actor_path),
        )?;
        // The native skill keeps its fixed +364/+368 range. Mode selects
        // a different effect list within the same compiled skill.
        let same_mode_family = match *current {
            Value::Uint32(mode) => {
                let observed_mode = observed.actor.current_mode_id;
                (game.overlay.estimate_unmodeled && supported_hero_mode(game, &actor.class, mode)?
                    && supported_hero_mode(game, &actor.class, observed_mode)?)
                    || (crate::mode_effect::duelist_stance(game, &actor.class, mode)?
                    && crate::mode_effect::duelist_stance(game, &actor.class, observed_mode)?)
                    || (crate::mode_effect::abomination_form(game, &actor.class, mode)
                        && crate::mode_effect::abomination_form(game, &actor.class, observed_mode))
            }
            _ => false,
        };
        let unchanged_plain = *current == Value::Uint32(observed.actor.current_mode_id)
            && crate::turns::plain_hero_input_mode(game, &actor.class, observed.actor.current_mode_id).is_ok();
        if actor.hero_skill_rank_override != Some(0)
            || trained.is_none_or(|entry| i32::try_from(slot.rank).ok() != Some(entry.trained_rank))
            || !(unchanged_plain || same_mode_family)
        {
            return Err("英雄技能的原版等级或变身状态已变更".into());
        }
        Ok(slot.qualification.heal_range == Some([0, 0]))
    }

    pub(crate) fn new(
        observation: Observation,
        mut initial: QualificationMatrix,
        assumptions: &mut std::collections::BTreeSet<String>,
        state: &crate::battle_state::BattleState,
        game: &dd_data::combat::GameData,
        history: &native_history::Input,
        history_raw: &[u8],
        passive_trinkets: BTreeMap<u32, crate::trinket_events::EquippedBuffs>,
    ) -> Result<Self, String> {
        let current = state.current_actor()?;
        let current_observed = observation.actor(current.key).ok_or("Steam Hero qualification absent")?;
        let mode = current_observed.actor.current_mode_id;
        let supported_mode = supported_hero_mode(game, &current.class, mode)?
            && current.hero_skill_rank_override == Some(0)
            && current_observed.facts().controlled == Verdict::Denied;
        let facts = supported_mode.then(|| observation.actors.iter().map(Actor::facts).collect::<Vec<_>>());
        let source = state
            .game_sources
            .as_ref()
            .ok_or("Steam game definitions absent")?;
        for actor in state.actors.iter().chain(&state.detached_actors).filter(|a| a.key.side == Side::Heroes) {
            let entry = observation
                .actor(actor.key)
                .ok_or("Steam Hero qualification absent")?;
            let hero = actor
                .hero
                .as_ref()
                .ok_or("Steam Hero configuration absent")?;
            if entry.equipped_skills.len() != hero.skills.len() {
                return Err("Steam equipped skills differ from imported Hero".into());
            }
            for skill in &entry.equipped_skills {
                let slot = hero
                    .skills
                    .iter()
                    .find(|s| s.id == skill.id)
                    .ok_or("Steam equipped skill absent from imported Hero")?;
                if i32::try_from(skill.rank).ok() != Some(slot.trained_rank) {
                    let reason = format!("{} 的实机等级 {} 与存档等级 {} 不同", skill.id, skill.rank, slot.trained_rank);
                    if !game.overlay.estimate_unmodeled { return Err(reason); }
                    assumptions.insert(format!("{reason}，按已载入技能定义推演"));
                }
                let model = actor
                    .definition
                    .skills
                    .iter()
                    .find(|s| s.id == skill.id)
                    .ok_or("Steam skill absent from loaded game definitions")?;
                let mut expected = Rule::hero_skill(model, &source.sha256)?;
                let actual = skill.rule()?;
                expected.source_sha256 = actual.source_sha256.clone();
                if actor.key != current.key {
                    if game.overlay.estimate_unmodeled && !skill.qualification.burn_fields_match(model) {
                        assumptions.insert(format!("{} 的燃烧参数与实机不同，按已载入效果推演", skill.id));
                    }
                    continue;
                }
                if supported_mode {
                    if !legal_actions::mode_selects_skill(mode, &expected.valid_modes) {
                        continue;
                    }
                    expected.valid_modes.clear();
                }
                if expected != actual || !skill.qualification.burn_fields_match(model) {
                    if game.overlay.estimate_unmodeled {
                        assumptions.insert(format!("{} 的实机技能参数与文件不同，选取使用实机条件，结算使用已载入规则", skill.id));
                        let facts: Vec<_> = observation.actors.iter().map(Actor::facts).collect();
                        let performer = facts.iter().find(|row| row.key == current.key).ok_or("Steam Hero acting facts absent")?;
                        let gates = observation.skill_gates(skill, entry, &facts, history, history_raw)?;
                        initial.skills.retain(|row| row.skill != skill.id);
                        initial.skills.push(legal_actions::qualify(&actual, performer, &facts, &gates));
                    } else {
                        initial.skills.retain(|row| row.skill != skill.id);
                        initial.unavailable.push(format!("{}：实机技能定义与预测数据不同", skill.id));
                    }
                } else if let Some(facts) = facts.as_ref() {
                    let performer = facts.iter().find(|row| row.key == current.key)
                        .ok_or("Steam Hero acting facts absent")?;
                    let gates = observation.skill_gates(skill, entry, facts, history, history_raw)?;
                    initial.skills.push(legal_actions::qualify(&actual, performer, facts, &gates));
                }
            }
        }
        initial.ui_conditions = Some(crate::ui_qualification::Evaluation {
            input_idle: true,
            pass_button_gate: observation.pass_button.as_ref().is_some_and(|p| p.enabled),
            pass_callback_candidate: observation.pass_button.as_ref()
                .is_some_and(|p| p.dispatches(state.context.phase)),
            pass_execution_certified: false,
        });
        if let Some(button) = observation.pass_button.as_ref() {
            let allowed = button.dispatches(state.context.phase)
                && matches!(current.formation_mask, 1 | 2 | 4 | 8)
                && observation.actor(current.key).is_some_and(|a| a.native_hero
                    && a.pass_actor_clear && a.actor.controlling_actor_guid == 0
                    && a.actor.controlling_duration == 0 && (mode == 0 || supported_mode));
            initial.pass_qualification = Some(crate::pass_dispatch::Qualification {
                allowed,
                performer: current.key,
                destination: allowed.then_some(current.formation_mask.trailing_zeros() as i32),
                selection_after: u32::MAX,
                dispatch_certified: true,
                execution_certified: false,
            });
        }
        if (mode == 0 || supported_mode) && current.hero_skill_rank_override == Some(0) {
            let movement_facts = observation.actors.iter().map(Actor::facts).collect::<Vec<_>>();
            append_movement(&mut initial, game, current, &movement_facts, &source.sha256)?;
        }
        initial.unavailable = initial
            .unavailable
            .into_iter()
            .filter(|message| message.contains("技能定义")
                || !supported_mode && message.contains("特殊英雄模式"))
            .collect();
        Ok(Self {
            observation,
            initial,
            passive_trinkets,
        })
    }

    pub(crate) fn matrix(
        &self,
        state: &crate::battle_state::BattleState,
        game: &dd_data::combat::GameData,
    ) -> Result<QualificationMatrix, String> {
        self.matrix_with_opening_snapshot(state, game, true)
    }

    pub(crate) fn friendly_target_status_keys(
        &self, state: &crate::battle_state::BattleState, target: ActorKey,
    ) -> Option<BTreeSet<i32>> {
        if target.side != Side::Heroes {
            return None;
        }
        let same_turn = state.input_context.combat_teleport_destination.is_none()
            && (state.context.round, state.context.cursor)
                == (state.source_runtime.round, state.source_runtime.cursor);
        let mut keys = if same_turn {
            self.observation.actor(target)?.actor.target_status_keys.clone()
        } else {
            BTreeSet::new()
        };
        if let Some(refusals) = state.input_context.friendly_target_refusals.get(&target) {
            keys.extend(refusals);
        }
        Some(keys)
    }

    pub(crate) fn after_skill_selection(
        &self, state: &crate::battle_state::BattleState, game: &dd_data::combat::GameData,
    ) -> Result<QualificationMatrix, String> {
        self.matrix_with_opening_snapshot(state, game, false)
    }

    fn matrix_with_opening_snapshot(
        &self, state: &crate::battle_state::BattleState, game: &dd_data::combat::GameData, reuse_opening: bool,
    ) -> Result<QualificationMatrix, String> {
        let new_battle = state.input_context.combat_teleport_destination.is_some();
        if reuse_opening && !new_battle && state.context.phase == state.source_runtime.phase
            && state.context.round == state.source_runtime.round
            && state.context.cursor == state.source_runtime.cursor
            && state.rng.state("Rules")? == state.source_runtime.rules_seed
            && state.rng.state("Battle")? == state.source_runtime.battle_seed
            && state.input_context.friendly_target_refusals.is_empty()
        {
            return Ok(self.initial.clone());
        }
        use crate::{combat_stats::Resolver, native_schema::Value};
        let current = state.current_actor()?;
        let read = |actor: &crate::battle_state::Actor, field: &str| -> Result<u32, String> {
            match state
                .properties
                .value(&actor.document, &format!("{}/{field}", actor.actor_path))?
            {
                Value::Uint32(v) => Ok(*v),
                _ => Err(format!("未知单位字段 {field}")),
            }
        };
        let current_mode = read(current, "current_mode_id")?;
        let supported_mode = supported_hero_mode(game, &current.class, current_mode)?;
        if !matches!(state.context.phase, 29 | 30)
            || current.key.side != Side::Heroes
            || current_mode != 0 && !supported_mode
        {
            return Err("未覆盖的后续英雄决策状态。".into());
        }
        let current_row = self
            .observation
            .original_actor(current)
            .ok_or("后续行动者缺少原版职业数据。")?;
        let resolver = Resolver::new(game)?;
        let mut facts = vec![];
        for actor in state.actors.iter() {
            let mode = read(actor, "current_mode_id")?;
            let rank = resolver.route_rank_overrides(state, actor)?;
            let observed = self
                .observation
                .original_actor(actor)
                .filter(|_| !new_battle || actor.hero.is_some());
            let corpse = actor.is_corpse();
            let switching_captor = crate::captor011::steam_switching_captor(state, actor);
            let known_plain_mode = observed.is_none() && actor.key.side == Side::Monsters
                && actor.hero.is_none() && !corpse
                && crate::mode_effect::plain_monster_mode(game, &actor.class, mode)?;
            let ordinary_monster = observed.is_none() && actor.key.side == Side::Monsters
                && !corpse && actor.hero.is_none() && known_plain_mode
                && (switching_captor || crate::monster_life::available(state)
                    && (new_battle || state.input_context.changed_monster_classes.contains(&actor.key)
                        || !state.source_runtime.parties[1].slots.iter().flatten().any(|row| row.guid == actor.key.guid)));
            facts.push(ActorFacts {
                key: actor.key,
                formation_mask: actor.formation_mask,
                controlled: Verdict::observed(
                    read(actor, "controlling_actor_guid")? != 0
                        && read(actor, "controlling_duration")? != 0,
                ),
                immobilized: actor.immobilized.map_or_else(
                    || Verdict::unknown("换位资格未确认"), Verdict::observed,
                ),
                stealthed: Verdict::observed(resolver.status(state, actor, "stealthed")?),
                ignores_stealth: Verdict::observed(resolver.has_ignore_stealth_buff(state, actor)?),
                attacks_any_launch_rank: rank.launch,
                attacks_any_target_rank: rank.target,
                valid_friendly_target: match observed {
                    Some(row) => Verdict::observed(row.friendly_target),
                    None if corpse => Verdict::Denied,
                    None if ordinary_monster => Verdict::observed(actor.definition.mechanics.lifecycle.friendly_targetable),
                    None => Verdict::unknown("缺少目标职业定义"),
                },
                target_mode_allowed: match observed {
                    Some(row) => Verdict::observed(
                        row.target_modes
                            .iter()
                            .find(|(id, _)| *id == mode)
                            .is_none_or(|(_, allowed)| *allowed),
                    ),
                    None if (corpse && mode == 0) || ordinary_monster => Verdict::Allowed,
                    None => Verdict::unknown("缺少目标模式定义"),
                },
                is_corpse: observed.map_or(corpse, |row| row.is_corpse),
            });
        }
        let performer = facts
            .iter()
            .find(|a| a.key == current.key)
            .ok_or("后续行动者缺少操作状态。")?;
        let mut matrix = legal_actions::matrix(performer, &facts, &[]);
        matrix.unavailable.clear();
        let source = state.game_sources.as_ref().ok_or("缺少原版数据标识")?;
        let new_turn = new_battle || (state.context.round, state.context.cursor)
            > (state.source_runtime.round, state.source_runtime.cursor);
        let selection_reopened = !state.input_context.friendly_target_refusals.is_empty()
            && state.input_context.known_empty_selections.contains(&current.key);
        if (new_turn || selection_reopened) && (current_mode == 0 || supported_mode)
            && self.observation.pass_button.as_ref().is_some_and(|button| button.enabled)
            && current_row.native_hero && current_row.pass_actor_clear
            && performer.controlled == Verdict::Denied
            && matches!(current.formation_mask, 1 | 2 | 4 | 8)
        {
            matrix.pass_qualification = Some(crate::pass_dispatch::Qualification {
                allowed: true,
                performer: current.key,
                destination: Some(current.formation_mask.trailing_zeros() as i32),
                selection_after: u32::MAX,
                dispatch_certified: false,
                execution_certified: false,
            });
        }
        if current.hero_skill_rank_override == Some(0) {
            append_movement(&mut matrix, game, current, &facts, &source.sha256)?;
        }
        let empty_keys = BTreeSet::new();
        for model in &current.definition.skills {
            let Some(skill) = current_row
                .equipped_skills
                .iter()
                .find(|s| s.id == model.id)
            else {
                continue;
            };
            let rule = skill.rule()?;
            let mut expected = Rule::hero_skill(model, &source.sha256)?;
            expected.source_sha256 = rule.source_sha256.clone();
            if supported_mode {
                if !legal_actions::mode_selects_skill(current_mode, &expected.valid_modes) {
                    continue;
                }
                expected.valid_modes.clear();
            }
            if !game.overlay.estimate_unmodeled && (rule != expected || !skill.qualification.burn_fields_match(model)) {
                matrix
                    .unavailable
                    .push(format!("{}：实机技能定义与预测数据不同", model.id));
                continue;
            }
            let native = &skill.qualification;
            let masks = unique_map(&native.blocking_masks)?;
            let mut gates = Gates::source_limits(&rule);
            gates.blocked = legal_actions::skill_blocking(Some(current_mode), Some(&masks), None).blocked;
            if resolver.individually_disabled(state, current, &model.id)? {
                gates.blocked = Verdict::observed(true);
            } else if gates.blocked.known().is_none()
                && let Some(unblocked) = self.live_skill_unblocked(state, &resolver, current, &model.id)?
            {
                gates.blocked = Verdict::observed(!unblocked);
            }
            if let Some(range) = rule.required_hp_range_bits
                && let Ok(max) = resolver.hp_reaction_maximum(state, current)
            {
                let fraction = state.hp(current.key)? / max;
                gates.hp_requirement_met = Verdict::observed(
                    fraction >= f32::from_bits(range[0]) && fraction <= f32::from_bits(range[1]),
                );
            }
            if let Some(limit) = rule.per_turn_limit {
                let used = state.input_context.hero_skill_uses.as_ref().map(|rows| {
                    rows.iter()
                        .filter(|row| {
                            row.round == state.context.round
                                && row.cursor == Some(state.context.cursor)
                                && row.skill_hash == Some(native.id_hash)
                        })
                        .count() as u32
                });
                gates.turn_uses_available = usage_limits::result(Some(limit), used).available;
            }
            if let Some(limit) = rule.per_battle_limit {
                let group = format!("{}/battle_limited_combat_skill_uses", current.actor_path);
                let key = (native.id_hash as i32).to_string();
                let used = if state
                    .properties
                    .children(&current.document, &current.actor_path)?
                    .contains(&"battle_limited_combat_skill_uses".to_string())
                    && state
                        .properties
                        .children(&current.document, &group)?
                        .contains(&key)
                {
                    match state
                        .properties
                        .value(&current.document, &format!("{group}/{key}"))?
                    {
                        Value::Uint32(value) => *value,
                        _ => return Err("后续技能用量类型未知".into()),
                    }
                } else {
                    0
                };
                gates.battle_uses_available =
                    usage_limits::result(Some(limit), Some(used)).available;
            }
            let required = unique_map(&native.target_status_requirements)?;
            for (target, fact) in state.actors.iter().zip(&facts) {
                if rule.requires_burning && target.key.side != current.key.side {
                    let burning = crate::buffs::burn_row(state, target)?.is_some();
                    gates.burning_requirement.insert(fact.key, Verdict::observed(burning));
                }
                let known_keys = (!new_turn || state.route_loot.is_some())
                    .then(|| self.friendly_target_status_keys(state, target.key)).flatten();
                let keys = known_keys.as_ref().or_else(|| {
                    (new_turn && target.key.side == Side::Heroes
                        && required.get(&current_mode).is_some_and(|required| {
                            crate::trait_turns::require_no_block_reactions(state, game, target, required).is_ok()
                        })).then_some(&empty_keys)
                });
                gates.friendly_status_requirements.insert(
                    fact.key,
                    legal_actions::target_status_requirement(Some(current_mode), Some(&required), keys),
                );
                gates.has_any_extra_gate.insert(
                    fact.key,
                    legal_actions::has_any_extra_requirement(
                        Some(false),
                        None,
                        Some(&native.base_effect_ratings),
                    ),
                );
            }
            matrix
                .skills
                .push(legal_actions::qualify(&rule, performer, &facts, &gates));
        }
        Ok(matrix)
    }
}

fn append_movement(
    matrix: &mut QualificationMatrix, game: &dd_data::combat::GameData,
    actor: &crate::battle_state::Actor, facts: &[ActorFacts], source: &str,
) -> Result<(), String> {
    let performer = facts.iter().find(|row| row.key == actor.key).ok_or("Steam Move performer absent")?;
    let doc = game.hero_document(&actor.class)?;
    let mut records = doc.records_keyed("combat_move_skill");
    let Some(record) = records.next() else { return Ok(()) };
    if records.next().is_some() || dd_data::combat::text(record, "id")? != "move" {
        return Ok(());
    }
    let ranks = dd_data::combat::text(record, "launch")?;
    if ranks.is_empty() || !ranks.bytes().all(|rank| (b'1'..=b'4').contains(&rank)) {
        return Ok(());
    }
    let mut rule = Rule::hero_movement(actor.definition.move_back as u32, actor.definition.move_forward as u32, source)?;
    rule.launch_mask = Some(ranks.bytes().fold(0, |mask, rank| mask | 1 << (rank - b'1')));
    let mut gates = Gates::source_limits(&rule);
    gates.blocked = performer.controlled.clone();
    for target in facts.iter().filter(|row| row.key.side == Side::Heroes) {
        gates.friendly_status_requirements.insert(target.key, Verdict::Allowed);
        gates.has_any_extra_gate.insert(target.key, Verdict::Allowed);
    }
    matrix.skills.push(legal_actions::qualify(&rule, performer, facts, &gates));
    Ok(())
}
