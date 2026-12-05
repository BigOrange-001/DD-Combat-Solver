//! Steam 28385's ordinary self-use combat provisions.
use super::{Route, Settings, SupplyMode};
use crate::{
    battle_state::{Actor, BattleState, Side},
    combat_stats::Resolver,
    native_schema::Value,
    native_tree::Node,
    skill_buffs::stat_buff_node,
};
use dd_data::combat::{GameData, text};
use dd_rng_exact::trace::Call;
use std::collections::BTreeMap;

mod crimson;

#[derive(Clone, Copy, Debug)]
pub(super) enum Supply {
    HolyWater,
    DogTreats,
    Bandage,
    Antivenom,
    Laudanum,
    MedicinalHerbs,
    Torch,
    ShardDust,
    SnakeScale,
    TheBlood,
    TheCure,
}

impl Supply {
    pub const fn id(self) -> &'static str {
        match self {
            Self::HolyWater => "holy_water",
            Self::DogTreats => "dog_treats",
            Self::Bandage => "bandage",
            Self::Antivenom => "antivenom",
            Self::Laudanum => "laudanum",
            Self::MedicinalHerbs => "medicinal_herbs",
            Self::Torch => "torch",
            Self::ShardDust => "spice",
            Self::SnakeScale => "snake_scale",
            Self::TheBlood => "the_blood",
            Self::TheCure => "the_cure",
        }
    }

    const fn item_type(self) -> &'static str {
        match self {
            Self::SnakeScale | Self::TheBlood | Self::TheCure => "estate",
            _ => "supply",
        }
    }

    fn cure(self) -> Option<(&'static str, Cure)> {
        match self {
            Self::Bandage => Some(("cure_bleed", Cure::Damage(5))),
            Self::Antivenom => Some(("cure_poison", Cure::Damage(4))),
            Self::Laudanum => Some(("clearDotStress", Cure::Horror)),
            Self::MedicinalHerbs => Some(("clear_debuff", Cure::Debuff)),
            _ => None,
        }
    }

    pub fn available(self, state: &BattleState, game: &GameData, settings: &Settings) -> bool {
        let policy = settings.supply_policy.get(self.id());
        let count = state.party.slots.iter().filter_map(|slot| slot.item.as_ref())
            .filter(|item| item.item_type == self.item_type() && item.id == self.id())
            .map(|item| i64::from(item.amount)).sum::<i64>();
        state.steam_qualification.is_some() && state.context.phase == 29
            && !policy.is_some_and(|policy| policy.mode == SupplyMode::Never)
            && count > policy.map_or(0, |policy| i64::from(policy.reserve))
            && state.current_actor().is_ok_and(|hero| self.eligible(state, game, hero).unwrap_or(false))
    }

    fn eligible(self, state: &BattleState, game: &GameData, hero: &Actor) -> Result<bool, String> {
        if hero.key.side != Side::Heroes || hero.hero_skill_rank_override != Some(0)
            || matches!(self, Self::DogTreats) && hero.class != "houndmaster"
            || crate::lifecycle::hero_is_dead(state, hero)?
            || state.properties.value(&hero.document, &format!("{}/controlling_duration", hero.actor_path))?
                != &Value::Uint32(0)
        {
            return Ok(false);
        }
        if matches!(self, Self::SnakeScale) {
            // 429675 compares the native charge count with the raid cap.
            return Ok(crate::health_damage_block::count(state, hero)? < game.rules.health_damage_blocks_max);
        }
        let path = format!("{}/buff_group", hero.actor_path);
        if matches!(self, Self::ShardDust) {
            if state.properties.value(&hero.document, &format!("{}/virtue_type_id", hero.path))?
                != &Value::String(String::new())
            {
                return Ok(false);
            }
            return state.input_context.shard_dust_uses.contains_key(&hero.key).then_some(true)
                .ok_or_else(|| "无法预测: missing shard dust counter".into());
        }
        let buffs = state.properties.subtree(&hero.document, &path)?;
        if matches!(self, Self::TheBlood | Self::TheCure) {
            if matches!(self, Self::TheCure) && !Resolver::new(game)?.hero_vampire(state, hero)? {
                return Ok(false);
            }
            return self.tracked_active(state, hero, buffs.children()?).map(|active| !active)
                .ok_or_else(|| format!("无法预测: missing native tracked supply state for {}", self.id()));
        }
        if matches!(self, Self::Torch) {
            return torch_eligible(state, hero, buffs.children()?);
        }
        if let Some((_, cure)) = self.cure() {
            // Ordinary cures check the selected Buff kind. ActorDot
            // entries are maintained by their own native vector and clock.
            return cure.eligible(state, game, hero, buffs.children()?);
        }
        if let Some(active) = self.tracked_active(state, hero, buffs.children()?) {
            return Ok(!active);
        }
        if matches!(self, Self::DogTreats) && has_inline_dog_treats(buffs.children()?)? {
            return Ok(false);
        }
        for row in buffs.children()? {
            if row.at("source")?.value()? != &Value::Uint32(15) { continue; }
            let id = row.at("id")?.value()?;
            let stat = row.at("stat_type")?.value()?;
            let active = match self {
                Self::HolyWater => matches!(id, Value::String(id) if id.starts_with("holy_water")),
                Self::DogTreats => stat == &Value::Uint32(2)
                    && row.at("stat_sub_type")?.value()? == &Value::String("attack_rating".into()),
                _ => unreachable!("cures handled above"),
            };
            if active { return Ok(false); }
        }
        Ok(true)
    }

    fn tracked_active(self, state: &BattleState, hero: &Actor, saved: &[Node]) -> Option<bool> {
        let items = state.input_context.tracked_supply_buffs.get(&hero.key)?;
        let hash = dd_data::dson013::hash(self.id());
        let active = items.get(&hash).is_some_and(|guids| {
            saved.iter().chain(state.live_runtime_buffs.get(&hero.key).into_iter().flatten())
                .filter_map(|row| row.name.parse::<u32>().ok()).any(|guid| guids.contains(&guid))
        });
        Some(active)
    }

    pub fn apply(self, state: &mut BattleState, game: &GameData) -> Result<(), String> {
        self.apply_at(state, game, None)
    }

    fn apply_at(self, state: &mut BattleState, game: &GameData, slot: Option<usize>) -> Result<(), String> {
        let hero = state.current_actor()?.clone();
        if !self.eligible(state, game, &hero)? {
            return Err("当前英雄无法使用这项补给".into());
        }
        if matches!(self, Self::TheBlood | Self::TheCure) {
            crimson::apply(self, state, game, &hero)?;
            return self.consume(state, &hero, slot);
        }
        if matches!(self, Self::SnakeScale) {
            // The estate provision uses the normal 42a940 item-effect callback.
            let effect = game.effect_source(self.id())?;
            let roll = state.rng.draw("Rules", self.id(), Call::Uniform)?.parse::<f32>()?;
            crate::effects::trait_acceptance(state, game, effect, &hero, "Rules")?;
            let base = crate::native_number::darkest(dd_data::combat::text(effect, "chance")?)?;
            let threshold = Resolver::new(game)?.effect_chance_without_skill(state, &hero, &hero, self.id(), base)?;
            crate::effects::apply_health_damage_blocks(state, game, &hero, effect, roll, threshold)?;
            return self.consume(state, &hero, slot);
        }
        if matches!(self, Self::ShardDust) {
            shard_dust(state, game, &hero)?;
            return self.consume(state, &hero, slot);
        }
        if matches!(self, Self::Torch) {
            if state.input_context.bloodlight_torch == Some(true) {
                apply_bloodlight_torch(state, game)?;
            } else {
                let light = torch_after(state)?.ok_or("无法预测: missing torch increase")?;
                // The ordinary torch uses a direct light write (430dbb).
                crate::support_effect::set_torchlight(state, light)?;
            }
            return self.consume(state, &hero, slot);
        }
        // Steam 5d0040 only overrides item use through a matched Quirk
        // item record. Active Crimson Curse stages have no Holy Water row.
        // 42a99e..42a9b9 looks up the built district's replacement
        // before running the ordinary inventory-effect callback.
        let (district, replacement) = match self {
            Self::HolyWater => (state.input_context.tainted_well, "district_holy_water_override"),
            Self::Laudanum => (state.input_context.tainted_well, "district_laudanum_override"),
            Self::Antivenom => (state.input_context.miasmal_orchard, "district_antivenom_override"),
            Self::MedicinalHerbs => (state.input_context.miasmal_orchard, "district_medicinal_herbs_override"),
            _ => (Some(false), ""),
        };
        let replaced = district.ok_or("缺少补给对应的城镇建筑状态")?;
        let effect = if replaced { replacement } else { self.id() };
        let raw = game.effect_source(effect)?;
        if text(raw, "target")? != "performer" || text(raw, "item")? != "1"
            || text(raw, "chance")? != "100%"
        {
            return Err("补给效果定义与已支持的形态不同".into());
        }
        if (replaced || self.cure().is_none()) && text(raw, "duration")? != "3" {
            return Err("补给持续时间与已支持的形态不同".into());
        }
        let common = ["name", "target", "item", "chance"];
        let allowed = ["name", "target", "item", "chance", "duration"];
        let mut buffs = Vec::new();
        match self {
            Self::HolyWater => {
                if raw.params.iter().any(|p| !allowed.contains(&p.name.as_str()) && p.name != "buff_ids") {
                    return Err("圣水含有未覆盖的额外效果".into());
                }
                let ids = raw.param("buff_ids").ok_or("圣水缺少抗性定义")?;
                if ids.values.len() != 4 { return Err("圣水的抗性定义数量不同".into()); }
                for (id, resistance) in ids.values.iter().zip(["poison", "bleed", "disease", "debuff"]) {
                    buffs.push(named_supply_buff(game, &id.text, 11, resistance)?);
                }
            }
            Self::DogTreats => {
                // Item inline combat stats follow the original stat loop and
                // use effect source 1. Named item Buffs (e.g. Holy Water) use 15.
                let stats = [("damage_low_multiply", 3, "damage_low"),
                    ("damage_high_multiply", 3, "damage_high"), ("attack_rating_add", 2, "attack_rating")];
                if text(raw, "combat_stat_buff")? != "1"
                    || raw.params.iter().any(|p| !allowed.contains(&p.name.as_str())
                        && p.name != "combat_stat_buff" && !stats.iter().any(|row| row.0 == p.name))
                {
                    return Err("狗狗饼干含有未覆盖的额外效果".into());
                }
                for (field, stat, subtype) in stats {
                    let amount = crate::native_number::darkest(text(raw, field)?)?;
                    if !amount.is_finite() || amount <= 0.0 { return Err("狗狗饼干数值无效".into()); }
                    buffs.push(stat_buff_node(stat, subtype, amount, 3, 1, 0, ""));
                }
            }
            Self::Bandage | Self::Antivenom | Self::Laudanum | Self::MedicinalHerbs => {
                let (flag, _) = self.cure().unwrap();
                if text(raw, flag)? != "1" || raw.params.iter().any(|p| p.name != flag
                    && !common.contains(&p.name.as_str())
                    && !(replaced && matches!(p.name.as_str(), "duration" | "buff_ids")))
                {
                    return Err("解毒剂或绷带含有未覆盖的额外效果".into());
                }
                if replaced {
                    let (stat, subtype) = match self {
                        Self::Antivenom => (11, "poison"),
                        Self::Laudanum => (30, ""),
                        Self::MedicinalHerbs => (11, "disease"),
                        _ => unreachable!("no replacement defined"),
                    };
                    buffs.push(named_supply_buff(game, text(raw, "buff_ids")?, stat, subtype)?);
                }
            }
            Self::Torch | Self::ShardDust | Self::SnakeScale | Self::TheBlood | Self::TheCure => {
                unreachable!("special supplies handled before item effects")
            }
        }
        if !buffs.is_empty() {
            Resolver::new(game)?.require_unmodified_buff_duration(state, &hero)?;
        }
        // 42a940 draws from Rules, then supplies that same generator to
        // EffectApplyInternal. Effect 4c4adc allocates item-source Buffs.
        let roll = state.rng.draw("Rules", self.id(), Call::Uniform)?.parse::<f32>()?;
        crate::effects::trait_acceptance(state, game, raw, &hero, "Rules")?;
        if roll >= 1.0 { return Err("补给效果掷骰达到拒绝边界".into()); }
        if let Some((_, cure)) = self.cure() {
            let path = format!("{}/buff_group", hero.actor_path);
            let mut group = state.properties.subtree(&hero.document, &path)?;
            remove_cured_rows(group.children_mut()?, cure, &game.buffs)?;
            state.properties.replace_subtree(&hero.document, &path, group)?;
            if let Some(rows) = state.live_runtime_buffs.get_mut(&hero.key) {
                remove_cured_rows(rows, cure, &game.buffs)?;
            }
            crate::hp_reaction011::cleanup_actor(state, game, &hero)?;
        }
        // 4c96f1 applies the named Buffs after the native cure operations.
        if !buffs.is_empty() {
            let attached = crate::buffs::append_rows(state, &hero, buffs)?;
            self.track(state, &hero, &attached);
        }
        self.consume(state, &hero, slot)
    }

    fn track(self, state: &mut BattleState, hero: &Actor, attached: &[crate::buffs::Attached]) {
        if let Some(items) = state.input_context.tracked_supply_buffs.get_mut(&hero.key) {
            items.entry(dd_data::dson013::hash(self.id())).or_default()
                .extend(attached.iter().map(|row| row.guid));
        }
    }

    fn consume(self, state: &mut BattleState, hero: &Actor, slot: Option<usize>) -> Result<(), String> {
        crate::native_party::remove_bag_item(state, self.item_type(), self.id(), slot)?;
        // The original inventory callback selects ability -1 before use.
        state.input_context.retained_skills.remove(&hero.key);
        state.input_context.known_empty_selections.insert(hero.key);
        Ok(())
    }
}

