//! Native5ba580/46f940/48e8d0 start-turn trait and quirk table selection.
//! Positive actions keep their original weighted place even when execution
//! is not implemented; such a selected action explicitly refuses.
use crate::{
    battle_state::{BattleState, Side},
    native_schema::Value,
};
use dd_data::{
    combat::GameData,
    mechanics::{TurnAct, TurnKind},
};
use dd_rng_exact::trace::Call;
use std::{collections::BTreeMap, sync::Arc};
type Table = Result<Vec<TurnAct>, String>;
type Reactions = Result<Vec<dd_data::mechanics::Reaction>, String>;
struct Library {
    native_ids: BTreeMap<String, u32>,
    traits: BTreeMap<String, Table>,
    quirks: BTreeMap<String, Table>,
    trait_reactions: BTreeMap<String, Reactions>,
    quirk_reactions: BTreeMap<String, Reactions>,
}
fn reactions(raw: &serde_json::Value) -> Reactions {
    let rows: Vec<dd_data::mechanics::Reaction> =
        serde_json::from_value(raw["reaction_act_outs"].clone())
            .map_err(|e| format!("无法预测: original reaction schema: {e}"))?;
    if rows
        .iter()
        .any(|r| !r.chance.is_finite() || !(r.chance as f32).is_finite() || r.chance < 0.0)
    {
        return Err("无法预测: invalid original reaction chance".into());
    }
    Ok(rows)
}
fn entries(raw: &serde_json::Value) -> Table {
    let rows: Vec<TurnAct> = serde_json::from_value(raw["combat_start_turn_act_outs"].clone())
        .map_err(|e| format!("无法预测: original start-turn act-out schema: {e}"))?;
    if rows
        .iter()
        .any(|r| !r.chance.is_finite() || !(r.chance as f32).is_finite() || r.chance < 0.0)
    {
        return Err("无法预测: invalid original start-turn act-out weight".into());
    }
    Ok(rows)
}
fn library(game: &GameData) -> Result<Arc<Library>, String> {
    game.overlay
        .cached("shadow004:native-start-turn-actouts", &[], || {
            let ids: serde_json::Value =
                serde_json::from_str(include_str!("../schema/start-turn-actouts-28063.json"))
                    .map_err(|e| e.to_string())?;
            if ids["exe_sha256"] != crate::native_schema::Schema::registered()?.exe_sha256 {
                return Err("无法预测: start-turn wire enum executable differs".into());
            }
            let native_ids = ids["values"]
                .as_array()
                .ok_or("无法预测: native start-turn enum declarations")?
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    Ok((
                        v["name"]
                            .as_str()
                            .ok_or("无法预测: native start-turn enum name")?
                            .to_owned(),
                        i as u32,
                    ))
                })
                .collect::<Result<BTreeMap<_, _>, String>>()?;
            if native_ids.len() != 15
                || native_ids.get("nothing") != Some(&0)
                || native_ids.get("change_pos") != Some(&2)
                || native_ids.get("mark_self") != Some(&8)
                || native_ids.get("stress_heal_self") != Some(&9)
            {
                return Err("无法预测: invalid original start-turn enum table".into());
            }
            let traits = game
                .traits
                .iter()
                .map(|(id, raw)| {
                    let rows = if raw.is_array() {
                        Err(format!("无法预测: ambiguous start-turn trait {id}"))
                    } else {
                        entries(raw)
                    };
                    (id.clone(), rows)
                })
                .collect();
            let mut quirks = BTreeMap::<String, Table>::new();
            let trait_reactions = game
                .traits
                .iter()
                .map(|(id, raw)| (id.clone(), reactions(raw)))
                .collect();
            let mut quirk_reactions = BTreeMap::<String, Reactions>::new();
            for path in game
                .overlay
                .combat_files("shared/quirk/", "quirk_act_outs.json")
            {
                for bytes in game.overlay.read_versions(&path)? {
                    let raw: serde_json::Value =
                        serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                    for row in raw["quirk_act_outs"]
                        .as_array()
                        .ok_or("无法预测: original quirk act-out table absent")?
                    {
                        let id = row["quirk_id"]
                            .as_str()
                            .ok_or("无法预测: original act-out quirk ID absent")?;
                        let value = entries(row);
                        if quirks.get(id).is_some_and(|old| old != &value) {
                            quirks.insert(
                                id.into(),
                                Err(format!("无法预测: conflicting start-turn quirk {id}")),
                            );
                        } else {
                            quirks.insert(id.into(), value);
                        }
                        let value = reactions(row);
                        if quirk_reactions.get(id).is_some_and(|old| old != &value) {
                            quirk_reactions.insert(
                                id.into(),
                                Err(format!("无法预测: conflicting quirk reactions {id}")),
                            );
                        } else {
                            quirk_reactions.insert(id.into(), value);
                        }
                    }
                }
            }
            Ok(Library {
                native_ids,
                traits,
                quirks,
                trait_reactions,
                quirk_reactions,
            })
        })
}
pub(crate) fn prepare(game: &GameData) -> Result<(), String> {
    library(game)?;
    Ok(())
}

pub(crate) struct AttackComment {
    source: crate::battle_state::ActorKey,
    target: crate::battle_state::ActorKey,
    effect: String,
}

pub(crate) fn settle_attack_comment(
    state: &mut BattleState, game: &GameData, skill: &dd_data::combat::Skill,
    comment: AttackComment, in_queue: bool,
) -> Result<crate::effects::Applied, String> {
    let roll = state.rng.draw("Battle", format_args!("{} cached reaction effect", comment.effect), Call::Uniform)?
        .parse::<f32>()?;
    let pending = crate::effects::Pending {
        resolved_chance: None, individual_roll: false,
        name: comment.effect, performer: comment.source, target: comment.target, roll,
        critical: false, critical_multiplier: None,
    };
    if in_queue {
        crate::effects::apply_in_battle_queue(state, game, skill, &pending)
    } else {
        crate::effects::apply(state, game, skill, &pending)
    }
}

/// Select an attack comment using the positive entries collected by 46f840.
/// The Rules draw selects a row; Battle tests the selected chance.
pub(crate) fn try_attack_comment(
    state: &mut BattleState,
    game: &GameData,
    actor: &crate::battle_state::Actor,
    other: &crate::battle_state::Actor,
    kind: dd_data::mechanics::ReactionKind,
) -> Result<Option<Vec<AttackComment>>, String> {
    let Some(effect) = pick_reaction(state, game, actor, other, kind)? else { return Ok(None); };
    if dd_data::combat::text(game.effect_source(&effect)?, "target")? != "target" {
        return Err(format!("无法预测: unsupported attack comment recipient scope {effect}"));
    }
    let comment = |target| AttackComment { source: actor.key, target, effect: effect.clone() };
    let mut targets = Vec::new();
    if !crate::lifecycle::hero_is_dead(state, other)? {
        if actor.key != other.key {
            targets.push(comment(other.key));
        } else {
            targets.extend(state.actors.iter().filter(|target| target.key.side == actor.key.side
                && target.key != actor.key).map(|target| comment(target.key)));
        }
    }
    state.input_context.attack_comment_history = Some(vec![Some(kind)]);
    Ok(Some(targets))
}

pub(crate) fn hero_attack_comment(
    state: &mut BattleState,
    game: &GameData,
    hero: &crate::battle_state::Actor,
    hit: bool,
) -> Result<Option<AttackComment>, String> {
    use dd_data::mechanics::ReactionKind as Kind;
    let kind = if hit { Kind::CommentAllyAttackHit } else { Kind::CommentAllyAttackMissed };
    let party = state.actors.clone();
    for actor in party.iter().filter(|actor| actor.key.side == Side::Heroes && actor.key != hero.key) {
        // The native party wrapper updates its repeat marker once a Hero reacts.
        if let Some(targets) = try_attack_comment(state, game, actor, hero, kind)? {
            return Ok(targets.into_iter().next());
        }
    }
    Ok(None)
}

fn pick_reaction(
    state: &mut BattleState,
    game: &GameData,
    actor: &crate::battle_state::Actor,
    other: &crate::battle_state::Actor,
    kind: dd_data::mechanics::ReactionKind,
) -> Result<Option<String>, String> {
    // 76e870 checks the reacting actor's death flag and the other actor's captor.
    if actor.hero.is_none() || crate::lifecycle::hero_is_dead(state, actor)?
        || state.detached_actors.iter().any(|hero| hero.key == other.key)
    {
        return Ok(None);
    }
    let data = library(game)?;
    let mut table = Vec::new();
    for field in ["affliction_type_id", "virtue_type_id"] {
        let path = format!("{}/{field}", actor.path);
        let Value::String(id) = state.properties.value(&actor.document, &path)? else {
            return Err("无法预测: attack comment trait field type".into());
        };
        if !id.is_empty() {
            if !table.is_empty() {
                return Err("无法预测: conflicting attack comment traits".into());
            }
            table.push(data.trait_reactions.get(id).ok_or("attack comment trait table absent")?);
        }
    }
    match actor.hero_skill_rank_override {
        Some(0) => {
            for id in state.properties.children(&actor.document, &format!("{}/quirks", actor.path))? {
                if let Some(rows) = data.quirk_reactions.get(&id) {
                    table.push(rows);
                }
            }
        }
        Some(_) => (),
        None => return Err("无法预测: attack comment Hero override absent".into()),
    }
    let mut chances = Vec::new();
    for rows in table {
        chances.extend(rows.as_ref().map_err(Clone::clone)?.iter()
            .filter(|row| row.id == kind && row.chance > 0.0));
    }
    if chances.is_empty() {
        return Ok(None);
    }
    // These parsed trait/quirk entries omit multiple_chance and use the
    // native default selection weight of one.
    let roll = state.rng.draw("Rules", "trait reaction selection", Call::Uniform)?.parse::<f32>()?;
    let threshold = roll * chances.len() as f32;
    let index = (1..=chances.len()).position(|weight| weight as f32 > threshold)
        .unwrap_or(chances.len() - 1);
    let chance_roll = state.rng.draw("Battle", "trait reaction chance", Call::Uniform)?.parse::<f32>()?;
    let reaction = chances[index];
    if chance_roll >= reaction.chance as f32 {
        return Ok(None);
    }
    let history = state.input_context.attack_comment_history.as_ref()
        .ok_or_else(|| format!("无法预测: missing repeat marker for {kind:?} reaction"))?;
    if history.iter().all(|previous| *previous == Some(kind)) {
        return Ok(None);
    }
    if history.contains(&Some(kind)) {
        return Err(format!("无法预测: ambiguous repeat marker for {kind:?} reaction"));
    }
    Ok(Some(reaction.data.effect.clone()))
}

pub(crate) fn friendly_skill_refusal(
    state: &mut BattleState,
    game: &GameData,
    actor: &crate::battle_state::Actor,
    target: &crate::battle_state::Actor,
    skill: &dd_data::combat::Skill,
) -> Result<Option<String>, String> {
    use dd_data::mechanics::ReactionKind as Kind;
    if actor.key == target.key {
        return Ok(None);
    }
    let Some(steam) = &state.steam_qualification else {
        require_empty_healing_reactions(state, game, actor, target, skill)?;
        return Ok(None);
    };
    for requirement in steam.friendly_reaction_requirements(state, actor, &skill.id)? {
        let kind = match requirement {
            1 => Kind::BlockMove,
            2 => Kind::BlockHeal,
            3 => Kind::BlockBuff,
            _ => return Err(format!("无法预测: friendly reaction requirement {requirement}")),
        };
        if let Some(effect) = pick_reaction(state, game, target, actor, kind)? {
            state.input_context.attack_comment_history = Some(vec![Some(kind)]);
            state.input_context.friendly_target_refusals.entry(target.key).or_default()
                .insert(requirement as i32);
            return Ok(Some(effect));
        }
    }
    Ok(None)
}

/// 76e870 enqueues refusal effects before the friendly skill Timeline.
/// The base heal range is drawn synchronously before those callbacks run.
pub(crate) fn apply_friendly_refusal(
    state: &mut BattleState,
    game: &GameData,
    source: &crate::battle_state::Actor,
    recipient: &crate::battle_state::Actor,
    effect: String,
) -> Result<Option<crate::effects::Applied>, String> {
    if effect.is_empty() {
        return Ok(None);
    }
    if effect != "BarkStress" {
        return Err(format!("无法预测: unsupported friendly refusal effect {effect}"));
    }
    let roll = state.rng.draw("Battle", "friendly refusal effect (Steam 76e870)", Call::Uniform)?
        .parse::<f32>()?;
    if crate::lifecycle::hero_is_dead(state, recipient)? {
        return Ok(None);
    }
    let raw = game.effect_source(&effect)?;
    let pending = crate::effects::Pending {
        resolved_chance: None, individual_roll: false,
        name: effect, performer: source.key, target: recipient.key, roll,
        critical: false, critical_multiplier: None,
    };
    crate::effects::trait_acceptance(state, game, raw, recipient, "Battle")?;
    crate::stress_effect::apply_with_skill(state, game, None, &pending, source, recipient).map(Some)
}

pub(crate) fn blocks_reaction(
    state: &mut BattleState,
    game: &GameData,
    target: &crate::battle_state::Actor,
    performer: &crate::battle_state::Actor,
    kind: dd_data::mechanics::ReactionKind,
) -> Result<bool, String> {
    let Some(effect) = pick_reaction(state, game, target, performer, kind)? else {
        return Ok(false);
    };
    if !effect.is_empty() {
        return Err(format!("无法预测: friendly reaction {kind:?} applies {effect}"));
    }
    state.input_context.attack_comment_history = Some(vec![Some(kind)]);
    Ok(true)
}

pub(crate) fn blocks_skill_effect(
    state: &mut BattleState,
    game: &GameData,
    target: &crate::battle_state::Actor,
) -> Result<bool, String> {
    use dd_data::mechanics::ReactionKind::BlockEffect;
    let Some(effect) = pick_reaction(state, game, target, target, BlockEffect)? else {
        return Ok(false);
    };
    // Steam's reaction type 6 registers a callback but does not write Raid+434.
    match effect.as_str() {
        "BarkStressHeal" => state.input_context.queued_effect_refusals.push(target.key),
        "" => (),
        _ if game.overlay.estimate_unmodeled => {
            state.input_context.note_assumption(format!("效果已被特质阻止，附带反应 {effect} 暂按无额外作用推演"));
        }
        _ => return Err(format!("无法预测: unmodeled trait block reaction {effect}")),
    }
    Ok(true)
}

