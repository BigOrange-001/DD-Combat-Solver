//! Original post-action save and physical queue advancement. This component
//! stops before the next actor's start-turn processing; it is not a complete
//! decision until DOT, stun, traits and actor hooks have also executed.
use crate::{
    battle_state::{ActorKey, BattleState},
    native_schema::Value,
};
use dd_rng_exact::trace::Call;
use serde::Serialize;
#[derive(Debug, Clone, Serialize)]
pub struct DurationChange {
    pub actor: ActorKey,
    pub buff: String,
    pub before: i32,
    pub after: i32,
}
fn uint(state: &BattleState, doc: &str, path: &str) -> Result<u32, String> {
    match state.properties.value(doc, path)? {
        Value::Uint32(n) => Ok(*n),
        _ => Err(format!("无法预测: expected native uint {path}")),
    }
}
/// Original754bc0 applies the event to the actor's own Buffs excluding
/// sources13/25, then all source13 Buffs whose guarded_guid is this actor.
pub fn durations(
    state: &mut BattleState,
    turn_actor: ActorKey,
    event: &str,
) -> Result<Vec<DurationChange>, String> {
    duration_event(state, turn_actor, event, false)
}

pub(crate) fn zero_initiative_durations(
    state: &mut BattleState,
    actor: ActorKey,
    event: &str,
) -> Result<Vec<DurationChange>, String> {
    duration_event(state, actor, event, true)
}

