"""Local HTTP host and settings for the Steam route panel."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import sys
from threading import Condition, Lock
import time
from urllib.parse import unquote, urlsplit

from route_names_zh import active_mod_roots, combat_names, mod_names
from run_bootstrap import no_redirect

ROOT = Path(sys._MEIPASS) if getattr(sys, "frozen", False) else Path(__file__).resolve().parents[1]
SHARED = ROOT / "work"
ASSETS = ROOT / "experiments/route_overlay"

PAUSE_REASONS = {"death": "阵亡", "door": "进入死门", "affliction": "折磨", "worse": "重算后战损增加"}
DEFAULTS = {"reverse_targets": None, "reverse_courtyard": False, "loot_preview": False, "prefer_blood": False, "max_routes": 3, "search_width": 1,
            "pause_on": list(PAUSE_REASONS), "loot_budget": None,
            "search_seconds": 60, "loot_seconds": 5, "supply_policy": {}, "heirloom_priority": [], "combat_speed": None, "fast_finish": False,
            "default_reinforcements": True, "farm_segmented_search": True, "round_limit": None}
SETTINGS_BYTES = 65536
SEARCH_KEYS = DEFAULTS.keys() - {"pause_on", "fast_finish", "combat_speed", "default_reinforcements"}


def read_settings(value):
    if not isinstance(value, dict) or set(value) - DEFAULTS.keys() - {"courtyard_loot_tail"}:
        raise ValueError("设置字段无效")
    value = dict(DEFAULTS, **value)
    # Accept profiles saved before courtyard drops joined the common search.
    value.pop("courtyard_loot_tail", None)
    pauses = value["pause_on"]
    if not isinstance(pauses, list) or any(type(k) is not str or k not in PAUSE_REASONS for k in pauses):
        raise ValueError("暂停条件无效")
    value["pause_on"] = [k for k in PAUSE_REASONS if k in pauses]
    budget = value["loot_budget"]
    if budget is not None and (not isinstance(budget, dict) or set(budget) != {"hp", "stress", "rounds"}
            or any(type(n) is not int or not 0 <= n <= maximum for n, maximum in
                   ((budget["hp"], 100), (budget["stress"], 200), (budget["rounds"], 20)))):
        raise ValueError("战利品预算无效")
    if (type(value["loot_preview"]) is not bool
            or type(value["fast_finish"]) is not bool
            or type(value["reverse_courtyard"]) is not bool
            or type(value["prefer_blood"]) is not bool
            or type(value["default_reinforcements"]) is not bool
            or type(value["farm_segmented_search"]) is not bool
            or type(value["max_routes"]) is not int or not 1 <= value["max_routes"] <= 10):
        raise ValueError("路线设置无效")
    if type(value["search_width"]) is not int or not 1 <= value["search_width"] <= 40:
        raise ValueError("搜索宽度须在 1 到 40 倍之间")
    if type(value["search_seconds"]) is not int or not 30 <= value["search_seconds"] <= 300:
        raise ValueError("搜索耗时上限须在 30 到 300 秒之间")
    if type(value["loot_seconds"]) is not int or not 3 <= value["loot_seconds"] <= 30:
        raise ValueError("收尾战利品搜索时间须在 3 到 30 秒之间")
    rounds = value["round_limit"]
    if rounds is not None and (type(rounds) is not int or not 0 <= rounds <= 0xffffffff):
        raise ValueError("回合上限须为非负整数")
    speed = value["combat_speed"]
    if speed is not None and (type(speed) is not int or not 1 <= speed <= 20):
        raise ValueError("战斗倍速须在 1 到 20 倍之间")
    priority = value["heirloom_priority"]
    if (not isinstance(priority, list) or len(priority) > 4
            or any(item not in ("portrait", "crest", "bust", "deed") for item in priority)):
        raise ValueError("祖产优先设置无效")
    value["heirloom_priority"] = sorted(set(priority))
    policies = value["supply_policy"]
    if not isinstance(policies, dict) or len(policies) > 256:
        raise ValueError("补给设置无效")
    for item, policy in policies.items():
        if (not re.fullmatch(r"[A-Za-z0-9_.-]{1,64}", item)
                or not isinstance(policy, dict) or set(policy) != {"mode", "reserve"}
                or policy["mode"] not in ("auto", "never", "ask")
                or type(policy["reserve"]) is not int or not 0 <= policy["reserve"] <= 0xffffffff):
            raise ValueError("补给设置无效")
    # Store only overrides. The version-0 default is auto with no reserve.
    value["supply_policy"] = {item:policy for item,policy in policies.items()
                              if policy != {"mode":"auto", "reserve":0}}
    targets = value["reverse_targets"]
    if targets is not None:
        if (not isinstance(targets, list) or len(targets) > 4096
                or any(not isinstance(item, str) or not 0 < len(item) <= 200 for item in targets)):
            raise ValueError("饰品清单无效")
        value["reverse_targets"] = sorted(set(targets))
    if value["reverse_courtyard"]:
        value["loot_preview"] = True
    return value


# Panel layout survives restarts. The page origin changes each launch, so
# browser storage cannot keep it.
UI_DEFAULTS = {"mode": "strip", "tab": "timeline", "alpha": 88, "chime": True}
UI_BYTES = 512


def read_ui(value):
    if not isinstance(value, dict) or set(value) - UI_DEFAULTS.keys():
        raise ValueError("界面状态无效")
    value = dict(UI_DEFAULTS, **value)
    if (value["mode"] not in ("mini", "strip", "full")
            or value["tab"] not in ("routes", "timeline", "party", "battle", "loot", "supplies", "settings")
            or type(value["alpha"]) is not int or not 40 <= value["alpha"] <= 100
            or type(value["chime"]) is not bool):
        raise ValueError("界面状态无效")
    return value


def load_ui(path):
    # A damaged layout file must never block the solver.
    try:
        no_redirect(path)
        if path.is_file() and path.stat().st_size <= UI_BYTES:
            return read_ui(json.loads(path.read_bytes()))
    except (OSError, RuntimeError, ValueError):
        pass
    return dict(UI_DEFAULTS)


def play_chime():
    if sys.platform == "win32":
        import winsound
        winsound.PlaySound("SystemAsterisk", winsound.SND_ALIAS | winsound.SND_ASYNC | winsound.SND_NODEFAULT)


def load_settings(path):
    no_redirect(path)
    if path.name == "steam-route-settings-v2.json" and not path.exists():
        # The previous release rejects unknown keys. Read its preferences once
        # as defaults, but never write the new budget/pause keys to its file.
        path = path.with_name("steam-route-settings.json")
        no_redirect(path)
    if not path.is_file():
        return read_settings({})
    with path.open("rb") as stream:
        raw = stream.read(SETTINGS_BYTES + 1)
    if len(raw) > SETTINGS_BYTES:
        raise ValueError("路线设置文件过大")
    return read_settings(json.loads(raw))


def start_risks(route, pause_on):
    first = next(iter(route.get("decision_steps", ())), {})
    return [k for k in pause_on if k in first.get("risks", ()) or k == "worse" and route.get("worse")]


def hud_timeline(route):
    return {"steps": route.get("steps", []),
            "decision_steps": [{key: decision[key] for key in ("round", "cursor", "actor_guid", "step", "risks")
                                if key in decision} for decision in route.get("decision_steps", [])]}


def hud_routes(routes):
    # Filters and rankings need all loot rows. Only the selected row needs its timeline.
    result = []
    for index, route in enumerate(routes):
        row = dict(route)
        row["first_risks"] = next(iter(route.get("decision_steps", ())), {}).get("risks", [])
        if index == 0 or not re.fullmatch(r"r[0-9]+", route.get("id", "")):
            row.update(hud_timeline(route))
        else:
            row.update(steps=[], decision_steps=[], timeline_pending=True)
        result.append(row)
    return result


class RouteServer(ThreadingHTTPServer):
    daemon_threads = True
    def __init__(self, settings_path, *, game_root=ROOT, confirm_display=False,
                 request_frame=None, wake_controls=None, allow_auto=False):
        self.settings_path = settings_path
        self.game_root = game_root
        self.applied_mods = ()
        self.mod_roots = ()
        self.mod_labels = {}
        self.tooltip_terms = {}
        names = combat_names(game_root, self.tooltip_terms)
        self.stock_trinkets = names["trinkets"]
        self.combat_names_script = (
            "globalThis.DD_COMBAT_NAMES = " + json.dumps(names) + ";"
        ).encode("utf-8")
        self.confirm_display = confirm_display
        self.displayed = None
        self.settings = load_settings(settings_path)
        self.ui_path = None if settings_path is None else settings_path.with_name("route-hud-ui.json")
        self.ui = dict(UI_DEFAULTS) if self.ui_path is None else load_ui(self.ui_path)
        self.chimed = 0.0
        super().__init__(("127.0.0.1", 0), Handler)
        self.origin = f"http://127.0.0.1:{self.server_port}"
        self.prefix = "/" + secrets.token_urlsafe(24) + "/"
        self.url = self.origin + self.prefix
        self.lock = Lock()
        self.revised = Condition(self.lock)
        self.request_frame = request_frame
        self.wake_controls = wake_controls
        self.allow_auto = allow_auto
        self.command = None
        self.stall_rule = None
        self.auto = {"running": False, "message": None}
        self.auto_stopped_without_routes = False
        self.plan = {"seq": 0, "route_version": 0}
        self.publish("idle", "正在连接游戏" if confirm_display else "正在连接开发游戏")

    def save_settings(self, value):
        with self.lock:
            if value == self.settings:
                return
            path = self.settings_path
            no_redirect(path)
            tmp = path.with_suffix(f".{os.getpid()}.tmp")
            no_redirect(tmp)
            try:
                with tmp.open("w", encoding="utf-8") as stream:
                    json.dump(value, stream, ensure_ascii=False)
                os.replace(tmp, path)
            finally:
                tmp.unlink(missing_ok=True)
            changed_search = any(self.settings[k] != value[k] for k in SEARCH_KEYS)
            self.settings = value
            self.plan = dict(self.plan, settings=dict(value), seq=self.plan["seq"] + 1)
            if changed_search and self.plan.get("battle"):
                self.plan.update(status="computing", status_reason=None, routes=[], solve={}, can_pin=False,
                                 route_version=self.plan["route_version"] + 1)
                if self.auto["running"] or self.command:
                    self.command = ("recalculate", None, None)
                if "auto" in self.plan:
                    self.plan["auto"] = dict(self.plan["auto"], available=False)
            self.revised.notify_all()
        if self.wake_controls:
            self.wake_controls()

    def save_ui(self, value):
        with self.lock:
            if value == self.ui:
                return
            path = self.ui_path
            if path is None:
                self.ui = value
                return
            no_redirect(path)
            tmp = path.with_suffix(f".{os.getpid()}.tmp")
            no_redirect(tmp)
            try:
                tmp.write_text(json.dumps(value), encoding="utf-8")
                os.replace(tmp, path)
            finally:
                tmp.unlink(missing_ok=True)
            self.ui = value

    def chime(self):
        with self.lock:
            now = time.monotonic()
            if now - self.chimed < 3:
                return
            self.chimed = now
        try:
            play_chime()
        except (ImportError, RuntimeError):
            pass

    def publish(self, status, reason=None, data=None):
        if data is not None and "applied_mods" in data:
            mods = tuple(tuple(row) for row in data["applied_mods"])
            if mods != self.applied_mods:
                roots = active_mod_roots(self.game_root, mods)
                labels = mod_names(roots, self.game_root, self.stock_trinkets, self.tooltip_terms)
                with self.lock:
                    self.mod_roots, self.mod_labels, self.applied_mods = roots, labels, mods
        with self.lock:
            value = {"schema": "dd-solver-plan/0", "status": status, "status_reason": reason,
                     "routes": [], "check": {"last": None},
                     "auto": {"available": False}}
            if self.mod_labels:
                value["mod_labels"] = self.mod_labels
            if self.confirm_display:
                value["confirm_display"] = True
            if data is not None:
                value.update(data)
            # Older worker replies may arrive after the player updates a
            # strategy. Never enable a command for those search conditions.
            applied = value.get("settings")
            if value["routes"] and (
                    value.get("solve", {}).get("round_limit") != self.settings["round_limit"]
                    or applied is not None and any(applied.get(k, DEFAULTS[k]) != self.settings[k] for k in SEARCH_KEYS)):
                value.update(status="computing", status_reason=None, routes=[], solve={})
            if self.wake_controls:
                value["controls"] = True
                current = bool(
                    value.get("battle", {}).get("checkpoint") and value["routes"]
                    and value.get("battle_progress") not in ("resolving", "checking", "planning")
                    and not value.get("live_turn")
                    and not value.get("search_stopped"))
                value["can_pin"] = current and not self.auto["running"]
                available = self.allow_auto and current
                if available and not value.get("battle_progress") and self.auto_stopped_without_routes:
                    self.auto = {"running": False, "message": None}
                    self.auto_stopped_without_routes = False
                value["auto"] = dict(self.auto, supported=self.allow_auto, available=available)
            value["settings"] = dict(self.settings)
            if self.stall_rule is not None:
                value["stall_rule"] = self.stall_rule
            value.pop("seq", None)
            old = dict(self.plan)
            seq = old.pop("seq")
            version = old["route_version"]
            if (old.get("battle", {}).get("decision_id") != value.get("battle", {}).get("decision_id")
                    or old.get("routes") != value["routes"]):
                version += 1
            value["route_version"] = version
            if old != value:
                self.plan = dict(value, seq=seq + 1)
                self.revised.notify_all()

    def reset_stall_rule(self, active):
        with self.lock:
            self.stall_rule = {
                "battle": secrets.token_hex(8),
                "enabled": not self.settings["default_reinforcements"],
            } if active else None
            self.plan = dict(self.plan, stall_rule=self.stall_rule, can_pin=False,
                             auto=dict(self.plan["auto"], available=False), seq=self.plan["seq"] + 1)
            self.revised.notify_all()

    def submit_control(self, command):
        kind = command["kind"]
        with self.lock:
            if kind in ("start", "freeze", "adopt"):
                plan = self.plan
                if (not plan.get("can_pin") or self.auto["running"]
                        or kind == "start" and not plan["auto"]["available"]
                        or kind == "adopt" and not plan.get("search_request")
                        or command["version"] != plan["route_version"]):
                    raise ValueError("route no longer current")
                route = next((r for r in plan["routes"] if r["id"] == command["route"]), None)
                if route is None or self.command is not None:
                    raise ValueError("route unavailable")
                if kind == "start" and start_risks(route, self.settings["pause_on"]) and not command.get("confirmed"):
                    raise ValueError("confirm risk first")
                self.command = (kind, plan["battle"], route, command.get("scope", "all"),
                                tuple(self.settings["pause_on"]))
            elif kind == "stall_rule":
                if self.stall_rule is None or self.stall_rule["battle"] != command["battle"]:
                    raise ValueError("battle no longer current")
                if self.stall_rule["enabled"] == command["enabled"]:
                    return
                self.stall_rule = dict(self.stall_rule, enabled=command["enabled"])
                self.plan = dict(self.plan, stall_rule=self.stall_rule, can_pin=False,
                                 auto=dict(self.plan["auto"], available=False),
                                 route_version=self.plan["route_version"] + 1, seq=self.plan["seq"] + 1)
                self.revised.notify_all()
                self.command = ("recalculate", None, None)
            else:
                self.command = (kind, None, None)
        self.wake_controls()

    def take_control(self):
        with self.lock:
            command, self.command = self.command, None
            return command

    def set_auto(self, running, message):
        with self.lock:
            next_auto = {"running": running, "message": message}
            if self.auto == next_auto:
                return
            self.auto = next_auto
            self.auto_stopped_without_routes = (
                not running and bool(message) and self.plan["status"] == "unavailable"
            )
            self.plan = dict(self.plan, auto=dict(self.plan["auto"], **self.auto),
                             seq=self.plan["seq"] + 1)
            self.revised.notify_all()

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_data(self, data, kind, etag=None):
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        cache_image = kind == "image/png" and not self.server.mod_roots
        self.send_header("Cache-Control", "private, max-age=3600" if cache_image else "no-store")
        if etag is not None:
            self.send_header("ETag", etag)
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Content-Security-Policy", "default-src 'self'; script-src 'self' 'unsafe-inline'; "
                         "style-src 'self' 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'")
        self.end_headers()
        self.wfile.write(data)

    def endpoint(self):
        path = unquote(urlsplit(self.path).path)
        if self.headers.get("Host") == urlsplit(self.server.origin).netloc and path.startswith(self.server.prefix):
            return path[len(self.server.prefix):]
        return None

    def do_GET(self):
        endpoint = self.endpoint()
        if endpoint == "":
            return self.send_data((ASSETS / "index.html").read_bytes(), "text/html; charset=utf-8")
        if endpoint == "combat-names.js":
            return self.send_data(self.server.combat_names_script, "text/javascript; charset=utf-8")
        if endpoint == "ui":
            return self.send_data(json.dumps(self.server.ui).encode(), "application/json; charset=utf-8")
        timeline = re.fullmatch(r"timeline/(\d+)/(r\d+)", endpoint or "")
        if timeline:
            with self.server.revised:
                plan = self.server.plan
                routes = plan.get("routes", []) if str(plan["route_version"]) == timeline[1] else []
                route = next((row for row in routes if row["id"] == timeline[2]), None)
            if route is None:
                return self.send_error(404)
            return self.send_data(json.dumps(hud_timeline(route), ensure_ascii=False, separators=(",", ":")).encode(),
                                  "application/json; charset=utf-8")
        if endpoint == "plan":
            with self.server.revised:
                previous = self.headers.get("If-None-Match")
                if previous and self.headers.get("Prefer") == "wait=1":
                    self.server.revised.wait_for(
                        lambda: previous != f'"{self.server.plan["seq"]}"', timeout=1)
                plan = self.server.plan
                etag = f'"{plan["seq"]}"'
            if self.headers.get("If-None-Match") == etag:
                self.send_response(304)
                self.send_header("ETag", etag)
                self.end_headers()
                return
            if self.headers.get("X-DD-Route-Version") == str(plan["route_version"]):
                plan = {key: value for key, value in plan.items() if key != "routes"}
            elif self.headers.get("X-DD-HUD") == "1" and "routes" in plan:
                plan = dict(plan, routes=hud_routes(plan["routes"]))
            return self.send_data(json.dumps(plan, ensure_ascii=False, separators=(",", ":")).encode(),
                                  "application/json; charset=utf-8", etag)
        if endpoint and endpoint.startswith("game/") and endpoint.lower().endswith(".png"):
            for root in (*reversed(self.server.mod_roots), self.server.game_root):
                path = (root / endpoint[5:]).resolve()
                if path.is_relative_to(root) and path.is_file():
                    return self.send_data(path.read_bytes(), "image/png")
        self.send_error(404)

    def do_POST(self):
        if (self.endpoint() == "control" and self.server.wake_controls
                and self.headers.get("Origin") == self.server.origin):
            try:
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= 256:
                    raise ValueError("control size")
                command = json.loads(self.rfile.read(size))
                kind = command["kind"]
                if kind in ("start", "freeze", "adopt"):
                    options = {"scope", "confirmed"} if kind == "start" else set()
                    if (set(command) - options != {"kind", "route", "version"}
                            or command.get("scope", "all") not in ("all", "step", "round")
                            or type(command.get("confirmed", False)) is not bool
                            or type(command["version"]) is not int or type(command["route"]) is not str):
                        raise ValueError("invalid route request")
                elif kind == "stall_rule":
                    if (set(command) != {"kind", "battle", "enabled"}
                            or type(command["battle"]) is not str or type(command["enabled"]) is not bool):
                        raise ValueError("invalid current-battle stall request")
                elif kind not in ("recalculate", "stop", "stop_search") or set(command) != {"kind"}:
                    raise ValueError("invalid route control")
                self.server.submit_control(command)
            except (TypeError, ValueError, KeyError):
                return self.send_error(409)
            return self.send_data(b"{}", "application/json")
        if (self.endpoint() == "painted" and self.server.request_frame
                and self.headers.get("Origin") == self.server.origin):
            self.server.request_frame()
            return self.send_data(b"{}", "application/json")
        if (self.endpoint() == "displayed" and self.server.confirm_display
                and self.headers.get("Origin") == self.server.origin):
            try:
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= 100:
                    raise ValueError("display acknowledgement size")
                seq = json.loads(self.rfile.read(size))["seq"]
                with self.server.lock:
                    if type(seq) is not int or seq != self.server.plan["seq"]:
                        raise ValueError("display acknowledgement no longer current")
                    self.server.displayed = seq
            except (TypeError, ValueError, KeyError):
                return self.send_error(400)
            return self.send_data(b"{}", "application/json")
        if self.endpoint() == "ui" and self.headers.get("Origin") == self.server.origin:
            try:
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= UI_BYTES:
                    raise ValueError("ui size")
                value = read_ui(json.loads(self.rfile.read(size)))
            except (TypeError, ValueError, KeyError):
                return self.send_error(400)
            try:
                self.server.save_ui(value)
            except (OSError, RuntimeError):
                return self.send_error(500)
            return self.send_data(b"{}", "application/json")
        if self.endpoint() == "chime" and self.headers.get("Origin") == self.server.origin:
            self.server.chime()
            return self.send_data(b"{}", "application/json")
        if self.endpoint() != "settings" or self.headers.get("Origin") != self.server.origin:
            return self.send_error(403)
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= SETTINGS_BYTES:
                raise ValueError("settings size")
            settings = read_settings(json.loads(self.rfile.read(size)))
        except (TypeError, ValueError, KeyError):
            return self.send_error(400)
        try:
            self.server.save_settings(settings)
        except (OSError, RuntimeError):
            return self.send_error(500)
        self.send_data(b"{}", "application/json")
