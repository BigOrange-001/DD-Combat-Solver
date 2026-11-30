//! Hero rule24, restricted to absence in already-qualified BEFORE town slots.
//! Occupied slots still need their ActivityType; missing support stays unknown.
use crate::native_dson::{Document,Field};
use serde_json::Value;
use sha2::{Digest,Sha256};
use std::{collections::{BTreeMap,BTreeSet},fs,path::Path,sync::Arc};

#[derive(Debug,Clone,PartialEq,Eq)]
pub(crate) struct Context {guids:Result<Arc<BTreeSet<u32>>,String>}
impl Default for Context {
    fn default()->Self{Self{guids:Err("qualified original BEFORE town support unavailable".into())}}
}

const BUILDINGS:[&str;5]=["nomad_wagon","sanitarium","abbey","tavern","stage_coach"];
const GROUPS:[(&str,&str);8]=[("sanitarium","treatment"),("sanitarium","disease_treatment"),
    ("abbey","meditation"),("abbey","prayer"),("abbey","flagellation"),
    ("tavern","bar"),("tavern","gambling"),("tavern","brothel")];

fn slot_guids(fields:&[Field],read:impl Fn(&str)->Result<u32,String>)->Result<BTreeSet<u32>,String>{
    let mut selected=BTreeMap::new();
    for field in fields {
        let parts=field.path.split('/').collect::<Vec<_>>();
        if parts.len()>=5 && parts[1]=="base_root" && parts[2]=="buildings" && parts[4]=="activities" {
            if selected.insert(field.path.as_str(),field).is_some(){return Err("duplicate saved activity path".into())}
        }
    }
    let roots=BUILDINGS.map(|b|format!("/base_root/buildings/{b}/activities")).into_iter().collect::<BTreeSet<_>>();
    let actual=selected.keys().filter(|p|p.split('/').count()==5).map(|p|p.to_string()).collect::<BTreeSet<_>>();
    if actual!=roots || roots.iter().any(|p|!selected[p.as_str()].object){return Err("unsupported saved activity building containers".into())}
    let mut slots=BTreeSet::new();let mut groups=BTreeSet::new();let mut occupants=BTreeSet::new();
    // QuirkTreatment::Save e76724 calls Base::Save first, then serializes
    // its separate quirk_treatment object. It is not another Base slot.
    let extras=["treatment","disease_treatment"].map(|a|format!("/base_root/buildings/sanitarium/activities/{a}/quirk_treatment"));
    if extras.iter().any(|p|selected.get(p.as_str()).is_some_and(|f|!f.object)){
        return Err("invalid derived quirk treatment object".into())
    }
    for (building,activity) in GROUPS {
        let prefix=format!("/base_root/buildings/{building}/activities/{activity}");
        if !selected.get(prefix.as_str()).is_some_and(|f|f.object){return Err("saved activity group missing".into())}
        groups.insert(prefix.clone());let below=prefix.clone()+"/";let mut indices=vec![];
        for path in selected.keys().filter_map(|p|p.strip_prefix(&below)) {
            if path.contains('/') || building=="sanitarium" && path=="quirk_treatment" {continue}
            indices.push(path.parse::<usize>().map_err(|_|"nonnumeric saved activity slot")?);
        }
        indices.sort_unstable();
        if indices.is_empty() || indices.len()>16 || indices!=(0..indices.len()).collect::<Vec<_>>() {
            return Err("saved activity slot vector incomplete".into())
        }
        for index in indices {
            let slot=format!("{prefix}/{index}");let hero=slot.clone()+"/hero";
            if !selected.get(slot.as_str()).is_some_and(|f|f.object)
                || !selected.get(hero.as_str()).is_some_and(|f|!f.object) {
                return Err("saved activity slot hero missing".into())
            }
            let guid=read(&hero)?;
            // Base::Restore e7215b skips zero; Entry ctor initializes the
            // activity pointer null. Never treat an empty slot as Hero0.
            if guid!=0 && !occupants.insert(guid){return Err("duplicate occupied saved activity GUID".into())}
            slots.insert(slot);
        }
    }
    for path in selected.keys() {
        let parts=path.split('/').collect::<Vec<_>>();
        if roots.contains(*path) || groups.contains(*path) || extras.iter().any(|p|*path==p || path.starts_with(&(p.clone()+"/"))){continue}
        if parts.len()<7 || !slots.contains(&parts[..7].join("/")) {
            return Err("unknown saved activity group/slot shape".into())
        }
    }
    Ok(occupants)
}

impl Context {
    pub(crate) fn load(support:&Value)->Result<Self,String>{
        dd_data::execution004::outside("original town activity input")?;
        if support["same_original_before_hash"]!=true{return Ok(Self::default())}
        // Reuse the district loader's complete original BEFORE inventories,
        // rather than an unbound town copy or any action's afterstate.
        let path=Path::new(support["support_path"].as_str().ok_or("missing qualified town path")?);
        let raw=fs::read(path).map_err(|_|"无法预测: qualified activity town bytes unavailable")?;
        if support["bytes"].as_u64()!=Some(raw.len() as u64)
            || support["sha256"]!=format!("{:x}",Sha256::digest(&raw)) {
            return Err("无法预测: activity town differs from original BEFORE commitment".into())
        }
        Self::from_before_save(&raw)
    }
    pub(crate) fn from_before_save(raw: &[u8]) -> Result<Self, String> {
        dd_data::execution004::outside("original town activity input")?;
        let town = Document::parse_town_support(raw)?;
        Ok(Self { guids: slot_guids(&town.fields, |path| town.u32(path)).map(Arc::new) })
    }
    pub(crate) fn rule(&self,guid:u32)->Result<bool,String>{
        let occupants=self.guids.as_ref().map_err(|why|format!("无法预测: original activity membership / in_activity {why}"))?;
        if occupants.contains(&guid){return Err("无法预测: original activity membership / in_activity occupied type not aligned".into())}
        // Hero eed712 queries this exact roster GUID. No membership means
        // false before comparing ActivityType+40 with Buff+f4. Rule24's
        // validity table returns true; the caller keeps its normal inversion.
        Ok(false)
    }
}