/// Development008 hypothesis from the named Linux reaction selector and007
/// Windows5a2d70/46f840: self bypasses the external recipient loop, and an
/// empty positive-chance list consumes no selection/probability draw. No
/// positive entry is silently omitted and no missing callback is approximated.
pub(crate) fn require_empty_healing_reactions(
    state: &BattleState,
    game: &GameData,
    actor: &crate::battle_state::Actor,
    target: &crate::battle_state::Actor,
    skill: &dd_data::combat::Skill,
) -> Result<(), String> {
    if actor.key==target.key{return Ok(())}
    let exact=state.qualification.as_ref().and_then(|proof|proof.at_state(state).ok())
        .and_then(|input|input.heroes.get(&actor.key))
        .and_then(|hero|hero.skills.get(&skill.id).map(|s|s.target_requirements.get(&hero.mode).cloned().unwrap_or_default()));
    // Legacy inputs without Q7 use a stricter superset, never a guessed
    // absent requirement. Native healing requirements1/2/3 were recorded007.
    let requirements = exact.unwrap_or_else(|| vec![1, 2, 3]);
    require_no_block_reactions(state, game, target, &requirements)
}

/// Known positive block-move/heal/buff reactions can write Actor+1040.
/// Qualification may infer absence only for these original reaction types.
pub(crate) fn require_no_block_reactions(
    state: &BattleState,
    game: &GameData,
    target: &crate::battle_state::Actor,
    requirements: &[u32],
) -> Result<(), String> {
    use dd_data::mechanics::ReactionKind as Kind;
    let data = library(game)?;
    let kinds=requirements.iter().map(|id|match id {
        1=>Ok(Kind::BlockMove),2=>Ok(Kind::BlockHeal),3=>Ok(Kind::BlockBuff),
        _=>Err(format!("无法预测: healing reaction requirement{id} is not covered")),
    }).collect::<Result<Vec<_>,String>>()?;
    if kinds.is_empty(){return Ok(())}
    let field=|name:&str|->Result<&str,String>{match state.properties.value(&target.document,&format!("{}/{name}",target.path))? {
        Value::String(value)=>Ok(value),_=>Err("无法预测: healing recipient trait field type".into()),
    }};
    let affliction=field("affliction_type_id")?;let virtue=field("virtue_type_id")?;
    let trait_id=if affliction.is_empty(){virtue}else{affliction};
    let mut tables=vec![];
    if !trait_id.is_empty(){tables.push(data.trait_reactions.get(trait_id).ok_or("无法预测: healing recipient reaction table absent")?);}
    // A legacy missing flag conservatively includes quirks. A positive entry
    // still refuses, so an unknown flag never silently suppresses an RNG path.
    if target.hero_skill_rank_override.is_none()||target.hero_skill_rank_override==Some(0) {
        for id in state.properties.children(&target.document,&format!("{}/quirks",target.path))? {
            if let Some(rows)=data.quirk_reactions.get(&id){tables.push(rows);}
        }
    }
    for rows in tables {
        for reaction in rows.as_ref().map_err(Clone::clone)? {
            if (reaction.chance as f32)>0.0&&kinds.contains(&reaction.id) {
                return Err(format!("无法预测: positive healing reaction {:?}; selector/probability, guards and queued callbacks not covered",reaction.id));
            }
        }
    }
    Ok(())
}
///46f840 filters reaction kind and chance>0 before74e13e tests the vector.
/// Only an empty set of all six attack-comment kinds is supported here;
/// positive entries are kept as an explicit failure, never dropped.
pub(crate) fn require_empty_attack_reactions(
    state: &BattleState,
    game: &GameData,
) -> Result<(), String> {
    require_empty_attack_reactions_except(state, game, &[])
}

pub(crate) fn require_empty_attack_reactions_except(
    state: &BattleState,
    game: &GameData,
    fallen: &[crate::battle_state::ActorKey],
) -> Result<(), String> {
    use dd_data::mechanics::ReactionKind as Kind;
    let data = library(game)?;
    for actor in state.actors.iter().filter(|a| a.key.side == Side::Heroes && !fallen.contains(&a.key)) {
        if crate::lifecycle::hero_is_dead(state, actor)? {
            return Err("无法预测: post-skill reaction at death door".into());
        }
        let string = |field| -> Result<&str, String> {
            match state
                .properties
                .value(&actor.document, &format!("{}/{field}", actor.path))?
            {
                Value::String(s) => Ok(s),
                _ => Err("无法预测: post-skill trait field type".into()),
            }
        };
        let affliction = string("affliction_type_id")?;
        let virtue = string("virtue_type_id")?;
        if !affliction.is_empty() && !virtue.is_empty() {
            return Err("无法预测: conflicting post-skill traits".into());
        }
        let mut tables = vec![];
        //46f840 filters by reaction kind and chance>0 before a draw.
        //Original42's depressed Hero has nonzero blocking reactions but
        //all six attack-comment chances are zero; those blocks do not
        //turn an empty attack-comment list into a random reaction.
        if !affliction.is_empty() {
            tables.push(
                data.trait_reactions
                    .get(affliction)
                    .ok_or("无法预测: post-skill affliction table absent")?,
            );
        }
        if !virtue.is_empty() {
            tables.push(
                data.trait_reactions
                    .get(virtue)
                    .ok_or("无法预测: post-skill virtue table absent")?,
            );
        }
        match actor.hero_skill_rank_override {
            Some(0) => {
                for id in state
                    .properties
                    .children(&actor.document, &format!("{}/quirks", actor.path))?
                {
                    if let Some(rows) = data.quirk_reactions.get(&id) {
                        tables.push(rows);
                    }
                }
            }
            Some(_) => {}
            None => return Err("无法预测: post-skill Hero override flag absent".into()),
        }
        for rows in tables {
            if rows.as_ref().map_err(Clone::clone)?.iter().any(|r| {
                (r.chance as f32) > 0.0
                    && matches!(
                        r.id,
                        Kind::CommentSelfHit
                            | Kind::CommentSelfMissed
                            | Kind::CommentAllyHit
                            | Kind::CommentAllyMissed
                            | Kind::CommentAllyAttackHit
                            | Kind::CommentAllyAttackMissed
                    )
            }) {
                return Err("无法预测: positive post-skill comment reaction not aligned".into());
            }
        }
    }
    Ok(())
}
/// Called only at the actual Hero phase23, after performing_turn increments.
pub fn before_input(state: &mut BattleState, game: &GameData) -> Result<bool, String> {
    let actor = state.current_actor()?.clone();
    if actor.key.side != Side::Heroes || state.context.phase != 23 {
        return Err("无法预测: start-turn act-out query outside Hero phase23".into());
    }
    let library = library(game)?;
    let string = |field: &str| -> Result<&str, String> {
        match state
            .properties
            .value(&actor.document, &format!("{}/{field}", actor.path))?
        {
            Value::String(value) => Ok(value),
            _ => Err(format!("无法预测: native Hero {field} is not a string")),
        }
    };
    let affliction = string("affliction_type_id")?;
    let virtue = string("virtue_type_id")?;
    // Native5ba5e1 gives affliction precedence, then enumerates quirk vectors
    // in the same physical order written by SaveHero, not sorted by ID.
    let trait_id = if affliction.is_empty() {
        virtue
    } else {
        affliction
    };
    let mut tables = vec![];
    if !trait_id.is_empty() {
        tables.push(((if affliction.is_empty() { 4 } else { 8 }, dd_data::dson013::hash(trait_id)),
            library
                .traits
                .get(trait_id)
                .ok_or_else(|| {
                    format!("无法预测: native trait {trait_id} absent from loaded data")
                })?
                .as_ref()
                .map_err(Clone::clone)?,
        ));
    }
    match actor.hero_skill_rank_override {
        Some(0) => {
            for quirk in state
                .properties
                .children(&actor.document, &format!("{}/quirks", actor.path))?
            {
                if let Some(table) = library.quirks.get(&quirk) {
                    tables.push(((7, dd_data::dson013::hash(&quirk)), table.as_ref().map_err(Clone::clone)?));
                }
            }
        }
        Some(_) => {} //5ba672: actual1296 flag bypasses all quirk act-outs.
        None => return Err("无法预测: original Hero override flag absent for act-outs".into()),
    }
    let mut candidates = vec![];
    let mut sum = 0.0f32;
    for (source, table) in tables {
        for entry in table {
            let chance = entry.chance as f32;
            //46f980 filters nonpositive chance before the class constraint.
            if chance <= 0.0
                || (!entry.valid_hero_class_ids.is_empty()
                    && !entry.valid_hero_class_ids.contains(&actor.class))
            {
                continue;
            }
            sum += chance;
            if !sum.is_finite() {
                return Err("无法预测: start-turn act-out weight overflow".into());
            }
            candidates.push((entry, sum, source));
        }
    }
    if candidates.is_empty() {
        return Ok(false);
    }
    //48ea08 draws even with one eligible entry; strict cumulative > sample.
    let roll = state
        .rng
        .draw(
            "Battle",
            format_args!("{:?}: weighted start-turn act-out (48ea08)", actor.key),
            Call::Uniform,
        )?
        .parse::<f32>()?;
    //747bcf passes Raid+4b88, whose +8 is this very RNG state, to48e8d0.
    // SaveBattle590326 projects it as battle.seed. Mirror the same state;
    // reading it emits no additional GetSeed or random message.
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/seed",
        Value::Int32(state.rng.state("Battle")? as i32),
    )?;
    let sample = sum * roll;
    let (selected, _, source) = candidates
        .iter()
        .find(|(_, total, _)| *total > sample)
        .unwrap_or_else(|| candidates.last().unwrap());
    if state.steam_qualification.is_some() && state.route_loot.is_some()
        && matches!(selected.id, TurnKind::BarkStress | TurnKind::IgnoreCommand)
    {
        return bark_or_ignore(state, game, &actor, selected, &library.native_ids);
    }
    if state.steam_qualification.is_some() && state.route_loot.is_some() {
        if selected.id == TurnKind::ConsumeItem {
            consume_item(state, game, selected, &library.native_ids)?;
            if crate::lifecycle::hero_is_dead(state, &actor)? {
                crate::lifecycle::settle_steam_hero_deaths(state, game, None)?;
                return Ok(true);
            }
            return Ok(false);
        }
        if let Some(name) = virtue_actout(selected.id) {
            apply_virtue_actout(state, game, &actor, selected, &library.native_ids, name)?;
            state.properties.set(
                "battle-heroes", "/base_root/battle/seed",
                Value::Int32(state.rng.state("Battle")? as i32),
            )?;
            return Ok(false);
        }
        let name = match selected.id {
            TurnKind::RandomCommand => Some("random_command"),
            TurnKind::AttackFriendly => Some("attack_friendly"),
            TurnKind::AttackSelf => Some("attack_self"),
            _ => None,
        };
        if let Some(name) = name {
            let id = library.native_ids[name];
            if !actout_available(state, game, selected, &library.native_ids, name)? {
                return Ok(false);
            }
            state.input_context.last_combat_actout = Some(id);
            if selected.id == TurnKind::RandomCommand {
                if selected.data.number_value != 0.0 || !selected.data.string_value.is_empty() {
                    return Err("无法预测: variant RandomCommand payload".into());
                }
                increment_actout(state, &library.native_ids, name)?;
                state.input_context.random_command = true;
                return Ok(false);
            }
            return attack_during_actout(state, game, &actor, selected, *source, &library.native_ids, name);
        }
    }
    if selected.id == TurnKind::StressHealSelf && selected.raid_limit.is_none_or(|limit| limit == 0) {
        let previous = state.input_context.last_combat_actout;
        let steam = state.steam_qualification.is_some();
        // 28385 rejects only a repeated nonzero act-out; this branch
        // resets the marker without entering the effect callback.
        if steam && previous == Some(9) {
            state.input_context.last_combat_actout = Some(0);
            return Ok(false);
        }
        if previous == Some(0) || steam && previous.is_some_and(|id| id < 15) {
            return self_relief(state, game, &actor, selected, &library.native_ids).map(|()| false);
        }
    }
    if selected.id == TurnKind::ChangePos && state.steam_qualification.is_some() {
        return change_pos(state, game, &actor, selected, &library.native_ids).map(|()| false);
    }
    if selected.id == TurnKind::MarkSelf
        && (state.steam_qualification.is_some() && state.route_loot.is_some()
            || selected.raid_limit.is_none_or(|limit| limit == 0))
    {
        return mark_self(state, game, &actor, selected, &library.native_ids).map(|()| false);
    }
    if selected.id != TurnKind::Nothing || selected.raid_limit.is_some_and(|n| n != 0) {
        return Err(format!(
            "无法预测: selected start-turn act-out {:?} execution/raid limits not aligned",
            selected.id
        ));
    }
    //48ec41..48ec57 does not enqueue a gameplay Timeline for Nothing;
    //48ffd4 still resets the unsaved raid-wide previous act-out ID.
    state.input_context.last_combat_actout = Some(0);
    Ok(false)
}

fn virtue_actout(kind: TurnKind) -> Option<&'static str> {
    Some(match kind {
        TurnKind::StressHealSelf => "stress_heal_self",
        TurnKind::StressHealParty => "stress_heal_party",
        TurnKind::BuffRandomPartyMember => "buff_random_party_member",
        TurnKind::BuffParty => "buff_party",
        TurnKind::HealSelf => "heal_self",
        _ => return None,
    })
}

