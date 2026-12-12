//! Compare confirmed battle drops by what can be kept after rearranging the bag.
use super::{Heirloom, Loot};
use crate::{battle_state::BattleState, loot_inventory::records};
use dd_data::combat::{GameData, text};
use std::{cmp::Reverse, collections::{BTreeMap, BTreeSet}};

type Item = (String, String);

#[derive(Default, serde::Serialize)]
pub(super) struct FilterScore {
    red_trinkets: i64,
    blue_trinkets: i64,
    heirlooms: i64,
    gold_total: Option<i64>,
    gold_fits: Option<i64>,
}

pub(super) fn filter_score(
    loot: &Loot, transferred: &Loot, trinkets: Option<&dd_data::library::JsonLibrary>,
    rules: Option<&Rules>, bag: Option<&CashBag>,
) -> FilterScore {
    let earned = super::view::newly_earned_loot(loot, transferred);
    let mut score = FilterScore::default();
    for ((kind, id), &amount) in earned.iter() {
        match kind.as_str() {
            "heirloom" => score.heirlooms += amount * Heirloom::from_id(id).map_or(0, Heirloom::value),
            "trinket" => {
                let entry = trinkets.and_then(|library| library.0.get(id));
                let rarity = entry.and_then(|row| row["visual_rarity"].as_str().filter(|id| !id.is_empty())
                    .or_else(|| row["rarity"].as_str()));
                // Match the stock blue and red frames, including the named
                // reward rarities that reuse the very-rare or ancestral art.
                match rarity {
                    Some("rare") => score.blue_trinkets += amount,
                    Some("very_rare" | "ancestral" | "ancestral_shambler" | "collector"
                        | "madman" | "crow" | "darkest_dungeon") => score.red_trinkets += amount,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if let Some(rules) = rules {
        let cash = earned.iter().filter(|((kind, _), _)| matches!(kind.as_str(), "gold" | "gem"));
        score.gold_total = cash.clone().map(|(key, count)| {
            let unit_value = if key.0 == "gold" { 1 } else { rules.values.get(key)?.gold };
            Some(count * unit_value)
        }).sum();
        if let Some(bag) = bag {
            score.gold_fits = bag.value(cash, &rules.values);
        }
    }
    score
}

pub(super) struct CashBag {
    empty: usize,
    stack_room: BTreeMap<Item, i64>,
    limits: BTreeMap<Item, i64>,
}

impl CashBag {
    fn value<'a>(
        &self, cash: impl Iterator<Item = (&'a Item, &'a i64)>,
        values: &BTreeMap<Item, ItemValue>,
    ) -> Option<i64> {
        let mut stacked = 0;
        let mut new_stacks = Vec::new();
        for (key, &count) in cash {
            let unit_value = values.get(key)?.gold;
            let merged = count.min(self.stack_room.get(key).copied().unwrap_or(0));
            stacked += merged * unit_value;
            let limit = *self.limits.get(key)?;
            let mut remaining = count - merged;
            for _ in 0..self.empty {
                if remaining == 0 {
                    break;
                }
                let count = remaining.min(limit);
                new_stacks.push(count * unit_value);
                remaining -= count;
            }
        }
        // Each new stack takes one slot, so the most valuable stacks fit first.
        new_stacks.sort_unstable_by_key(|value| Reverse(*value));
        Some(stacked + new_stacks.into_iter().take(self.empty).sum::<i64>())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Score {
    pub premium: i64,
    pub blood: i64,
    pub preferred_heirlooms: i64,
    pub gold: i64,
    stacked_gold: i64,
    stacked_heirlooms: i64,
    pub heirlooms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ItemValue {
    limit: i64,
    gold: i64,
    can_modify_limit: bool,
}

pub(super) struct Rules {
    values: BTreeMap<Item, ItemValue>,
    premiums: BTreeSet<String>,
    gold_bonus: i64,
}

fn is_blood(kind: &str, id: &str) -> bool {
    kind == "estate" && id == "the_blood"
}

fn premium(id: &str, rarity: &str) -> bool {
    matches!(rarity, "very_rare" | "ancestral" | "ancestral_shambler" | "crimson_court")
        || matches!(id, "madman_1" | "madman_2" | "madman_3" | "tempting_goblet")
}

pub(super) struct Inventory {
    pub transferred: Loot,
    party: std::sync::Arc<crate::native_party::Party>,
    antiquarians: usize,
}

impl Inventory {
    pub fn capture(state: &BattleState) -> Self {
        Self {
            transferred: state.input_context.transferred_loot.clone(),
            party: state.party.clone(),
            antiquarians: state.actors.iter().filter(|actor| actor.class == "antiquarian").count(),
        }
    }
}

impl Rules {
    pub fn load(game: &GameData, state: &BattleState) -> Result<Self, String> {
        let mut values = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        let definitions = records(game, ".inventory.items.darkest", "inventory_item")?;
        for row in definitions.iter() {
            let kind = text(row, "type")?;
            if !matches!(kind, "gold" | "gem" | "heirloom" | "estate") {
                continue;
            }
            let id = text(row, "id")?;
            if kind == "estate" && !is_blood(kind, id) {
                continue;
            }
            let key = (kind.into(), id.into());
            let limit = text(row, "base_stack_limit")?.parse::<i64>().map_err(|e| e.to_string())?;
            let gold = match kind {
                "gold" => 1,
                "gem" => text(row, "sell_gold_value")?.parse::<i64>().map_err(|e| e.to_string())?,
                _ => 0,
            };
            let can_modify_limit = row.param("can_modify_stack_limit").is_none()
                || text(row, "can_modify_stack_limit")?.eq_ignore_ascii_case("true");
            let value = ItemValue { limit, gold, can_modify_limit };
            if !(1..=i64::from(i32::MAX)).contains(&limit) || !(0..=1_000_000).contains(&gold)
                || values.insert(key.clone(), value).is_some_and(|previous| previous != value)
            {
                ambiguous.insert(key);
            }
        }
        values.retain(|key, _| !ambiguous.contains(key));
        let mut premiums = ["madman_1", "madman_2", "madman_3", "tempting_goblet"]
            .into_iter().map(String::from).collect::<BTreeSet<_>>();
        if let Ok(catalog) = crate::trinket_loot::catalog(game, &state.context.saved_dlc_metadata) {
            premiums.extend(catalog.iter().filter(|row| premium(&row.id, &row.rarity)).map(|row| row.id.clone()));
        }
        let gold_bonus = if state.actors.iter().any(|actor| actor.class == "antiquarian") {
            let mut amounts = BTreeSet::new();
            for row in records(game, ".inventory.extra_stack_limits.darkest", "extra_stack_limit")?.iter() {
                if text(row, "id")? == "antiquarian_gold" && text(row, "item_type")? == "gold"
                    && text(row, "item_id")?.is_empty()
                {
                    let amount = text(row, "amount")?.parse::<i64>().map_err(|e| e.to_string())?;
                    if (0..=i64::from(i32::MAX)).contains(&amount) {
                        amounts.insert(amount);
                    }
                }
            }
            if amounts.len() != 1 {
                return Err("unknown Antiquarian gold stack bonus".into());
            }
            *amounts.first().unwrap()
        } else {
            0
        };
        Ok(Self { values, premiums, gold_bonus })
    }

    pub(super) fn cash_bag(&self, game: &GameData, state: &BattleState) -> Option<CashBag> {
        let district_ids = if game.overlay.config.packages.iter().any(|package| package == "districts") {
            state.district_light011.stack_bonuses.as_deref()?
        } else {
            &[]
        };
        let bonuses = if district_ids.is_empty() {
            Vec::new()
        } else {
            let rows = records(game, ".inventory.extra_stack_limits.darkest", "extra_stack_limit").ok()?;
            district_ids.iter().map(|id| {
                let mut matches = rows.iter().filter(|row| text(row, "id") == Ok(id.as_str()));
                let row = matches.next()?;
                if matches.any(|other| !dd_data::library::same_record(row, other)) {
                    return None;
                }
                let kind = text(row, "item_type").ok()?;
                let item = row.param("item_id").map(|_| text(row, "item_id")).transpose().ok()?;
                let amount: i32 = text(row, "amount").ok()?.parse().ok()?;
                (amount >= 0).then_some((kind.to_owned(), item.map(str::to_owned), i64::from(amount)))
            }).collect::<Option<Vec<_>>>()?
        };
        let antiquarians = state.actors.iter().filter(|actor| actor.class == "antiquarian").count() as i64;
        let limits = self.values.iter()
            .filter(|(key, _)| matches!(key.0.as_str(), "gold" | "gem"))
            .map(|(key, definition)| {
                let mut limit = definition.limit;
                if definition.can_modify_limit {
                    if key.0 == "gold" && key.1.is_empty() {
                        limit += self.gold_bonus * antiquarians;
                    }
                    limit += bonuses.iter()
                        .filter(|(kind, id, _)| *kind == key.0 && id.as_ref().is_none_or(|id| *id == key.1))
                        .map(|(_, _, amount)| amount).sum::<i64>();
                }
                (limit <= i64::from(i32::MAX)).then(|| (key.clone(), limit))
            }).collect::<Option<BTreeMap<_, _>>>()?;
        let mut stack_room = BTreeMap::new();
        let mut empty = 0;
        for slot in state.party.slots.iter() {
            if let Some(item) = &slot.item {
                let key = (item.item_type.clone(), item.id.clone());
                if let Some(limit) = limits.get(&key) {
                    *stack_room.entry(key).or_default() += (limit - i64::from(item.amount)).max(0);
                }
            } else {
                empty += 1;
            }
        }
        Some(CashBag { empty, stack_room, limits })
    }

    pub fn evaluate(&self, inventory: &Inventory, loot: &Loot, settings: &super::Settings) -> Score {
        let loot = super::view::newly_earned_loot(loot, &inventory.transferred);
        let empty = inventory.party.slots.iter().filter(|slot| slot.item.is_none()).count();
        let stacks = inventory.party.slots.iter().filter_map(|slot| slot.item.as_ref())
            .map(|item| ((item.item_type.clone(), item.id.clone()), i64::from(item.amount)))
            .collect::<Vec<_>>();
        let antiquarians = inventory.antiquarians;
        self.score(&loot, stacks, empty, antiquarians, &settings.heirloom_priority, settings.prefer_blood)
    }

    fn score(
        &self, loot: &Loot, stacks: impl IntoIterator<Item = (Item, i64)>,
        empty: usize, antiquarians: usize, preferred: &BTreeSet<Heirloom>, prefer_blood: bool,
    ) -> Score {
        let limit = |key: &Item, base: i64| {
            if key.0 == "gold" { base + self.gold_bonus * antiquarians as i64 } else { base }
        };
        let mut held = Loot::new();
        let mut room = BTreeMap::new();
        let mut slots = empty;
        for (key, quantity) in stacks {
            slots += 1;
            if let Some(definition) = self.values.get(&key) {
                let free = (limit(&key, definition.limit) - quantity).max(0);
                *room.entry(key.clone()).or_insert(0) += free;
            }
            *held.entry(key).or_insert(0) += quantity;
        }

        let is_premium = |key: &Item| key.0 == "trinket" && self.premiums.contains(&key.1);
        let pack = |items: &Loot| {
            let mut candidates = Vec::new();
            for (key, &quantity) in items {
                if is_premium(key) {
                    for _ in 0..quantity.min(slots as i64) {
                        candidates.push(Score { premium: 1, ..Score::default() });
                    }
                }
                let Some(definition) = self.values.get(key) else { continue };
                let blood = is_blood(&key.0, &key.1);
                if blood && !prefer_blood { continue; }
                let heirloom = (key.0 == "heirloom").then(|| Heirloom::from_id(&key.1)).flatten();
                let unit_value = heirloom.map_or(0, Heirloom::value);
                let preferred = heirloom.is_some_and(|item| preferred.contains(&item));
                let stack_limit = limit(key, definition.limit);
                let mut left = quantity;
                for _ in 0..slots {
                    if left <= 0 { break; }
                    let count = left.min(stack_limit);
                    let value = count * unit_value;
                    candidates.push(Score {
                        blood: if blood { count } else { 0 },
                        preferred_heirlooms: if preferred { value } else { 0 },
                        gold: count * definition.gold,
                        heirlooms: value,
                        ..Score::default()
                    });
                    left -= count;
                }
            }
            candidates.sort_unstable_by_key(|value| Reverse(*value));
            candidates.into_iter().take(slots).fold(Score::default(), |mut total, stack| {
                total.premium += stack.premium;
                total.blood += stack.blood;
                total.preferred_heirlooms += stack.preferred_heirlooms;
                total.gold += stack.gold;
                total.heirlooms += stack.heirlooms;
                total
            })
        };

        // All available bag positions count. Replacing an existing stack
        // costs its value, so compare the best packed bag before and after.
        let before = pack(&held);
        let mut score = Score::default();
        for (key, &quantity) in loot {
            *held.entry(key.clone()).or_insert(0) += quantity;
            if let Some(definition) = self.values.get(key) {
                let merged = quantity.min(room.get(key).copied().unwrap_or(0));
                score.stacked_gold += merged * definition.gold;
                if key.0 == "heirloom" {
                    score.stacked_heirlooms += merged * Heirloom::from_id(&key.1).map_or(0, Heirloom::value);
                }
            }
        }
        let after = pack(&held);
        score.premium = after.premium - before.premium;
        score.blood = after.blood - before.blood;
        score.preferred_heirlooms = after.preferred_heirlooms - before.preferred_heirlooms;
        score.gold = after.gold - before.gold;
        score.heirlooms = after.heirlooms - before.heirlooms;
        score
    }
}
