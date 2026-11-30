//! Optional H1 sidecar. I1/I2 evidence remains unchanged; a present but invalid
//! sidecar refuses import. No trait count is synthesized from a missing row.
use crate::{
    battle_state::{ActorKey, BattleState, Side},
    native_runtime::RuntimeInput,
    trait_history::{HeroHistory, State},
};
use dd_data::combat::GameData;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
const H1_BYTES: usize = 205804;
const H2_BYTES: usize = H1_BYTES + 24 + 1024 * 0x90;
const HERO_BYTES: usize = 6428;
const MAP_BYTES: usize = 3132;
pub(crate) fn check_qualification_uses(raw: &[u8], uses: &[u8]) -> Result<(), String> {
    if raw.len() != H2_BYTES || &raw[..8] != b"DD004H2\0" {
        return Err("无法预测: qualification needs original H2 use vector".into());
    }
    let count = word(raw, H1_BYTES + 16) as usize;
    if count > 1024
        || uses.len() != count * 0x90
        || raw[H1_BYTES + 24..H1_BYTES + 24 + uses.len()] != *uses
    {
        return Err("无法预测: qualification and H2 skill-use raw bytes differ".into());
    }
    Ok(())
}
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn address(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hero {
    pub address: u64,
    pub guid: u32,
    pub selected_pointer: u64,
    pub selected_skill: Option<String>,
    pub affliction: u32,
    pub virtue: u32,
    pub pending_affliction: u32,
    pub pending_virtue: u32,
    pub afflictions: BTreeMap<u32, u32>,
    pub virtues: BTreeMap<u32, u32>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Input {
    pub version: u32,
    pub heroes: Vec<Hero>,
    pub skill_uses: Option<Vec<SkillUse>>,
    pub process_birth: u64,
    pub payload_sha256: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct SkillUse {
    pub round: u32,
    pub invalidating: bool,
    #[serde(skip_serializing)]
    pub actor: ActorKey,
    #[serde(skip_serializing)]
    pub skill_hash: u32,
    #[serde(skip_serializing)]
    pub cursor: u32,
    #[serde(skip_serializing)]
    pub(crate) actor_dot_clock: Option<crate::action_context::ActorDotClock>,
}
fn tree(b: &[u8]) -> Result<BTreeMap<u32, u32>, String> {
    let head = address(b, 0);
    let size = address(b, 8);
    let count = word(b, 56) as usize;
    if head == 0 || size > 64 || size != count as u64 || b[16 + 0x19] != 1 {
        return Err("无法预测: invalid H1 tree header".into());
    }
    let mut nodes = BTreeMap::new();
    let mut values = BTreeMap::new();
    let mut order = vec![];
    for i in 0..count {
        let at = 60 + i * 48;
        let p = address(b, at);
        let raw = &b[at + 8..at + 48];
        let key = word(raw, 0x1c);
        if p == 0
            || p == head
            || raw[0x19] != 0
            || raw[0x18] > 1
            || order.last().is_some_and(|(_, k)| *k >= key)
            || nodes.insert(p, raw).is_some()
            || values.insert(key, word(raw, 0x20)).is_some()
        {
            return Err("无法预测: invalid/duplicate/unsorted H1 tree node".into());
        }
        order.push((p, key));
    }
    let root = address(b, 24); // headRaw.parent.
    if address(b, 16) != order.first().map_or(head, |(p, _)| *p)
        || address(b, 32) != order.last().map_or(head, |(p, _)| *p)
    {
        return Err("无法预测: H1 tree extrema differ".into());
    }
    fn walk<'a>(
        p: u64,
        parent: u64,
        head: u64,
        nodes: &BTreeMap<u64, &'a [u8]>,
        seen: &mut BTreeSet<u64>,
        inorder: &mut Vec<u64>,
    ) -> Result<(), String> {
        if p == head {
            return Ok(());
        }
        let row = nodes
            .get(&p)
            .ok_or("无法预测: H1 tree link outside captured nodes")?;
        if !seen.insert(p) || seen.len() > 64 || address(row, 8) != parent {
            return Err("无法预测: H1 tree cycle/shared child/parent mismatch".into());
        }
        walk(address(row, 0), p, head, nodes, seen, inorder)?;
        inorder.push(p);
        walk(address(row, 16), p, head, nodes, seen, inorder)
    }
    let mut seen = BTreeSet::new();
    let mut traversed = vec![];
    walk(root, head, head, &nodes, &mut seen, &mut traversed)?;
    if traversed != order.iter().map(|(p, _)| *p).collect::<Vec<_>>() {
        return Err("无法预测: H1 tree is not exactly the captured in-order map".into());
    }
    Ok(values)
}
impl Input {
    pub(crate) fn checked_skill_rows<'a>(&self, raw: &'a [u8]) -> Result<&'a [u8], String> {
        let count = self.skill_uses.as_ref().ok_or("H2 skill history missing")?.len();
        if raw.len() != H2_BYTES || self.version != 2 || count > 1024
            || word(raw, H1_BYTES + 16) as usize != count
        {
            return Err("invalid H2 skill history extent".into());
        }
        Ok(&raw[H1_BYTES + 24..H1_BYTES + 24 + count * 0x90])
    }

    pub fn parse(
        raw: &[u8],
        runtime: &RuntimeInput,
        process_birth: u64,
        payload_sha256: String,
    ) -> Result<Self, String> {
        if raw.len() < 16 {
            return Err("无法预测: truncated native history header".into());
        }
        let version = match (&raw[..8], word(raw, 8), raw.len()) {
            (b"DD004H1\0", 1, H1_BYTES) => 1,
            (b"DD004H2\0", 2, H2_BYTES) => 2,
            _ => return Err("无法预测: unsupported native history envelope".into()),
        };
        if word(raw, 12) as usize != raw.len()
            || process_birth == 0
            || address(raw, 16) != runtime.root
            || word(raw, 24) != runtime.phase
            || word(raw, 28) != runtime.round
            || word(raw, 32) != runtime.cursor
            || word(raw, 36) != runtime.battle_seed
            || raw[40..104] != runtime.rules_object
        {
            return Err("无法预测: H1 header/runtime identity differs".into());
        }
        let count = word(raw, 104) as usize;
        let original = runtime.parties[0]
            .slots
            .iter()
            .flatten()
            .collect::<Vec<_>>();
        if count > 32 || count != original.len() {
            return Err("无法预测: H1 Hero count differs".into());
        }
        let mut heroes = vec![];
        for (i, actor) in original.iter().enumerate() {
            let row = &raw[108 + i * HERO_BYTES..108 + (i + 1) * HERO_BYTES];
            if address(row, 0) != actor.address || word(row, 8) != actor.guid {
                return Err("无法预测: H1 Hero identity differs".into());
            }
            let pointer = address(row, 12);
            let id = &row[20..148];
            let selected = if pointer == 0 {
                if id.iter().any(|b| *b != 0) {
                    return Err("无法预测: H1 null selection has a name".into());
                }
                None
            } else {
                let end = id
                    .iter()
                    .position(|b| *b == 0)
                    .ok_or("无法预测: H1 selection name not terminated")?;
                if end == 0
                    || !id[..end].iter().all(|b| (0x21..=0x7e).contains(b))
                    || id[end..].iter().any(|b| *b != 0)
                {
                    return Err("无法预测: invalid H1 selection name".into());
                }
                Some(String::from_utf8(id[..end].to_vec()).map_err(|e| e.to_string())?)
            };
            heroes.push(Hero {
                address: actor.address,
                guid: actor.guid,
                selected_pointer: pointer,
                selected_skill: selected,
                affliction: word(row, 148),
                virtue: word(row, 152),
                pending_affliction: word(row, 156),
                pending_virtue: word(row, 160),
                afflictions: tree(&row[164..164 + MAP_BYTES])?,
                virtues: tree(&row[164 + MAP_BYTES..])?,
            });
        }
        if raw[108 + count * HERO_BYTES..H1_BYTES]
            .iter()
            .any(|b| *b != 0)
        {
            return Err("无法预测: H1 unused Hero slots nonzero".into());
        }
        let skill_uses = if version == 2 {
            let vector = crate::native_runtime::NativeVector::read(raw, H1_BYTES, 0x90, 1024)?;
            let start = H1_BYTES + 24;
            let mut uses = vec![];
            let mut previous = 0;
            for i in 0..vector.count as usize {
                let row = &raw[start + i * 0x90..start + (i + 1) * 0x90];
                let round = word(row, 0x80);
                if round == 0 || round < previous || round > runtime.round || row[0x88] > 1 || row[0] > 1 {
                    return Err("无法预测: H2 native skill-log round/flag invalid".into());
                }
                uses.push(SkillUse {
                    round,
                    invalidating: row[0x88] != 0,
                    actor: ActorKey { side: if row[0]!=0 {Side::Heroes}else{Side::Monsters}, guid:word(row,4) },
                    skill_hash: word(row,0x28),
                    cursor: word(row,0x84),
                    actor_dot_clock: crate::action_context::ActorDotClock::from_flags(row[0x2c], row[0x2d]),
                });
                previous = round;
            }
            if raw[start + vector.count as usize * 0x90..]
                .iter()
                .any(|b| *b != 0)
            {
                return Err("无法预测: H2 unused skill-log slots nonzero".into());
            }
            Some(uses)
        } else {
            None
        };
        Ok(Self {
            version,
            skill_uses,
            heroes,
            process_birth,
            payload_sha256,
        })
    }
    pub(crate) fn apply(&self, state: &mut BattleState, game: &GameData) -> Result<(), String> {
        self.apply_with_native_movement(state, game, |_, _| false)
    }

    pub(crate) fn apply_with_native_movement(
        &self, state: &mut BattleState, game: &GameData,
        movement: impl Fn(ActorKey, u64) -> bool,
    ) -> Result<(), String> {
        let (library, _) = dd_data::library::json_library_ordered(
            &game.overlay,
            "shared/trait/",
            "trait_library.json",
            "traits",
        )?;
        let decode = |map: &BTreeMap<u32, u32>,
                      kind: &str|
         -> Result<BTreeMap<String, u32>, String> {
            map.iter()
                .map(|(key, count)| {
                    let names = library
                        .keys()
                        .filter(|id| dd_data::dson013::hash(id) == *key)
                        .collect::<Vec<_>>();
                    if names.len() != 1 {
                        return Err("无法预测: H1 unknown/ambiguous native trait hash".into());
                    }
                    let id = names[0];
                    let raw = dd_data::library::unique_json(&library, id, "native trait history")?;
                    if raw["overstress_type"] != kind {
                        return Err("无法预测: H1 history trait kind differs".into());
                    }
                    Ok((id.clone(), *count))
                })
                .collect()
        };
        let mut histories = vec![];
        let mut empty = BTreeSet::new();
        let mut retained = BTreeMap::new();
        for row in &self.heroes {
            let key = ActorKey {
                side: Side::Heroes,
                guid: row.guid,
            };
            let actor = state
                .actors
                .iter()
                .chain(&state.detached_actors)
                .find(|a| a.key == key)
                .ok_or("无法预测: H1 Hero not imported")?;
            for (field, hash) in [
                ("affliction_type_id", row.affliction),
                ("virtue_type_id", row.virtue),
            ] {
                let value = state
                    .properties
                    .original(&actor.document)?
                    .string(&format!("{}/{field}", actor.path))?;
                if (if value.is_empty() {
                    0
                } else {
                    dd_data::dson013::hash(&value)
                }) != hash
                {
                    return Err(
                        "无法预测: H1 current trait differs from original Hero serializer".into(),
                    );
                }
            }
            if row.pending_affliction != 0 || row.pending_virtue != 0 {
                return Err("无法预测: H1 pending trait at decision boundary".into());
            }
            if let Some(id) = &row.selected_skill {
                if id == "move" && movement(key, row.selected_pointer) {
                    // Movement carries no equipped-skill modifiers.
                    empty.insert(key);
                } else {
                    let equipped = actor
                        .definition
                        .skills
                        .iter()
                        .filter(|s| s.id == *id)
                        .count();
                    // Original59efac leaves the accepted class counterattack in
                    // Actor+8e0. Session37/probe0012 retains Highwayman's riposte1
                    // after a real counterattack. Preserve that input without
                    // treating it as an equipped/selectable player operation.
                    let riposte = usize::from(
                        actor
                            .definition
                            .mechanics
                            .riposte
                            .as_ref()
                            .is_some_and(|s| s.id == *id),
                    );
                    if equipped + riposte != 1 {
                        if riposte != 0 {
                            return Err(
                                "无法预测: ambiguous native equipped/class-riposte selection".into(),
                            );
                        }
                        return Err(
                            "无法预测: H1 selected skill absent/ambiguous in captured equipped skills"
                                .into(),
                        );
                    }
                    retained.insert(key, id.clone());
                }
            } else {
                empty.insert(key);
            }
            histories.push(HeroHistory {
                actor: key,
                afflictions: decode(&row.afflictions, "affliction")?,
                virtues: decode(&row.virtues, "virtue")?,
                permanent_virtue_buffs: vec![],
            });
        }
        state.input_context.known_empty_selections = empty;
        state.input_context.retained_skills = retained;
        if let Some(uses) = &self.skill_uses {
            state.input_context.hero_skill_uses = Some(
                uses.iter()
                    .map(|s| crate::action_context::SkillUse {
                        round: s.round,
                        invalidating: s.invalidating,
                        actor: Some(s.actor),skill_hash:Some(s.skill_hash),cursor:Some(s.cursor),
                        actor_dot_clock: s.actor_dot_clock,
                    })
                    .collect(),
            );
        }
        state.input_context.trait_history = Some(State {
            process_birth: self.process_birth,
            root: state.source_runtime.root,
            origin_input_sha256: self.payload_sha256.clone(),
            origin_prepared_utc: "native atomic H1 checkpoint".into(),
            completed_decisions: 0,
            unobserved_count_upper_bound: 0,
            heroes: histories,
        });
        Ok(())
    }
}
