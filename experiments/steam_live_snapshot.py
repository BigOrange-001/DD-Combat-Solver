"""Capture runtime components of a Steam 28385 solo hero decision."""

import argparse
from collections import Counter
import ctypes as C
from ctypes import wintypes as W
import hashlib
import json
import math
from pathlib import Path
import struct
import sys

from bootstrap_preflight import running_darkest_images
from dev_process import K
from inspect_pe import PE
from storage_budget import batch
from steam_save_observer import STEAM_BUILDS, select_folder, steam_install

CALIBRATION_STEAM_BUILD = STEAM_BUILDS[0]
ENGINE_BUILD = 28385
IMAGE_SHA256 = "f9d914ca1d7d9ad3ff4f151a46e4853e532ce1f5f109f700b0c1381a3f7e0d12"
ROOT_RVA = 0x118E2C8
CAMPAIGN_RVA = 0x118E138
ALTERNATE_CAMPAIGN_RVA = 0x2A6D4BB
JOURNAL_RVA = 0x118E2D8
TRINKET_CATALOG_RVA = 0x2C3C570
RULES_RVA = 0x2ADD250
BUILD_RVA = 0x2A6E710
SYSTEM_RVA = 0x118E008
BUTTONS_RVA = 0x2C38C48
PASS_CALLBACK_VTABLE_RVA = 0xEC93F8
SELECT_SKILL_PHASE = 29
SELECT_TARGET_PHASE = 30
BATTLE_OFFSET = 0x4898
I2_SIZE = 374736
H1_SIZE = 205804
H2_SIZE = H1_SIZE + 24 + 1024 * 0x90
HISTORY_HERO_AT = 108
HISTORY_HERO_BYTES = 6428
BAG_STRIDE = 0x5A8
BAG_VECTOR_AT = 136
BAG_ROWS_AT = 4048
BUFF_STRIDE = 0x418
DOT_STRIDE = 40
SKILL_STRIDE = 0x510


class SoloMemory:
    def __init__(self, pid, exe, steam_build=CALIBRATION_STEAM_BUILD):
        image = PE(exe)
        if hashlib.sha256(image.data).hexdigest() != IMAGE_SHA256:
            raise ValueError("此 Steam 可执行文件的 SHA-256 与已核对版本不同。")
        self.image = image
        self.steam_build = steam_build
        self.pid = pid
        self.handle = K.OpenProcess(0x410, False, pid)
        if not self.handle:
            raise C.WinError(C.get_last_error())
        try:
            name = C.create_unicode_buffer(32768)
            length = W.DWORD(len(name))
            if not K.QueryFullProcessImageNameW(self.handle, 0, name, C.byref(length)):
                raise C.WinError(C.get_last_error())
            if Path(name.value) != exe:
                raise ValueError("进程与选定的 Steam 游戏不一致。")
            module = (W.HMODULE * 1)()
            required = W.DWORD()
            if not K.K32EnumProcessModules(self.handle, module, C.sizeof(module), C.byref(required)):
                raise C.WinError(C.get_last_error())
            if not module[0]:
                raise ValueError("游戏主模块尚未加载。")
            self.base = module[0]
            entry = image.offset(image.entry)
            if self.read(self.base + image.entry, 96) != image.data[entry:entry + 96]:
                raise ValueError("运行中的主模块与登记的可执行文件不同。")
            if self.unpack("<I", self.base + BUILD_RVA)[0] != ENGINE_BUILD:
                raise ValueError("进程内的引擎版本与采集布局不同。")
        except BaseException:
            self.close()
            raise

    def birth(self):
        times = [W.FILETIME() for _ in range(4)]
        if not K.GetProcessTimes(self.handle, *(C.byref(value) for value in times)):
            raise C.WinError(C.get_last_error())
        return (times[0].dwHighDateTime << 32) | times[0].dwLowDateTime

    def close(self):
        K.CloseHandle(self.handle)

    def read(self, address, size):
        if not size:
            return b""
        buffer = C.create_string_buffer(size)
        count = C.c_size_t()
        if not K.ReadProcessMemory(self.handle, address, buffer, size, C.byref(count)):
            raise C.WinError(C.get_last_error())
        if count.value != size:
            raise ValueError("游戏状态读取不完整。")
        return buffer.raw

    def unpack(self, fmt, address):
        return struct.unpack(fmt, self.read(address, struct.calcsize(fmt)))

    def vector(self, address, stride, limit):
        begin, end = self.unpack("<QQ", address)
        count, tail = divmod(end - begin, stride)
        if tail or not 0 <= count <= limit or (not begin and end):
            raise ValueError("游戏容器布局与版本登记不一致。")
        return begin, end, count, stride

    def actor(self, address):
        table, = self.unpack("<Q", address)
        hero_getter, guid_getter = self.unpack("<QQ", table + 32)
        hero_code = self.leaf(hero_getter, 4)
        if hero_code == b"\x48\x8b\xc1\xc3":
            return self.guid(address, guid_getter), True
        if hero_code[:3] == b"\x33\xc0\xc3":
            return self.guid(address, guid_getter), False
        raise ValueError("未知的英雄类型读取方式。")

    def leaf(self, address, size):
        offset = self.image.offset(address - self.base)
        code = self.read(address, size)
        if code != self.image.data[offset:offset + size]:
            raise ValueError("对象类型读取函数与登记不一致。")
        return code

    def guid(self, address, getter):
        code = self.leaf(getter, 7)
        if code[:2] != b"\x8b\x81" or code[6] != 0xC3:
            raise ValueError("未知的单位身份读取方式。")
        field, = struct.unpack_from("<I", code, 2)
        if field not in (0x137C, 0x1320):
            raise ValueError("未知的单位身份字段。")
        guid, = self.unpack("<I", address + field)
        return guid


def identifier(memory, address):
    value, sep, _ = memory.read(address, 65).partition(b"\0")
    if not sep or not value or not all(0x21 <= byte <= 0x7e for byte in value):
        raise ValueError("游戏对象标识格式无法确认。")
    return value.decode("ascii")


def native_text(raw, size):
    value, separator, _ = raw[:size].partition(b"\0")
    if not separator:
        raise ValueError("游戏文本超出原版字段长度。")
    try:
        return value.decode("utf-8")
    except UnicodeDecodeError as error:
        raise ValueError("游戏文本编码未识别。") from error


def native_bool(raw, offset):
    value = raw[offset]
    if value > 1:
        raise ValueError("游戏对象含有未识别的布尔值。")
    return bool(value)


def word(raw, offset):
    return struct.unpack_from("<I", raw, offset)[0]


def float_value(raw, offset):
    value, = struct.unpack_from("<f", raw, offset)
    if not math.isfinite(value):
        raise ValueError("游戏对象含有非有限浮点值。")
    return value


def raid_quest_id(memory, root):
    quest, = memory.unpack("<Q", root + 0x52C0)
    if not quest:
        raise ValueError("当前战斗尚未提供远征任务编号。")
    return identifier(memory, quest)


def read_rows(memory, address, stride, limit):
    begin, _, count, _ = memory.vector(address, stride, limit)
    return memory.read(begin, stride * count), count


def equipped_skills(memory, actor):
    definition, = memory.unpack("<Q", actor + 0x1320)
    if not definition:
        raise ValueError("无法读取当前职业定义。")
    class_id = identifier(memory, definition + 8)
    equipped, _ = read_rows(memory, actor + 0x13C8, 4, 32)
    ranks, rank_count = read_rows(memory, actor + 0x13E0, 4, 32)
    definitions, count = read_rows(memory, definition + 0xBD0, 24, 32)
    if count != rank_count:
        raise ValueError("技能定义的数量与等级表不同。")
    skills = []
    seen = set()
    for (index,) in struct.iter_unpack("<I", equipped):
        if index >= count or index in seen:
            raise ValueError("装备技能索引超出等级表或重复。")
        seen.add(index)
        rank, = struct.unpack_from("<I", ranks, index * 4)
        begin, end, _ = struct.unpack_from("<QQQ", definitions, index * 24)
        if not begin or end < begin or (end - begin) % SKILL_STRIDE or rank >= (end - begin) // SKILL_STRIDE:
            raise ValueError("技能等级超出原版定义。")
        skill = begin + rank * SKILL_STRIDE
        launch_bits, target_bits = memory.unpack("<II", skill + 0x3A4)
        skills.append({
            "id": identifier(memory, skill + 8), "rank": rank, "index": index,
            "address": skill,
            "launch_bits": launch_bits, "target_bits": target_bits,
            "qualification": capture_skill_inputs(memory, skill),
        })
    return class_id, skills


