"""Play a selected Steam solo battle route through the native game callbacks."""
import ctypes as C
from ctypes import wintypes as W
import struct

from route_overlay012 import PAUSE_REASONS
from steam_live_snapshot import (
    BAG_STRIDE, SELECT_SKILL_PHASE, SELECT_TARGET_PHASE, capture_runtime,
    captured_skill_use_count, friendly_target_status_keys, read_hero_turn,
)

SELECT, TARGET, MOVE, PASS, ITEM = 1, 2, 3, 4, 5
FAST_SINGLE_SKILLS = frozenset({"pistol_shot", "thrown_dagger", "smite", "crush", "wicked_slice", "sniper_shot"})
ACTION_ACCEPTED, SKILL_UI_NOT_READY, SKILL_SLOT_CHANGED = 3, 5, 7
FRIENDLY_REFUSAL_KEYS = frozenset({1, 2, 3})
ACTION_FAILURES = {
    4: "游戏拒绝了这一步",
    6: "提交时实机行动点、选招状态或随机数已变化",
    SKILL_SLOT_CHANGED: "提交时当前英雄的技能槽与路线不一致",
    8: "游戏操作队列未能在当前游戏帧执行",
}
SUPPLIES = {"holy_water": "圣水", "dog_treats": "狗狗饼干", "bandage": "绷带",
            "antivenom": "解毒剂", "snake_scale": "护体之鳞",
            "the_blood": "鲜血", "the_cure": "治愈药"}
ESTATE_SUPPLIES = {"snake_scale", "the_blood", "the_cure"}


def inventory_hash(name):
    value = 0
    for byte in name.encode("ascii"):
        value = (value * 53 + byte) & 0xffffffff
    return value


def supply_slot(runtime, item, reserve):
    count, = struct.unpack_from("<I", runtime, 152)
    stacks = []
    item_type = b"estate\0" if item in ESTATE_SUPPLIES else b"supply\0"
    for index in range(count):
        row = 4048 + index * BAG_STRIDE
        amount, = struct.unpack_from("<i", runtime, row)
        if (amount > 0 and runtime[row + 4:row + 4 + len(item_type)] == item_type
                and runtime[row + 0x48:row + 0x48 + len(item) + 1] == item.encode("ascii") + b"\0"):
            stacks.append((index, amount))
    if sum(amount for _, amount in stacks) <= reserve:
        raise ValueError("所选补给已用完或只剩保留数量。")
    return stacks[0]
U = C.WinDLL("user32", use_last_error=True)
U.GetForegroundWindow.restype = W.HWND
U.GetWindowThreadProcessId.argtypes = (W.HWND, C.POINTER(W.DWORD))
U.GetAsyncKeyState.argtypes = (C.c_int,)
U.GetAsyncKeyState.restype = C.c_short


def escape_pressed_in_game(pid):
    window = U.GetForegroundWindow()
    owner = W.DWORD()
    return (bool(window)
            and bool(U.GetWindowThreadProcessId(window, C.byref(owner)))
            and owner.value == pid
            and U.GetAsyncKeyState(0x1b) < 0)


def address(runtime, side, index, guid):
    if side not in (0, 1) or not 0 <= index < 32:
        raise ValueError("路线目标的位置无效。")
    offset = 1232 + (side * 32 + index) * 44
    pointer, present, actual_side, actual_index, actual_guid = struct.unpack_from("<Q4I", runtime, offset)
    if not pointer or (present, actual_side, actual_index, actual_guid) != (1, side, index, guid):
        raise ValueError("路线目标已变化。")
    return pointer


class PlaybackReadError(RuntimeError):
    pass


def read_live(reader, *args):
    try:
        return reader(*args)
    except (OSError, ValueError, struct.error) as error:
        raise PlaybackReadError(str(error)) from error