fn duration_event(
    state: &mut BattleState,
    turn_actor: ActorKey,
    event: &str,
    own_only: bool,
) -> Result<Vec<DurationChange>, String> {
    if !["before_turn", "after_turn", "after_round"].contains(&event) {
        return Err("无法预测: unimplemented native duration event".into());
    }
    let mut next = None;
    let mut refreshes = Vec::new();
    let mut changes = vec![];
    for actor in state.actors.iter() {
        if own_only && actor.key != turn_actor {
            continue;
        }
        let source = state.properties.buff_group(actor)?;
        let group = source.children()?;
        let stealthed = state.input_context.stop_at_settlement && group.iter().any(|buff| {
            buff.at("stat_type").and_then(|node| node.value()) == Ok(&Value::Uint32(43))
                && matches!(buff.at("amount").and_then(|node| node.value()), Ok(Value::Float32 { value, .. }) if *value > 0.0)
        });
        let mut edits = Vec::new();
        for (index, buff) in group.iter().enumerate() {
            // The parent subtree has already passed the serialized-view check.
            // Use the regular property reader on malformed fields for its full diagnostic.
            let buff_uint = |field| match buff.field(field) {
                Some(Value::Uint32(n)) => Ok(*n),
                _ => uint(state, &actor.document, &format!("{}/buff_group/{}/{field}", actor.actor_path, buff.name)),
            };
            let source = buff_uint("source")?;
            let eligible = event == "after_round" || own_only || (actor.key == turn_actor && source != 13 && source != 25)
                || (source == 13 && buff_uint("guarded_guid")? == turn_actor.guid);
            if !eligible || !matches!(buff.at("duration_type")?.value()?, Value::String(s) if s == event) {
                continue;
            }
            if buff.at("remove_if_not_active")?.value()? != &Value::Bool(false)
                && !(state.steam_qualification.is_some() && crate::conditional_buffs::stealth_gated(buff)?)
                && !crate::hp_reaction011::cobra_stealth_crit(state, actor, buff)?
                && !(source == 1 && (
                    (state.input_context.stop_at_settlement || state.steam_qualification.is_some() && state.route_loot.is_some())
                        && buff.at("rule")?.value()? == &Value::Uint32(4)
                    || stealthed && buff.at("rule")?.value()? == &Value::Uint32(35)
                        && buff.at("id")?.value()? == &Value::String("stealthed_crit_chance_buff".into())))
            {
                return Err(format!("无法预测: conditional Buff removal for {} {:?} {:?}",
                    actor.class, buff.at("id")?.value()?, buff.at("rule")?.value()?));
            }
            let duration = match buff.at("duration")?.value()? {
                Value::Int32(n) => *n,
                _ => return Err("invalid native duration type".into()),
            };
            if duration > 0 {
                edits.push((index, duration - 1));
                changes.push(DurationChange {
                    actor: actor.key,
                    buff: buff.name.clone(),
                    before: duration,
                    after: duration - 1,
                });
            } else if duration == 0 {
                return Err("无法预测: pre-existing zero-duration Buff removal not aligned".into());
            }
        }
        if !edits.is_empty() {
            let group_path = format!("{}/buff_group", actor.actor_path);
            let mut group = source.clone();
            if state.steam_qualification.is_some() && edits.iter().any(|(_, duration)| *duration == 0) {
                refreshes.push((actor.clone(), crate::conditional_buffs::prior_stealth(state, actor)?));
            }
            let rows = group.children_mut()?;
            for (index, remaining) in edits.into_iter().rev() {
                if remaining == 0 {
                    rows.remove(index);
                } else {
                    rows[index].at_mut("duration")?.set(Value::Int32(remaining))?;
                }
            }
            next.get_or_insert_with(|| state.properties.clone())
                .replace_subtree(&actor.document, &group_path, group)?;
        }
    }
    if let Some(next) = next { state.properties = next; }
    for (actor, prior_stealth) in refreshes {
        // 47ac60 refreshes when a duration event actually removes rows.
        crate::conditional_buffs::refresh(state, &actor, prior_stealth)?;
    }
    Ok(changes)
}
pub(crate) fn saved_cursor(state: &BattleState) -> u32 {
    let mut saved = state.context.cursor;
    for _ in 0..2 {
        for (index, slot) in state.queue.iter().enumerate() {
            if slot.actor.is_none() && saved != 0 && index <= saved as usize {
                saved -= 1;
            }
        }
    }
    saved
}
///592e70's count map is keyed by native actor GUID.590700/5907b3
/// serialize positive counts only, in map order; zero entries stay hidden.
pub(crate) fn stun_counter(
    state: &mut BattleState,
    key: ActorKey,
    increment: bool,
) -> Result<(), String> {
    use crate::native_tree::Node;
    let side = if key.side == crate::battle_state::Side::Heroes {
        "hero"
    } else {
        "monster"
    };
    let path = format!("/base_root/battle/consecutive_{side}_stun_counts");
    let mut group = state.properties.subtree("battle-heroes", &path)?;
    let id = key.guid.to_string();
    let rows = group.children_mut()?;
    if let Some(index) = rows.iter().position(|row| row.name == id) {
        let before = match rows[index].at("count")?.value()? {
            Value::Uint32(n) => *n,
            _ => return Err("invalid consecutive stun count".into()),
        };
        if increment {
            rows[index].at_mut("count")?.set(Value::Uint32(
                before
                    .checked_add(1)
                    .ok_or("consecutive stun count overflow")?,
            ))?;
        } else {
            rows.remove(index);
        }
    } else if increment {
        //592f97 initializes a newly inserted map entry to zero, before
        //4ab19a increments it. This is a native constructor, not a guess.
        rows.push(Node::object(
            &id,
            vec![Node::primitive("count", Value::Uint32(1))],
        ));
        for row in rows.iter() {
            row.name
                .parse::<u32>()
                .map_err(|_| "invalid original stun map key")?;
        }
        rows.sort_by_key(|row| row.name.parse::<u32>().unwrap());
    } else {
        return Ok(());
    }
    state
        .properties
        .replace_subtree("battle-heroes", &path, group)
}
///4ab132 uses max(old timer, effect.stun), and increments the consecutive
/// count only if the actor was not already stunned. Empty onset Buff lists
/// consume no RNG; the guard-cancellation path remains explicitly bounded.
pub(crate) fn apply_ordinary_stun(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
    target: &crate::battle_state::Actor,
) -> Result<(), String> {
    let rules = game.overlay.json("shared/rules.json")?;
    if rules["stun_onset_buffs"]
        .as_array()
        .is_none_or(|v| !v.is_empty())
    {
        return Err("无法预测: nonempty stun onset Buff list not aligned".into());
    }
    if state.input_context.stop_at_settlement || crate::guarding::steam_guard_rules(state) {
        // Stunning the provider cancels the links that actor supplied.
        crate::guarding::clear(state, target.key, Some(target.key.guid))?;
    } else { for other in state
        .actors
        .iter()
        .filter(|a| a.key.side == target.key.side)
    {
        for id in state
            .properties
            .children(&other.document, &format!("{}/buff_group", other.actor_path))?
        {
            if state.properties.value(
                &other.document,
                &format!("{}/buff_group/{id}/stat_type", other.actor_path),
            )? == &Value::Uint32(27)
            {
                return Err("无法预测: stun guard cancellation not aligned".into());
            }
        }
    } }
    let path = format!("{}/stunned", target.actor_path);
    let before = state.properties.float(&target.document, &path)?;
    if before <= 0.0 {
        stun_counter(state, target.key, true)?;
    }
    let after = before.max(1.0);
    if state.steam_qualification.is_some() {
        crate::daze::clear(state, target)?;
    }
    state.properties.set(
        &target.document,
        &path,
        Value::Float32 {
            bits: after.to_bits(),
            value: f64::from(after),
        },
    )
}
/// Native phase22,7478a5..747a22: a positive stun timer consumes this
/// turn without747af7's performing_turn increment. Recovery597760 copies
/// library Buffs directly with source12, once per consecutive-stun count.
pub fn skip_stunned(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
) -> Result<Option<Vec<DurationChange>>, String> {
    let actor = state.current_actor()?.clone();
    if state.context.phase != 22 {
        return Err("无法预测: stun scheduling outside original phase22".into());
    }
    let path = format!("{}/stunned", actor.actor_path);
    let before = state.properties.float(&actor.document, &path)?;
    if before <= 0.0 {
        return Ok(None);
    }
    let rules = game.overlay.json("shared/rules.json")?;
    if rules["stun_ends_turn"] != true
        || state.steam_qualification.is_none() && game
            .effects
            .records
            .iter()
            .any(|r| r.param("daze").is_some())
    {
        return Err("无法预测: nonordinary stun continuation/Daze scheduling".into());
    }
    let after = before - 1.0;
    let mut rows = vec![];
    if after <= 0.0 {
        let side = if actor.key.side == crate::battle_state::Side::Heroes {
            "hero"
        } else {
            "monster"
        };
        let count = uint(
            state,
            "battle-heroes",
            &format!(
                "/base_root/battle/consecutive_{side}_stun_counts/{}/count",
                actor.key.guid
            ),
        )
        .map_err(|e| {
            format!("无法预测: stunned actor lacks a captured consecutive stun counter: {e}")
        })?;
        let copies = match rules["stun_recovery_buff_consecutive_applies"].as_bool() {
            Some(true) => count,
            Some(false) => 1,
            None => return Err("无法预测: original stun recovery repetition flag".into()),
        };
        for id in rules["stun_recovery_buffs"]
            .as_array()
            .ok_or("无法预测: original stun recovery list absent")?
        {
            let id = id.as_str().ok_or("invalid stun recovery Buff ID")?;
            let b = game
                .buffs
                .get(id)
                .and_then(|b| b.as_object())
                .ok_or("无法预测: original stun recovery Buff absent/ambiguous")?;
            let allowed = [
                "id",
                "stat_type",
                "stat_sub_type",
                "amount",
                "duration",
                "remove_if_not_active",
                "rule_type",
                "is_false_rule",
                "rule_data",
            ];
            if b.keys().any(|k| !allowed.contains(&k.as_str()))
                || b["stat_type"] != "resistance"
                || b["stat_sub_type"] != "stun"
                || b["remove_if_not_active"] != false
                || b["is_false_rule"] != false
                || b["rule_type"] != "always"
                || b["rule_data"] != serde_json::json!({"float":0,"string":""})
            {
                return Err("无法预测: stun recovery Buff operation/condition not aligned".into());
            }
            let amount = b["amount"].as_f64().ok_or("stun recovery amount absent")? as f32;
            let duration = b["duration"]
                .as_i64()
                .filter(|n| *n > 0 && *n <= i32::MAX as i64)
                .ok_or("stun recovery duration outside aligned bounds")?
                as i32;
            if !amount.is_finite() {
                return Err("nonfinite stun recovery amount".into());
            }
            let mut row =
                crate::skill_buffs::stat_buff_node(11, "stun", amount, duration, 12, 0, "");
            row.at_mut("id")?.set(Value::String(id.into()))?;
            for _ in 0..copies {
                rows.push(row.clone());
            }
        }
    }
    state.properties.set(
        &actor.document,
        &path,
        Value::Float32 {
            bits: after.to_bits(),
            value: f64::from(after),
        },
    )?;
    crate::buffs::append_rows(state, &actor, rows)?;
    state.context.phase = 34;
    // The ordinary phase34..45 tail still fires after_turn and its save;
    // it never goes through the unstunned performing_turn increment.
    finish_with_targets(state, game, actor.key, &[actor.key], &mut Vec::new()).map(Some)
}
pub fn finish_healing(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
) -> Result<Vec<DurationChange>, String> {
    let key = state.current_actor()?.key;
    finish_actor(state, game, key)
}
/// The skill performer can differ from the actor at the current physical
/// slot after a Steam summon reorders the queue.
pub fn finish_actor(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
    key: ActorKey,
) -> Result<Vec<DurationChange>, String> {
    finish_with_targets(state, game, key, &[], &mut Vec::new())
}

