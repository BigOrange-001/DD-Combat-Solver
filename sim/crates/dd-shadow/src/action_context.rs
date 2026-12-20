//! Pre-decision input history for original state that SaveBattle omits.
//! Controlled input prefixes and hash-bound, already compared earlier shadow
//! states can reconstruct unsaved fields. No current expected combat result,
//! RNG message or afterstate enters the kernel.
use crate::{
    battle_state::{ActorKey, Side},
    capture004::Capture,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputContext {
    pub(crate) prediction_assumptions: std::sync::Arc<BTreeSet<String>>,
    /// Stop at the native phase-47 handoff before advancing initiative.
    pub(crate) stop_at_settlement: bool,
    pub(crate) steam_boss_rules: bool,
    /// Set only during the native Death's Door entry effect callback.
    pub(crate) deaths_door_entry_actor: Option<ActorKey>,
    pub(crate) steam_recovery_rows_observed: bool,
    pub(crate) queued_critical_recoveries: Option<Vec<(ActorKey, bool)>>,
    pub(crate) monster_base_class_hashes: BTreeMap<String, u32>,
    pub(crate) linked_deaths: BTreeSet<ActorKey>,
    pub(crate) monster_effect_deaths: Vec<ActorKey>,
    pub(crate) spawn_callback_depth: u8,
    pub(crate) compacted_attack_deaths: BTreeSet<ActorKey>,
    pub(crate) replacement_ranks_dirty: bool,
    pub(crate) settled_result_deaths: BTreeSet<ActorKey>,
    pub(crate) loot_death_started: BTreeSet<ActorKey>,
    pub(crate) planned_monster_targets: std::collections::VecDeque<ActorKey>,
    pub(crate) pending_monster_targets: Vec<ActorKey>,
    pub(crate) teleport_destinations: Option<Vec<String>>,
    pub(crate) combat_teleport_destination: Option<String>,
    pub(crate) farm_wave: Option<crate::farm_wave::Wave>,
    pub(crate) farm_boss_search: Option<crate::farm_wave::BossSearch>,
    pub(crate) newly_detached_prisoner: Option<ActorKey>,
    pub(crate) detached_heroes: Option<Vec<crate::captor011::DetachedHero>>,
    /// Dead roster Heroes still referenced by a captor's occupied class.
    pub(crate) fallen_attached_prisoners: BTreeSet<u32>,
    pub(crate) auxiliary_rng: Option<dd_rng_exact::Minstd>,
    pub(crate) auxiliary_used: bool,
    pub(crate) recorded_locale: Option<String>,
    /// The original client's active language for labels created after this decision.
    pub(crate) active_localization: Option<String>,
    pub(crate) monster_user_target: Option<ActorKey>,
    pub(crate) tainted_well: Option<bool>,
    pub(crate) miasmal_orchard: Option<bool>,
    pub(crate) raid_modifier: Option<crate::raid_modifier011::Context>,
    pub(crate) controlled_burns: Vec<crate::controlled_burn::Entry>,
    /// Actor+108c requests during Attack post-effects, drained before rerank.
    pub(crate) forced_move_targets: Option<BTreeMap<ActorKey, u32>>,
    /// Ordered source-6 and source-7 Buffs after native equipment refresh.
    pub(crate) passive_trinket_changes: BTreeMap<u32, crate::trinket_events::EquippedBuffs>,
    /// Live Actor+8f0 references needed by equipped round-end events.
    pub(crate) round_trinket_targets: BTreeMap<u32, Vec<Option<ActorKey>>>,
    /// Live Horror Buff StressSource, which the save serializer omits.
    pub(crate) horror_stress_sources: BTreeMap<(ActorKey, u32), u32>,
    /// Opposing types still represented in a Hero's cached received-stress stat.
    pub(crate) cached_stress_enemy_types: BTreeMap<u32, std::sync::Arc<BTreeMap<String, usize>>>,
    /// Steam Hero +1438. Older snapshots leave the per-hero map absent.
    pub(crate) tracked_supply_buffs: BTreeMap<ActorKey, BTreeMap<u32, Vec<u32>>>,
    pub(crate) torch_burn_down_enabled: Option<bool>,
    /// Active lighting with no authored item Buffs or item effects.
    pub(crate) plain_torch: Option<(bool, u32)>,
    /// Native bloodlight torch policy and the current tile's use gate.
    pub(crate) bloodlight_torch: Option<bool>,
    /// Native Area kind used by in-room and in-corridor Buff rules.
    pub(crate) combat_area_kind: Option<u32>,
    pub(crate) combat_party_walking_backwards: Option<bool>,
    pub(crate) shard_dust_uses: BTreeMap<ActorKey, u32>,
    pub(crate) roster_kill_offsets: Option<std::sync::Arc<BTreeMap<u32, Option<usize>>>>,
    /// A pre-load snapshot alone cannot prove the live Campaign allocator
    /// base when the opening capture already has gaps in its allocations.
    pub(crate) uncertain_resumed_monster_guid_base: bool,
    pub(crate) private010: Option<crate::private010::State>,
    pub(crate) pending_virtue: Option<crate::resolve::PendingVirtue>,
    pub(crate) queued_resolves: Vec<crate::resolve::PendingVirtue>,
    /// RaidDisplay schedules these after the blocked effect's callback.
    pub(crate) queued_effect_refusals: Vec<ActorKey>,
    /// Items transferred from the party's owned loot into the final result.
    pub(crate) transferred_loot: BTreeMap<(String, String), i64>,
    pub(crate) deathblow_checks: usize,
    /// Sticky within a search branch, including harm recovered inside a single action.
    pub(crate) loot_harm_seen: bool,
    pub(crate) fallen_at_deaths_door: BTreeSet<ActorKey>,
    /// Actor+1240, drained by the native after-turn reflection phase.
    pub(crate) pending_reflection: BTreeMap<ActorKey, u32>,
    /// Per-recipient actual HP lost, rounded once before reflection.
    pub(crate) pending_damage_healing: BTreeMap<ActorKey, u32>,
    /// A local heal or delayed damage write awaits the next party HP pass.
    pub(crate) shared_hp_pending: bool,
    /// Local HP damage from effects and reflection, pending party redistribution.
    pub(crate) shared_death_candidates: Vec<ActorKey>,
    /// Raid+5f80 and its Wildfire requests during hostile skill settlement.
    pub(crate) wildfire_queue: Option<Vec<crate::dots::Wildfire>>,
    pub(crate) trait_history: Option<crate::trait_history::State>,
    pub(crate) known_empty_selections: BTreeSet<ActorKey>,
    pub(crate) hero_skill_uses: Option<Vec<SkillUse>>,
    /// Hero previous actout is Raid+430 (non-Hero uses4fbc). An optional
    /// atomic sidecar or a proved Nothing supplies it; old absence stays
    /// unknown, never an inferred zero from a native execution outcome.
    pub(crate) last_combat_actout: Option<u32>,
    pub(crate) random_command: bool,
    /// Possible values of the separate Hero reaction marker (Raid+434).
    /// Steam captures the exact reaction here. Legacy attack-comment inputs
    /// use a `None` element for any marker outside the attack comments.
    pub(crate) attack_comment_history: Option<Vec<Option<dd_data::mechanics::ReactionKind>>>,
    /// Actor+10b0 keys inserted by successful friendly target reactions on this initiative.
    pub(crate) friendly_target_refusals: BTreeMap<ActorKey, BTreeSet<i32>>,
    /// Only when the complete target sequence matches accepted prior skills
    /// and the last selector precedes that Hero's last accepted target.
    pub(crate) retained_skills: BTreeMap<ActorKey, String>,
    /// At an imported Hero phase29 every inactive Monster pointer was cleared
    /// by58c470. Only the active Monster may retain a subsequently chosen skill.
    pub(crate) active_monster_skill: Option<(ActorKey, String)>,
    pub(crate) attack_damage_families: Vec<String>,
    /// Only damage writes executed by this shadow state. Absence is unknown,
    /// never an inferred pre-capture critical bit or death eligibility flag.
    pub(crate) monster_damage_written: BTreeMap<ActorKey, (u32, bool)>,
    pub(crate) changed_monster_classes: BTreeSet<ActorKey>,
    pub(crate) monster_death_class_changes: usize,
    /// Used by dispatchers that own the Steam effect FIFO. A self-heal crit
    /// appends relief (Hero, roll bits) for the dispatcher to settle.
    pub(crate) effect_heal_relief: Option<Vec<(ActorKey, u32)>>,
}

impl InputContext {
    // Child branches inherit the capture's notes. Repeated skills often add
    // the same assumption, which should not copy all inherited strings.
    pub(crate) fn note_assumption(&mut self, note: String) {
        if !self.prediction_assumptions.contains(&note) {
            std::sync::Arc::make_mut(&mut self.prediction_assumptions).insert(note);
        }
    }

    pub(crate) fn note_assumptions(&mut self, notes: impl IntoIterator<Item = String>) {
        for note in notes {
            self.note_assumption(note);
        }
    }

    pub(crate) fn boss_rules(&self) -> bool {
        self.stop_at_settlement || self.steam_boss_rules
    }

    pub fn set_monster_user_target(&mut self, target: ActorKey) -> Result<(), String> {
        if !self.stop_at_settlement || target.side != Side::Heroes { return Err("invalid player sacrifice target".into()); }
        self.monster_user_target = Some(target);
        Ok(())
    }

    pub fn set_recorded_locale(&mut self, locale: String) -> Result<(), String> {
        if !self.stop_at_settlement || locale.is_empty() || !locale.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return Err("invalid recorded game locale".into());
        }
        self.recorded_locale = Some(locale);
        Ok(())
    }
    /// Archived opening replays use the production scheduler instead of
    /// stopping at every native phase-47 handoff.
    pub fn continue_archived_boss_battle(&mut self) {
        self.stop_at_settlement = false;
        self.steam_boss_rules = true;
    }

    pub fn auxiliary_seed(&self) -> Option<u32> {
        self.auxiliary_rng.as_ref().filter(|_| self.auxiliary_used).map(dd_rng_exact::Minstd::state)
    }
    pub fn detached_heroes(&self) -> serde_json::Value {
        serde_json::json!(self.detached_heroes)
    }

    pub fn set_attack_comment_history(&mut self, history: Vec<Option<dd_data::mechanics::ReactionKind>>) -> Result<(), String> {
        use dd_data::mechanics::ReactionKind as Kind;
        if !self.stop_at_settlement || history.is_empty() || history.iter().any(|kind| !matches!(kind,
            None | Some(Kind::CommentSelfHit | Kind::CommentSelfMissed | Kind::CommentAllyHit | Kind::CommentAllyMissed
                | Kind::CommentAllyAttackHit | Kind::CommentAllyAttackMissed)))
        {
            return Err("invalid live attack comment history".into());
        }
        self.attack_comment_history = Some(history);
        Ok(())
    }

    pub fn attack_comment_history(&self) -> Option<&[Option<dd_data::mechanics::ReactionKind>]> {
        self.attack_comment_history.as_deref()
    }
}
pub(crate) use dd_data::special::ActorDotClock;

