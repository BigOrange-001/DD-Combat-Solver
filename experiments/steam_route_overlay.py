"""Show whole-battle routes for a Steam single-player campaign."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, suppress
import ctypes as C
from ctypes import wintypes as W
from datetime import datetime, timezone
import hashlib
import json
import mmap
import os
from pathlib import Path
from queue import SimpleQueue
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread
import time
from typing import NamedTuple
import winreg
import uuid
from zipfile import ZIP_DEFLATED, ZipFile

import storage_budget
from route_overlay012 import ASSETS, RouteServer, ROOT, SHARED, load_settings, read_settings
from route_hud_web import GameHud, RENDERER_WRITE_BUDGET, has_game_mapping
from run_bootstrap import no_redirect
from steam_combat_speed import CombatSpeed
from steam_route_auto import Playback, PlaybackReadError
from steam_farm_settlement import FarmSettlement
from steam_live_snapshot import (
    ENGINE_BUILD, IMAGE_SHA256, ROOT_RVA, SELECT_SKILL_PHASE, SELECT_TARGET_PHASE, STEAM_BUILDS,
    K, SoloMemory, captured_skill_use_count, read_decision, read_hero_turn,
    route_search_snapshot_key, running_darkest_images,
)
from steam_save_observer import (
    copy_in_memory, file_id, find_steam_game, raid_save_directory, read_saved_fields, select_folder, steam_install,
)

BUNDLED = getattr(sys, "frozen", False)
DATA_ROOT = Path(os.environ.get("LOCALAPPDATA", Path.home())) / "DD Combat Solver" if BUNDLED else ROOT
WORK = DATA_ROOT / "work/task012"
TMP = DATA_ROOT / "work/tmp"
BINARIES = ROOT / "work/task012" if BUNDLED else WORK
SETTINGS = WORK / "steam-route-settings-v2.json"
WEBVIEW_DATA = WORK / "steam-webview"
OVERLAY = BINARIES / "steam-overlay/DDRouteOverlay.exe"
LOCAL_WORKER = BINARIES / "steam-overlay/steam-route-worker.exe"
WORKER = LOCAL_WORKER if LOCAL_WORKER.is_file() else SHARED / "rust-target/release/steam-route-worker.exe"
HUD_DLL = BINARIES / "steam-hud/dbghelp.dll"
DECISION_SETTLE = .45
# A temporary input or UI change must not discard a running route search.
SEARCH_CHANGE_SETTLE = 2.0
PLAYBACK_SETTLE = .05
PLAYBACK_POLL = .02
FAST_INPUT_POLL = .005
FAST_EFFECT_SPEED = 100
FAST_INPUT_SPEED = 20
BOUNDARY_GRACE = .65


class WorkerExited(RuntimeError):
    pass


class SearchDecision(NamedTuple):
    snapshot: tuple
    settings: dict
    generation: int


def search_restart_details(before, after, requested, current):
    old_runtime, old_history, old_observation = before
    new_runtime, new_history, new_observation = after
    changes = {
        "observation": sorted(name for name in old_observation.keys() | new_observation.keys()
                              if name not in ("runtime_sha256", "history_sha256", "pass_button", "selection")
                              and old_observation.get(name) != new_observation.get(name)),
        "runtime_changed": old_runtime != new_runtime,
        "history_changed": old_history != new_history,
        "settings": sorted(name for name in requested.settings.keys() | current.settings.keys()
                           if requested.settings.get(name) != current.settings.get(name)),
    }
    rng = {}
    for name, offset in (("Battle", 28), ("Rules", 56)):
        expected = struct.unpack_from("<I", old_runtime, offset)[0]
        observed = struct.unpack_from("<I", new_runtime, offset)[0]
        if expected != observed:
            rng[name] = {"before": expected, "after": observed}
    return dict(changes, rng=rng, turn=new_observation["selection"],
                round=new_observation["battle"]["round"], cursor=new_observation["battle"]["cursor"])


def record_worker_exit(worker, scratch, request, observation, elapsed, storage_error):
    path = WORK / "steam-overlay/last-worker-exit.json"
    temporary = path.with_suffix(f".{os.getpid()}.tmp")
    try:
        with (scratch / "worker.stderr").open("rb") as stream:
            stream.seek(max(0, os.fstat(stream.fileno()).st_size - 8192))
            stderr = stream.read(8192).decode("utf-8", errors="replace")
        code = worker.returncode
        evidence = {
            "utc": datetime.now(timezone.utc).isoformat(),
            "worker_pid": worker.pid,
            "game_pid": request["pid"],
            "sequence": request["sequence"],
            "exit_code": code,
            "exit_code_hex": f"0x{code & 0xffffffff:08X}" if code is not None else None,
            "elapsed_seconds": round(elapsed, 3),
            "cancel_requested": (scratch / "cancel-route").exists(),
            "storage_error": storage_error,
            "stderr_tail": stderr,
            "runtime_sha256": observation.get("runtime_sha256"),
            "history_sha256": observation.get("history_sha256"),
            "settings": request["settings"],
        }
        no_redirect(path)
        no_redirect(temporary)
        try:
            temporary.write_text(json.dumps(evidence, ensure_ascii=False, indent=2), encoding="utf-8")
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)
    except (OSError, storage_budget.StorageLimitError) as error:
        print(f"无法保存求解退出日志：{error}", file=sys.stderr, flush=True)


FAILURE_LIMIT = 32
FAILURE_BYTES = 8192


def record_route_failure(path, kind, **details):
    """Keep a short, persistent history without copying battle snapshots."""
    temporary = path.with_suffix(f".{os.getpid()}.tmp")
    try:
        no_redirect(path)
        no_redirect(temporary)
        path.parent.mkdir(parents=True, exist_ok=True)
        previous = path.read_bytes().splitlines()[-(FAILURE_LIMIT - 1):] if path.exists() else []
        event = {"utc": datetime.now(timezone.utc).isoformat(), "kind": kind, **details}
        encoded = json.dumps(event, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        if len(encoded) > FAILURE_BYTES:
            event = {
                "utc": event["utc"], "kind": kind, "truncated": True,
                "reason": str(details.get("reason", ""))[:1024],
                "sequence": details.get("sequence"),
            }
            encoded = json.dumps(event, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        payload = b"\n".join([*previous, encoded]) + b"\n"
        storage_budget.batch(len(payload))
        try:
            temporary.write_bytes(payload)
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)
        return True
    except (OSError, ValueError, RuntimeError) as error:
        print(f"无法写入战斗求解日志：{error}", file=sys.stderr, flush=True)
        return False


def record_plan_assumptions(path, seen, pid, sequence, plan):
    for route in plan.get("routes", ()):
        for note in route.get("assumptions", ()):
            if note not in seen and record_route_failure(
                path, "prediction_assumption", pid=pid, sequence=sequence, reason=note,
            ):
                seen.add(note)


def record_plan_failure(path, pid, sequence, sample, result):
    reasons = list(dict.fromkeys(
        stop["reason"] for route in result.get("routes", ()) if (stop := route.get("stop"))
    ))
    loot_reasons = list(dict.fromkeys(
        route["loot_reason"] for route in result.get("routes", ())
        if route.get("coverage") == "complete" and route.get("loot_reason")
    ))
    if reason := result.get("solve", {}).get("loot_ranking_error"):
        loot_reasons.append(reason)
    status = result["status"]
    check = result.get("check", {})
    unknown = result.get("unknown_actions", ())
    difference = check.get("field") is not None or check.get("last") == "mismatch"
    capped = "round_limit" in result.get("solve", {})
    if not reasons and not loot_reasons and not unknown and not difference and (
            capped or status not in ("unavailable", "partial")):
        return
    battle = result.get("battle", {})
    report = dict(pid=pid, sequence=sequence, status=status, reason=result.get("status_reason"),
        turn={key: battle[key] for key in ("round", "cursor", "actor_guid") if key in battle},
        runtime_sha256=sample[2].get("runtime_sha256"), history_sha256=sample[2].get("history_sha256"),
        route_stops=reasons, loot_reasons=loot_reasons, unknown_actions=unknown,
        solve={key: result["solve"][key] for key in ("seconds", "timelines", "reused")
               if key in result.get("solve", {})},
        check=check if difference else None,
    )
    record_route_failure(path, "plan", **report)
    return report


def record_playback_capture(path, witnessed, pid, sequence, playback, phase, turn, error):
    reason = str(error)
    signature = (playback.stage, phase, reason)
    if signature not in witnessed and len(witnessed) < 8:
        witnessed.add(signature)
        record_route_failure(path, "playback_capture", pid=pid, sequence=sequence,
            reason=reason, phase=phase, stage=playback.stage, step=playback.index + 1, turn=turn)


def playback_profile(profile, cache=None):
    if profile is None:
        return {}
    try:
        game_path = profile / "persist.game.json"
        game_identity = file_id(game_path)
        saved_game = cache.get(game_path) if cache is not None else None
        game = saved_game[1] if saved_game and saved_game[0] == game_identity else copy_in_memory(game_path)
        raid_dir = raid_save_directory(profile, game)
        paths = [game_path, *(profile / f"persist.{name}.json" for name in ("roster", "upgrades", "town")),
                 raid_dir / "persist.raid.json", raid_dir / "persist.map.json"]

        def identities():
            return {path: file_id(path) for path in paths if path.is_file()}

        before = identities()
        if before.get(game_path) != game_identity:
            return {}
        data = {game_path: game}
        for path, identity in before.items():
            if path == game_path:
                continue
            prior = cache.get(path) if cache is not None else None
            data[path] = prior[1] if prior and prior[0] == identity else copy_in_memory(path)
        if before == identities():
            if cache is not None:
                cache.clear()
                cache.update((path, (identity, data[path])) for path, identity in before.items())
            return {path.relative_to(profile).as_posix(): raw for path, raw in data.items()}
    except (OSError, ValueError, struct.error):
        pass
    return {}


def record_playback_sample(path, before, after, profile, report, settings, rotate_to=None, before_profile=None):
    files = {}
    for label, sample in (("before", before), ("after", after)):
        if sample is None:
            continue
        runtime, history, observation = sample
        files[f"{label}/decision.i2"] = runtime
        files[f"{label}/decision.h2"] = history
        files[f"{label}/decision.json"] = json.dumps(observation, ensure_ascii=False).encode("utf-8")
    for label, saved in (("before", before_profile or {}), ("after", playback_profile(profile))):
        files.update((f"{label}/profile/{name}", payload) for name, payload in saved.items())
    files["mismatch.json"] = json.dumps({**report, "settings": settings}, ensure_ascii=False).encode("utf-8")
    storage_budget.batch(sum(map(len, files.values())) + 4096)
    temporary = path.with_suffix(f".{os.getpid()}.tmp")
    no_redirect(path)
    no_redirect(temporary)
    try:
        with ZipFile(temporary, "w", compression=ZIP_DEFLATED) as archive:
            for name, payload in files.items():
                archive.writestr(name, payload)
        if rotate_to is not None and path.exists():
            no_redirect(rotate_to)
            os.replace(path, rotate_to)
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def output(value):
    print(json.dumps(value, ensure_ascii=False), flush=True)


def active_profiles():
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Valve\Steam") as key:
        steam = Path(winreg.QueryValueEx(key, "SteamPath")[0])
    root = "base_root/"
    for game in (steam / "userdata").glob("*/262060/remote/profile_*/persist.game.json"):
        try:
            if read_saved_fields(copy_in_memory(game), {root + "inraid": "bool"}).get(root + "inraid") is not True:
                continue
        except (OSError, ValueError, struct.error):
            continue
        yield game.parent


def capture_profile_language(observation, profile):
    """A loaded raid may still contain names from the previous language."""
    if profile is None or observation.get("active_localization"):
        return
    try:
        raw = (profile.parent / "persist.options.json").read_text(encoding="utf-8-sig")
        language = json.loads(raw)["data"]["values"]["language"]
    except (OSError, ValueError, KeyError, TypeError):
        return
    if isinstance(language, str) and language.isascii() and language.isalpha() and language.islower():
        observation["active_localization"] = language


def find_profile(sample):
    _, _, observation = sample
    quest_id = observation["quest_id"]
    heroes = {actor["guid"] for actor in observation["actors"] if actor["native_hero"]}
    heroes.update(actor["guid"] for actor in observation["detached_heroes"])
    matches = []
    battle_path = "base_root/inbattle"
    quest_path = "base_root/raid_instance/id"
    party_path = "base_root/party/heroes"
    # The disk save can lag behind live RNG draws at the same decision point.
    for profile in active_profiles():
        try:
            game = copy_in_memory(profile / "persist.game.json")
            raid = copy_in_memory(raid_save_directory(profile, game) / "persist.raid.json")
            fields = read_saved_fields(raid, {battle_path: "bool", quest_path: "string", party_path: "u32s"})
        except (OSError, ValueError, struct.error):
            continue
        saved_heroes = fields.get(party_path)
        # Fallen heroes may still be present in the last written party.
        if (fields.get(battle_path) is True and quest_id and fields.get(quest_path) == quest_id
                and heroes and isinstance(saved_heroes, list)
                and all(type(guid) is int for guid in saved_heroes) and heroes.issubset(saved_heroes)):
            matches.append(profile)
    if len(matches) != 1:
        raise ValueError("无法自动对应当前战役存档。可用 --profile-dir 指定正在玩的存档槽。")
    return matches[0]


# Rust's mapped_reply writer uses the same window. Acknowledging a block
# transfers ownership back to the writer; @0 commits the complete UTF-8 reply.
REPLY_WINDOW = 1024 * 1024


def read_worker_reply(worker):
    data = bytearray()
    while True:
        line = worker.stdout.readline()
        if not line.endswith("\n"):
            return None  # EOF, including a partial final line. Collect the exit reason.
        if line.startswith("@"):
            size = line[1:-1]
            if size.isascii() and size.isdecimal() and len(size) <= len(str(REPLY_WINDOW)):
                count = int(size)
                if count == 0 and data:
                    return json.loads(data)
                if 0 < count <= REPLY_WINDOW:
                    data.extend(worker.reply_map[:count])
                    worker.stdin.write("+\n")
                    worker.stdin.flush()
                    continue
        elif not data:
            return json.loads(line)
        # A producer might be blocked waiting for an acknowledgement. Retire
        # the desynchronized worker before another decision can use its pipes.
        stop(worker)
        raise WorkerExited("战斗求解进程传回了无效的数据块。")


def run_worker(worker, scratch, sample, memory, sequence, profile, settings, previous_published,
               expected_checkpoints=(), verify_only=False, playback_interval=None, loot_updates=None,
               improved_route=None, playback_route_rank=None):
    runtime, history, observation = sample
    (scratch / "decision.i2").write_bytes(runtime)
    (scratch / "decision.h2").write_bytes(history)
    (scratch / "decision.json").write_text(json.dumps(observation, ensure_ascii=False), encoding="utf-8")
    request = dict(pid=memory.pid, sequence=sequence, snapshot=str(scratch),
                   profile=str(profile), settings=settings, previous_published=previous_published,
                   shared_route_prefixes=True)
    if expected_checkpoints:
        request["expected_checkpoints"] = expected_checkpoints
    if verify_only:
        request["verify_only"] = True
        request["playback_interval"] = playback_interval
    if playback_route_rank is not None:
        request["playback_route_rank"] = playback_route_rank
    started = time.monotonic()
    try:
        worker.stdin.write(json.dumps(request) + "\n")
        worker.stdin.flush()
        while (reply := read_worker_reply(worker)) is not None:
            status = reply["status"]
            loot_phase = {"snapshot_loot_search": "loot_search", "snapshot_loot_results": "loot_results"}.get(status)
            if loot_phase is None and status != "snapshot_improved_route":
                break
            if reply["sequence"] != sequence or verify_only:
                raise RuntimeError("搜索进度与当前请求不同。")
            if loot_phase is not None and loot_updates is not None:
                loot_updates.put(loot_phase)
            elif status == "snapshot_improved_route" and improved_route is not None:
                improved_route(reply["plan"])
    except BrokenPipeError:
        reply = None
    if reply is None:
        storage_error = None
        try:
            try:
                worker.wait(timeout=2)
            except subprocess.TimeoutExpired:
                stop(worker)
        except storage_budget.StorageLimitError as error:
            storage_error = str(error)
        record_worker_exit(worker, scratch, request, observation, time.monotonic() - started, storage_error)
        if storage_error is not None:
            raise storage_budget.StorageLimitError(storage_error)
        raise WorkerExited(f"战斗求解进程意外退出（退出码 {worker.returncode}）。")
    if reply["status"] in ("snapshot_route", "snapshot_checkpoint", "snapshot_checkpoint_miss", "snapshot_retry") and reply["sequence"] != sequence:
        raise RuntimeError("求解结果与当前请求不同。")
    if reply["status"] == "snapshot_route":
        routes = reply["plan"]["routes"]
        for route in routes[1:]:
            for field, count in route.pop("shared_prefix", {}).items():
                route[field] = routes[0][field][:count] + route[field]
    return reply


def running(memory):
    code = W.DWORD()
    return K.GetExitCodeProcess(memory.handle, C.byref(code)) and code.value == 259


def battle_boundary(memory):
    root, = memory.unpack("<Q", memory.base + ROOT_RVA)
    if not root:
        return None, 0
    phase, = memory.unpack("<I", root + 0x4B20)
    return root, phase


def preview_next_turn(visible, turn):
    if turn is None:
        return None
    battle = visible["battle"]
    current = battle["round"], battle["cursor"]
    observed = turn["round"], turn["cursor"]
    if observed < current or (observed == current and turn["actor_guid"] == battle["actor_guid"]):
        return None
    return turn


def stop(process):
    if process.poll() is None:
        process.terminate()
    process.wait(timeout=5)


def close_worker_pipes(worker):
    with suppress(BrokenPipeError):
        worker.stdin.close()
    worker.stdout.close()
    worker.reply_map.close()


# Budget only the new, owned worker. Keep RAM and commit available for the
# game and controller, and leave a separate margin for the worker to finish.
WORKER_SYSTEM_RESERVE_BYTES = 2 * 1024**3
WORKER_FINALIZE_RESERVE_BYTES = 1024**3


class MemoryStatus(C.Structure):
    _fields_ = [("length", W.DWORD), ("load", W.DWORD),
                ("total_physical", C.c_uint64), ("available_physical", C.c_uint64),
                ("total_commit", C.c_uint64), ("available_commit", C.c_uint64),
                ("total_virtual", C.c_uint64), ("available_virtual", C.c_uint64),
                ("available_extended_virtual", C.c_uint64)]


def worker_memory_limits():
    query = K.GlobalMemoryStatusEx
    query.argtypes = [C.POINTER(MemoryStatus)]
    query.restype = W.BOOL
    memory = MemoryStatus(length=C.sizeof(MemoryStatus))
    if not query(C.byref(memory)):
        raise C.WinError(C.get_last_error())
    available = min(memory.available_physical, memory.available_commit)
    hard = available - WORKER_SYSTEM_RESERVE_BYTES
    if hard < 512 * 1024**2:
        raise ValueError("可用内存不足，无法为游戏保留 2 GiB 缓冲。")
    soft = hard - min(WORKER_FINALIZE_RESERVE_BYTES, hard // 4)
    return soft, hard


def start_worker(game_root, scratch):
    soft, hard = worker_memory_limits()
    environment = dict(os.environ, DD_ROUTE_SEARCH_MEMORY_BYTES=str(soft),
                       DD_ROUTE_SYSTEM_RESERVE_BYTES=str(WORKER_SYSTEM_RESERVE_BYTES))
    name = r"Local\DDRouteReply-" + uuid.uuid4().hex
    environment["DD_ROUTE_REPLY_MAP"] = name
    reply_map = mmap.mmap(-1, REPLY_WINDOW, tagname=name)
    try:
        with (scratch / "worker.stderr").open("wb") as stderr:
            worker = subprocess.Popen(
                [str(WORKER), str(game_root)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr,
                text=True, encoding="utf-8", creationflags=subprocess.CREATE_NO_WINDOW,
                storage_expected_bytes=20_000_000,
                env=environment, process_memory_limit_bytes=hard,
            )
    except BaseException:
        reply_map.close()
        raise
    worker.reply_map = reply_map
    return worker


def final_cost(route):
    # Compare absolute end states, not remaining damage across two different turns.
    if route.get("coverage") != "complete" or not route.get("party_end"):
        return None
    party = route["party_end"]
    return (sum(h.get("alive") is False for h in party),
            round(sum(h["stress"] - h["hp"] for h in party), 1))


def mark_replan(plan, reference):
    if reference is not None:
        for route in plan.get("routes", ()):
            cost = final_cost(route)
            if cost is not None and cost > reference:
                route["worse"] = True


def publish_search_wait(server, visible=None, *, live_turn=None, stopped=False):
    """End the progress display while retaining a route for the same decision."""
    if visible is not None:
        server.publish(visible["status"], data=dict(
            visible, battle_progress=None, live_turn=live_turn, search_request=None,
            search_stopped=stopped))
    elif stopped:
        server.publish("idle", "搜索已中止。点「重算」从当前局面重新搜索。",
                       data={"search_stopped": True})
    else:
        server.publish("idle", "等待本场战斗的英雄行动。")


def run(memory, game_root, explicit_profile, *, probe, verify_window, hud=None):
    (WORK / "steam-overlay").mkdir(parents=True, exist_ok=True)
    TMP.mkdir(parents=True, exist_ok=True)
    no_redirect(WEBVIEW_DATA)
    saved_settings = load_settings(SETTINGS)
    failure_log = WORK / "steam-overlay/route-failures.jsonl"
    assumption_log = failure_log.with_name("prediction-assumptions.jsonl")
    restart_log = failure_log.with_name("search-restarts.jsonl")
    settlement = None if probe or verify_window else FarmSettlement(
        lambda kind, **details: record_route_failure(
            failure_log.with_name("farm-settlement.jsonl"), kind, **details))
    with TemporaryDirectory(dir=TMP, prefix="steam-route-") as name:
        scratch = Path(name)
        cancel = scratch / "cancel-route"
        worker = start_worker(game_root, scratch)
        server = overlay = None
        executor = ThreadPoolExecutor(max_workers=1)
        wake = Event()
        combat_speed = CombatSpeed(memory) if hud else None
        try:
            if not probe:
                server = RouteServer(SETTINGS, game_root=game_root, confirm_display=verify_window,
                                     request_frame=hud.repaint.set if hud else None,
                                     wake_controls=wake.set, allow_auto=hud is not None)
                Thread(target=server.serve_forever, daemon=True).start()
                if hud:
                    hud.start(server.url)
                else:
                    overlay = subprocess.Popen(
                        [str(OVERLAY), server.url, str(memory.pid), str(WEBVIEW_DATA)],
                        storage_expected_bytes=130_000_000, storage_defer_job_cleanup=True,
                    )
            pending = None
            pending_best_plan = None
            last_cost = search_reference = frozen_rank = None
            requested = None
            requested_sample = None
            completed = None
            verified_playback = None
            rejected_playback = None
            plan_witnesses = set()
            logged_assumptions = set()
            capture_witnesses = set()
            visible = None
            visible_sample = None
            preview_turn = None
            previous_published = None
            battle_root = None
            boundary_missing_since = None
            candidate = None
            candidate_since = None
            retry_decision = None
            checkpoint_retry_at = 0
            generation = 0
            generation_reason = None
            sequence = 0
            capture_timeout = saved_settings["search_seconds"] + saved_settings["loot_seconds"] + 45
            deadline = time.monotonic() + capture_timeout
            profile = explicit_profile
            profile_root = None
            profile_cache = {}
            warmed = None
            next_profile_scan = 0
            reported_hud = False
            capture_error_since = None
            last_capture_error = None
            playback = None
            start_request = None
            halted = None
            while running(memory) and (overlay is None or overlay.poll() is None):
                wake.clear()
                now = time.monotonic()
                if pending is not None:
                    while not pending_loot.empty():
                        loot_progress = pending_loot.get_nowait()
                command = server.take_control() if server is not None else None
                if command and command[0] in ("freeze", "adopt"):
                    kind, expected, route, _, _ = command
                    if (visible and visible.get("battle") == expected and preview_turn is None
                            and any(row is route for row in visible["routes"])
                            and (pending is None or visible is pending_best_plan)):
                        if pending is not None:
                            cancel.touch(exist_ok=True)
                            completed = requested
                        halted = None
                        visible = dict(visible, routes=[route], solve=dict(visible["solve"], shown=1),
                                       frozen=kind == "freeze", adopted=kind == "adopt")
                        last_cost = final_cost(route)
                        pending_best_plan = visible
                        server.publish(visible["status"], data=visible)
                    else:
                        server.set_auto(False, "局面已变化，请重新选择路线。")
                elif command and command[0] == "start":
                    start_request = command[1], command[2], battle_root, command[3], command[4]
                    server.set_auto(True, "正在确认所选路线…")
                elif command:
                    if start_request is not None:
                        start_request = None
                        server.set_auto(False, "已停止自动执行。")
                    if playback is not None:
                        hud.cancel_action()
                        playback = None
                        verified_playback = None
                        rejected_playback = None
                        combat_speed.restore()
                        server.set_auto(False, "已停止自动执行。")
                    if command[0] == "recalculate":
                        generation += 1
                        generation_reason = "recalculate"
                        halted = None
                        completed = visible = previous_published = preview_turn = None
                        publish_search_wait(server)
                    elif command[0] == "stop_search":
                        halted = requested if pending is not None else candidate
                        if pending is not None:
                            cancel.touch(exist_ok=True)
                        publish_search_wait(server, visible, live_turn=preview_turn,
                                            stopped=visible is None or visible is not pending_best_plan)
                if hud:
                    if hud.failure:
                        raise RuntimeError(f"游戏内界面无法加载：{hud.failure}")
                    if not reported_hud and hud.rendered():
                        print("Steam 游戏内面板已绘制。F8 显隐，透明度在面板设置里调节。", flush=True)
                        reported_hud = True
                if (probe or verify_window) and now >= deadline:
                    raise RuntimeError(f"未在 {capture_timeout} 秒内获得当前实机决策的求解结果。")
                decision = sample = None
                awaiting_verification = False
                hero_turn = None
                root, phase = None, None
                try:
                    root, phase = battle_boundary(memory)
                    if phase:
                        boundary_missing_since = None
                    elif boundary_missing_since is None:
                        boundary_missing_since = now
                    boundary_lost = not phase and now - boundary_missing_since >= BOUNDARY_GRACE
                    if (phase and root != battle_root) or (boundary_lost and battle_root is not None):
                        if battle_root is not None:
                            generation += 1
                            generation_reason = "battle_boundary"
                        if phase and playback is None and server is not None:
                            server.set_auto(False, None)
                        battle_root = root if phase else None
                        last_cost = search_reference = frozen_rank = None
                        halted = None
                        if server is not None:
                            server.reset_stall_rule(battle_root is not None)
                        visible = visible_sample = previous_published = completed = preview_turn = None
                        plan_witnesses.clear()
                        logged_assumptions.clear()
                        capture_witnesses.clear()
                    if server is not None:
                        if phase == 0 and server.stall_rule is not None:
                            server.reset_stall_rule(False)
                        elif phase and server.stall_rule is None:
                            server.reset_stall_rule(True)
                    if phase in (SELECT_SKILL_PHASE, SELECT_TARGET_PHASE):
                        if playback is not None:
                            hero_turn = playback.read_turn(memory, root, phase)
                        elif visible is not None:
                            hero_turn = read_hero_turn(memory, root, phase)
                        if server is not None and visible is not None:
                            turn = preview_next_turn(visible, hero_turn)
                            if turn is not None and turn != preview_turn:
                                preview_turn = turn
                                server.publish(visible["status"], data=dict(
                                    visible, battle_progress="checking" if pending is None or requested_playback
                                    else loot_progress or "planning",
                                    live_turn=preview_turn,
                                    search_request=sequence if pending is not None and not requested_playback else None))
                        # A pending verifier owns its snapshot. The completion callback wakes us;
                        # capture again before consuming its answer or dispatching another action.
                        awaiting_verification = (playback is not None and server.settings["fast_finish"]
                            and pending is not None and not pending.done() and requested_playback is playback
                            and requested_position == (playback.index, playback.stage)
                            and requested.generation == generation and root == playback.root
                            and hero_turn is not None and not hero_turn.get("friendly_refusal")
                            and hero_turn["round"] == requested_sample[2]["battle"]["round"]
                            and hero_turn["cursor"] == requested_sample[2]["battle"]["cursor"]
                            and hero_turn["actor_guid"] == requested_sample[2]["selection"]["actor_guid"]
                            and phase == requested_sample[2]["selection"]["phase"]
                            and hero_turn["selected_skill"] == requested_sample[2]["selection"]["selected_skill"])
                        if not awaiting_verification and (playback is None or start_request is not None
                                or not playback.wait_for_native_action(hero_turn)):
                            needs_pass = playback is None or playback.needs_pass_button()
                            returning = (playback is not None and server.settings["fast_finish"]
                                         and pending is not None and pending.done() and requested_playback is playback
                                         and requested_position == (playback.index, playback.stage)
                                         and requested.generation == generation and root == playback.root)
                            sample = read_decision(memory, pass_button=needs_pass,
                                                   verified_input=requested_sample if returning else None)
                            if struct.unpack_from("<Q", sample[0], 40)[0] != battle_root:
                                raise ValueError("读取期间战斗发生变化。")
                            selected = sample[2]["selection"]
                            if not sample[2]["selected_hero_ready"]:
                                raise ValueError("采集时英雄行动点还未就绪。")
                            if playback is not None or start_request is not None:
                                if selected["phase"] != phase:
                                    raise ValueError("采集时英雄行动点还未就绪。")
                                observed_turn = hero_turn
                                hero_turn = {
                                    "round": sample[2]["battle"]["round"],
                                    "cursor": sample[2]["battle"]["cursor"],
                                    "actor_guid": selected["actor_guid"],
                                    "selected_skill": selected["selected_skill"],
                                    "skill_use_count": captured_skill_use_count(sample[1]),
                                }
                                if (playback is not None and playback.same_turn(observed_turn, hero_turn)
                                        and observed_turn.get("friendly_refusal")):
                                    hero_turn["friendly_refusal"] = True
                                if playback is not None and needs_pass:
                                    button = sample[2]["pass_button"]
                                    if not button or not button["enabled"] or button["selected_index"] != -1:
                                        raise ValueError("跳过回合按钮暂未通过采集核对。")
                            settings = read_settings(server.settings if server else saved_settings)
                            settings.pop("combat_speed")
                            settings.pop("fast_finish")
                            settings.pop("pause_on")
                            default_reinforcements = settings.pop("default_reinforcements")
                            stall_rule = server.stall_rule if server is not None else None
                            avoid_reinforcements = (
                                stall_rule["enabled"] if stall_rule is not None else not default_reinforcements
                            )
                            if avoid_reinforcements:
                                settings["avoid_stall_reinforcements"] = True
                            if explicit_profile is None and root != profile_root:
                                profile = find_profile(sample)
                                profile_root = root
                            capture_profile_language(sample[2], profile)
                            key = route_search_snapshot_key(sample, loot_preview=settings["loot_preview"],
                                                            verify_playback=playback is not None)
                            decision = SearchDecision(key, settings, generation)
                    elif probe:
                        raise ValueError("等待单机战役的英雄选择技能或目标。")
                    elif phase and visible is not None and (pending is None or requested_playback is not None):
                        server.publish(visible["status"], data=dict(
                            visible, battle_progress="resolving", live_turn=preview_turn))
                    elif battle_root is None:
                        server.publish("idle", "等待单机战役的英雄行动。")
                    elif phase and pending is None and completed is None and halted is None:
                        server.publish("idle", "等待本场战斗的英雄行动。")
                    capture_error_since = last_capture_error = None
                except (OSError, ValueError, struct.error) as error:
                    if probe:
                        raise ValueError(str(error)) from error
                    if playback is not None:
                        record_playback_capture(failure_log, capture_witnesses, memory.pid, sequence,
                                                playback, phase, hero_turn, error)
                    if capture_error_since is None:
                        capture_error_since = now
                    if now - capture_error_since >= 2:
                        reason = str(error)
                        if reason != last_capture_error:
                            record_route_failure(failure_log, "capture", pid=memory.pid, reason=reason, phase=phase)
                            last_capture_error = reason
                        if playback is None and (pending is None or pending.done()):
                            server.publish("unavailable", reason)
                if pending is None and worker.poll() is None:
                    hint = profile if explicit_profile or decision is not None else None
                    if hint is None and warmed is None and now >= next_profile_scan:
                        next_profile_scan = now + 2
                        try:
                            active = list(active_profiles())
                            hint = active[0] if len(active) == 1 else None
                        except OSError:
                            pass
                    if hint is not None and hint != warmed:
                        try:
                            worker.stdin.write(json.dumps({"prewarm_profile": str(hint)}) + "\n")
                            worker.stdin.flush()
                            warmed = hint
                        except (OSError, ValueError):
                            pass
                observed_at = time.monotonic()
                if not awaiting_verification and decision != candidate:
                    candidate, candidate_since = decision, observed_at
                if start_request is not None:
                    expected, route, requested_root, scope, pause_on = start_request
                    try:
                        if battle_root != requested_root or preview_turn is not None:
                            raise ValueError("当前行动已更换，请重新选择路线。")
                        if decision is not None and hero_turn is not None:
                            source = expected["decision_id"]
                            if (not Playback.same_turn(hero_turn, expected) or visible is None
                                    or visible["battle"]["decision_id"] != source
                                    or not any(row is route for row in visible["routes"])
                                    or tuple(server.settings["pause_on"]) != pause_on):
                                raise ValueError("当前行动已更换，请重新选择路线。")
                            playback = Playback(route, root, decision.settings["search_seconds"],
                                                decision.settings["supply_policy"],
                                                profile_snapshot=lambda: playback_profile(profile, profile_cache),
                                                source_decision=source, scope=scope, pause_on=pause_on)
                            last_cost = final_cost(route)
                            visible = dict(visible, routes=[route], solve=dict(visible["solve"], shown=1))
                            server.publish(visible["status"], data=visible)
                            halted = None
                            start_request = None
                            server.set_auto(True, playback.progress())
                    except (KeyError, ValueError) as error:
                        start_request = None
                        server.set_auto(False, str(error))
                expected_checkpoints = playback.expected_checkpoints(hero_turn, phase) if playback else []
                playback_position = (playback.index, playback.stage) if playback else None
                decision_age = observed_at - candidate_since if decision is not None else 0
                settled = decision is not None and decision_age >= DECISION_SETTLE
                stable = decision is not None and (bool(expected_checkpoints) or settled
                    or (playback is not None and decision_age >= PLAYBACK_SETTLE))
                if pending is not None:
                    restart_reason = None
                    if generation != requested.generation:
                        restart_reason = generation_reason
                    elif requested_playback is not playback or requested_position != playback_position:
                        restart_reason = "playback_changed"
                    elif decision is not None and decision != requested and (
                            stable if requested_playback is not None else decision_age >= SEARCH_CHANGE_SETTLE):
                        restart_reason = "decision_changed"
                    superseded = restart_reason is not None
                    if superseded and not cancel.exists():
                        cancel.touch()
                        if requested_playback is None:
                            details = search_restart_details(requested_sample, sample, requested, decision) \
                                if restart_reason == "decision_changed" else {}
                            record_route_failure(restart_log, "search_restart", pid=memory.pid,
                                                 sequence=sequence, reason=restart_reason, **details)
                    if (server is not None and requested_playback is None and not superseded
                            and decision == requested and halted != decision and not cancel.exists()
                            and not pending_improvements.empty()):
                        while not pending_improvements.empty():
                            pending_best_plan = pending_improvements.get_nowait()
                        if not pending.done():
                            visible = pending_best_plan
                            mark_replan(visible, search_reference)
                            visible_sample = requested_sample
                            previous_published = visible["battle"]["decision_id"]
                            preview_turn = None
                            record_plan_assumptions(assumption_log, logged_assumptions, memory.pid, sequence, visible)
                            server.publish("ready", data=dict(visible, battle_progress=loot_progress or "refining",
                                                             search_request=sequence))
                    if (server is not None and decision == requested and not cancel.exists()
                            and loot_progress is not None and loot_progress_shown != loot_progress
                            and not pending.done()):
                        loot_progress_shown = loot_progress
                        data = dict(visible or {}, battle_progress=loot_progress, live_turn=preview_turn,
                                    search_request=sequence)
                        server.publish(visible["status"] if visible else "computing", data=data)
                    if pending_deadline is not None and not pending.done() and now >= pending_deadline:
                        pending_timeout_reason = f"导入或路线搜索超过 {pending_timeout} 秒。"
                        pending_deadline = None
                        cancel.touch(exist_ok=True)
                        if server is not None and requested_playback is None and not superseded:
                            server.publish("unavailable", pending_timeout_reason)
                        stop(worker)
                    cancelled = cancel.exists()
                    if (server is not None and requested_playback is None and not pending_timeout_reason
                            and cancelled):
                        manual_stop = halted == requested and not superseded
                        current_route = visible if manual_stop or not superseded and decision == requested else None
                        publish_search_wait(server, current_route, live_turn=preview_turn,
                                            stopped=manual_stop and (current_route is None
                                                or current_route is not pending_best_plan))
                    # Keep a finished reply through a brief capture gap, but
                    # drain cancelled requests even when no decision is available.
                    if pending.done() and (decision == requested or superseded or cancelled):
                        try:
                            reply = pending.result()
                            if requested_playback is not None:
                                if (requested_playback is playback and requested_position == playback_position
                                        and decision == requested
                                        and (not cancel.exists() or pending_timeout_reason)):
                                    if reply["status"] == "snapshot_checkpoint":
                                        verified_playback = (decision, playback, playback_position, reply["checkpoint"])
                                        previous_published = reply["checkpoint"]["battle"].get(
                                            "decision_id", previous_published)
                                    elif reply["status"] == "snapshot_retry":
                                        if reply.get("reason") and retry_decision == requested:
                                            rejected_playback = (decision, playback, playback_position, reply)
                                        else:
                                            if reply.get("reason"):
                                                retry_decision = requested
                                            checkpoint_retry_at = now + DECISION_SETTLE
                                    else:
                                        rejected_playback = (decision, playback, playback_position, reply)
                                result = None
                            else:
                                result = reply.get("plan") or {"status": "unavailable", "status_reason": reply["reason"]}
                        except WorkerExited as error:
                            if requested_playback is not None:
                                if not superseded and decision == requested:
                                    rejected_playback = (decision, playback, playback_position,
                                                         {"reason": pending_timeout_reason or str(error)})
                                result = None
                            elif (decision == requested and not cancel.exists() and retry_decision != requested
                                  and pending_best_plan is None):
                                retry_decision = requested
                                print(f"{error} 正在为当前决策重试一次。", file=sys.stderr, flush=True)
                                result = None
                            else:
                                result = {"status": "unavailable", "status_reason": str(error)}
                        except (OSError, ValueError, RuntimeError, KeyError) as error:
                            if requested_playback is not None:
                                if not superseded and decision == requested:
                                    rejected_playback = (decision, playback, playback_position, {"reason": str(error)})
                                result = None
                            else:
                                result = {"status": "unavailable", "status_reason": str(error)}
                        pending = None
                    else:
                        result = None
                    if (result is not None and decision == requested and decision != halted
                            and (not cancel.exists() or pending_timeout_reason)):
                        completed = decision
                        if pending_timeout_reason:
                            result = {"status": "unavailable", "status_reason": pending_timeout_reason}
                        if result["status"] != "ready" and pending_best_plan is not None:
                            result = pending_best_plan
                        if result.get("routes"):
                            mark_replan(result, search_reference)
                            first = result["routes"][0]
                            if frozen_rank is not None and first.get("continued_from") == frozen_rank:
                                result["frozen"] = True
                            last_cost = final_cost(first)
                        if probe:
                            output(result)
                            return 0 if result["status"] == "ready" else 4
                        record_plan_assumptions(assumption_log, logged_assumptions, memory.pid, sequence, result)
                        report = record_plan_failure(failure_log, memory.pid, sequence, requested_sample, result)
                        if report is not None:
                            reasons = tuple(sorted({r for r in report["unknown_actions"] if r.startswith("无法预测")} | set(report["loot_reasons"])
                                                   | {r for r in report["route_stops"] if r.startswith("无法预测")}))
                            field = (report["check"] or {}).get("field")
                            signature = (report["reason"], reasons, field.split("（", 1)[0] if field else None)
                            if (any(signature) and signature not in plan_witnesses and len(plan_witnesses) < 8):
                                try:
                                    record_playback_sample(failure_log.with_name(f"plan-witness-{sequence % 8}.zip"),
                                                           visible_sample if field else None,
                                                           requested_sample, profile, report, decision.settings)
                                    plan_witnesses.add(signature)
                                except (OSError, ValueError, storage_budget.StorageLimitError) as error:
                                    print(f"无法保存预测失败快照：{error}", file=sys.stderr, flush=True)
                        server.publish(result["status"], data=result)
                        visible = result if result.get("routes") else None
                        visible_sample = requested_sample if visible is not None else None
                        preview_turn = None
                        previous_published = result["battle"]["decision_id"] if visible is not None else None
                playback_key = (decision, playback, playback_position)
                checkpoint_plan = (verified_playback[3] if verified_playback is not None
                                   and verified_playback[:3] == playback_key else None)
                waiting_for_action = playback is not None and playback.wait_for_native_action(hero_turn)
                rejection = (rejected_playback[3] if rejected_playback is not None
                             and rejected_playback[:3] == playback_key else None)
                verify_only = playback is not None
                if halted is not None and decision == halted:
                    publish_search_wait(server, visible, live_turn=preview_turn,
                                        stopped=visible is None or visible is not pending_best_plan)
                elif (stable and (verify_only or decision != completed) and checkpoint_plan is None
                      and rejection is None and not waiting_for_action
                      and (not verify_only or now >= checkpoint_retry_at)):
                    if pending is None:
                        if worker.poll() is not None:
                            close_worker_pipes(worker)
                            worker = start_worker(game_root, scratch)
                            warmed = None
                        sequence += 1
                        requested = decision
                        requested_sample = sample
                        requested_playback = playback
                        requested_position = playback_position
                        if not verify_only:
                            search_reference = last_cost
                            frozen_rank = (visible["routes"][0]["rank"] if visible and visible.get("frozen")
                                           and previous_published == visible["battle"]["decision_id"] else None)
                        if retry_decision != requested:
                            retry_decision = None
                        cancel.unlink(missing_ok=True)
                        pending_loot = SimpleQueue()
                        pending_improvements = SimpleQueue()
                        pending_best_plan = None
                        loot_progress = loot_progress_shown = None

                        def improved_route(plan, inbox=pending_improvements):
                            inbox.put(plan)
                            wake.set()

                        args = (worker, scratch, sample, memory, sequence, profile, decision.settings,
                                previous_published, expected_checkpoints, verify_only,
                                playback.replay_interval(hero_turn) if verify_only else None,
                                pending_loot, improved_route,
                                (playback.rank if previous_published == playback.source_decision else None)
                                if verify_only else frozen_rank)
                        pending = executor.submit(run_worker, *args)
                        pending.add_done_callback(lambda _: wake.set())
                        pending_timeout = decision.settings["search_seconds"] + decision.settings["loot_seconds"] + 30
                        pending_deadline = None if verify_only else time.monotonic() + pending_timeout
                        pending_timeout_reason = None
                        if visible is None and server is not None:
                            server.publish("computing", "正在搜索从当前英雄开始的战斗路线",
                                           data={"search_request": sequence})
                        elif visible is not None:
                            server.publish(visible["status"], data=dict(
                                visible, battle_progress="checking" if verify_only else "planning",
                                live_turn=preview_turn, search_request=None if verify_only else sequence))
                elif not verify_only and decision is not None and decision == completed and visible is not None:
                    server.publish(visible["status"], data=visible)
                elif checkpoint_plan is not None and visible is not None:
                    server.publish(visible["status"], data=dict(
                        visible, battle_progress=None, live_turn=preview_turn))
                if combat_speed is not None and playback is None:
                    combat_speed.restore()
                finished_route = None
                fast_finish = playback is not None and server.settings["fast_finish"]
                input_phase = phase in (SELECT_SKILL_PHASE, SELECT_TARGET_PHASE)
                if playback is not None:
                    playback.pause_on = server.settings["pause_on"]
                    try:
                        can_accelerate = (phase and root == playback.root
                                          and playback.stage != "manual_item" and not playback.manual_boss_target)
                        speed = server.settings["combat_speed"]
                        if fast_finish:
                            resolving = (playback.stage == "settling" and
                                         (hero_turn is None or not playback.settlement_observed(hero_turn)))
                            speed = FAST_INPUT_SPEED if input_phase and not resolving else FAST_EFFECT_SPEED
                        combat_speed.update(speed, root if can_accelerate else None)
                        if fast_finish:
                            elapsed = hud.target_duration_ms()
                            if elapsed is not None:
                                playback.last_target_ms = elapsed
                        if rejection is not None and settled:
                            difference = playback.checkpoint_difference(
                                hero_turn, rejection.get("actual"), expected_checkpoints, rejection.get("reason"))
                            if difference["reason"] == "inventory_changed":
                                message = "战斗补给数量已变化，正在按当前背包重新规划。"
                            else:
                                playback.mismatch = difference
                                message = f'{rejection.get("reason") or "当前行动点校验未通过"}，自动执行已暂停。'
                        else:
                            message = None if phase is None else playback.tick(
                                memory, hud, root, phase, now, sample if decision else None, checkpoint_plan, fast_finish)
                            # TARGET/PASS is now queued. Accelerate its first animation frame
                            # without waiting another controller poll for a phase transition.
                            if (fast_finish and can_accelerate and speed == FAST_INPUT_SPEED
                                    and message is None and playback.stage == "settling" and playback.pending
                                    and not playback.manual_boss_target):
                                combat_speed.update(FAST_EFFECT_SPEED, root)
                    except PlaybackReadError as error:
                        record_playback_capture(failure_log, capture_witnesses, memory.pid, sequence,
                                                playback, phase, hero_turn, error)
                        message = None
                    except (OSError, ValueError, KeyError, StopIteration, struct.error) as error:
                        message = str(error) or "自动执行无法确认当前游戏状态。"
                    if message:
                        combat_speed.restore()
                        if message == "已执行路线的最后一步。" and playback.root == root:
                            finished_route = playback.route
                        if not playback.planned_stop and message not in ("已执行路线的最后一步。", "已停止自动执行。", "战斗补给数量已变化，正在按当前背包重新规划。"):
                            record_route_failure(
                                failure_log, "playback", pid=memory.pid, sequence=sequence,
                                reason=message, route=playback.rank, step=playback.index + 1,
                                phase=phase, action=playback.actions[min(playback.index, len(playback.actions) - 1)][1]["id"],
                                route_stop=playback.route.get("stop"), check=playback.mismatch,
                            )
                        if playback.mismatch is not None:
                            try:
                                storage_budget.batch(16_384)
                                diagnostic = WORK / "steam-overlay/last-auto-mismatch.json"
                                no_redirect(diagnostic)
                                report = {"utc": datetime.now(timezone.utc).isoformat(),
                                          **playback.mismatch}
                                diagnostic.write_text(json.dumps(report, ensure_ascii=False), encoding="utf-8")
                                slots = [diagnostic.with_name(f"auto-mismatch-{index}.zip")
                                         for index in range(4)]
                                for slot in slots:
                                    no_redirect(slot)
                                oldest = min(slots, key=lambda slot: slot.stat().st_mtime_ns
                                             if slot.exists() else 0)
                                record_playback_sample(
                                    diagnostic.with_suffix(".zip"), playback.last_action_sample,
                                    sample if decision else None, profile, report,
                                    decision.settings if decision else None, rotate_to=oldest,
                                    before_profile=playback.last_action_profile,
                                )
                            except (OSError, ValueError, storage_budget.StorageLimitError) as error:
                                print(f"无法保存自动执行对拍摘要：{error}", file=sys.stderr, flush=True)
                        hud.cancel_action()
                        if playback.planned_stop:
                            completed = halted = visible = preview_turn = None
                            server.publish("computing", "核对下一行动点")
                        if rejection is not None or playback.mismatch is not None:
                            # Stop issuing commands, then search again from the observed state.
                            halted = completed = previous_published = None
                            if pending is not None and requested_playback is playback:
                                cancel.touch(exist_ok=True)
                        playback = None
                        verified_playback = None
                        rejected_playback = None
                        server.set_auto(False, message)
                    else:
                        if playback.stage == "manual_item" or playback.manual_boss_target:
                            combat_speed.restore()
                        if (fast_finish and playback.stage != "manual_item" and not playback.manual_boss_target
                                and playback.select_retry_deadline is None):
                            round_no = playback.actions[playback.index][0]["round"]
                            timing = (f" · 上次点目标到可出手 {playback.last_target_ms:.1f} ms"
                                      if playback.last_target_ms is not None else "")
                            server.set_auto(True, f"飞速打完 · 第 {round_no} 回合{timing}")
                        else:
                            server.set_auto(True, playback.progress(hero_turn))
                if settlement is not None:
                    try:
                        settlement.observe(memory, root, phase, profile, sample, finished_route, visible, now)
                    except (OSError, ValueError, KeyError, struct.error, storage_budget.StorageLimitError) as error:
                        settlement.note_error(error, now)
                if verify_window and completed == decision and decision is not None and pending is None:
                    with server.lock:
                        published = server.plan
                        displayed = server.displayed == published["seq"]
                    if displayed:
                        output({"renderer_displayed": True, "status": published["status"],
                                "recommendation_displayed": bool(published.get("routes"))})
                        return 0 if published["status"] == "ready" else 4
                poll = PLAYBACK_POLL if playback is not None else .15
                if (fast_finish and input_phase and playback is not None and pending is None
                        and playback.stage in ("selecting", "targeting") and not playback.manual_boss_target):
                    poll = FAST_INPUT_POLL
                wake.wait(poll)
            return (overlay.returncode or 0) if overlay else (0 if hud else 4)
        finally:
            if combat_speed is not None and running(memory):
                try:
                    combat_speed.restore()
                except (OSError, ValueError) as error:
                    print(f"无法恢复游戏时间倍率：{error}", file=sys.stderr, flush=True)
            try:
                stop(worker)
            except storage_budget.StorageLimitError as error:
                print(str(error), file=sys.stderr, flush=True)
            executor.shutdown()
            close_worker_pipes(worker)
            if overlay is not None:
                stop(overlay)
            if server is not None:
                server.shutdown()
                server.server_close()


def matching_games(exe):
    return [pid for pid, path in running_darkest_images() if Path(path) == exe]


@contextmanager
def hud_session_lock(lock):
    no_redirect(lock)
    lock.parent.mkdir(parents=True, exist_ok=True)
    # Earlier launchers used an empty marker without holding a handle.
    if lock.exists() and has_game_mapping():
        raise RuntimeError("已有战斗求解器会话。请先退出旧版求解器和游戏，再启动新版。")

    create_file = K.CreateFileW
    create_file.argtypes = (W.LPCWSTR, W.DWORD, W.DWORD, C.c_void_p, W.DWORD, W.DWORD, W.HANDLE)
    create_file.restype = W.HANDLE
    delete_access = 0x00010000
    open_always = 4
    delete_on_close = 0x04000000
    handle = create_file(str(lock), delete_access, 0, None, open_always, delete_on_close, None)
    if handle == C.c_void_p(-1).value:
        error = C.get_last_error()
        if error in (32, 303):  # Sharing violation or delete pending.
            raise RuntimeError("战斗求解器已在运行。请使用已打开的实例。")
        raise C.WinError(error)
    try:
        yield
    finally:
        K.CloseHandle(handle)


def run_hud(exe, folder, profile, steam_build):
    lock = WORK / "steam-hud/session.lock"
    with hud_session_lock(lock):
        return run_locked_hud(exe, folder, profile, steam_build, lock.parent)


def run_locked_hud(exe, folder, profile, steam_build, hud_dir):
    already_running = matching_games(exe)
    target = exe.with_name(HUD_DLL.name)
    no_redirect(target)
    data = HUD_DLL.read_bytes()
    if target.exists() and target.read_bytes() != data:
        raise RuntimeError("游戏已安装另一个 dbghelp.dll，请先保留并处理已有加载器。")
    if already_running and (len(already_running) != 1 or not target.is_file() or not has_game_mapping()):
        raise RuntimeError("请正常退出 Steam 游戏，再运行游戏内面板启动器。")
    hud = None
    try:
        hud = GameHud(WORK, SHARED / "task012/hud-python")
        if not target.exists():
            with target.open("xb") as destination:
                destination.write(data)
        if not already_running:
            os.startfile("steam://run/262060")
            print("正在启动 Steam 版暗黑地牢。", flush=True)
        deadline = time.monotonic() + 40
        boot_error = None
        while time.monotonic() < deadline:
            matches = matching_games(exe)
            if len(matches) == 1:
                try:
                    memory = SoloMemory(matches[0], exe, steam_build)
                except (OSError, ValueError) as error:
                    boot_error = error
                else:
                    try:
                        (hud_dir / "last-launch.json").write_text(json.dumps({
                            "steam_build": memory.steam_build, "engine_build": ENGINE_BUILD, "exe_sha256": IMAGE_SHA256,
                            "dll_sha256": hashlib.sha256(data).hexdigest(), "pid": memory.pid,
                            "dlc": sorted(p.name for p in folder.glob("dlc/*") if p.is_dir()),
                            "launch": "steam://run/262060", "profile": str(profile) if profile else "auto",
                        }, ensure_ascii=False), encoding="utf-8")
                        return run(memory, folder, profile, probe=False, verify_window=False, hud=hud)
                    finally:
                        memory.close()
            time.sleep(.25)
        if boot_error:
            raise RuntimeError(f"Steam 游戏初始化检查未通过：{boot_error}")
        raise RuntimeError("Steam 未启动已登记的 64 位游戏进程。")
    finally:
        if hud:
            hud.close()
        if not matching_games(exe) and target.is_file() and target.read_bytes() == data:
            target.unlink()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--game-dir", type=Path)
    parser.add_argument("--profile-dir", type=Path)
    parser.add_argument("--check", action="store_true", help="检查依赖和兼容的游戏安装，不启动游戏")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--probe", action="store_true", help="求解当前决策并输出 JSON")
    modes.add_argument("--verify-window", action="store_true", help="取得悬浮窗实显确认后退出")
    modes.add_argument("--in-game", action="store_true", help="启动 Steam 单机版和游戏内面板")
    args = parser.parse_args(argv)
    settings = json.loads((ROOT / "steam-observer.json").read_text(encoding="utf-8-sig"))
    configured = args.game_dir or settings["game_dir"]
    if configured:
        folder = Path(configured).resolve(strict=True)
    else:
        folder = find_steam_game(STEAM_BUILDS, IMAGE_SHA256)
        if folder is None:
            if args.check:
                raise ValueError("找不到 Steam 库里的《暗黑地牢》。")
            folder = select_folder("选择 Steam 游戏的 DarkestDungeon 目录")
        else:
            print(f"找到 Steam 游戏：{folder}", flush=True)
    exe, steam_build = steam_install(folder, STEAM_BUILDS, IMAGE_SHA256)
    assets = (HUD_DLL,) if args.in_game else () if args.probe else (OVERLAY,)
    for path in (WORKER, ASSETS / "index.html", *assets):
        if not path.is_file():
            raise ValueError(f"缺少已构建的运行文件 {path}")
    profile = args.profile_dir or settings["profile_dir"]
    profile = Path(profile).resolve(strict=True) if profile else None
    if args.check:
        if args.in_game:
            from route_hud_web import EDGE
            if not EDGE.is_file():
                raise ValueError("找不到 Microsoft Edge。")
            __import__("PIL.Image")
            __import__("websocket")
        print(f"Steam {steam_build} · 引擎 {ENGINE_BUILD} · 游戏版本与运行文件检查通过。")
        return 0
    if BUNDLED:
        storage_budget.ROOT = DATA_ROOT
        storage_budget.WORK = DATA_ROOT / "work"
    storage_budget.install()
    storage_budget.batch(RENDERER_WRITE_BUDGET + 50_000_000 if args.in_game else 155_000_000)
    if args.in_game:
        return run_hud(exe, folder, profile, steam_build)
    matches = matching_games(exe)
    if len(matches) != 1:
        raise ValueError("请先打开所选 Steam 游戏。需要找到唯一的正在运行的进程。")
    memory = SoloMemory(matches[0], exe, steam_build)
    try:
        print(f"Steam {steam_build} · 引擎 {ENGINE_BUILD} · {IMAGE_SHA256}", file=sys.stderr, flush=True)
        return run(memory, folder, profile, probe=args.probe, verify_window=args.verify_window)
    finally:
        memory.close()


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except KeyboardInterrupt:
        pass
    except (OSError, ValueError, RuntimeError, KeyError, ImportError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
