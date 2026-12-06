"""Load display-only combat names from the local single-player installation."""

import json
import re
from pathlib import Path
from xml.etree import ElementTree


SINGLE_PLAYER_DLC = (
    "445700_musketeer",
    "580100_crimson_court",
    "702540_shieldbreaker",
    "735730_color_of_madness",
    "4964110_fires_edge",
)
PREFIXES = {
    "heroSkills": "combat_skill_name_",
    "monsterSkills": "str_monster_skill_",
    "heroes": "hero_class_name_",
    "monsters": "str_monstername_",
    "items": "str_inventory_title_",
}
CHINESE = re.compile(r"[\u3400-\u9fff]")
TOOLTIP_MARKUP = re.compile(r"\{[^{}]+\}")
DUELIST_TERMS = {
    "effect_tooltip_riposte", "effect_tooltip_set_actor_mode_format",
    "actor_mode_name_stance_aggressive", "actor_mode_name_stance_defensive",
    "str_stat_crit", "str_stat_defense", "str_stat_accuracy", "str_stat_speed",
    "str_stat_protection", "str_stat_damage", "buff_tooltip_attacks_any_launch_rank",
    "buff_tooltip_attacks_any_target_rank", "buff_tooltip_duelist_blade_oil_next_riposte",
}

# The Chinese wiki's hero guide supplies these names for the Antiquarian.
# https://ico.bot.cd/%E8%8B%B1%E9%9B%84/
WIKI_HERO_SKILLS = {
    "antiquarian_kris_stab": "紧张突刺",
    "antiquarian_festering_vapours": "腐臭雾气",
    "antiquarian_flashpowder": "闪光粉",
    "antiquarian_invigorating_vapours": "振奋雾气",
    "antiquarian_fortifying_vapours": "强化雾气",
    "antiquarian_cower": "隐蔽！",
    "antiquarian_protect_me": "保护我！",
}


def string_tables(game_root):
    localization = game_root / "localization"
    for name in ("heroes", "miscellaneous"):
        yield localization / f"{name}.string_table.xml"
    yield localization / "PSN.string_table.xml"
    for dlc in SINGLE_PLAYER_DLC:
        package = game_root / "dlc" / dlc
        for directory in (package, *sorted((package / "features").glob("*"))):
            yield from sorted((directory / "localization").glob("*.string_table.xml"))


SKILL_ID = re.compile(r'^\s*combat_skill:.*?\.id\s+"([a-z0-9_]+)"', re.MULTILINE)


def hero_art(game_root):
    """Map each hero class to its art folder and its skills in icon order."""
    folders = [game_root / "heroes"]
    for dlc in SINGLE_PLAYER_DLC:
        package = game_root / "dlc" / dlc
        folders.append(package / "heroes")
        folders.extend(sorted((package / "features").glob("*/heroes")))
    art = {}
    for folder in folders:
        for info in sorted(folder.glob("*/*.info.darkest")):
            hero = info.parent.name
            if info.name != f"{hero}.info.darkest" or hero in art:
                continue
            try:
                text = info.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            skills = list(dict.fromkeys(SKILL_ID.findall(text)))
            if skills:
                art[hero] = {"dir": info.parent.relative_to(game_root).as_posix(), "skills": skills}
    return art


def item_art(game_root):
    """Index native inventory icons by item type and ID."""
    roots = [game_root]
    for dlc in SINGLE_PLAYER_DLC:
        package = game_root / "dlc" / dlc
        roots.extend((package, *sorted((package / "features").glob("*"))))
    art = {}
    for root in roots:
        for image in sorted((root / "panels/icons_equip").glob("*/inv_*+*.png")):
            kind = image.parent.name
            key = image.stem.removeprefix("inv_")
            if key.startswith(f"{kind}+"):
                art.setdefault(key, image.relative_to(game_root).as_posix())
    return art