def route_actions(route):
    actions = []
    for decision in route["decision_steps"]:
        position = decision["step"]
        while True:
            step = route["steps"][position]
            if step.get("preview_only"):
                if actions:
                    return actions
                raise ValueError("当前技能只有部分结算记录，可手动操作查看下一局面。")
            if step["actor_guid"] != decision["actor_guid"] or not decision.get("checkpoint"):
                raise ValueError("路线缺少可核对的行动点。")
            kind = step["kind"]
            target = step.get("aim") if kind == "skill" else next(iter(step["targets"]), None)
            if kind not in ("skill", "move", "pass", "item") or (kind != "pass" and not target):
                raise ValueError("路线含有尚未支持的自动操作。")
            actions.append((decision, step, target))
            if kind != "item":
                break
            if (step["id"] not in SUPPLIES or target["guid"] != decision["actor_guid"]
                    or target["side"] != "hero" or not step.get("after_checkpoint")
                    or position + 1 >= len(route["steps"])):
                raise ValueError("路线缺少可核对的补给结算点。")
            position += 1
            decision = dict(decision, step=position, checkpoint=step["after_checkpoint"],
                            exact_checkpoint=None, keep_selected=False)
    if not actions:
        raise ValueError("路线没有可执行的英雄操作。")
    return actions


def remaining_timeline(route, start):
    decisions = [action[0] for action in route_actions(route)[start:]]
    offset = decisions[0]["step"]
    # The worker renumbers a shortened route and annotates its new first step.
    steps = [
        {key: value for key, value in step.items()
         if key not in ("n", "keep_selected", "confirm_dispatch", "after_checkpoint", "selected_seeds")}
        for step in route["steps"][offset:]
    ]
    order = [
        (step["round"], step["cursor"], step["actor_guid"], step["step"] - offset)
        for step in decisions
    ]
    return (order, steps, route["coverage"], (route.get("stop") or {}).get("reason"),
            route.get("party_end"), route.get("loot"))


