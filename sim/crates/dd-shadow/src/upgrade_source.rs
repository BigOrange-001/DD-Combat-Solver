//! Preserve the actual source bytes; plaintext support is enabled only by the
//! task010 development importer, never by the legacy acceptance entry point.
use crate::{native_dson::Document,profile_support::Upgrades};
use serde::{Deserialize,Deserializer,de::{self,MapAccess,Visitor}};
use std::{collections::BTreeMap,fmt};

#[derive(Debug,Clone)]
pub enum Source {
    Native(Document),
    Plaintext { original:Vec<u8>, ledger:Upgrades },
}
impl From<Document> for Source {fn from(value:Document)->Self{Self::Native(value)}}
impl Source {
    pub fn parse_development010(raw:&[u8])->Result<Self,String>{
        dd_data::execution004::outside("upgrade source parse")?;
        if raw.iter().copied().find(|b|!b.is_ascii_whitespace())!=Some(b'{') {
            return Document::parse(raw).map(Self::Native);
        }
        let plain:Plain=serde_json::from_slice(raw).map_err(|e|format!("无法预测: plaintext upgrade ledger: {e}"))?;
        if plain.version!=1{return Err("无法预测: plaintext upgrade version".into())}
        let _discounts=plain.data.discounts;
        let mut rows=vec![];
        for row in plain.data.purchases.into_values(){
            let code=row.requirement_code.as_bytes();
            if code.len()!=1||!code[0].is_ascii(){return Err("无法预测: plaintext upgrade requirement byte".into())}
            rows.push((row.instance_number,row.tree_id,code[0],row.is_purchased));
        }
        Ok(Self::Plaintext{original:raw.to_vec(),ledger:Upgrades::from_ledger(rows)?})
    }
    pub fn import(&self)->Result<Upgrades,String>{
        match self {Self::Native(doc)=>Upgrades::import(doc),Self::Plaintext{ledger,..}=>Ok(ledger.clone())}
    }
    pub fn rebuild(&self)->Result<Vec<u8>,String>{
        match self {Self::Native(doc)=>doc.rebuild(),Self::Plaintext{original,..}=>Ok(original.clone())}
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plain {version:u32,data:Data}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    #[serde(deserialize_with="unique_map")]
    purchases:BTreeMap<String,Purchase>,
    discounts:serde_json::Map<String,serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Purchase {instance_number:u32,tree_id:u32,requirement_code:String,is_purchased:bool}
fn unique_map<'de,D,T>(deserializer:D)->Result<BTreeMap<String,T>,D::Error>
where D:Deserializer<'de>,T:Deserialize<'de>{
    struct Unique<T>(std::marker::PhantomData<T>);
    impl<'de,T:Deserialize<'de>> Visitor<'de> for Unique<T>{
        type Value=BTreeMap<String,T>;
        fn expecting(&self,f:&mut fmt::Formatter)->fmt::Result{f.write_str("unique upgrade record names")}
        fn visit_map<A:MapAccess<'de>>(self,mut input:A)->Result<Self::Value,A::Error>{
            let mut out=BTreeMap::new();
            while let Some((name,row))=input.next_entry::<String,T>()? {
                if out.insert(name.clone(),row).is_some(){return Err(de::Error::custom(format!("duplicate upgrade record {name}")))}
            }
            Ok(out)
        }
    }
    deserializer.deserialize_map(Unique(std::marker::PhantomData))
}
