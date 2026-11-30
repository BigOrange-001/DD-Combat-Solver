//! Decode the bounded 004 native input envelope. Raw inventory and unnamed
//! queue bytes are evidence, not an invented semantic inventory/AI model.
use crate::native_dson::Document;
use dd_rng_exact::Minstd;
use serde::Serialize;
use std::collections::BTreeMap;

pub const INPUT_BYTES: usize = 374_736;
const QUEUE_AT: usize = 208;
const ACTORS_AT: usize = 1232;
pub(crate) const BAG_STRIDE: usize = 0x5a8;
fn word(raw: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(raw[at..at + 4].try_into().unwrap())
}
fn address(raw: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(raw[at..at + 8].try_into().unwrap())
}
fn flag(raw: &[u8], at: usize) -> Result<bool, String> {
    match word(raw, at) {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(format!("无法预测: invalid native runtime flag at {at}")),
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct Float32 {
    pub bits: u32,
    pub value: f64,
}
impl Float32 {
    fn finite(bits: u32) -> Result<Self, String> {
        let value = f32::from_bits(bits);
        if !value.is_finite() {
            return Err("无法预测: non-finite native runtime float".into());
        }
        Ok(Self {
            bits,
            value: f64::from(value),
        })
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct NativeVector {
    pub begin: u64,
    pub end: u64,
    pub count: u32,
    pub stride: u32,
}
impl NativeVector {
    pub(crate) fn read(raw: &[u8], at: usize, stride: u32, capacity: u32) -> Result<Self, String> {
        let value = Self {
            begin: address(raw, at),
            end: address(raw, at + 8),
            count: word(raw, at + 16),
            stride: word(raw, at + 20),
        };
        if value.stride != stride
            || value.count > capacity
            || value
                .begin
                .checked_add(u64::from(value.count) * u64::from(stride))
                != Some(value.end)
            || (value.begin == 0 && value.end != 0)
        {
            return Err(format!("无法预测: invalid native runtime vector at {at}"));
        }
        Ok(value)
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct Actor {
    pub address: u64,
    pub guid: u32,
    pub is_hero: bool,
    pub formation_mask: u32,
    pub hp: Float32,
    pub stress: Option<Float32>,
    /// Version1 did not capture this value: absence is never filled with zero.
    pub skill_rank_override: Option<u32>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Party {
    pub vector: NativeVector,
    pub slots: Vec<Option<Actor>>,
}
#[derive(Debug, Clone, Serialize)]
pub struct QueueActor {
    pub address: u64,
    pub guid: u32,
}
#[derive(Debug, Clone, Serialize)]
pub struct QueueSlot {
    pub raw: Vec<u8>,
    pub actor: Option<QueueActor>,
}
#[derive(Debug, Clone, Serialize)]
pub struct RuntimeInput {
    pub version: u32,
    pub root: u64,
    pub phase: u32,
    pub round: u32,
    pub cursor: u32,
    pub battle_seed: u32,
    pub rules_seed: u32,
    pub rules_object: Vec<u8>,
    pub torch: Float32,
    // May be an inactive sentinel: retain bits without inventing a range.
    pub ambush_torch_bits: u32,
    pub queue_vector: NativeVector,
    pub queue: Vec<QueueSlot>,
    pub parties: Vec<Party>,
    pub bag_vector: NativeVector,
    pub bag_raw: Vec<u8>,
    #[serde(skip)]
    raw: Vec<u8>,
}
impl RuntimeInput {
    /// Original SaveBattle walks the full queue twice (heroes, monsters).
    /// Both passes decrement the SAME saved cursor for a null slot at/before
    /// its current value. Preserve this original behavior, not a guessed
    /// one-pass compacted cursor. Runtime cursor/queue remain unchanged.
    pub fn serialized_cursor(&self) -> u32 {
        let mut saved = self.cursor;
        for _ in 0..2 {
            for (index, slot) in self.queue.iter().enumerate() {
                if slot.actor.is_none() && saved != 0 && index <= saved as usize {
                    saved -= 1;
                }
            }
        }
        saved
    }
    pub fn parse(raw: &[u8]) -> Result<Self, String> {
        Self::parse_input(raw, false, false)
    }

    pub(crate) fn parse_live_decision(raw: &[u8]) -> Result<Self, String> {
        Self::parse_input(raw, true, false)
    }

    /// Component parser for the Steam observer, which preserves phase 30 as read.
    /// Callers must bind the observed targeting skill to the corresponding H2.
    pub fn parse_steam_decision(raw: &[u8]) -> Result<Self, String> {
        Self::parse_input(raw, false, true)
    }

    fn parse_input(raw: &[u8], allow_monster: bool, steam: bool) -> Result<Self, String> {
        if raw.len() < 16 {
            return Err("无法预测: truncated native runtime header".into());
        }
        let (version, actor_stride, bag_at) = match (&raw[..8], word(raw, 8), raw.len()) {
            (b"DD004I1\0", 1, 374_480) => (1, 40, 3792),
            (b"DD004I2\0", 2, INPUT_BYTES) => (2, 44, 4048),
            _ => return Err("无法预测: unsupported native runtime input envelope".into()),
        };
        if word(raw, 12) as usize != raw.len() {
            return Err("无法预测: unsupported/truncated native runtime input envelope".into());
        }
        let phase = word(raw, 16);
        let valid_phase = phase == 29 || (steam && phase == 30);
        if !valid_phase || (steam && version != 2) || address(raw, 40) == 0 {
            return Err("无法预测: runtime input is not a native pre-selection decision".into());
        }
        let queue_vector = NativeVector::read(raw, 112, 24, 32)?;
        let bag_vector = NativeVector::read(raw, 136, BAG_STRIDE as u32, 256)?;
        let mut parties = Vec::new();
        let mut by_address = BTreeMap::new();
        for side in 0..2 {
            let vector = NativeVector::read(raw, 160 + side * 24, 8, 32)?;
            let mut slots = Vec::new();
            for index in 0..vector.count as usize {
                let at = ACTORS_AT + (side * 32 + index) * actor_stride;
                let pointer = address(raw, at);
                if word(raw, at + 12) != side as u32 || word(raw, at + 16) != index as u32 {
                    return Err("无法预测: native runtime party/index mismatch".into());
                }
                if !flag(raw, at + 8)? {
                    if pointer != 0 || raw[at + 20..at + actor_stride].iter().any(|v| *v != 0) {
                        return Err("无法预测: nonempty absent native actor".into());
                    }
                    slots.push(None);
                    continue;
                }
                let is_hero = flag(raw, at + 24)?;
                let actor = Actor {
                    address: pointer,
                    guid: word(raw, at + 20),
                    is_hero,
                    formation_mask: word(raw, at + 28),
                    hp: Float32::finite(word(raw, at + 32))?,
                    stress: if is_hero {
                        Some(Float32::finite(word(raw, at + 36))?)
                    } else {
                        None
                    },
                    skill_rank_override: if is_hero && version >= 2 {
                        Some(word(raw, at + 40))
                    } else {
                        None
                    },
                };
                if pointer == 0
                    || by_address.insert(pointer, (side, actor.guid)).is_some()
                    || (!is_hero
                        && (word(raw, at + 36) != 0 || (version >= 2 && word(raw, at + 40) != 0)))
                    || actor.skill_rank_override.is_some_and(|v| v > 255)
                {
                    return Err("无法预测: duplicate/invalid native actor identity".into());
                }
                slots.push(Some(actor));
            }
            parties.push(Party { vector, slots });
        }
        let mut queue = Vec::new();
        for index in 0..queue_vector.count as usize {
            let at = QUEUE_AT + index * 32;
            let pointer = address(raw, at);
            let guid = word(raw, at + 28);
            let present = flag(raw, at + 24)?;
            if present != (pointer != 0) || (!present && guid != 0) {
                return Err("无法预测: native queue presence mismatch".into());
            }
            // Removed actors may have a still-live queue slot. Preserve its
            // original ID; do not fabricate membership in a current party.
            if let Some((_, party_guid)) = by_address.get(&pointer)
                && *party_guid != guid
            {
                return Err("无法预测: queue/party GUID mismatch".into());
            }
            queue.push(QueueSlot {
                raw: raw[at..at + 24].to_vec(),
                actor: present.then_some(QueueActor {
                    address: pointer,
                    guid,
                }),
            });
        }
        let cursor = word(raw, 24);
        let current = queue
            .get(cursor as usize)
            .and_then(|row| row.actor.as_ref())
            .ok_or("无法预测: missing current native queue actor")?;
        if !allow_monster && !parties[0]
            .slots
            .iter()
            .flatten()
            .any(|a| a.address == current.address && a.is_hero)
        {
            return Err("无法预测: current actor is not a friendly hero".into());
        }
        let battle_seed = word(raw, 28);
        let rules_seed = word(raw, 56); // Wrapped Rules object +8, independently proven in corpus.
        Minstd::from_state(battle_seed)?;
        Minstd::from_state(rules_seed)?;
        Ok(Self {
            version,
            root: address(raw, 40),
            phase,
            round: word(raw, 20),
            cursor,
            battle_seed,
            rules_seed,
            rules_object: raw[48..112].to_vec(),
            torch: Float32::finite(word(raw, 32))?,
            ambush_torch_bits: word(raw, 36),
            queue_vector,
            queue,
            parties,
            bag_raw: raw[bag_at..bag_at + bag_vector.count as usize * BAG_STRIDE].to_vec(),
            bag_vector,
            raw: raw.to_vec(),
        })
    }
    /// Lossless retention only; this does not certify semantic round-tripping.
    pub fn source_bytes(&self) -> &[u8] {
        &self.raw
    }

    /// Compare overlap with the original Battle/Hero writer. Crucially, retain
    /// original full-slot indices while checking each side's saved subsequence.
    pub fn check_battle_core(&self, doc: &Document) -> Result<usize, String> {
        self.check_battle_core_mode(doc, false)
    }
    fn check_battle_core_mode(&self, doc: &Document, allow_controlled: bool) -> Result<usize, String> {
        let prefix = "/base_root/battle";
        for (field, value) in [
            ("seed", self.battle_seed),
            ("round", self.round),
            ("currentturn", self.serialized_cursor()),
        ] {
            if doc.u32(&format!("{prefix}/{field}"))? != value {
                return Err(format!("无法预测: runtime/DSON {field} mismatch"));
            }
        }
        let by_address: BTreeMap<_, _> = self
            .parties
            .iter()
            .enumerate()
            .flat_map(|(side, party)| {
                party
                    .slots
                    .iter()
                    .flatten()
                    .map(move |actor| (actor.address, (side, actor)))
            })
            .collect();
        let mut counters = [0usize; 2];
        for slot in &self.queue {
            let Some(entry) = &slot.actor else { continue };
            let (side, actor) = by_address.get(&entry.address).ok_or(
                "无法预测: queue actor absent from known party; serialized side cannot be proven",
            )?;
            // SaveBattle partitions by native IsHero, not by an arbitrary
            // initiative sort. Unknown hero-on-enemy cases stay unavailable.
            if actor.is_hero != (*side == 0) && !(allow_controlled && actor.is_hero && *side == 1) {
                return Err("无法预测: hero/party mismatch in initiative projection".into());
            }
            let saved_side = usize::from(!actor.is_hero);
            let side_name = if saved_side == 0 { "heroes" } else { "monsters" };
            let path = format!("{prefix}/initiative/{side_name}/{}", counters[saved_side]);
            let id = if saved_side == 0 {
                "roster_guid"
            } else {
                "battle_guid"
            };
            if doc.u32(&format!("{path}/{id}"))? != entry.guid
                || doc.u32(&format!("{path}/initiative"))? != word(&slot.raw, 8)
                || doc.byte(&format!("{path}/is_bonus"))? != slot.raw[12]
                || doc.u32(&format!("{path}/combat_skill_id_override"))? != word(&slot.raw, 16)
                || (doc.field(&format!("{path}/is_daze_deferred")).is_ok()
                    && doc.byte(&format!("{path}/is_daze_deferred"))? != slot.raw[20])
            {
                return Err(format!(
                    "无法预测: original full queue / DSON mismatch at {path}"
                ));
            }
            counters[saved_side] += 1;
        }
        for (side, name) in ["heroes", "monsters"].iter().enumerate() {
            if doc.children(&format!("{prefix}/initiative/{name}"))?.len() != counters[side] {
                return Err("无法预测: original initiative has additional/missing records".into());
            }
        }
        Ok(counters.iter().sum())
    }
    pub fn check_battle(&self, doc: &Document) -> Result<usize, String> {
        self.check_battle_mode(doc, false)
    }

    pub(crate) fn check_battle_mode(&self, doc: &Document, allow_controlled: bool) -> Result<usize, String> {
        let count = self.check_battle_core_mode(doc, allow_controlled)?;
        let snapshots = doc.children("/base_root/hero_snapshots")?;
        if snapshots.len() != self.parties[0].slots.len() {
            return Err("无法预测: Hero snapshot / party count mismatch".into());
        }
        for (index, slot) in self.parties[0].slots.iter().enumerate() {
            let actor = slot
                .as_ref()
                .ok_or("无法预测: absent Hero in original snapshot")?;
            let path = format!("/base_root/hero_snapshots/{index}");
            if doc.u32(&format!("{path}/actor/current_hp"))? != actor.hp.bits
                || doc.u32(&format!("{path}/m_Stress"))?
                    != actor.stress.as_ref().ok_or("missing Hero stress")?.bits
            {
                return Err(format!(
                    "无法预测: Hero HP/stress overlap differs at {path}"
                ));
            }
        }
        Ok(count)
    }
}
