//! Read-only qualification components, not an execution or search interface.
//! Unknown gates remain unknown. A partial matrix is never a complete set.
use crate::battle_state::{ActorKey, Side};
use dd_data::combat::Skill;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Original Hero 5b8fb0 filters equipped skills before button enumeration.
/// Mode zero skips the filter; an empty native valid-mode set accepts any mode.
pub(crate) fn mode_selects_skill(mode:u32,valid_modes:&[String])->bool {
    mode==0 || valid_modes.is_empty() || valid_modes.iter().any(|id|dd_data::dson013::hash(id)==mode)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Verdict {
    Allowed,
    Denied,
    Unavailable(String),
}
impl Verdict {
    pub fn observed(value: bool) -> Self {
        if value { Self::Allowed } else { Self::Denied }
    }
    pub fn unknown(reason: &str) -> Self {
        Self::Unavailable(format!("无法预测: {reason}"))
    }
    pub fn known(&self) -> Option<bool> {
        match self {
            Self::Allowed => Some(true),
            Self::Denied => Some(false),
            _ => None,
        }
    }
    fn and(self, other: Self) -> Self {
        match (&self, &other) {
            (Self::Denied, _) | (_, Self::Denied) => Self::Denied,
            (Self::Allowed, _) => other,
            _ => self,
        }
    }
    fn or(self, other: Self) -> Self {
        match (&self, &other) {
            (Self::Allowed, _) | (_, Self::Allowed) => Self::Allowed,
            (Self::Denied, _) => other,
            _ => self,
        }
    }
    fn not(self) -> Self {
        match self {
            Self::Allowed => Self::Denied,
            Self::Denied => Self::Allowed,
            _ => self,
        }
    }
}

/// Prestate facts, not native qualification outcomes. Import must prove each
/// value; unavailable cache/class inputs are not filled with false or zero.
#[derive(Debug, Clone)]
pub struct ActorFacts {
    pub key: ActorKey,
    pub formation_mask: u32,
    pub controlled: Verdict,
    pub immobilized: Verdict,
    pub stealthed: Verdict,
    pub ignores_stealth: Verdict,
    pub attacks_any_launch_rank: Verdict,
    pub attacks_any_target_rank: Verdict,
    /// Native virtual+38; Hero26b460 is always true, including Death's Door.
    pub valid_friendly_target: Verdict,
    /// The class's per-mode target gate; absent runtime/class evidence is unknown.
    pub target_mode_allowed: Verdict,
    pub is_corpse: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rule {
    pub skill: String,
    pub source_sha256: String,
    pub launch_mask: Option<u32>,
    pub target_mask: u32,
    pub non_attack: bool,
    pub self_only: bool,
    pub self_target_valid: bool,
    pub random: bool,
    pub group: bool,
    pub ignore_stealth: bool,
    pub movement: Option<(u32, u32)>, // backward, forward, as native35c/360
    pub requires_burning: bool,
    pub per_turn_limit: Option<u32>,
    pub per_battle_limit: Option<u32>,
    pub required_hp_range_bits: Option<[u32; 2]>,
    pub valid_modes: Vec<String>,
}
fn mask(ranks: &[u8]) -> Result<u32, String> {
    let mut out = 0;
    for rank in ranks {
        if !(1..=4).contains(rank) {
            return Err("无法预测: qualification rank outside1..4".into());
        }
        out |= 1u32 << (rank - 1);
    }
    Ok(out)
}
impl Rule {
    pub fn hero_skill(skill: &Skill, source_sha256: &str) -> Result<Self, String> {
        if source_sha256.len() != 64 || !source_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("无法预测: qualification source hash missing/invalid".into());
        }
        Ok(Self {
            skill: skill.id.clone(),
            source_sha256: source_sha256.into(),
            launch_mask: Some(mask(&skill.launch)?),
            target_mask: mask(&skill.target.ranks)?,
            non_attack: skill.target.friendly,
            self_only: skill.target.ranks.is_empty(),
            self_target_valid: skill.tactical.self_target_valid,
            random: skill.target.random,
            group: skill.target.multi,
            ignore_stealth: skill.ignore_stealth,
            movement: None,
            requires_burning: skill.tactical.requires_burning,
            per_turn_limit: skill.tactical.per_turn_limit,
            per_battle_limit: skill.per_battle_limit,
            required_hp_range_bits: skill
                .tactical
                .hp_range
                .map(|p| [(p[0] as f32).to_bits(), (p[1] as f32).to_bits()]),
            valid_modes: skill.tactical.valid_modes.clone(),
        })
    }
    pub fn hero_movement(backward: u32, forward: u32, source_sha256: &str) -> Result<Self, String> {
        if source_sha256.len() != 64 || !source_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("无法预测: qualification source hash missing/invalid".into());
        }
        Ok(Self {
            skill: "move".into(),
            source_sha256: source_sha256.into(),
            launch_mask: None,
            target_mask: 0,
            non_attack: true,
            self_only: false,
            // Original4718c9..4718d1, plus all four90620 native prefixes.
            self_target_valid: false,
            random: false,
            group: false,
            ignore_stealth: false,
            movement: Some((backward, forward)),
            requires_burning: false,
            per_turn_limit: None,
            per_battle_limit: None,
            required_hp_range_bits: None,
            valid_modes: vec![],
        })
    }
}