fn named_supply_buff(game: &GameData, id: &str, stat: u32, subtype: &str) -> Result<Node, String> {
    let definition = game.buffs.get(id).ok_or("补给增益定义未找到")?;
    let stat_name = if stat == 11 { "resistance" } else { "stress_dmg_received_percent" };
    if definition["stat_type"] != stat_name || definition["stat_sub_type"] != subtype
        || definition["rule_type"] != "always" || definition["is_false_rule"] != false
        || definition["remove_if_not_active"] != false || definition["rule_data"]["float"] != 0
        || definition["rule_data"]["string"] != "" || definition.get("duration").is_some()
        || definition.get("duration_type").is_some() || definition.get("is_clear_debuff_valid").is_some()
    {
        return Err("补给增益条件尚未覆盖".into());
    }
    let amount = definition["amount"].as_f64().map(|amount| amount as f32)
        .filter(|amount| amount.is_finite() && (stat != 11 || (0.0..=1.0).contains(amount)))
        .ok_or("补给增益数值无效")?;
    let mut buff = stat_buff_node(stat, subtype, amount, 3, 15, 0, "");
    buff.at_mut("id")?.set(Value::String(id.into()))?;
    Ok(buff)
}

fn has_inline_dog_treats(rows: &[Node]) -> Result<bool, String> {
    // Older captures may omit the native item-to-Buff map. Recognize only
    // the complete stock signature, since source 1 is shared by skills.
    for group in rows.windows(3) {
        let mut match_group = true;
        for (row, (stat, subtype, amount)) in group.iter().zip([
            (3, "damage_low", 0.5f32), (3, "damage_high", 0.5),
            (2, "attack_rating", crate::native_number::darkest("15%")?),
        ]) {
            match_group &= row.at("source")?.value()? == &Value::Uint32(1)
                && row.at("stat_type")?.value()? == &Value::Uint32(stat)
                && matches!(row.at("stat_sub_type")?.value()?, Value::String(name) if name == subtype)
                && matches!(row.at("id")?.value()?, Value::String(id) if id.is_empty())
                && matches!(row.at("amount")?.value()?, Value::Float32 { bits, .. } if *bits == amount.to_bits());
        }
        if match_group { return Ok(true); }
    }
    Ok(false)
}

