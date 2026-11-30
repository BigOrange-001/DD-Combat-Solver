//! Experimental single-decision previews. Qualification remains independent
//! from execution; an unknown gate never becomes a predicted numeric result.
use crate::{
    action::{SkillAction, SkillSelection, execute_skill_components},
    battle_state::{Actor, ActorKey, BattleState, Side},
    capture004::Capture,
    legal_actions::{self, Verdict},
    memory_state::{Body, Node},
    native_schema::Value,
};
use dd_rng_exact::trace::Recording;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Retained historical policy text. DECISIONS3.9 no longer gates a complete
/// single-step forecast on unrelated campaign/archive finalization.
pub const BATTLE_END_UNAVAILABLE: &str = "无法预测: 这次行动将结束战斗，战后结算尚未支持";

#[derive(Debug, Clone, Serialize)]
pub struct DecisionIdentity {
    pub parent_pid: u32,
    pub process_birth: u64,
    pub probe_sequence: u32,
    pub snapshot_key: String,
    pub source_sha256: serde_json::Value,
    pub game_sources_sha256: String,
    pub model_key: String,
    pub round: u32,
    pub cursor: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Attribute {
    Object,
    Primitive(Value),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnitView {
    pub key: ActorKey,
    pub class: String,
    pub name: String,
    pub formation_mask: u32,
    pub hp: f32,
    pub stress: Option<f32>,
    /// NPC zero HP is not silently equated with a general death predicate.
    pub life: String,
    pub attributes: BTreeMap<String, Attribute>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnitChange {
    pub key: ActorKey,
    pub before: Option<UnitView>,
    pub after: Option<UnitView>,
}

#[derive(Debug, Serialize)]
pub struct HitView {
    pub target: ActorKey,
    pub hit: bool,
    pub critical: bool,
    /// Original roll-result damage, before the later HP application stage.
    /// Actual HP before/after remains separately available below.
    pub roll_damage: f32,
    pub hp_before: Option<f32>,
    pub hp_after: Option<f32>,
}

#[derive(Debug, Serialize)]
pub struct HealView {
    pub target: ActorKey,
    pub critical: bool,
    pub hp_before: f32,
    pub hp_after: f32,
}

#[derive(Debug, Serialize)]
pub struct Forecast {
    pub skill_hits: Vec<HitView>,
    pub skill_healing: Vec<HealView>,
    pub units: Vec<UnitChange>,
    pub next_actor: Option<ActorKey>,
    pub battle_ended: bool,
    pub rng_messages: u64,
    pub end_streams: BTreeMap<String, u32>,
    /// Independent QA can bind a full execution to this displayed forecast.
    pub after_document_sha256: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
pub struct OperationPreview {
    pub skill: String,
    pub target: Option<ActorKey>,
    pub action: Option<SkillAction>,
    pub qualification: Verdict,
    pub status: String,
    pub reason: Option<String>,
    /// None for illegal/unknown/partial results; no misleading partial HP.
    pub forecast: Option<Forecast>,
}

#[derive(Debug, Serialize)]
pub struct DecisionPreview {
    pub schema: u32,
    pub experimental: bool,
    pub identity: DecisionIdentity,
    pub performer: ActorKey,
    pub units: Vec<UnitView>,
    pub operations: Vec<OperationPreview>,
    pub unsupported_operations: Vec<String>,
    pub complete_legal_action_set: bool,
}

fn collect(node: &Node, parent: &str, out: &mut BTreeMap<String, Attribute>) {
    let path = format!("{parent}/{}", node.name);
    match &node.body {
        Body::Object(children) => {
            out.insert(path.clone(), Attribute::Object);
            for child in children.iter() {
                collect(child, &path, out);
            }
        }
        Body::Primitive(value) => {
            out.insert(path, Attribute::Primitive(value.clone()));
        }
    }
}

fn unit(state: &BattleState, actor: &Actor) -> Result<UnitView, String> {
    let hp = state.hp(actor.key)?;
    if !hp.is_finite() {
        return Err("无法预测: preview HP is not finite".into());
    }
    let hero = actor.key.side == Side::Heroes;
    let stress = if hero {
        let value = state
            .properties
            .float(&actor.document, &format!("{}/m_Stress", actor.path))?;
        if !value.is_finite() {
            return Err("无法预测: preview stress is not finite".into());
        }
        Some(value)
    } else {
        None
    };
    let life = if hero {
        if crate::lifecycle::hero_is_dead(state, actor)? {
            "dead"
        } else if hp == 0.0 {
            "deaths_door"
        } else {
            "alive"
        }
    } else if actor.is_corpse() {
        "corpse"
    } else if hp <= 0.0 {
        "zero_hp"
    } else {
        "alive"
    };
    let mut attributes = BTreeMap::new();
    // Actor identity is the stable GUID, not its movable serializer index.
    // Keep every child field while normalizing only the enclosing row name.
    let tree = state.properties.subtree(&actor.document, &actor.path)?;
    match &tree.body {
        Body::Object(children) => {
            attributes.insert("/".into(), Attribute::Object);
            for child in children.iter() {
                collect(child, "", &mut attributes);
            }
        }
        _ => return Err("无法预测: preview unit is not an object".into()),
    }
    Ok(UnitView {
        key: actor.key,
        class: actor.class.clone(),
        name: actor
            .hero
            .as_ref()
            .map_or_else(|| actor.class.clone(), |h| h.name.clone()),
        formation_mask: actor.formation_mask,
        hp,
        stress,
        life: life.into(),
        attributes,
    })
}

fn units(state: &BattleState) -> Result<BTreeMap<ActorKey, UnitView>, String> {
    state
        .actors
        .iter()
        .map(|a| unit(state, a).map(|u| (a.key, u)))
        .collect()
}

fn forecast(
    before: &BTreeMap<ActorKey, UnitView>,
    progress: &crate::action::Progress,
    messages: u64,
) -> Result<Forecast, String> {
    let state = &progress.partial_state;
    let ended = match state
        .properties
        .value("persist.raid.json", "/base_root/inbattle")?
    {
        Value::Bool(value) => !value,
        _ => return Err("无法预测: preview battle-end flag type".into()),
    };
    // The caller still requires a complete action kernel. Unrelated campaign
    // gaps remain in the strict archive judge, outside the single-step display
    // scope approved in DECISIONS3.9. Partial/unknown execution stays withheld.
    let after = units(state)?;
    let keys: BTreeSet<_> = before.keys().chain(after.keys()).copied().collect();
    let mut hashes = BTreeMap::new();
    // This is the response/export boundary, after the execution fence exits.
    for name in state.properties.coverage().keys() {
        hashes.insert(
            name.clone(),
            format!("{:x}", Sha256::digest(state.properties.export(name)?)),
        );
    }
    Ok(Forecast {
        skill_hits: progress
            .targets
            .iter()
            .map(|roll| {
                let damage = progress
                    .damage_changes
                    .iter()
                    .find(|d| d.target == roll.target);
                HitView {
                    target: roll.target,
                    hit: roll.result.hit,
                    critical: roll.result.critical,
                    roll_damage: roll.result.damage,
                    hp_before: damage.map(|d| d.hp_before),
                    hp_after: damage.map(|d| d.hp_after),
                }
            })
            .collect(),
        skill_healing: progress
            .healing
            .iter()
            .map(|h| HealView {
                target: h.target,
                critical: h.critical,
                hp_before: h.hp_before,
                hp_after: h.hp_after,
            })
            .collect(),
        units: keys
            .into_iter()
            .map(|key| UnitChange {
                key,
                before: before.get(&key).cloned(),
                after: after.get(&key).cloned(),
            })
            .collect(),
        next_actor: if ended {
            None
        } else {
            Some(state.current_actor()?.key)
        },
        battle_ended: ended,
        rng_messages: messages,
        end_streams: state.rng.snapshot(),
        after_document_sha256: hashes,
    })
}

pub(crate) fn identity(
    capture: &Capture,
    selection: &SkillSelection,
    model_key: &str,
) -> Result<DecisionIdentity, String> {
    if model_key.len() != 64 || !model_key.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("无法预测: preview model identity missing".into());
    }
    let history = capture
        .native_history
        .as_ref()
        .filter(|h| h.version == 2)
        .ok_or("无法预测: preview requires atomic H2 history")?;
    let pid = capture.provenance["parent_pid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("无法预测: preview PID absent")?;
    let sequence = capture.provenance["original_probe_sequence"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("无法预测: preview sequence absent")?;
    let sources = capture
        .state
        .game_sources
        .as_ref()
        .ok_or("无法预测: preview game sources absent")?;
    let input = capture.provenance["source_sha256"].clone();
    if input.as_object().is_none_or(|o| o.is_empty()) || history.process_birth == 0 {
        return Err("无法预测: preview input identity absent".into());
    }
    let key = serde_json::to_vec(&(
        pid,
        history.process_birth,
        sequence,
        &input,
        &sources.sha256,
        selection,
        model_key,
    ))
    .map_err(|e| e.to_string())?;
    Ok(DecisionIdentity {
        parent_pid: pid,
        process_birth: history.process_birth,
        probe_sequence: sequence,
        snapshot_key: format!("{:x}", Sha256::digest(key)),
        source_sha256: input,
        game_sources_sha256: sources.sha256.clone(),
        model_key: model_key.into(),
        round: capture.state.context.round,
        cursor: capture.state.context.cursor,
    })
}

/// No expected trace/outcome is accepted. Each candidate starts at the same
/// immutable decision; an incomplete branch cannot contaminate its siblings.
pub fn decision(
    capture: &Capture,
    selection: SkillSelection,
    model_key: &str,
) -> Result<DecisionPreview, String> {
    let state = &capture.state;
    let performer = state.current_actor()?;
    if state.context.phase != 29 || performer.key.side != Side::Heroes {
        return Err("无法预测: preview is not at a supported Hero decision".into());
    }
    if matches!(selection, SkillSelection::SelectSkills(_)) {
        return Err("无法预测: preview cannot invent a past selector-click history".into());
    }
    let id = identity(capture, &selection, model_key)?;
    let retained = capture
        .native_history
        .as_ref()
        .unwrap()
        .heroes
        .iter()
        .find(|h| h.guid == performer.key.guid)
        .ok_or("无法预测: preview performer H2 history absent")?
        .selected_skill
        .as_deref();
    if let SkillSelection::SelectSkillAfterAutomaticSelection { previous_skill } = &selection
        && retained != Some(previous_skill.as_str())
    {
        return Err("无法预测: preview automatic selection is not bound to original H2".into());
    }
    let before = units(state)?;
    let matrix = legal_actions::for_state(state, &capture.game)?;
    let idle = matrix.ui_conditions.as_ref().map(|u| u.input_idle);
    let equipped = &performer
        .hero
        .as_ref()
        .ok_or("无法预测: preview performer is not a Hero")?
        .skills;
    let mut operations = vec![];
    for slot in equipped {
        let definition = performer
            .definition
            .skills
            .iter()
            .find(|s| s.id == slot.id)
            .ok_or("无法预测: equipped preview skill definition absent")?;
        if definition.target.multi || definition.target.random {
            operations.push(OperationPreview {
                skill: slot.id.clone(),
                target: None,
                action: None,
                qualification: Verdict::unknown(
                    "complete group/random target construction not certified",
                ),
                status: "unavailable".into(),
                reason: Some("群体或随机目标的预览尚未支持".into()),
                forecast: None,
            });
            continue;
        }
        let qualified = matrix
            .skills
            .iter()
            .find(|s| s.skill == slot.id)
            .ok_or("无法预测: equipped skill qualification absent")?;
        for target in &qualified.targets {
            let action = SkillAction {
                performer: performer.key,
                skill: slot.id.clone(),
                targets: vec![target.target],
                selection: selection.clone(),
            };
            let mut row = OperationPreview {
                skill: slot.id.clone(),
                target: Some(target.target),
                action: Some(action.clone()),
                qualification: target.selectable.clone(),
                status: "unavailable".into(),
                reason: None,
                forecast: None,
            };
            match &target.selectable {
                Verdict::Denied => {
                    row.status = "not_usable".into();
                    row.reason = Some("该技能当前不能选择此目标".into());
                }
                Verdict::Unavailable(reason) => row.reason = Some(reason.clone()),
                Verdict::Allowed if idle != Some(true) => {
                    row.reason =
                        Some("无法预测: current idle UI qualification is unconfirmed".into())
                }
                Verdict::Allowed
                    if selection == SkillSelection::KeepSelectedSkill
                        && retained != Some(slot.id.as_str()) =>
                {
                    row.reason = Some("无法预测: this is not the original retained skill".into());
                }
                Verdict::Allowed => {
                    let mut input = state.clone();
                    input.rng.set_recording(Recording::Search);
                    let result = execute_skill_components(&input, &capture.game, &action);
                    if result.complete_decision {
                        let count = result
                            .rng_message_count
                            .checked_sub(input.rng.message_count())
                            .ok_or("无法预测: preview message counter decreased")?;
                        match forecast(&before, &result, count) {
                            Ok(value) => {
                                row.status = "ready".into();
                                row.forecast = Some(value);
                            }
                            Err(reason) => row.reason = Some(reason),
                        }
                    } else {
                        row.reason = Some(
                            result
                                .reason
                                .unwrap_or_else(|| "无法预测: incomplete decision".into()),
                        );
                    }
                }
            }
            operations.push(row);
        }
    }
    Ok(DecisionPreview {
        schema: 1,
        experimental: true,
        identity: id,
        performer: performer.key,
        units: before.into_values().collect(),
        operations,
        complete_legal_action_set: false,
        unsupported_operations: vec!["move".into(), "pass".into(), "supply".into()],
    })
}

#[cfg(test)]
mod p4_native_tests {
    use super::*;
    use crate::{
        differential::{compare_states, compare_trace},
        native_actout::{Prediction, compare_endpoint},
        native_dson::Document,
    };
    use serde_json::{Value as Json, json};
    use std::{fs, io::Write, path::PathBuf};

    fn first_difference(a: &Json, b: &Json, path: &str) -> Option<Json> {
        if a == b {
            return None;
        }
        if let (Some(a), Some(b)) = (a.as_object(), b.as_object()) {
            for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                match (a.get(key), b.get(key)) {
                    (Some(a), Some(b)) => {
                        if let Some(d) = first_difference(a, b, &format!("{path}/{key}")) {
                            return Some(d);
                        }
                    }
                    (a, b) => {
                        return Some(
                            json!({"path":format!("{path}/{key}"),"predicted":a,"native":b}),
                        );
                    }
                }
            }
        } else if let (Some(a), Some(b)) = (a.as_array(), b.as_array()) {
            for i in 0..a.len().max(b.len()) {
                match (a.get(i), b.get(i)) {
                    (Some(a), Some(b)) => {
                        if let Some(d) = first_difference(a, b, &format!("{path}/{i}")) {
                            return Some(d);
                        }
                    }
                    (a, b) => {
                        return Some(
                            json!({"path":format!("{path}/{i}"),"predicted":a,"native":b}),
                        );
                    }
                }
            }
        }
        Some(json!({"path":path,"predicted":a,"native":b}))
    }

    fn history_parts(state: &crate::trait_history::State) -> (Json, Json) {
        // Exhaustive: a new field requires explicit classification. These
        // three self-owned origin fields serve import/lineage checks only.
        let crate::trait_history::State {
            process_birth,
            root,
            origin_input_sha256,
            origin_prepared_utc,
            completed_decisions,
            unobserved_count_upper_bound,
            heroes,
        } = state;
        (
            json!({"process_birth":process_birth,"root":root,"unobserved_count_upper_bound":unobserved_count_upper_bound,"heroes":heroes}),
            json!({"origin_input_sha256":origin_input_sha256,"origin_prepared_utc":origin_prepared_utc,"completed_decisions":completed_decisions}),
        )
    }

    struct StepCase {
        number: u32,
        pid: u32,
        panel: &'static str,
        attempt: &'static str,
        skill: &'static str,
        target: u32,
        messages: u64,
        repaired_legacy_raid: bool,
        report_env: &'static str,
    }

    fn verify_native_step(case: StepCase) {
        let root = PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let repository = root.parent().unwrap().parent().unwrap();
        let evidence = repository.join("work/task006/p4-delivery-v1");
        let live = evidence.join(case.panel).join("generation-6-probe-1");
        let source = root
            .join("t4-continuous-200-v1/attempts")
            .join(case.attempt);
        let capture = Capture::load(
            &live,
            &live.join("persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let action: SkillAction = serde_json::from_slice(
            &fs::read(evidence.join(format!("action{}-v1.json", case.number))).unwrap(),
        )
        .unwrap();
        let before = capture
            .state
            .properties
            .coverage()
            .keys()
            .map(|name| (name.clone(), capture.state.properties.export(name).unwrap()))
            .collect::<Vec<_>>();
        let fence = dd_data::execution004::violations();
        // Expected RNG and afterstate are not loaded until both predictions end.
        let recorded = execute_skill_components(&capture.state, &capture.game, &action);
        let mut fast = capture.state.clone();
        fast.rng.set_recording(Recording::Search);
        let search = execute_skill_components(&fast, &capture.game, &action);
        assert!(recorded.complete_decision && search.complete_decision);
        let model = format!(
            "{:x}",
            Sha256::digest(
                fs::read(repository.join("sim/target/release/preview-worker.exe")).unwrap()
            )
        );
        let preview = decision(&capture, SkillSelection::SelectSkill, &model).unwrap();
        let selected = preview
            .operations
            .iter()
            .find(|r| r.skill == case.skill && r.target.is_some_and(|t| t.guid == case.target))
            .unwrap();
        assert_eq!(selected.status, "ready");
        let forecast = selected.forecast.as_ref().unwrap();
        let shown: Json = serde_json::from_slice(
            &fs::read(evidence.join(format!("live-before-action{}-v1.json", case.number))).unwrap(),
        )
        .unwrap();
        let mut shown_forecast = shown["displayed_operation"]["forecast"].clone();
        let current_forecast = serde_json::to_value(forecast).unwrap();
        let legacy_raid_hash = shown_forecast["after_document_sha256"]["persist.raid.json"].clone();
        if case.repaired_legacy_raid {
            assert_ne!(
                legacy_raid_hash,
                current_forecast["after_document_sha256"]["persist.raid.json"]
            );
            // Old48's only changed digest is the repaired, RNG-bearing loot
            // state. It is matched against the real next point below.
            shown_forecast["after_document_sha256"]["persist.raid.json"] =
                current_forecast["after_document_sha256"]["persist.raid.json"].clone();
        } else {
            assert_eq!(
                model,
                shown["identity"]["model_key"].as_str().unwrap(),
                "current delivered binary must be the actual live49 producer"
            );
        }
        assert_eq!(
            current_forecast, shown_forecast,
            "only the explicitly repaired pending-loot Raid digest may change; model identity is not rewritten"
        );
        let paired = Capture::load_prepared(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            capture.game.clone(),
        )
        .unwrap();
        assert_eq!(capture.state.context, paired.state.context);
        assert_eq!(capture.state.queue, paired.state.queue);
        assert_eq!(capture.state.input_context, paired.state.input_context);
        assert_eq!(capture.state.death_stages, paired.state.death_stages);
        let paired_result = execute_skill_components(&paired.state, &paired.game, &action);
        let logs = fs::read_to_string(source.join("native-rng.log"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let rng = compare_trace(&logs, &recorded.rng);
        assert!(rng.equal);
        assert!(compare_trace(&logs, &paired_result.rng).equal);
        let after =
            fs::read(source.join(format!("native/real-state-after-{}.dson", case.pid))).unwrap();
        let predicted = Document::parse(
            &recorded
                .partial_state
                .properties
                .export("battle-heroes")
                .unwrap(),
        )
        .unwrap();
        let battle = compare_states(&Document::parse(&after).unwrap(), &predicted).unwrap();
        assert!(battle.equal);
        let endpoint: Json = serde_json::from_slice(
            &fs::read(source.join(format!("native/real-decision-{}.json", case.pid))).unwrap(),
        )
        .unwrap();
        let private = compare_endpoint(
            &Prediction::from_state(
                paired.native_actout.as_ref().unwrap(),
                &paired_result.partial_state,
            ),
            &endpoint,
            &after,
            recorded.rng_message_count,
        )
        .unwrap();
        assert_eq!(private["equal"], true);
        let next_path = evidence.join(case.panel).join("generation-12-probe-3");
        let native = Capture::load_prepared(
            &next_path,
            &next_path.join("persist.upgrades.json"),
            capture.game.clone(),
        )
        .unwrap();
        let native_units = units(&native.state).unwrap();
        assert_eq!(forecast.units.len(), native_units.len());
        for change in &forecast.units {
            let actual = native_units.get(&change.key).unwrap();
            let predicted = serde_json::to_value(change.after.as_ref().unwrap()).unwrap();
            let actual = serde_json::to_value(actual).unwrap();
            let difference = first_difference(&predicted, &actual, "");
            assert!(
                difference.is_none(),
                "unit {:?}: {:?}",
                change.key,
                difference
            );
        }
        assert_eq!(
            forecast.next_actor,
            Some(native.state.current_actor().unwrap().key)
        );
        assert!(!forecast.battle_ended);
        assert_eq!(forecast.end_streams, native.state.rng.snapshot());
        assert_eq!(recorded.partial_state.queue, native.state.queue);
        assert_eq!(recorded.partial_state.context, native.state.context);
        assert_eq!(
            recorded
                .partial_state
                .properties
                .export_values("persist.raid.json")
                .unwrap()
                .get("/base_root/loot/queue/0/battle"),
            Some(&Value::String("A".into()))
        );
        assert_eq!(
            recorded
                .partial_state
                .properties
                .subtree("persist.raid.json", "/base_root/loot/queue")
                .unwrap()
                .children()
                .unwrap()
                .len(),
            native
                .state
                .properties
                .subtree("persist.raid.json", "/base_root/loot/queue")
                .unwrap()
                .children()
                .unwrap()
                .len()
        );
        let loot_predicted = recorded
            .partial_state
            .properties
            .export_values("persist.raid.json")
            .unwrap();
        let loot_native = native
            .state
            .properties
            .export_values("persist.raid.json")
            .unwrap();
        for path in loot_predicted
            .keys()
            .chain(loot_native.keys())
            .filter(|p| p.starts_with("/base_root/loot/"))
            .collect::<BTreeSet<_>>()
        {
            assert_eq!(
                loot_predicted.get(path),
                loot_native.get(path),
                "future RNG-bearing loot field {path}"
            );
        }
        let mut predicted_context = recorded.partial_state.input_context.clone();
        let mut native_context = native.state.input_context.clone();
        let predicted_history = predicted_context.trait_history.take().unwrap();
        let native_history = native_context.trait_history.take().unwrap();
        assert_eq!(predicted_context, native_context);
        let (predicted_history_values, predicted_history_origin) =
            history_parts(&predicted_history);
        let (native_history_values, native_history_origin) = history_parts(&native_history);
        assert_eq!(predicted_history_values, native_history_values);
        assert_eq!(predicted_history.unobserved_count_upper_bound, 0);
        assert_eq!(
            predicted_history.origin_input_sha256,
            capture.native_history.as_ref().unwrap().payload_sha256
        );
        assert_eq!(
            native_history.origin_input_sha256,
            native.native_history.as_ref().unwrap().payload_sha256
        );
        assert_eq!(
            (
                predicted_history.completed_decisions,
                native_history.completed_decisions
            ),
            (1, 0)
        );
        assert_eq!(
            predicted_history.origin_prepared_utc,
            native_history.origin_prepared_utc
        );
        assert_eq!(
            recorded.partial_state.death_stages,
            native.state.death_stages
        );
        assert_eq!(recorded.rng_message_count, case.messages);
        assert_eq!(recorded.rng_message_count, search.rng_message_count);
        assert_eq!(
            recorded.partial_state.rng.snapshot(),
            search.partial_state.rng.snapshot()
        );
        assert_eq!(
            recorded.partial_state.input_context,
            search.partial_state.input_context
        );
        for (name, bytes) in &before {
            assert_eq!(
                capture.state.properties.export(name).unwrap(),
                *bytes,
                "immutable prestate {name}"
            );
            assert_eq!(
                recorded.partial_state.properties.export(name).unwrap(),
                search.partial_state.properties.export(name).unwrap(),
                "recorders {name}"
            );
        }
        assert_eq!(dd_data::execution004::violations(), fence);
        let mut gaps = vec![];
        for name in native.state.properties.coverage().keys() {
            let actual = native.state.properties.export_values(name).unwrap();
            let predicted = recorded
                .partial_state
                .properties
                .export_values(name)
                .unwrap();
            for path in actual
                .keys()
                .chain(predicted.keys())
                .collect::<BTreeSet<_>>()
            {
                if actual.get(path) != predicted.get(path) {
                    gaps.push(json!({"document":name,"path":path,"expected":actual.get(path),"predicted":predicted.get(path)}));
                }
            }
        }
        let report = json!({"scope":format!("actual{} single-step display, all native unit attributes, next actor, RNG and private context; strict campaign differences retained separately",case.number),
            "rng":rng,"Battle_Hero":battle,"private":private,"displayed_numeric_unit_rng_forecast_exact":true,"legacy_raid_digest_retained":legacy_raid_hash,"only_repaired_pending_loot_changes_raid_digest":case.repaired_legacy_raid,"future_rng_loot_state_exact":true,
            "native_unit_views_exact":true,"unit_count":native_units.len(),"next_actor_exact":true,"end_streams_exact":true,"native_queue_and_context_exact":true,
            "native_input_context_semantics_exact":true,"history_origins":{"predicted":predicted_history_origin,"native":native_history_origin,"scope":"same exact native counters, distinct self-owned capture origins; no game field or RNG mapping excluded"},"native_death_guard_state_exact":true,"both_recorders_equal":true,
            "prestate_unchanged":true,"execution_IO_violations":0,"campaign_differences":gaps,
            "original_live_model":shown["identity"]["model_key"],"regression_model":model,
            "new_binary_live_credit":!case.repaired_legacy_raid,"certifies_T4":false,"certifies_T5":false});
        if let Some(path) = std::env::var_os(case.report_env).map(PathBuf::from) {
            assert!(
                path.parent()
                    .unwrap()
                    .canonicalize()
                    .unwrap()
                    .starts_with(repository.join("work").canonicalize().unwrap())
            );
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)
                .unwrap();
            writeln!(f, "{}", serde_json::to_string_pretty(&report).unwrap()).unwrap();
        }
    }

    #[test]
    #[ignore = "requires actual session58/48 and native next point"]
    fn actual48_single_step_display_matches_all_native_unit_attributes_and_next_state() {
        verify_native_step(StepCase {
            number: 48,
            pid: 74616,
            panel: "panel58-v1",
            attempt: "0054",
            skill: "wicked_slice",
            target: 808,
            messages: 11,
            repaired_legacy_raid: true,
            report_env: "DD006_P4_STEP_REPORT",
        });
    }

    #[test]
    #[ignore = "requires actual final-build session59/49 and native next point"]
    fn actual49_single_step_display_matches_all_native_unit_attributes_and_next_state() {
        verify_native_step(StepCase {
            number: 49,
            pid: 44004,
            panel: "panel59-v1",
            attempt: "0055",
            skill: "sniper_shot",
            target: 809,
            messages: 14,
            repaired_legacy_raid: false,
            report_env: "DD006_P4_LATEST_REPORT",
        });
    }
}