pub(crate) fn actor_dot_clock(friendly: u8, killed: u8) -> Option<ActorDotClock> {
    match (friendly, killed) {
        (1, 0 | 1) => Some(ActorDotClock::Friendly),
        (0, 0) => Some(ActorDotClock::Attack),
        (0, 1) => Some(ActorDotClock::AttackKill),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillUse {
    pub round: u32,
    pub invalidating: bool,
    pub actor: Option<ActorKey>,
    pub skill_hash: Option<u32>,
    pub cursor: Option<u32>,
    pub actor_dot_clock: Option<ActorDotClock>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EarlierSkill {
    pub round: u32,
    pub hero_guid: u32,
    pub skill: String,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EarlierInput {
    pub utc: String,
    pub phase: u32,
    pub actor_guid: Option<u32>,
    pub kind: String,
    pub skill_slot: Option<u32>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    #[serde(default)]
    pub trait_history_bound: Option<crate::trait_history::BoundProof>,
    #[serde(default)]
    pub previous_decision: Option<crate::trait_history::Previous>,
    pub schema: u32,
    pub proof_kind: String,
    pub parent_pid: u32,
    pub process_birth: u64,
    pub probe_sequence: u32,
    pub native_input_sha256: String,
    pub before_prepared_utc: String,
    pub source_input_journal_sha256: String,
    pub filtered_inputs_sha256: String,
    pub inputs: Vec<EarlierInput>,
    pub earlier_skills: Vec<EarlierSkill>,
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn import(capture: &mut Capture, path: &Path) -> Result<Value, String> {
    let raw = fs::read(path).map_err(|e| e.to_string())?;
    let input: Envelope =
        serde_json::from_slice(&raw).map_err(|e| format!("无法预测: input context schema: {e}"))?;
    if capture
        .native_history
        .as_ref()
        .is_some_and(|h| h.process_birth != input.process_birth)
    {
        return Err("无法预测: native H1 and input journal process births differ".into());
    }
    let pid = capture.provenance["parent_pid"]
        .as_u64()
        .ok_or("missing native PID")?;
    let native_hash = capture.provenance["source_sha256"][format!("clone-input-{pid}.bin")]
        .as_str()
        .ok_or("missing native input hash")?;
    let canonical =
        serde_json::to_vec(&serde_json::to_value(&input.inputs).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if input.schema != 1
        || input.proof_kind != "registered_original_startup_and_controlled_input_prefix_v1"
        || u64::from(input.parent_pid) != pid
        || input.process_birth == 0
        || input.probe_sequence as u64
            != capture.provenance["original_probe_sequence"]
                .as_u64()
                .ok_or("missing native probe")?
        || input.native_input_sha256 != native_hash
        || input.filtered_inputs_sha256 != hash(&canonical)
        || input.source_input_journal_sha256.len() != 64
        || !input
            .source_input_journal_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || input.before_prepared_utc.is_empty()
    {
        return Err("无法预测: input context origin/hash/boundary proof differs".into());
    }
    let heroes = capture
        .state
        .actors
        .iter()
        .filter(|a| a.key.side == Side::Heroes)
        .map(|a| a.key)
        .collect::<BTreeSet<_>>();
    let mut touched = BTreeSet::from([capture.state.current_actor()?.key]);
    let mut previous_utc = "";
    for event in &input.inputs {
        if event.utc.as_str() < previous_utc || event.utc >= input.before_prepared_utc {
            return Err("无法预测: input context is not a prior chronological prefix".into());
        }
        previous_utc = &event.utc;
        match (
            event.phase,
            event.kind.as_str(),
            event.actor_guid,
            event.skill_slot,
        ) {
            (0, "navigation", None, None) => {}
            (29 | 30, "selector", Some(guid), Some(slot)) if slot < 4 => {
                let key = ActorKey {
                    side: Side::Heroes,
                    guid,
                };
                if !heroes.contains(&key) {
                    return Err("无法预测: prior selector Hero absent".into());
                }
                touched.insert(key);
            }
            (29 | 30, "target", Some(guid), None) => {
                let key = ActorKey {
                    side: Side::Heroes,
                    guid,
                };
                if !heroes.contains(&key) {
                    return Err("无法预测: prior target Hero absent".into());
                }
                touched.insert(key);
            }
            _ => return Err("无法预测: input context contains an unmodeled prior gesture".into()),
        }
    }
    let mut skills = vec![];
    let mut last_round = 0;
    for use_ in &input.earlier_skills {
        if use_.round == 0 || use_.round < last_round || use_.round > capture.state.context.round {
            return Err("无法预测: prior skill round context differs".into());
        }
        last_round = use_.round;
        let key = ActorKey {
            side: Side::Heroes,
            guid: use_.hero_guid,
        };
        let actor = capture
            .state
            .actors
            .iter()
            .find(|a| a.key == key)
            .ok_or("无法预测: prior skill Hero absent")?;
        let skill = actor
            .definition
            .skills
            .iter()
            .find(|s| s.id == use_.skill)
            .ok_or("无法预测: prior skill definition absent")?;
        touched.insert(key);
        skills.push(SkillUse {
            round: use_.round,
            invalidating: skill.tactical.stall_invalidating,
            actor:Some(key),skill_hash:Some(dd_data::dson013::hash(&skill.id)),cursor:None,
            actor_dot_clock: None,
        });
    }
    // Actor46261b initializes8e0=null and Hero5b0f78 initializes13a8=-1.
    // No selected-skill pointer is loaded by the Battle/Hero serializers.
    // Only Heroes never activated/touched in the complete controlled prefix
    // retain that known initial state. The current Hero is always excluded.
    let empty = heroes
        .difference(&touched)
        .copied()
        .collect::<BTreeSet<_>>();
    let targets = input
        .inputs
        .iter()
        .filter(|e| e.kind == "target")
        .collect::<Vec<_>>();
    let mut retained = BTreeMap::new();
    if targets.len() == input.earlier_skills.len()
        && targets
            .iter()
            .zip(&input.earlier_skills)
            .all(|(e, s)| e.actor_guid == Some(s.hero_guid))
    {
        for key in &heroes {
            let last = targets
                .iter()
                .zip(&input.earlier_skills)
                .rev()
                .find(|(_, s)| s.hero_guid == key.guid);
            let selector = input
                .inputs
                .iter()
                .rev()
                .find(|e| e.kind == "selector" && e.actor_guid == Some(key.guid));
            if let (Some((target, used)), Some(selector)) = (last, selector) {
                let actor = capture.state.actors.iter().find(|a| a.key == *key).unwrap();
                if selector.utc < target.utc
                    && actor
                        .definition
                        .skills
                        .get(selector.skill_slot.unwrap() as usize)
                        .is_some_and(|s| s.id == used.skill)
                {
                    retained.insert(*key, used.skill.clone());
                }
            }
        }
    }
    let report = json!({"source":path,"sha256":hash(&raw),"native_input_sha256":native_hash,
        "process_birth":input.process_birth,"before_prepared_utc":input.before_prepared_utc,
        "known_empty_selections":empty,"prior_hero_skill_uses":skills.len(),
        "retained_skills":retained.iter().map(|(actor,skill)| json!({"actor":actor,"skill":skill})).collect::<Vec<_>>(),
        "prior_skill_stall_flags":skills.iter().map(|s| (s.round,s.invalidating)).collect::<Vec<_>>(),"import_rng_messages":0,
        "scope":"prior controlled input reconstruction, not an expected action result"});
    let history = if capture.native_history.is_some() {
        None
    } else {
        crate::trait_history::import(capture, &input, native_hash)?
    };
    let mut report = report;
    report["trait_history"] = crate::trait_history::describe(&history);
    capture.state.input_context = InputContext {
        tainted_well: None,
        miasmal_orchard: None,
        stop_at_settlement: false,
        teleport_destinations: None,
        combat_teleport_destination: None,
        uncertain_resumed_monster_guid_base: false,
        private010:capture.state.input_context.private010.clone(),
        pending_virtue: None,
        queued_resolves: vec![],
        trait_history: history,
        known_empty_selections: empty,
        hero_skill_uses: Some(skills),
        last_combat_actout: capture.state.input_context.last_combat_actout,
        random_command: false,
        attack_comment_history: None,
        friendly_target_refusals: BTreeMap::new(),
        retained_skills: retained,
        active_monster_skill: None,
        monster_damage_written: BTreeMap::new(),
        changed_monster_classes: BTreeSet::new(),
        ..Default::default()
    };
    if let Some(native) = &capture.native_history {
        native.apply(&mut capture.state, &capture.game)?;
        report["trait_history"] =
            crate::trait_history::describe(&capture.state.input_context.trait_history);
        report["known_empty_selections"] =
            json!(capture.state.input_context.known_empty_selections);
        report["retained_skills"] = json!(
            capture
                .state
                .input_context
                .retained_skills
                .iter()
                .map(|(actor, skill)| json!({"actor":actor,"skill":skill}))
                .collect::<Vec<_>>()
        );
        report["native_history_authoritative"] = true.into();
    }
    Ok(report)
}

pub(crate) fn selected(
    state: &mut crate::battle_state::BattleState,
    actor: ActorKey,
    skill: &dd_data::combat::Skill,
) {
    crate::private010::selected(state,actor,&skill.id);
    state.input_context.known_empty_selections.remove(&actor);
    state
        .input_context
        .retained_skills
        .insert(actor, skill.id.clone());
}
pub(crate) fn record_skill(
    state: &mut crate::battle_state::BattleState,
    _actor: ActorKey,
    skill: &dd_data::combat::Skill,
) {
    if let Some(history) = &mut state.input_context.trait_history {
        history.completed_decisions += 1;
    }
    record_use(state, skill);
}

pub(crate) fn uses_this_turn(
    state: &crate::battle_state::BattleState,
    actor: ActorKey,
    skill: &str,
) -> Option<usize> {
    let hash = dd_data::dson013::hash(skill);
    state.input_context.hero_skill_uses.as_ref().map(|rows| rows.iter().filter(|row| {
        row.round == state.context.round && row.cursor == Some(state.context.cursor)
            && row.actor == Some(actor) && row.skill_hash == Some(hash)
    }).count())
}
pub(crate) fn limited_use_key(skill:&str)->String {
    // Native map comparisons use unsigned ids (4699f3/469a10), but Save
    // formats each field name as signed32: heroic_end is-33514600.
    (dd_data::dson013::hash(skill) as i32).to_string()
}
/// PostSkillSideEffects5946d0 calls4699c0 only for a nonzero per-battle limit.
/// The serializer omits the entire empty map; a first use inserts count1.
pub(crate) fn finish_limited_use(
    state:&mut crate::battle_state::BattleState, actor:ActorKey, skill:&dd_data::combat::Skill,
)->Result<(),String>{
    if skill.per_battle_limit.is_none(){return Ok(())}
    use crate::{native_tree::Node,native_schema::Value};
    let actor=state.actors.iter().find(|a|a.key==actor).ok_or("limited-use actor absent")?;
    let mut root=state.properties.subtree(&actor.document,&actor.actor_path)?;
    let name="battle_limited_combat_skill_uses";
    if !root.children()?.iter().any(|n|n.name==name){root.children_mut()?.push(Node::object(name,vec![]));}
    let group=root.at_mut(name)?.children_mut()?;
    let id=limited_use_key(&skill.id);
    if let Some(row)=group.iter_mut().find(|n|n.name==id){
        let Value::Uint32(count)=row.value()? else{return Err("invalid native limited-use count".into())};
        row.set(Value::Uint32(count.checked_add(1).ok_or("native limited-use count overflow")?))?;
    }else{group.push(Node::primitive(&id,Value::Uint32(1)));}
    for row in group.iter(){row.name.parse::<i32>().map_err(|_|"invalid native signed limited-use key")?;}
    group.sort_by_key(|row|row.name.parse::<i32>().unwrap() as u32);
    state.properties.replace_subtree(&actor.document,&actor.actor_path,root)
}
/// Native49c8 records ordinary Hero AND Monster executions. Internal Ripostes
/// replace8e0 but do not add an ordinary execution row (fixed32 -> original33).
pub(crate) fn record_use(
    state: &mut crate::battle_state::BattleState,
    skill: &dd_data::combat::Skill,
) {
    let actor = state.queue.get(state.context.cursor as usize).and_then(|slot| slot.actor);
    record_use_for(state, actor, skill);
}

pub(crate) fn record_use_for(
    state: &mut crate::battle_state::BattleState,
    actor: Option<ActorKey>,
    skill: &dd_data::combat::Skill,
) {
    let actor = actor.map(|key| {
        if state.input_context.steam_boss_rules && key.side == crate::battle_state::Side::Monsters
            && state.actors.iter().any(|actor| actor.key == key && actor.hero.is_some())
        {
            ActorKey { side: crate::battle_state::Side::Heroes, guid: key.guid }
        } else {
            key
        }
    });
    if let Some(uses) = &mut state.input_context.hero_skill_uses {
        uses.push(SkillUse {
            round: state.context.round,
            invalidating: skill.tactical.stall_invalidating,
            actor,
            skill_hash:Some(dd_data::dson013::hash(&skill.id)),cursor:Some(state.context.cursor),
            actor_dot_clock: actor_dot_clock(u8::from(skill.target.friendly), 0),
        });
    }
}

pub(crate) fn record_actor_dot_attack_result(
    state: &mut crate::battle_state::BattleState,
    performer: ActorKey,
    targets: impl IntoIterator<Item = ActorKey>,
) -> Result<(), String> {
    if state.steam_qualification.is_none() {
        return Ok(());
    }
    let Some(actor) = state.actors.iter().find(|actor| actor.key == performer) else { return Ok(()); };
    if state.properties.children(&actor.document, &format!("{}/actor_dot", actor.actor_path))?.is_empty() {
        return Ok(());
    }
    let Some(last) = state.input_context.hero_skill_uses.as_ref().and_then(|uses| uses.last()) else {
        return Err("ActorDot attack-result history absent".into());
    };
    if last.round != state.context.round || last.cursor != Some(state.context.cursor)
        || last.actor_dot_clock != Some(ActorDotClock::Attack)
    {
        return Err("ActorDot attack-result history differs from the acting turn".into());
    }
    // 5b1570/5b1576 OR the native IsDead result of every primary
    // TargetData after attack effects, before the after-turn reflection.
    for key in targets {
        let target = state.actors.iter().chain(&state.detached_actors)
            .find(|actor| actor.key == key).ok_or("ActorDot attack-result target absent")?;
        let dead = if target.hero.is_some() {
            crate::lifecycle::hero_is_dead(state, target)?
        } else {
            crate::monster_life::is_dead_for_death_reaction(state, target)?
        };
        if dead {
            if let Some(last) = state.input_context.hero_skill_uses.as_mut().and_then(|uses| uses.last_mut()) {
                last.actor_dot_clock = Some(ActorDotClock::AttackKill);
            }
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod native_selection_tests {
    use super::*;
    use crate::{
        action::{SkillAction, execute_skill_components},
        differential::compare_trace,
        native_dson::Document,
    };

    #[test]
    fn forked_assumptions_share_duplicates_and_isolate_new_notes() {
        let mut parent = InputContext::default();
        parent.note_assumption("mod".into());
        let mut child = parent.clone();
        child.note_assumptions(["mod".into(), "mod".into()]);
        assert!(std::sync::Arc::ptr_eq(&parent.prediction_assumptions, &child.prediction_assumptions));
        child.note_assumption("effect".into());
        assert!(!parent.prediction_assumptions.contains("effect"));
        assert_eq!(serde_json::to_value(&child.prediction_assumptions).unwrap(), json!(["effect", "mod"]));
    }

    #[test]
    #[ignore = "requires original fixed32 plus same-boundary original33 and development data"]
    fn stalwart_reselection_matches_hidden_state_and_reports_remaining_archive_differences() {
        let root = std::path::PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root.join("t4-continuous-200-v1/attempts/0032");
        let next = root.join("t4-continuous-200-v1/attempts/0033");
        let input = Capture::load(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let action: SkillAction = serde_json::from_slice(
            &fs::read(root.join("t4-actions-v36/0032/action.json")).unwrap(),
        )
        .unwrap();
        for control in 0..5 {
            let mut state = input.state.clone();
            match control {
                0 => state.input_context.last_combat_actout = None,
                1 => state.input_context.last_combat_actout = Some(1),
                2 => state.input_context.trait_history = None,
                3 => {
                    state
                        .input_context
                        .trait_history
                        .as_mut()
                        .unwrap()
                        .unobserved_count_upper_bound = 1
                }
                4 => {
                    let actor = state.current_actor().unwrap().clone();
                    state
                        .properties
                        .set(
                            &actor.document,
                            &format!("{}/virtue_type_id", actor.path),
                            crate::native_schema::Value::String("courageous".into()),
                        )
                        .unwrap();
                }
                _ => unreachable!(),
            }
            let before = state.clone();
            let refused = execute_skill_components(&state, &input.game, &action);
            assert!(!refused.complete_decision, "control{control}");
            assert_eq!(refused.rng_message_count, 0, "control{control}");
            assert!(
                refused
                    .reason
                    .unwrap()
                    .contains("automatic trait selection"),
                "control{control}"
            );
            assert_eq!(state.rng.snapshot(), before.rng.snapshot());
            for name in state.properties.coverage().keys() {
                assert_eq!(
                    state.properties.export(name).unwrap(),
                    before.properties.export(name).unwrap()
                );
            }
        }
        let result = execute_skill_components(&input.state, &input.game, &action);
        assert!(
            result.complete_decision,
            "{:?} /{}",
            result.reason, result.rng_message_count
        );
        assert_eq!(result.rng_message_count, 28);
        let mut search = input.state.clone();
        search
            .rng
            .set_recording(dd_rng_exact::trace::Recording::Search);
        let fast = execute_skill_components(&search, &input.game, &action);
        assert!(fast.complete_decision, "{:?}", fast.reason);
        assert!(fast.rng.is_empty());
        assert_eq!(fast.rng_message_count, result.rng_message_count);
        assert_eq!(
            fast.partial_state.rng.snapshot(),
            result.partial_state.rng.snapshot()
        );
        assert_eq!(
            fast.partial_state.input_context,
            result.partial_state.input_context
        );
        for name in input.state.properties.coverage().keys() {
            assert_eq!(
                fast.partial_state.properties.export(name).unwrap(),
                result.partial_state.properties.export(name).unwrap()
            );
        }
        let blob = "/base_root/heroes/1/hero_file_data/raw_data";
        assert!(
            input
                .state
                .properties
                .value("persist.roster.json", blob)
                .is_ok()
        );
        assert!(
            result
                .partial_state
                .properties
                .value("persist.roster.json", blob)
                .unwrap_err()
                .contains("use live Hero fields or export boundary")
        );
        let mut bad = result.partial_state.clone();
        assert!(
            bad.properties
                .set(
                    "persist.roster.json",
                    blob,
                    crate::native_schema::Value::Blob(vec![])
                )
                .unwrap_err()
                .contains("derived")
        );
        assert_eq!(dd_data::execution004::violations(), 0);
        let native = fs::read_to_string(source.join("native-rng.log"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert!(compare_trace(&native, &result.rng).equal);
        let end = fs::read(source.join("native/real-state-after-60648.dson")).unwrap();
        assert_eq!(
            end,
            fs::read(next.join("native/clone-state-before-60648.dson")).unwrap()
        );
        let expected = Capture::load_prepared(
            &next.join("native"),
            &next.join("profile-reference/persist.upgrades.json"),
            input.game.clone(),
        )
        .unwrap();
        let a: Value = serde_json::from_slice(
            &fs::read(source.join("native/real-decision-60648.json")).unwrap(),
        )
        .unwrap();
        let b: Value =
            serde_json::from_slice(&fs::read(next.join("native/clone-probe-60648.json")).unwrap())
                .unwrap();
        assert_eq!(
            a["observation_interval"]["rng_end_inclusive"],
            b["observation_begin"]["rng"]
        );
        assert_eq!(
            result.partial_state.rng.snapshot(),
            expected.state.rng.snapshot()
        );
        assert_eq!(
            result.partial_state.context.phase,
            expected.state.context.phase
        );
        assert_eq!(
            result.partial_state.context.cursor,
            expected.state.context.cursor
        );
        assert_eq!(
            result.partial_state.context.round,
            expected.state.context.round
        );
        println!(
            "{}",
            json!({"expected_selected":expected.state.input_context.retained_skills.iter().map(|(k,v)|json!([k,v])).collect::<Vec<_>>(),
            "actual_selected":result.partial_state.input_context.retained_skills.iter().map(|(k,v)|json!([k,v])).collect::<Vec<_>>(),
            "expected_uses":expected.state.input_context.hero_skill_uses.as_ref().map(Vec::len),"actual_uses":result.partial_state.input_context.hero_skill_uses.as_ref().map(Vec::len)})
        );
        assert_eq!(
            result.partial_state.input_context.retained_skills,
            expected.state.input_context.retained_skills
        );
        assert_eq!(
            result.partial_state.input_context.known_empty_selections,
            expected.state.input_context.known_empty_selections
        );
        assert_eq!(
            result.partial_state.input_context.hero_skill_uses,
            expected.state.input_context.hero_skill_uses
        );
        assert_eq!(
            result.partial_state.input_context.last_combat_actout,
            expected.state.input_context.last_combat_actout
        );
        let mut all_differences = vec![];
        for name in expected.state.properties.coverage().keys() {
            let e = Document::parse(&expected.state.properties.export(name).unwrap()).unwrap();
            let p =
                Document::parse(&result.partial_state.properties.export(name).unwrap()).unwrap();
            assert_eq!(e.fields.len(), p.fields.len(), "{name}");
            let mut differences = vec![];
            let expected_values = expected.state.properties.export_values(name).unwrap();
            let actual_values = result.partial_state.properties.export_values(name).unwrap();
            for (left, right) in e.fields.iter().zip(&p.fields) {
                assert_eq!(
                    (&left.path, left.object, left.name_hash),
                    (&right.path, right.object, right.name_hash),
                    "{name}"
                );
                if !left.object {
                    let expected = expected_values.get(&left.path).unwrap();
                    let actual = actual_values.get(&right.path).unwrap();
                    if expected != actual {
                        differences
                            .push(json!({"path":left.path,"expected":expected,"actual":actual}));
                    }
                }
            }
            println!(
                "{}",
                json!({"document":name,"field_differences":differences})
            );
            all_differences.extend(
                differences
                    .into_iter()
                    .map(|v| json!({"document":name,"difference":v})),
            );
        }
        let (metadata, logic): (Vec<_>, Vec<_>) = all_differences.iter().cloned().partition(|v| {
            crate::differential::is_evidence_clock(
                v["document"].as_str().unwrap(),
                v["difference"]["path"].as_str().unwrap(),
            )
        });
        println!(
            "{}",
            json!({"whole_archive_equal":all_differences.is_empty(),"remaining_differences":all_differences,
            "battle_logic_equal":logic.is_empty(),"logic_differences":logic,"evidence_metadata_differences":metadata})
        );
        // User approval3.6 excludes only the two clocks from battle logic.
        // All raw values/differences remain; the opaque Blob still fails.
        assert_eq!(metadata.len(), 2);
        assert_eq!(logic.len(), 1);
        assert_eq!(logic[0]["document"], "persist.roster.json");
        assert_eq!(
            all_differences
                .iter()
                .map(|v| (
                    v["document"].as_str().unwrap(),
                    v["difference"]["path"].as_str().unwrap()
                ))
                .collect::<Vec<_>>(),
            [
                ("persist.game.json", "/base_root/totalelapsed"),
                ("persist.game.json", "/base_root/date_time"),
                (
                    "persist.roster.json",
                    "/base_root/heroes/1/hero_file_data/raw_data"
                )
            ],
            "whole-archive remains unaccepted; all differing fields retained above"
        );
    }
}

pub(crate) fn uses_this_turn_for_native_hero(
    state: &crate::battle_state::BattleState, actor: ActorKey, skill: &str,
) -> Result<u32, String> {
    let hash = dd_data::dson013::hash(skill);
    let rows = state.input_context.hero_skill_uses.as_ref().ok_or("native controlled Hero skill log missing")?;
    Ok(rows.iter().filter(|row| {
        row.round == state.context.round && row.cursor == Some(state.context.cursor)
            && row.actor.is_some_and(|entry| entry.guid == actor.guid)
            && row.skill_hash == Some(hash)
    }).count() as u32)
}

pub(crate) fn refresh_wave_uses(
    state: &mut crate::battle_state::BattleState, actor: &crate::battle_state::Actor,
) -> Result<(), String> {
    let mut root = state.properties.subtree(&actor.document, &actor.actor_path)?;
    let rows = root.children_mut()?;
    let name = "battle_limited_combat_skill_uses";
    if let Some(group) = rows.iter_mut().find(|row| row.name == name) {
        let refreshed = actor.definition.skills.iter().filter(|skill| skill.tactical.refresh_each_wave)
            .map(|skill| limited_use_key(&skill.id)).collect::<Vec<_>>();
        let entries = group.children_mut()?;
        entries.retain(|entry| !refreshed.contains(&entry.name));
        if entries.is_empty() {
            rows.retain(|row| row.name != name);
        }
    }
    state.properties.replace_subtree(&actor.document, &actor.actor_path, root)
}