fn shard_dust(state: &mut BattleState, game: &GameData, hero: &Actor) -> Result<(), String> {
    let count = state.input_context.shard_dust_uses[&hero.key];
    let name = ["spice_0", "spice_1", "spice_2"][count.min(2) as usize];
    let effect = game.effect_source(name)?;
    if text(effect, "target")? != "target" || !crate::effects::flag(effect, "refreshes_skill_uses")? {
        return Err("无法预测: alternate shard dust effect".into());
    }
    let buffs = effect.param("buff_ids").ok_or("missing shard dust Buff list")?;
    let rows = buffs.values.iter().map(|id| shard_dust_buff(game, &id.text))
        .collect::<Result<Vec<_>, _>>()?;
    let roll = state.rng.draw("Rules", name, Call::Uniform)?.parse::<f32>()?;
    let pending = crate::effects::Pending {
        resolved_chance: None, individual_roll: false,
        name: name.into(), performer: hero.key, target: hero.key, roll, critical: false,
        critical_multiplier: None,
    };
    // The effect dispatches stress before applying its named Buffs
    // and clears the limited-skill map after the Buff callback.
    crate::stress_effect::apply_with_skill(state, game, None, &pending, hero, hero)?;
    let threshold = crate::native_number::darkest(text(effect, "chance")?)?;
    if roll < threshold {
        Resolver::new(game)?.require_unmodified_buff_duration(state, hero)?;
        crate::buffs::append_rows(state, hero, rows)?;
    }
    let mut actor = state.properties.subtree(&hero.document, &hero.actor_path)?;
    actor.children_mut()?.retain(|row| row.name != "battle_limited_combat_skill_uses");
    state.properties.replace_subtree(&hero.document, &hero.actor_path, actor)?;
    state.input_context.shard_dust_uses.insert(hero.key, count.wrapping_add(1));
    let pending = crate::resolve::prepare_timeline(state, game)?;
    crate::resolve::finish_timeline_with(state, game, None, pending)?;
    Ok(())
}