def decode_buff(row):
    # The writer at 0x4a9d00 receives the instance after the 8-byte entry key.
    buff = row[8:]
    return {
        "guid": word(row, 0),
        "stat_type": word(buff, 0),
        "stat_sub_type": native_text(buff[4:], 0x44),
        "amount": float_value(buff, 0x48),
        "duration": struct.unpack_from("<i", buff, 0x4C)[0],
        "duration_type_raw": word(buff, 0x50),
        "source": word(buff, 0x54),
        "sourcedata_number": word(buff, 0x58),
        "rule": word(buff, 0x5C),
        "is_false_rule": native_bool(buff, 0x60),
        "id": native_text(buff[0x61:], 0x44),
        "target": word(buff, 0xA8),
        "remove_if_not_active": native_bool(buff, 0xAC),
        "remove_on_battle_complete": native_bool(buff, 0xAD),
        "ruledata_number": float_value(buff, 0xB0),
        "ruledata_string": native_text(buff[0xB4:], 0x44),
        "fx": native_text(buff[0xF8:], 0x44),
        "source_guid": word(buff, 0x13C),
        "source_class_id": word(buff, 0x140),
        "guarded_guid": word(buff, 0x144),
        "damage_source_type": word(buff, 0x148),
        "is_clear_debuff_valid": native_bool(buff, 0x150),
        "has_description": native_bool(buff, 0x151),
    }


def decode_dot(row):
    # Keep rows omitted by the writer as well, with their raw bytes alongside.
    return {
        "entry_id": word(row, 8),
        "source_actor_class_id": word(row, 0xC),
        "source_is_hero": native_bool(row, 0x10),
        "duration": word(row, 0x14),
        "excluded_from_save": native_bool(row, 0x21),
    }


def capture_actor_state(memory, address):
    # Actor serialization 0x47dc20 and the runtime offsets checked by I2.
    raw = memory.read(address, 0x1310)
    state = {name: word(raw, offset) for name, offset in (
        ("buff_group_next_guid", 0x478), ("enemy_rank_targets", 0x480),
        ("friendly_rank_targets", 0x484), ("damage_source_data", 0xB58),
        ("damage_type", 0xB5C), ("damage_source_type", 0xB60),
        ("formation_mask", 0x1088), ("controlling_actor_guid", 0x1098),
        ("controlling_duration", 0x109C), ("performing_turn", 0x10A4),
        ("rounds_in_ranks", 0x10D4), ("check_round_ranks", 0x10D8),
        ("health_damage_blocks", 0x123C), ("current_mode_id", 0x1248),
        ("stealth_bits", 0xC1C), ("target_gate_stat_bits", 0xC20),
    )}
    for name, offset in (("stunned", 0x1090), ("current_hp", 0x10A8), ("dazed", 0x130C)):
        state[name] = float_value(raw, offset)
    state["name"] = native_text(raw[8:], 0x44)
    state["colour_variation"], = struct.unpack_from("<i", raw, 0xB68)
    state["combat_ready"] = native_bool(raw, 0x58)
    state["immobilized"] = native_bool(raw, 0x1094)
    state["target_status_keys"] = friendly_target_status_keys(memory, address)
    state["blocking_status_bits"] = list(struct.unpack_from("<12I", raw, 0x1008))
    state["blocking_status_reasons"] = list(struct.unpack_from("<12I", raw, 0x1038))
    blocked, _ = read_rows(memory, address + 0x1068, 12, 128)
    state["individual_skill_blocks"] = list(struct.iter_unpack("<III", blocked))
    state["battle_limited_combat_skill_uses"] = word_map(memory, address + 0x1228)
    return state


def capture_maximum_hp(memory, address):
    stat = address + 0x768
    out = {"raw_hex": memory.read(stat, 0x68).hex()}
    for name, offset in (("add_bits", 0x30), ("multiply_bits", 0x48)):
        rows, _ = read_rows(memory, stat + offset, 4, 64)
        out[name] = [value for (value,) in struct.iter_unpack("<I", rows)]
    return out


def capture_hero_state(memory, address):
    # Primitive fields read by Hero's serializer at 0x5d1ad0.
    raw = memory.read(address, 0x1458)
    state = {name: word(raw, offset) for name, offset in (
        ("deaths_door_enter_effect_round_cooldown", 0x12EC), ("dd_test_survived", 0x12F0),
        ("resolveXp", 0x1328), ("provisions_consumed", 0x1424),
        ("number_of_successful_darkest_dungeon_quests", 0x144C),
        ("steps_taken", 0x1450), ("enemies_killed", 0x1454),
    )}
    for name, offset in (("weapon_rank", 0x132C), ("armour_rank", 0x1330)):
        state[name], = struct.unpack_from("<i", raw, offset)
    for name, offset in (
        ("visited_deaths_door", 0x1301), ("has_had_heart_attack", 0x1303),
        ("is_death_heart_attack_completed", 0x1304), ("backer_hero", 0x1428),
        ("is_from_town_event", 0x1448),
    ):
        state[name] = native_bool(raw, offset)
    state["m_Stress"] = float_value(raw, 0x12FC)
    state["affliction_severity"] = word(raw, 0x124C)
    state["affliction_hash"] = word(raw, 0x1250)
    state["virtue_hash"] = word(raw, 0x1254)
    trinkets, _ = read_rows(memory, address + 0x1288, BAG_STRIDE, 16)
    equipped = [row for i in range(0, len(trinkets), BAG_STRIDE)
                if struct.unpack_from("<i", row := trinkets[i:i + BAG_STRIDE])[0] > 0]
    state["trinkets"] = [native_text(row[0x48:], 0x40) for row in equipped]
    state["trinket_trigger_counts"] = [struct.unpack_from("<i", row, 0xd0)[0] for row in equipped]
    state["trinket_quest_state"] = []
    for row in equipped:
        remaining, = struct.unpack_from("<i", row, 0xd4)
        begin, end = struct.unpack_from("<QQ", row, 0xe0)
        count, tail = divmod(end - begin, 4)
        if remaining < -1 or tail or not 0 <= count <= 10000 or (not begin and end):
            raise ValueError("实机饰品远征状态与原版布局不符。")
        buffs = memory.read(begin, count * 4)
        state["trinket_quest_state"].append({
            "remaining": remaining,
            "used": native_bool(row, 0xd8),
            "added_buffs": [value for (value,) in struct.iter_unpack("<I", buffs)],
            "gained": word(row, 0x37c),
        })
    state["trinket_transformations"] = [
        {"hero_name": native_text(row[0xF8:], 0x80), "previous": native_text(row[0x178:], 0x200)}
        if native_bool(row, 0x378) else None for row in equipped
    ]
    quirks, _ = read_rows(memory, address + 0x1380, 0x38, 128)
    state["quirks"] = []
    for offset in range(0, len(quirks), 0x38):
        row = quirks[offset:offset + 0x38]
        name, = struct.unpack_from("<Q", row)
        state["quirks"].append({
            "id": identifier(memory, name), "mission_count": word(row, 0x20),
            "replaces_quirk": word(row, 0x24), "replaces_quirk_viewed": native_bool(row, 0x28),
            "is_new": native_bool(row, 0x29), "is_locked": native_bool(row, 0x2A),
            "trinketId": word(row, 0x2C),
            "evolution_duration_remaining": struct.unpack_from("<i", row, 0x30)[0],
        })
    return state


