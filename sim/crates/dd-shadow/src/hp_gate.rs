//! Original4aa1b0 stat cache and596010 performer HP requirement. Inputs are
//! captured cache words, never a native return value or a comparison result.
use crate::legal_actions::Verdict;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stat {
    raw: Vec<u8>,
    add_bits: Vec<u32>,
    multiply_bits: Vec<u32>,
}
impl Stat {
    pub fn from_raw(
        raw: Vec<u8>,
        add_bits: Vec<u32>,
        multiply_bits: Vec<u32>,
    ) -> Result<Self, String> {
        if raw.len() != 0x68 {
            return Err("无法预测: maximum HP stat raw length".into());
        }
        for (at, values) in [(0x30, &add_bits), (0x48, &multiply_bits)] {
            let pointer = |at| u64::from_le_bytes(raw[at..at + 8].try_into().unwrap());
            let (begin, end, cap) = (pointer(at), pointer(at + 8), pointer(at + 16));
            if values.len() > 64
                || end.checked_sub(begin) != Some(values.len() as u64 * 4)
                || cap < end
                || (cap - begin) % 4 != 0
                || (begin == 0 && (end != 0 || cap != 0))
            {
                return Err("无法预测: complete maximum HP stat vector differs".into());
            }
        }
        Ok(Self {
            raw,
            add_bits,
            multiply_bits,
        })
    }
    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.raw[at..at + 4].try_into().unwrap())
    }
    pub fn maximum_bits(&self) -> Result<u32, String> {
        let mask = self.word(0x28);
        let sum = |values: &[u32]| -> Result<f32, String> {
            let mut total = 0.0f32;
            for (index, bits) in values.iter().enumerate() {
                // Native BT r32 wraps the component index modulo32.
                if mask & (1u32 << (index & 31)) != 0 {
                    let value = f32::from_bits(*bits);
                    if !value.is_finite() {
                        return Err("无法预测: nonfinite selected HP stat component".into());
                    }
                    total += value;
                    if !total.is_finite() {
                        return Err("无法预测: nonfinite HP stat accumulation".into());
                    }
                }
            }
            Ok(total)
        };
        let additive = sum(&self.add_bits)?;
        let multiplier = sum(&self.multiply_bits)?;
        // Separate MULSS and ADDSS: no double precision, reassociation or FMA.
        let product = multiplier * additive;
        let value = product + additive;
        if !product.is_finite() || !value.is_finite() {
            return Err("无法预测: nonfinite HP stat arithmetic".into());
        }
        let minimum = f32::from_bits(self.word(0x60));
        let maximum = f32::from_bits(self.word(0x64));
        // Original checks minimum first. MINSS returns its second operand on
        // equality/unordered, retaining value's zero sign and NaN-bound behavior.
        Ok(if minimum > value {
            minimum
        } else if maximum < value {
            maximum
        } else {
            value
        }
        .to_bits())
    }
}

pub fn requirement(
    enabled: Option<bool>,
    current_hp_bits: Option<u32>,
    stat: Option<&Stat>,
    bounds: Option<[u32; 2]>,
) -> Verdict {
    if enabled == Some(false) {
        return Verdict::Allowed;
    }
    let (Some(true), Some(hp), Some(stat), Some([lower, upper])) =
        (enabled, current_hp_bits, stat, bounds)
    else {
        return Verdict::unknown("performer HP qualification not imported");
    };
    let maximum = match stat.maximum_bits() {
        Ok(bits) => f32::from_bits(bits),
        Err(reason) => return Verdict::unknown(&reason),
    };
    let ratio = f32::from_bits(hp) / maximum;
    // COMISS/JB rejects unordered as well as out-of-range. Endpoints inclusive.
    Verdict::observed(ratio >= f32::from_bits(lower) && f32::from_bits(upper) >= ratio)
}