fn shard_dust_buff(game: &GameData, id: &str) -> Result<Node, String> {
    let definition = game.buffs.get(id).ok_or("missing shard dust Buff")?;
    let stat = match definition["stat_type"].as_str() {
        Some("combat_stat_add") => 2,
        Some("combat_stat_multiply") => 3,
        Some("resolve_check_percent") => 17,
        Some("stress_dmg_received_percent") => 30,
        _ => return Err("无法预测: shard dust Buff stat".into()),
    };
    let duration_type = definition.get("duration_type").and_then(|v| v.as_str()).unwrap_or("after_turn");
    if definition["rule_type"] != "always" || definition["is_false_rule"] != false
        || definition["remove_if_not_active"] != false || definition["rule_data"]["float"] != 0
        || definition["rule_data"]["string"] != ""
        || !matches!(duration_type, "after_turn" | "combat_end" | "quest_end")
    {
        return Err("无法预测: alternate shard dust Buff rule".into());
    }
    let duration = definition["duration"].as_i64().and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0).ok_or("invalid shard dust Buff duration")?;
    let amount = definition["amount"].as_f64().map(|v| v as f32).filter(|v| v.is_finite())
        .ok_or("invalid shard dust Buff amount")?;
    let sub = definition["stat_sub_type"].as_str().ok_or("missing shard dust Buff subtype")?;
    let mut row = stat_buff_node(stat, sub, amount, duration, 1, 0, "");
    row.at_mut("duration_type")?.set(Value::String(duration_type.into()))?;
    row.at_mut("id")?.set(Value::String(id.into()))?;
    let clear = definition.get("is_clear_debuff_valid").map(|v| v.as_bool().ok_or("invalid shard dust clear flag"))
        .transpose()?.unwrap_or(true);
    row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(clear))?;
    Ok(row)
}