fn apply_virtue_actout(
    state: &mut BattleState,
    game: &GameData,
    hero: &crate::battle_state::Actor,
    act: &TurnAct,
    native_ids: &BTreeMap<String, u32>,
    name: &str,
) -> Result<(), String> {
    let heal = act.id == TurnKind::HealSelf;
    let effect_name = act.data.string_value.as_str();
    let fraction = act.data.number_value as f32;
    if heal != effect_name.is_empty() || hero.hero_skill_rank_override != Some(0)
        || if heal { !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) } else { fraction != 0.0 }
    {
        return Err(format!("无法预测: alternate virtue act-out payload {name}"));
    }
    if !actout_available(state, game, act, native_ids, name)? {
        return Ok(());
    }
    state.input_context.last_combat_actout = Some(native_ids[name]);
    if act.id == TurnKind::StressHealSelf {
        return self_relief(state, game, hero, act, native_ids);
    }
    if heal {
        increment_actout(state, native_ids, name)?;
        let stats = crate::combat_stats::Resolver::new(game)?.actout_healing(state, hero)?;
        let amount = stats.maximum_hp * fraction;
        // The native ActOut source has a zero crit chance, but calls
        // Hero::Heal with can-crit enabled, so its Battle check still runs.
        let result = crate::healing::apply_amount(state, &game.rules, hero, stats, amount, name)?;
        if result.recovery_unavailable {
            crate::death_door::recover(state, game, hero)?;
        }
        return crate::hp_reaction011::cleanup_actor(state, game, hero);
    }

    let mut recipients = Vec::new();
    for guid in &state.party.heroes {
        let target = state.actors.iter().find(|target| {
            target.key.side == Side::Heroes && target.key.guid == *guid
        }).ok_or("virtue act-out party member absent")?;
        if target.key != hero.key && !crate::lifecycle::hero_is_dead(state, target)? {
            recipients.push(target.clone());
        }
    }
    if act.id == TurnKind::BuffRandomPartyMember {
        // Focused keeps the marker when alone but queues no effect and
        // does not increment its raid count on this path.
        if recipients.is_empty() { return Ok(()); }
        let roll = state.rng.draw("Rules", "Focused ally selection", Call::Uniform)?.parse::<f32>()?;
        let target = recipients.swap_remove(weighted_index(roll, &vec![1.0; recipients.len()]));
        recipients.clear();
        recipients.push(target);
    }
    increment_actout(state, native_ids, name)?;
    let raw = game.effect_source(effect_name)?;
    let mut rolls = Vec::with_capacity(recipients.len());
    // The party callback queues every recipient before applying any entry.
    for _ in &recipients {
        rolls.push(state.rng.draw("Rules", effect_name, Call::Uniform)?.parse::<f32>()?);
    }
    for (target, roll) in recipients.iter().zip(rolls) {
        if act.id == TurnKind::StressHealParty {
            crate::effects::stress_heal_without_skill(state, game, hero.key, target.key, effect_name, roll)?;
        } else {
            crate::effects::trait_acceptance(state, game, raw, target, "Battle")?;
            let pending = crate::effects::Pending {
                resolved_chance: None, individual_roll: false,
                name: effect_name.into(), performer: hero.key, target: target.key, roll,
                critical: false, critical_multiplier: None,
            };
            crate::stat_effect::positive_stats_with_skill(state, game, None, &pending, hero, target)?;
        }
    }
    Ok(())
}

fn bark_or_ignore(
    state: &mut BattleState,
    game: &GameData,
    hero: &crate::battle_state::Actor,
    selected: &TurnAct,
    native_ids: &BTreeMap<String, u32>,
) -> Result<bool, String> {
    let ignore = selected.id == TurnKind::IgnoreCommand;
    let name = if ignore { "ignore_command" } else { "bark_stress" };
    let id = native_ids[name];
    let effect = selected.data.string_value.as_str();
    if selected.data.number_value != 0.0 || ignore != effect.is_empty()
        || hero.hero_skill_rank_override != Some(0)
    {
        return Err(format!("无法预测: alternate {name} start-turn act-out"));
    }
    if !actout_available(state, game, selected, native_ids, name)? {
        return Ok(false);
    }
    increment_actout(state, native_ids, name)?;
    state.input_context.last_combat_actout = Some(id);
    if ignore {
        // The affliction skip settles without player PassTurn pressure.
        return Ok(true);
    }
    let party = state.actors.clone();
    let raw = game.effect_source(effect)?;
    let mut queued = Vec::new();
    for target in party.iter().filter(|target| target.key.side == Side::Heroes && target.key != hero.key) {
        if crate::lifecycle::hero_is_dead(state, target)? {
            continue;
        }
        let roll = state.rng.draw("Rules", "BarkStress start-turn effect (60b53e)", Call::Uniform)?
            .parse::<f32>()?;
        queued.push((target, roll));
    }
    // 4a9130 queues every recipient before 60bd40 drains the effects.
    // Trait acceptance during that drain uses the raid's Battle stream.
    for (target, roll) in queued {
        let pending = crate::effects::Pending {
            resolved_chance: None, individual_roll: false,
            name: effect.into(), performer: hero.key, target: target.key, roll,
            critical: false, critical_multiplier: None,
        };
        crate::effects::trait_acceptance(state, game, raw, target, "Battle")?;
        crate::stress_effect::apply_with_skill(state, game, None, &pending, hero, target)?;
    }
    let pending = crate::resolve::prepare_timeline(state, game)?;
    crate::resolve::finish_timeline_with(state, game, None, pending)?;
    Ok(false)
}

fn actout_available(
    state: &mut BattleState,
    game: &GameData,
    selected: &TurnAct,
    native_ids: &BTreeMap<String, u32>,
    name: &str,
) -> Result<bool, String> {
    let id = native_ids[name];
    let previous = state.input_context.last_combat_actout
        .filter(|id| *id < 15).ok_or("无法预测: previous start-turn act-out marker missing")?;
    let mut disabled = false;
    for enemy in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none()) {
        for modifier in game.monster_document_ref(&enemy.class)?.records_keyed("battle_modifier") {
            disabled |= modifier.param("disabled_act_out_combat_start_turn_types")
                .is_some_and(|p| p.values.iter().any(|v| v.text == name));
        }
    }
    let limit = selected.raid_limit.unwrap_or(0);
    if previous == id || disabled || limit != 0 && actout_count(state, native_ids, name)? >= limit {
        state.input_context.last_combat_actout = Some(0);
        return Ok(false);
    }
    Ok(true)
}

fn consume_item(
    state: &mut BattleState,
    game: &GameData,
    selected: &TurnAct,
    native_ids: &BTreeMap<String, u32>,
) -> Result<(), String> {
    let name = "consume_item";
    if !actout_available(state, game, selected, native_ids, name)? {
        return Ok(());
    }
    if selected.data.number_value != 0.0 || !selected.data.string_value.is_empty() {
        return Err("无法预测: alternate ConsumeItem payload".into());
    }
    let definitions = crate::loot_inventory::records(game, ".inventory.items.darkest", "inventory_item")?;
    let mut priorities = BTreeMap::new();
    for definition in definitions.iter().filter(|row| row.param("act_out_consume_priority").is_some()) {
        let priority = dd_data::combat::text(definition, "act_out_consume_priority")?.parse::<u32>()
            .map_err(|error| error.to_string())?;
        if priority == 0 {
            continue;
        }
        let item_type = dd_data::combat::text(definition, "type")?;
        let id = dd_data::combat::text(definition, "id")?;
        if priorities.insert((item_type, id), priority).is_some_and(|old| old != priority) {
            return Err(format!("无法预测: ambiguous ConsumeItem priority for {id}"));
        }
    }
    let mut highest = 0;
    let mut total = 0.0f32;
    let mut candidates = Vec::new();
    for slot in state.party.slots.iter() {
        let Some(item) = slot.item.as_ref().filter(|item| item.amount > 0) else { continue };
        let Some(&priority) = priorities.get(&(item.item_type.as_str(), item.id.as_str())) else { continue };
        if priority < highest {
            continue;
        }
        // 4a63ff compares priority and clears both arrays before testing use
        // eligibility. The cumulative weight is left intact (4a6495).
        if priority > highest {
            highest = priority;
            candidates.clear();
        }
        let usable = crate::route_search::supplies::forced_supply_eligible(state, game, &item.id)?
            .ok_or_else(|| format!("无法预测: ConsumeItem eligibility or callback for {}", item.id))?;
        if usable {
            candidates.push((slot.index, item.id.clone()));
            total += 1.0;
        }
    }
    state.input_context.last_combat_actout = Some(native_ids[name]);
    if let Some(last) = candidates.last() {
        // Even a lone candidate consumes the supplied Battle draw. A sample
        // beyond all remaining weights falls back to the last physical slot.
        let roll = state.rng.draw("Battle", "forced consumable slot (4a64eb)", Call::Uniform)?.parse::<f32>()?;
        let sample = total * roll;
        let (slot, id) = candidates.iter().enumerate()
            .find_map(|(i, item)| ((i + 1) as f32 > sample).then_some(item)).unwrap_or(last);
        increment_actout(state, native_ids, name)?;
        crate::route_search::supplies::apply_forced_supply(state, game, id, *slot)?;
        state.properties.set("battle-heroes", "/base_root/battle/seed",
            Value::Int32(state.rng.state("Battle")? as i32))?;
    }
    Ok(())
}

fn attack_during_actout(
    state: &mut BattleState,
    game: &GameData,
    hero: &crate::battle_state::Actor,
    selected: &TurnAct,
    (source_type, source_id): (u32, u32),
    native_ids: &BTreeMap<String, u32>,
    name: &str,
) -> Result<bool, String> {
    let factor = selected.data.number_value as f32;
    if !factor.is_finite() || !(0.0..=1.0).contains(&factor) || !matches!(source_type, 7 | 8) {
        return Err(format!("无法预测: {name} damage payload"));
    }
    let target = if selected.id == TurnKind::AttackSelf {
        hero.clone()
    } else {
        let mut allies = Vec::new();
        for guid in &state.party.heroes {
            let candidate = state.actors.iter().find(|candidate| {
                candidate.key.side == Side::Heroes && candidate.key.guid == *guid
            }).ok_or("act-out party member absent")?;
            if candidate.key != hero.key && !crate::lifecycle::hero_is_dead(state, candidate)? {
                allies.push(candidate.clone());
            }
        }
        if allies.is_empty() {
            return Ok(false);
        }
        let roll = state.rng.draw("Rules", "act-out friendly attack target", Call::Uniform)?
            .parse::<f32>()?;
        allies.swap_remove(weighted_index(roll, &vec![1.0; allies.len()]))
    };
    increment_actout(state, native_ids, name)?;
    let before = state.hp(target.key)?;
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let raw = resolver.hp_reaction_maximum(state, &target)? * factor;
    let damage = (raw * resolver.dot_damage_factor(state, &target)?).round();
    if damage <= 0.0 || crate::health_damage_block::consume(state, &target, damage, 4)? {
        apply_actout_effect(state, game, &target, &selected.data.string_value)?;
        return Ok(false);
    }
    let mut died = false;
    let entered = if before == 0.0 {
        died = !crate::death_door::survive_actout_attack(state, game, hero, &target)?;
        None
    } else if damage >= before {
        let plan = crate::death_door::plan_entry(state, game, &target)?;
        Some(crate::death_door::commit_entry(state, game, &plan)?)
    } else {
        let hp = before - damage;
        state.properties.set(
            &target.document, &format!("{}/current_hp", target.actor_path),
            Value::Float32 { bits: hp.to_bits(), value: f64::from(hp) },
        )?;
        None
    };
    for (field, value) in [("damage_source_data", source_id), ("damage_source_type", source_type), ("damage_type", 4)] {
        state.properties.set(
            &target.document, &format!("{}/{field}", target.actor_path), Value::Uint32(value),
        )?;
    }
    crate::hp_reaction011::after_damage(state, game, &target, before, true)?;
    if let Some(entered) = entered {
        crate::death_door::apply_dot_pressure(state, game, &entered)?;
    }
    if died {
        crate::lifecycle::finish_hero_death(state, game, None, target.key)?;
    } else {
        apply_actout_effect(state, game, &target, &selected.data.string_value)?;
    }
    let pending = crate::resolve::prepare_timeline(state, game)?;
    crate::resolve::finish_timeline_with(state, game, None, pending)?;
    // Steam 28385 registers AttackFriendly and AttackSelf with start-turn
    // result 1. UpdateBattleState only skips initiative for result 2.
    Ok(died && target.key == hero.key)
}