/// All twelve original Actor+fb0 status slots and Actor+fe0 reason slots.
/// A missing cache is different from a captured cache containing zeroes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusCache {
    pub value_bits: [u32; 12],
    pub reasons: [u32; 12],
}
/// Original473065..47315c: each listed status key must be absent. Lookup uses
/// the performer's mode and signed target keys; stored values are never read.
pub fn target_status_requirement(
    mode: Option<u32>,
    complete_table: Option<&BTreeMap<u32, Vec<u32>>>,
    target_keys: Option<&BTreeSet<i32>>,
) -> Verdict {
    let Some(mode) = mode else {
        return Verdict::unknown("performer target-status mode absent");
    };
    let Some(table) = complete_table else {
        return Verdict::unknown("complete target-status table absent");
    };
    let Some(required) = table.get(&mode).filter(|v| !v.is_empty()) else {
        return Verdict::Allowed;
    };
    let Some(keys) = target_keys else {
        return Verdict::unknown("complete target status keys absent");
    };
    Verdict::observed(required.iter().all(|n| !keys.contains(&(*n as i32))))
}
/// Original472cf1..472d34: both signs of zero skip this gate, NaN enters
/// it, and a strictly positive signed Effect+158 denies the target.
pub fn has_any_extra_requirement(
    override_flag: Option<bool>,
    target_bits: Option<u32>,
    base_effects: Option<&[i32]>,
) -> Verdict {
    if override_flag == Some(false)
        || target_bits.is_some_and(|b| f32::from_bits(b) == 0.0)
        || base_effects.is_some_and(|values| values.iter().all(|v| *v <= 0))
    {
        return Verdict::Allowed;
    }
    if override_flag == Some(true)
        && target_bits.is_some_and(|b| f32::from_bits(b) != 0.0)
        && base_effects.is_some_and(|values| values.iter().any(|v| *v > 0))
    {
        return Verdict::Denied;
    }
    Verdict::unknown("HasAnyTarget override/stat/base effects incomplete")
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocking {
    pub blocked: Verdict,
    /// None means no native write to the caller's reason output. A positive
    /// blocking slot can write0, then continue looking for a nonzero reason.
    pub reason: Option<u32>,
}
/// Original467080. Tables are complete compiled input maps, never native
/// qualification outcomes. An absent key in a present complete map has mask0.
pub fn skill_blocking(
    mode: Option<u32>,
    masks: Option<&BTreeMap<u32, u32>>,
    cache: Option<&StatusCache>,
) -> Blocking {
    let unknown = |why| Blocking {
        blocked: Verdict::unknown(why),
        reason: None,
    };
    let Some(mode) = mode else {
        return unknown("blocking mode not imported");
    };
    let Some(masks) = masks else {
        return unknown("complete skill blocking table not imported");
    };
    let mask = masks.get(&mode).copied().unwrap_or(0);
    if mask & 0xfff == 0 {
        return Blocking {
            blocked: Verdict::Denied,
            reason: None,
        };
    }
    let Some(cache) = cache else {
        return unknown("blocking status cache not imported");
    };
    let mut result = Blocking {
        blocked: Verdict::Denied,
        reason: None,
    };
    for i in 0..12 {
        if mask & (1 << i) != 0 && f32::from_bits(cache.value_bits[i]) > 0.0 {
            result.blocked = Verdict::Allowed;
            result.reason = Some(cache.reasons[i]);
            if cache.reasons[i] != 0 {
                break;
            }
        }
    }
    result
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RankOverrides {
    pub launch: Verdict,
    pub target: Verdict,
}
impl RankOverrides {
    pub(crate) fn observe_id(&mut self, id: &str) {
        if id.starts_with("ATTACKS_ANY_LAUNCH_RANK") {
            self.launch = Verdict::Allowed;
        }
        if id.starts_with("ATTACKS_ANY_TARGET_RANK") {
            self.target = Verdict::Allowed;
        }
    }

    /// Original466700/4667c0 scans every native BuffGroup ID, with no amount,
    /// duration or active-state filter. Saved Buffs alone may be incomplete.
    pub fn from_complete_buff_ids(ids: Option<&[String]>) -> Self {
        match ids {
            Some(ids) => {
                let mut result = Self { launch: Verdict::Denied, target: Verdict::Denied };
                for id in ids {
                    result.observe_id(id);
                }
                result
            }
            None => Self {
                launch: Verdict::unknown("complete native Buff IDs not imported"),
                target: Verdict::unknown("complete native Buff IDs not imported"),
            },
        }
    }
}

struct HeroRules {
    skills: BTreeMap<(String, i32), Result<Arc<Rule>, String>>,
    movement: Result<Arc<Rule>, String>,
}
pub struct Library {
    source_generation: String,
    heroes: BTreeMap<String, Result<HeroRules, String>>,
    modes: BTreeMap<(Side, String), Result<BTreeSet<u32>, String>>,
}
/// One shared immutable table per frozen game generation. Per-class/skill
/// parse failures are retained and reported when that rule is requested.
pub fn prepare(game: &dd_data::combat::GameData) -> Result<Arc<Library>, String> {
    let source = game
        .overlay
        .frozen004
        .as_ref()
        .ok_or("无法预测: qualification requires frozen source data")?;
    game.overlay.cached("shadow004:legal_rules", &[], || {
        let mut heroes = BTreeMap::new();
        let mut modes = BTreeMap::new();
        let mode_ids = |doc: &dd_data::darkest::Document| -> Result<BTreeSet<u32>, String> {
            doc.records_keyed("mode")
                .map(|r| dd_data::combat::text(r, "id").map(dd_data::dson013::hash))
                .collect()
        };
        for class in game.hero_ids() {
            modes.insert(
                (Side::Heroes, class.clone()),
                game.hero_document(class).and_then(&mode_ids),
            );
            let rules = (|| -> Result<HeroRules, String> {
                let names = game.hero_skill_ids(class)?;
                let mut skills = BTreeMap::new();
                for name in &names {
                    for level in 0..5 {
                        let parsed = game
                            .hero(class, 0, level, &[name.as_str()])
                            .and_then(|hero| Rule::hero_skill(&hero.skills[0], &source.sha256))
                            .map(Arc::new);
                        skills.insert((name.clone(), level), parsed);
                    }
                }
                let movement = names
                    .first()
                    .ok_or_else(|| "无法预测: class has no source skill".into())
                    .and_then(|name| {
                        let hero = game.hero(class, 0, 0, &[name.as_str()])?;
                        Rule::hero_movement(
                            hero.move_back as u32,
                            hero.move_forward as u32,
                            &source.sha256,
                        )
                        .map(Arc::new)
                    });
                Ok(HeroRules { skills, movement })
            })();
            heroes.insert(class.clone(), rules);
        }
        for class in game.monster_ids() {
            modes.insert(
                (Side::Monsters, class.clone()),
                game.monster_document_ref(class).and_then(mode_ids),
            );
        }
        Ok(Library {
            source_generation: source.sha256.clone(),
            heroes,
            modes,
        })
    })
}

/// Actual imported memory-state entry. It verifies the decision actor and
/// source generation, uses shared rules, and never decodes DSON or reads files.
pub fn for_state(
    state: &crate::battle_state::BattleState,
    game: &dd_data::combat::GameData,
) -> Result<QualificationMatrix, String> {
    let _execution = dd_data::execution004::enter();
    if state.context.game_mode.eq_ignore_ascii_case("arena_mp") {
        return Err("无法预测: arena/online qualification is forbidden; single-player only".into());
    }
    let generation = state
        .game_sources
        .as_ref()
        .ok_or("无法预测: qualification state has no source generation")?;
    if !game.overlay.prepared_valid004()
        || game
            .overlay
            .frozen004
            .as_ref()
            .is_none_or(|s| !Arc::ptr_eq(s, generation))
    {
        return Err("无法预测: qualification state/source generation differs".into());
    }
    let current = state.current_actor()?;
    if state.context.phase != 29 || current.key.side != Side::Heroes {
        return Err("无法预测: qualification is not at a Hero decision".into());
    }
    let library = prepare(game)?;
    if library.source_generation != generation.sha256 {
        return Err("无法预测: qualification rule generation differs".into());
    }
    let resolver = crate::combat_stats::Resolver::new(game)?;
    let native = state
        .qualification
        .as_ref()
        .map(|b| b.at_state(state))
        .transpose()?;
    let mut actors = vec![];
    for actor in state.actors.iter() {
        let property = |name: &str| -> Result<u32, String> {
            match state
                .properties
                .value(&actor.document, &format!("{}/{name}", actor.actor_path))?
            {
                crate::native_schema::Value::Uint32(v) => Ok(*v),
                _ => Err(format!("无法预测: qualification actor field type {name}")),
            }
        };
        let mode = property("current_mode_id")?;
        let modes = library
            .modes
            .get(&(actor.key.side, actor.class.clone()))
            .ok_or("无法预测: qualification mode source absent")?
            .as_ref()
            .map_err(Clone::clone)?;
        let matching = modes.contains(&mode);
        let facts = native.and_then(|n| n.heroes.get(&actor.key));
        let class = native
            .and_then(|n| n.target_classes.as_ref())
            .and_then(|c| c.get(&actor.key));
        let overrides = facts.map(|h| h.rank_overrides());
        actors.push(ActorFacts {
            key: actor.key,
            formation_mask: actor.formation_mask,
            controlled: Verdict::observed(
                property("controlling_actor_guid")? != 0 && property("controlling_duration")? > 0,
            ),
            immobilized: facts.map_or_else(
                || Verdict::unknown("immobilization cache absent"),
                |h| Verdict::observed(h.immobilized),
            ),
            stealthed: Verdict::observed(resolver.status(state, actor, "stealthed")?),
            ignores_stealth: if let Some(h) = facts {
                h.ignores_stealth()
            } else {
                Verdict::observed(resolver.has_ignore_stealth_buff(state, actor)?)
            },
            attacks_any_launch_rank: overrides.as_ref().map_or_else(
                || Verdict::unknown("launch override Buff IDs absent"),
                |o| o.launch.clone(),
            ),
            attacks_any_target_rank: overrides.as_ref().map_or_else(
                || Verdict::unknown("target override Buff IDs absent"),
                |o| o.target.clone(),
            ),
            valid_friendly_target: if let Some(class) = class {
                class.friendly()
            } else if actor.key.side == Side::Heroes {
                Verdict::Allowed
            } else {
                Verdict::unknown("Monster class friendly-target flag absent")
            },
            target_mode_allowed: if let Some(class) = class {
                class.mode(mode)
            } else if matching {
                Verdict::unknown("named mode target flag not imported")
            } else {
                Verdict::Allowed
            },
            is_corpse: class.map_or_else(|| actor.is_corpse(), |c| c.is_corpse()),
        });
    }
    let performer = actors
        .iter()
        .find(|a| a.key == current.key)
        .ok_or("无法预测: qualification performer absent")?;
    let hero = current
        .hero
        .as_ref()
        .ok_or("无法预测: qualification lacks Hero training")?;
    let rules = library
        .heroes
        .get(&current.class)
        .ok_or("无法预测: qualification class missing")?
        .as_ref()
        .map_err(Clone::clone)?;
    let mut result = matrix(performer, &actors, &[]);
    let gates_for = |rule: &Rule| -> Result<Gates, String> {
        let mut gates = Gates::source_limits(rule);
        if let Some(input) = native {
            let hero = input
                .heroes
                .get(&current.key)
                .ok_or("无法预测: qualification performer facts absent")?;
            let skill = hero
                .skills
                .get(&rule.skill)
                .ok_or("无法预测: qualification performer skill facts absent")?;
            skill.check_rule(rule)?;
            let native_word = |at| u32::from_le_bytes(skill.raw[at..at + 4].try_into().unwrap());
            let limits = crate::usage_limits::single_player(
                Some(native_word(0x94)),
                Some(native_word(0x98)),
                Some(native_word(0x4c)),
                Some(state.context.round),
                Some(state.context.cursor),
                Some(&input.skill_use_raw),
                Some(&hero.battle_uses),
            )?;
            gates.turn_uses_available = limits.turn.available;
            gates.battle_uses_available = limits.battle.available;
            let hp_bits = match state.properties.value(
                &current.document,
                &format!("{}/current_hp", current.actor_path),
            )? {
                crate::native_schema::Value::Float32 { bits, .. } => *bits,
                _ => return Err("无法预测: performer HP field type".into()),
            };
            gates.hp_requirement_met = crate::hp_gate::requirement(
                Some(skill.raw[0x431] != 0),
                Some(hp_bits),
                hero.maximum_hp_stat.as_ref(),
                rule.required_hp_range_bits,
            );
            gates.blocked = skill_blocking(
                Some(hero.mode),
                Some(&skill.blocking_masks),
                Some(&hero.status),
            )
            .blocked;
            for actor in &actors {
                gates.has_any_extra_gate.insert(
                    actor.key,
                    has_any_extra_requirement(
                        Some(hero.override_raw != 0),
                        input
                            .target_any_bits
                            .as_ref()
                            .and_then(|values| values.get(&actor.key))
                            .copied(),
                        skill.base_effects_158.as_deref(),
                    ),
                );
                gates.friendly_status_requirements.insert(
                    actor.key,
                    target_status_requirement(
                        Some(hero.mode),
                        Some(&skill.target_requirements),
                        input
                            .targets
                            .as_ref()
                            .and_then(|targets| targets.get(&actor.key)),
                    ),
                );
            }
        }
        Ok(gates)
    };
    let qualify_current = |rule: &Rule| -> Result<SkillQualification, String> {
        let gates = gates_for(rule)?;
        if rule.launch_mask.is_none()
            && let Some(input) = native
        {
            let raw = &input.heroes[&current.key].skills[&rule.skill].raw;
            let mask = u32::from_le_bytes(raw[0x3a4..0x3a8].try_into().unwrap());
            if mask & !15 != 0 {
                return Err("无法预测: compiled launch mask outside aligned ranks".into());
            }
            let mut compiled = rule.clone();
            compiled.launch_mask = Some(mask);
            return Ok(qualify(&compiled, performer, &actors, &gates));
        }
        Ok(qualify(rule, performer, &actors, &gates))
    };
    let current_mode=match state.properties.value(&current.document,&format!("{}/current_mode_id",current.actor_path))? {
        crate::native_schema::Value::Uint32(mode)=>*mode,
        _=>return Err("无法预测: qualification current mode encoding".into()),
    };
    for selected in &hero.skills {
        let rule = rules
            .skills
            .get(&(selected.id.clone(), selected.trained_rank))
            .ok_or("无法预测: qualification skill/rank absent")?
            .as_ref()
            .map_err(Clone::clone)?;
        if !mode_selects_skill(current_mode,&rule.valid_modes){continue;}
        result.skills.push(qualify_current(rule)?);
    }
    let movement = rules.movement.as_ref().map_err(Clone::clone)?;
    result.skills.push(qualify_current(movement)?);
    result
        .unavailable
        .retain(|s| !s.contains("full-state decision performer/phase"));
    if let Some(ui) = native.and_then(|input| input.ui.as_ref()) {
        result.ui_conditions = Some(ui.evaluate()?);
        result
            .unavailable
            .retain(|s| !s.contains("pass callback qualification not yet imported"));
        result.unavailable.push(
            "无法预测: pass callback execution and complete operation vectors not certified".into(),
        );
        if let Some(pass) = native.and_then(|input| input.pass_dispatch.as_ref()) {
            result.pass_qualification = Some(pass.qualify(ui)?);
            result.unavailable.retain(|s| !s.contains("pass callback execution and"));
            result.unavailable.push(
                "无法预测: pass action execution and complete operation vectors not certified".into(),
            );
        }
    }
    Ok(result)
}
/// Additional native gates omitted by the old003 capture. They are separate
/// from geometry, so a rank-compatible target does not imply an accepted click.
#[derive(Debug, Clone)]
pub struct Gates {
    pub blocked: Verdict,
    pub turn_uses_available: Verdict,
    pub battle_uses_available: Verdict,
    pub hp_requirement_met: Verdict,
    pub friendly_status_requirements: BTreeMap<ActorKey, Verdict>,
    pub burning_requirement: BTreeMap<ActorKey, Verdict>,
    pub has_any_extra_gate: BTreeMap<ActorKey, Verdict>,
}
impl Gates {
    pub fn unavailable() -> Self {
        Self {
            blocked: Verdict::unknown("skill blocking mask/status cache not imported"),
            turn_uses_available: Verdict::unknown("per-turn use qualification not imported"),
            battle_uses_available: Verdict::unknown("per-battle use qualification not imported"),
            hp_requirement_met: Verdict::unknown("performer HP qualification not imported"),
            friendly_status_requirements: BTreeMap::new(),
            burning_requirement: BTreeMap::new(),
            has_any_extra_gate: BTreeMap::new(),
        }
    }
    pub fn source_limits(rule: &Rule) -> Self {
        let mut out = Self::unavailable();
        if rule.per_turn_limit.is_none() {
            out.turn_uses_available = Verdict::Allowed;
        }
        if rule.per_battle_limit.is_none() {
            out.battle_uses_available = Verdict::Allowed;
        }
        if rule.required_hp_range_bits.is_none() {
            out.hp_requirement_met = Verdict::Allowed;
        }
        out
    }
    fn usable(&self) -> Verdict {
        self.blocked
            .clone()
            .not()
            .and(self.turn_uses_available.clone())
            .and(self.battle_uses_available.clone())
            .and(self.hp_requirement_met.clone())
    }
}
fn same_effective_party(a: &ActorFacts, b: &ActorFacts) -> Verdict {
    match (a.controlled.known(), b.controlled.known()) {
        (Some(x), Some(y)) => Verdict::observed((a.key.side == b.key.side) == (x == y)),
        _ => Verdict::unknown("controlled actor allegiance missing"),
    }
}
/// Original472db0. Launch ranks and the chosen party are NOT part of this
/// predicate; hostile skills can return true for a friendly unit or a corpse.
pub fn target_predicate(rule: &Rule, a: &ActorFacts, b: &ActorFacts, gates: &Gates) -> Verdict {
    if a.formation_mask == 0
        || b.formation_mask == 0
        || (a.formation_mask | b.formation_mask) & !15 != 0
    {
        return Verdict::unknown("qualification formation mask invalid");
    }
    let self_gate = Verdict::observed(a.key != b.key || rule.self_target_valid);
    if rule.self_only {
        return self_gate.and(Verdict::observed(a.key == b.key));
    }
    let mut result = if let Some((backward, forward)) = rule.movement {
        if backward > 4 || forward > 4 {
            return Verdict::unknown("movement range outside aligned four-rank qualification");
        }
        let from = a.formation_mask.trailing_zeros();
        let to = b.formation_mask.trailing_zeros();
        let geometry =
            to != from && to <= from.saturating_add(backward) && to.saturating_add(forward) >= from;
        Verdict::observed(a.key != b.key && geometry)
            .and(same_effective_party(a, b))
            .and(a.immobilized.clone().not())
            .and(b.immobilized.clone().not())
    } else {
        let rank = Verdict::observed(rule.target_mask & b.formation_mask != 0);
        if !rule.non_attack && !rule.group && !b.is_corpse {
            rank.or(a.attacks_any_target_rank.clone())
        } else {
            rank
        }
    };
    if rule.non_attack {
        result = result
            .and(same_effective_party(a, b))
            .and(b.valid_friendly_target.clone())
            .and(Verdict::observed(!b.is_corpse || rule.movement.is_some()))
            .and(
                gates
                    .friendly_status_requirements
                    .get(&b.key)
                    .cloned()
                    .unwrap_or_else(|| {
                        Verdict::unknown("friendly target status requirements not imported")
                    }),
            );
    } else if !rule.group && !rule.ignore_stealth {
        result = result.and(b.stealthed.clone().not().or(a.ignores_stealth.clone()));
    }
    if rule.requires_burning {
        result = result.and(
            gates
                .burning_requirement
                .get(&b.key)
                .cloned()
                .unwrap_or_else(|| Verdict::unknown("target burning requirement not imported")),
        );
    }
    result.and(b.target_mode_allowed.clone()).and(self_gate)
}

#[derive(Debug, Clone, Serialize)]
pub struct TargetQualification {
    pub target: ActorKey,
    pub raw_predicate: Verdict,
    pub side_matches: bool,
    pub selectable: Verdict,
}
#[derive(Debug, Clone, Serialize)]
pub struct SkillQualification {
    pub skill: String,
    pub native_any: Verdict,
    #[serde(skip)]
    pub(crate) action_gate: Verdict,
    pub usable: Verdict,
    pub targets: Vec<TargetQualification>,
}
pub fn qualify(
    rule: &Rule,
    a: &ActorFacts,
    targets: &[ActorFacts],
    gates: &Gates,
) -> SkillQualification {
    let party = if rule.non_attack {
        a.key.side
    } else {
        match a.key.side {
            Side::Heroes => Side::Monsters,
            Side::Monsters => Side::Heroes,
        }
    };
    let launch = rule
        .launch_mask
        .map(|m| Verdict::observed(m & a.formation_mask != 0))
        .unwrap_or_else(|| Verdict::unknown("launch mask unavailable"))
        .or(a.attacks_any_launch_rank.clone());
    let raw = targets
        .iter()
        .map(|b| target_predicate(rule, a, b, gates))
        .collect::<Vec<_>>();
    let mut any = Verdict::Denied;
    for (b, result) in targets.iter().zip(&raw) {
        if b.key.side != party {
            continue;
        }
        let stealth = if !rule.non_attack && rule.group && !rule.ignore_stealth {
            b.stealthed.clone().not().or(a.ignores_stealth.clone())
        } else {
            Verdict::Allowed
        };
        any = any.or(result.clone().and(stealth).and(
            gates
                .has_any_extra_gate
                .get(&b.key)
                .cloned()
                .unwrap_or_else(|| {
                    Verdict::unknown("HasAnyTarget additional qualification not imported")
                }),
        ));
    }
    let native_any = launch.and(any);
    let action_gate = gates.usable();
    let usable = action_gate.clone().and(native_any.clone());
    SkillQualification {
        skill: rule.skill.clone(),
        native_any,
        action_gate,
        usable: usable.clone(),
        targets: targets
            .iter()
            .zip(raw)
            .map(|(b, result)| {
                let side_matches = b.key.side == party;
                TargetQualification {
                    target: b.key,
                    raw_predicate: result.clone(),
                    side_matches,
                    selectable: usable
                        .clone()
                        .and(Verdict::observed(side_matches))
                        .and(result),
                }
            })
            .collect(),
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct QualificationMatrix {
    pub complete_legal_action_set: bool,
    pub skills: Vec<SkillQualification>,
    pub unavailable: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_conditions: Option<crate::ui_qualification::Evaluation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pass_qualification: Option<crate::pass_dispatch::Qualification>,
}
pub fn matrix(
    a: &ActorFacts,
    targets: &[ActorFacts],
    rules: &[(Rule, Gates)],
) -> QualificationMatrix {
    QualificationMatrix {
        complete_legal_action_set: false,
        ui_conditions: None,
        pass_qualification: None,
        skills: rules
            .iter()
            .map(|(r, g)| qualify(r, a, targets, g))
            .collect(),
        unavailable: vec![
            "无法预测: full-state decision performer/phase validation not connected".into(),
            "无法预测: pass callback qualification not yet imported".into(),
            "无法预测: supply/target qualification not yet imported".into(),
            "无法预测: complete group/random target-vector construction not yet certified".into(),
        ],
    }
}
