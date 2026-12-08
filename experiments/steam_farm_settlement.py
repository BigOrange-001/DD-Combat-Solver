"""Read Farm combat endpoints and the corresponding estate settlement."""

from collections import Counter
from hashlib import sha256
import math
import struct

from steam_live_snapshot import BAG_STRIDE, ROOT_RVA, RULES_RVA, native_text, raid_quest_id
from steam_save_observer import binary_save_fields, copy_in_memory, file_id
from steam_route_auto import inventory_hash


def save_rows(data):
    return {path: (raw, payload) for path, raw, payload in binary_save_fields(data)}


def text(payload):
    length, = struct.unpack_from("<I", payload)
    if length < 1 or len(payload) != length + 4 or payload[-1:] != b"\0":
        raise ValueError("存档物品标识无效。")
    return payload[4:-1].decode("utf-8")


def resolve_xp(data, guids):
    roster = save_rows(data)
    xp = {}
    for guid in guids:
        row = roster.get(f"base_root/heroes/{guid}/hero_file_data/raw_data")
        if row is not None:
            length, = struct.unpack_from("<I", row[1])
            hero = save_rows(row[1][4:4 + length])
            xp[guid], = struct.unpack("<I", hero["base_root/resolveXp"][1])
    return xp


def estate_snapshot(profile, guids):
    files = {name: profile / f"persist.{name}.json" for name in ("game", "estate", "roster", "campaign_log")}
    identity = {name: file_id(path) for name, path in files.items()}
    blobs = {name: copy_in_memory(path) for name, path in files.items()}
    if identity != {name: file_id(path) for name, path in files.items()}:
        raise ValueError("回城结算仍在写入存档。")
    estate = save_rows(blobs["estate"])
    wallet, trinkets = {}, Counter()
    for path, (_, payload) in estate.items():
        if path.startswith("base_root/wallet/") and path.endswith("/type"):
            wallet[text(payload)], = struct.unpack("<i", estate[path[:-4] + "amount"][1])
        if path.startswith("base_root/trinkets/items/") and path.endswith("/id"):
            amount, = struct.unpack("<i", estate[path[:-2] + "amount"][1])
            trinkets[text(payload)] += amount
    if "gold" not in wallet or "shard" not in wallet:
        raise ValueError("庄园账本缺少金币或水晶碎片。")
    journal = save_rows(blobs["campaign_log"])
    expeditions = {}
    for path, (_, payload) in journal.items():
        if not path.startswith("base_root/chapters/") or not path.endswith("/quest_id"):
            continue
        root = path.removesuffix("/quest_id")
        if journal.get(root + "/is_wave", (None,))[0] != b"\x01":
            continue
        qtd, = struct.unpack("<I", payload)
        stats = {key: journal.get(root + "/" + key) for key in ("start", "success", "score")}
        party = [struct.unpack("<I", value[1])[0] for key, value in journal.items()
                 if key.startswith(root + "/heroes/") and key.endswith("/guid")]
        expeditions[root] = {"quest": qtd, "heroes": sorted(party),
                             "start": stats["start"][0] == b"\x01",
                             "success": stats["success"][0] == b"\x01",
                             "score": struct.unpack("<I", stats["score"][1])[0]}
    return {
        "in_raid": save_rows(blobs["game"])["base_root/inraid"][0] == b"\x01",
        "wallet": wallet, "stored_trinkets": dict(trinkets), "resolve_xp": resolve_xp(blobs["roster"], guids),
        "expeditions": expeditions, "sha256": {key: sha256(value).hexdigest() for key, value in blobs.items()},
    }


def battle_endpoint(memory, root, wave):
    def read():
        heroes = []
        start, _, count, _ = memory.vector(root + 8, 8, 4)
        for index in range(count):
            actor, = memory.unpack("<Q", start + index * 8)
            guid, hero = memory.actor(actor)
            formation, = memory.unpack("<I", actor + 0x1088)
            hp, = memory.unpack("<I", actor + 0x10A8)
            stress, = memory.unpack("<I", actor + 0x12FC)
            if not hero or not guid or formation not in (1, 2, 4, 8) or any(
                not math.isfinite(struct.unpack("<f", struct.pack("<I", bits))[0]) for bits in (hp, stress)
            ):
                raise ValueError("战斗终点队伍尚未稳定。")
            heroes.append(dict(guid=guid, formation=formation, hp_bits=hp, stress_bits=stress))
        if len({row["guid"] for row in heroes}) != len(heroes):
            raise ValueError("战斗终点包含重复英雄。")
        kills, area_kills = memory.unpack("<II", wave + 0xC4)
        waves_completed, = memory.unpack("<I", wave + 0x26C)
        complete, = memory.unpack("<B", wave + 0x375)
        battle, = memory.unpack("<I", root + 0x4B90)
        rules, = memory.unpack("<I", memory.base + RULES_RVA + 8)
        return dict(heroes=heroes, kills=kills, area_kills=area_kills, complete=bool(complete),
                    waves_completed=waves_completed, rng=dict(Battle=battle, Rules=rules))

    first = read()
    if first != read() or memory.unpack("<Q", memory.base + ROOT_RVA) != (root,) or (
        memory.unpack("<I", root + 0x4B20) != (0,) or memory.unpack("<Q", root + 0x5F38) != (wave,)
    ):
        raise ValueError("战斗终点在读取期间变化。")
    return first


def raid_items(memory, root):
    begin, _, count, _ = memory.vector(root + 0x220, BAG_STRIDE, 256)
    items = Counter()
    for index in range(count):
        row = memory.read(begin + index * BAG_STRIDE, 0x89)
        amount, = struct.unpack_from("<i", row)
        if amount > 0:
            items[(native_text(row[4:], 64), native_text(row[0x48:], 64))] += amount
    return [dict(kind=kind, item=item, amount=amount) for (kind, item), amount in sorted(items.items())]