// The attack's queued EffectApply callback uses the damaged actor as both
// source and target. There is no incoming or selected combat skill context.
fn apply_actout_effect(
    state: &mut BattleState,
    game: &GameData,
    target: &crate::battle_state::Actor,
    name: &str,
) -> Result<(), String> {
    if name.is_empty() {
        return Ok(());
    }
    let effect = game.effect_source(name)?;
    let number = |key| crate::native_number::darkest(dd_data::combat::text(effect, key)?);
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let roll = state.rng.draw("Rules", "friendly act-out queued effect", Call::Uniform)?.parse::<f32>()?;
    crate::effects::trait_acceptance(state, game, effect, target, "Battle")?;
    let chance = number("chance")?;
    if name == "RW Attack Friendly Burn" {
        if dd_data::combat::text(effect, "target")? != "target"
            || !crate::effects::flag(effect, "dot_irresistible")?
        {
            return Err("无法预测: alternate friendly act-out burn definition".into());
        }
        if chance >= roll {
            let base = number("dotBurn")?;
            let modifier = resolver.contextless_modifier(state, target, "hp_dot_burn_amount_percent")?
                + resolver.contextless_modifier(state, target, "hp_dot_burn_amount_received_percent")?;
            crate::buffs::apply_burn_amount(state, target, target, base, modifier)?;
        }
    } else if name == "Stress 2" || effect.param("dotStress").is_some() {
        let pending = crate::effects::Pending {
            resolved_chance: None, individual_roll: false,
            name: name.into(), performer: target.key, target: target.key, roll,
            critical: false, critical_multiplier: None,
        };
        if effect.param("dotStress").is_some() {
            crate::stress_effect::apply_horror(state, game, None, &pending, target, target)?;
        } else {
            crate::stress_effect::apply_with_skill(state, game, None, &pending, target, target)?;
        }
    } else if effect.param("stun").is_some() && name == "Stun 3" {
        let threshold = chance + resolver.contextless_modifier(state, target, "stun_chance")?
            - resolver.contextless_hero_resistance(state, target, "stun")?;
        if threshold >= roll {
            crate::turns::apply_ordinary_stun(state, game, target)?;
        }
    } else if name == "Mark Target" && number("tag")? == 1.0 {
        if chance > roll && resolver.contextless_modifier(state, target, "tag_blocked")? <= 0.0 {
            resolver.require_unmodified_buff_duration(state, target)?;
            let duration = number("duration")?;
            if duration <= 0.0 || duration.fract() != 0.0 || duration >= i32::MAX as f32 {
                return Err("无法预测: friendly act-out mark duration".into());
            }
            crate::buffs::append_rows(state, target, vec![crate::skill_buffs::stat_buff_node(
                1, "", 1.0, duration as i32, 1, 0, "",
            )])?;
        }
    } else if matches!(name, "Weak Blight 3" | "Strong Blight 3" | "Blight 3" | "Bleed 3" | "Minor Bleed 3") {
        let poison = effect.param("dotPoison").is_some();
        let (dot, kind) = if poison { ("dotPoison", "poison") } else { ("dotBleed", "bleed") };
        let modifier = |key: &str| resolver.contextless_modifier(state, target, key);
        let threshold = chance + modifier(&format!("{kind}_chance"))?
            - resolver.contextless_hero_resistance(state, target, kind)?;
        if threshold >= roll {
            resolver.require_unmodified_buff_duration(state, target)?;
            let base = number(dot)?;
            let amount = (base * (modifier(&format!("hp_dot_{kind}_amount_percent"))?
                + modifier(&format!("hp_dot_{kind}_amount_received_percent"))?) + base).round();
            let duration = (number("duration")?
                * ((1.0 + modifier(&format!("hp_dot_{kind}_duration_percent"))?)
                    + modifier(&format!("hp_dot_{kind}_duration_received_percent"))?)).round();
            if !amount.is_finite() || !duration.is_finite() || duration >= i32::MAX as f32 {
                return Err(format!("无法预测: friendly act-out {kind} amount or duration"));
            }
            if amount > 0.0 && duration > 0.0 {
                if poison {
                    crate::buffs::poison(state, target, target, amount, duration as i32)?;
                } else {
                    crate::buffs::bleed(state, target, target, amount, duration as i32)?;
                }
            }
        }
    } else if matches!(name, "Antiq Slowdown" | "AF ACC Debuff 3" | "AF DEF Debuff 3"
        | "SB Sabotage Speed Debuff" | "Duelist Attack Friendly Dodge Debuff")
    {
        if chance > roll {
            resolver.require_unmodified_buff_duration(state, target)?;
            let named_id = "DUELIST_ATTACK_FRIENDLY_DODGE_DEBUFF";
            let (stat, amount, duration, named) = match name {
                "AF ACC Debuff 3" => ("attack_rating", number("attack_rating_add")?, number("duration")?, false),
                "AF DEF Debuff 3" => ("defense_rating", number("defense_rating_add")?, number("duration")?, false),
                "Duelist Attack Friendly Dodge Debuff" => {
                    let buff = game.buffs.get(named_id).ok_or("act-out dodge Buff missing")?;
                    if buff["stat_type"] != "combat_stat_add" || buff["stat_sub_type"] != "defense_rating"
                        || buff["rule_type"] != "always" || buff["is_false_rule"] != false
                        || buff["remove_if_not_active"] != false
                        || !effect.param("buff_ids").is_some_and(|ids| {
                            ids.values.len() == 1 && ids.values[0].text == named_id
                        })
                    {
                        return Err("无法预测: friendly act-out dodge Buff definition changed".into());
                    }
                    let amount = buff["amount"].as_f64().ok_or("act-out dodge amount missing")? as f32;
                    ("defense_rating", amount, number("duration")?, true)
                }
                _ => ("speed_rating", number("speed_rating_add")?, 4.0, false),
            };
            if !amount.is_finite() || amount >= 0.0 || duration < 1.0
                || duration.fract() != 0.0 || duration >= i32::MAX as f32
            {
                return Err("无法预测: friendly act-out stat Buff amount or duration".into());
            }
            let mut row = crate::skill_buffs::stat_buff_node(2, stat, amount, duration as i32, 1, 0, "");
            if named {
                row.at_mut("id")?.set(Value::String(named_id.into()))?;
            } else if name != "SB Sabotage Speed Debuff" {
                row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(true))?;
            }
            crate::buffs::append_rows(state, target, vec![row])?;
        }
    } else {
        return Err(format!("无法预测: friendly act-out extra effect {name}"));
    }
    Ok(())
}

fn weighted_index(roll: f32, weights: &[f32]) -> usize {
    let sample = weights.iter().sum::<f32>() * roll;
    let mut cumulative = 0.0;
    weights.iter().position(|weight| {
        cumulative += weight;
        cumulative > sample
    }).unwrap_or(weights.len() - 1)
}

pub(crate) fn execute_forced_random(
    state: &mut BattleState,
    game: &GameData,
    durations: &mut Vec<crate::turns::DurationChange>,
    automatic: &mut Vec<crate::monster_combat::Turn>,
) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    let matrix = crate::route_qualification::for_route_state(state, game)?;
    let steam = state.steam_qualification.clone().ok_or("random command requires Steam qualification")?;
    let Value::Uint32(mode) = state.properties.value(
        &actor.document, &format!("{}/current_mode_id", actor.actor_path),
    )? else { return Err("random command Hero mode type".into()); };
    let mut skills = Vec::new();
    let mut weights = Vec::new();
    for (name, weight) in steam.random_command_skills(&actor, *mode)? {
        let row = matrix.skills.iter().find(|row| row.skill == name)
            .ok_or_else(|| format!("无法预测: RandomCommand skill {name} qualification absent"))?;
        let targets = random_command_target_scan(state, game, &actor, row)?;
        match row.usable.known() {
            Some(true) if !targets.is_empty() => {
                skills.push(row);
                weights.push(weight);
            }
            Some(_) => (),
            None => return Err(format!("无法预测: RandomCommand skill {name} availability unknown")),
        }
    }
    if skills.is_empty() {
        return random_move(state, game, &actor, &matrix, durations, automatic);
    }
    let roll = state.rng.draw("Rules", "RandomCommand skill selection", Call::Uniform)?.parse::<f32>()?;
    let row = skills[weighted_index(roll, &weights)];
    let skill = actor.definition.skills.iter().find(|skill| skill.id == row.skill)
        .ok_or("RandomCommand skill definition absent")?;
    if skill.target.random || skill.tactical.continue_turn {
        return Err(format!("无法预测: RandomCommand special skill {}", skill.id));
    }
    // The native selection refresh at 768d89 happens between the skill
    // scan and the target scan. The direct execution only refreshes again
    // as part of Actor_DoSkill.
    crate::skill_buffs::refresh_for_actor(state, game, skill, &actor)?;
    let matrix = crate::route_qualification::for_route_state(state, game)?;
    let row = matrix.skills.iter().find(|candidate| &candidate.skill == &skill.id)
        .ok_or("RandomCommand target matrix missing selected skill")?;
    let targets = random_command_target_scan(state, game, &actor, row)?;
    if targets.is_empty() {
        return Err(format!("无法预测: RandomCommand {} has no target", skill.id));
    }
    let target_weights = vec![1.0; targets.len()];
    let roll = state.rng.draw("Rules", "RandomCommand target selection", Call::Uniform)?.parse::<f32>()?;
    let target = targets[weighted_index(roll, &target_weights)];
    let action = crate::action::SkillAction {
        performer: actor.key,
        skill: skill.id.clone(),
        targets: vec![target],
        selection: crate::action::SkillSelection::SelectSkill,
    };
    let order = (state.context.round, state.context.cursor);
    let result = crate::action::execute_random_command(state, game, &action, &matrix);
    if !result.complete_decision {
        return Err(result.reason.unwrap_or_else(|| "无法预测: RandomCommand settlement".into()));
    }
    *state = result.partial_state;
    durations.extend(result.duration_changes.iter().cloned());
    automatic.push(crate::monster_combat::Turn {
        route_order: order,
        fallen: Vec::new(),
        death_stop: None,
        results: crate::monster_combat::Results {
            choice: crate::monster_ai::Choice {
                actor: actor.key, skill: skill.id.clone(), target, additional_targets: Vec::new(),
                skill_weights: Vec::new(), skill_desires_skipped: true,
                target_weights: targets.into_iter().zip(target_weights).collect(), complete_decision: true,
            },
            targets: result.targets,
            complete_decision: true,
            does_damage: !result.damage_changes.is_empty(),
        },
        ripostes: result.reactions,
        healing: result.healing,
        effects: result.effects,
        durations: result.duration_changes,
    });
    Ok(())
}

fn random_command_target_scan(
    state: &mut BattleState,
    game: &GameData,
    hero: &crate::battle_state::Actor,
    row: &crate::legal_actions::SkillQualification,
) -> Result<Vec<crate::battle_state::ActorKey>, String> {
    let skill = hero.definition.skills.iter().find(|skill| skill.id == row.skill)
        .ok_or("RandomCommand skill definition absent")?;
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let launch = resolver.route_rank_overrides(state, hero)?.launch;
    if !skill.launch.iter().any(|rank| hero.formation_mask & (1 << (rank - 1)) != 0) {
        match launch.known() {
            Some(false) => return Ok(Vec::new()),
            Some(true) => {}
            None => return Err("无法预测: RandomCommand launch eligibility is unknown".into()),
        }
    }
    let chance = if skill.target.friendly { 0.0 } else {
        resolver.contextless_modifier(state, hero, "random_target_attack_chance")?
    };
    let mut targets = Vec::new();
    // Both the skill eligibility scan and the chosen skill's target scan
    // call 5aa8c0. It draws Battle for each qualified Monster even at zero.
    for target in row.targets.iter().filter(|target| target.side_matches) {
        match target.raw_predicate.known() {
            Some(true) => {
                if target.target.side == Side::Monsters {
                    let roll = state.rng.draw("Battle", "RandomCommand Monster target gate (5aaaed)", Call::Uniform)?
                        .parse::<f32>()?;
                    if chance > roll || skill.target.random {
                        let monster = state.actors.iter().find(|actor| actor.key == target.target)
                            .ok_or("RandomCommand Monster target absent")?;
                        let eligible = state.steam_qualification.as_ref()
                            .ok_or("无法预测: RandomCommand Monster random-target class evidence missing")?
                            .can_be_random_target(monster)?;
                        if !eligible {
                            continue;
                        }
                    }
                }
                targets.push(target.target);
            }
            Some(false) => {}
            None => return Err("无法预测: RandomCommand target eligibility is unknown".into()),
        }
    }
    Ok(targets)
}

fn random_move(
    state: &mut BattleState,
    game: &GameData,
    actor: &crate::battle_state::Actor,
    matrix: &crate::legal_actions::QualificationMatrix,
    durations: &mut Vec<crate::turns::DurationChange>,
    automatic: &mut Vec<crate::monster_combat::Turn>,
) -> Result<(), String> {
    let movement = matrix.skills.iter().find(|row| row.skill == "move")
        .ok_or("无法预测: RandomCommand movement qualification absent")?;
    let mut targets = Vec::new();
    let mut ranks = Vec::new();
    for other in state.actors.iter().filter(|other| other.key.side == Side::Heroes) {
        let target = movement.targets.iter().find(|row| row.target == other.key)
            .ok_or("random move target qualification absent")?;
        match target.raw_predicate.known() {
            Some(true) => {
                targets.push(other.key);
                ranks.push(other.formation_mask);
            }
            Some(false) => (),
            None => return Err("无法预测: RandomCommand movement target eligibility".into()),
        }
    }
    let (destination, target, target_weights) = if targets.is_empty() {
        // With neither a combat skill nor a legal move, the native selector
        // returns no skill and passes the turn with the configured stress.
        (actor.formation_mask.trailing_zeros(), actor.key, Vec::new())
    } else {
        let Value::Uint32(mode) = state.properties.value(
            &actor.document, &format!("{}/current_mode_id", actor.actor_path),
        )? else { return Err("random move Hero mode type".into()); };
        let document = game.hero_document(&actor.class)?;
        let move_skill = document.records_keyed("combat_move_skill").next().ok_or("native move definition absent")?;
        let move_launch = dd_data::combat::text(move_skill, "launch")?.bytes()
            .fold(0u32, |mask, rank| mask | 1 << (rank - b'1'));
        let weights = state.steam_qualification.as_ref().ok_or("native random move data absent")?
            .random_move_weights(actor, *mode, matrix, &ranks, move_launch)?;
        // Native counts usable skills at each destination, even without a live target.
        let roll = state.rng.draw("Rules", "RandomCommand movement destination", Call::Uniform)?.parse::<f32>()?;
        let index = weighted_index(roll, &weights);
        (ranks[index].trailing_zeros(), targets[index], targets.into_iter().zip(weights).collect())
    };
    let order = (state.context.round, state.context.cursor);
    let (gesture, changes) = crate::live_decision011::settle_move_or_pass(state, game, destination)?;
    durations.extend(changes.iter().cloned());
    automatic.push(crate::monster_combat::Turn {
        route_order: order, fallen: Vec::new(), death_stop: None,
        results: crate::monster_combat::Results {
            choice: crate::monster_ai::Choice {
                actor: actor.key, skill: gesture.into(), target,
                additional_targets: Vec::new(), skill_weights: Vec::new(), skill_desires_skipped: true,
                target_weights, complete_decision: true,
            },
            targets: Vec::new(), complete_decision: true, does_damage: false,
        },
        ripostes: Vec::new(), healing: Vec::new(), effects: Vec::new(), durations: changes,
    });
    Ok(())
}

