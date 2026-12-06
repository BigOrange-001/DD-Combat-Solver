//! Semantic labels and the original nested log shape. A label identifies why
//! a simulator calls the primitive; it is not inferred from an expected trace.
use crate::Minstd;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Call {
    Uniform,
    IntN(u32),
    IntRange(i32, i32),
    FloatRange(f32, f32),
    Reseed(u32),
    GetSeed,
    Bool,
    Normal,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub stream: String,
    pub semantic: String,
    pub call: Call,
    pub value: String,
    pub seed: u32,
}
impl Record {
    pub fn native(&self, pid: u32) -> String {
        let body = match self.call {
            Call::Uniform => format!("Random uniform: {} Seed: {}", self.value, self.seed),
            Call::IntN(n) => format!(
                "Random int range: {} Value: {} Seed: {}",
                n as i32, self.value, self.seed
            ),
            Call::IntRange(a, b) => format!(
                "Random int range A,B: {a} , {b} Value: {} Seed: {}",
                self.value, self.seed
            ),
            Call::FloatRange(a, b) => format!(
                "Random float A,B: {:.10} , {:.10} Value: {} Seed: {}",
                f64::from(a),
                f64::from(b),
                self.value,
                self.seed
            ),
            Call::Reseed(seed) => format!("Reseed seed {}", seed as i32),
            Call::GetSeed => format!("Get seed {}", self.seed),
            Call::Bool | Call::Normal => unreachable!("unverified call cannot emit a record"),
        };
        format!("PID: {pid} Name: {} {body}", self.stream)
    }
}
/// Recorder choice changes observation only; all numeric work is shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recording {
    Differential,
    Search,
}
#[derive(Debug, Clone, Copy)]
pub enum Outcome {
    Float(f32),
    Int(i32),
    Seed(u32),
}
pub trait OutcomeType: Sized {
    fn from_outcome(value: Outcome) -> Result<Self, String>;
}
impl OutcomeType for f32 {
    fn from_outcome(v: Outcome) -> Result<Self, String> {
        match v {
            // The pre-refactor mechanism consumed the ten-decimal native
            // log representation. Preserve that exact boundary conversion
            // without allocating a String, in both recorder modes.
            Outcome::Float(f) => Ok(((f64::from(f) * 1e10).round_ties_even() / 1e10) as f32),
            _ => Err("RNG outcome is not f32".into()),
        }
    }
}
impl OutcomeType for i32 {
    fn from_outcome(v: Outcome) -> Result<Self, String> {
        match v {
            Outcome::Int(i) => Ok(i),
            Outcome::Seed(i) => i.try_into().map_err(|_| "RNG seed exceeds i32".into()),
            _ => Err("RNG outcome is not i32".into()),
        }
    }
}
impl OutcomeType for u32 {
    fn from_outcome(v: Outcome) -> Result<Self, String> {
        match v {
            Outcome::Int(i) => i.try_into().map_err(|_| "RNG result is negative".into()),
            Outcome::Seed(i) => Ok(i),
            _ => Err("RNG outcome is not u32".into()),
        }
    }
}
impl Outcome {
    pub fn parse<T: OutcomeType>(self) -> Result<T, String> {
        T::from_outcome(self)
    }
    fn text(self) -> String {
        match self {
            Self::Float(f) => format!("{:.10}", f64::from(f)),
            Self::Int(i) => i.to_string(),
            Self::Seed(i) => i.to_string(),
        }
    }
}
#[derive(Debug, Clone)]
pub struct TaggedRng {
    stream: Arc<str>,
    rng: Minstd,
    pub records: Vec<Record>,
    recording: Recording,
    messages: u64,
}
impl TaggedRng {
    pub fn from_state(stream: &str, state: u32) -> Result<Self, String> {
        if stream.is_empty() || stream.chars().any(char::is_whitespace) {
            return Err("无法预测: invalid native RNG stream name".into());
        }
        Ok(Self {
            stream: stream.into(),
            rng: Minstd::from_state(state)?,
            records: vec![],
            recording: Recording::Differential,
            messages: 0,
        })
    }
    pub fn state(&self) -> u32 {
        self.rng.state()
    }
    fn emit(&mut self, semantic: &str, call: Call, value: Outcome) {
        self.messages += 1;
        if self.recording == Recording::Differential {
            self.records.push(Record {
                stream: self.stream.to_string(),
                semantic: semantic.into(),
                call,
                value: value.text(),
                seed: self.state(),
            });
        }
    }
    fn uniform(&mut self, semantic: &str) -> f32 {
        let value = self.rng.uniform();
        self.emit(semantic, Call::Uniform, Outcome::Float(value));
        value
    }
    fn int_n(&mut self, semantic: &str, n: u32) -> u32 {
        let raw = (self.uniform(semantic) * n as f32).trunc() as u64;
        let value = if n != 0 && raw == u64::from(n) {
            n - 1
        } else {
            raw as u32
        };
        self.emit(semantic, Call::IntN(n), Outcome::Int(value as i32));
        value
    }
    pub fn call(&mut self, semantic: &str, call: Call) -> Result<String, String> {
        self.draw(semantic, call).map(Outcome::text)
    }
    pub fn draw(&mut self, semantic: &str, call: Call) -> Result<Outcome, String> {
        if self.recording == Recording::Differential && semantic.trim().is_empty() {
            return Err("无法预测: RNG semantic label is required".into());
        }
        Ok(match call {
            Call::Uniform => Outcome::Float(self.uniform(semantic)),
            Call::IntN(n) => Outcome::Int(self.int_n(semantic, n) as i32),
            Call::IntRange(a, b) => {
                let width = i64::from(b) - i64::from(a) + 1;
                if width <= 0 || width > i64::from(u32::MAX) {
                    return Err("无法预测: unsupported native integer range".into());
                }
                let value = Outcome::Int(a.wrapping_add(self.int_n(semantic, width as u32) as i32));
                self.emit(semantic, call.clone(), value);
                value
            }
            Call::FloatRange(a, b) => {
                if !a.is_finite() || !b.is_finite() {
                    return Err("无法预测: non-finite float bounds".into());
                }
                let u = self.uniform(semantic);
                let width = b - a;
                let scaled = u * width;
                let value = Outcome::Float(scaled + a);
                self.emit(semantic, call.clone(), value);
                value
            }
            Call::Reseed(seed) => {
                self.rng = Minstd::seeded(seed)?;
                let value = Outcome::Seed(self.state());
                self.emit(semantic, call.clone(), value);
                value
            }
            Call::GetSeed => {
                let value = Outcome::Seed(self.state());
                self.emit(semantic, call.clone(), value);
                value
            }
            Call::Bool => return self.rng.bool_unverified().map(|_| unreachable!()),
            Call::Normal => return self.rng.normal_unverified().map(|_| unreachable!()),
        })
    }
}

