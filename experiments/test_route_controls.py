"""Focused checks for route controls without a running game or a real save."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from route_overlay012 import RouteServer, hud_routes, load_settings, read_settings
from steam_route_auto import Playback
from steam_route_overlay import final_cost, mark_replan


def route():
    target = {"guid": 1, "side": "hero"}
    return {
        "id": "r1", "rank": 1, "coverage": "complete",
        "steps": [
            {"kind": "item", "actor_guid": 1, "targets": [target],
             "id": "bandage", "after_checkpoint": "bandaged"},
            *[{"kind": "pass", "actor_guid": i, "id": "pass", "targets": []}
              for i in (1, 2, 3)],
        ],
        "decision_steps": [
            {"step": 0, "round": 2, "actor_guid": 1, "checkpoint": "a"},
            {"step": 2, "round": 2, "actor_guid": 2, "checkpoint": "b", "risks": ["door"]},
            {"step": 3, "round": 3, "actor_guid": 3, "checkpoint": "c"},
        ],
        "party_end": [{"hp": 14, "stress": 18, "alive": True}],
    }


class ControlTests(unittest.TestCase):
    def test_scope_and_pause_before_following_decision(self):
        play = Playback(route(), 1, 60, scope="step")
        # A free item is part of the same hero decision.
        play.index = 1
        self.assertIn("一步", play.stop_before_next())
        play.scope = "round"
        self.assertIsNone(play.stop_before_next())
        play.pause_on = ["door"]
        self.assertIn("死门", play.stop_before_next())
        play.index = 2
        self.assertIn("回合", play.stop_before_next())
        play.scope = "all"
        self.assertIsNone(play.stop_before_next())

    def test_replan_compares_final_party_not_remaining_damage(self):
        old, new = route(), route()
        new["party_end"][0]["hp"] -= 1
        mark_replan({"routes": [old, new]}, final_cost(old))
        self.assertNotIn("worse", old)
        self.assertTrue(new["worse"])
        self.assertIsNone(final_cost(dict(old, coverage="partial")))

    def test_legacy_settings_and_budget_validation(self):
        with TemporaryDirectory() as name:
            path = Path(name) / "steam-route-settings-v2.json"
            legacy = path.with_name("steam-route-settings.json")
            legacy.write_text(json.dumps({"search_width": 8}))
            self.assertEqual(load_settings(path)["search_width"], 8)
            budget = dict(hp=0, stress=12, rounds=2)
            path.write_text(json.dumps({"loot_budget": budget, "pause_on": []}))
            self.assertEqual(load_settings(path)["loot_budget"], budget)
            for value in (True, -1, 101):
                with self.assertRaises(ValueError):
                    read_settings({"loot_budget": dict(budget, hp=value)})
            with self.assertRaises(ValueError):
                read_settings({"pause_on": ["typo"]})

    def test_snapshot_guard_and_confirmation(self):
        with TemporaryDirectory() as name, patch("route_overlay012.combat_names", return_value={"trinkets": {}}):
            with RouteServer(Path(name) / "settings.json", wake_controls=Mock(), allow_auto=True) as server:
                row = route()
                row["decision_steps"][0]["risks"] = ["death"]
                self.assertEqual(hud_routes([row])[0]["first_risks"], ["death"])
                data = dict(battle={"checkpoint": "a", "decision_id": "id"}, routes=[row],
                            battle_progress="refining", search_request=12, settings=dict(server.settings))
                server.publish("ready", data=data)
                command = dict(kind="start", scope="step", route="r1", version=server.plan["route_version"])
                with self.assertRaises(ValueError):
                    server.submit_control(command)
                server.submit_control(dict(command, confirmed=True))
                self.assertEqual(server.take_control()[3], "step")
                for kind in ("freeze", "adopt"):
                    server.submit_control(dict(command, kind=kind))
                    self.assertIs(server.take_control()[2], row)
                server.save_settings(read_settings({"search_width": 2}))
                server.publish("ready", data=data)
                self.assertFalse(server.plan["routes"])
                with self.assertRaises(ValueError):
                    server.submit_control(dict(command, confirmed=True))


if __name__ == "__main__":
    unittest.main()