def duelist_effect_names(terms):
    # These engine actions have no separate names. Use the original tooltip
    # where one exists and the original stat labels for the remaining effects.
    riposte = terms.get("effect_tooltip_riposte", "激活反击")
    stance = terms.get("effect_tooltip_set_actor_mode_format", "切换为模式：%s")
    dodge = terms.get("str_stat_defense", "闪避")
    crit = terms.get("str_stat_crit", "暴击率")
    accuracy = terms.get("str_stat_accuracy", "精准")
    damage = terms.get("str_stat_damage", "伤害")
    protection = terms.get("str_stat_protection", "防御值")
    speed = terms.get("str_stat_speed", "速度")
    effects = {
        "duelist_riposte": riposte,
        "duelist champion mantle activate riposte": riposte,
        "duelist combat start riposte": riposte,
        "switch_mode_stance_aggressive_self": stance.replace("%s", terms.get("actor_mode_name_stance_aggressive", "攻击")),
        "switch_mode_stance_defensive_self": stance.replace("%s", terms.get("actor_mode_name_stance_defensive", "防御")),
        "duelist_defensive_buff": f"{dodge}提高",
        "duelist_aggressive_buff": f"{crit}提高",
        "duelist touche buff": f"下次成功{dodge}前：{dodge}提高",
        "duelist feint buff": f"反击{damage}提高",
        "duelist feint debuff": f"{accuracy}和{protection}降低",
        "duelist disengage buff": f"{accuracy}、{speed}和{dodge}提高",
        "duelist disengage any position": "、".join((
            terms.get("buff_tooltip_attacks_any_launch_rank", "可在任意位置使用攻击技能"),
            terms.get("buff_tooltip_attacks_any_target_rank", "攻击可选取任意位置为目标"),
        )),
        "on_crit_duelist_def": f"暴击后{dodge}提高",
        "duelist attack friendly dodge debuff": f"{dodge}降低",
        "duelist fleche self debuff": f"{dodge}降低",
        "duelist kill bonus action": "击杀后获得一次额外行动",
        "duelist coup crit vs stunned": f"对眩晕目标：{crit}提高",
        "duelist combat start debuff": f"反击{damage}降低",
        "duelist blade oil on kill": terms.get("buff_tooltip_duelist_blade_oil_next_riposte", "下一次反击：+100%暴击率"),
        "duelist razor hilt on riposte hit": "流血",
        "duelist razor hilt on riposte crits received": "被暴击几率提高",
    }
    return effects


def trinket_roots(game_root):
    roots = [game_root]
    for package in SINGLE_PLAYER_DLC:
        root = game_root / "dlc" / package
        roots.extend((root, *sorted((root / "features").glob("*"))))
    return roots


def trinket_index(roots, terms):
    buffs, items, sets, actions = {}, {}, {}, {}
    for root in roots:
        for path in sorted((root / "effects").glob("*.effects.darkest")):
            if not path.resolve().is_relative_to(root.resolve()):
                continue
            for line in path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
                if not line.lstrip().startswith("effect:"):
                    continue
                fields = {key: quoted or bare for key, quoted, bare in re.findall(
                    r'\.(\w+)\s+(?:"([^"]*)"|([^\s]+))', line)}
                if "name" in fields:
                    actions[fields["name"]] = fields
    for root in roots:
        for folder, pattern, key, dest in (
            ("shared/buffs", "*.buffs.json", "buffs", buffs),
            ("trinkets", "*.entries.trinkets.json", "entries", items),
            ("trinkets", "*.sets.trinkets.json", "sets", sets),
        ):
            for path in sorted((root / folder).glob(pattern)):
                if not path.resolve().is_relative_to(root.resolve()):
                    continue
                try:
                    data = json.loads(path.read_text(encoding="utf-8-sig"))
                except (OSError, ValueError):
                    continue
                for row in data.get(key, []):
                    if isinstance(row, dict) and isinstance(row.get("id"), str):
                        dest[row["id"]] = row

    def effect(key):
        buff = buffs.get(key, {})
        stat, sub = buff.get("stat_type", ""), buff.get("stat_sub_type", "")
        template = terms.get("buff_stat_tooltip_" + stat + "_" + sub) or terms.get("buff_stat_tooltip_" + stat)
        if not template:
            return terms.get("buff_tooltip_" + key, key)
        amount = buff.get("amount", 0)
        scaled = "%%" in template or stat == "combat_stat_add" and sub in ("attack_rating", "defense_rating")
        value = round(amount * (100 if scaled else 1))
        description = template.replace("%+d", f"{value:+}").replace("%d", str(value)).replace("%%", "%")
        rule = buff.get("rule_type", "always")
        condition = terms.get("buff_rule_tooltip_" + rule + ("_false" if buff.get("is_false_rule") else ""))
        if rule == "always":
            return description
        data = buff.get("rule_data", {})
        if not condition:
            return f"{description}（{rule} {data.get('string') or data.get('float', '')}）"
        threshold = data.get("float", 0)
        if rule in ("in_rank", "target_in_rank"):
            threshold += 1
        if rule in ("hpabove", "hpbelow"):
            threshold *= 100
        return condition.replace("%s", description, 1).replace("%s", str(data.get("string", ""))).replace("%d", f"{threshold:g}").replace("%%", "%")

    result = {}
    for ident, row in items.items():
        effects = list(dict.fromkeys(effect(key) for key in row.get("buffs", [])))
        hooks = {"attack_skill": "攻击时", "was_hit": "被命中时", "kill_performer": "击杀时自身",
                 "kill_all_monsters": "击杀时全体敌人", "was_killed_all_heroes": "阵亡时全体英雄",
                 "riposte_crit": "反击暴击时", "riposte_kill": "反击击杀时"}
        for field, names in row.items():
            if not field.endswith("_additional_effects") or not isinstance(names, list):
                continue
            event = field.removesuffix("_additional_effects")
            for name in names:
                if not isinstance(name, str):
                    continue
                fields = actions.get(name, {})
                details = [label + " " + fields[key] for key, label in
                           (("heal", "治疗"), ("healstress", "压力恢复"), ("blight", "腐蚀"),
                            ("bleed", "流血"), ("chance", "基础概率")) if key in fields]
                if fields.get("buff_ids") in buffs:
                    details.append(effect(fields["buff_ids"]))
                text = name + ("（" + "、".join(details) + "）" if details else "")
                effects.append(hooks.get(event, event) + " · " + text)
        bonus = sets.get(row.get("set_id"), {}).get("buffs", [])
        effects.extend("套装 · " + line for line in dict.fromkeys(effect(key) for key in bonus))
        result[ident] = {"rarity": row.get("rarity"), "visual": row.get("visual_rarity"), "effects": effects, "heroes": row.get("hero_class_requirements", [])}
    return result