fn torch_eligible(state: &BattleState, hero: &Actor, rows: &[Node]) -> Result<bool, String> {
    let usable = if let Some(allowed) = state.input_context.bloodlight_torch {
        allowed
    } else {
        torch_after(state)?.is_some()
    };
    if !usable {
        return Ok(false);
    }
    let active = Supply::Torch.tracked_active(state, hero, rows)
        .ok_or("无法预测: missing native torch buff tracking")?;
    Ok(!active)
}

fn torch_after(state: &BattleState) -> Result<Option<f32>, String> {
    let (enabled, amount) = state.input_context.plain_torch
        .ok_or("无法预测: torch item has missing or custom lighting settings")?;
    if !enabled {
        return Ok(None);
    }
    let mut lower = 0.0f32;
    let mut upper = 100.0f32;
    for enemy in state.actors.iter().filter(|actor| actor.key.side == Side::Monsters && actor.hero.is_none()) {
        if let Some([min, max]) = enemy.definition.mechanics.boss.torch {
            lower = lower.max(min as f32);
            upper = upper.min(max as f32);
        }
    }
    let before = f32::from_bits(state.context.torch_bits);
    if !before.is_finite() || lower > upper {
        return Err("无法预测: invalid torch limits".into());
    }
    if lower == upper || before >= upper {
        return Ok(None);
    }
    Ok(Some(before + (upper - before).min(f32::from_bits(amount))))
}

