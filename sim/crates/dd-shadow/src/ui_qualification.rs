//! Original7559c0 and the inline6f866d..6f875f UI gate. Raw Q6 inputs only:
//! no native returns, I/O, DSON, RNG, rendering or game callbacks.
use crate::battle_state::{ActorKey, Side};
use serde::Serialize;
use std::collections::BTreeSet;

pub const INPUT_BYTES: usize = 22033;
const ACTORS: usize = 8209;
const ACTOR_BYTES: usize = 384;
const GROUPS: usize = 365;
const GROUP_BYTES: usize = 1568;
fn word(raw: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(raw[at..at + 4].try_into().unwrap())
}
fn pointer(raw: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(raw[at..at + 8].try_into().unwrap())
}
fn fail(reason: &str) -> String {
    format!("无法预测: UI {reason}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Input {
    raw: Vec<u8>,
}
#[derive(Debug, Clone, Copy)]
pub struct Actor<'a> {
    raw: &'a [u8],
}
impl Actor<'_> {
    pub fn address(&self) -> u64 {
        pointer(self.raw, 0)
    }
    pub fn key(&self) -> ActorKey {
        ActorKey {
            side: if word(self.raw, 12) == 0 {
                Side::Heroes
            } else {
                Side::Monsters
            },
            guid: word(self.raw, 8),
        }
    }
    pub fn is_hero(&self) -> bool {
        word(self.raw, 16) == 1
    }
    pub fn hp_bits(&self) -> u32 {
        word(self.raw, 20)
    }
    pub fn control_guid(&self) -> u32 {
        word(self.raw, 24)
    }
    pub fn control_duration(&self) -> u32 {
        word(self.raw, 28)
    }
    pub fn override_raw(&self) -> u8 {
        self.raw[43]
    }
    pub fn definition(&self) -> u64 {
        pointer(self.raw, 374)
    }
    pub(crate) fn ordinary_pass_actor(&self) -> bool {
        // Original 6f86ac and 6f86b5. These UI-side bytes lack a
        // shadow-state writer, so a nonzero source cannot seed a projection.
        self.is_hero() && self.raw[36] == 0 && self.raw[53] == 0
    }
    fn components(&self, fx: impl Fn(usize) -> u64) -> (bool, bool) {
        let hp = f32::from_bits(self.hp_bits());
        let general_dead = hp < 0.0 || self.raw[41] != 0;
        let skip = if self.is_hero() || self.override_raw() != 0 {
            general_dead
        } else {
            self.raw[382] != 0 || (self.raw[383] != 0 && hp <= 0.0)
        };
        let slot = |i| word(self.raw, 54 + i * 0x20);
        let mut a = !skip && (0..10).any(|i| fx(i) != 0 && slot(i) == 1);
        // The second scan examines ALL slots, including disabled globals.
        if a && self.override_raw() != 0 && (0..10).any(|i| slot(i) == 2) {
            a = false;
        }
        (a, self.raw[32] != 0 && self.raw[34] == 0)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Evaluation {
    pub input_idle: bool,
    pub pass_button_gate: bool,
    /// Original callback's selected-index conjunction. Its actual callback and
    /// MoveSkill execution are still unaccepted; this is not an operation set.
    pub pass_callback_candidate: bool,
    pub pass_execution_certified: bool,
}
impl Input {
    pub fn decode(raw: Vec<u8>) -> Result<Self, String> {
        if raw.len() != INPUT_BYTES {
            return Err(fail("packet length"));
        }
        if &raw[..8] != b"DD004UI\0" || word(&raw, 8) != 1 || word(&raw, 12) as usize != INPUT_BYTES
        {
            return Err(fail("packet schema"));
        }
        if [16, 24, 32, 156, 164, 357]
            .iter()
            .any(|at| pointer(&raw, *at) == 0)
        {
            return Err(fail("required context pointer absent"));
        }
        let name = &raw[172..236];
        let end = name
            .iter()
            .position(|c| *c == 0)
            .ok_or_else(|| fail("mode name unterminated"))?;
        let name = std::str::from_utf8(&name[..end]).map_err(|_| fail("mode name encoding"))?;
        if name.is_empty() || name.eq_ignore_ascii_case("arena_mp") {
            return Err(fail("arena/empty mode forbidden; single-player only"));
        }
        if raw[172 + end + 1..236].iter().any(|b| *b != 0) {
            return Err(fail("mode name unused bytes nonzero"));
        }
        if pointer(&raw, 244) == 0 && raw[252..277].iter().any(|b| *b != 0) {
            return Err(fail("null interaction has data"));
        }
        let count = word(&raw, 8205) as usize;
        if count > 36 {
            return Err(fail("actor count"));
        }
        let mut addresses = BTreeSet::new();
        let mut last_party = 0;
        for a in raw[ACTORS..ACTORS + count * ACTOR_BYTES].chunks_exact(ACTOR_BYTES) {
            let party = word(a, 12);
            let kind = word(a, 16);
            if pointer(a, 0) == 0
                || !addresses.insert(pointer(a, 0))
                || party > 1
                || party < last_party
                || !matches!(kind, 1 | 2)
                || pointer(a, 374) == 0
            {
                return Err(fail("actor identity/kind/order"));
            }
            last_party = party;
            if !f32::from_bits(word(a, 20)).is_finite() {
                return Err(fail("nonfinite HP not aligned"));
            }
            if kind == 1 && a[382..384] != [0, 0] {
                return Err(fail("Hero carries Monster-only data"));
            }
        }
        if raw[ACTORS + count * ACTOR_BYTES..].iter().any(|b| *b != 0) {
            return Err(fail("unused actor storage nonzero"));
        }
        if pointer(&raw, 140) != 0 && !addresses.contains(&pointer(&raw, 140)) {
            return Err(fail("current actor not captured"));
        }
        for i in 0..5 {
            let g = &raw[GROUPS + i * GROUP_BYTES..GROUPS + (i + 1) * GROUP_BYTES];
            let count = word(g, 4) as usize;
            if word(g, 0) != i as u32 + 5 || count > 128 {
                return Err(fail("modal group/index/count"));
            }
            let (begin, end, cap) = (pointer(g, 8), pointer(g, 16), pointer(g, 24));
            if end.checked_sub(begin) != Some(count as u64 * 8)
                || cap < end
                || (cap - begin) % 8 != 0
                || (begin == 0 && (end != 0 || cap != 0))
            {
                return Err(fail("complete modal vector differs"));
            }
            if (0..count).any(|n| pointer(g, 32 + n * 12) == 0) {
                return Err(fail("null active widget"));
            }
            if g[32 + count * 12..].iter().any(|b| *b != 0) {
                return Err(fail("unused widget storage nonzero"));
            }
        }
        Ok(Self { raw })
    }
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }
    pub fn root(&self) -> u64 {
        pointer(&self.raw, 16)
    }
    pub fn display(&self) -> u64 {
        pointer(&self.raw, 24)
    }
    pub fn selected_index(&self) -> u32 {
        word(&self.raw, 132)
    }
    pub fn phase(&self) -> u32 {
        word(&self.raw, 120)
    }
    pub fn current(&self) -> u64 {
        pointer(&self.raw, 140)
    }
    pub fn selected(&self) -> u64 {
        pointer(&self.raw, 148)
    }
    pub fn quest_name(&self) -> &str {
        let name = &self.raw[172..236];
        std::str::from_utf8(name.split(|c| *c == 0).next().unwrap()).unwrap()
    }
    pub fn actors(&self) -> impl Iterator<Item = Actor<'_>> {
        let count = word(&self.raw, 8205) as usize;
        self.raw[ACTORS..ACTORS + count * ACTOR_BYTES]
            .chunks_exact(ACTOR_BYTES)
            .map(|raw| Actor { raw })
    }
    fn idle(&self) -> Result<bool, String> {
        let raw = &self.raw;
        if self.actors().any(|a| {
            let (x, y) = a.components(|i| pointer(raw, 40 + i * 8));
            x || y
        }) {
            return Ok(false);
        }
        if pointer(raw, 277 + 0x40) != 0 || pointer(raw, 349) != 0 {
            return Ok(false);
        }
        for i in 0..5 {
            let at = GROUPS + i * GROUP_BYTES;
            if (0..word(raw, at + 4) as usize).any(|n| word(raw, at + 32 + n * 12 + 8) != 0) {
                return Ok(false);
            }
        }
        if pointer(raw, 285) != pointer(raw, 293)
            || pointer(raw, 277) != 0
            || self.actors().any(|a| a.raw[39] != 0)
        {
            return Ok(false);
        }
        if word(raw, 236) == word(raw, 240) {
            if pointer(raw, 244) == 0 {
                return Err(fail("interaction inputs absent on matching type"));
            }
            if pointer(raw, 253) != pointer(raw, 261) || raw[252] != 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub fn evaluate(&self) -> Result<Evaluation, String> {
        let raw = &self.raw;
        let input_idle = self.idle()?;
        let eligible = self
            .actors()
            .find(|a| a.address() == self.current())
            .is_some_and(|a| {
                let controlled = a.control_guid() != 0 && a.control_duration() != 0;
                (a.is_hero() != controlled)
                    && a.raw[36] == 0
                    && a.raw[53] == 0
                    && (!controlled || a.override_raw() != 0)
            });
        let phase = self.phase().wrapping_sub(28) <= 2 || raw[137] != 0;
        let gate = eligible
            && phase
            && self.current() == self.selected()
            && word(raw, 124) == 0
            && word(raw, 128) == 0
            && input_idle
            && raw[139] == 0;
        Ok(Evaluation {
            input_idle,
            pass_button_gate: gate,
            pass_callback_candidate: gate && word(raw, 132) == u32::MAX,
            pass_execution_certified: false,
        })
    }
}