def combat_names(game_root, tooltip_terms=None):
    labels = {group: {} for group in PREFIXES}
    duelist_terms = {}
    if tooltip_terms is None:
        tooltip_terms = {}
    for path in string_tables(game_root):
        try:
            language = ElementTree.parse(path).getroot().find("language[@id='schinese']")
        except (OSError, ElementTree.ParseError):
            continue
        if language is None:
            continue
        for entry in language.iterfind("entry"):
            key, name = entry.get("id", ""), (entry.text or "").strip()
            if not CHINESE.search(name):
                continue
            if key.startswith(("buff_stat_tooltip_", "buff_rule_tooltip_", "buff_tooltip_")):
                tooltip_terms[key] = TOOLTIP_MARKUP.sub("", name)
            if key in DUELIST_TERMS:
                duelist_terms[key] = TOOLTIP_MARKUP.sub("", name)
            for group, prefix in PREFIXES.items():
                if key.startswith(prefix):
                    labels[group][key[len(prefix):]] = name
                    break

    labels["heroSkills"].update(WIKI_HERO_SKILLS)
    labels["heroSkills"].setdefault("duelist_riposte1", "反击")
    monster_skills = labels["monsterSkills"]
    # The Farmstead's two directions share the Courtyard skill Lurking Fear.
    # The Simplified Chinese Farmstead entries contain Italian text.
    for direction in ("left", "right"):
        monster_skills.setdefault(
            f"com_move_from_{direction}", monster_skills.get(f"move_from_{direction}", "蛰伏之惧")
        )
    # The Ancestor's hidden phase cleanup action has no displayed stock name.
    monster_skills.setdefault("kill_self", "阶段转换")
    labels["heroArt"] = hero_art(game_root)
    labels["itemArt"] = item_art(game_root)
    labels["trinkets"] = trinket_index(trinket_roots(game_root), tooltip_terms)
    labels["duelistEffects"] = duelist_effect_names(duelist_terms)
    return labels


def active_mod_roots(game, mods):
    """Return only active, locally installed content layers, low precedence first."""
    roots = []
    for name, source in reversed(mods):
        if not name or Path(name).name != name or name in (".", ".."):
            continue
        parent = (game.parent.parent / "workshop/content/262060" if source == "Steam" and name.isascii()
                  and name.isdecimal() else game / "mods").resolve()
        root = (parent / name).resolve()
        if root.parent == parent and root.is_dir():
            roots.append(root)
    return tuple(roots)


def mod_names(roots, game_root=None, stock_trinkets=None, tooltip_terms=None):
    labels = {key: {} for key in PREFIXES}
    labels["heroArt"] = {}
    terms = dict(tooltip_terms or {})
    for root in roots:
        fallback, chinese = {}, {}
        for path in sorted((root / "localization").glob("*.xml")):
            if not path.resolve().is_relative_to(root):
                continue
            try:
                doc = ElementTree.parse(path).getroot()
            except (OSError, ElementTree.ParseError):
                continue
            for lang in doc.iterfind("language"):
                table = chinese if lang.get("id") == "schinese" else fallback if lang.get("id") == "english" else None
                if table is None:
                    continue
                for entry in lang.iterfind("entry"):
                    key, value = entry.get("id", ""), (entry.text or "").strip()
                    if key and value:
                        table[key] = TOOLTIP_MARKUP.sub("", value)
        for key, value in (fallback | chinese).items():
            if key.startswith(("buff_stat_tooltip_", "buff_rule_tooltip_", "buff_tooltip_")):
                terms[key] = value
            for category, prefix in PREFIXES.items():
                if key.startswith(prefix):
                    labels[category][key[len(prefix):]] = value
                    break
        labels["heroArt"].update(hero_art(root))
    if roots and game_root is not None:
        updated = trinket_index([*trinket_roots(game_root), *roots], terms)
        labels["trinkets"] = {k: v for k, v in updated.items() if (stock_trinkets or {}).get(k) != v}
    return {key: table for key, table in labels.items() if table}