fn apply_bloodlight_torch(state: &mut BattleState, game: &GameData) -> Result<(), String> {
    let bloodlight = game.bloodlight()?;
    let [buff] = bloodlight.torch_buffs.as_slice() else {
        return Err("无法预测: alternate bloodlight torch Buff list".into());
    };
    if buff.id != "courtyard_torch_acc_buff" || buff.stat_type != "combat_stat_add"
        || buff.stat_sub_type != "attack_rating" || buff.duration != Some(1)
        || buff.duration_type.as_deref() != Some("combat_end") || buff.rule_type != "always"
        || buff.is_false_rule || buff.rule_data.float != Some(0.0) || !buff.rule_data.string.is_empty()
    {
        return Err("无法预测: alternate bloodlight torch Buff".into());
    }
    let mut row = stat_buff_node(2, &buff.stat_sub_type, buff.amount as f32, 1, 15, 0, "");
    row.at_mut("duration_type")?.set(Value::String("combat_end".into()))?;
    row.at_mut("id")?.set(Value::String(buff.id.clone()))?;
    row.at_mut("is_clear_debuff_valid")?.set(Value::Bool(buff.clearable))?;
    let party = state.party.heroes.iter().map(|guid| {
        state.actors.iter().find(|ally| ally.key.side == Side::Heroes && ally.key.guid == *guid)
            .cloned().ok_or("无法预测: bloodlight torch with detached party member")
    }).collect::<Result<Vec<_>, _>>()?;
    // 430ef0 attaches the item-source Buff to each roster Hero, then
    // 43105e tracks the actual attached GUIDs on every recipient.
    for ally in party {
        let attached = crate::buffs::append_rows(state, &ally, vec![row.clone()])?;
        Supply::Torch.track(state, &ally, &attached);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Cure {
    Damage(u32),
    Horror,
    Debuff,
}

impl Cure {
    fn eligible(self, state: &BattleState, game: &GameData, hero: &Actor, saved: &[Node]) -> Result<bool, String> {
        let rows = saved.iter().chain(state.live_runtime_buffs.get(&hero.key).into_iter().flatten());
        for row in rows {
            if self.matches(row, true, &game.buffs)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn matches(self, row: &Node, eligibility: bool, definitions: &BTreeMap<String, serde_json::Value>) -> Result<bool, String> {
        let stat = row.at("stat_type")?.value()?;
        let positive = || Ok(matches!(row.at("amount")?.value()?,
            Value::Float32 { value, .. } if *value > 0.0));
        match self {
            Self::Damage(kind) if stat == &Value::Uint32(kind) => {
                if eligibility { positive() } else { Ok(true) }
            }
            // 429600 requires a positive dot issued by ordinary source 1.
            // The effect's removal predicate (486aa0) uses the same source.
            Self::Horror if stat == &Value::Uint32(34)
                && row.at("source")?.value()? == &Value::Uint32(1) => {
                if eligibility { positive() } else { Ok(true) }
            }
            Self::Debuff => crate::buffs::clearable_debuff(row, definitions),
            _ => Ok(false),
        }
    }
}

fn remove_cured_rows(rows: &mut Vec<Node>, cure: Cure, definitions: &BTreeMap<String, serde_json::Value>) -> Result<(), String> {
    let mut remove = rows.iter().map(|row| cure.matches(row, false, definitions))
        .collect::<Result<Vec<_>, _>>()?.into_iter();
    rows.retain(|_| !remove.next().unwrap());
    Ok(())
}

pub(crate) fn forced_supply_eligible(state: &BattleState, game: &GameData, id: &str) -> Result<Option<bool>, String> {
    let Some(supply) = forced_supply(id) else { return Ok(None) };
    let hero = state.current_actor()?;
    if matches!(supply, Supply::ShardDust | Supply::SnakeScale | Supply::TheBlood | Supply::TheCure) {
        return supply.eligible(state, game, hero).map(Some);
    }
    if matches!(supply, Supply::DogTreats) && hero.class != "houndmaster" {
        return Ok(Some(false));
    }
    let buffs = state.properties.subtree(&hero.document, &format!("{}/buff_group", hero.actor_path))?;
    if matches!(supply, Supply::Torch) {
        return torch_eligible(state, hero, buffs.children()?).map(Some);
    }
    if let Some((_, cure)) = supply.cure() {
        return Ok(Some(cure.eligible(state, game, hero, buffs.children()?)?));
    }
    let active = supply.tracked_active(state, hero, buffs.children()?)
        .ok_or_else(|| format!("无法预测: missing native tracked supply state for {id}"))?;
    Ok(Some(!active))
}

pub(crate) fn apply_forced_supply(state: &mut BattleState, game: &GameData, id: &str, slot: usize) -> Result<(), String> {
    forced_supply(id).ok_or("无法预测: forced supply callback")?.apply_at(state, game, Some(slot))
}

pub(crate) fn is_combat_supply(item_type: &str, id: &str) -> bool {
    forced_supply(id).is_some_and(|supply| supply.item_type() == item_type)
}

pub(super) fn forced_supply(id: &str) -> Option<Supply> {
    match id {
        "bandage" => Some(Supply::Bandage),
        "antivenom" => Some(Supply::Antivenom),
        "laudanum" => Some(Supply::Laudanum),
        "medicinal_herbs" => Some(Supply::MedicinalHerbs),
        "holy_water" => Some(Supply::HolyWater),
        "dog_treats" => Some(Supply::DogTreats),
        "torch" => Some(Supply::Torch),
        "spice" => Some(Supply::ShardDust),
        "snake_scale" => Some(Supply::SnakeScale),
        "the_blood" => Some(Supply::TheBlood),
        "the_cure" => Some(Supply::TheCure),
        _ => None,
    }
}

pub(super) fn checkpoint_active_supplies(state: &BattleState, hero: &Actor) -> Option<[bool; 4]> {
    state.input_context.tracked_supply_buffs.get(&hero.key)?;
    let group = state.properties.subtree(&hero.document, &format!("{}/buff_group", hero.actor_path)).ok()?;
    let rows = group.children().ok()?;
    Some([
        Supply::HolyWater.tracked_active(state, hero, rows)?,
        Supply::DogTreats.tracked_active(state, hero, rows)?,
        Supply::Torch.tracked_active(state, hero, rows)?,
        Supply::TheBlood.tracked_active(state, hero, rows)?,
    ])
}


pub(super) fn dangerous(route: &Route) -> bool {
    route.harm() != (0, 0, 0, 0, 0) || route.summary.heroes.iter().any(|hero| {
        hero.stress >= 85 || hero.view["hp_max"].as_f64().is_some_and(|max|
            max > 0.0 && f64::from(hero.hp_tenths) <= max * 10.0 / 3.0)
    })
}