def compare_battle(expected, observed):
    rows = []
    left = {row["guid"]: row for row in expected["heroes"]}
    right = {row["guid"]: row for row in observed["heroes"]}
    for guid in sorted(left.keys() | right.keys()):
        for field in ("formation", "hp_bits", "stress_bits"):
            a, b = left.get(guid, {}).get(field), right.get(guid, {}).get(field)
            rows.append(dict(guid=guid, field=field, expected=a, actual=b, match=a == b))
    for field in ("kills", "area_kills", "complete"):
        rows.append(dict(field=field, expected=expected[field], actual=observed[field],
                         match=expected[field] == observed[field]))
    for stream in ("Battle", "Rules"):
        a, b = expected["rng"][stream], observed["rng"][stream]
        rows.append(dict(field=stream, expected=a, actual=b, match=a == b))
    return rows


def estate_delta(before, after):
    delta = {section: {key: after[section].get(key, 0) - before[section].get(key, 0)
                       for key in sorted(before[section].keys() | after[section].keys())
                       if after[section].get(key, 0) != before[section].get(key, 0)}
             for section in ("wallet", "stored_trinkets")}
    delta["resolve_xp"] = {key: after["resolve_xp"][key] - before["resolve_xp"][key]
                           for key in sorted(before["resolve_xp"].keys() & after["resolve_xp"].keys())}
    return delta


def compare_rewards(forecast, delta, carried, success):
    if not success or not forecast:
        return None
    currencies = Counter()
    for item in forecast["items"]:
        if item["type"] in ("gold", "shard") and not item["id"]:
            currencies[item["type"]] += item["amount"]
    isolated = carried is not None and not carried
    return {
        "wallet": [dict(kind=kind, fixed_reward=amount, actual_delta=delta["wallet"].get(kind, 0),
                        match=amount == delta["wallet"].get(kind, 0) if isolated else None)
                   for kind, amount in sorted(currencies.items())],
        "base_resolve_xp": forecast["base_resolve_xp"],
        "actual_resolve_xp_delta": delta["resolve_xp"],
    }


class FarmSettlement:
    def __init__(self, record):
        self.record = record
        self.raid = None
        self.next_read = 0
        self.next_error = 0

    def note_error(self, error, now):
        if now >= self.next_error:
            self.next_error = now + 2
            self.record("capture_error", reason=str(error))

    def observe(self, memory, root, phase, profile, sample, finished_route, visible, now):
        if sample is not None and sample[2].get("farm_wave") is not None and profile:
            quest = sample[2]["quest_id"]
            if self.raid is None and now >= self.next_read:
                self.next_read = now + 1
                guids = sorted(row["guid"] for row in sample[2]["actors"] if row["side"] == 0)
                baseline = estate_snapshot(profile, guids)
                if baseline["in_raid"]:
                    self.raid = dict(root=root, quest=quest, profile=profile, guids=guids, before=baseline,
                                     active=True, battle_captured=False, exit_items=None, forecast=None,
                                     expected=None)
            elif self.raid and self.raid["root"] == root and self.raid["quest"] == quest:
                if not self.raid["active"]:
                    self.raid["expected"] = None
                self.raid["active"] = True
                self.raid["battle_captured"] = False
        raid = self.raid
        if raid is None or phase is None:
            return
        if root == raid["root"] and visible:
            forecast = visible.get("battle", {}).get("farm_completion_reward")
            if forecast:
                raid["forecast"] = forecast
        identity = dict(pid=memory.pid, process_birth=memory.birth(), quest=raid["quest"],
                        profile=raid["profile"].name)
        if phase == 0 and root == raid["root"]:
            if finished_route:
                raid["expected"] = finished_route.get("farm_terminal")
            wave, = memory.unpack("<Q", root + 0x5F38)
            if wave and raid_quest_id(memory, root) == raid["quest"]:
                if raid["active"]:
                    end = battle_endpoint(memory, root, wave)
                    expected = raid["expected"]
                    # Idle combat begins before the native teleport finishes.
                    # Its round-end quota roll and area reset happen when the
                    # wave counter advances, which is the forecast endpoint.
                    if expected and end["waves_completed"] < expected.get("waves_completed", 0):
                        return
                    self.record("battle", **identity, observed=end, predicted=expected,
                                comparisons=compare_battle(expected, end) if expected else None)
                    raid["battle_captured"] = True
                    raid["active"] = False
                if now >= self.next_read:
                    self.next_read = now + .5
                    raid["exit_items"] = raid_items(memory, root)
        if phase == 0 and root != raid["root"] and now >= self.next_read:
            self.next_read = now + 1
            after = estate_snapshot(raid["profile"], raid["guids"])
            if after["in_raid"]:
                return
            new = [event for path, event in after["expeditions"].items()
                   if event != raid["before"]["expeditions"].get(path) and not event["start"]
                   and event["quest"] == inventory_hash(raid["quest"]) and event["heroes"] == raid["guids"]]
            if len(new) == 1:
                snapshots = {label: {field: value for field, value in snapshot.items() if field != "expeditions"}
                             for label, snapshot in (("before", raid["before"]), ("after", after))}
                delta = estate_delta(raid["before"], after)
                self.record("expedition", **identity, event=new[0], endpoint_captured=raid["battle_captured"],
                            raid_items=raid["exit_items"], delta=delta, forecast=raid["forecast"],
                            comparisons=compare_rewards(raid["forecast"], delta, raid["exit_items"], new[0]["success"]),
                            **snapshots)
                self.raid = None
