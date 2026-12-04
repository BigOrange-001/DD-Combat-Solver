//! Native hero identity and upgrade ledger. The Battle/Hero writer stores
//! selected skill names with literal zero placeholders, not trained ranks.
//! Upgrade rank lookup follows original 5b7970 -> 57f9a0: first missing purchase
//! terminates the contiguous code scan; an absent code 0 means unlearned.
use crate::native_dson::Document;
use dd_data::combat::GameData;
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Serialize)]
pub struct Identity {
    pub guid: u32,
    pub class: String,
    pub name: String,
}
pub fn roster_identities(doc: &Document) -> Result<Vec<Identity>, String> {
    doc.children("/base_root/heroes")?
        .iter()
        .map(|field| {
            let guid = field.name.parse::<u32>().map_err(|e| e.to_string())?;
            let hero = doc.embedded(&format!("{}/hero_file_data/raw_data", field.path))?;
            Ok(Identity {
                guid,
                class: hero.string("/base_root/heroClass")?,
                name: hero.string("/base_root/actor/name")?,
            })
        })
        .collect()
}

pub(crate) fn roster_kill_offsets(doc: &Document) -> Result<std::collections::BTreeMap<u32, Option<usize>>, String> {
    let counter = "/base_root/enemies_killed";
    doc.children("/base_root/heroes")?.into_iter().map(|field| {
        let guid = field.name.parse::<u32>().map_err(|error| error.to_string())?;
        let offset = doc.embedded(&format!("{}/hero_file_data/raw_data", field.path)).ok()
            .and_then(|hero| {
                hero.u32(counter).ok()?;
                let field = hero.field(counter).ok()?;
                Some(field.offset.next_multiple_of(4))
            });
        Ok((guid, offset))
    }).collect()
}
#[derive(Debug, Clone)]
pub struct Upgrades {
    purchased: BTreeSet<(u32, u32, u8)>,
}
impl Upgrades {
    pub(crate) fn from_ledger(rows:Vec<(u32,u32,u8,bool)>)->Result<Self,String>{
        let mut seen=BTreeSet::new();let mut purchased=BTreeSet::new();
        for (guid,tree,code,bought) in rows {
            if !seen.insert((guid,tree,code)){return Err("无法预测: duplicate plaintext upgrade purchase".into())}
            if bought{purchased.insert((guid,tree,code));}
        }
        Ok(Self{purchased})
    }
    pub fn import(doc: &Document) -> Result<Self, String> {
        let mut seen = BTreeSet::new();
        let mut purchased = BTreeSet::new();
        for row in doc.children("/base_root/purchases")? {
            let prefix = &row.path;
            let expected = BTreeSet::from([
                "instance_number",
                "tree_id",
                "requirement_code",
                "is_purchased",
            ]);
            let children = doc.children(prefix)?;
            if children
                .iter()
                .map(|f| f.name.as_str())
                .collect::<BTreeSet<_>>()
                != expected
            {
                return Err(format!(
                    "无法预测: unknown upgrade record fields at {prefix}"
                ));
            }
            let guid = doc.u32(&format!("{prefix}/instance_number"))?;
            let tree = doc.u32(&format!("{prefix}/tree_id"))?;
            let code = doc.byte(&format!("{prefix}/requirement_code"))?;
            let flag = doc.byte(&format!("{prefix}/is_purchased"))?;
            if flag > 1 || !seen.insert((guid, tree, code)) {
                return Err("无法预测: duplicate/invalid native upgrade purchase".into());
            }
            if flag == 1 {
                purchased.insert((guid, tree, code));
            }
        }
        Ok(Self { purchased })
    }
    pub fn skill_rank(
        &self,
        guid: u32,
        class: &str,
        skill: &str,
        level_count: usize,
    ) -> Result<i32, String> {
        if level_count == 0 || level_count > 10 {
            return Err("无法预测: unsupported native skill rank count".into());
        }
        let tree = dd_data::dson013::hash(&format!("{class}.{skill}"));
        let mut rank = None;
        for level in 0..level_count {
            if !self.purchased.contains(&(guid, tree, b'0' + level as u8)) {
                break;
            }
            rank = Some(level as i32);
        }
        rank.ok_or_else(|| {
            format!(
                "无法预测: equipped skill {guid}/{class}/{skill} has no original purchased rank 0"
            )
        })
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct Skill {
    pub id: String,
    pub serialized_placeholder: i32,
    pub trained_rank: i32,
}
#[derive(Debug, Clone, Serialize)]
pub struct Hero {
    pub snapshot_index: usize,
    pub guid: u32,
    pub class: String,
    pub name: String,
    pub weapon_rank: i32,
    pub armour_rank: i32,
    pub skills: Vec<Skill>,
    pub definition: dd_data::combat::Blueprint,
    #[serde(skip_serializing)]
    pub native_riposte:Option<Box<dd_data::combat::Skill>>,
}
pub fn heroes(
    doc: &Document,
    roster: &[Identity],
    upgrades: &Upgrades,
    game: &GameData,
) -> Result<Vec<Hero>, String> {
    heroes_inner(doc, roster, upgrades, game, None, "/base_root/hero_snapshots", None)
}
/// New captures carry the actual Party GUID order, including heroes without
/// an initiative entry. Never recover their identity by sorting initiative.
pub fn heroes_for_party(
    doc: &Document,
    roster: &[Identity],
    upgrades: &Upgrades,
    game: &GameData,
    party: &[u32],
) -> Result<Vec<Hero>, String> {
    heroes_for_observed_party(doc, roster, upgrades, game, party, None)
}

pub(crate) fn heroes_for_observed_party(
    doc: &Document,
    roster: &[Identity],
    upgrades: &Upgrades,
    game: &GameData,
    party: &[u32],
    steam: Option<&crate::steam_qualification::Observation>,
) -> Result<Vec<Hero>, String> {
    if doc.children("/base_root/hero_snapshots")?.len() != party.len() {
        return Err("无法预测: Hero snapshot/explicit Party GUID count differs".into());
    }
    heroes_inner(doc, roster, upgrades, game, Some(party), "/base_root/hero_snapshots", steam)
}
pub(crate) fn detached_heroes_for_roster(
    doc: &Document,
    roster: &[Identity],
    upgrades: &Upgrades,
    game: &GameData,
    detached: &[u32],
) -> Result<Vec<Hero>, String> {
    let path = "/base_root/detached_hero_snapshots";
    if doc.children(path)?.len() != detached.len() {
        return Err("无法预测: detached snapshot/roster GUID count differs".into());
    }
    heroes_inner(doc, roster, upgrades, game, Some(detached), path, None)
}
fn heroes_inner(
    doc: &Document,
    roster: &[Identity],
    upgrades: &Upgrades,
    game: &GameData,
    party: Option<&[u32]>,
    path: &str,
    steam: Option<&crate::steam_qualification::Observation>,
) -> Result<Vec<Hero>, String> {
    let mut initiative = BTreeSet::new();
    for row in doc.children("/base_root/battle/initiative/heroes")? {
        initiative.insert(doc.u32(&format!("{}/roster_guid", row.path))?);
    }
    let mut assigned = BTreeSet::new();
    let mut output = vec![];
    for (index, field) in doc
        .children(path)?
        .into_iter()
        .enumerate()
    {
        if field.name != index.to_string() {
            return Err("无法预测: hero snapshot sequence differs".into());
        }
        let class = doc.string(&format!("{}/heroClass", field.path))?;
        let name = doc.string(&format!("{}/actor/name", field.path))?;
        let matched = roster
            .iter()
            .filter(|row| {
                party.map_or_else(
                    || initiative.contains(&row.guid),
                    |ids| ids[index] == row.guid,
                ) && row.class == class
                    && row.name == name
            })
            .collect::<Vec<_>>();
        if matched.len() != 1 || !assigned.insert(matched[0].guid) {
            return Err(format!(
                "无法预测: hero identity is absent/ambiguous for snapshot {index}"
            ));
        }
        let guid = matched[0].guid;
        let weapon_rank = doc.u32(&format!("{}/weapon_rank", field.path))? as i32;
        let armour_rank = doc.u32(&format!("{}/armour_rank", field.path))? as i32;
        if weapon_rank < 0 || armour_rank < 0 {
            return Err("无法预测: negative original equipment rank".into());
        }
        let mut skills = vec![];
        for skill in doc.children(&format!("{}/skills/selected_combat_skills", field.path))? {
            let placeholder = doc.u32(&skill.path)? as i32;
            if placeholder != 0 {
                return Err("无法预测: original selected skill placeholder is not zero".into());
            }
            let mut levels = BTreeSet::new();
            for row in game.hero_document(&class)?.records_keyed("combat_skill") {
                if dd_data::combat::text(row, "id")? == skill.name {
                    let level: i32 = dd_data::combat::text(row, "level")?
                        .parse()
                        .map_err(|e: std::num::ParseIntError| e.to_string())?;
                    levels.insert(level);
                }
            }
            if levels.iter().copied().ne(0..levels.len() as i32) {
                return Err("无法预测: non-contiguous original skill definitions".into());
            }
            let rank = upgrades.skill_rank(guid, &class, &skill.name, levels.len()).or_else(|error| {
                // A live Steam observation reads the equipped skill's rank
                // directly from the same Hero slot. Keep the saved bytes and
                // preserve the regular rank comparison when a purchase exists.
                steam.and_then(|observation| observation.equipped_rank(guid, &class, &skill.name))
                    .filter(|rank| levels.len() <= 10 && levels.contains(rank))
                    .ok_or(error)
            })?;
            skills.push(Skill {
                id: skill.name.clone(),
                serialized_placeholder: placeholder,
                trained_rank: rank,
            });
        }
        let selection = skills
            .iter()
            .map(|s| (s.id.as_str(), s.trained_rank))
            .collect::<Vec<_>>();
        let observed = steam.is_some_and(|observation| selection.iter().all(|(id, rank)|
            observation.equipped_rank(guid, &class, id) == Some(*rank)));
        let definition = if observed {
            game.hero_ranked_observed(&class, weapon_rank as usize, armour_rank as usize, &selection)?
        } else {
            game.hero_ranked(&class, weapon_rank as usize, armour_rank as usize, &selection)?
        };
        let native_riposte=game.native_hero_riposte(&class,&definition.stats)?.map(Box::new);
        output.push(Hero {
            snapshot_index: index,
            guid,
            class,
            name,
            weapon_rank,
            armour_rank,
            skills,
            definition,
            native_riposte,
        });
    }
    Ok(output)
}
