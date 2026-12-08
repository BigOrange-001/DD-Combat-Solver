//! Lossless original Battle/Hero DSON structure. Metadata is preserved in full;
//! semantic object identity comes from Meta1's explicit field index, so unknown
//! high Meta2 bits are neither discarded nor treated as gameplay values.
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet, HashMap}, sync::Arc};

type Result<T> = std::result::Result<T, String>;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub path: String,
    pub name: String,
    pub object: bool,
    pub name_hash: u32,
    pub field_info: u32,
    pub offset: usize,
    pub raw_hex: String,
}
#[derive(Debug, Clone)]
pub struct Document {
    original: Vec<u8>,
    ranges: Vec<std::ops::Range<usize>>,
    fields_by_path: Arc<HashMap<String, usize>>,
    objects_by_field: Arc<Vec<Option<usize>>>,
    pub fields: Vec<Field>,
    pub objects: Vec<[i32; 4]>,
}
fn u32_at(b: &[u8], p: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        b.get(p..p + 4)
            .ok_or("truncated DSON integer")?
            .try_into()
            .unwrap(),
    ))
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(2 * bytes.len());
    for &byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    output
}
fn unhex(s: &str) -> Result<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return Err("invalid hex payload".into());
    }
    fn digit(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let mut output = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().chunks_exact(2) {
        let hi = digit(pair[0]).ok_or("invalid digit found in string")?;
        let lo = digit(pair[1]).ok_or("invalid digit found in string")?;
        output.push(hi << 4 | lo);
    }
    Ok(output)
}
pub(crate) const FARM_WAVE_PATH: &str = "/base_root/wave_logic";
pub(crate) const FARM_BACKGROUND_FLAG: &str = "shouldSwapRoomBgs";

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldNames {
    Strict,
    Town,
    Map,
}

pub(crate) fn map_area_name(bytes: &[u8]) -> Result<String> {
    match std::str::from_utf8(bytes) {
        Ok(name) => Ok(name.to_owned()),
        // The map writer appends the room/corridor index as one byte.
        Err(_) if matches!(bytes, [b'r', b'o', b'o', 0x80..=0xff] | [b'c', b'o', b'r', 0x80..=0xff]) =>
            Ok(bytes.iter().copied().map(char::from).collect()),
        Err(error) => Err(error.to_string()),
    }
}

impl Document {
    fn field_index(&self, path: &str) -> Result<usize> {
        self.fields_by_path.get(path)
            .copied()
            .filter(|&index| self.fields.get(index).is_some_and(|field| field.path == path))
            .or_else(|| self.fields.iter().position(|field| field.path == path))
            .ok_or_else(|| format!("无法预测: missing native field {path}"))
    }

    pub fn field(&self, path: &str) -> Result<&Field> {
        Ok(&self.fields[self.field_index(path)?])
    }

