//! Header-level normalization for the Steam combat reader. Keep the source parser
//! lossless for diagnostics and leave the historical import paths unchanged.
use crate::darkest::{Document, Param, Record};
use std::collections::BTreeMap;

fn bounded_names(p: &mut Param, count: usize, bytes: usize) -> crate::combat::Result<()> {
    p.values.truncate(count);
    if let Some(i) = p.values.iter().position(|v| v.text.is_empty() || v.text.starts_with('.')) {
        p.values.truncate(i);
    }
    for value in &mut p.values {
        // The caller reserves one byte for NUL. A split UTF-8 codepoint is
        // not a Rust String and must never alias a shorter, valid name.
        if value.text.len() > bytes {
            if !value.text.is_char_boundary(bytes) {
                return Err(format!("{}: native {bytes}-byte name splits UTF-8", p.name));
            }
            value.text.truncate(bytes);
        }
    }
    Ok(())
}

fn last_param_only(record: &mut Record, field: &str) {
    if let Some(last) = record.params.iter().rposition(|p| p.name == field) {
        let mut i = 0;
        record.params.retain(|p| {
            i += 1;
            i == last + 1 || p.name != field
        });
    }
}

pub(super) fn name_list(record: &mut Record, field: &str, count: usize, bytes: usize)
    -> crate::combat::Result<()> {
    last_param_only(record, field);
    if let Some(p) = record.params.iter_mut().find(|p| p.name == field) {
        bounded_names(p, count, bytes)?;
    }
    Ok(())
}

pub(super) fn effect_header(record: &mut Record) -> crate::combat::Result<()> {
    // Use the last selector in each physical header.
    name_list(record, "buff_ids", 8, 63)
}

// Reuse an existing Effect object. Scalar writes replace earlier
// values, whereas the ID list appends even identical IDs. Unknown repeated lists
// must remain ambiguous rather than silently discarding an operation.
pub(super) fn merge_effect(base: &mut Record, next: &Record) -> bool {
    if base.key != "effect" || next.key != "effect" || base.param("target").is_none()
        || next.param("target").is_none() {
        return false;
    }
    for p in &next.params {
        if let Some(old) = base.params.iter_mut().find(|o| o.name == p.name) {
            match p.name.as_str() {
                "buff_ids" => old.values.extend_from_slice(&p.values),
                // The enable switch is scalar. Inline stat lists still require
                // their own append semantics and remain ambiguous below.
                "combat_stat_buff" if old.values.len() == 1 && p.values.len() == 1
                    && [&old.values[0], &p.values[0]].iter()
                        .all(|v| matches!(v.text.as_str(), "0" | "1")) => *old = p.clone(),
                "summon_monsters" | "summon_ranks" | "combat_stat_buff" | "clear_buffs" => return false,
                _ if p.values.len() == 1 && old.values.len() == 1 => *old = p.clone(),
                _ => return false,
            }
        } else {
            base.params.push(p.clone());
        }
    }
    true
}

fn common_effects(name: &str) -> bool { name == "effect" || name.ends_with("_effects") }

fn skill_header(record: &mut Record, modded: bool) -> crate::combat::Result<()> {
    // Read each mode suffix only while iterating this row's valid_modes.
    // Enforce separate bounds for these three lists.
    name_list(record, "effect", 16, 63)?;
    name_list(record, "valid_modes", 8, 63)?;
    let modes = record.param("valid_modes").map(|p| p.values.clone()).unwrap_or_default();
    if modded {
        record.params.retain(|p| p.name.strip_suffix("_effects")
            .is_none_or(|name| modes.iter().any(|v| v.text == name)));
    }
    for mode in modes {
        last_param_only(record, &format!("{}_effects", mode.text));
    }
    for p in &mut record.params {
        if p.name.ends_with("_effects") {
            bounded_names(p, 12, 63)?;
        }
    }
    Ok(())
}

fn join_skill(base: &mut Record, row: &Record) {
    for p in &row.params {
        if matches!(p.name.as_str(), "level" | "id") { continue; }
        if common_effects(&p.name) {
            base.params.push(p.clone());
        } else if p.name == "target" && (p.values.is_empty()
            || base.param("target").is_none_or(|t| t.values.is_empty() || t.values[0].text.is_empty())) {
            // The self-target bit set while parsing the first line is sticky.
            continue;
        } else if let Some(old) = base.params.iter_mut().find(|o| o.name == p.name) {
            if p.name == "valid_modes" {
                for v in &p.values {
                    if !old.values.iter().any(|x| x.text == v.text) { old.values.push(v.clone()); }
                }
            } else {
                *old = p.clone();
            }
        } else {
            base.params.push(p.clone());
        }
    }
}

