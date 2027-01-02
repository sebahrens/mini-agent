import json
import os
import queue
import sys
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from mini_agent_client import ControlError, Session, build_args, query  # noqa: E402

FAKE = os.path.join(os.path.dirname(__file__), "fake_agent.py")


def fake(**kw):
    return Session(sys.executable, argv=[FAKE], **kw)


class ClientTests(unittest.TestCase):
    def test_build_args(self):
        args = build_args(prompt="--help", ask_timeout_secs=5, model="fast", extra_args=["--no-session"])
        self.assertEqual(args[0], "-p")
        self.assertEqual(args[-3:], ["--no-session", "--", "--help"])
        for flag in ["--input-format", "--stream-json-control", "--stream-json-schema", "--stream-json-ask-timeout", "--model"]:
            self.assertIn(flag, args)

    def test_query_rejects_blank_prompts_before_starting_the_subprocess(self):
        for prompt in ("", " \n\t"):
            with self.subTest(prompt=prompt), self.assertRaisesRegex(ValueError, "prompt must not be blank"):
                list(query(prompt, binary="./missing-mini-agent-test-binary"))

    def test_query_reports_a_premature_exit_after_yielding_preceding_records(self):
        records = query("hello", binary=sys.executable, argv=[
            "-c", "import sys; print('{\"type\": \"system\"}'); sys.exit(13)",
        ])
        self.assertEqual(next(records), {"type": "system"})
        with self.assertRaisesRegex(RuntimeError, r"before sending a result \(exit code 13\)"):
            next(records)

    def test_query_yields_an_application_error_result_from_a_nonzero_exit(self):
        result = {"type": "result", "is_error": True, "result": "provider error"}
        records = query("hello", binary=sys.executable, argv=[
            "-c", f"import sys; print({json.dumps(result)!r}); sys.exit(1)",
        ])
        self.assertEqual(list(records), [result])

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
