//! Diagnostic differential, not a simulation or a tier certificate. Every
//! native log row counts, including nested wrappers and seed observations.
use crate::{native_dson::Document, native_schema::Schema};
use dd_rng_exact::trace::{Call, Record};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// DECISIONS3.6 and the user's2026-11-08 statistic-clock amendment. Raw
/// differences remain complete; only the explicitly approved clock paths move
/// to evidence metadata. Event counts/order/parameters/results remain logic.
pub fn is_evidence_clock(document: &str, path: &str) -> bool {
    if document == "persist.game.json" {
        return matches!(path, "/base_root/totalelapsed" | "/base_root/date_time");
    }
    if document != "persist.raid.json" {
        return false;
    }
    let Some(rest) = path.strip_prefix("/base_root/stat_database/") else {
        return false;
    };
    let parts = rest.split('/').collect::<Vec<_>>();
    if parts.len() != 4
        || parts[1] != "entries"
        || parts[3] != "time_stamp"
        || parts[2]
            .parse::<u32>()
            .ok()
            .is_none_or(|n| n.to_string() != parts[2])
    {
        return false;
    }
    static CATEGORIES: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    CATEGORIES
        .get_or_init(|| Schema::registered().ok().map(|s| s.statistic_categories))
        .as_ref()
        .is_some_and(|categories| categories.iter().any(|name| name == parts[0]))
}

