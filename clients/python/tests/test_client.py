import json
import os
import queue
import sys
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from mini_agent_client import ControlError, Session, build_args  # noqa: E402

FAKE = os.path.join(os.path.dirname(__file__), "fake_agent.py")


def fake(**kw):
    return Session(sys.executable, argv=[FAKE], **kw)


class ClientTests(unittest.TestCase):
    def test_build_args(self):
        args = build_args(prompt="hi", ask_timeout_secs=5, model="fast")
        self.assertEqual(args[:2], ["-p", "hi"])
        for flag in ["--input-format", "--stream-json-control", "--stream-json-schema", "--stream-json-ask-timeout", "--model"]:
            self.assertIn(flag, args)

    def test_turn_with_permission_callback(self):
        seen = []

        def allow(name, tool_input, ask):
            seen.append((name, tool_input))
            return {"behavior": "allow"}

        with fake(can_use_tool=allow) as session:
            session.send("run ls")
            records = list(session.turn())
        self.assertEqual(seen, [("shell", {"command": "ls"})])
        self.assertEqual(records[-1]["result"], "allowed")
        self.assertFalse(any(r["type"] == "control_request" for r in records))

    def test_deny_default_interrupt_and_errors(self):
        with fake() as session:
            session.send("run ls")
            self.assertEqual(list(session.turn())[-1]["result"], "denied")
            session.send("wait")
            self.assertEqual(session.interrupt(), {})
            self.assertEqual(list(session.turn())[-1]["result"], "interrupted")
            self.assertEqual(session.initialize(), {"protocol": "mini-agent-control/1"})
            with self.assertRaises(ControlError):
                session.set_model("x")

    def test_callback_exception_denies(self):
        def boom(*_):
            raise RuntimeError("no")

        with fake(can_use_tool=boom) as session:
            session.send("run ls")
            self.assertEqual(list(session.turn())[-1]["result"], "denied")

    def test_requests_fail_after_exit(self):
        session = fake()
        session.close()
        with self.assertRaises(ControlError):
            session.interrupt()
        self.assertEqual(list(session.messages()), [])

    def test_timed_out_controls_release_their_pending_queues(self):
        with fake() as session:
            self.assertEqual(session.initialize(), {"protocol": "mini-agent-control/1"})
            with patch("mini_agent_client._CONTROL_TIMEOUT_SECS", 0.01):
                for _ in range(3):
                    with self.assertRaises(queue.Empty):
                        session.control("no_reply")
            with session._lock:
                self.assertEqual(session._pending, {})
            self.assertEqual(session.initialize(), {"protocol": "mini-agent-control/1"})

    def test_malformed_stdout_records_do_not_interrupt_delivery_or_eof(self):
        records = [
            None,
            {"type": 1},
            {"type": "control_response", "response": {"request_id": []}},
            {"type": "control_request", "request_id": "bad", "request": "bad"},
            {"type": "control_request", "request": {"subtype": "can_use_tool"}},
            {"type": "future_record", "extra": True},
            {"type": "result", "result": "ok"},
        ]
        stdout = b"\xff\n" + "".join(json.dumps(record) + "\n" for record in records).encode("utf-8")
        with Session(sys.executable, argv=["-c", f"import sys; sys.stdout.buffer.write({stdout!r})"]) as session:
            received = queue.Queue()
            threading.Thread(
                target=lambda: received.put(list(session.messages())), daemon=True,
            ).start()
            self.assertEqual(received.get(timeout=5), records[-2:])


if __name__ == "__main__":
    unittest.main()
