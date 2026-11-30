"""Observe a Steam campaign's last disk save. No process-memory or game input."""
import hashlib
import json
from pathlib import Path
import re
import struct
import subprocess
import sys
import time

from save_fields import fields_bytes


def select_folder(title, start=None):
    root = None
    try:
        from tkinter import Tk, filedialog
        from tkinter import TclError
    except ImportError:
        picked = input(title + "：").strip().strip('"')
    else:
        try:
            root = Tk()
            root.withdraw()
            picked = filedialog.askdirectory(parent=root, title=title, initialdir=str(start or Path.home()),
                                             mustexist=True)
        except TclError:
            picked = input(title + "：").strip().strip('"')
        finally:
            if root is not None:
                root.destroy()
    if not picked:
        raise ValueError("已取消选择。")
    return Path(picked).resolve(strict=True)


def steam_install(folder, expected_build):
    exe = (folder / "_windows/win64/Darkest.exe").resolve(strict=True)
    for parent in folder.parents:
        acf = parent / "appmanifest_262060.acf"
        if not acf.is_file() or (parent / "common" / folder.name).resolve() != folder:
            continue
        manifest = acf.read_text(encoding="utf-8-sig")
        pairs = dict(re.findall(r'^\s*"(appid|installdir|buildid)"\s+"([^"]+)"', manifest, re.M | re.I))
        if pairs.get("appid") != "262060" or (parent / "common" / pairs.get("installdir", "")).resolve() != folder:
            raise ValueError("清单与所选游戏目录不匹配。")
        if pairs.get("buildid") != expected_build:
            raise ValueError(f"Steam 当前登记 Build ID 为 {pairs.get('buildid')}，本次目标为 {expected_build}。")
        return exe
    raise ValueError("未找到与所选游戏目录相符的 Steam 应用清单。请选择库里的 DarkestDungeon 文件夹。")


def pick_profile(configured):
    import winreg
    if configured:
        result = Path(configured)
    else:
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Valve\Steam") as key:
                userdata = Path(winreg.QueryValueEx(key, "SteamPath")[0]) / "userdata"
        except OSError:
            userdata = None
        candidates = sorted(userdata.glob("*/262060/remote/profile_*/persist.game.json")) if userdata else []
        result = (candidates[0].parent if len(candidates) == 1 else
                  select_folder("选择正在玩的单机存档槽（含 persist.game.json）", userdata))
    result = result.resolve(strict=True)
    if not (result / "persist.game.json").is_file():
        raise ValueError("所选目录不含 persist.game.json。")
    return result


def binary_save_fields(data):
    if len(data) < 64:
        raise ValueError("存档尚未写完。")
    objects, start = struct.unpack_from("<II", data, 20)
    count = struct.unpack_from("<I", data, 44)[0]
    if not 0 < objects <= count <= 100_000 or start != 64 or start + objects * 16 > len(data):
        raise ValueError("未知的存档目录结构。")
    rows = fields_bytes(data)
    ends = {}
    for _, index, children, descendants in struct.iter_unpack("<4i", data[start:start+16*objects]):
        if not 0 <= index < len(rows) or index in ends or not 0 <= children <= descendants < len(rows)-index:
            raise ValueError("无效的存档对象边界。")
        ends[index] = index + 1 + descendants
    stack = []
    for i, row in enumerate(rows):
        while stack and i >= stack[-1][1]:
            stack.pop()
        path = "/".join([name for name, _ in stack] + [row["name"]])
        if row["object"] != (i in ends):
            raise ValueError("存档对象索引不一致。")
        if i in ends:
            if len(stack) > 128 or (stack and ends[i] > stack[-1][1]):
                raise ValueError("存档对象超出父级边界。")
            stack.append((row["name"], ends[i]))
        else:
            raw = bytes.fromhex(row["raw_hex"])
            yield path, raw, raw[(-row["offset"]) % 4:]


def read_saved_fields(data, wanted):
    if data.lstrip().startswith(b"{"):
        tree = json.loads(data)
        result = {}
        for path in wanted:
            item = tree
            for name in path.split("/"):
                if not isinstance(item, dict) or name not in item:
                    break
                item = item[name]
            else:
                result[path] = item
        return result
    result = {}
    for path, raw, payload in binary_save_fields(data):
        if path in wanted:
            if wanted[path] == "bool" and raw in (b"\0", b"\1"):
                result[path] = raw == b"\1"
            else:
                if len(payload) < 4:
                    continue
                value, = struct.unpack_from("<I", payload)
                if wanted[path] == "u32" and len(payload) == 4:
                    result[path] = value
                elif wanted[path] == "string" and value == len(payload) - 4 and payload.endswith(b"\0"):
                    result[path] = payload[4:-1].decode("utf-8")
                elif wanted[path] == "u32s" and value * 4 == len(payload) - 4:
                    result[path] = [item for item, in struct.iter_unpack("<I", payload[4:])]
    return result


def file_id(path):
    stat = path.stat()
    return stat.st_mtime_ns, stat.st_size, stat.st_ino


def copy_in_memory(path):
    with path.open("rb") as stream:
        data = stream.read(32 * 1024 * 1024 + 1)
    if len(data) > 32 * 1024 * 1024:
        raise ValueError("存档大小超出解析范围。")
    return data
