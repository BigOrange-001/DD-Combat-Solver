//! Native build 28063 RNG primitives. Verified scope is recorded in docs/rng-model.md.
//! A native integer/float wrapper emits its nested uniform record first: these
//! log records share one seed advancement, rather than consuming another draw.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub mod trace;

pub const MODULUS: u32 = 2_147_483_647;
pub const MULTIPLIER: u32 = 16_807;
pub const DEFAULT_SEED: u32 = 0x17fa1;
pub const INVERSE_MULTIPLIER: u32 = 1_407_677_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Minstd {
    #[serde(deserialize_with = "validated_state")]
    state: u32,
}
fn validated_state<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let state = u32::deserialize(d)?;
    Minstd::from_state(state)
        .map(|v| v.state())
        .map_err(serde::de::Error::custom)
}
impl Minstd {
    /// Import an existing state; zero is invalid here, never silently reseeded.
    pub fn from_state(state: u32) -> Result<Self, String> {
        if state == 0 || state >= MODULUS {
            return Err(format!("无法预测: unsupported minstd state {state}"));
        }
        Ok(Self { state })
    }
    /// Explicit original Reseed(seed), distinct from importing a current state.
    pub fn seeded(seed: u32) -> Result<Self, String> {
        Self::from_state(if seed == 0 { DEFAULT_SEED } else { seed })
    }
    pub fn state(&self) -> u32 {
        self.state
    }
    pub fn step(&mut self) -> u32 {
        self.state = ((u64::from(self.state) * u64::from(MULTIPLIER)) % u64::from(MODULUS)) as u32;
        self.state
    }
    pub fn uniform(&mut self) -> f32 {
        self.step() as f32 * f32::from_bits(0x3000_0000)
    }
    pub fn int_n(&mut self, n: u32) -> u32 {
        let raw = (self.uniform() * n as f32).trunc() as u64;
        if n != 0 && raw == u64::from(n) {
            n - 1
        } else {
            raw as u32
        }
    }
    pub fn int_range(&mut self, a: i32, b: i32) -> Result<i32, String> {
        if a > b {
            return Err("无法预测: reversed native integer bounds".into());
        }
        let width = (i64::from(b) - i64::from(a) + 1) as u64;
        if width > u64::from(u32::MAX) {
            return Err("无法预测: overflowing native integer range".into());
        }
        Ok(a.wrapping_add(self.int_n(width as u32) as i32))
    }
    pub fn float_range(&mut self, a: f32, b: f32) -> Result<f32, String> {
        if !a.is_finite() || !b.is_finite() {
            return Err("无法预测: non-finite native float bounds".into());
        }
        let u = self.uniform();
        let width = b - a;
        let scaled = u * width;
        Ok(scaled + a)
    }
    /// Bool and normal have no original corpus observations yet. In particular
    /// normal is a three-component unit vector, not std::normal_distribution.
    pub fn bool_unverified(&mut self) -> Result<bool, String> {
        Err("无法预测: native bool mapping has no recorded coverage".into())
    }
    pub fn normal_unverified(&mut self) -> Result<[f32; 3], String> {
        Err("无法预测: native normal vector mapping has no recorded coverage".into())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Streams {
    states: BTreeMap<String, Minstd>,
}
impl<'de> Deserialize<'de> for Streams {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            states: BTreeMap<String, Minstd>,
        }
        let raw = Raw::deserialize(d)?;
        Streams::import(
            raw.states
                .into_iter()
                .map(|(name, rng)| (name, rng.state()))
                .collect(),
        )
        .map_err(serde::de::Error::custom)
    }
}
impl Streams {
    pub fn import(states: BTreeMap<String, u32>) -> Result<Self, String> {
        for required in ["Rules", "Battle"] {
            if !states.contains_key(required) {
                return Err(format!("无法预测: missing RNG stream {required}"));
            }
        }
        Ok(Self {
            states: states
                .into_iter()
                .map(|(k, v)| Ok((k, Minstd::from_state(v)?)))
                .collect::<Result<_, String>>()?,
        })
    }
    pub fn get_mut(&mut self, name: &str) -> Result<&mut Minstd, String> {
        self.states
            .get_mut(name)
            .ok_or_else(|| format!("无法预测: unknown RNG stream {name}"))
    }
    pub fn snapshot(&self) -> BTreeMap<String, u32> {
        self.states
            .iter()
            .map(|(k, v)| (k.clone(), v.state()))
            .collect()
    }
}