fn change_pos(
    state: &mut BattleState,
    game: &GameData,
    hero: &crate::battle_state::Actor,
    selected: &TurnAct,
    native_ids: &BTreeMap<String, u32>,
) -> Result<(), String> {
    let amount = (selected.data.number_value as f32).round();
    if !amount.is_finite() || !(-3.0..=3.0).contains(&amount)
        || hero.definition.size != 1 || hero.formation_mask.count_ones() != 1
        || hero.hero_skill_rank_override != Some(0)
    {
        return Err("无法预测: ChangePos outside ordinary Hero movement".into());
    }
    let previous = state.input_context.last_combat_actout
        .filter(|n| *n < 15)
        .ok_or("无法预测: ChangePos previous act-out missing or invalid")?;
    let mut disabled = false;
    for enemy in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none()) {
        let doc = game.monster_document_ref(&enemy.class)?;
        for modifier in doc.records_keyed("battle_modifier") {
            disabled |= modifier.param("disabled_act_out_combat_start_turn_types")
                .is_some_and(|p| p.values.iter().any(|v| v.text == "change_pos"));
        }
    }
    let limit = selected.raid_limit.unwrap_or(0);
    let raid_limit_reached = limit != 0
        && actout_count(state, native_ids, "change_pos")? >= limit;
    // The failed Steam 28385 gates clear the previous ID at 4a6b91.
    if previous == 2 || disabled || raid_limit_reached {
        state.input_context.last_combat_actout = Some(0);
        return Ok(());
    }
    let from = hero.formation_mask.trailing_zeros() as usize;
    let last = state.party.heroes.len().checked_sub(1).ok_or("ChangePos empty party")?;
    if from > last {
        return Err("无法预测: ChangePos Hero outside party ranks".into());
    }
    // 4a5c58 rounds the authored displacement. A zero displacement only
    // draws from Rules when the hero is between the two formation edges.
    let displacement = if amount != 0.0 {
        amount as isize
    } else if from == 0 {
        1
    } else if from == last {
        -1
    } else {
        let roll = state.rng.draw("Rules", "ChangePos direction (28385:4a5d8e)", Call::Uniform)?
            .parse::<f32>()?;
        if roll < 0.5 { -1 } else { 1 }
    };
    let to = from.saturating_add_signed(displacement).min(last);
    if to != from {
        crate::movement::hero_to_rank(state, hero.key, to)?;
        increment_actout(state, native_ids, "change_pos")?;
    }
    // A clamped move still records the selected ID, but skips the callback
    // and counter increment (4a5cf1 -> 4a6b64).
    state.input_context.last_combat_actout = Some(2);
    Ok(())
}

const RAID: &str = "persist.raid.json";
const ACTOUT_COUNTS: &str = "/base_root/combat_start_turn_act_out_counts";

fn actout_slot(
    counts: &crate::memory_state::Node,
    native_ids: &BTreeMap<String, u32>,
    name: &str,
) -> Result<(usize, Option<u32>), String> {
    let target = native_ids[name];
    let rows = counts.children()?;
    let mut slot = (rows.len(), None);
    let mut previous = None;
    for (index, row) in rows.iter().enumerate() {
        let id = *native_ids.get(&row.name).ok_or("无法预测: unknown saved act-out counter ID")?;
        let Value::Uint32(count) = row.value()? else {
            return Err("无法预测: act-out counter type".into());
        };
        if previous.is_some_and(|last| last >= id) {
            return Err("无法预测: native act-out counter order".into());
        }
        previous = Some(id);
        if id >= target && slot.0 == rows.len() {
            slot = (index, (id == target).then_some(*count));
        }
    }
    Ok(slot)
}

fn actout_count(state: &BattleState, native_ids: &BTreeMap<String, u32>, name: &str) -> Result<u32, String> {
    let counts = state.properties.subtree(RAID, ACTOUT_COUNTS)?;
    Ok(actout_slot(&counts, native_ids, name)?.1.unwrap_or(0))
}

fn increment_actout(state: &mut BattleState, native_ids: &BTreeMap<String, u32>, name: &str) -> Result<(), String> {
    let mut counts = state.properties.subtree(RAID, ACTOUT_COUNTS)?;
    let (index, count) = actout_slot(&counts, native_ids, name)?;
    let rows = counts.children_mut()?;
    if let Some(count) = count {
        rows[index].set(Value::Uint32(count.wrapping_add(1)))?;
    } else {
        rows.insert(index, crate::memory_state::Node::primitive(name, Value::Uint32(1)));
    }
    state.properties.replace_subtree(RAID, ACTOUT_COUNTS, counts)
}

/// Steam type 8 shares the normal repeat and encounter gates. An existing
/// mark skips the effect callback and records type 8 without counting it.
fn mark_self(
    state: &mut BattleState,
    game: &GameData,
    hero: &crate::battle_state::Actor,
    selected: &TurnAct,
    native_ids: &BTreeMap<String, u32>,
) -> Result<(), String> {
    let steam = state.steam_qualification.is_some() && state.route_loot.is_some();
    if selected.id != TurnKind::MarkSelf
        || !steam && selected.raid_limit.is_some_and(|limit| limit != 0)
        || selected.data.number_value != 0.0
        || selected.data.string_value != "Mark Self"
    {
        return Err("无法预测: MarkSelf effect data not aligned".into());
    }
    if steam {
        if !actout_available(state, game, selected, native_ids, "mark_self")? {
            return Ok(());
        }
    } else {
        match state.input_context.last_combat_actout {
            Some(n) if n < 15 && n != 8 => {}
            _ => return Err("无法预测: MarkSelf previous act-out missing/repeated/invalid".into()),
        }
    }
    // 47c980 scans actual Buff stat IDs without evaluating mark strength.
    let group = state
        .properties
        .subtree(&hero.document, &format!("{}/buff_group", hero.actor_path))?;
    let buffs = group.children()?.iter();
    let runtime = state.live_runtime_buffs.get(&hero.key).into_iter().flatten();
    for row in buffs.chain(runtime) {
        if row.at("stat_type")?.value()? == &Value::Uint32(1) {
            if steam {
                // 4a58a2 jumps past counter increment and effect execution.
                state.input_context.last_combat_actout = Some(native_ids["mark_self"]);
                return Ok(());
            }
            return Err("无法预测: already-marked MarkSelf callback branch not aligned".into());
        }
    }
    for enemy in state.actors.iter().filter(|a| !steam && a.key.side == Side::Monsters) {
        let doc = game.monster_document_ref(&enemy.class)?;
        let modifiers = doc.records_keyed("battle_modifier").collect::<Vec<_>>();
        if modifiers.len() > 1
            || modifiers.iter().any(|r| {
                r.param("disabled_act_out_combat_start_turn_types")
                    .is_some_and(|p| p.values.iter().any(|v| v.text == "mark_self"))
            })
        {
            return Err("无法预测: enemy-disabled/ambiguous MarkSelf context".into());
        }
    }
    if !steam {
        crate::combat_stats::Resolver::new(game)?.require_unmodified_self_mark(state, hero)?;
    }
    increment_actout(state, native_ids, "mark_self")?;
    state.input_context.last_combat_actout = Some(8);
    let roll = state
        .rng
        .draw(
            "Rules",
            "Mark Self callback: cached effect roll (5edaae)",
            Call::Uniform,
        )?
        .parse::<f32>()?;
    crate::effects::self_mark_without_skill(
        state,
        game,
        hero.key,
        &selected.data.string_value,
        roll,
    )?;
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/seed",
        Value::Int32(state.rng.state("Battle")? as i32),
    )?;
    Ok(())
}

fn self_relief(
    state: &mut BattleState,
    game: &GameData,
    hero: &crate::battle_state::Actor,
    selected: &TurnAct,
    native_ids: &BTreeMap<String, u32>,
) -> Result<(), String> {
    if selected.data.number_value != 0.0 || selected.data.string_value.is_empty()
        || state.steam_qualification.is_none() && selected.data.string_value != "HealStressVirtued"
    {
        return Err("无法预测: StressHealSelf effect data not aligned".into());
    }
    for enemy in state.actors.iter().filter(|a| a.key.side == Side::Monsters && a.hero.is_none()) {
        let doc = game.monster_document_ref(&enemy.class)?;
        let modifiers = doc.records_keyed("battle_modifier").collect::<Vec<_>>();
        if modifiers.len() > 1 {
            return Err("无法预测: ambiguous StressHealSelf enemy battle modifiers".into());
        }
        if modifiers.iter().any(|r| {
            r.param("disabled_act_out_combat_start_turn_types")
                .is_some_and(|p| p.values.iter().any(|v| v.text == "stress_heal_self"))
        }) {
            return Err("无法预测: enemy-disabled StressHealSelf not aligned".into());
        }
    }
    if state.steam_qualification.is_some() {
        increment_actout(state, native_ids, "stress_heal_self")?;
    } else {
        let path = "/base_root/combat_start_turn_act_out_counts/stress_heal_self";
        let count = match state.properties.value("persist.raid.json", path) {
            Ok(Value::Uint32(n)) => n
                .checked_add(1)
                .ok_or("无法预测: StressHealSelf raid count overflow")?,
            _ => return Err("无法预测: StressHealSelf raid counter insertion/type not aligned".into()),
        };
        state
            .properties
            .set("persist.raid.json", path, Value::Uint32(count))?;
    }
    state.input_context.last_combat_actout = Some(9);
    let roll = state
        .rng
        .draw(
            "Rules",
            "HealStressVirtued self callback: cached effect roll (5edaae)",
            Call::Uniform,
        )?
        .parse::<f32>()?;
    crate::effects::self_stress_heal_without_skill(
        state,
        game,
        hero.key,
        &selected.data.string_value,
        roll,
    )?;
    //590326 reads the supplied stream; update its saved view without an
    //invented GetSeed message after the independent trait gate.
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/seed",
        Value::Int32(state.rng.state("Battle")? as i32),
    )?;
    Ok(())
}

#[test]
#[ignore = "requires a saved Steam battle and game rules"]
fn steam_change_pos_records_move_and_respects_native_gates() {
    let witness = std::path::PathBuf::from(std::env::var_os("DD_STEAM_MOVEMENT_WITNESS").unwrap());
    let game_root = std::path::PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
    let read = |name| std::fs::read(witness.join(name)).unwrap();
    let capture = crate::steam_battle::Importer::new(game_root).load(
        1, 1, &witness.join("profile"), &read("decision.i2"),
        &read("decision.h2"), &read("decision.json"),
    ).unwrap();
    let data = library(&capture.game).unwrap();
    let selected = data.traits["paranoid"].as_ref().unwrap().iter()
        .find(|row| row.id == TurnKind::ChangePos).unwrap();
    assert_eq!(selected.data.number_value, 1.0);
    let mut state = capture.state;
    let lineup = state.party.heroes.clone();
    assert!(lineup.len() >= 2);
    let mut expected = lineup.clone();
    expected.swap(0, 1);
    let first = state.actors.iter().find(|actor| actor.key.side == Side::Heroes
        && actor.key.guid == lineup[0]).unwrap().clone();
    state.input_context.last_combat_actout = Some(0);
    let count = actout_count(&state, &data.native_ids, "change_pos").unwrap();
    let rng_before = state.rng.snapshot();
    change_pos(&mut state, &capture.game, &first, selected, &data.native_ids).unwrap();
    assert_eq!(state.party.heroes, expected);
    assert_eq!(state.rng.snapshot(), rng_before);
    assert_eq!(state.input_context.last_combat_actout, Some(2));
    assert_eq!(actout_count(&state, &data.native_ids, "change_pos").unwrap(), count + 1);
    let last = state.actors.iter().find(|actor| actor.key.side == Side::Heroes
        && actor.key.guid == *expected.last().unwrap()).unwrap().clone();
    change_pos(&mut state, &capture.game, &last, selected, &data.native_ids).unwrap();
    assert_eq!(state.input_context.last_combat_actout, Some(0));
    change_pos(&mut state, &capture.game, &last, selected, &data.native_ids).unwrap();
    assert_eq!(state.input_context.last_combat_actout, Some(2));
    assert_eq!(state.party.heroes, expected);
    assert_eq!(state.rng.snapshot(), rng_before);
    assert_eq!(actout_count(&state, &data.native_ids, "change_pos").unwrap(), count + 1);
}

#[cfg(test)]
mod native_self_relief_tests {
    use super::*;
    use crate::{
        action::{SkillAction, SkillSelection, execute_skill_components},
        battle_state::ActorKey,
        capture004::Capture,
        differential::{compare_states, compare_trace},
        memory_state::Body,
        native_actout::{Prediction, compare_endpoint},
        native_dson::Document,
        preview006,
    };
    use std::{fs, path::PathBuf};

