//! Import-only judge for a real completed battle's separately versioned archive.
//! It never constructs a decision/I2 runtime or supplies input to execution.
use crate::{
    native_archive::{Archive, Event},
    native_dson::Document,
    native_schema::{Projection, Schema, Value as NativeValue},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

fn hash(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn require(ok: bool, reason: &str) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(format!("无法预测: completed native archive {reason}"))
    }
}
fn number(value: &Value, key: &str) -> Result<u64, String> {
    value[key]
        .as_u64()
        .ok_or_else(|| format!("invalid completed archive {key}"))
}
fn unhex(text: &str) -> Result<Vec<u8>, String> {
    require(
        text.is_ascii() && text.len().is_multiple_of(2),
        "invalid hex",
    )?;
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).map_err(|e| e.to_string()))
        .collect()
}
#[derive(Clone)]
pub struct Evidence {
    /// Independent observed claims, retained for corruption controls.
    pub json: BTreeMap<String, Value>,
    pub bytes: BTreeMap<String, Vec<u8>>,
}
impl Evidence {
    pub fn read(source: &Path, endpoint: &Path, run: &Path) -> Result<Self, String> {
        let private = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .ok_or("missing repository")?
            .join("work")
            .canonicalize()
            .map_err(|e| e.to_string())?;
        for path in [source, endpoint, run] {
            require(
                path.canonicalize()
                    .map_err(|e| e.to_string())?
                    .starts_with(&private),
                "outside copied private evidence",
            )?;
        }
        let candidates = fs::read_dir(source)
            .map_err(|e| e.to_string())?
            .map(|entry| entry.map(|v| v.path()).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|v| v.starts_with("clone-poststate-") && v.ends_with(".json"))
            })
            .collect::<Vec<_>>();
        require(candidates.len() == 1, "one sidecar required")?;
        let post: Value =
            serde_json::from_slice(&fs::read(&candidates[0]).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let pid = number(&post, "parent_pid")?;
        require(
            pid > 0
                && pid <= u64::from(u32::MAX)
                && candidates[0].file_name().and_then(|v| v.to_str())
                    == Some(format!("clone-poststate-{pid}.json").as_str()),
            "filename identity differs",
        )?;
        let mut evidence = Self {
            json: BTreeMap::from([("post".into(), post)]),
            bytes: BTreeMap::new(),
        };
        for (key, path) in [
            ("manifest", source.join("probe-manifest.json")),
            ("record", run.join("record.json")),
            ("archive", source.join(format!("clone-fullsave-{pid}.json"))),
            ("clone", source.join(format!("clone-probe-{pid}.json"))),
            ("origin", source.join(format!("clone-origin-{pid}.json"))),
            ("finite", source.join(format!("clone-finite-{pid}.json"))),
            ("effects", source.join(format!("clone-effects-{pid}.json"))),
            (
                "boundary",
                source.join(format!("clone-boundary-{pid}.json")),
            ),
        ] {
            evidence.json.insert(
                key.into(),
                serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            );
        }
        for (key, path) in [
            ("archive", source.join(format!("clone-fullsave-{pid}.bin"))),
            (
                "trace",
                source.join(format!("clone-field-types-{pid}.jsonl")),
            ),
            (
                "before",
                source.join(format!("clone-state-before-{pid}.dson")),
            ),
            (
                "after",
                source.join(format!("clone-state-after-{pid}.dson")),
            ),
            (
                "resumed",
                source.join(format!("parent-state-resumed-{pid}.dson")),
            ),
            (
                "endpoint",
                endpoint.join(format!("real-state-after-{pid}.dson")),
            ),
            (
                "decision",
                endpoint.join(format!("real-decision-{pid}.json")),
            ),
        ] {
            evidence
                .bytes
                .insert(key.into(), fs::read(path).map_err(|e| e.to_string())?);
        }
        Ok(evidence)
    }
    fn j(&self, key: &str) -> Result<&Value, String> {
        self.json
            .get(key)
            .ok_or_else(|| format!("missing completed metadata {key}"))
    }
    fn b(&self, key: &str) -> Result<&[u8], String> {
        self.bytes
            .get(key)
            .map(Vec::as_slice)
            .ok_or_else(|| format!("missing completed bytes {key}"))
    }
}

