//! Original .darkest float parser3650a0: strtod, cvtsd2ss, then an
//! optional mulss by the original binary32 0.01 constant. JSON numbers
//! use their separate reader and must not pass through this percent rule.
pub fn darkest(text: &str) -> Result<f32, String> {
    let (number, percent) = text.strip_suffix('%').map_or((text, false), |n| (n, true));
    let parsed = number
        .parse::<f64>()
        .map_err(|e| format!("无法预测: invalid original number: {e}"))?;
    let mut value = parsed as f32;
    if percent {
        value *= f32::from_bits(0x3c23d70a);
    }
    if !parsed.is_finite() || !value.is_finite() {
        return Err("无法预测: nonfinite original number".into());
    }
    Ok(value)
}