pub(crate) fn finish_with_targets(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
    key: ActorKey,
    targets: &[ActorKey],
    healing: &mut Vec<crate::healing::HealResult>,
) -> Result<Vec<DurationChange>, String> {
    if !state.input_context.pending_reflection.is_empty() {
        return Err("无法预测: pending reflection missed the native after-turn phase".into());
    }
    if state.context.phase == 0 {
        return Ok(Vec::new());
    }
    if state.steam_qualification.is_some() && state.route_loot.is_some()
        && crate::lifecycle::has_fallen_heroes(state)?
    {
        crate::lifecycle::settle_steam_hero_deaths(state, game, None)?;
        if state.context.phase == 0 {
            return Ok(Vec::new());
        }
    }
    let actor = state.actors.iter().find(|a| a.key == key).cloned();
    let monster_bonus = key.side == crate::battle_state::Side::Monsters
        && (state.input_context.boss_rules() || actor.as_ref()
            .is_some_and(|actor| crate::initiative::supports_corpse_bonus(state, actor) || crate::initiative::registered_bonus_slot(state, actor)));
    if state.queue[state.context.cursor as usize].is_bonus != 0 && !monster_bonus
    {
        return Err("无法预测: bonus-turn completion not aligned".into());
    }
    let steam = state.steam_qualification.is_some();
    if steam {
        // Native phase 37 (captor upkeep) and phase 38 (release and
        // companion recovery) drain before the phase 39 burn callback.
        crate::captor011::upkeep(state, game)?;
        if state.context.phase == 0 {
            return Ok(Vec::new());
        }
        crate::captor011::settle_companions(state, game)?;
    }
    // Phase 39 (76a63b) reads the physical slot after skill resolution.
    let acting = if steam { state.queue[state.context.cursor as usize].actor } else { Some(key) };
    let actor = state.actors.iter().find(|a| Some(a.key) == acting).cloned();
    if let Some(actor) = &actor {
        // 76a686 skips burn damage on a bonus initiative.
        use crate::dots::BurnOutcome;
        let burn = if state.queue[state.context.cursor as usize].is_bonus == 0 {
            crate::dots::finish_burn_turn(state, game, actor, healing)?
        } else { BurnOutcome::Continue };
        if burn == BurnOutcome::BattleEnded { return Ok(Vec::new()); }
        if burn == BurnOutcome::Continue
            && let Some(current) = state.actors.iter()
                .find(|current| current.key == actor.key && current.class == actor.class).cloned()
        {
            let targets = if current.key == key { targets } else { &[] };
            crate::effects::turn::end(state, game, &current, targets, healing)?;
        }
    }
    if state.context.phase == 0 {
        return Ok(Vec::new());
    }
    crate::shared_health::finish_deferred(state, game)?;
    if state.context.phase == 0 {
        return Ok(Vec::new());
    }
    // ActorDot stage effects can kill additional monsters after the skill's
    // death scan. Settle them before the queue is read for turn expiry.
    if steam && !state.input_context.monster_effect_deaths.is_empty() {
        let mut dead = Vec::new();
        crate::monster_life::append_effect_deaths(state, game, &mut dead)?;
        if !dead.is_empty() {
            if crate::victory::try_finish(state, game, &dead)? {
                return Ok(Vec::new());
            }
            crate::lifecycle::clear_corpses(state, game, &dead)?;
        }
    }
    if steam && state.route_loot.is_some() && crate::lifecycle::has_fallen_heroes(state)? {
        // After the release, burn and ActorDot callbacks, the native battle death
        // scan includes returned captives and resolves any ordinary deaths.
        crate::lifecycle::settle_steam_hero_deaths(state, game, None)?;
        if state.context.phase == 0 {
            return Ok(Vec::new());
        }
    } else if !steam && state.input_context.boss_rules() {
        crate::captor011::upkeep(state, game)?;
    }
    let slot = &state.queue[state.context.cursor as usize];
    let changes = if steam {
        // Phase 43 (76ab2e) rereads the physical slot and skips bonus or
        // empty slots. A tail summon can move a different actor here.
        match slot.actor.filter(|_| slot.is_bonus == 0) {
            Some(actor) => durations(state, actor, "after_turn")?,
            None => Vec::new(),
        }
    } else if (monster_bonus || state.input_context.boss_rules())
        && (slot.is_bonus != 0 || slot.actor.is_none()) {
        Vec::new()
    } else {
        durations(state, key, "after_turn")?
    };
    if state.input_context.boss_rules() || state.steam_qualification.is_some() {
        crate::initiative::post_turn_bonus(state, game)?;
    }
    if state.queue[state.context.cursor as usize].actor.is_some() {
        crate::buffs::refresh_monster_auras(state)?;
    }
    // Native phase45 calls5ef400. Its Battle serializer5902a0 clears the
    // before-turn marker and queries Battle's seed at590326, even though
    // observing the seed does not advance the stream. This is a save event,
    // not a draw appended to make an expected trace match.
    state.context.phase = 45;
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/before_turn_save",
        Value::Bool(false),
    )?;
    let seed = state
        .rng
        .draw(
            "Battle",
            "post-turn native save (74a4be/590326)",
            Call::GetSeed,
        )?
        .parse::<i32>()
        .map_err(|e| e.to_string())?;
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/seed",
        Value::Int32(seed),
    )?;
    state.context.phase = 47;
    // Native phase 17 clears the target-status trees before the next decision.
    state.input_context.friendly_target_refusals.clear();
    if crate::farm_wave::boss_search_defeated(state) {
        return Ok(changes);
    }
    if state.input_context.stop_at_settlement {
        // UpdateBattleState sets phase 17 before calling NextInitiative.
        state.context.phase = 17;
        state.context.original_saved_cursor = saved_cursor(state);
        state.properties.set(
            "battle-heroes",
            "/base_root/battle/currentturn",
            Value::Uint32(state.context.original_saved_cursor),
        )?;
        return Ok(changes);
    }
    let mut rebuilt_round = false;
    // Original595410 advances the physical cursor, skipping nulls/corpses.
    loop {
        state.context.cursor = state
            .context
            .cursor
            .checked_add(1)
            .ok_or("native turn cursor overflow")?;
        let Some(slot) = state.queue.get(state.context.cursor as usize) else {
            crate::initiative::start_next_round(state, game)?;
            if state.context.phase == 0 {
                return Ok(changes);
            }
            rebuilt_round = true;
            break;
        };
        let Some(key) = slot.actor else {
            continue;
        };
        let actor = state
            .actors
            .iter()
            .find(|a| a.key == key)
            .ok_or("native queue actor absent")?;
        if actor.is_corpse() {
            continue;
        }
        let dead = if actor.hero.is_some() {
            crate::lifecycle::hero_is_dead(state, actor)?
        } else {
            state.hp(key)? <= 0.0 && !crate::monster_life::awaits_death_skill(state, actor)
        };
        if dead {
            return Err("无法预测: pending death in next queue slot".into());
        }
        break;
    }
    state.context.original_saved_cursor = saved_cursor(state);
    state.properties.set(
        "battle-heroes",
        "/base_root/battle/currentturn",
        Value::Uint32(state.context.original_saved_cursor),
    )?;
    state.context.phase = 17;
    let actor = state.current_actor()?.key;
    crate::trinket_events::track_round_targets(state, actor, &[]);
    // Original phase47 sets phase17, advances595410, then calls58c330
    // at74b5ed. This is the first retained-skill Buff refresh.
    // On a round boundary595410->58aca0 empties the queue. Therefore the
    //74b5ed refresh sees no actor and is a no-op. Phase9 builds the new queue
    // later; only its following phase17 refresh reconstructs that actor.
    if !rebuilt_round {
        crate::skill_buffs::refresh_retained(state, game)?;
    }
    Ok(changes)
}
/// Stop at phase29 before the player's new skill selection. Retained skill
/// Buff refresh is performed at its earlier58c330 transition sites.
pub(crate) fn plain_hero_input_mode(game:&dd_data::combat::GameData,class:&str,mode:u32)->Result<(),String>{
    if mode==0{return Ok(())}
    let doc=game.hero_document(class)?;
    let modes=doc.records_keyed("mode").filter(|r|dd_data::combat::text(r,"id").ok()
        .is_some_and(|id|dd_data::dson013::hash(id)==mode)).collect::<Vec<_>>();
    if modes.len()!=1{return Err("无法预测: absent/ambiguous Hero input mode".into())}
    // Original phase26 only applies positive mode stress. The initializer
    //474d65..474da0 clears optional hook data; a plain record has no
    // stress, skill, Buff or guard hook. Beast/other explicit hooks refuse.
    let row=modes[0];
    if row.params.iter().any(|p|!["id","is_raid_default"].contains(&p.name.as_str())){
        return Err("无法预测: Hero mode start-turn side effects not aligned".into());
    }
    if row.param("is_raid_default").is_some() && !matches!(dd_data::combat::text(row,"is_raid_default")?,"true"|"True"|"false"|"False"){
        return Err("无法预测: Hero mode default flag type".into());
    }
    Ok(())
}