def capture_monster_state(memory, address, definition):
    # Monster::Save around 0x5fff40 plus the enclosing Battle writer.
    raw = memory.read(address, 0x15D8)
    previous, = struct.unpack_from("<Q", raw, 0x1470)
    return {
        "can_spawn_loot": native_bool(raw, 0x158D),
        "previous_monster_class": memory.unpack("<I", previous + 0xCC)[0] if previous else 0,
        "previous_monster_class_hp": float_value(raw, 0x1590),
        "can_capture_heroes": memory.unpack("<I", definition + 0xC68)[0] != 0,
        "did_remove_hero_from_party": native_bool(raw, 0x1568),
        "prisoner_hero_roster_guid": word(raw, 0x156C),
        "was_prisoner_overstressed_when_captured": native_bool(raw, 0x1570),
        "round_counter": word(raw, 0x1578),
        "death_class_id": word(raw, 0x157C),
        # Steam 600690 and the class setter 5fd930. Export the same
        # semantics as the existing 28063 monster_death010 schema.
        "death_eligibility": {
            "life_link_dead_1504": int(native_bool(raw, 0x1574)),
            "death_class_enabled_1510": int(native_bool(raw, 0x1580)),
            "override_is_dead_1511": int(native_bool(raw, 0x1581)),
            "death_blocked_1295": int(native_bool(raw, 0x1305)),
            "hero_or_networked_1296": int(native_bool(raw, 0x1306)),
            "critical_b64": int(native_bool(raw, 0xB64)),
        },
        "custom_idle_animation": native_text(raw[0x1594:], 0x40),
        "custom_idle_animation_round_duration": word(raw, 0x15D4),
        "monster_class_check_counter": word(raw, 0x12E8),
        "skill_cooldowns": word_map(memory, address + 0x1330),
    }


def capture_death_inputs(memory, actors):
    system, = memory.unpack("<Q", memory.base + SYSTEM_RVA)
    # Steam 480c97 queries option 0x1a. The getter at 3fc53a
    # dereferences the option slot and tests its signed value against zero.
    option, = memory.unpack("<Q", system + (0x30 + 0x1A) * 0x60)
    corpse_option, = memory.unpack("<i", option)
    return {
        "schema": 3, "captured": True, "corpse_option_raw": corpse_option,
        "monsters": [
            dict(actor["monster"]["death_eligibility"], guid=actor["guid"],
                 death_class_hash_150c=actor["monster"]["death_class_id"],
                 damage_type_b5c=actor["actor"]["damage_type"])
            for actor in actors if actor["side"] == 1 and not actor["native_hero"]
        ],
    }


def capture_class_inputs(memory, address, hero):
    # The version-checked leaf at vtable+0x30 exposes these definition pointers.
    table, = memory.unpack("<Q", address)
    expected_table = 0xE8A288 if hero else 0xEA9480
    if table - memory.base != expected_table:
        raise ValueError("单位职业的虚表与已核对版本不同。")
    definition, = memory.unpack("<Q", address + (0x1320 if hero else 0x1468))
    if not definition:
        raise ValueError("无法读取单位职业定义。")
    rows, _ = read_rows(memory, definition + 0xB38, 0x90, 128)
    modes = [
        (word(rows, offset + 0x20), native_bool(rows, offset + 0x88))
        for offset in range(0, len(rows), 0x90)
    ]
    friendly = True if hero else native_bool(memory.read(definition + 0xF96, 1), 0)
    return definition, {
        "class": identifier(memory, definition + 8),
        "base_class_hash": memory.unpack("<I", definition + 0xD0)[0],
        "is_corpse": memory.read(definition + 0x48, 7) == b"corpse\0",
        "friendly_target": friendly, "target_modes": modes,
        "can_be_random_target": None if hero else native_bool(memory.read(definition + 0xF98, 1), 0),
    }


def capture_skill_inputs(memory, address):
    raw = memory.read(address, 0x447)
    requirements = []
    _, _, _, nodes = read_word_map(memory, address + 0x3F0, key_offset=0x20, node_size=0x40)
    for node, row in nodes:
        keys, _ = read_rows(memory, node + 0x28, 4, 128)
        requirements.append((word(row, 0x20), [key for (key,) in struct.iter_unpack("<I", keys)]))
    effects, _ = read_rows(memory, address + 0x3C8, 8, 128)
    ratings = [memory.unpack("<i", effect + 0x1D0)[0] for (effect,) in struct.iter_unpack("<Q", effects)]
    return {
        "id_hash": word(raw, 0x4C),
        "non_attack": native_bool(raw, 0x90), "random": native_bool(raw, 0x91),
        "candidate_for_random_command": native_bool(raw, 0x41A),
        "turn_limit": word(raw, 0x94), "battle_limit": word(raw, 0x98),
        "requires_burning": native_bool(raw, 0x398),
        "dmg_per_burn_stack_bits": word(raw, 0x39C), "copy_burn_behind": native_bool(raw, 0x3A0),
        "movement": native_bool(raw, 0x3AC),
        "move_back": word(raw, 0x35C), "move_forward": word(raw, 0x360),
        # The friendly result builder reads these signed bounds at 0x5BF859.
        "heal_range": list(struct.unpack_from("<ii", raw, 0x364)),
        "self_only": native_bool(raw, 0x3AE), "self_target_valid": native_bool(raw, 0x3AF),
        "hp_range_bits": list(struct.unpack_from("<II", raw, 0x43C)) if native_bool(raw, 0x439) else None,
        "ignore_stealth": native_bool(raw, 0x446),
        "blocking_masks": word_map(memory, address + 0x400),
        "target_status_requirements": requirements,
        "base_effect_ratings": ratings,
    }


def capture_battle_state(memory, root):
    # Battle's writer is passed root+0x4898 at this build (0x5ac440).
    address = root + BATTLE_OFFSET
    raw = memory.read(address, 0x720)
    surprised = word(raw, 0x12C)
    if surprised not in (0, 1, 2):
        raise ValueError("当前战斗有未识别的突袭状态。")
    burns, burn_count = read_rows(memory, address + 8, 24, 256)
    return {
        "before_turn_save": native_bool(raw, 0x718),
        "combat_start_additional_effects_applied": native_bool(raw, 0xB9),
        "round": word(raw, 0xA8), "cursor": word(raw, 0xA0),
        "party_surprised": surprised == 1, "monsters_surprised": surprised == 2,
        "retreatattempts": word(raw, 0x208),
        "consecutive_hero_stun_counts": word_map(memory, address + 0x298),
        "consecutive_monster_stun_counts": word_map(memory, address + 0x2A8),
        "consecutive_monster_dodges": word(raw, 0x2B8),
        "consecutive_monster_crits": word(raw, 0x2BC),
        "current_hero_consecutive_miss_acc_buff": float_value(raw, 0x2C4),
        "monster_actor_guid_offset": word(raw, 0x2D4),
        "round_stall_count": struct.unpack_from("<i", raw, 0x2E4)[0],
        "previous_stall_accelerated": native_bool(raw, 0x2E8),
        "flashback_class_id": word(raw, 0x71C),
        "controlled_burn_count": burn_count, "controlled_burn_storage_hex": burns.hex(),
    }


def capture_pass_button(memory, root):
    # Build 28385 registers the pass/skll callback in the native UI vector.
    # Its entry point checks the captured enable byte and root selection index.
    try:
        begin, end, count, stride = memory.vector(memory.base + BUTTONS_RVA, 0x108, 4096)
        rows = memory.read(begin, end - begin)
        matches = [
            off for off in range(0, count * stride, stride)
            if struct.unpack_from("<QQ", rows, off) == (0x70617373, 0x736B6C6C)
        ]
        if len(matches) != 1:
            return None
        vtable, display, gate = struct.unpack_from("<QQB", rows, matches[0] + 0x30)
        if vtable != memory.base + PASS_CALLBACK_VTABLE_RVA or not display or gate not in (0, 1):
            return None
        return {"enabled": bool(gate), "selected_index": memory.unpack("<i", root + 0x4FB8)[0]}
    except (OSError, ValueError):
        return None


def capture_journal(memory):
    journal, = memory.unpack("<Q", memory.base + JOURNAL_RVA)
    if not journal:
        return None
    result = {}
    for field, offset in (("raid_read", 0x10), ("raid_unread", 0x20)):
        sentinel, count = memory.unpack("<QQ", journal + offset)
        if not sentinel or count > 1024:
            raise ValueError("实机日记页集合无效。")
        root, = memory.unpack("<Q", sentinel + 8)
        pending = [(root, sentinel)]
        seen = set()
        pages = set()
        while pending:
            node, parent = pending.pop()
            if node == sentinel:
                continue
            if not node or node in seen or len(seen) >= count:
                raise ValueError("实机日记页集合在读取期间变化。")
            left, owner, right, nil, page = struct.unpack("<QQQxB2xI", memory.read(node, 32))
            if nil or owner != parent or page in pages:
                raise ValueError("实机日记页集合在读取期间变化。")
            seen.add(node)
            pages.add(page)
            pending.extend(((left, node), (right, node)))
        if len(seen) != count:
            raise ValueError("实机日记页数量在读取期间变化。")
        result[field] = sorted(pages)
    return result


