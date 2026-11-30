//! Read one already-completed owned native capture. Original manifests bind
//! each component; support upgrades must match the same pre-point hash.
use crate::{
    battle_state::BattleState, native_archive::Archive, native_dson::Document,
    native_runtime::RuntimeInput,
};
use dd_data::combat::GameData;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

fn hash(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}
pub(crate) fn utf16_hex(text: &str) -> Result<String, String> {
    if !text.is_ascii() || !text.len().is_multiple_of(4) {
        return Err("invalid native path encoding".into());
    }
    let units = (0..text.len())
        .step_by(4)
        .map(|i| u16::from_str_radix(&text[i..i + 4], 16).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    String::from_utf16(&units).map_err(|e| e.to_string())
}
#[derive(Clone)]
pub struct Capture {
    pub state: BattleState,
    pub provenance: Value,
    pub native_history: Option<crate::native_history::Input>,
    pub native_actout: Option<crate::native_actout::Input>,
    pub native_lifecycle: Option<crate::native_lifecycle::Input>,
    /// Read-only definitions used by the independent action kernel. They are
    /// retained after import, never loaded from an expected result artifact.
    pub game: std::sync::Arc<GameData>,
}
impl Capture {
    pub fn load(probe: &Path, upgrades_path: &Path, game_root: &Path) -> Result<Self, String> {
        Self::load_impl(probe, upgrades_path, game_root, None, None)
    }
    pub fn load_prepared(
        probe: &Path,
        upgrades_path: &Path,
        game: std::sync::Arc<GameData>,
    ) -> Result<Self, String> {
        let root = game.root.clone();
        Self::load_impl(probe, upgrades_path, &root, Some(game), None)
    }
    /// New008 entry point only. The legacy T4 support path stays unchanged.
    pub fn load_development(probe: &Path, upgrades_path: &Path, game_root: &Path) -> Result<Self, String> {
        let paths=fs::read_dir(probe).map_err(|e|e.to_string())?.map(|p|p.map(|p|p.path())).collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())?;
        let claims=paths.iter().filter(|p|p.file_name().and_then(|s|s.to_str()).is_some_and(|s|s.starts_with("clone-development-")&&s.ends_with(".json"))).collect::<Vec<_>>();
        if claims.len()!=1{return Err("无法预测: one native development-root binding required".into())}
        let claim:Value=serde_json::from_slice(&read(claims[0])?).map_err(|e|e.to_string())?;
        let pid=claim["parent_pid"].as_u64().ok_or("无法预测: development parent PID absent")?;
        let owned=claim["owned_id"].as_str().ok_or("无法预测: development owned ID absent")?;
        if owned.is_empty()||owned.len()>64||!owned.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b==b'-')||claim["schema"]!=1||claim["task"]!="008"||claim["mode"]!=23||
           claims[0].file_name().and_then(|s|s.to_str())!=Some(format!("clone-development-{pid}.json").as_str())||
           claim["save_root"]!=format!("E:\\DD-Dev\\saves\\dev-corpus008\\{owned}") {return Err("无法预测: unregistered development root/ID".into())}
        let proof:Value=serde_json::from_slice(&read(&probe.join(format!("clone-probe-{pid}.json")))?).map_err(|e|e.to_string())?;
        if proof["mode"]!=23||proof["parent_pid"]!=pid||proof["process_birth"]!=claim["parent_birth"]||proof["probe_sequence"]!=claim["probe_sequence"]||
           claim["runtime_sha256"]!=hash(&read(&probe.join(format!("clone-input-{pid}.bin")))?)||
           claim["dson_before_sha256"]!=hash(&read(&probe.join(format!("clone-state-before-{pid}.dson")))?) {return Err("无法预测: development source identity/hash differs".into())}
        let relative=format!("dev-corpus008\\{owned}\\Darkest\\profile_0\\persist.upgrades.json");
        let mut capture=Self::load_impl(probe,upgrades_path,game_root,None,Some(&relative))?;
        capture.provenance["development_support_binding"]=json!({"relative_path":relative,"owned_id":owned,"native_claim_sha256":hash(&read(claims[0])?),"legacy_support_path_unchanged":true});
        if owned.starts_with("t010-") {
            capture.provenance["development_support_binding"]["source_format"]=match capture.state.source_upgrades.as_ref(){
                crate::upgrade_source::Source::Native(_)=>"native-dson",crate::upgrade_source::Source::Plaintext{..}=>"plaintext-v1"
            }.into();
        }
        Ok(capture)
    }
    fn load_impl(
        probe: &Path,
        upgrades_path: &Path,
        game_root: &Path,
        prepared: Option<std::sync::Arc<GameData>>,
        development_support: Option<&str>,
    ) -> Result<Self, String> {
        let candidates = fs::read_dir(probe)
            .map_err(|e| e.to_string())?
            .map(|entry| entry.map(|e| e.path()).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|v| v.starts_with("clone-fullsave-") && v.ends_with(".bin"))
            })
            .collect::<Vec<_>>();
        if candidates.len() != 1 {
            return Err("无法预测: one native archive per registered probe required".into());
        }
        let stem = candidates[0]
            .file_stem()
            .and_then(|v| v.to_str())
            .ok_or("bad native archive filename")?;
        let pid = stem
            .strip_prefix("clone-fullsave-")
            .ok_or("bad native archive name")?
            .parse::<u32>()
            .map_err(|e| e.to_string())?;
        let mut source_hashes = BTreeMap::new();
        let mut source = |name: &str| -> Result<Vec<u8>, String> {
            let bytes = read(&probe.join(name))?;
            source_hashes.insert(name.to_owned(), hash(&bytes));
            Ok(bytes)
        };
        let archive_raw = source(&format!("clone-fullsave-{pid}.bin"))?;
        let archive_claim: Value =
            serde_json::from_slice(&source(&format!("clone-fullsave-{pid}.json"))?)
                .map_err(|e| e.to_string())?;
        let trace = source(&format!("clone-field-types-{pid}.jsonl"))?;
        let runtime_raw = source(&format!("clone-input-{pid}.bin"))?;
        let runtime_claim: Value =
            serde_json::from_slice(&source(&format!("clone-input-{pid}.json"))?)
                .map_err(|e| e.to_string())?;
        let battle_raw = source(&format!("clone-state-before-{pid}.dson"))?;
        let mut effects: Value = serde_json::from_slice(&source(&format!("clone-effects-{pid}.json"))?)
            .map_err(|e| e.to_string())?;
        if let Some(reference)=effects.get("save_snapshots_reference").cloned() {
            let filename=format!("clone-save-snapshots-{pid}.json");
            if effects.get("save_snapshots").is_some()
                || !development_support.is_some_and(|p|p.starts_with("dev-corpus008\\t010-config-f011-"))
                || reference["schema"]!=1 || reference["filename"]!=filename {
                return Err("无法预测: invalid011 native save-snapshot reference".into());
            }
            let bytes=source(&filename)?;
            if bytes.len()>75_497_472 || reference["bytes"].as_u64()!=Some(bytes.len() as u64)
                || reference["sha256"]!=hash(&bytes) {
                return Err("无法预测: native save-snapshot reference hash/length differs".into());
            }
            let snapshots:Value=serde_json::from_slice(&bytes).map_err(|e|e.to_string())?;
            if !snapshots.as_array().is_some_and(|a|a.len()==2&&a.iter().all(Value::is_array)) {
                return Err("无法预测: native save-snapshot reference shape differs".into());
            }
            effects["save_snapshots"]=snapshots;
        }
        for flag in [
            "captured",
            "observer_invariants_unchanged",
            "matches_parent_origin",
            "parent_runtime_unchanged",
            "payload_written",
            "hashes_known",
        ] {
            if runtime_claim[flag] != true {
                return Err(format!("无法预测: input proof {flag} absent"));
            }
        }
        if runtime_claim["error"] != 0
            || runtime_claim["exception"] != 0
            || runtime_claim["query_random_messages"] != 0
            || runtime_claim["payload_bytes"].as_u64() != Some(runtime_raw.len() as u64)
            || runtime_claim["payload_sha256"] != hash(&runtime_raw)
            || runtime_claim["dson_before_sha256"] != hash(&battle_raw)
            || runtime_claim["probe_sequence"] != archive_claim["probe_sequence"]
            || effects["probe_sequence"] != runtime_claim["probe_sequence"]
        {
            return Err("无法预测: input component hashes/boundaries differ".into());
        }
        for flag in [
            "save_hashes_available",
            "save_content_unchanged",
            "save_metadata_unchanged",
        ] {
            if effects[flag] != true {
                return Err(format!(
                    "无法预测: original support-file proof {flag} absent"
                ));
            }
        }
        let upgrades_raw = read(upgrades_path)?;
        let upgrades_sha = hash(&upgrades_raw);
        let snapshots = effects["save_snapshots"]
            .as_array()
            .ok_or("无法预测: original support snapshots absent")?;
        if snapshots.len() < 2 {
            return Err("无法预测: original before/after support snapshots absent".into());
        }
        for snapshot in snapshots {
            let matching = snapshot
                .as_array()
                .ok_or("invalid support snapshot")?
                .iter()
                .filter_map(|row| {
                    let path = utf16_hex(row["relative_utf16_hex"].as_str()?).ok()?;
                    (path == development_support.unwrap_or("Darkest\\profile_0\\persist.upgrades.json")).then_some(row)
                })
                .collect::<Vec<_>>();
            if matching.len() != 1
                || matching[0]["sha256"] != upgrades_sha
                || matching[0]["bytes"].as_u64() != Some(upgrades_raw.len() as u64)
            {
                return Err(
                    "无法预测: upgrades copy does not match same original pre-point support hash"
                        .into(),
                );
            }
        }
        let archive = Archive::parse(
            &archive_raw,
            &archive_claim,
            &trace,
            &runtime_raw,
            &battle_raw,
        )?;
        // Actual activation is distinct from installed single-player support.
        // The same atomic Game document also binds native VFS package order.
        let original_game = &archive.file("persist.game.json")?.document;
        let content = crate::content004::original(original_game)?;
        let active_content = content.packages.clone();
        let activation_order = original_game
            .children("/base_root/dlc")?
            .iter()
            .map(|r| original_game.string(&format!("{}/name", r.path)))
            .collect::<Result<Vec<_>, _>>()?;
        let game = if let Some(game) = prepared {
            if game.overlay.config != content.normalized()? {
                return Err("无法预测: prepared content configuration differs".into());
            }
            game.overlay.check_prepared004()?;
            game
        } else {
            let game = GameData::load_frozen004(game_root, content)?;
            crate::prepared_data::prepare(&game)?;
            game.overlay.check_prepared004()?;
            std::sync::Arc::new(game)
        };
        // Build the native ordered table at the import boundary, including
        // when an existing immutable GameData generation is shared.
        crate::trinket_loot::catalog(&game, &activation_order)?;
        let upgrades_source=if development_support.is_some_and(|p|p.starts_with("dev-corpus008\\t010-")) {
            crate::upgrade_source::Source::parse_development010(&upgrades_raw)?
        }else{Document::parse(&upgrades_raw)?.into()};
        let mut state = BattleState::import(
            archive,
            RuntimeInput::parse(&runtime_raw)?,
            Document::parse(&battle_raw)?,
            upgrades_source,
            &game,
        )?;
        let (district_light,town_support)=crate::district_light011::Context::load(&game,&effects,
            development_support.unwrap_or("Darkest\\profile_0\\persist.upgrades.json"),upgrades_path)?;
        state.district_light011=district_light;
        state.town_activity011=crate::town_activity011::Context::load(&town_support)?;
        let history_bin = format!("clone-history-{pid}.bin");
        let history_json = format!("clone-history-{pid}.json");
        let mut history_raw_for_qualification = None;
        let native_history =
            if probe.join(&history_bin).exists() || probe.join(&history_json).exists() {
                let raw = source(&history_bin)?;
                let proof: Value =
                    serde_json::from_slice(&source(&history_json)?).map_err(|e| e.to_string())?;
                let manifest: Value = serde_json::from_slice(&source("probe-manifest.json")?)
                    .map_err(|e| e.to_string())?;
                for flag in [
                    "captured",
                    "observer_invariants_unchanged",
                    "parent_runtime_unchanged",
                    "payload_written",
                ] {
                    if proof[flag] != true {
                        return Err(format!("无法预测: H1 original proof {flag} absent"));
                    }
                }
                if proof["schema"] != 1
                    || proof["error"] != 0
                    || proof["exception"] != 0
                    || proof["payload_sha256"] != hash(&raw)
                    || proof["payload_bytes"] != raw.len()
                    || proof["runtime_sha256"] != hash(&runtime_raw)
                    || proof["dson_before_sha256"] != hash(&battle_raw)
                    || proof["probe_sequence"] != runtime_claim["probe_sequence"]
                    || manifest["parent_pid"] != pid
                    || manifest["probe_sequence"] != runtime_claim["probe_sequence"]
                {
                    return Err("无法预测: H1 component hashes/identity differ".into());
                }
                let birth = u64::from_str_radix(
                    manifest["process_birth"]
                        .as_str()
                        .ok_or("H1 process birth missing")?,
                    16,
                )
                .map_err(|e| e.to_string())?;
                let parsed = crate::native_history::Input::parse(
                    &raw,
                    &state.source_runtime,
                    birth,
                    hash(&raw),
                )?;
                if proof["heroes"] != parsed.heroes.len() {
                    return Err("无法预测: H1 reported Hero count differs".into());
                }
                parsed.apply(&mut state, &game)?;
                history_raw_for_qualification = Some(raw);
                Some(parsed)
            } else {
                None
            };
        let actout_name = format!("clone-actout-input-{pid}.json");
        for entry in fs::read_dir(probe).map_err(|e| e.to_string())? {
            let name = entry.map_err(|e| e.to_string())?.file_name();
            let name = name
                .to_str()
                .ok_or("无法预测: actout input filename encoding")?;
            if name.starts_with("clone-actout-input-") && name != actout_name {
                return Err("无法预测: previous Hero actout filename/PID differs".into());
            }
        }
        let native_actout = if probe.join(&actout_name).exists() {
            if native_history.as_ref().is_none_or(|h| h.version != 2) {
                return Err("无法预测: previous Hero actout requires same-point H2".into());
            }
            let raw = source(&actout_name)?;
            let manifest: Value = serde_json::from_slice(&source("probe-manifest.json")?)
                .map_err(|e| e.to_string())?;
            let original: Value =
                serde_json::from_slice(&source(&format!("clone-probe-{pid}.json"))?)
                    .map_err(|e| e.to_string())?;
            if manifest["parent_pid"] != pid
                || original["parent_pid"] != pid
                || manifest["probe_sequence"] != runtime_claim["probe_sequence"]
                || original["probe_sequence"] != runtime_claim["probe_sequence"]
                || original["parent_unchanged"] != true
                || original["mode"] != 23
                || original["process_birth"] != manifest["process_birth"]
            {
                return Err("无法预测: previous Hero actout manifest/origin differs".into());
            }
            let runtime_sha = hash(&runtime_raw);
            let battle_sha = hash(&battle_raw);
            let history_sha = hash(
                history_raw_for_qualification
                    .as_deref()
                    .ok_or("无法预测: previous Hero actout H2 bytes absent")?,
            );
            let parsed = crate::native_actout::Input::parse(
                &raw,
                &state.source_runtime,
                crate::native_actout::Identity {
                    parent_pid: pid,
                    process_birth: manifest["process_birth"]
                        .as_str()
                        .ok_or("无法预测: previous Hero actout process birth absent")?,
                    sequence: runtime_claim["probe_sequence"]
                        .as_u64()
                        .and_then(|n| n.try_into().ok())
                        .ok_or("无法预测: previous Hero actout sequence invalid")?,
                    runtime_sha256: &runtime_sha,
                    history_sha256: &history_sha,
                    battle_sha256: &battle_sha,
                    observation_rng: original["observation_begin"]["rng"]
                        .as_u64()
                        .and_then(|n| n.try_into().ok())
                        .ok_or("无法预测: previous Hero actout RNG origin invalid")?,
                },
            )?;
            state.input_context.last_combat_actout = Some(parsed.previous_hero_actout);
            Some(parsed)
        } else {
            None
        };
        let lifecycle_name = format!("clone-lifecycle-input-{pid}.json");
        for entry in fs::read_dir(probe).map_err(|e| e.to_string())? {
            let name = entry.map_err(|e| e.to_string())?.file_name();
            let name = name
                .to_str()
                .ok_or("无法预测: lifecycle filename encoding")?;
            if name.starts_with("clone-lifecycle-input-") && name != lifecycle_name {
                return Err("无法预测: lifecycle filename/PID differs".into());
            }
        }
        let native_lifecycle = if probe.join(&lifecycle_name).exists() {
            let origin = native_actout
                .as_ref()
                .ok_or("无法预测: lifecycle D1 needs same-point original identity")?;
            let raw = source(&lifecycle_name)?;
            Some(crate::native_lifecycle::Input::parse(
                &raw,
                &state.source_runtime,
                origin,
                &hash(&runtime_raw),
                &hash(&battle_raw),
            )?)
        } else {
            None
        };
        state.death_stages = native_lifecycle
            .as_ref()
            .map(crate::death_stages::State::import)
            .transpose()?;
        let qualification_name = format!("clone-qualification-{pid}.json");
        for entry in fs::read_dir(probe).map_err(|e| e.to_string())? {
            let name = entry.map_err(|e| e.to_string())?.file_name();
            let name = name
                .to_str()
                .ok_or("无法预测: qualification filename encoding")?;
            if name.starts_with("clone-qualification-") && name != qualification_name {
                return Err("无法预测: qualification filename/PID differs".into());
            }
        }
        if probe.join(&qualification_name).exists() {
            let raw = source(&qualification_name)?;
            let mut proof: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
            crate::ui_input_delta011::expand(&mut proof,development_support.is_some_and(|p|p.starts_with("dev-corpus008\\t010-config-f011-")))?;
            let manifest: Value = serde_json::from_slice(&source("probe-manifest.json")?)
                .map_err(|e| e.to_string())?;
            if manifest["parent_pid"] != pid
                || manifest["probe_sequence"] != runtime_claim["probe_sequence"]
            {
                return Err("无法预测: qualification manifest identity differs".into());
            }
            let runtime_sha = hash(&runtime_raw);
            let battle_sha = hash(&battle_raw);
            let source_sha = hash(&raw);
            let identity = crate::native_qualification::Identity {
                parent_pid: pid,
                process_birth: manifest["process_birth"]
                    .as_str()
                    .ok_or("qualification process birth missing")?,
                sequence: runtime_claim["probe_sequence"]
                    .as_u64()
                    .and_then(|n| n.try_into().ok())
                    .ok_or("qualification probe sequence invalid")?,
                runtime_sha256: &runtime_sha,
                battle_sha256: &battle_sha,
                source_sha256: &source_sha,
            };
            let bound = crate::native_qualification::Bound::import(&proof, &state, identity)?;
            crate::native_history::check_qualification_uses(
                history_raw_for_qualification
                    .as_deref()
                    .ok_or("无法预测: qualification requires same-point H2")?,
                &bound.input().skill_use_raw,
            )?;
            state.qualification = Some(std::sync::Arc::new(bound));
        }
        let provenance = json!({"original_probe":probe,"parent_pid":pid,"original_probe_sequence":runtime_claim["probe_sequence"],
            "source_sha256":source_hashes,"upgrades_copy":upgrades_path,"upgrades_sha256":upgrades_sha,
            "support_hash_matches_all_original_snapshots":true,"primary_acceptance":false,"town_before_support011":town_support,
            "prepared_game_sources_sha256":game.overlay.frozen004.as_ref().map(|s|&s.sha256),
            "compiled_enum_sha256":hash(include_bytes!("../schema/combat-enums-28063.json")),
            "compiled_config_sha256":hash(include_bytes!("../schema/combat-config-28063.json")),
            "active_singleplayer_packages":active_content,"activation_order":activation_order,
            "content_source":"same atomic original persist.game DLC list; installed files do not imply activation"});
        Ok(Self {
            state,
            provenance,
            native_history,
            native_actout,
            native_lifecycle,
            game,
        })
    }
    pub fn describe(&self) -> Result<Value, String> {
        let state = &self.state;
        let members=state.properties.coverage().into_iter().map(|(name,(fields,primitives))| Ok(json!({"document":name,
            "fields":fields,"primitives":primitives,"typed_export_sha256":hash(&state.properties.export(&name)?),
            "export_byte_equal":state.properties.export(&name)?==state.properties.original(&name)?.rebuild()?}))).collect::<Result<Vec<_>,String>>()?;
        let mut report = json!({"scope":"canonical native battle state; no action prediction or new twenty acceptance", "provenance":self.provenance,
            "context":state.context,"actors":state.actors.as_ref(),"queue":state.queue,"current_actor":state.current_actor()?.key,
            "party":state.party.as_ref(),"streams":state.rng.snapshot(),"import_rng_messages":state.rng.records(),"documents":members,
            "runtime_bytes_sha256":hash(state.source_runtime.source_bytes()),"native_history":self.native_history,
            "upgrades_rebuild_sha256":hash(&state.source_upgrades.rebuild()?),"certifies_t2":false,"shadow_actions":0});
        if let Some(facts) = &state.qualification {
            report["native_qualification"] = facts.input().describe();
        }
        if let Some(input) = &self.native_actout {
            report["native_actout"] = serde_json::to_value(input).map_err(|e| e.to_string())?;
        }
        if let Some(input) = &self.native_lifecycle {
            report["native_lifecycle"] = serde_json::to_value(input).map_err(|e| e.to_string())?;
        }
        if let Some(stages) = &state.death_stages {
            report["death_stages"] = serde_json::to_value(stages).map_err(|e| e.to_string())?;
        }
        Ok(report)
    }
}