class Playback:
    def __init__(self, route, root, search_seconds, supply_policy=None, profile_snapshot=None,
                 source_decision=None, scope="all", pause_on=()):
        self.actions = route_actions(route)
        self.scope = scope
        self.pause_on = pause_on
        self.planned_stop = False
        self.route = route
        self.route_start = 0
        self.rank = route["rank"]
        self.source_decision = source_decision
        self.supply_policy = supply_policy or {}
        self.complete_route = route["coverage"] == "complete"
        self.farm_boss_guids = frozenset(route.get("farm_boss_guids", ()))
        self.root = root
        self.manual_item_seconds = max(90, search_seconds + 45)
        self.index = 0
        self.stage = "ready"
        self.deadline = 0
        self.pending = False
        self.select_retry_deadline = None
        self.select_retry_result = None
        self.mismatch = None
        self.last_action_sample = None
        self.skill_use_count = None
        self.refusal_witnesses = ()
        self.last_action_profile = {}
        self.profile_snapshot = profile_snapshot
        self.rebased_at = None
        self.selection_check_started = False
        self.manual_boss_target = None
        self.last_target_ms = None

    def stop_before_next(self):
        # Called after a verified hero decision. Free items and its main action
        # are one unit. Never cut off a target selection or an item settlement.
        if self.index + 1 >= len(self.actions):
            return None
        following = self.actions[self.index + 1][0]
        if self.scope == "step":
            return "已执行一步，交还控制。"
        if self.scope == "round" and following["round"] != self.actions[0][0]["round"]:
            return "本回合已执行完毕。"
        risks = [PAUSE_REASONS[k] for k in self.pause_on if k in following.get("risks", ())]
        if risks:
            return "已暂停，下一步预计发生" + "、".join(risks) + "。"
        return None

    def progress(self, turn=None):
        if self.manual_boss_target:
            return f"请在游戏中按路线选择献祭对象 {self.manual_boss_target}，结算后继续。"
        if self.select_retry_deadline is not None:
            return "等待原版技能栏就绪，正在核对当前行动点…"
        if self.stage == "manual_item":
            return f"等待手动使用{SUPPLIES[self.actions[self.index][1]['id']]}，确认后继续。"
        if self.stage == "item_settling":
            return f"正在核对{SUPPLIES[self.actions[self.index][1]['id']]}的结算…"
        if self.stage == "settling":
            if self.settlement_observed(turn):
                return f"正在核对第 {self.index + 1} 步的结算…"
            return f"等待游戏结算第 {self.index + 1} 步…"
        note = " · 单步复核一致" if self.rebased_at == self.index else ""
        return f"正在执行路线 {self.rank} · 第 {self.index + 1}/{len(self.actions)} 步{note}"

    def install_verified_interval(self, fresh):
        replayed = fresh.get("replayed")
        if replayed is None:
            return
        decision, step, target = self.actions[self.index]
        decision = dict(decision, checkpoint=fresh["battle"]["checkpoint"],
                        exact_checkpoint=fresh["battle"].get("exact_checkpoint"),
                        keep_selected=replayed["keep_selected"])
        if "selection_phase" in replayed:
            decision["selection_phase"] = replayed["selection_phase"]
        step = dict(step, selected_seeds=replayed.get("selected_seeds"))
        self.actions[self.index] = decision, step, target
        self.rebased_at = self.index

    def rebase(self, turn, fresh):
        checkpoint = fresh["battle"].get("checkpoint")
        if not checkpoint:
            return False
        expected = remaining_timeline(self.route, self.index - self.route_start)
        for route in fresh.get("routes", ()):
            decisions = route.get("decision_steps")
            if (not decisions or decisions[0].get("checkpoint") != checkpoint
                    or not self.same_turn(turn, decisions[0])
                    or remaining_timeline(route, 0) != expected):
                continue
            self.actions[self.index:] = route_actions(route)
            self.route, self.route_start = route, self.index
            self.rebased_at = self.index
            return True
        return False

    def submit(self, memory, hud, kind, runtime, phase, target=0, slot=0, side=0):
        _, round_, cursor, battle_seed, torch = struct.unpack_from("<5I", runtime, 16)
        rules_seed, = struct.unpack_from("<I", runtime, 56)
        selected, = memory.unpack("<Q", self.actor + 0x8e0)
        hud.submit_action(self.root, self.actor, target, self.skill_address, selected,
                          memory.pid, kind, phase, round_, cursor, battle_seed, rules_seed, torch, slot, side)
        self.pending = True

    def tick(self, memory, hud, root, phase, now, sample, fresh, fast_finish=False):
        if escape_pressed_in_game(memory.pid):
            return "已停止自动执行。"
        if self.pending:
            result = hud.action_state()
            if result in (SKILL_UI_NOT_READY, SKILL_SLOT_CHANGED) and self.stage == "targeting":
                # The game confirmed no selection callback ran. Verify the full
                # checkpoint again before attempting that same selection.
                self.pending = False
                self.stage = "ready"
                self.select_retry_deadline = self.deadline
                self.select_retry_result = result
                return None
            if result in ACTION_FAILURES:
                self.mismatch = {"reason": "native_action_rejected", "result": result, "stage": self.stage}
                return f"{ACTION_FAILURES[result]}，自动执行已停止。"
            if result != ACTION_ACCEPTED:
                if now >= self.deadline:
                    return "游戏未确认执行请求，自动执行已停止。"
                return None
            self.pending = False
            self.select_retry_deadline = None
            self.select_retry_result = None
        if self.select_retry_deadline is not None and now >= self.select_retry_deadline:
            reason = "skill_slot_changed" if self.select_retry_result == SKILL_SLOT_CHANGED else "skill_ui_not_ready"
            self.mismatch = {"reason": reason, "result": self.select_retry_result, "stage": self.stage}
            detail = ACTION_FAILURES.get(self.select_retry_result, "原版选招仍未就绪")
            return f"{detail}，自动执行已停止。"
        if not phase or root != self.root:
            # Some self-only skills settle directly after selection.
            resolving = self.stage == "settling" or (self.stage == "targeting" and self.self_only)
            if resolving and self.index + 1 == len(self.actions) and not phase:
                return "已执行路线的最后一步。"
            return "战斗已离开预定路线，自动执行已停止。"

        turn = read_live(self.read_turn, memory, root, phase) if phase in (29, 30) else None
        decision, step, target = self.actions[self.index]
        self.manual_boss_target = None
        if self.stage == "settling" and phase == SELECT_TARGET_PHASE and turn is None:
            cursor, round_ = read_live(memory.unpack, "<I4xI", root + 0x4938)
            end = self.actions[self.index + 1][0]["step"] if self.index + 1 < len(self.actions) else len(self.route["steps"])
            for planned in self.route["steps"][decision["step"] + 1:end]:
                guid = planned.get("player_target_guid")
                if guid is not None and planned.get("player_target_cursor") == cursor and planned["round"] == round_:
                    self.manual_boss_target = planned.get("player_target_name") or f"（英雄编号 {guid}）"
                    break
        if self.stage in ("ready", "item_settling", "manual_item") and step["kind"] == "item":
            if turn is not None and not self.same_turn(turn, decision):
                return "使用补给前后行动英雄已变化，自动执行已停止。"
            if fresh is False:
                return "使用补给后的实机状态暂时无法预测，自动执行已停止。"
            if fresh is None or sample is None or turn is None:
                return None
            if fresh and self.stage == "ready":
                self.install_verified_interval(fresh)
                decision, step, target = self.actions[self.index]
            checkpoint = fresh["battle"].get("checkpoint")
            # A player may have already used one or more prescribed items.
            # Skip those exact prefixes only after verifying their post-state.
            if checkpoint != decision["checkpoint"]:
                cursor = self.index
                while self.actions[cursor][1]["kind"] == "item":
                    if checkpoint == self.actions[cursor][1]["after_checkpoint"]:
                        self.index = cursor + 1
                        self.stage = "ready"
                        decision, step, target = self.actions[self.index]
                        break
                    cursor += 1
                else:
                    if self.stage in ("manual_item", "item_settling"):
                        self.mismatch = {
                            "reason": "supply_checkpoint",
                            "item": step["id"],
                            "expected": step["after_checkpoint"],
                            "actual": checkpoint,
                        }
                        return "补给使用后的数量、效果或战斗状态与路线不一致，自动执行已停止。"
            if self.stage in ("manual_item", "item_settling"):
                if self.stage == "manual_item" and now >= self.deadline:
                    return "未能确认补给结算，自动执行已停止。"
                return None

        if self.stage == "settling":
            if self.farm_boss_guids and self.index + 1 == len(self.actions):
                if not self.settlement_observed(turn) or sample is None:
                    return None
                still_present = any(actor["side"] == 1 and actor["guid"] in self.farm_boss_guids
                                    and not actor["is_corpse"] for actor in sample[2]["actors"])
                if still_present:
                    self.mismatch = {"reason": "farm_boss_still_present", "turn": turn}
                    return "实机 Boss 尚未击败，自动执行已暂停。"
                return "当前 Boss 已击败，路线结束。"
            if not self.settlement_observed(turn) or fresh is None:
                return None
            reason = self.stop_before_next()
            if reason:
                self.planned_stop = True
                return reason
            self.index += 1
            if self.index == len(self.actions):
                return "已到路线停点。" if not self.complete_route else "实机仍有行动，自动执行已停止。"
            decision, step, target = self.actions[self.index]
            self.stage = "ready"

        if self.stage == "ready":
            if fresh is None or sample is None:
                return None
            if not fresh:
                return "当前行动点无法预测，自动执行已停止。"
            if self.select_retry_deadline is not None and (
                not self.same_turn(turn, decision)
                or fresh["battle"].get("checkpoint") != decision["checkpoint"]
                or phase != self.selection["phase"]
                or (phase == SELECT_TARGET_PHASE and turn["selected_skill"] != self.selection["selected_skill"])
            ):
                self.mismatch = {"reason": "selection_retry_checkpoint_changed", "expected": decision,
                                 "actual": fresh["battle"].get("checkpoint"), "turn": turn}
                return "等待技能栏期间行动点已变化，自动执行已停止。"
            self.install_verified_interval(fresh)
            decision, step, target = self.actions[self.index]
            same_turn = self.same_turn(turn, decision)
            if same_turn and fresh["battle"].get("checkpoint") != decision["checkpoint"]:
                if self.rebase(turn, fresh):
                    decision, step, target = self.actions[self.index]
            if not same_turn or fresh["battle"].get("checkpoint") != decision["checkpoint"]:
                actual = fresh["battle"]
                previous = self.actions[self.index - 1] if self.index else None
                self.mismatch = {
                    "reason": "battle_checkpoint",
                    "route": self.rank,
                    "expected": decision,
                    "actual": {key: actual.get(key) for key in (
                        "round", "cursor", "actor_guid", "checkpoint", "exact_checkpoint")},
                    "previous_action": {"position": previous[0], "skill": previous[1]["id"],
                                        "target": previous[2]} if previous else None,
                    "worker_check": fresh.get("check"),
                }
                return "实机与所选路线不一致，重算未找到相同的剩余路线，已停止。"
            if step["kind"] == "item":
                item = step["id"]
                policy = self.supply_policy.get(item, {})
                if policy.get("mode") == "never":
                    return f"设置已禁止使用{SUPPLIES[item]}，自动执行已停止。"
                if policy.get("mode") == "ask":
                    self.stage, self.deadline = "manual_item", now + self.manual_item_seconds
                    return None
                if phase != SELECT_SKILL_PHASE or read_live(capture_runtime, memory) != sample[0]:
                    return None
                self.prepare(sample, decision, step, target)
                slot, amount = supply_slot(self.runtime, item, policy.get("reserve", 0))
                self.skill_address = inventory_hash(item)
                self.submit(memory, hud, ITEM, self.runtime, phase, target=self.actor, slot=slot, side=amount)
                self.stage, self.deadline = "item_settling", now + 3
                return None
            self.prepare(sample, decision, step, target)
            self.stage = "selecting"

        if self.stage == "targeting" and self.self_only:
            if self.settlement_observed(turn):
                self.stage = "settling"
                return None
            # Self-only describes legal targets. If the game still presents
            # the skill for aiming, it needs the normal native target callback.
            if turn is None:
                return None

        if not self.same_turn(turn, decision):
            if turn is None and phase in (29, 30):
                return None
            return "当前行动英雄已变化，自动执行已停止。"

        runtime = read_live(capture_runtime, memory)
        kind = step["kind"]
        targeted = phase == SELECT_TARGET_PHASE and (
            (kind == "skill" and turn["selected_skill"] == step["id"])
            or (kind == "move" and turn["selected_skill"] == "move"))
        changed = runtime[:16] != self.runtime[:16] or runtime[20:] != self.runtime[20:]
        expected_selection = (targeted and kind == "skill"
                              and (self.stage == "targeting" or decision.get("keep_selected"))
                              and self.matches_selected_seeds(runtime, step.get("selected_seeds")))
        if self.stage == "targeting" and not targeted and phase == SELECT_SKILL_PHASE:
            # SELECT was acknowledged, but the native target picker has not
            # opened yet. Don't compare its transient state or submit again.
            if now >= self.deadline:
                if changed:
                    self.mismatch = self.selection_difference(runtime)
                return "游戏未进入目标选择，自动执行已停止。"
            return None
        if changed and not expected_selection:
            if self.stage == "targeting" and targeted:
                self.selection_check_started = True
                if fresh is None or sample is None or sample[0] != runtime:
                    return None
                if fresh and (fresh.get("replayed") or self.rebase(turn, fresh)):
                    self.install_verified_interval(fresh)
                    decision, step, target = self.actions[self.index]
                    self.prepare(sample, decision, step, target)
                else:
                    self.mismatch = self.selection_difference(runtime)
                    return "选招后状态已变化，重算未找到相同的剩余路线，已停止。"
            elif self.stage == "selecting":
                # No callback has been submitted. Let the next stable capture
                # verify the checkpoint or replay this interval before dispatch.
                self.stage = "ready"
                return None
            else:
                self.mismatch = self.selection_difference(runtime)
                return "操作前战斗状态已变化，自动执行已停止。"
        if targeted:
            if kind == "skill" and self.stage == "selecting" and not decision.get("keep_selected"):
                return "实机已选中技能，和路线要求的选招步骤不同，自动执行已停止。"
            batch = (fast_finish and kind == "skill" and self.target_side == 1
                     and step["id"] in FAST_SINGLE_SKILLS and len(step["targets"]) == 1
                     and step["targets"][0].get("guid") == target["guid"])
            self.submit(memory, hud, MOVE if kind == "move" else TARGET, runtime, phase,
                        target=self.target, side=self.target_side, slot=int(batch))
            self.stage, self.deadline = "settling", now + 3
        elif self.stage == "selecting":
            if kind == "skill" and decision.get("keep_selected"):
                if phase == SELECT_SKILL_PHASE:
                    return None
                return "实机保留的技能与所选路线不同，自动执行已停止。"
            if phase != self.selection["phase"]:
                return "实机技能选择已变化，自动执行已停止。"
            if kind == "pass":
                self.submit(memory, hud, PASS, runtime, phase)
                self.stage, self.deadline = "settling", now + 3
            else:
                self.submit(memory, hud, SELECT, runtime, phase)
                self.stage = "targeting"
                self.deadline = self.select_retry_deadline if self.select_retry_deadline is not None else now + 6
        elif phase == SELECT_TARGET_PHASE and turn["selected_skill"] != self.selection["selected_skill"]:
            return "游戏进入了不同的目标选择，自动执行已停止。"
        return None

    def read_turn(self, memory, root, phase):
        turn = read_hero_turn(memory, root, phase)
        if (turn is None or self.stage != "settling" or phase != SELECT_SKILL_PHASE
                or root != self.root or not self.same_turn(turn, self.actions[self.index][0])):
            return turn
        for pointer, guid, previous in self.refusal_witnesses:
            if memory.actor(pointer) != (guid, True):
                continue
            present = set(friendly_target_status_keys(memory, pointer))
            if FRIENDLY_REFUSAL_KEYS.intersection(present - previous):
                turn["friendly_refusal"] = True
                break
        return turn

    def wait_for_native_action(self, turn):
        if self.stage == "settling":
            return (self.pending or not self.settlement_observed(turn)
                    or bool(self.farm_boss_guids) and self.index + 1 == len(self.actions))
        decision, _, _ = self.actions[self.index]
        return self.same_turn(turn, decision) and (
            self.stage in ("selecting", "targeting") and not self.selection_check_started)

    def settlement_observed(self, turn):
        if turn is None:
            return False
        decision, step, _ = self.actions[self.index]
        if not self.same_turn(turn, decision):
            return True
        # A refused skill can return control without adding a native history row.
        return step["kind"] == "skill" and (
            turn.get("friendly_refusal", False) or self.skill_use_count is not None
            and turn.get("skill_use_count", self.skill_use_count) > self.skill_use_count)

    def needs_pass_button(self):
        index = self.index + (self.stage == "settling")
        while index < len(self.actions):
            step = self.actions[index][1]
            if step["kind"] != "item":
                return step["kind"] == "pass"
            index += 1
        return False

    def expected_checkpoints(self, turn, phase=None):
        index = self.index + (self.stage == "settling")
        if index >= len(self.actions):
            return []
        decision, step, _ = self.actions[index]
        if not self.same_turn(turn, decision) or self.stage in ("selecting", "targeting"):
            return []
        if step["kind"] == "skill" and (
            decision.get("selection_phase", phase) != phase
            or bool(decision.get("keep_selected")) != (turn.get("selected_skill") == step["id"])
        ):
            return []
        expected = [decision["checkpoint"]]
        while step["kind"] == "item":
            expected.append(step["after_checkpoint"])
            index += 1
            step = self.actions[index][1]
        return expected

    def checkpoint_difference(self, turn, actual, expected, detail):
        battle = (actual or {}).get("battle") or {}
        index = self.index + (self.stage == "settling")
        position = self.actions[index][0] if index < len(self.actions) else {}
        predicted = position.get("checkpoint_details") or {}
        observed = battle.get("checkpoint_details") or {}
        changes = {name: {"expected": value, "observed": observed.get(name)}
                   for name, value in predicted.items() if value != observed.get(name)}
        inventory_only = (bool(position) and self.same_turn(turn, position) and bool(predicted.get("combat"))
                          and predicted["combat"] == observed.get("combat")
                          and set(changes) == {"supplies"})
        return {"reason": "inventory_changed" if inventory_only else "playback_checkpoint",
                "expected": expected, "actual": actual, "turn": turn, "detail": detail,
                "differences": changes, "assumptions": self.route.get("assumptions", [])}

    def replay_interval(self, turn):
        index = self.index + (self.stage == "settling")
        if index >= len(self.actions) or self.stage in ("manual_item", "item_settling"):
            return None
        decision, step, _ = self.actions[index]
        if not self.same_turn(turn, decision):
            return None
        if step["kind"] == "item":
            return {"after": step["after_checkpoint"], "steps": [step]}
        after = decision.get("after_action_checkpoint")
        if not after:
            return None
        start = decision["step"]
        end = self.actions[index + 1][0]["step"] if index + 1 < len(self.actions) else len(self.route["steps"])
        return {"after": after, "steps": [step, *self.route["steps"][start + 1:end]]}

    def matches_selected_seeds(self, runtime, seeds):
        if not seeds or len(runtime) != len(self.runtime):
            return False
        expected = bytearray(self.runtime)
        struct.pack_into("<I", expected, 28, seeds[0])
        struct.pack_into("<I", expected, 56, seeds[1])
        return runtime[:16] == expected[:16] and runtime[20:] == expected[20:]

    def selection_difference(self, actual):
        def fields(value):
            return {name: struct.unpack_from("<I", value, offset)[0]
                    for name, offset in (("phase", 16), ("round", 20), ("cursor", 24),
                                         ("battle_seed", 28), ("rules_seed", 56))}
        return {
            "reason": "targeting_runtime_changed",
            "expected": fields(self.runtime),
            "actual": fields(actual),
            "first_changed_byte": next((i for i, (a, b) in enumerate(zip(self.runtime, actual))
                                        if a != b and not 16 <= i < 20), None),
        }

    @staticmethod
    def same_turn(turn, decision):
        return turn is not None and all(turn[key] == decision[key] for key in ("round", "cursor", "actor_guid"))

    def prepare(self, sample, decision, step, target):
        if sample is not self.last_action_sample and self.profile_snapshot is not None:
            self.last_action_profile = self.profile_snapshot()
        self.last_action_sample = sample
        self.runtime, history, observation = sample
        self.skill_use_count = captured_skill_use_count(history)
        self.selection_check_started = False
        self.selection = observation["selection"]
        actors = observation["actors"]
        hero = next(row for row in actors if row["side"] == 0 and row["guid"] == decision["actor_guid"])
        self.actor = address(self.runtime, 0, hero["index"], hero["guid"])
        self.skill_address, self.self_only = 0, False
        self.refusal_witnesses = ()
        if step["kind"] == "skill":
            skills = [skill for skill in hero["equipped_skills"] if skill["id"] == step["id"]]
            if len(skills) != 1:
                raise ValueError("当前装备栏里没有唯一匹配的技能。")
            skill = skills[0]
            self.skill_address = skill["address"]
            self.self_only = skill["qualification"]["self_only"]
        if step["kind"] != "pass":
            self.target_side = int(target["side"] == "enemy")
            candidates = [row for row in actors if row["side"] == self.target_side and row["guid"] == target["guid"]]
            if len(candidates) != 1:
                raise ValueError("路线目标已变化。")
            self.target = address(self.runtime, self.target_side, candidates[0]["index"], target["guid"])
            if step["kind"] == "skill" and self.target_side == 0:
                self.refusal_witnesses = tuple(
                    (address(self.runtime, 0, row["index"], row["guid"]), row["guid"],
                     frozenset(row["actor"]["target_status_keys"]))
                    for row in actors if row["side"] == 0 and row["guid"] != hero["guid"]
                )
