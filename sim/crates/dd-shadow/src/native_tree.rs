//! DSON import/export boundary codec. Execution uses memory_state blocks;
//! this module retains original writer metadata and lossless encoding checks.
use crate::{
    native_dson::{Document, FARM_BACKGROUND_FLAG},
    native_schema::{Kind, Projection, Value},
};
use std::collections::BTreeMap;

pub use crate::memory_state::{Body, Node};
use std::sync::Arc;
#[derive(Debug, Clone)]
pub struct Tree {
    pub root: Node,
    header: [u8; 64],
}
impl Tree {
    pub fn import(doc: &Document, projection: &Projection) -> Result<Self, String> {
        #[cfg(feature = "timing-profile")]
        let _timing = dd_data::telemetry024c::scope("shadow_tree_import");
        projection
            .require_all_scalar_types()
            .map_err(|e| format!("无法预测: untyped native tree {e:?}"))?;
        let root = Self::read_root(doc, projection, false)?;
        let bytes = doc.rebuild()?;
        let tree = Self {
            root,
            header: bytes[..64].try_into().unwrap(),
        };
        // Import must preserve the actual original writer metadata and padding.
        if tree.encode_bytes(&tree.root)? != bytes {
            return Err("无法预测: native tree import did not rebuild original bytes".into());
        }
        Ok(tree)
    }

    pub(crate) fn steam_route_map(doc: &Document, projection: &Projection) -> Result<Node, String> {
        Self::read_root(doc, projection, true)
    }

    fn read_root(doc: &Document, projection: &Projection, battle_map: bool) -> Result<Node, String> {
        fn read(doc: &Document, p: &Projection, index: &mut usize, battle_map: bool) -> Result<Node, String> {
            let field = doc
                .fields
                .get(*index)
                .ok_or("native tree field out of bounds")?;
            *index += 1;
            let (body, padding) = if field.object {
                let object = doc.object_row(*index - 1).ok_or("native object missing")?;
                let mut children = Vec::with_capacity(object[2] as usize);
                for _ in 0..object[2] {
                    if battle_map && tile_contents(&doc.fields[*index].path) {
                        // Contents such as doors and rescued Heroes belong to
                        // exploration. Preserve their original map document.
                        let contents = doc.object_row(*index).ok_or("native tile contents are not an object")?;
                        *index += 1 + contents[3] as usize;
                    } else {
                        children.push(read(doc, p, index, battle_map)?);
                    }
                }
                (Body::Object(Arc::new(children)), vec![])
            } else {
                let v = p
                    .known
                    .get(&field.path)
                    .ok_or_else(|| format!("无法预测: native type proof missing at {}", field.path))?
                    .value
                    .clone();
                let skip = if matches!(v.kind(), Kind::Bool | Kind::Byte) {
                    0
                } else {
                    (4 - field.offset % 4) % 4
                };
                let padding = field
                    .raw_hex
                    .get(..skip * 2)
                    .ok_or("native alignment missing")?;
                let bytes = (0..padding.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&padding[i..i + 2], 16).map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>, _>>()?;
                (Body::Primitive(v), bytes)
            };
            Ok(Node::from_data(crate::memory_state::NodeData {
                name: field.name.clone(),
                body,
                validated: Default::default(),
                source_info: field.field_info,
                source_padding: padding,
            }))
        }
        let mut index = 0;
        let root = read(doc, projection, &mut index, battle_map)?;
        if index != doc.fields.len() {
            return Err("native tree did not consume every field".into());
        }
        Ok(root)
    }
    pub fn at(&self, path: &str) -> Result<&Node, String> {
        let relative = path
            .strip_prefix(&format!("/{}", self.root.name))
            .ok_or("native tree root differs")?;
        self.root.at(relative)
    }
    pub fn at_mut(&mut self, path: &str) -> Result<&mut Node, String> {
        let relative = path
            .strip_prefix(&format!("/{}", self.root.name))
            .ok_or("native tree root differs")?;
        self.root.at_mut(relative)
    }
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        self.encode_root(&self.root)
    }
    pub fn encode_root(&self, root: &Node) -> Result<Vec<u8>, String> {
        let bytes = self.encode_bytes(root)?;
        Document::parse(&bytes)?;
        Ok(bytes)
    }

    pub(crate) fn document(&self, root: &Node) -> Result<Document, String> {
        Document::parse(&self.encode_bytes(root)?)
    }

    fn encode_bytes(&self, root: &Node) -> Result<Vec<u8>, String> {
        dd_data::execution004::outside("DSON export")?;
        let mut fields: Vec<(u32, u32, u32)> = vec![];
        let mut objects: Vec<[i32; 4]> = vec![];
        let mut data = vec![];
        fn write(
            node: &Node,
            parent: i32,
            depth: usize,
            base_root: bool,
            fields: &mut Vec<(u32, u32, u32)>,
            objects: &mut Vec<[i32; 4]>,
            data: &mut Vec<u8>,
        ) -> Result<(), String> {
            if depth > 128
                || fields.len() >= 100000
                || node.name.is_empty()
                || node.name.len() >= 511
                || node.name.contains(['\0', '/'])
            {
                return Err("无法预测: invalid native output node".into());
            }
            let index = fields.len();
            let offset = data.len() as u32;
            data.extend(node.name.as_bytes());
            data.push(0);
            let low = ((node.name.len() + 1) as u32) << 2;
            match &node.body {
                Body::Object(children) => {
                    let object = objects.len();
                    // Original top bit is retained, object index is rebuilt.
                    let info = (node.source_info & 0x80000000) | ((object as u32) << 11) | low | 1;
                    fields.push((dd_data::dson013::hash(&node.name), offset, info));
                    objects.push([parent, index as i32, children.len() as i32, 0]);
                    let mut names = BTreeMap::<_, &Node>::new();
                    let mut repeated_background_flag = false;
                    for child in children.iter() {
                        if let Some(previous) = names.insert(&child.name, child) {
                            if !base_root || depth != 1 || node.name != "wave_logic"
                                || child.name != FARM_BACKGROUND_FLAG || repeated_background_flag
                                || !matches!(child.value(), Ok(Value::Bool(_)))
                                || previous.value().ok() != child.value().ok()
                            {
                                return Err("无法预测: duplicate native output child".into());
                            }
                            repeated_background_flag = true;
                        }
                        write(child, object as i32, depth + 1, base_root, fields, objects, data)?;
                    }
                    objects[object][3] = (fields.len() - index - 1) as i32;
                }
                Body::Primitive(value) => {
                    fields.push((
                        dd_data::dson013::hash(&node.name),
                        offset,
                        (node.source_info & !0x7ff) | low,
                    ));
                    if !matches!(value.kind(), Kind::Bool | Kind::Byte) {
                        let n = (4 - data.len() % 4) % 4;
                        if n == node.source_padding.len() {
                            data.extend(&node.source_padding);
                        } else {
                            data.resize(data.len() + n, 0);
                        }
                    }
                    data.extend(encode_value(value)?);
                }
            }
            Ok(())
        }
        write(root, -1, 0, root.name == "base_root", &mut fields, &mut objects, &mut data)?;
        let mut header = self.header;
        for (at, value) in [
            (16, objects.len() * 16),
            (20, objects.len()),
            (24, 64),
            (44, fields.len()),
            (48, 64 + objects.len() * 16),
            (56, data.len()),
            (60, 64 + objects.len() * 16 + fields.len() * 12),
        ] {
            header[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
        }
        let mut out = header.to_vec();
        for row in objects {
            for n in row {
                out.extend(n.to_le_bytes());
            }
        }
        for row in fields {
            for n in [row.0, row.1, row.2] {
                out.extend(n.to_le_bytes());
            }
        }
        out.extend(data);
        Ok(out)
    }
}