    pub(crate) fn object_row(&self, field_index: usize) -> Option<&[i32; 4]> {
        let index = self.objects_by_field.get(field_index).copied().flatten()?;
        self.objects.get(index).filter(|row| row[1] == field_index as i32)
    }
    pub fn payload(&self, path: &str) -> Result<Vec<u8>> {
        let field = self.field(path)?;
        if field.object {
            return Err(format!("无法预测: expected primitive at {path}"));
        }
        self.aligned_payload(field)
    }
    pub fn byte(&self, path: &str) -> Result<u8> {
        let field = self.field(path)?;
        let raw = unhex(&field.raw_hex)?;
        if field.object || raw.len() != 1 {
            return Err(format!("无法预测: expected native byte at {path}"));
        }
        Ok(raw[0])
    }
    pub fn string(&self, path: &str) -> Result<String> {
        let payload = self.payload(path)?;
        let n = u32_at(&payload, 0)? as usize;
        if n == 0 || n.checked_add(4) != Some(payload.len()) || payload.last() != Some(&0) {
            return Err(format!("无法预测: invalid native string at {path}"));
        }
        std::str::from_utf8(&payload[4..payload.len() - 1])
            .map(String::from)
            .map_err(|e| e.to_string())
    }
    pub fn children(&self, path: &str) -> Result<Vec<&Field>> {
        let index = self.field_index(path)?;
        let object = self.object_row(index)
            .filter(|_| self.fields[index].object)
            .ok_or_else(|| format!("无法预测: missing native object {path}"))?;
        let mut children = Vec::with_capacity(object[2] as usize);
        let mut next = index + 1;
        for _ in 0..object[2] {
            let child = self.fields.get(next).ok_or("missing native DSON child")?;
            children.push(child);
            next += 1 + self.object_row(next).map_or(0, |row| row[3] as usize);
        }
        Ok(children)
    }
    pub fn embedded(&self, path: &str) -> Result<Self> {
        let payload = self.payload(path)?;
        let n = u32_at(&payload, 0)? as usize;
        if n.checked_add(4) != Some(payload.len()) {
            return Err(format!(
                "无法预测: embedded native DSON size differs at {path}"
            ));
        }
        Self::parse(&payload[4..])
    }
    pub fn parse(b: &[u8]) -> Result<Self> {
        Self::parse_names(b, FieldNames::Strict)
    }
    // Town's saved district table contains an original anonymous object.
    // Battle/Hero and oracle parsing keep their existing nonempty-name gate.
    pub(crate) fn parse_town_support(b: &[u8]) -> Result<Self> {
        Self::parse_names(b, FieldNames::Town)
    }
    pub(crate) fn parse_map_support(b: &[u8]) -> Result<Self> {
        Self::parse_names(b, FieldNames::Map)
    }
    fn parse_names(b: &[u8], names: FieldNames) -> Result<Self> {
        dd_data::execution004::outside("DSON parse")?;
        #[cfg(feature = "timing-profile")]
        let _timing = dd_data::telemetry024c::scope("shadow_dson_parse");
        if b.len() < 64
            || b.len() > 32 * 1024 * 1024
            || b[..4] != [1, 177, 0, 0]
            || u32_at(b, 8)? != 64
        {
            return Err("无法预测: unsupported native DSON header".into());
        }
        let object_count = u32_at(b, 20)? as usize;
        let field_count = u32_at(b, 44)? as usize;
        let meta1 = u32_at(b, 24)? as usize;
        let meta2 = u32_at(b, 48)? as usize;
        let start = u32_at(b, 60)? as usize;
        let length = u32_at(b, 56)? as usize;
        if object_count == 0
            || object_count > field_count
            || field_count > 100000
            || meta1 != 64
            || u32_at(b, 16)? as usize != object_count * 16
            || meta2 != meta1 + object_count * 16
            || start != meta2 + field_count * 12
            || start.checked_add(length) != Some(b.len())
        {
            return Err("无法预测: invalid native DSON block bounds".into());
        }
        let objects = (0..object_count)
            .map(|i| {
                let p = meta1 + i * 16;
                Ok([
                    u32_at(b, p)? as i32,
                    u32_at(b, p + 4)? as i32,
                    u32_at(b, p + 8)? as i32,
                    u32_at(b, p + 12)? as i32,
                ])
            })
            .collect::<Result<Vec<_>>>()?;
        let mut object_by_field = vec![None; field_count];
        for (index, row) in objects.iter().enumerate() {
            if row[1] < 0
                || row[1] as usize >= field_count
                || row[2] < 0
                || row[3] < row[2]
                || object_by_field[row[1] as usize].replace(index).is_some()
            {
                return Err("无法预测: invalid/duplicate native DSON object".into());
            }
        }
        let mut offsets = BTreeSet::new();
        let mut entries = vec![];
        for i in 0..field_count {
            let p = meta2 + i * 12;
            let hash = u32_at(b, p)?;
            let offset = u32_at(b, p + 4)? as usize;
            let info = u32_at(b, p + 8)?;
            let name_len = ((info >> 2) & 511) as usize;
            if (name_len < 2 && !(names == FieldNames::Town && name_len == 1 && info & 1 != 0 && hash == 0))
                || offset.checked_add(name_len).is_none_or(|end| end > length)
                || !offsets.insert(offset)
            {
                return Err("无法预测: invalid native DSON name bounds".into());
            }
            let raw = &b[start + offset..start + offset + name_len];
            if raw.last() != Some(&0) {
                return Err("无法预测: unterminated DSON name".into());
            }
            let name_bytes = &raw[..raw.len() - 1];
            let name = if names == FieldNames::Map {
                map_area_name(name_bytes)?
            } else {
                std::str::from_utf8(name_bytes).map_err(|error| error.to_string())?.to_owned()
            };
            if dd_data::dson013::hash_bytes(name_bytes) != hash {
                return Err("无法预测: native DSON field hash mismatch".into());
            }
            if (info & 1 != 0) != object_by_field[i].is_some() {
                return Err("无法预测: native DSON object flags disagree".into());
            }
            entries.push((name, hash, info, offset, name_len));
        }
        let sorted = offsets
            .into_iter()
            .chain(std::iter::once(length))
            .collect::<Vec<_>>();
        let ends = sorted
            .windows(2)
            .map(|v| (v[0], v[1]))
            .collect::<BTreeMap<_, _>>();
        let mut fields = vec![];
        let mut ranges = vec![];
        for (name, hash, info, offset, name_len) in entries {
            let end = ends[&offset];
            if offset + name_len > end {
                return Err("无法预测: overlapping native DSON fields".into());
            }
            fields.push(Field {
                path: String::new(),
                name,
                object: info & 1 != 0,
                name_hash: hash,
                field_info: info,
                offset: start + offset + name_len,
                raw_hex: hex(&b[start + offset + name_len..start + end]),
            });
            ranges.push(start + offset + name_len..start + end);
        }
        let mut doc = Self {
            original: b.to_vec(),
            ranges,
            fields,
            objects,
            fields_by_path: Arc::default(),
            objects_by_field: Arc::new(object_by_field),
        };
        let mut visited = BTreeSet::new();
        let end = doc.walk(0, None, "", &mut visited, 0)?;
        if end != field_count || visited.len() != object_count {
            return Err("无法预测: incomplete native DSON tree".into());
        }
        let mut fields_by_path = HashMap::with_capacity(field_count);
        for (index, field) in doc.fields.iter().enumerate() {
            fields_by_path.entry(field.path.clone()).or_insert(index);
        }
        doc.fields_by_path = Arc::new(fields_by_path);
        Ok(doc)
    }
    fn walk(
        &mut self,
        index: usize,
        parent: Option<usize>,
        prefix: &str,
        seen: &mut BTreeSet<usize>,
        depth: usize,
    ) -> Result<usize> {
        if depth > 128 {
            return Err("无法预测: native DSON nesting limit".into());
        }
        let field = self
            .fields
            .get_mut(index)
            .ok_or("DSON object exceeds field table")?;
        let path = format!("{prefix}/{}", field.name);
        field.path = path.clone();
        let Some(object) = self.objects_by_field[index] else {
            return Ok(index + 1);
        };
        let row = self.objects[object];
        if row[0] != parent.map_or(-1, |v| v as i32)
            || !field.raw_hex.is_empty()
            || !seen.insert(object)
        {
            return Err("无法预测: native DSON object structure mismatch".into());
        }
        let mut next = index + 1;
        let mut names = BTreeMap::new();
        let mut repeated_background_flag = false;
        for _ in 0..row[2] {
            let child = self.fields.get(next).ok_or("missing native DSON child")?;
            if let Some(previous) = names.insert(child.name.clone(), next) {
                // Steam Farmstead saves can write this boolean twice.
                if path != FARM_WAVE_PATH || child.name != FARM_BACKGROUND_FLAG
                    || repeated_background_flag || child.object
                    || !matches!(child.raw_hex.as_str(), "00" | "01")
                    || self.fields[previous].raw_hex != child.raw_hex
                {
                    return Err("无法预测: duplicate native DSON child name".into());
                }
                repeated_background_flag = true;
            }
            next = self.walk(next, Some(object), &path, seen, depth + 1)?;
        }
        if next - index - 1 != row[3] as usize {
            return Err("无法预测: native DSON descendant count mismatch".into());
        }
        Ok(next)
    }
    pub fn rebuild(&self) -> Result<Vec<u8>> {
        dd_data::execution004::outside("DSON rebuild")?;
        let mut output = self.original.clone();
        if self.fields.len() != self.ranges.len() {
            return Err("DSON field count changed".into());
        }
        for (field, range) in self.fields.iter().zip(&self.ranges) {
            let bytes = unhex(&field.raw_hex)?;
            if bytes.len() != range.len() || field.offset != range.start {
                return Err("DSON payload length/offset changed".into());
            }
            output[range.clone()].copy_from_slice(&bytes);
        }
        Ok(output)
    }
    pub fn aligned_payload(&self, field: &Field) -> Result<Vec<u8>> {
        let raw = unhex(&field.raw_hex)?;
        let skip = (4 - field.offset % 4) % 4;
        Ok(raw
            .get(skip..)
            .ok_or("truncated native DSON alignment")?
            .to_vec())
    }
    pub fn u32(&self, path: &str) -> Result<u32> {
        let field = self.field(path)?;
        if field.object {
            return Err(format!("无法预测: missing native field {path}"));
        }
        let raw = self.aligned_payload(field)?;
        if raw.len() != 4 {
            return Err(format!("无法预测: invalid native uint32 {path}"));
        }
        u32_at(&raw, 0)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn execution_boundary_rejects_dson_before_reading_any_bytes() {
        let _kernel = dd_data::execution004::enter();
        assert!(
            super::Document::parse(&[])
                .unwrap_err()
                .contains("forbidden inside decision execution")
        );
    }
    use super::*;
    pub(crate) fn sample() -> Vec<u8> {
        let mut payload = b"base_root\0current_hp\0".to_vec();
        while !payload.len().is_multiple_of(4) {
            payload.push(0xcd);
        }
        payload.extend(12.5f32.to_le_bytes());
        let mut header = [0u32; 16];
        header[0] = 45313;
        header[2] = 64;
        header[4] = 16;
        header[5] = 1;
        header[6] = 64;
        header[11] = 2;
        header[12] = 80;
        header[14] = payload.len() as u32;
        header[15] = 104;
        let mut bytes = header
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        for value in [-1i32, 0, 1, 1] {
            bytes.extend(value.to_le_bytes());
        }
        for (name, offset, info) in [
            ("base_root", 0u32, 1u32 | (10 << 2)),
            ("current_hp", 10, 0x80000000 | (11 << 2)),
        ] {
            for value in [dd_data::dson013::hash(name), offset, info] {
                bytes.extend(value.to_le_bytes());
            }
        }
        bytes.extend(payload);
        bytes
    }
    #[test]
    fn preserves_padding_metadata_and_real_payload_changes() {
        let original = sample();
        let mut doc = Document::parse(&original).unwrap();
        assert_eq!(doc.rebuild().unwrap(), original);
        assert_eq!(doc.fields[1].path, "/base_root/current_hp");
        assert_eq!(doc.fields[1].field_info, 0x80000000 | (11 << 2));
        let mut value = unhex(&doc.fields[1].raw_hex).unwrap();
        let at = (4 - doc.fields[1].offset % 4) % 4;
        value[at..at + 4].copy_from_slice(&10.5f32.to_le_bytes());
        doc.fields[1].raw_hex = hex(&value);
        assert_ne!(doc.rebuild().unwrap(), original);
        doc.fields[1].raw_hex.push_str("00");
        assert!(doc.rebuild().is_err());
    }
    #[test]
    fn truncation_hash_object_counts_and_payload_bounds_are_rejected() {
        let original = sample();
        for end in [0, 4, 63, original.len() - 1] {
            assert!(Document::parse(&original[..end]).is_err());
        }
        for offset in [80usize, 76, 92 + 4, 92 + 8] {
            let mut bad = original.clone();
            bad[offset] ^= 1;
            assert!(
                Document::parse(&bad).is_err(),
                "accepted corruption at {offset}"
            );
        }
        assert!(
            Document::parse(&original)
                .unwrap()
                .u32("/base_root/missing")
                .unwrap_err()
                .contains("missing")
        );
    }
    #[test]
    fn anonymous_town_object_does_not_widen_battle_parser() {
        let mut bytes = sample();
        // Replace the root's name with a one-byte empty name, retaining the
        // original object identity, complete metadata and zero payload.
        bytes.drain(104..113);
        let payload_length = (bytes.len()-104) as u32;
        bytes[56..60].copy_from_slice(&payload_length.to_le_bytes());
        bytes[80..84].copy_from_slice(&0u32.to_le_bytes());
        bytes[88..92].copy_from_slice(&5u32.to_le_bytes());
        bytes[96..100].copy_from_slice(&1u32.to_le_bytes());
        assert!(Document::parse(&bytes).is_err());
        let town = Document::parse_town_support(&bytes).unwrap();
        assert_eq!(town.fields[0].name, "");
        assert_eq!(town.rebuild().unwrap(), bytes);
        bytes[88] = 4; // An unnamed primitive remains invalid in either scope.
        assert!(Document::parse_town_support(&bytes).is_err());
    }
}
