//! Roster's embedded Hero save is a serialization mirror of the live Hero.
//! Decode/type proofs belong to import; encoding belongs to export only.
//! The action kernel operates on the single live typed Hero subtree.
use crate::{
    battle_state::{Actor, Side},
    native_archive::Archive,
    native_schema::{FieldObservation, Projection, Schema},
    native_tree::{Body, Node, Tree},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, Clone)]
pub(crate) struct Mirror {
    pub hero_guid: u32,
    pub target_document: String,
    pub target_path: String,
    pub source_document: String,
    pub source_path: String,
    tree: Tree,
    initial_source: Node,
}

fn same_values(a: &Node, b: &Node) -> bool {
    a.name == b.name
        && match (&a.body, &b.body) {
            (Body::Primitive(a), Body::Primitive(b)) => a == b,
            (Body::Object(a), Body::Object(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| same_values(a, b))
            }
            _ => false,
        }
}

/// Preserve this serializer's padding/metadata for existing fields while
/// following the canonical state's complete child order and structural edits.
fn merge(template: &Node, source: &Node) -> Result<Node, String> {
    if template.name != source.name {
        return Err("无法预测: Roster/Hero mirror node identity differs".into());
    }
    let mut out = template.clone();
    out.body = match (&template.body, &source.body) {
        (Body::Primitive(a), Body::Primitive(b)) if a.kind() == b.kind() => {
            Body::Primitive(b.clone())
        }
        (Body::Object(old), Body::Object(current)) => Body::Object(Arc::new(
            current
                .iter()
                .map(|node| match old.iter().find(|n| n.name == node.name) {
                    Some(previous) => merge(previous, node),
                    None => Ok(node.clone()),
                })
                .collect::<Result<Vec<_>, String>>()?,
        )),
        _ => return Err("无法预测: Roster/Hero mirror node type differs".into()),
    };
    Ok(out)
}

impl Mirror {
    pub fn bind_source(&mut self, source: &Node) -> Result<(), String> {
        if !same_values(&self.initial_source, source) {
            return Err("无法预测: Roster mirror canonical import source differs".into());
        }
        self.initial_source = source.clone();
        Ok(())
    }
    pub fn dirty(&self, source: &Node) -> bool {
        match (&self.initial_source.body, &source.body) {
            (Body::Object(a), Body::Object(b)) => !Arc::ptr_eq(a, b),
            _ => true,
        }
    }
    pub fn encode(&self, source: &Node) -> Result<Vec<u8>, String> {
        let mut root = self.tree.root.clone();
        let children = root.children_mut()?;
        let current = source.children()?;
        if current.iter().map(|n| &n.name).collect::<Vec<_>>()
            != self
                .initial_source
                .children()?
                .iter()
                .map(|n| &n.name)
                .collect::<Vec<_>>()
        {
            return Err(
                "无法预测: live Hero root serializer fields/order changed without proof".into(),
            );
        }
        // Seven Roster-only fields remain in their original position/value.
        // Every live Hero root field was checked at import and is replaced.
        for source in current {
            let target = children
                .iter_mut()
                .find(|n| n.name == source.name)
                .ok_or("无法预测: new Hero root field has no Roster mirror proof")?;
            *target = merge(target, source)?;
        }
        self.tree.encode_root(&root)
    }
}

