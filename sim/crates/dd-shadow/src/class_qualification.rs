//! Original class friendship, exact corpse base ID and first matching mode.
//! All bytes are input fields. Native predicate/getter returns are not inputs.
use crate::legal_actions::Verdict;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Class {
    address: u64,
    hero: bool,
    prefix: Vec<u8>,
    mode_vector: Vec<u8>,
    modes: Vec<Vec<u8>>,
    monster_friendly: Option<u8>,
}
impl Class {
    pub fn from_raw(
        address: u64,
        hero: bool,
        prefix: Vec<u8>,
        mode_vector: Vec<u8>,
        modes: Vec<Vec<u8>>,
        monster_friendly: Option<u8>,
    ) -> Result<Self, String> {
        if address == 0
            || prefix.len() != 0x88
            || mode_vector.len() != 24
            || modes.len() > 64
            || modes.iter().any(|r| r.len() != 0x90)
            || hero == monster_friendly.is_some()
        {
            return Err("无法预测: complete class qualification shape/kind differs".into());
        }
        let ptr = |at| u64::from_le_bytes(mode_vector[at..at + 8].try_into().unwrap());
        let (begin, end, capacity) = (ptr(0), ptr(8), ptr(16));
        if end.checked_sub(begin) != Some(modes.len() as u64 * 0x90)
            || capacity < end
            || (capacity - begin) % 0x90 != 0
            || (begin == 0 && (end != 0 || capacity != 0))
        {
            return Err("无法预测: complete class mode vector differs".into());
        }
        let out = Self {
            address,
            hero,
            prefix,
            mode_vector,
            modes,
            monster_friendly,
        };
        out.id()?;
        out.base_id()?;
        Ok(out)
    }
    fn text(&self, at: usize) -> Result<&str, String> {
        let raw = &self.prefix[at..at + 64];
        let end = raw
            .iter()
            .position(|c| *c == 0)
            .ok_or("无法预测: class ID unterminated")?;
        std::str::from_utf8(&raw[..end]).map_err(|_| "无法预测: class ID encoding".into())
    }
    pub fn id(&self) -> Result<&str, String> {
        self.text(8)
    }
    pub fn address(&self) -> u64 {
        self.address
    }
    pub fn base_id(&self) -> Result<&str, String> {
        self.text(0x48)
    }
    pub fn is_corpse(&self) -> bool {
        // Native compares seven bytes, including the terminating NUL.
        &self.prefix[0x48..0x4f] == b"corpse\0"
    }
    pub fn friendly_raw(&self) -> u8 {
        if self.hero {
            1
        } else {
            self.monster_friendly.unwrap()
        }
    }
    pub fn friendly(&self) -> Verdict {
        Verdict::observed(self.friendly_raw() & 1 != 0)
    }
    pub fn mode(&self, mode: u32) -> Verdict {
        // Native linear scan stops at the first match; no sort/deduplication.
        let row = self
            .modes
            .iter()
            .find(|raw| u32::from_le_bytes(raw[0x20..0x24].try_into().unwrap()) == mode);
        Verdict::observed(row.is_none_or(|raw| raw[0x88] & 1 != 0))
    }
}