#[cfg(test)]
mod evidence_clock_tests {
    #[test]
    fn approved_game_and_statistic_clock_paths_do_not_exclude_other_event_fields() {
        for path in ["/base_root/totalelapsed", "/base_root/date_time"] {
            assert!(super::is_evidence_clock("persist.game.json", path));
            assert!(!super::is_evidence_clock("battle-heroes", path));
            assert!(!super::is_evidence_clock("persist.raid.json", path));
        }
        for path in [
            "/base_root/heroes/1/hero_file_data/raw_data",
            "/base_root/hero_snapshots/0/dd_test_survived",
            "/base_root/actor/totalelapsed",
            "/base_root/date_time_extra",
            "/base_root/battle/round",
        ] {
            assert!(!super::is_evidence_clock("persist.game.json", path));
        }
        for category in ["BATTLE_COMPLETED", "MONSTER_DEFEATED"] {
            for index in ["0", "7", "4294967295"] {
                let path =
                    format!("/base_root/stat_database/{category}/entries/{index}/time_stamp");
                assert!(super::is_evidence_clock("persist.raid.json", &path));
                assert!(!super::is_evidence_clock("persist.game.json", &path));
                assert!(!super::is_evidence_clock("battle-heroes", &path));
            }
        }
        for path in [
            "/base_root/stat_database/BATTLE_COMPLETED/count",
            "/base_root/stat_database/BATTLE_COMPLETED/entries/7/count",
            "/base_root/stat_database/BATTLE_COMPLETED/entries/7/value",
            "/base_root/stat_database/BATTLE_COMPLETED/entries/7/parameters/0/data",
            "/base_root/stat_database/BATTLE_COMPLETED/entries/07/time_stamp",
            "/base_root/stat_database/BATTLE_COMPLETED/entries/-1/time_stamp",
            "/base_root/stat_database/BATTLE_COMPLETED/entries/7/time_stamp_extra",
            "/base_root/stat_database/BATTLE_COMPLETED/entries/7/time_stamp/child",
            "/base_root/stat_database/BATTLE_COMPLETED/time_stamp",
            "/base_root/stat_database/unidentified/entries/0/time_stamp",
            "/other/stat_database/BATTLE_COMPLETED/entries/7/time_stamp",
            "/base_root/heroes/1/hero_file_data/raw_data",
        ] {
            assert!(
                !super::is_evidence_clock("persist.raid.json", path),
                "{path}"
            );
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NativeCall {
    pub stream: String,
    pub kind: String,
    pub parameters: Vec<String>,
    pub result: Vec<String>,
    pub reported_seed: Option<u32>,
}
fn integer(value: &str) -> Result<(), String> {
    value.parse::<i32>().map(|_| ()).map_err(|e| e.to_string())
}
fn real(value: &str) -> Result<(), String> {
    if value.parse::<f64>().map_err(|e| e.to_string())?.is_finite() {
        Ok(())
    } else {
        Err("non-finite native logged value".into())
    }
}
pub fn parse_native(line: &str) -> Result<NativeCall, String> {
    let (pid, rest) = line
        .strip_prefix("PID: ")
        .ok_or("missing original PID prefix")?
        .split_once(" Name: ")
        .ok_or("missing original RNG name")?;
    pid.parse::<u32>().map_err(|e| e.to_string())?;
    let (stream, body) = rest.split_once(' ').ok_or("missing original stream")?;
    if stream.is_empty() {
        return Err("empty native stream name".into());
    }
    let make = |kind: &str,
                parameters: Vec<String>,
                result: Vec<String>,
                reported_seed: Option<u32>| NativeCall {
        stream: stream.into(),
        kind: kind.into(),
        parameters,
        result,
        reported_seed,
    };
    if let Some(seed) = body.strip_prefix("Get seed ") {
        let seed = seed.parse::<u32>().map_err(|e| e.to_string())?;
        return Ok(make("get_seed", vec![], vec![seed.to_string()], Some(seed)));
    }
    if body == "Reseed default" {
        return Ok(make("reseed_default", vec![], vec![], None));
    }
    if let Some(seed) = body.strip_prefix("Reseed seed ") {
        integer(seed)?;
        return Ok(make("reseed", vec![seed.into()], vec![], None));
    }
    let (body, seed) = body
        .rsplit_once(" Seed: ")
        .ok_or("missing original reported seed")?;
    let seed = Some(seed.parse::<u32>().map_err(|e| e.to_string())?);
    if let Some(value) = body.strip_prefix("Random uniform: ") {
        real(value)?;
        return Ok(make("uniform", vec![], vec![value.into()], seed));
    }
    for (prefix, kind, floats) in [
        ("Random int range A,B: ", "int_range", false),
        ("Random float A,B: ", "float_range", true),
    ] {
        if let Some(payload) = body.strip_prefix(prefix) {
            let (bounds, value) = payload
                .split_once(" Value: ")
                .ok_or("missing original range result")?;
            let (a, b) = bounds
                .split_once(" , ")
                .ok_or("missing original range bounds")?;
            for value in [a, b, value] {
                if floats {
                    real(value)?;
                } else {
                    integer(value)?;
                }
            }
            return Ok(make(
                kind,
                vec![a.into(), b.into()],
                vec![value.into()],
                seed,
            ));
        }
    }
    if let Some(payload) = body.strip_prefix("Random int range: ") {
        let (n, value) = payload
            .split_once(" Value: ")
            .ok_or("missing original integer result")?;
        integer(n)?;
        integer(value)?;
        return Ok(make("int_n", vec![n.into()], vec![value.into()], seed));
    }
    if let Some(value) = body.strip_prefix("Random bool ") {
        if !["True", "False"].contains(&value) {
            return Err("invalid original bool value".into());
        }
        return Ok(make("bool", vec![], vec![value.into()], seed));
    }
    if let Some(values) = body
        .strip_prefix("Random normal: [")
        .and_then(|v| v.strip_suffix(']'))
    {
        let values = values.split(", ").map(String::from).collect::<Vec<_>>();
        if values.len() != 3 {
            return Err("original normal vector does not have three components".into());
        }
        for value in &values {
            real(value)?;
        }
        return Ok(make("normal_vector", vec![], values, seed));
    }
    Err(format!("unrecognized original RNG record: {line}"))
}

#[derive(Debug, Clone, Serialize)]
pub struct TraceContext {
    pub call_number: usize,
    pub expected: Option<String>,
    pub actual: Option<Record>,
}
#[derive(Debug, Clone, Serialize)]
pub struct TraceDifference {
    pub call_number: usize,
    pub reason: String,
    pub expected: Option<Value>,
    pub actual: Option<Value>,
    pub actual_semantic: Option<String>,
    pub context: Vec<TraceContext>,
}
#[derive(Debug, Clone, Serialize)]
pub struct TraceComparison {
    pub equal: bool,
    pub expected_records: usize,
    pub actual_records: usize,
    pub first_difference: Option<TraceDifference>,
}
pub fn compare_trace(expected: &[String], actual: &[Record]) -> TraceComparison {
    let mut first = None;
    for index in 0..expected.len().max(actual.len()) {
        let native = expected.get(index).map(|line| parse_native(line));
        let simulated = actual.get(index).map(|row| {
            if row.semantic.trim().is_empty() {
                return Err("missing simulator semantic label".into());
            }
            if matches!(row.call, Call::Bool | Call::Normal) {
                return Err("unverified simulator bool/normal call".into());
            }
            parse_native(&row.native(0))
        });
        let reason = match (&native, &simulated) {
            (None, _) => Some("extra simulator RNG record".to_string()),
            (_, None) => Some("missing simulator RNG record".to_string()),
            (Some(Err(reason)), _) => Some(format!("original trace unavailable: {reason}")),
            (_, Some(Err(reason))) => Some(format!("simulator trace unavailable: {reason}")),
            (Some(Ok(a)), Some(Ok(b))) if a != b => {
                Some("RNG stream/type/parameters/result/seed differ".into())
            }
            _ => None,
        };
        if let Some(reason) = reason {
            let describe = |value: Option<Result<NativeCall, String>>| {
                value.map(|v| match v {
                    Ok(call) => json!({"call":call}),
                    Err(error) => json!({"error":error}),
                })
            };
            first = Some(TraceDifference {
                call_number: index + 1,
                reason,
                expected: describe(native),
                actual: describe(simulated),
                actual_semantic: actual.get(index).map(|row| row.semantic.clone()),
                context: (index.saturating_sub(3)
                    ..(index + 4).min(expected.len().max(actual.len())))
                    .map(|i| TraceContext {
                        call_number: i + 1,
                        expected: expected.get(i).cloned(),
                        actual: actual.get(i).cloned(),
                    })
                    .collect(),
            });
            break;
        }
    }
    TraceComparison {
        equal: first.is_none(),
        expected_records: expected.len(),
        actual_records: actual.len(),
        first_difference: first,
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct StateDifference {
    pub index: usize,
    pub path: Option<String>,
    pub reason: String,
    pub expected: Value,
    pub actual: Value,
}
#[derive(Debug, Clone, Serialize)]
pub struct StateComparison {
    pub equal: bool,
    pub compared_primitive_fields: usize,
    pub expected_fields: usize,
    pub actual_fields: usize,
    pub first_difference: Option<StateDifference>,
    pub byte_equal: bool,
    pub metadata2_field_info_deltas: Vec<Value>,
    pub raw_payload_deltas: Vec<String>,
}
pub fn compare_states(expected: &Document, actual: &Document) -> Result<StateComparison, String> {
    let schema = Schema::registered()?;
    let a = schema.project(expected);
    let b = schema.project(actual);
    a.require_all_scalar_types()
        .map_err(|errors| format!("original state schema unavailable: {errors:?}"))?;
    b.require_all_scalar_types()
        .map_err(|errors| format!("simulator state schema unavailable: {errors:?}"))?;
    let mut first = None;
    let mut metadata = vec![];
    let mut payload = vec![];
    let mut compared = 0;
    for index in 0..expected.objects.len().max(actual.objects.len()) {
        if expected.objects.get(index) != actual.objects.get(index) {
            first = Some(StateDifference {
                index,
                path: None,
                reason: "native object structure differs".into(),
                expected: json!(expected.objects.get(index)),
                actual: json!(actual.objects.get(index)),
            });
            break;
        }
    }
    for index in 0..expected.fields.len().max(actual.fields.len()) {
        match (expected.fields.get(index), actual.fields.get(index)) {
            (Some(left), Some(right)) => {
                if left.field_info != right.field_info {
                    metadata.push(
                        json!({"index":index,"expected":left.field_info,"actual":right.field_info}),
                    );
                }
                if left.raw_hex != right.raw_hex {
                    payload.push(left.path.clone());
                }
                let identity = left.path == right.path
                    && left.object == right.object
                    && left.name_hash == right.name_hash;
                if !identity {
                    if first.is_none() {
                        first = Some(StateDifference {
                            index,
                            path: Some(left.path.clone()),
                            reason: "field identity/order differs".into(),
                            expected: json!(left),
                            actual: json!(right),
                        });
                    }
                } else if !left.object {
                    compared += 1;
                    let left_value = &a.known[&left.path].value;
                    let right_value = &b.known[&right.path].value;
                    if left_value != right_value && first.is_none() {
                        first = Some(StateDifference {
                            index,
                            path: Some(left.path.clone()),
                            reason: "typed field value/bits differ".into(),
                            expected: json!(left_value),
                            actual: json!(right_value),
                        });
                    }
                }
            }
            (left, right) => {
                if first.is_none() {
                    first = Some(StateDifference {
                        index,
                        path: left.or(right).map(|field| field.path.clone()),
                        reason: "missing or extra state field".into(),
                        expected: json!(left),
                        actual: json!(right),
                    });
                }
            }
        }
    }
    Ok(StateComparison {
        equal: first.is_none(),
        compared_primitive_fields: compared,
        expected_fields: expected.fields.len(),
        actual_fields: actual.fields.len(),
        first_difference: first,
        byte_equal: expected.rebuild()? == actual.rebuild()?,
        metadata2_field_info_deltas: metadata,
        raw_payload_deltas: payload,
    })
}