pub(crate) fn import(
    archive: &Archive,
    battle: &Tree,
    actors: &[Actor],
) -> Result<Vec<Mirror>, String> {
    let roster = archive.file("persist.roster.json")?;
    let index = archive
        .files
        .iter()
        .position(|f| std::ptr::eq(f, roster))
        .unwrap();
    let mut groups = BTreeMap::new();
    for event in &archive.field_events {
        if event.archive_entry == u32::MAX {
            groups
                .entry((&event.writer, event.generation))
                .or_insert_with(Vec::new)
                .push(event);
        }
    }
    let mut out = vec![];
    for actor in actors.iter().filter(|a| a.key.side == Side::Heroes) {
        let path = format!(
            "/base_root/heroes/{}/hero_file_data/raw_data",
            actor.key.guid
        );
        let field_index = roster
            .document
            .fields
            .iter()
            .position(|f| f.path == path)
            .ok_or("无法预测: live Hero has no Roster mirror")?;
        let sinks = archive
            .field_events
            .iter()
            .filter(|e| e.archive_entry as usize == index && e.field_index == field_index)
            .collect::<Vec<_>>();
        if sinks.len() != 1 {
            return Err("无法预测: Roster Hero blob has no unique original writer event".into());
        }
        // In the original56a8f5 save, the freshly completed nested writer
        // is followed immediately by its Blob event. Cached town Hero blobs
        // have no such witness and cannot stand in for a live party member.
        let writers = groups
            .values()
            .filter(|g| {
                g.last()
                    .is_some_and(|e| e.sequence.checked_add(1) == Some(sinks[0].sequence))
            })
            .collect::<Vec<_>>();
        if writers.len() != 1 {
            return Err("无法预测: live Roster Hero nested writer generation unavailable".into());
        }
        let document = roster.document.embedded(&path)?;
        let observations = writers[0]
            .iter()
            .map(|e| {
                let bytes = (0..e.name_hex.len())
                    .step_by(2)
                    .map(|i| {
                        e.name_hex
                            .get(i..i + 2)
                            .ok_or("invalid nested field name")
                            .and_then(|s| {
                                u8::from_str_radix(s, 16).map_err(|_| "invalid nested field hex")
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(FieldObservation {
                    field_index: e.field_index,
                    name: String::from_utf8(bytes).map_err(|e| e.to_string())?,
                    slot: e.slot,
                    kind: e.kind,
                    caller_rva: e.caller_rva,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let projection = Projection::from_observations(&document, &observations)?;
        // Also check the already certified Hero/Actor static types at their
        // native standalone scope; no type inference from raw byte lengths.
        let mut scoped = document.clone();
        for field in &mut scoped.fields {
            field.path = format!(
                "{}{}",
                actor.path,
                field
                    .path
                    .strip_prefix("/base_root")
                    .ok_or("nested Hero root differs")?
            );
        }
        let registered = Schema::registered()?.project(&scoped);
        if !registered.invalid.is_empty() {
            return Err("无法预测: invalid nested Hero registered values".into());
        }
        for (path, known) in registered.known {
            let original = format!("/base_root{}", path.strip_prefix(&actor.path).unwrap());
            if projection
                .known
                .get(&original)
                .is_none_or(|v| v.kind != known.kind || v.value != known.value)
            {
                return Err("无法预测: nested Hero type disagrees with native static proof".into());
            }
        }
        let tree = Tree::import(&document, &projection)?;
        if actor.document != "battle-heroes" {
            return Err("无法预测: live Hero mirror source document differs".into());
        }
        let source = battle.at(&actor.path)?;
        let live = source.children()?;
        let saved = tree.root.children()?;
        for node in live {
            if !saved.iter().any(|n| same_values(n, node)) {
                return Err(format!(
                    "无法预测: imported Roster/Hero mirror differs at {}:{}",
                    actor.key.guid, node.name
                ));
            }
        }
        let extra = saved
            .iter()
            .filter(|n| !live.iter().any(|l| l.name == n.name))
            .map(|n| n.name.as_str())
            .collect::<BTreeSet<_>>();
        let expected = BTreeSet::from([
            "roster.status",
            "roster.before_on_start_town_visit_status",
            "roster.missing_duration",
            "roster.story_variation",
            "roster.missing_from",
            "roster.building_name",
            "roster.timestamp",
        ]);
        if extra != expected {
            return Err("无法预测: unknown Roster-only Hero mirror fields".into());
        }
        out.push(Mirror {
            hero_guid: actor.key.guid,
            target_document: roster.name.clone(),
            target_path: path,
            source_document: actor.document.clone(),
            source_path: actor.path.clone(),
            tree,
            initial_source: source.clone(),
        });
    }
    Ok(out)
}