pub fn ready_ordinary_hero(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
) -> Result<bool, String> {
    use crate::battle_state::Side;
    let actor = state.current_actor()?.clone();
    if state.context.phase != 22 || actor.key.side != Side::Heroes {
        return Err("无法预测: next actor readiness outside supported Hero phase".into());
    }
    if state
        .properties
        .float(&actor.document, &format!("{}/stunned", actor.actor_path))?
        != 0.0
    {
        return Err("无法预测: next actor stun processing not implemented".into());
    }
    if state.steam_qualification.is_none() && game
        .effects
        .records
        .iter()
        .any(|r| r.param("daze").is_some())
    {
        return Err("无法预测: loaded Daze mechanism needs an explicit runtime timer input".into());
    }
    let stress = state
        .properties
        .float(&actor.document, &format!("{}/m_Stress", actor.path))?;
    let mut existing_trait = false;
    for field in ["affliction_type_id", "virtue_type_id"] {
        match state
            .properties
            .value(&actor.document, &format!("{}/{field}", actor.path))?
        {
            Value::String(id) => existing_trait |= !id.is_empty(),
            _ => return Err("无法预测: next Hero trait field type".into()),
        }
    }
    //747af7 advances an already-afflicted Hero to the ordinary48e8d0
    //start-turn table as well. Original T4/37 has pressure121 and a saved
    //trait; it does not generate another resolve. Unresolved/high-heart-
    //attack and mode boundaries still refuse before consuming any RNG.
    if stress >= 100.0 && (!existing_trait || stress >= 200.0) {
        return Err("无法预测: next Hero resolve or mode hooks not implemented".into());
    }
    let mode_stress=crate::mode_effect::hero_input_stress(game,&actor.class,
        uint(state,&actor.document,&format!("{}/current_mode_id",actor.actor_path))?)?;
    // Steam routes settle phase26 pressure through the shared Hero boundary
    // (onset, existing trait, heart attack); other callers keep the bound.
    let steam_mode_pressure = state.steam_qualification.is_some() && state.route_loot.is_some();
    if mode_stress>0.0 && !steam_mode_pressure
        && (existing_trait || stress>=100.0 || state.hp(actor.key)?<=0.0) {
        return Err("无法预测: mode stress trait/resolve/death-door hook".into());
    }
    // Linux UpdateBattleState22/24 and Windows747af7/747be0 use the same
    // ordinary single-player counter/start-turn path in the intro tutorial.
    // GetIsTutorial belongs to earlier battle setup, already in this state's
    // queue. Do not reject a captured ordinary Hero turn by quest name alone.
    // Linux phase22 calls IncrementPerformingTurn959fe0, a single counter
    // increment; it does not clear per-battle skill uses at a Hero turn.
    // Preserve that map until the separately modeled battle-finish hook.
    // Native747af7 increments the counter once after the un-stunned path.
    let path = format!("{}/performing_turn", actor.actor_path);
    let counter = uint(state, &actor.document, &path)?
        .checked_add(1)
        .ok_or("native performing-turn overflow")?;
    state
        .properties
        .set(&actor.document, &path, Value::Uint32(counter))?;
    //747af7 precedes the phase23 weighted act-out query at747be0.
    state.context.phase = 23;
    if crate::trait_turns::before_input(state, game)? || state.context.phase == 0
        || state.queue[state.context.cursor as usize].actor.is_none()
    {
        if state.context.phase != 0 {
            state.context.phase = 34;
        }
        return Ok(true);
    }
    if mode_stress>0.0 {
        state.context.phase=26;
        let current = state.current_actor()?.clone();
        if current.key != actor.key {
            return Err("无法预测: phase26 mode actor changed".into());
        }
        let actor = current;
        let amount=crate::combat_stats::Resolver::new(game)?.contextless_mode_stress_amount(state,&actor,mode_stress)?;
        let path=format!("{}/m_Stress",actor.path);
        let before=state.properties.float(&actor.document,&path)?;let after=before+amount;
        if steam_mode_pressure {
            crate::resolve::add_contextless_pressure(state, game, &actor, amount)?;
            if crate::lifecycle::hero_is_dead(state, &actor)? {
                return Err("无法预测: phase26 mode stress heart-attack death not aligned".into());
            }
            let pending = crate::resolve::prepare_timeline(state, game)?;
            crate::resolve::finish_timeline_with(state, game, None, pending)?;
            state.context.phase = 29;
            return Ok(false);
        }
        if !after.is_finite() || after>=100.0 || amount<0.0 {
            return Err("无法预测: mode stress resolve/heart-attack transition".into());
        }
        state.properties.set(&actor.document,&path,Value::Float32{bits:after.to_bits(),value:f64::from(after)})?;
    }
    state.context.phase = 29;
    Ok(false)
}
/// Original747af7 increments ordinary Monster performing_turn before AI.
/// DOT/durations have already run; the AI component checks remaining
/// eligibility, control, cooldown and unsupported content before sampling.
pub fn ready_ordinary_monster(
    state: &mut BattleState,
    game: &dd_data::combat::GameData,
) -> Result<(), String> {
    let actor = state.current_actor()?.clone();
    if state.context.phase == 24 && (state.input_context.boss_rules()
        || crate::initiative::supports_corpse_bonus(state, &actor) || crate::initiative::registered_bonus_slot(state, &actor))
        && actor.key.side == crate::battle_state::Side::Monsters && actor.hero.is_none()
        && state.queue[state.context.cursor as usize].is_bonus == 1
    {
        // The phase-22 normal turn counter is bypassed on the bonus path.
        state.context.phase = 25;
        return Ok(());
    }
    if state.context.phase != 22 || actor.key.side != crate::battle_state::Side::Monsters {
        return Err("无法预测: Monster readiness outside original phase22".into());
    }
    if state.steam_qualification.is_none() && game
        .effects
        .records
        .iter()
        .any(|r| r.param("daze").is_some())
        || state
            .properties
            .float(&actor.document, &format!("{}/stunned", actor.actor_path))?
            != 0.0
        || state.steam_qualification.is_none() && !state
            .properties
            .children(&actor.document, &format!("{}/actor_dot", actor.actor_path))?
            .is_empty()
    {
        return Err("无法预测: Monster readiness daze/stun/DOT".into());
    }
    let path = format!("{}/performing_turn", actor.actor_path);
    let count = uint(state, &actor.document, &path)?
        .checked_add(1)
        .ok_or("Monster performing-turn overflow")?;
    state
        .properties
        .set(&actor.document, &path, Value::Uint32(count))?;
    state.context.phase = 25;
    if state.input_context.steam_boss_rules && actor.hero.is_some() {
        crate::controlled011::before_action(state, game)?;
    }
    Ok(())
}

pub(crate) fn resume_after_skill(
    state: &mut BattleState, game: &dd_data::combat::GameData, actor: ActorKey, skill: &dd_data::combat::Skill,
) -> Result<(), String> {
    crate::shared_health::finish_deferred(state, game)?;
    if state.context.phase == 0 { return Ok(()); }
    if state.steam_qualification.is_some() && let Some(limit) = skill.tactical.per_turn_limit {
        let used = crate::action_context::uses_this_turn_for_native_hero(state, actor, &skill.id)?;
        if used >= limit.into() {
            crate::skill_buffs::clear_retained_skill(state, actor);
        }
    }
    let seed = state.rng.snapshot()["Battle"];
    state.properties.set("battle-heroes", "/base_root/battle/seed", Value::Int32(seed as i32))?;
    state.context.phase = 29;
    Ok(())
}