def capture_trinket_catalog(memory):
    begin, _, count, stride = memory.vector(memory.base + TRINKET_CATALOG_RVA, 0x488, 2048)
    if not count:
        return None
    raw = memory.read(begin, count * stride)
    catalog = []
    for pos in range(0, len(raw), stride):
        limit = word(raw, pos + 0x2F0)
        row = [native_text(raw[pos:pos + 64], 64), word(raw, pos + 0x338),
               word(raw, pos + 0x390), limit]
        if limit:
            # The native limit check sums the configured IDs instead of
            # looking up just the candidate's ID when this vector is nonempty.
            start, end = struct.unpack_from("<QQ", raw, pos + 0x470)
            size, tail = divmod(end - start, 4)
            if tail or not 0 <= size <= 2048 or (not start and size):
                row.append(None)
            else:
                try:
                    row.append(list(memory.unpack(f"<{size}I", start)) if size else [])
                except OSError:
                    row.append(None)
        catalog.append(row)
    return catalog


def capture_trinket_ownership(memory, root):
    """Counts read by the Steam raid trinket pool, once per occupied slot."""
    try:
        counts = Counter()
        trinket, = memory.unpack("<I", memory.base + 0x2A74944)
        campaign, = memory.unpack("<Q", memory.base + CAMPAIGN_RVA)
        alternate, = memory.unpack("<B", memory.base + ALTERNATE_CAMPAIGN_RVA)
        raid, = memory.unpack("<Q", root + 0x52C0)
        if not trinket or not campaign or not raid or alternate not in (0, 1):
            return None

        def inventory(system):
            start, end, count = memory.unpack("<QQ12xI", system + 8)
            slots, tail = divmod(end - start, BAG_STRIDE)
            if tail or not count <= slots <= 10000 or (not start and slots):
                raise ValueError("饰品持有数量的背包结构不一致。")
            for base in range(0, slots, 16):
                if not count:
                    break
                size = min(16, slots - base)
                rows = memory.read(start + base * BAG_STRIDE, size * BAG_STRIDE)
                for pos in range(0, len(rows), BAG_STRIDE):
                    if struct.unpack_from("<i", rows, pos)[0] <= 0:
                        continue
                    if word(rows, pos + 0x44) == trinket:
                        counts[word(rows, pos + 0x88)] += 1
                    count -= 1
                    if not count:
                        break
            if count:
                raise ValueError("饰品持有数量的背包条目不完整。")

        # 61dd30 requests the raid branch of 61d8b0. It counts roster
        # equipment, town storage, reserved items and four raid inventories.
        address = campaign + (0x748 if alternate else 0x20)
        start, _, heroes, _ = memory.vector(address, 8, 512)
        for hero in memory.unpack(f"<{heroes}Q", start) if heroes else ():
            status, = memory.unpack("<I", hero + 0x15B0)
            if status != 3:
                inventory(hero + 0x1288)
        inventory(campaign + (0xEF0 if alternate else 0xE88))
        reserved = campaign + 0x1250
        start, _, slots, _ = memory.vector(reserved + 8, BAG_STRIDE, 10000)
        count, = memory.unpack("<I", reserved + 0x24)
        if count > slots:
            return None
        if count:
            rows = memory.read(start, count * BAG_STRIDE)
            for pos in range(0, len(rows), BAG_STRIDE):
                counts[word(rows, pos + 0x88)] += 1
        for system in (raid + 0x160, root + 0x5240, root + 0x5168, root + 0x218):
            inventory(system)
        return dict(sorted(counts.items()))
    except (OSError, ValueError, struct.error):
        return None


def hero_input_ready(memory, root, current):
    return (memory.unpack("<Q", root + 0x438)[0] == current
            and memory.unpack("<Q", root + 0x4968)[0] == current
            and memory.unpack("<II", root + 0x4B24) == (0, 0)
            and memory.unpack("<B", root + 0x4B7A)[0] == 0)


def friendly_target_status_keys(memory, address):
    _, _, _, rows = read_word_map(memory, address + 0x10B0, signed=True)
    return [struct.unpack_from("<i", row, 0x1C)[0] for _, row in rows]


def read_hero_turn(memory, root, phase):
    cursor, turn = memory.unpack("<I4xI", root + 0x4938)
    queue, _, count, _ = memory.vector(root + 0x48B8, 24, 32)
    if not turn or cursor >= count:
        return None
    actor, = memory.unpack("<Q", queue + cursor * 24)
    if not actor or not hero_input_ready(memory, root, actor):
        return None
    guid, hero = memory.actor(actor)
    if not hero or not guid:
        return None
    selected, = memory.unpack("<Q", actor + 0x8E0)
    skill = identifier(memory, selected + 8) if phase == SELECT_TARGET_PHASE and selected else None
    skill_uses = memory.vector(root + 0x49C8, 0x90, 1024)[2]
    if (memory.unpack("<Q", memory.base + ROOT_RVA)[0] != root
            or memory.unpack("<I", root + 0x4B20)[0] != phase
            or memory.unpack("<I4xI", root + 0x4938) != (cursor, turn)
            or memory.unpack("<Q", queue + cursor * 24)[0] != actor
            or memory.unpack("<Q", actor + 0x8E0)[0] != selected
            or not hero_input_ready(memory, root, actor)):
        return None
    return {"round": turn, "cursor": cursor, "actor_guid": guid, "selected_skill": skill,
            "skill_use_count": skill_uses}


def captured_skill_use_count(history):
    return word(history, H1_SIZE + 16) if history is not None else None


def capture_campaign_guid_base(memory):
    # Steam 28385's allocator adds Campaign+0x58 to the incremented Battle
    # offset. The alternate campaign branch uses a different embedded object.
    if native_bool(memory.read(memory.base + ALTERNATE_CAMPAIGN_RVA, 1), 0):
        return None
    campaign, = memory.unpack("<Q", memory.base + CAMPAIGN_RVA)
    return memory.unpack("<I", campaign + 0x58)[0] if campaign else None


def capture_hero_history(memory, address, guid):
    selected, = memory.unpack("<Q", address + 0x8E0)
    affliction, virtue, pending_affliction, pending_virtue = memory.unpack("<4I", address + 0x1250)
    return {
        "address": address, "guid": guid, "selected_pointer": selected,
        "selected_skill": identifier(memory, selected + 8) if selected else None,
        "affliction": affliction, "virtue": virtue,
        "pending_affliction": pending_affliction, "pending_virtue": pending_virtue,
        "afflictions": dict(word_map(memory, address + 0x1260)),
        "virtues": dict(word_map(memory, address + 0x1270)),
    }


