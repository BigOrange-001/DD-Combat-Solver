//! Lossless storage of actual original synthetic-control bytes, never a
//! reconstruction from action afterstates or expected control outcomes.
use serde_json::Value;
use sha2::{Digest,Sha256};
use std::fmt::Write;

fn decode(text:&str)->Result<Vec<u8>,String>{
    if text.len()!=44066||!text.is_ascii(){return Err("无法预测: UI delta base hex length".into())}
    (0..text.len()).step_by(2).map(|i|u8::from_str_radix(&text[i..i+2],16)
        .map_err(|_|"无法预测: UI delta base hex encoding".into())).collect()
}
fn hash(bytes:&[u8])->String{format!("{:x}",Sha256::digest(bytes))}

pub(crate) fn expand(value:&mut Value,allow_factory:bool)->Result<(),String>{
    let Some(ui)=value.get_mut("ui_candidate").and_then(Value::as_object_mut) else{return Ok(())};
    let Some(base)=ui.get("control_input_base011").cloned() else{
        if ui.get("controls").and_then(Value::as_array).is_some_and(|v|v.iter().any(|c|c.get("input_delta011").is_some())){
            return Err("无法预测: UI input delta has no source base".into())
        }
        return Ok(())
    };
    let owner=base["owner"].as_str().ok_or("UI delta owner absent")?;
    if !allow_factory||!owner.starts_with("t010-config-f011-")||owner.len()<18||owner.len()>64
        ||!owner.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b==b'-')
        ||base.as_object().map(|o|o.len())!=Some(5)||base["schema"].as_u64()!=Some(1)||base["bytes"].as_u64()!=Some(22033){
        return Err("无法预测: invalid owned011 UI delta envelope".into())
    }
    let bytes=decode(base["hex"].as_str().ok_or("UI delta base bytes absent")?)?;
    if base["sha256"].as_str()!=Some(hash(&bytes).as_str()){return Err("无法预测: UI delta base hash differs".into())}
    let controls=ui.get_mut("controls").and_then(Value::as_array_mut).ok_or("UI delta controls absent")?;
    if controls.is_empty()||controls.len()>64{return Err("无法预测: UI delta control population".into())}
    for (index,control) in controls.iter_mut().enumerate(){
        let object=control.as_object_mut().ok_or("UI delta control object absent")?;
        if object.contains_key("input_hex"){return Err("无法预测: ambiguous UI input encoding".into())}
        let delta=object.get("input_delta011").ok_or("UI control delta absent")?;
        if delta.as_object().map(|o|o.len())!=Some(2){return Err("无法预测: UI delta unknown fields".into())}
        let patches=delta["patches"].as_array().ok_or("UI byte patches absent")?;
        if patches.len()>22033||(index==0&&!patches.is_empty()){return Err("无法预测: UI patch population".into())}
        let mut decoded=bytes.clone();let mut previous=None;
        for patch in patches{
            let pair=patch.as_array().filter(|p|p.len()==2).ok_or("UI byte patch shape")?;
            let offset=pair[0].as_u64().filter(|n|*n<22033).ok_or("UI byte patch offset")? as usize;
            let byte=pair[1].as_u64().filter(|n|*n<=255).ok_or("UI byte patch value")? as u8;
            if previous.is_some_and(|n|n>=offset)||decoded[offset]==byte{return Err("无法预测: noncanonical UI byte patches".into())}
            previous=Some(offset);decoded[offset]=byte;
        }
        if delta["sha256"].as_str()!=Some(hash(&decoded).as_str()){return Err("无法预测: reconstructed UI input hash differs".into())}
        let mut text=String::with_capacity(44066);for byte in decoded{write!(text,"{byte:02x}").map_err(|e|e.to_string())?;}
        object.remove("input_delta011");object.insert("input_hex".into(),Value::String(text));
    }
    ui.remove("control_input_base011");Ok(())
}