fn tile_contents(path: &str) -> bool {
    let Some((_, tiles)) = path.strip_prefix("/base_root/map/static_dynamic/areas/").and_then(|path| path.split_once("/tiles/")) else {
        return false;
    };
    tiles.split_once('/')
        .is_some_and(|(tile, child)| tile.starts_with("tile") && child == "content_list")
}

fn encode_value(value: &Value) -> Result<Vec<u8>, String> {
    Ok(match value {
        Value::Bool(v) => vec![u8::from(*v)],
        Value::Byte(v) => vec![*v],
        Value::Bytes4(v) => v.to_vec(),
        Value::Bytes16(v) => v.to_vec(),
        Value::Bits64(v) => v.to_le_bytes().to_vec(),
        Value::Int32(v) => v.to_le_bytes().to_vec(),
        Value::Uint32(v) => v.to_le_bytes().to_vec(),
        Value::Float32 { bits, value } => {
            if !f32::from_bits(*bits).is_finite()
                || f64::from(f32::from_bits(*bits)).to_bits() != value.to_bits()
            {
                return Err("无法预测: inconsistent native output float".into());
            }
            bits.to_le_bytes().to_vec()
        }
        Value::String(v) => {
            let mut out = ((v.len() + 1) as u32).to_le_bytes().to_vec();
            out.extend(v.as_bytes());
            out.push(0);
            out
        }
        Value::Blob(v) => {
            let mut out = (v.len() as u32).to_le_bytes().to_vec();
            out.extend(v);
            out
        }
        Value::Words(v) => {
            let mut out = (v.len() as u32).to_le_bytes().to_vec();
            for n in v {
                out.extend(n.to_le_bytes());
            }
            out
        }
        Value::Strings { values, padding } => {
            if values.len() != padding.len() {
                return Err("invalid native string vector padding".into());
            }
            let mut out = (values.len() as u32).to_le_bytes().to_vec();
            for (v, pad) in values.iter().zip(padding) {
                let n = (4 - out.len() % 4) % 4;
                if n == pad.len() {
                    out.extend(pad);
                } else {
                    out.resize(out.len() + n, 0);
                }
                out.extend(((v.len() + 1) as u32).to_le_bytes());
                out.extend(v.as_bytes());
                out.push(0);
            }
            out
        }
    })
}