def capture_actor_observation(memory, address, side, index, guid, hero, state):
    buffs, buff_count = read_rows(memory, address + 0x460, BUFF_STRIDE, 256)
    dots, dot_count = read_rows(memory, address + 0x10E0, DOT_STRIDE, 256)
    actor = {
        "side": side, "index": index, "guid": guid, "native_hero": bool(hero),
        "stunned": state["stunned"], "controlling_actor_guid": state["controlling_actor_guid"],
        "controlling_duration": state["controlling_duration"], "actor": state,
        "pending_reflection_bits": memory.unpack("<I", address + 0x1240)[0],
        "skip_combined_burn": native_bool(memory.read(address + 0x489, 1), 0),
        "death_wildfire_spread": native_bool(memory.read(address + 0x8A2, 1), 0),
        "buff_count": buff_count, "dot_count": dot_count,
        "buffs": [decode_buff(buffs[j:j + BUFF_STRIDE]) for j in range(0, len(buffs), BUFF_STRIDE)],
        "dots": [decode_dot(dots[j:j + DOT_STRIDE]) for j in range(0, len(dots), DOT_STRIDE)],
        "buff_storage_hex": buffs.hex(), "dot_storage_hex": dots.hex(),
    }
    for buff in actor["buffs"]:
        # The 28385 source table has 34 entries, including quest_modifier and
        # last_hero. The battle importer decides which sources it can model.
        if buff["duration_type_raw"] > 10 or buff["source"] > 33:
            raise ValueError("单位有未识别的效果持续时机或来源。")
        buff["duration_type"] = native_text(
            memory.read(memory.base + 0x2AB81B0 + buff["duration_type_raw"] * 0x48, 0x48), 0x48)
        buff["saved"] = native_bool(memory.read(memory.base + 0x2AB77D4 + buff["source"] * 0x4C, 1), 0)
    definition, class_inputs = capture_class_inputs(memory, address, hero)
    actor.update(class_inputs)
    if hero:
        actor["pass_actor_clear"] = (memory.read(address + 0x1BA, 1) == b"\0"
                                     and memory.read(address + 0x1310, 1) == b"\0")
        class_id, actor["equipped_skills"] = equipped_skills(memory, address)
        if class_id != actor["class"]:
            raise ValueError("职业定义在采集期间变化。")
        # The native button resolver falls back to Class+0xBE8 for Move.
        movement = definition + 0xBE8
        if memory.read(movement + 8, 5) == b"move\0" and memory.read(movement + 0x3AC, 1) == b"\x01":
            actor["movement_address"] = movement
        actor["hero"] = capture_hero_state(memory, address)
        if side == 1:
            # H2 records the player party only, even when the opposite party
            # contains the very same native Hero under a controller.
            selected, = memory.unpack("<Q", address + 0x8E0)
            actor["controlled_selection"] = {
                "pointer": selected,
                "skill": identifier(memory, selected + 8) if selected else None,
            }
        if any(item in ("pile_of_ash", "rw_charcoal_effigy", "rw_warm_scarf") for item in actor["hero"]["trinkets"]):
            targets, _ = read_rows(memory, address + 0x8F0, 8, 32)
            actor["round_trinket_targets"] = [pointer for (pointer,) in struct.iter_unpack("<Q", targets)]
        actor["tracked_supply_buffs"] = capture_tracked_supply_buffs(memory, address)
        counters, _ = read_rows(memory, address + 0x1578, 12, 64)
        actor["sequential_supplies"] = list(struct.iter_unpack("<III", counters))
        actor["maximum_hp_stat"] = capture_maximum_hp(memory, address)
        if side == 1:
            actor["history"] = capture_hero_history(memory, address, guid)
    else:
        actor["monster"] = capture_monster_state(memory, address, definition)
    return actor


def capture_detached_heroes(memory, actors, actor_addresses):
    present = {actor["guid"] for actor in actors if actor["native_hero"]}
    removed = set()
    absent_attached = set()
    for actor in actors:
        if actor["native_hero"]:
            continue
        monster = actor["monster"]
        if not monster["can_capture_heroes"]:
            continue
        guid = monster["prisoner_hero_roster_guid"]
        if monster["did_remove_hero_from_party"]:
            removed.add(guid)
        elif guid and guid not in present:
            absent_attached.add(guid)
    if not removed and not absent_attached:
        return [], []
    campaign, = memory.unpack("<Q", memory.base + CAMPAIGN_RVA)
    if not campaign or native_bool(memory.read(memory.base + ALTERNATE_CAMPAIGN_RVA, 1), 0):
        raise ValueError("缺少被关押英雄的战役名册。")
    start, _, count, _ = memory.vector(campaign + 0x20, 8, 512)
    rows = []
    fallen = []
    for entry in memory.unpack(f"<{count}Q", start) if count else ():
        if not entry:
            continue
        guid, = memory.unpack("<I", entry)
        if guid not in removed and guid not in absent_attached:
            continue
        if not guid or guid in present or any(row["guid"] == guid for row in rows + fallen):
            raise ValueError("被关押英雄的名册身份重复或无效。")
        address = entry + 8
        if memory.actor(address) != (guid, True):
            raise ValueError("被关押英雄的名册身份不匹配。")
        if guid in absent_attached and guid not in removed:
            # Vslot 158 reads the original HP and completed-heart-attack flag.
            hp, = memory.unpack("<f", address + 0x10A8)
            completed = native_bool(memory.read(address + 0x1304, 1), 0)
            if not math.isfinite(hp) or not (hp < 0.0 or completed):
                raise ValueError("仍与关押者关联的英雄已离开队伍，但缺少阵亡依据。")
            fallen.append({"guid": guid, "current_hp": hp, "is_death_heart_attack_completed": completed})
            continue
        row = capture_actor_observation(memory, address, 0, len(rows), guid, True,
                                        capture_actor_state(memory, address))
        actor_addresses[address] = [0, guid]
        row["release_death_flag"] = memory.unpack("<B", address + 0x1302)[0]
        row["damage_received_percent_bits"] = memory.unpack("<I", address + 0xBE0)[0]
        row["history"] = capture_hero_history(memory, address, guid)
        rows.append(row)
    if {row["guid"] for row in rows} != removed or {row["guid"] for row in fallen} != absent_attached:
        raise ValueError("缺少被关押英雄的运行状态。")
    return rows, fallen


def capture_raid_modifier(memory, root):
    # 616337..6163df selects the quest modifier, then commits the active
    # definition to Raid+5f58. +5f60 is still dirty until 612ba7 refreshes it.
    quest, = memory.unpack("<Q", root + 0x52C0)
    override, = memory.unpack("<I", memory.base + 0x2A6EF68)
    selected, = memory.unpack("<Q", quest + 0x2E8)
    wave, active = memory.unpack("<Q24xQ", root + 0x5F38)

    def modifier_hash(address):
        return memory.unpack("<I", address + 0x40)[0] if address else None

    wave_state = None
    if wave:
        kills, area_kills = memory.unpack("<II", wave + 0xC4)
        head, = memory.unpack("<Q", wave + 0xF0)
        if not head:
            raise ValueError("农庄击杀排除表尚未初始化。")
        excluded = []
        visited = set()
        item, = memory.unpack("<Q", head)
        while item != head:
            if not item or item in visited or len(visited) >= 256:
                raise ValueError("农庄击杀排除表无法确认。")
            visited.add(item)
            item, monster_class = memory.unpack("<Q8xQ", item)
            excluded.append(memory.unpack("<I", monster_class + 0xCC)[0])
        wave_state = {
            "kills": kills, "area_kills": area_kills, "excluded_classes": excluded,
            "boss_only": native_bool(memory.read(wave + 0x318, 1), 0),
            "finished": native_bool(memory.read(wave + 0x375, 1), 0),
        }
    return {
        "selected": override or modifier_hash(selected), "active": modifier_hash(active),
        "dirty": native_bool(memory.read(root + 0x5F60, 1), 0), "wave": wave_state,
    }