    #[test]
    #[ignore = "requires original42 and read-only development trait data"]
    fn empty_affliction_comments_do_not_enable_positive_unknown_or_conflicting_traits() {
        let root = PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root.join("t4-continuous-200-v1/attempts/0046");
        let capture = Capture::load(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let actor = capture
            .state
            .actors
            .iter()
            .find(|a| {
                a.key
                    == ActorKey {
                        side: Side::Heroes,
                        guid: 1,
                    }
            })
            .unwrap();
        let before = capture
            .state
            .properties
            .coverage()
            .keys()
            .map(|name| (name.clone(), capture.state.properties.export(name).unwrap()))
            .collect::<Vec<_>>();
        let streams = capture.state.rng.snapshot();
        let violations = dd_data::execution004::violations();
        require_empty_attack_reactions(&capture.state, &capture.game).unwrap();
        // Known permanent modifiers do not enable positive attack comments.
        for (affliction, virtue, reason) in [
            ("abusive", "", "positive post-skill comment"),
            ("unrecorded-trait", "", "affliction table absent"),
            ("depressed", "stalwart", "conflicting post-skill traits"),
        ] {
            let mut unknown = capture.state.clone();
            for (field, value) in [
                ("affliction_type_id", affliction),
                ("virtue_type_id", virtue),
            ] {
                unknown
                    .properties
                    .set(
                        &actor.document,
                        &format!("{}/{field}", actor.path),
                        Value::String(value.into()),
                    )
                    .unwrap();
            }
            let expected = unknown
                .properties
                .coverage()
                .keys()
                .map(|name| (name.clone(), unknown.properties.export(name).unwrap()))
                .collect::<Vec<_>>();
            assert!(
                require_empty_attack_reactions(&unknown, &capture.game)
                    .unwrap_err()
                    .contains(reason)
            );
            let stat_result = crate::combat_stats::Resolver::new(&capture.game)
                .unwrap()
                .initiative_speed(&unknown, actor);
            if affliction == "abusive" {
                assert!(stat_result.is_ok(), "abusive permanent modifiers: {stat_result:?}");
            } else {
                assert!(stat_result.unwrap_err().contains(if virtue.is_empty() {
                    "permanent Buffs for this affliction"
                } else {
                    "conflicting permanent trait Buffs"
                }));
            }
            assert_eq!(unknown.rng.snapshot(), streams);
            for (name, raw) in expected {
                assert_eq!(unknown.properties.export(&name).unwrap(), raw);
            }
        }
        assert_eq!(capture.state.rng.snapshot(), streams);
        for (name, raw) in before {
            assert_eq!(capture.state.properties.export(&name).unwrap(), raw);
        }
        assert_eq!(dd_data::execution004::violations(), violations);
    }

    #[test]
    #[ignore = "requires complete original T4/41 and inactive-desktop capture artifacts"]
    fn original41_stalwart_self_relief_has_no_invented_skill_or_missing_gate() {
        let root = PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root.join("t4-continuous-200-v1/attempts/0045");
        let capture = Capture::load(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let action = SkillAction {
            performer: ActorKey {
                side: Side::Heroes,
                guid: 22,
            },
            skill: "wyrd_reconstruction".into(),
            targets: vec![ActorKey {
                side: Side::Heroes,
                guid: 2,
            }],
            selection: SkillSelection::SelectSkill,
        };
        assert_eq!(capture.state.input_context.last_combat_actout, Some(0));
        let path = "/base_root/combat_start_turn_act_out_counts/stress_heal_self";
        assert_eq!(
            capture
                .state
                .properties
                .value("persist.raid.json", path)
                .unwrap(),
            &Value::Uint32(2)
        );
        let before = capture
            .state
            .properties
            .coverage()
            .keys()
            .map(|n| (n.clone(), capture.state.properties.export(n).unwrap()))
            .collect::<Vec<_>>();
        let streams = capture.state.rng.snapshot();
        let violations = dd_data::execution004::violations();
        let result = execute_skill_components(&capture.state, &capture.game, &action);
        assert!(result.complete_decision, "{:?}", result.reason);
        assert_eq!(result.rng_message_count, 10);
        assert!(result.rng[7].semantic.contains("48ea08"));
        assert!(result.rng[8].semantic.contains("5edaae"));
        assert!(result.rng[9].semantic.contains("4ab041"));
        assert_eq!(
            result.partial_state.input_context.last_combat_actout,
            Some(9)
        );
        assert_eq!(
            result
                .partial_state
                .properties
                .value("persist.raid.json", path)
                .unwrap(),
            &Value::Uint32(3)
        );
        let hero = result.partial_state.current_actor().unwrap().clone();
        assert_eq!(hero.key.guid, 569);
        let stress = format!("{}/m_Stress", hero.path);
        assert_eq!(
            result
                .partial_state
                .properties
                .float(&hero.document, &stress)
                .unwrap(),
            capture
                .state
                .properties
                .float(&hero.document, &stress)
                .unwrap()
                - 15.0
        );
        let mut input = capture.state.clone();
        input
            .rng
            .set_recording(dd_rng_exact::trace::Recording::Search);
        let fast = execute_skill_components(&input, &capture.game, &action);
        assert!(fast.complete_decision, "{:?}", fast.reason);
        assert!(fast.rng.is_empty());
        assert_eq!(fast.rng_message_count, result.rng_message_count);
        assert_eq!(
            fast.partial_state.rng.snapshot(),
            result.partial_state.rng.snapshot()
        );
        for (name, raw) in &before {
            assert_eq!(capture.state.properties.export(name).unwrap(), *raw);
            assert_eq!(
                fast.partial_state.properties.export(name).unwrap(),
                result.partial_state.properties.export(name).unwrap()
            );
        }
        let preview =
            preview006::decision(&capture, SkillSelection::SelectSkill, &"a".repeat(64)).unwrap();
        let row = preview
            .operations
            .iter()
            .find(|r| r.skill == "wyrd_reconstruction" && r.target.is_some_and(|t| t.guid == 2))
            .unwrap();
        assert_eq!(row.status, "ready");
        assert_eq!(row.forecast.as_ref().unwrap().rng_messages, 10);
        assert_eq!(
            row.forecast.as_ref().unwrap().end_streams,
            result.partial_state.rng.snapshot()
        );

        // Every boundary remains unavailable, rather than guessing a prior
        // actout, absent raid counter or the modifier context of any skill.
        for previous in [None, Some(9)] {
            let mut unknown = capture.state.clone();
            unknown.input_context.last_combat_actout = previous;
            let stopped = execute_skill_components(&unknown, &capture.game, &action);
            assert!(!stopped.complete_decision);
            assert_eq!(stopped.rng_message_count, 8);
            assert!(stopped.reason.unwrap().contains("StressHealSelf"));
        }
        let mut absent = capture.state.clone();
        let parent = "/base_root/combat_start_turn_act_out_counts";
        let mut counter = absent
            .properties
            .subtree("persist.raid.json", parent)
            .unwrap();
        counter
            .children_mut()
            .unwrap()
            .retain(|n| n.name != "stress_heal_self");
        absent
            .properties
            .replace_subtree("persist.raid.json", parent, counter)
            .unwrap();
        let stopped = execute_skill_components(&absent, &capture.game, &action);
        assert!(!stopped.complete_decision);
        assert_eq!(stopped.rng_message_count, 8);
        assert!(stopped.reason.unwrap().contains("counter insertion"));

        let donor = capture
            .state
            .actors
            .iter()
            .find_map(|a| {
                let parent = format!("{}/buff_group", a.actor_path);
                let name = capture
                    .state
                    .properties
                    .children(&a.document, &parent)
                    .ok()?
                    .into_iter()
                    .next()?;
                capture
                    .state
                    .properties
                    .subtree(&a.document, &format!("{parent}/{name}"))
                    .ok()
            })
            .expect(
                "original fixture must have a typed Buff row for the synthetic modifier control",
            );
        let mut modifier = capture.state.clone();
        let parent = format!("{}/buff_group", hero.actor_path);
        let mut group = modifier
            .properties
            .subtree(&hero.document, &parent)
            .unwrap();
        let mut row = donor;
        row.name = "4294967294".into();
        for child in row.children_mut().unwrap() {
            let replacement = match child.name.as_str() {
                "stat_type" => Some(Value::Uint32(10)), // original registered stress_heal_percent
                "stat_sub_type" | "ruledata_string" | "id" => Some(Value::String(String::new())),
                "amount" => Some(Value::Float32 {
                    bits: 0.25f32.to_bits(),
                    value: 0.25,
                }),
                "duration" => Some(Value::Int32(99)),
                "duration_type" => Some(Value::String("after_turn".into())),
                "source" => Some(Value::Uint32(1)),
                "rule" => Some(Value::Uint32(0)),
                "is_false_rule" => Some(Value::Bool(false)),
                _ => None,
            };
            if let Some(value) = replacement {
                child.body = Body::Primitive(value);
            }
        }
        assert!(!group.children().unwrap().iter().any(|n| n.name == row.name));
        group.children_mut().unwrap().push(row);
        modifier
            .properties
            .replace_subtree(&hero.document, &parent, group)
            .unwrap();
        let stopped = execute_skill_components(&modifier, &capture.game, &action);
        assert!(!stopped.complete_decision);
        assert_eq!(stopped.rng_message_count, 10);
        assert!(stopped.reason.unwrap().contains("without incoming Skill"));
        assert_eq!(capture.state.rng.snapshot(), streams);
        assert_eq!(dd_data::execution004::violations(), violations);

        // Only the independent judge now opens original logs/endpoints.
        let expected = fs::read_to_string(source.join("native-rng.log"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>();
        assert!(compare_trace(&expected, &result.rng).equal);
        let after = fs::read(source.join("native/real-state-after-95960.dson")).unwrap();
        let state = compare_states(
            &Document::parse(&after).unwrap(),
            &Document::parse(
                &result
                    .partial_state
                    .properties
                    .export("battle-heroes")
                    .unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(state.equal, "{state:?}");
        assert_eq!(
            (state.actual_fields, state.compared_primitive_fields),
            (780, 657)
        );
        let endpoint = serde_json::from_slice(
            &fs::read(source.join("native/real-decision-95960.json")).unwrap(),
        )
        .unwrap();
        let prediction = Prediction::from_state(
            capture.native_actout.as_ref().unwrap(),
            &result.partial_state,
        );
        assert_eq!(
            compare_endpoint(&prediction, &endpoint, &after, 10).unwrap()["equal"],
            true
        );
        let next = root
            .parent()
            .unwrap()
            .join("task006/live-preview-v2/panel-v8/generation-18-probe-5");
        let next = Capture::load_prepared(
            &next,
            &next.join("persist.upgrades.json"),
            capture.game.clone(),
        )
        .unwrap();
        assert_eq!(
            next.state.rng.snapshot(),
            result.partial_state.rng.snapshot()
        );
        assert_eq!(
            next.state
                .properties
                .value("persist.raid.json", path)
                .unwrap(),
            result
                .partial_state
                .properties
                .value("persist.raid.json", path)
                .unwrap()
        );
        assert!(
            compare_states(
                &Document::parse(&next.state.properties.export("battle-heroes").unwrap()).unwrap(),
                &Document::parse(&after).unwrap()
            )
            .unwrap()
            .equal
        );
    }
}

#[cfg(test)]
mod native_mark_self_controls {
    use super::*;
    use crate::{capture004::Capture, memory_state::Node, skill_buffs::stat_buff_node};
    use dd_rng_exact::trace::Recording;
    use std::path::PathBuf;

    fn stat_id(name: &str) -> u32 {
        let data: serde_json::Value =
            serde_json::from_str(include_str!("../schema/combat-enums-28063.json")).unwrap();
        data["enums"]["stat_type"]["values"]
            .as_array()
            .unwrap()
            .iter()
            .position(|v| v["name"] == name)
            .unwrap() as u32
    }
    #[test]
    #[ignore = "requires original46 and read-only development data"]
    fn mark_self_zero_hp_no_skill_counter_insert_wrap_and_missing_input_guards() {
        let root = PathBuf::from(std::env::var("DD004_TASK004_ROOT").unwrap());
        let source = root.join("t4-continuous-200-v1/attempts/0051");
        let capture = Capture::load(
            &source.join("native"),
            &source.join("profile-reference/persist.upgrades.json"),
            &dd_data::game_dir(),
        )
        .unwrap();
        let hero = capture
            .state
            .actors
            .iter()
            .find(|a| a.key.side == Side::Heroes && a.key.guid == 1)
            .unwrap()
            .clone();
        assert_eq!(capture.state.hp(hero.key).unwrap(), 0.0);
        let library = library(&capture.game).unwrap();
        let selected = library.traits["depressed"]
            .as_ref()
            .unwrap()
            .iter()
            .find(|r| r.id == TurnKind::MarkSelf)
            .unwrap()
            .clone();
        let mut before = capture.state.clone();
        before.context.phase = 23;
        before.context.cursor = before
            .queue
            .iter()
            .position(|q| q.actor == Some(hero.key))
            .unwrap() as u32;
        assert_eq!(before.input_context.last_combat_actout, Some(0));
        let counter = "/base_root/combat_start_turn_act_out_counts";
        let path = format!("{counter}/mark_self");
        let violations = dd_data::execution004::violations();
        let mut state = before.clone();
        let mut fast = before.clone();
        fast.rng.set_recording(Recording::Search);
        for current in [&mut state, &mut fast] {
            let _kernel = dd_data::execution004::enter();
            mark_self(
                current,
                &capture.game,
                &hero,
                &selected,
                &library.native_ids,
            )
            .unwrap();
        }
        assert_eq!(state.rng.message_count(), 2);
        assert_eq!(fast.rng.message_count(), 2);
        assert_eq!(state.rng.snapshot(), fast.rng.snapshot());
        assert_eq!(state.input_context, fast.input_context);
        assert_eq!(state.input_context.last_combat_actout, Some(8));
        assert_eq!(
            state.properties.value("persist.raid.json", &path).unwrap(),
            &Value::Uint32(1)
        );
        assert_eq!(
            state
                .properties
                .children("persist.raid.json", counter)
                .unwrap(),
            ["mark_self", "stress_heal_self"]
        );
        for name in before.properties.coverage().keys() {
            assert!(
                state.properties.export(name) == fast.properties.export(name),
                "recorders {name}"
            );
        }
        //Native map operator[] inserts a missing8 with zero, then uses u32+1.
        //An explicit existing zero must have exactly the same typed result.
        for initial in [0, u32::MAX] {
            let mut existing = before.clone();
            let mut counts = existing
                .properties
                .subtree("persist.raid.json", counter)
                .unwrap();
            counts
                .children_mut()
                .unwrap()
                .insert(0, Node::primitive("mark_self", Value::Uint32(initial)));
            existing
                .properties
                .replace_subtree("persist.raid.json", counter, counts)
                .unwrap();
            mark_self(
                &mut existing,
                &capture.game,
                &hero,
                &selected,
                &library.native_ids,
            )
            .unwrap();
            assert_eq!(
                existing
                    .properties
                    .value("persist.raid.json", &path)
                    .unwrap(),
                &Value::Uint32(initial.wrapping_add(1))
            );
            if initial == 0 {
                for name in state.properties.coverage().keys() {
                    assert_eq!(
                        existing.properties.export_values(name).unwrap(),
                        state.properties.export_values(name).unwrap(),
                        "existing zero {name}"
                    );
                }
                assert_eq!(existing.rng.snapshot(), state.rng.snapshot());
            }
        }
        for variant in 0..12 {
            let mut invalid = before.clone();
            let mut choice = selected.clone();
            match variant {
                0 => invalid.input_context.last_combat_actout = None,
                1 => invalid.input_context.last_combat_actout = Some(8),
                2 => invalid.input_context.last_combat_actout = Some(15),
                3 => {
                    let _ = crate::buffs::append_rows(
                        &mut invalid,
                        &hero,
                        vec![stat_buff_node(1, "", 0.0, 2, 1, 0, "")],
                    )
                    .unwrap();
                }
                4 => {
                    let mut raid = invalid
                        .properties
                        .subtree("persist.raid.json", "/base_root")
                        .unwrap();
                    raid.children_mut()
                        .unwrap()
                        .retain(|n| n.name != "combat_start_turn_act_out_counts");
                    invalid
                        .properties
                        .replace_subtree("persist.raid.json", "/base_root", raid)
                        .unwrap();
                }
                5..=7 => {
                    let mut counts = invalid
                        .properties
                        .subtree("persist.raid.json", counter)
                        .unwrap();
                    match variant {
                        5 => counts
                            .children_mut()
                            .unwrap()
                            .push(Node::primitive("unknown_actout", Value::Uint32(1))),
                        6 => {
                            counts.children_mut().unwrap()[0] =
                                Node::primitive("stress_heal_self", Value::Int32(3))
                        }
                        _ => counts
                            .children_mut()
                            .unwrap()
                            .push(Node::primitive("nothing", Value::Uint32(0))),
                    }
                    invalid
                        .properties
                        .replace_subtree("persist.raid.json", counter, counts)
                        .unwrap();
                }
                8 => choice.data.string_value = "unknown-effect".into(),
                9 => choice.raid_limit = Some(1),
                10..=11 => {
                    let stat = if variant == 10 {
                        "tag_blocked"
                    } else {
                        "buff_duration_percent"
                    };
                    let _ = crate::buffs::append_rows(
                        &mut invalid,
                        &hero,
                        vec![stat_buff_node(stat_id(stat), "", 1.0, 2, 1, 0, "")],
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
            let snapshot = invalid.clone();
            {
                let _kernel = dd_data::execution004::enter();
                assert!(
                    mark_self(
                        &mut invalid,
                        &capture.game,
                        &hero,
                        &choice,
                        &library.native_ids
                    )
                    .unwrap_err()
                    .contains("无法预测"),
                    "guard{variant}"
                );
            }
            assert_eq!(invalid.rng.message_count(), 0, "guard{variant}");
            assert_eq!(
                invalid.input_context, snapshot.input_context,
                "guard{variant}"
            );
            for name in snapshot.properties.coverage().keys() {
                assert!(
                    invalid.properties.export(name) == snapshot.properties.export(name),
                    "guard{variant} {name}"
                );
            }
        }
        assert_eq!(dd_data::execution004::violations(), violations);
    }
}

#[test]
#[ignore = "requires a saved Steam battle and installed game rules"]
fn steam_actout_movement_deathblow_and_burn() {
    use crate::battle_state::BattleState;
    use dd_rng_exact::{INVERSE_MULTIPLIER, MODULUS, trace::TracedStreams};

    let point = std::path::PathBuf::from(std::env::var_os("DD_STEAM_ACTOUT_WITNESS").unwrap());
    let game_dir = std::path::PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
    let read = |name| std::fs::read(point.join(name)).unwrap();
    let capture = crate::steam_battle::Importer::new(game_dir).load(
        1, 1, &point.join("profile"), &read("decision.i2"),
        &read("decision.h2"), &read("decision.json"),
    ).unwrap();
    let game = &capture.game;
    let mut initial = capture.state;
    initial.route_loot = Some(false);
    let hero = initial.current_actor().unwrap().clone();
    let with_rng = |state: &mut BattleState, stream: &str, roll_state: u32| {
        let mut seeds = state.rng.snapshot();
        let before = u64::from(roll_state) * u64::from(INVERSE_MULTIPLIER) % u64::from(MODULUS);
        seeds.insert(stream.into(), before as u32);
        state.rng = TracedStreams::from_states(seeds).unwrap();
    };

    let mut movement = initial.clone();
    with_rng(&mut movement, "Rules", 1);
    let matrix = crate::route_qualification::for_route_state(&movement, game).unwrap();
    let mut automatic = Vec::new();
    random_move(&mut movement, game, &hero, &matrix, &mut Vec::new(), &mut automatic).unwrap();
    assert_eq!(movement.rng.state("Rules").unwrap(), 1);
    assert_ne!(movement.party.heroes, initial.party.heroes);
    assert_eq!(automatic[0].results.choice.skill, "move");

    let data = library(game).unwrap();
    let consumable = data.traits["color_madness"].as_ref().unwrap().iter()
        .find(|row| row.id == TurnKind::ConsumeItem).unwrap();
    let mut empty_bag = initial.clone();
    std::sync::Arc::make_mut(&mut empty_bag.party).slots = Default::default();
    empty_bag.input_context.last_combat_actout = Some(0);
    let seeds = empty_bag.rng.snapshot();
    let consumes = actout_count(&empty_bag, &data.native_ids, "consume_item").unwrap();
    consume_item(&mut empty_bag, game, consumable, &data.native_ids).unwrap();
    assert_eq!(empty_bag.rng.snapshot(), seeds);
    assert_eq!(empty_bag.input_context.last_combat_actout, Some(14));
    assert_eq!(actout_count(&empty_bag, &data.native_ids, "consume_item").unwrap(), consumes);

    // Two identical stacks remain distinct candidates in physical slot order.
    let mut bandages = empty_bag.clone();
    let inventory = "/base_root/party/inventory/items";
    let rows = (0..2).map(|i| {
        crate::memory_state::Node::object(&i.to_string(), vec![
            crate::memory_state::Node::primitive("id", Value::String("bandage".into())),
            crate::memory_state::Node::primitive("type", Value::String("supply".into())),
            crate::memory_state::Node::primitive("amount", Value::Int32(2)),
        ])
    }).collect();
    bandages.properties.replace_subtree(RAID, inventory, crate::memory_state::Node::object("items", rows)).unwrap();
    std::sync::Arc::make_mut(&mut bandages.party).slots = [1, 4].into_iter().enumerate()
        .map(|(saved_index, index)| crate::native_party::Slot {
            index, original_amount: 2,
            item: Some(crate::native_party::Item {
                id: "bandage".into(), item_type: "supply".into(), amount: 2,
                original_saved_index: saved_index, fields: BTreeMap::new(),
            }),
        }).collect();
    bandages.input_context.last_combat_actout = Some(0);
    consume_item(&mut bandages, game, consumable, &data.native_ids).unwrap();
    assert_eq!(bandages.rng.snapshot(), seeds);
    assert_eq!(actout_count(&bandages, &data.native_ids, "consume_item").unwrap(), consumes);

    bandages.input_context.last_combat_actout = Some(0);
    let enemy = bandages.actors.iter().find(|actor| actor.key.side == Side::Monsters).unwrap().clone();
    crate::buffs::bleed(&mut bandages, &enemy, &hero, 2.0, 3).unwrap();
    with_rng(&mut bandages, "Battle", 1_750_000_000);
    with_rng(&mut bandages, "Rules", 1);
    consume_item(&mut bandages, game, consumable, &data.native_ids).unwrap();
    assert_eq!(bandages.rng.state("Battle").unwrap(), 1_750_000_000);
    assert_eq!(bandages.rng.state("Rules").unwrap(), 1);
    assert_eq!(bandages.input_context.last_combat_actout, Some(14));
    assert_eq!(actout_count(&bandages, &data.native_ids, "consume_item").unwrap(), consumes + 1);
    assert_eq!(bandages.party.slots.iter().map(|slot| slot.item.as_ref().unwrap().amount)
        .collect::<Vec<_>>(), [2, 1]);
    assert_eq!(crate::route_search::supplies::forced_supply_eligible(&bandages, game, "bandage").unwrap(), Some(false));

    let mut torch = bandages;
    torch.input_context.last_combat_actout = Some(0);
    torch.input_context.plain_torch = Some((true, 25.0f32.to_bits()));
    torch.input_context.tracked_supply_buffs.insert(hero.key, BTreeMap::new());
    let slot = &mut std::sync::Arc::make_mut(&mut torch.party).slots_mut()[0];
    let item = slot.item.as_mut().unwrap();
    item.id = "torch".into();
    let path = format!("{inventory}/{}/id", item.original_saved_index);
    torch.properties.set(RAID, &path, Value::String(item.id.clone())).unwrap();
    crate::support_effect::set_torchlight(&mut torch, 88.0).unwrap();
    with_rng(&mut torch, "Battle", 1_750_000_000);
    let rules = torch.rng.state("Rules").unwrap();
    consume_item(&mut torch, game, consumable, &data.native_ids).unwrap();
    assert_eq!(torch.context.torch_bits, 100.0f32.to_bits());
    assert_eq!(torch.rng.state("Battle").unwrap(), 1_750_000_000);
    assert_eq!(torch.rng.state("Rules").unwrap(), rules);
    assert_eq!(torch.party.slots[0].item.as_ref().unwrap().amount, 1);
    assert_eq!(crate::route_search::supplies::forced_supply_eligible(&torch, game, "torch").unwrap(), Some(false));

    let mut bloodlight = torch.clone();
    bloodlight.input_context.plain_torch = None;
    bloodlight.input_context.bloodlight_torch = Some(false);
    bloodlight.input_context.last_combat_actout = Some(0);
    let party = bloodlight.actors.iter().filter(|ally| ally.key.side == Side::Heroes).cloned().collect::<Vec<_>>();
    for ally in &party {
        bloodlight.input_context.tracked_supply_buffs.insert(ally.key, BTreeMap::new());
    }
    let seeds = bloodlight.rng.snapshot();
    consume_item(&mut bloodlight, game, consumable, &data.native_ids).unwrap();
    assert_eq!(bloodlight.rng.snapshot(), seeds);
    assert_eq!(bloodlight.party.slots[0].item.as_ref().unwrap().amount, 1);
    bloodlight.input_context.bloodlight_torch = Some(true);
    bloodlight.input_context.last_combat_actout = Some(0);
    with_rng(&mut bloodlight, "Battle", 1_750_000_000);
    let rules = bloodlight.rng.state("Rules").unwrap();
    consume_item(&mut bloodlight, game, consumable, &data.native_ids).unwrap();
    assert_eq!(bloodlight.context.torch_bits, torch.context.torch_bits);
    assert_eq!(bloodlight.rng.state("Rules").unwrap(), rules);
    assert_eq!(bloodlight.rng.state("Battle").unwrap(), 1_750_000_000);
    assert!(bloodlight.party.slots[0].item.is_none());
    for ally in party {
        let key = dd_data::dson013::hash("torch");
        let tracked = &bloodlight.input_context.tracked_supply_buffs[&ally.key][&key];
        assert_eq!(tracked.len(), 1);
        let path = format!("{}/buff_group/{}", ally.actor_path, tracked[0]);
        let buff = bloodlight.properties.subtree(&ally.document, &path).unwrap();
        assert_eq!(buff.at("id").unwrap().value().unwrap(), &Value::String("courtyard_torch_acc_buff".into()));
        assert_eq!(buff.at("duration_type").unwrap().value().unwrap(), &Value::String("combat_end".into()));
        assert_eq!(buff.at("source").unwrap().value().unwrap(), &Value::Uint32(15));
    }

    let mut dust = torch;
    let slot = &mut std::sync::Arc::make_mut(&mut dust.party).slots_mut()[0];
    let item = slot.item.as_mut().unwrap();
    item.id = "spice".into();
    item.amount = 5;
    slot.original_amount = 5;
    let path = format!("{inventory}/{}", item.original_saved_index);
    dust.properties.set(RAID, &format!("{path}/id"), Value::String("spice".into())).unwrap();
    dust.properties.set(RAID, &format!("{path}/amount"), Value::Int32(5)).unwrap();
    dust.input_context.shard_dust_uses.insert(hero.key, 0);
    for used in 0..4 {
        let name = ["spice_0", "spice_1", "spice_2"][usize::min(used, 2)];
        let effect = game.effect_source(name).unwrap();
        let pressure_path = format!("{}/m_Stress", hero.path);
        dust.properties.set(&hero.document, &pressure_path, Value::Float32 { bits: 0, value: 0.0 }).unwrap();
        let raw = crate::native_number::darkest(dd_data::combat::text(effect, "stress").unwrap()).unwrap();
        let pressure = crate::combat_stats::Resolver::new(game).unwrap()
            .contextless_stress_amount(&dust, &hero, &hero, raw).unwrap();
        let mut actor = dust.properties.subtree(&hero.document, &hero.actor_path).unwrap();
        actor.children_mut().unwrap().push(crate::memory_state::Node::object("battle_limited_combat_skill_uses",
            vec![crate::memory_state::Node::primitive("1", Value::Uint32(1))]));
        dust.properties.replace_subtree(&hero.document, &hero.actor_path, actor).unwrap();
        dust.input_context.last_combat_actout = Some(0);
        with_rng(&mut dust, "Battle", 1_750_000_000);
        with_rng(&mut dust, "Rules", 1);
        consume_item(&mut dust, game, consumable, &data.native_ids).unwrap();
        assert_eq!(dust.rng.state("Battle").unwrap(), 1_750_000_000);
        assert_eq!(dust.rng.state("Rules").unwrap(), 1);
        assert_eq!(dust.input_context.shard_dust_uses[&hero.key], (used + 1) as u32);
        assert_eq!(dust.party.slots[0].item.as_ref().unwrap().amount, 4 - used as i32);
        assert_eq!(dust.properties.float(&hero.document, &pressure_path).unwrap(), pressure);
        assert!(dust.properties.subtree(&hero.document,
            &format!("{}/battle_limited_combat_skill_uses", hero.actor_path)).is_err());
    }

    let ignore = data.traits["selfish"].as_ref().unwrap().iter()
        .find(|row| row.id == TurnKind::IgnoreCommand).unwrap();
    let mut ignored = initial.clone();
    ignored.input_context.last_combat_actout = Some(0);
    let seeds = ignored.rng.snapshot();
    assert!(bark_or_ignore(&mut ignored, game, &hero, ignore, &data.native_ids).unwrap());
    assert_eq!(ignored.rng.snapshot(), seeds);
    assert_eq!(actout_count(&ignored, &data.native_ids, "ignore_command").unwrap(),
        actout_count(&initial, &data.native_ids, "ignore_command").unwrap() + 1);
    assert!(!bark_or_ignore(&mut ignored, game, &hero, ignore, &data.native_ids).unwrap());
    assert_eq!(ignored.input_context.last_combat_actout, Some(0));
    assert_eq!(ignored.rng.snapshot(), seeds);

    let friendly_attack = data.traits.values().filter_map(|rows| rows.as_ref().ok())
        .flatten().find(|row| row.id == TurnKind::AttackFriendly && row.data.number_value > 0.0
            && row.data.string_value.is_empty()).unwrap();
    let mut friendly = initial.clone();
    let ally = friendly.actors.iter().find(|actor| actor.key.side == Side::Heroes
        && actor.key != hero.key).unwrap().clone();
    let maximum = crate::combat_stats::Resolver::new(game).unwrap()
        .hp_reaction_maximum(&friendly, &ally).unwrap();
    friendly.properties.set(&ally.document, &format!("{}/current_hp", ally.actor_path),
        Value::Float32 { bits: maximum.to_bits(), value: f64::from(maximum) }).unwrap();
    with_rng(&mut friendly, "Rules", 1);
    let battle_seed = friendly.rng.state("Battle").unwrap();
    assert!(!attack_during_actout(&mut friendly, game, &hero, friendly_attack,
        (8, dd_data::dson013::hash("abusive")), &data.native_ids, "attack_friendly").unwrap());
    assert!(friendly.hp(ally.key).unwrap() < maximum);
    assert_eq!(friendly.hp(hero.key).unwrap(), initial.hp(hero.key).unwrap());
    assert_eq!(friendly.rng.state("Rules").unwrap(), 1);
    assert_eq!(friendly.rng.state("Battle").unwrap(), battle_seed);

    let flagellant = initial.actors.iter().find(|actor| actor.class == "flagellant").unwrap().clone();
    let mut berserk = initial.clone();
    if flagellant.formation_mask != 2 {
        crate::movement::hero_to_rank(&mut berserk, flagellant.key, 1).unwrap();
    }
    berserk.context.cursor = berserk.queue.iter().position(|slot| slot.actor == Some(flagellant.key)).unwrap() as u32;
    let berserk_actor = berserk.current_actor().unwrap().clone();
    berserk.context.phase = 23;
    berserk.input_context.last_combat_actout = Some(0);
    berserk.properties.set(&berserk_actor.document, &format!("{}/affliction_type_id", berserk_actor.path),
        Value::String("berserk".into())).unwrap();
    for ally in berserk.actors.iter().filter(|actor| actor.hero.is_some()) {
        let maximum = crate::combat_stats::Resolver::new(game).unwrap().hp_reaction_maximum(&berserk, ally).unwrap();
        berserk.properties.set(&ally.document, &format!("{}/current_hp", ally.actor_path),
            Value::Float32 { bits: maximum.to_bits(), value: f64::from(maximum) }).unwrap();
        berserk.properties.set(&ally.document, &format!("{}/m_Stress", ally.path),
            Value::Float32 { bits: 50.0f32.to_bits(), value: 50.0 }).unwrap();
    }
    for (id, midpoint) in [(0, 3.5), (1, 7.5), (2, 8.5), (4, 9.5), (6, 10.5), (7, 11.5)] {
        let roll = (f64::from(MODULUS) * midpoint / 12.0) as u32;
        let mut trial = berserk.clone();
        with_rng(&mut trial, "Battle", roll);
        with_rng(&mut trial, "Rules", 1);
        assert!(!before_input(&mut trial, game).unwrap(), "Berserk branch {id}");
        assert_eq!(trial.input_context.last_combat_actout, Some(id));
        if id != 0 {
            trial = berserk.clone();
            trial.input_context.last_combat_actout = Some(id);
            with_rng(&mut trial, "Battle", roll);
            let rules = trial.rng.state("Rules").unwrap();
            assert!(!before_input(&mut trial, game).unwrap(), "repeated Berserk branch {id}");
            assert_eq!(trial.input_context.last_combat_actout, Some(0));
            assert_eq!(trial.rng.state("Battle").unwrap(), roll);
            assert_eq!(trial.rng.state("Rules").unwrap(), rules);
        }
    }
    let self_attack = data.traits["berserk"].as_ref().unwrap().iter()
        .find(|row| row.id == TurnKind::AttackSelf && row.chance > 0.0).unwrap();
    let mut at_door = initial.clone();
    at_door.properties.set(&flagellant.document, &format!("{}/affliction_type_id", flagellant.path),
        Value::String("berserk".into())).unwrap();
    at_door.properties.set(&flagellant.document, &format!("{}/current_hp", flagellant.actor_path),
        Value::Float32 { bits: 0, value: 0.0 }).unwrap();
    at_door.properties.set(&flagellant.document, &format!("{}/visited_deaths_door", flagellant.path),
        Value::Bool(true)).unwrap();
    let mut recovery = at_door.clone();
    with_rng(&mut recovery, "Rules", 1);
    assert_eq!(crate::resolve::settle_stress_relief(&mut recovery, game, &flagellant, 0.0, "test").unwrap(), 0.0);
    assert_eq!(recovery.rng.state("Rules").unwrap(), 1);
    assert_eq!(recovery.properties.value(&flagellant.document, &format!("{}/affliction_type_id", flagellant.path)).unwrap(),
        &Value::String(String::new()));
    assert_eq!(recovery.properties.value(&flagellant.document, &format!("{}/affliction_severity", flagellant.path)).unwrap(),
        &Value::Int32(0));
    for (roll, survives) in [(1, false), (2_000_000_000, true)] {
        let mut trial = at_door.clone();
        with_rng(&mut trial, "Battle", roll);
        let lost_turn = attack_during_actout(&mut trial, game, &flagellant, self_attack,
            (8, dd_data::dson013::hash("berserk")), &data.native_ids, "attack_self").unwrap();
        assert_eq!(lost_turn, !survives);
        assert_eq!(trial.input_context.deathblow_checks, at_door.input_context.deathblow_checks + 1);
        assert_eq!(trial.party.heroes.contains(&flagellant.key.guid), survives);
        if survives {
            assert_eq!(crate::lifecycle::hero_deathblows_survived(&trial, flagellant.key).unwrap(), 1);
            assert_eq!(trial.hp(flagellant.key).unwrap(), 0.0);
            assert_eq!(trial.rng.state("Battle").unwrap(), roll);
        }
    }

    let mut horror = initial.clone();
    horror.context.phase = 17;
    let stress_path = format!("{}/m_Stress", hero.path);
    horror.properties.set(&hero.document, &stress_path, Value::Float32 { bits: 0, value: 0.0 }).unwrap();
    with_rng(&mut horror, "Rules", 1);
    apply_actout_effect(&mut horror, game, &hero, "Color Madness Horror").unwrap();
    assert_eq!(horror.rng.state("Rules").unwrap(), 1);
    assert_eq!(horror.properties.float(&hero.document, &stress_path).unwrap(), 0.0);
    let expected = crate::combat_stats::Resolver::new(game).unwrap()
        .contextless_received_stress(&horror, &hero, 5.0, 0.0).unwrap();
    crate::dots::before_turn(&mut horror, game).unwrap();
    assert_eq!(horror.properties.float(&hero.document, &stress_path).unwrap(), expected);

    let mut burn = initial;
    let start = burn.hp(hero.key).unwrap();
    apply_actout_effect(&mut burn, game, &hero, "RW Attack Friendly Burn").unwrap();
    assert_eq!(crate::buffs::burn_row(&burn, &hero).unwrap().unwrap().1, 4);
    assert_eq!(crate::dots::finish_burn_turn(&mut burn, game, &hero, &mut Vec::new()).unwrap(),
        crate::dots::BurnOutcome::Continue);
    assert_eq!(burn.hp(hero.key).unwrap(), start - 4.0);
    assert_eq!(crate::buffs::burn_row(&burn, &hero).unwrap().unwrap().1, 2);
    burn.properties.set(&hero.document, &format!("{}/current_hp", hero.actor_path),
        Value::Float32 { bits: 0, value: 0.0 }).unwrap();
    burn.properties.set(&hero.document, &format!("{}/visited_deaths_door", hero.path), Value::Bool(true)).unwrap();
    with_rng(&mut burn, "Battle", 1);
    assert_eq!(crate::dots::finish_burn_turn(&mut burn, game, &hero, &mut Vec::new()).unwrap(),
        crate::dots::BurnOutcome::CarrierDied);
    assert!(!burn.party.heroes.contains(&hero.key.guid));
    let burning_allies = burn.actors.iter().filter(|actor| actor.key.side == Side::Heroes)
        .filter(|actor| crate::buffs::burn_row(&burn, actor).unwrap().is_some()).count();
    assert_eq!(burning_allies, 1);
}

#[test]
#[ignore = "requires a saved Steam battle and installed game rules"]
fn steam_virtues_settle_start_turns_and_preserve_rng_order() {
    use dd_rng_exact::{INVERSE_MULTIPLIER, MODULUS, trace::TracedStreams};
    let point = std::path::PathBuf::from(std::env::var_os("DD_STEAM_ACTOUT_WITNESS").unwrap());
    let game = std::path::PathBuf::from(std::env::var_os("DD_STEAM_GAME").unwrap());
    let read = |name| std::fs::read(point.join(name)).unwrap();
    let capture = crate::steam_battle::Importer::new(game).load(
        1, 1, &point.join("profile"), &read("decision.i2"),
        &read("decision.h2"), &read("decision.json"),
    ).unwrap();
    let game = &capture.game;
    let hero = capture.state.current_actor().unwrap().clone();
    let allies: Vec<_> = capture.state.actors.iter().filter(|other| {
        other.key.side == Side::Heroes && other.key != hero.key
    }).cloned().collect();
    assert_eq!(allies.len(), 3);
    let float = |n: f32| Value::Float32 { bits: n.to_bits(), value: f64::from(n) };
    let stress = |state: &BattleState, actor: &crate::battle_state::Actor| {
        state.properties.float(&actor.document, &format!("{}/m_Stress", actor.path)).unwrap()
    };
    let buffs = |state: &BattleState, actor: &crate::battle_state::Actor| {
        state.properties.children(&actor.document, &format!("{}/buff_group", actor.actor_path)).unwrap().len()
    };
    for (id, marker, streams) in [
        ("stalwart", 9, vec!["Battle", "Rules", "Battle"]),
        ("courageous", 10, vec!["Battle", "Rules", "Rules", "Rules"]),
        ("focused", 11, vec!["Battle", "Rules", "Rules"]),
        ("powerful", 12, vec!["Battle", "Rules", "Rules", "Rules"]),
        ("vigorous", 13, vec!["Battle", "Battle"]),
    ] {
        let mut initial = capture.state.clone();
        initial.context.phase = 23;
        initial.route_loot = Some(false);
        initial.input_context.last_combat_actout = Some(0);
        initial.properties.set(&hero.document, &format!("{}/virtue_type_id", hero.path), Value::String(id.into())).unwrap();
        for other in std::iter::once(&hero).chain(&allies) {
            initial.properties.set(&other.document, &format!("{}/m_Stress", other.path), float(35.0)).unwrap();
        }
        initial.properties.set(&hero.document, &format!("{}/current_hp", hero.actor_path), float(10.0)).unwrap();
        let mut seeds = initial.rng.snapshot();
        seeds.insert("Battle".into(), (2_000_000_000_u64 * u64::from(INVERSE_MULTIPLIER) % u64::from(MODULUS)) as u32);
        initial.rng = TracedStreams::from_states(seeds).unwrap();

        let trace = |state: &BattleState| state.rng.records().iter()
            .map(|record| record.stream.to_string()).collect::<Vec<_>>();
        let mut selected = initial.clone();
        assert!(!before_input(&mut selected, game).unwrap(), "{id}");
        assert_eq!(selected.input_context.last_combat_actout, Some(marker), "{id}");
        assert_eq!(trace(&selected), streams, "{id}");
        match id {
            "stalwart" => assert_eq!(stress(&selected, &hero), 20.0),
            "courageous" => {
                assert_eq!(stress(&selected, &hero), 35.0);
                assert!(allies.iter().all(|ally| stress(&selected, ally) == 31.0));
            }
            "focused" | "powerful" => {
                let changed = allies.iter().filter(|ally| {
                    buffs(&selected, ally) - buffs(&initial, ally) == 2
                }).count();
                assert_eq!(changed, if id == "focused" { 1 } else { 3 });
                assert_eq!(buffs(&selected, &hero), buffs(&initial, &hero));
            }
            "vigorous" => {
                let max = crate::combat_stats::Resolver::new(game).unwrap().hp_reaction_maximum(&initial, &hero).unwrap();
                assert_eq!(selected.hp(hero.key).unwrap(), 10.0 + (max * 0.1).ceil());
            }
            _ => unreachable!(),
        }
        let mut repeated = initial.clone();
        repeated.input_context.last_combat_actout = Some(marker);
        assert!(!before_input(&mut repeated, game).unwrap());
        assert_eq!(repeated.input_context.last_combat_actout, Some(0));
        assert_eq!(trace(&repeated), ["Battle"]);
        if id == "courageous" {
            let first = &allies[0];
            let second = &allies[1];
            let mut mixed = initial.clone();
            mixed.properties.set(&first.document, &format!("{}/affliction_type_id", first.path),
                Value::String("depressed".into())).unwrap();
            mixed.properties.set(&first.document, &format!("{}/m_Stress", first.path), float(3.0)).unwrap();
            mixed.properties.set(&second.document, &format!("{}/virtue_type_id", second.path),
                Value::String("stalwart".into())).unwrap();
            assert!(!before_input(&mut mixed, game).unwrap());
            assert_eq!(trace(&mixed), ["Battle", "Rules", "Rules", "Rules", "Battle", "Rules", "Battle"]);
            assert_eq!(stress(&mixed, first), 0.0);
            assert_eq!(mixed.properties.value(&first.document, &format!("{}/affliction_type_id", first.path)).unwrap(),
                &Value::String(String::new()));
        }
    }
}