pub(super) fn skills(doc: &mut Document, heroes: bool, modded: bool) -> crate::combat::Result<()> {
    let mut levels = BTreeMap::<(String, i32), usize>::new();
    let mut rows: Vec<Record> = Vec::with_capacity(doc.records.len());
    for mut row in std::mem::take(&mut doc.records) {
        if matches!(row.key.as_str(), "combat_skill" | "combat_move_skill" | "riposte_skill" | "skill") {
            skill_header(&mut row, modded)?;
        } else if modded {
            match row.key.as_str() {
                "spawn" if !heroes => {
                    name_list(&mut row, "effects", 4, 31)?;
                    name_list(&mut row, "wave_effects", 4, 31)?;
                }
                "hp_reaction" | "death_reaction" => name_list(&mut row, "effects", 16, 63)?,
                "crit" => name_list(&mut row, "effects", 8, 63)?,
                _ => {}
            }
        }
        if heroes && modded && row.key == "combat_skill"
            && let Ok(id) = crate::combat::text(&row, "id").map(str::to_owned)
        {
            if row.param("level").is_none() {
                // Apply to the selected skill, independent of level.
                // Only already-declared levels have a recipient for a continuation.
                for (_, &index) in levels.iter().filter(|((name, _), _)| name == &id) {
                    join_skill(&mut rows[index], &row);
                }
                continue;
            }
            if let Ok(level) = crate::combat::integer(&row, "level") {
                let index = *levels.entry((id, level)).or_insert(rows.len());
                if index < rows.len() {
                    join_skill(&mut rows[index], &row);
                    continue;
                }
                if row.param("target").is_none() {
                    row.params.push(Param { name: "target".into(), values: vec![] });
                }
            }
        }
        rows.push(row);
    }
    doc.records = rows;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::darkest::parse_str;

    #[test]
    fn repeated_stat_enable_is_scalar_but_a_list_is_not() {
        let mut doc = parse_str(concat!(
            "effect: .name q .target performer .combat_stat_buff 1 .duration 2\n",
            "effect: .name q .target performer .combat_stat_buff 1 .duration 3\n",
            "effect: .name q .target performer .combat_stat_buff 1 2\n",
        ));
        let mut row = doc.records.remove(0);
        assert!(merge_effect(&mut row, &doc.records[0]));
        assert_eq!(crate::combat::text(&row, "duration").unwrap(), "3");
        assert!(!merge_effect(&mut row, &doc.records[1]));
    }

    #[test]
    fn bounded_lists_append_across_headers_with_repetition() {
        let mut doc = parse_str(concat!(
            "effect: .name q .target target .chance 0.8 .buff_ids a b c d e f g h overflow\n",
            "effect: .name q .target performer .buff_ids a i\n",
        ));
        for row in &mut doc.records { effect_header(row).unwrap(); }
        let mut r = doc.records.remove(0);
        assert!(merge_effect(&mut r, &doc.records[0]));
        assert_eq!(crate::combat::text(&r, "target").unwrap(), "performer");
        assert_eq!(crate::combat::text(&r, "chance").unwrap(), "0.8");
        assert_eq!(r.param("buff_ids").unwrap().values.iter().map(|v| &*v.text).collect::<Vec<_>>(),
                   ["a","b","c","d","e","f","g","h","a","i"]);
    }

    #[test]
    fn shared_skill_continuations_are_per_level_and_per_mode() {
        let mut doc = parse_str(concat!(
            "combat_skill: .id q .level 0 .target 12 .effect a b c d e f g h i j k l m n o p ignored\n",
            "combat_skill: .id q .level 1 .effect t\n",
            "combat_skill: .id q .target 34 .valid_modes red .red_effects x y .effect shared\n",
            "combat_skill: .id q .level 1 .effect after .red_effects missing_valid_modes\n",
        ));
        skills(&mut doc, true, true).unwrap();
        assert_eq!(doc.records.len(), 2);
        let (first, second) = (&doc.records[0], &doc.records[1]);
        assert_eq!(first.param("effect").unwrap().values.len(), 16);
        assert_eq!(first.params_named("effect").count(), 2);
        assert_eq!(second.params_named("effect").count(), 3);
        assert_eq!(second.params_named("red_effects").count(), 1);
        assert_eq!(first.param("target").unwrap().values[0].text, "34");
        assert!(second.param("target").unwrap().values.is_empty());
    }

    #[test]
    fn spawn_and_critical_effects_have_different_slot_sizes() {
        let mut doc = parse_str(concat!(
            "spawn: .effects ignored .effects a b c 12345678901234567890123456789012 e\n",
            "crit: .effects a b c d e f g h i\n",
        ));
        skills(&mut doc, false, true).unwrap();
        let spawn = &doc.records[0].param("effects").unwrap().values;
        assert_eq!(spawn.len(), 4);
        assert_eq!(spawn[0].text, "a");
        assert_eq!(spawn[3].text.len(), 31);
        assert_eq!(doc.records[1].param("effects").unwrap().values.len(), 8);
        let mut split = parse_str("spawn: .effects 123456789012345678901234567890甲\n");
        assert!(skills(&mut split, false, true).is_err());
    }
}