def capture_farm_wave(memory, root):
    # Raid::Save takes the controller from Raid+5f38 (60dbec).
    address, = memory.unpack("<Q", root + 0x5F38)
    if not address:
        return None
    state, next_action, waves_completed = memory.unpack("<3I", address + 0x264)
    flags = memory.read(address + 0x318, 2)
    completed = memory.read(address + 0x375, 1)
    begin, _, count, _ = memory.vector(address + 0x2E0, 4, 128)
    buffer = list(memory.unpack(f"<{count}I", begin)) if count else []
    # 510e43 and 511055 use the same ordered crystal class vector.
    begin, _, count, _ = memory.vector(address + 0x90, 8, 64)
    classes = [identifier(memory, entry + 8)
               for entry in (memory.unpack(f"<{count}Q", begin) if count else ())]
    begin, _, count, _ = memory.vector(address + 0xA8, 8, 64)
    gates = [identifier(memory, entry + 8)
             for entry in (memory.unpack(f"<{count}Q", begin) if count else ())]
    # 5125e0 resolves the generated quest to its resident PlotQuestDef.
    campaign, = memory.unpack("<Q", memory.base + CAMPAIGN_RVA)
    instance, = memory.unpack("<Q", root + 0x52C0)
    system, = memory.unpack("<Q", campaign + 0x1228)
    quest, = memory.unpack("<I", instance + 0x40)
    first, _, count, _ = memory.vector(system + 0x48, 0x780, 512)
    plot = next((first + index * 0x780 for index in range(count)
                 if memory.unpack("<I", first + index * 0x780 + 0x40)[0] == quest), None)
    minimum, = memory.unpack("<i", memory.base + 0x2A6EEA4)
    if minimum < 0:
        minimum = memory.unpack("<I", plot + 0x75C)[0] if plot else 4

    recurring = []
    if plot:
        first, _, groups, _ = memory.vector(plot + 0x720, 0x18, 64)
        for group in range(groups):
            begin, _, count, _ = memory.vector(first + group * 0x18, 0x8C, 128)
            rows = []
            for index in range(count):
                entry = memory.read(begin + index * 0x8C, 0x8C)
                rows.append({
                    "kill_range": list(struct.unpack_from("<2I", entry)),
                    "curio": native_text(entry[8:0x48], 64),
                    "background": native_text(entry[0x48:0x88], 64),
                    "kind": word(entry, 0x88),
                })
            recurring.append(rows)
    # 5117d0 searches the native list behind this unordered map. Each
    # entry stores the original IDs and its current RollAndErase entries.
    end, group_count = memory.unpack("<2Q", address + 0x420)
    curio_groups = {}
    if group_count > 128:
        raise ValueError("农场奇物类型表长度无效。")
    if end:
        node, = memory.unpack("<Q", end)
        for _ in range(group_count):
            if not node or node == end:
                raise ValueError("农场奇物类型表提前结束。")
            name = native_text(memory.read(node + 0x10, 64), 64)
            if not name or name in curio_groups:
                raise ValueError("农场奇物类型重复或缺少标识。")
            pools = []
            for offset in (0x90, 0xD8):
                begin, _, count, _ = memory.vector(node + offset, 4, 128)
                pools.append(list(memory.unpack(f"<{count}I", begin)) if count else [])
            curio_groups[name] = {"original": pools[0], "available": pools[1]}
            node, = memory.unpack("<Q", node)
        if node != end:
            raise ValueError("农场奇物数量和原版记录不一致。")
    _, _, room_count, _ = memory.vector(address + 0x228, 0x10, 128)
    # 6098b0 starts at one, then adds each living Hero's shard stat
    # and immutable class bonus, followed by the active quest modifier.
    hero_class_shards = {}
    start, _, heroes, _ = memory.vector(root + 8, 8, 16)
    for i in range(heroes):
        hero, = memory.unpack("<Q", start + i * 8)
        klass, = memory.unpack("<Q", hero + 0x1320)
        key = identifier(memory, klass + 8)
        hero_class_shards[key], = memory.unpack("<I", klass + 0x11F4)
    shard_modifiers = []
    quest_modifier, = memory.unpack("<I", campaign + 0x1838)
    if quest_modifier:
        definitions, = memory.unpack("<Q", memory.base + 0x118E0C0)
        first, _, count, _ = memory.vector(definitions + 0x18, 0x2F8, 512)
        for index in range(count):
            candidate = first + index * 0x2F8
            if memory.unpack("<I", candidate + 0x40)[0] != quest_modifier:
                continue
            first_buff, _, buffs, _ = memory.vector(candidate + 0x1A8, 0x4C, 128)
            for i in range(buffs):
                buff = first_buff + i * 0x4C
                if memory.unpack("<I", buff)[0] == 0x15:
                    shard_modifiers.append(memory.unpack("<I", buff + 0x48)[0])
            break
    return {
        "state": state, "next_action": next_action, "waves_completed": waves_completed,
        "crystal_classes": classes, "min_crystals": minimum, "gate_classes": gates,
        "has_plot": bool(plot), "recurring_groups": recurring, "curio_groups": curio_groups,
        "room_count": room_count, "hero_class_shards": hero_class_shards, "shard_modifiers": shard_modifiers,
        "boss_spawned": native_bool(flags, 0), "boss_added": native_bool(flags, 1),
        "complete": native_bool(completed, 0), "buffered_empty_ranks": buffer,
        "respawn_delay": memory.unpack("<I", memory.base + 0x2A6EE98)[0],
    }



def capture_combat_party_walking_backwards(memory, root):
    # The combat transition stops world motion for every party member (77331f).
    # Check the actual inputs of the still-active map motion controller.
    rows, _ = read_rows(memory, root + 8, 8, 32)
    for (actor,) in struct.iter_unpack("<Q", rows):
        if not actor:
            continue
        velocity_and_acceleration = memory.unpack("<6f", actor + 0xA7C)
        mode, = memory.unpack("<I", actor + 0xAC0)
        if mode == 1 or any(velocity_and_acceleration):
            return None
    return False


def capture_battle_observation(memory, runtime):
    root, = struct.unpack_from("<Q", runtime, 40)
    quest_id = raid_quest_id(memory, root)
    battle = capture_battle_state(memory, root)
    if (battle["round"], battle["cursor"]) != struct.unpack_from("<II", runtime, 20):
        raise ValueError("战斗回合或行动游标在采集期间变化。")
    battle["daze_deferred_slots"] = [
        index for index in range(word(runtime, 128))
        if native_bool(runtime, 208 + 32 * index + 24) and native_bool(runtime, 208 + 32 * index + 20)
    ]
    actors = []
    actor_addresses = {}
    for side in range(2):
        count, = struct.unpack_from("<I", runtime, 176 + side * 24)
        for index in range(count):
            offset = 1232 + (side * 32 + index) * 44
            address, present, _, _, guid, hero = struct.unpack_from("<Q5I", runtime, offset)
            if not present:
                continue
            state = capture_actor_state(memory, address)
            if struct.pack("<If", state["formation_mask"], state["current_hp"]) != runtime[offset + 28:offset + 36]:
                raise ValueError("单位血量或站位在采集期间变化。")
            actor = capture_actor_observation(memory, address, side, index, guid, hero, state)
            if hero and struct.pack("<f", actor["hero"]["m_Stress"]) != runtime[offset + 36:offset + 40]:
                raise ValueError("英雄压力在采集期间变化。")
            actor_addresses[address] = [side, guid]
            actors.append(actor)
    detached, fallen_attached = capture_detached_heroes(memory, actors, actor_addresses)
    for actor in actors + detached:
        if "round_trinket_targets" in actor:
            actor["round_trinket_targets"] = [
                actor_addresses.get(pointer) for pointer in actor["round_trinket_targets"]
            ]
    current, = struct.unpack_from("<Q", runtime, 208 + 32 * battle["cursor"])
    return {
        "schema": 1,
        "steam_build": memory.steam_build,
        "exe_sha256": IMAGE_SHA256,
        "engine_build": ENGINE_BUILD,
        "quest_id": quest_id,
        "farm_wave": capture_farm_wave(memory, root),
        "runtime_sha256": hashlib.sha256(runtime).hexdigest(),
        "buff_stride": BUFF_STRIDE,
        "dot_stride": DOT_STRIDE,
        "battle": battle,
        "raid_modifier": capture_raid_modifier(memory, root),
        "campaign_guid_base": capture_campaign_guid_base(memory),
        "journal": capture_journal(memory),
        "trinket_catalog": capture_trinket_catalog(memory),
        "trinket_ownership": capture_trinket_ownership(memory, root),
        "last_combat_actout": memory.unpack("<I", root + 0x430)[0],
        "last_combat_reaction": memory.unpack("<I", root + 0x434)[0],
        "combat_area_kind": combat_area_kind(memory, root),
        "combat_party_walking_backwards": capture_combat_party_walking_backwards(memory, root),
        **capture_torch_items(memory, root),
        "random_command_priority_skill": memory.unpack("<I", memory.base + 0x2A6E804)[0],
        "selected_hero_ready": hero_input_ready(memory, root, current),
        "actors": actors,
        "detached_heroes": detached,
        "fallen_attached_prisoners": fallen_attached,
        # The Baron death-class picker at 5fdb25 uses the global minstd
        # object at 2a6e598. Its seed lives eight bytes after the vtable.
        "auxiliary_seed": memory.unpack("<I", memory.base + 0x2A6E5A0)[0]
            if any(actor["class"].startswith(("baron_", "curtain_")) for actor in actors) else None,
        "monster_death010": capture_death_inputs(memory, actors),
    }