pub struct Completed {
    pub archive: Archive,
    pub battle: Document,
    pub battle_projection: Projection,
    pub provenance: Value,
}
impl Completed {
    pub fn parse(e: &Evidence) -> Result<Self, String> {
        let p = e.j("post")?;
        let record = e.j("record")?;
        let manifest = e.j("manifest")?;
        let pid = number(p, "parent_pid")?;
        let probe = number(p, "post_probe_sequence")?;
        require(
            p["schema"] == 1
                && p["mode"] == 36
                && p["endpoint_kind"] == "battle-ended-candidate"
                && probe > number(p, "endpoint_probe_sequence")?
                && number(p, "endpoint_probe_sequence")? > 0,
            "schema/probe differs",
        )?;
        for key in [
            "bound",
            "full_values_same",
            "parent_unchanged",
            "finite_checks_passed",
            "dev_saves_byte_metadata_equal",
            "hashes_known",
        ] {
            require(p[key] == true, key)?;
        }
        require(
            record["pid"] == pid
                && record["exe_sha256"] == Schema::registered()?.exe_sha256
                && record["exe_unchanged"] == true
                && record["protected_unchanged"] == true
                && record["input_desktop_not_switched"] == true,
            "session protection differs",
        )?;
        let birth = p["process_birth"]
            .as_str()
            .ok_or("missing completed birth")?;
        require(
            birth.len() == 16 && u64::from_str_radix(birth, 16).is_ok_and(|n| n != 0),
            "creation identity absent",
        )?;
        require(
            Path::new(
                record["native_probe_directory"]
                    .as_str()
                    .ok_or("missing completed original path")?,
            )
            .file_name()
            .and_then(|v| v.to_str())
                == Some(format!("probes-{pid}-{birth}").as_str()),
            "creation identity differs",
        )?;
        require(
            manifest["parent_pid"] == pid
                && manifest["probe_sequence"] == probe
                && manifest["process_birth"] == p["process_birth"]
                && manifest["real_endpoint_expected"] == false,
            "manifest differs",
        )?;
        let endpoint: Value =
            serde_json::from_slice(e.b("decision")?).map_err(|e| e.to_string())?;
        let state = &endpoint["state"];
        let interval = &endpoint["observation_interval"];
        let actout = &endpoint["hero_actout"];
        require(
            p["endpoint_decision_sha256"] == hash(e.b("decision")?)
                && endpoint["pid"] == pid
                && endpoint["thread"] == p["thread"]
                && endpoint["probe_sequence"] == p["endpoint_probe_sequence"]
                && endpoint["endpoint_kind"] == p["endpoint_kind"]
                && endpoint["original_idle"] == true,
            "real endpoint binding differs",
        )?;
        require(
            actout["captured"] == true
                && actout["observer_invariants_unchanged"] == true
                && actout["error"] == 0
                && actout["exception"] == 0
                && actout["parent_pid"] == pid
                && actout["process_birth"] == p["process_birth"]
                && actout["root"] == p["root"]
                && actout["probe_sequence"] == p["endpoint_probe_sequence"]
                && actout["dson_after_sha256"] == p["endpoint_dson_sha256"],
            "private/root proof differs",
        )?;
        require(
            state["phase"] == 0
                && p["phase"] == 0
                && state["round"] == p["round"]
                && state["turn"] == p["cursor"]
                && state["battle_seed"] == p["battle_seed"]
                && state["pending_begin"] == state["pending_end"]
                && state["has_front"] == false
                && state["ok"] == true
                && state["exception"] == 0,
            "combat end predicate differs",
        )?;
        for key in ["skill", "damage", "rng"] {
            require(
                interval[format!("{key}_end_inclusive")] == p[format!("{key}_end")],
                "observation interval differs",
            )?;
        }
        let mut docs = vec![];
        for (key, claim) in [
            ("endpoint", "endpoint_dson_sha256"),
            ("before", "capture_before_sha256"),
            ("after", "capture_after_sha256"),
            ("resumed", "parent_resumed_sha256"),
        ] {
            require(p[claim] == hash(e.b(key)?), "Battle/Hero hash differs")?;
            docs.push(Document::parse(e.b(key)?)?);
        }
        let data = |raw: &[u8]| -> Result<Vec<u8>, String> {
            let at = u32::from_le_bytes(
                raw.get(60..64)
                    .ok_or("truncated native document")?
                    .try_into()
                    .map_err(|_| "invalid native header")?,
            ) as usize;
            Ok(raw.get(at..).ok_or("invalid native data offset")?.to_vec())
        };
        let expected = data(e.b("endpoint")?)?;
        for key in ["before", "after", "resumed"] {
            require(
                data(e.b(key)?)? == expected,
                "full Battle/Hero payload changed",
            )?;
        }
        // ValuesSame in the native observer retains metadata differences.
        // Independently require every field identity/order and object record
        // too, without normalizing or dropping the retained field_info bits.
        for doc in docs.iter().skip(1) {
            require(
                doc.objects == docs[0].objects
                    && doc.fields.len() == docs[0].fields.len()
                    && doc.fields.iter().zip(&docs[0].fields).all(|(a, b)| {
                        a.path == b.path
                            && a.name == b.name
                            && a.object == b.object
                            && a.name_hash == b.name_hash
                            && a.offset == b.offset
                            && a.raw_hex == b.raw_hex
                    }),
                "Battle/Hero identities/structure differ",
            )?;
        }
        let clone = e.j("clone")?;
        let origin = e.j("origin")?;
        let finite = e.j("finite")?;
        let effects = e.j("effects")?;
        let boundary = e.j("boundary")?;
        require(
            clone["mode"] == 36
                && clone["parent_pid"] == pid
                && clone["probe_sequence"] == probe
                && clone["process_birth"] == p["process_birth"]
                && clone["child_exit"] == 0
                && clone["child_exception"] == 0
                && clone["parent_unchanged"] == true
                && clone["child_initial_values_match"] == true
                && clone["engine_skill_count"] == 0
                && clone["candidate_next_decision"] == false,
            "child ran/changed",
        )?;
        for key in ["skill", "damage", "rng"] {
            require(
                clone["observation_begin"][key] == p[format!("{key}_end")],
                "child observation boundary differs",
            )?;
        }
        require(
            origin["global_rng_unchanged_in_parent"] == true
                && origin["real_endpoint_requested"] == false
                && origin["global_rng_before_hex"] == p["rules_object_hex"],
            "random object differs",
        )?;
        require(
            finite["probe_sequence"] == probe
                && finite["child_pid"] == clone["clone_pid"]
                && number(finite, "window_samples")? > 0
                && number(finite, "network_samples")? > 0,
            "finite sampling identity differs",
        )?;
        for key in [
            "mute_readback",
            "mute_final_readback",
            "parent_audio_unchanged",
            "parent_serialized_values_unchanged",
            "visible_windows_known",
            "network_known",
        ] {
            require(finite[key] == true, "finite check unavailable")?;
        }
        for key in [
            "mute_set_result",
            "mute_get_result",
            "mute_final_result",
            "visible_windows_max",
            "window_error",
            "tcp_udp_endpoints_max",
            "network_error",
        ] {
            require(finite[key] == 0, "finite check failed")?;
        }
        require(
            effects["probe_sequence"] == probe
                && effects["before_count"] == effects["after_count"]
                && number(effects, "before_count")? > 0
                && effects["before_error"] == 0
                && effects["after_error"] == 0,
            "save snapshot differs",
        )?;
        for key in [
            "save_hashes_available",
            "save_content_unchanged",
            "save_metadata_unchanged",
            "child_observed",
        ] {
            require(effects[key] == true, "save check unavailable")?;
        }
        require(
            boundary["ready"] == true
                && boundary["parent_code_and_policy_unchanged"] == true
                && boundary["gui_calls_disabled"] == true
                && boundary["error"] == 0
                && boundary["exception"] == 0
                && boundary["hooks_installed"] == 41,
            "output boundary differs",
        )?;
        let proof = e.j("archive")?;
        let raw = e.b("archive")?;
        let trace = e.b("trace")?;
        for key in [
            "returned",
            "captured",
            "observer_invariants_unchanged",
            "payload_written",
            "hashes_known",
            "field_trace_written",
        ] {
            require(proof[key] == true, "full-save proof unavailable")?;
        }
        require(
            proof["error"] == 0
                && proof["exception"] == 0
                && proof["observer_random_overflow"] == false
                && proof["field_trace_overflow"] == false
                && proof["complete_playable_state"] == false
                && raw.len() <= 8 * 1024 * 1024
                && number(proof, "payload_bytes")? == raw.len() as u64
                && proof["payload_sha256"] == hash(raw)
                && p["archive_sha256"] == hash(raw)
                && proof["field_trace_sha256"] == hash(trace)
                && proof["runtime_sha256"] == ""
                && proof["dson_before_sha256"] == p["capture_before_sha256"]
                && proof["probe_sequence"] == probe,
            "full-save bounds/hash or false I2 binding",
        )?;
        require(trace.len() <= 32768 * 512 + 1024, "excessive field trace")?;
        let events = std::str::from_utf8(trace)
            .map_err(|e| e.to_string())?
            .lines()
            .map(|line| serde_json::from_str::<Event>(line).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        require(
            !events.is_empty()
                && events.len() <= 32768
                && events.len() as u64 == number(proof, "field_trace_events")?,
            "field trace count differs",
        )?;
        let rules = unhex(
            p["rules_object_hex"]
                .as_str()
                .ok_or("missing Rules object")?,
        )?;
        require(rules.len() == 64, "Rules object length differs")?;
        let rules_seed =
            u32::from_le_bytes(rules[8..12].try_into().map_err(|_| "invalid Rules state")?);
        let logs = proof["observer_original_logs_hex"]
            .as_array()
            .ok_or("missing original observer logs")?;
        require(
            logs.len() as u64 == number(proof, "observer_random_messages")?,
            "observer log count differs",
        )?;
        for line in logs {
            let raw = unhex(line.as_str().ok_or("invalid observer line")?)?;
            require(
                raw.starts_with(format!("PID: {} Name: ", number(clone, "clone_pid")?).as_bytes()),
                "observer child identity differs",
            )?;
            let call = crate::differential::parse_native(
                std::str::from_utf8(&raw)
                    .map_err(|e| e.to_string())?
                    .trim_end(),
            )?;
            let seed = match call.stream.as_str() {
                "Rules" => u64::from(rules_seed),
                "Battle" => number(p, "battle_seed")?,
                _ => return Err("unknown completed observer stream".into()),
            };
            require(
                call.kind == "get_seed" && call.result == vec![seed.to_string()],
                "observer consumed/misreported random state",
            )?;
        }
        let archive = Archive::decode_observed_documents(raw, proof, events)?;
        let names = archive
            .files
            .iter()
            .map(|f| f.name.as_str())
            .collect::<BTreeSet<_>>();
        require(
            names
                == BTreeSet::from([
                    "persist.map.json",
                    "persist.roster.json",
                    "persist.game.json",
                    "persist.raid.json",
                ]),
            "incomplete completed document set",
        )?;
        for file in &archive.files {
            file.projection
                .require_all_scalar_types()
                .map_err(|e| format!("untyped completed {}: {e:?}", file.name))?;
            require(
                file.projection.export(&file.document)? == file.document.rebuild()?,
                "full typed document roundtrip differs",
            )?;
        }
        require(
            archive
                .file("persist.raid.json")?
                .projection
                .known
                .get("/base_root/inbattle")
                .map(|v| &v.value)
                == Some(&NativeValue::Bool(false)),
            "Raid still in battle",
        )?;
        let battle = docs.remove(0);
        let battle_projection = Schema::registered()?.project(&battle);
        battle_projection
            .require_all_scalar_types()
            .map_err(|e| format!("untyped completed Battle/Hero: {e:?}"))?;
        require(
            battle_projection.export(&battle)? == battle.rebuild()?,
            "typed Battle/Hero roundtrip differs",
        )?;
        Ok(Self {
            archive,
            battle,
            battle_projection,
            provenance: p.clone(),
        })
    }
    pub fn values(&self) -> BTreeMap<String, BTreeMap<String, NativeValue>> {
        let mut values = self
            .archive
            .files
            .iter()
            .map(|file| {
                (
                    file.name.clone(),
                    file.projection
                        .known
                        .iter()
                        .map(|(k, v)| (k.clone(), v.value.clone()))
                        .collect(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        values.insert(
            "battle-heroes".into(),
            self.battle_projection
                .known
                .iter()
                .map(|(k, v)| (k.clone(), v.value.clone()))
                .collect(),
        );
        values
    }
}