/// Original streams share a chronological trace, never a generator state.
/// The caller supplies the semantic label before observing the result.
#[derive(Debug, Clone)]
pub struct TracedStreams {
    streams: BTreeMap<Arc<str>, TaggedRng>,
    records: Vec<Record>,
    recording: Recording,
    messages: u64,
}
impl TracedStreams {
    pub fn from_states(states: BTreeMap<String, u32>) -> Result<Self, String> {
        let states = crate::Streams::import(states)?.snapshot();
        Ok(Self {
            streams: states
                .into_iter()
                .map(|(name, state)| {
                    Ok((
                        Arc::<str>::from(name.as_str()),
                        TaggedRng::from_state(&name, state)?,
                    ))
                })
                .collect::<Result<_, String>>()?,
            records: vec![],
            recording: Recording::Differential,
            messages: 0,
        })
    }
    pub fn recording(&self) -> Recording {
        self.recording
    }
    pub fn set_recording(&mut self, recording: Recording) {
        self.recording = recording;
        self.records.clear();
        for rng in self.streams.values_mut() {
            rng.recording = recording;
            rng.records.clear();
        }
    }
    pub fn message_count(&self) -> u64 {
        self.messages
    }
    pub fn call(&mut self, stream: &str, semantic: &str, call: Call) -> Result<String, String> {
        self.draw(stream, semantic, call).map(Outcome::text)
    }
    pub fn draw(
        &mut self,
        stream: &str,
        semantic: impl std::fmt::Display,
        call: Call,
    ) -> Result<Outcome, String> {
        let label = if self.recording == Recording::Differential {
            semantic.to_string()
        } else {
            String::new()
        };
        let rng = self
            .streams
            .get_mut(stream)
            .ok_or_else(|| format!("无法预测: unknown RNG stream {stream}"))?;
        let begin = rng.records.len();
        let count = rng.messages;
        let value = rng.draw(&label, call)?;
        self.messages += rng.messages - count;
        self.records.extend_from_slice(&rng.records[begin..]);
        Ok(value)
    }
    pub fn state(&self, stream: &str) -> Result<u32, String> {
        self.streams
            .get(stream)
            .map(TaggedRng::state)
            .ok_or_else(|| format!("无法预测: unknown RNG stream {stream}"))
    }
    /// Advance only the affected stream after reusing a search-mode draw.
    pub fn apply_cached_search_draws(&mut self, stream: &str, after: u32, messages: u64) -> Result<(), String> {
        if self.recording != Recording::Search {
            return Err("cached draws require search recording".into());
        }
        let rng = self.streams.get_mut(stream).ok_or_else(|| format!("unknown RNG stream {stream}"))?;
        rng.rng = Minstd::from_state(after)?;
        rng.messages += messages;
        self.messages += messages;
        Ok(())
    }
    /// Check each generator without drawing or materializing a snapshot map.
    pub fn same_future(&self, other: &Self) -> bool {
        self.recording == other.recording
            && self.streams.len() == other.streams.len()
            && self.streams.iter().zip(&other.streams)
                .all(|((name, rng), (other_name, other_rng))|
                    name == other_name && rng.state() == other_rng.state())
    }

    pub fn snapshot(&self) -> BTreeMap<String, u32> {
        self.streams
            .iter()
            .map(|(name, rng)| (name.to_string(), rng.state()))
            .collect()
    }
    pub fn records(&self) -> &[Record] {
        &self.records
    }
    pub fn take_records(&mut self) -> Vec<Record> {
        for rng in self.streams.values_mut() {
            rng.records.clear();
        }
        std::mem::take(&mut self.records)
    }
}