def capture_runtime(memory):
    root, = memory.unpack("<Q", memory.base + ROOT_RVA)
    if not root:
        raise ValueError("等待单机战役中的英雄行动。")
    phase, = memory.unpack("<I", root + 0x4B20)
    if phase not in (SELECT_SKILL_PHASE, SELECT_TARGET_PHASE):
        raise ValueError("等待单机战役的英雄选择技能或目标。")
    cursor, turn = memory.unpack("<I4xI", root + 0x4938)
    rules = memory.read(memory.base + RULES_RVA, 64)
    battle = memory.read(root + 0x4B88, 32)
    for blob, name in ((rules, b"Rules"), (battle, b"Battle")):
        if blob[16:32].split(b"\0", 1)[0] != name or not 0 < struct.unpack_from("<I", blob, 8)[0] < 2147483647:
            raise ValueError("当前随机流的身份或状态不匹配。")
    torch, ambush = memory.unpack("<II", root + 0x5F14)
    raw = bytearray(I2_SIZE)
    struct.pack_into("<8s8IQ64s", raw, 0, b"DD004I2", 2, len(raw), phase,
                     turn, cursor, struct.unpack_from("<I", battle, 8)[0], torch, ambush, root, rules)
    queue = memory.vector(root + 0x48B8, 24, 32)
    bag = memory.vector(root + 0x220, BAG_STRIDE, 256)
    parties = [memory.vector(root + off, 8, 32) for off in (8, 0x48D0)]
    for index, value in enumerate((queue, bag, *parties)):
        struct.pack_into("<QQII", raw, 112 + index * 24, *value)
    actors = {}
    friendly_heroes = set()
    for side, (begin, _, count, _) in enumerate(parties):
        for index in range(count):
            address, = memory.unpack("<Q", begin + index * 8)
            offset = 1232 + (side * 32 + index) * 44
            if not address:
                struct.pack_into("<QIII", raw, offset, 0, 0, side, index)
                continue
            guid, hero = memory.actor(address)
            if address in actors:
                raise ValueError("参战单位在两个位置重复出现。")
            actors[address] = guid
            if side == 0 and hero:
                friendly_heroes.add(address)
            formation, = memory.unpack("<I", address + 0x1088)
            hp, = memory.unpack("<I", address + 0x10A8)
            stress = memory.unpack("<I", address + 0x12FC)[0] if hero else 0
            override = memory.unpack("<B", address + 0x1306)[0] if hero else 0
            struct.pack_into("<Q9I", raw, offset, address, 1, side, index,
                             guid, hero, formation, hp, stress, override)
    if not turn or cursor >= queue[2]:
        raise ValueError("当前行动游标不合法。")
    for index in range(queue[2]):
        slot = memory.read(queue[0] + index * 24, 24)
        address, = struct.unpack_from("<Q", slot)
        if index == cursor and address not in friendly_heroes:
            raise ValueError("当前不是己方英雄的行动时刻。")
        guid = actors[address] if address in actors else memory.actor(address)[0] if address else 0
        struct.pack_into("<24sII", raw, 208 + index * 32, slot, bool(address), guid)
    size = bag[2] * bag[3]
    raw[BAG_ROWS_AT:BAG_ROWS_AT + size] = memory.read(bag[0], size)
    return bytes(raw)


def read_word_map(memory, address, *, signed=False, key_offset=0x1C, node_size=40):
    head, size = memory.unpack("<QQ", address)
    if not head or size > 64:
        raise ValueError("游戏计数表超出已核对范围。")
    sentinel = memory.read(head, node_size)
    if sentinel[0x19] != 1:
        raise ValueError("游戏计数表缺少预期的结束节点。")
    leftmost, root, rightmost = struct.unpack_from("<QQQ", sentinel)
    nodes, seen = [], set()

    def walk(node, parent):
        if node == head:
            return
        if not node or node in seen or len(seen) >= size:
            raise ValueError("游戏计数表出现无效或重复节点。")
        seen.add(node)
        raw = memory.read(node, node_size)
        left, original_parent, right = struct.unpack_from("<QQQ", raw)
        if raw[0x18] > 1 or raw[0x19] != 0 or original_parent != parent:
            raise ValueError("游戏计数表节点链接无效。")
        walk(left, node)
        nodes.append((node, raw))
        walk(right, node)

    walk(root, head)
    if len(nodes) != size or (leftmost, rightmost) != (
        (nodes[0][0], nodes[-1][0]) if nodes else (head, head)
    ):
        raise ValueError("游戏计数表条目数或边界节点无效。")
    key_type = "<i" if signed else "<I"
    keys = [struct.unpack_from(key_type, raw, key_offset)[0] for _, raw in nodes]
    if any(left >= right for left, right in zip(keys, keys[1:])):
        raise ValueError("游戏计数表键值顺序无效。")
    return head, size, sentinel, nodes


def word_map(memory, address):
    _, _, _, nodes = read_word_map(memory, address)
    return [struct.unpack_from("<II", raw, 0x1C) for _, raw in nodes]


def combat_area_kind(memory, raid):
    # The original room/corridor Buff rules read Area+1c (47a2fd/47a318).
    area, = memory.unpack("<Q", raid + 0x55D0)
    return memory.unpack("<I", area + 0x1C)[0] if area else None


def capture_torch_items(memory, raid):
    # Use the active settings in the same precedence as CanHeroUseItem.
    settings = next((p for p in reversed(memory.unpack("<4Q", raid + 0x5CD0)) if p), None)
    if settings is None:
        return {}
    enabled = native_bool(memory.read(settings + 0x101, 1), 0)
    lighting = {"torch_burn_down_enabled": enabled}
    effects_begin, effects_end = memory.unpack("<QQ", settings + 0x198)
    if effects_begin != effects_end:
        return lighting
    buffs, count = read_rows(memory, settings + 0x180, 0x130, 64)
    if count == 0:
        return {**lighting, "plain_torch": [enabled, memory.unpack("<I", memory.base + 0x2ADD558)[0]]}
    if enabled or count != 1 or native_text(buffs, 0x80) != "supply" \
            or native_text(buffs[0x80:], 0x80) != "torch":
        return lighting
    buff_begin, buff_end = struct.unpack_from("<QQ", buffs, 0x100)
    enemy_begin, enemy_end = struct.unpack_from("<QQ", buffs, 0x118)
    if buff_end - buff_begin != 0x80 or enemy_begin != enemy_end \
            or native_text(memory.read(buff_begin, 0x80), 0x80) != "courtyard_torch_acc_buff":
        return lighting
    # CanHeroUseItem (4294a9) gates the no-burn item Buff by the current tile.
    area, = memory.unpack("<Q", raid + 0x55D0)
    if not area:
        return {}
    begin, _, tiles, stride = memory.vector(area, 0xC8, 512)
    if not tiles:
        return {}
    x, = memory.unpack("<f", raid + 0x294)
    if not math.isfinite(x):
        return {}
    f32 = lambda value: struct.unpack("<f", struct.pack("<f", value))[0]
    increment, = memory.unpack("<f", memory.base + 0x4294CD + 0xABCD27)
    index = min(max(0, int(f32(f32(x + 360.0) * increment))), tiles - 1)
    tile, = memory.unpack("<I", begin + index * stride + 0xA0)
    return {**lighting, "bloodlight_torch": tile not in (2, 11, 12)}


def capture_tracked_supply_buffs(memory, hero):
    # CanHeroUseItem checks the vector stored against the item ID, not
    # the authored Buff ID (42aabe and 429707).
    _, _, _, nodes = read_word_map(memory, hero + 0x1438, key_offset=0x20, node_size=0x40)
    result = []
    for address, node in nodes:
        begin, _, count, _ = memory.vector(address + 0x28, 4, 256)
        guids = memory.unpack(f"<{count}I", begin) if count else ()
        result.append([word(node, 0x20), list(guids)])
    return result


def copy_trait_map(memory, address, output, offset):
    head, size, sentinel, nodes = read_word_map(memory, address)
    struct.pack_into("<QQ40sI", output, offset, head, size, sentinel, len(nodes))
    for index, row in enumerate(nodes):
        struct.pack_into("<Q40s", output, offset + 60 + index * 48, *row)


