"""Regression coverage for the Steam worker's shared-memory reply reader."""
import io
import unittest
from types import SimpleNamespace
from unittest.mock import Mock

from steam_route_overlay import REPLY_WINDOW, read_worker_reply


class RouteReplyTests(unittest.TestCase):
    def test_large_plan_and_following_reply_keep_their_boundaries(self):
        # Split a UTF-8 character across windows and exceed the old pipe budget.
        prefix = b'{"plan":{"routes":["'
        label = "a" * (REPLY_WINDOW - len(prefix) - 1) + "金" * (8 * 1024 * 1024)
        payload = prefix + label.encode() + b'","last"]}}'
        worker = SimpleNamespace(reply_map=bytearray(REPLY_WINDOW), stdin=io.StringIO())

        def frames():
            for offset in range(0, len(payload), REPLY_WINDOW):
                chunk = payload[offset:offset + REPLY_WINDOW]
                worker.reply_map[:len(chunk)] = chunk
                yield f"@{len(chunk)}\n"
            yield "@0\n"
            yield '{"status":"snapshot_retry","sequence":2}\n'

        worker.stdout = Mock(readline=Mock(side_effect=frames()))
        self.assertEqual(read_worker_reply(worker)["plan"]["routes"], [label, "last"])
        chunks = (len(payload) + REPLY_WINDOW - 1) // REPLY_WINDOW
        self.assertEqual(worker.stdin.getvalue(), "+\n" * chunks)
        self.assertEqual(read_worker_reply(worker)["sequence"], 2)

    def test_interrupted_reply_is_reported_as_worker_exit(self):
        for wire in ('{"plan":"unfinished', "@2\n", "@2\n@0"):
            worker = SimpleNamespace(stdout=io.StringIO(wire), stdin=io.StringIO(), reply_map=b"{}")
            self.assertIsNone(read_worker_reply(worker))


if __name__ == "__main__":
    unittest.main()