def capture_history(memory, runtime):
    phase, turn, cursor, battle = struct.unpack_from("<4I", runtime, 16)
    root, rules = struct.unpack_from("<Q64s", runtime, 40)
    count, = struct.unpack_from("<I", runtime, 176)
    output = bytearray(H2_SIZE)
    hero_count = 0
    for index in range(count):
        actor, present, _, _, guid, hero = struct.unpack_from("<Q5I", runtime, 1232 + index * 44)
        if not present:
            continue
        if not hero:
            raise ValueError("己方队伍包含不受支持的非英雄单位。")
        offset = HISTORY_HERO_AT + hero_count * HISTORY_HERO_BYTES
        selected, = memory.unpack("<Q", actor + 0x8E0)
        name = b""
        if selected:
            field = memory.read(selected + 8, 128)
            name, sep, _ = field.partition(b"\0")
            if not sep or not name or not all(0x21 <= value <= 0x7e for value in name):
                raise ValueError("当前选择技能的标识格式不匹配。")
        traits = memory.unpack("<4I", actor + 0x1250)
        struct.pack_into("<QIQ128s4I", output, offset, actor, guid, selected, name, *traits)
        for index, field in enumerate((0x1260, 0x1270)):
            copy_trait_map(memory, actor + field, output, offset + 164 + index * 3132)
        hero_count += 1
    struct.pack_into("<8sIIQ4I64sI", output, 0, b"DD004H2", 2, len(output),
                     root, phase, turn, cursor, battle, rules, hero_count)
    vector = memory.vector(root + 0x49C8, 0x90, 1024)
    struct.pack_into("<QQII", output, H1_SIZE, *vector)
    size = vector[2] * vector[3]
    output[H1_SIZE + 24:H1_SIZE + 24 + size] = memory.read(vector[0], size)
    return bytes(output)


def capture_selection(memory, runtime, observation):
    phase, _, cursor = struct.unpack_from("<3I", runtime, 16)
    actor, _, guid = struct.unpack_from("<Q16xII", runtime, 208 + 32 * cursor)
    selected, = memory.unpack("<Q", actor + 0x8E0)
    skill = identifier(memory, selected + 8) if selected else None
    targeting = phase == SELECT_TARGET_PHASE and selected != 0
    if observation is not None and targeting:
        current = next((row for row in observation["actors"] if row["side"] == 0 and row["guid"] == guid), None)
        if current is None or not (
            (skill == "move" and current.get("movement_address") == selected)
            or any(candidate["id"] == skill and candidate["address"] == selected
                   for candidate in current["equipped_skills"])
        ):
            raise ValueError("所选目标操作尚未识别为当前英雄的装备技能。")
    return {
        "phase": phase,
        "actor_guid": guid,
        "stage": "targeting" if targeting else "awaiting_skill",
        "selected_skill": skill,
    }


def read_decision(memory, *, history=True, observation=True, pass_button=True, verified_input=None):
    """Bind components to the same solo process and unchanged hero boundary."""
    birth = memory.birth()

    def read():
        runtime = capture_runtime(memory)
        captured_history = capture_history(memory, runtime) if history else None
        captured_battle = capture_battle_observation(memory, runtime) if observation else None
        selection = capture_selection(memory, runtime, captured_battle)
        if captured_battle is not None:
            captured_battle["selection"] = selection
        return runtime, captured_history, captured_battle, selection

    sample = read()
    data, captured_history, captured_battle, selection = sample
    # On verifier return, the request already contains a coherent double read.
    # Compare every live component again; only reuse that evidence on exact equality.
    # The pass button gets its own fresh double read below.
    matches_request = False
    if verified_input is not None and history and observation:
        old_runtime, old_history, old_battle = verified_input
        if old_battle["process_birth"] == birth and old_runtime == data and old_history == captured_history:
            comparable = old_battle.copy()
            for key in ("process_birth", "history_sha256", "pass_button"):
                comparable.pop(key, None)
            matches_request = captured_battle == comparable
    if not matches_request:
        repeat = read()
        changed = [name for name, before, after in zip(("局面和随机数", "行动历史", "战斗状态", "选招状态"),
                                                       sample, repeat) if before != after]
        if changed:
            raise ValueError(f"读取期间英雄决策点发生变化（{'、'.join(changed)}）。")
    if captured_battle is not None:
        # The UI rebuilds its button vector independently of battle state.
        # An unstable button leaves pass unqualified, never invalidates the
        # coherent battle, and need not be read for an unrelated auto action.
        root, = struct.unpack_from("<Q", data, 40)
        button = capture_pass_button(memory, root) if pass_button else None
        captured_battle["pass_button"] = button if button is not None and button == capture_pass_button(memory, root) else None
    if capture_runtime(memory) != data:
        raise ValueError("读取结束时局面或随机数已变化。")
    if capture_selection(memory, data, None) != selection:
        raise ValueError("读取结束时选招状态已变化。")
    if captured_battle is not None:
        captured_battle["process_birth"] = birth
        if captured_history is not None:
            captured_battle["history_sha256"] = hashlib.sha256(captured_history).hexdigest()
    return data, captured_history, captured_battle


def route_search_actor_key(actor):
    # The active hero's aiming-only Buffs and their allocation counter can
    # change with menu selection. Keep every remaining Buff in storage order.
    buffs = actor["buffs"]
    retained = [index for index, buff in enumerate(buffs) if buff["source"] != 2]
    stride = BUFF_STRIDE * 2  # Two hex characters per byte.
    storage = actor["buff_storage_hex"]
    return dict(actor, actor={name: value for name, value in actor["actor"].items()
                              if name != "buff_group_next_guid"},
                buffs=[buffs[index] for index in retained], buff_count=len(retained),
                buff_storage_hex="".join(storage[index * stride:(index + 1) * stride]
                                         for index in retained))


def route_search_snapshot_key(sample, *, loot_preview, verify_playback):
    """Identify route inputs while keeping exact captures for import."""
    runtime, history, observation = sample
    count = word(runtime, BAG_VECTOR_AT + 16)
    stacks = []
    pooled = Counter()
    for pos in range(BAG_ROWS_AT, BAG_ROWS_AT + count * BAG_STRIDE, BAG_STRIDE):
        row = runtime[pos:pos + BAG_STRIDE]
        amount, = struct.unpack_from("<i", row)
        if amount <= 0:
            continue
        kind = row[4:0x44].split(b"\0", 1)[0]
        if not loot_preview and kind in (b"gold", b"gem", b"heirloom"):
            continue
        if not loot_preview and kind in (b"supply", b"provision"):
            pooled[row[4:]] += amount
        else:
            stacks.append(row)
    # With loot enabled, keep the stack sizes and available slot count for
    # inventory-capacity scoring. The positions of those slots do not matter.
    capacity = count if loot_preview else None
    battle = {key: value for key, value in observation.items()
              if key not in ("runtime_sha256", "history_sha256")}
    runtime_header = runtime[:48]
    history_header = history[:40]
    history_body = (history[104:],)
    if not verify_playback:
        active_guid = battle.pop("selection")["actor_guid"]
        battle.pop("pass_button")
        battle["actors"] = [
            route_search_actor_key(actor) if actor["side"] == 0 and actor["guid"] == active_guid else actor
            for actor in battle["actors"]
        ]
        hero_count = word(history, 104)
        active_history = next((at for at in range(HISTORY_HERO_AT, HISTORY_HERO_AT + hero_count * HISTORY_HERO_BYTES,
                                                  HISTORY_HERO_BYTES)
                               if word(history, at + 8) == active_guid), None)
        if active_history is None:
            raise ValueError("行动历史缺少当前英雄。")
        # I2 and H2 repeat the menu phase. Only the active hero's selected
        # skill pointer and name are menu state; preserve traits and all uses.
        runtime_header = runtime[:16] + runtime[20:48]
        history_header = history[:24] + history[28:40]
        history_body = (history[104:active_history + 12], history[active_history + 148:])
    # The full wrapped Rules object binds I2 to H2 at import. Simulation only
    # reads the seed at object offset 8. Compare it once and keep Battle's seed
    # in the runtime header.
    return (runtime_header, runtime[56:60], runtime[112:BAG_VECTOR_AT],
            runtime[BAG_VECTOR_AT + 24:BAG_ROWS_AT], capacity, sorted(stacks),
            pooled, history_header, history_body, battle)
