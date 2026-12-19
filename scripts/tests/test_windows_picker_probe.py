import io
import sys
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from windows_picker_probe import ChatFixture, RESUMED, TRANSCRIPT, input_text, suggestions, summarize


class WindowsPickerProbeTests(unittest.TestCase):
    def test_native_cells_ignore_prompt_animation_and_detect_transient_picker_loss(self):
        def sample(ns, picker, prompt, attributes="00000000"):
            return {
                "ns": ns, "samples": ns, "max_gap_ns": 5_000_000,
                "rows": ["transcript", picker, "────", f"{prompt} /mod", "status"],
                "attributes": ["00", "00", "00", attributes + "1234", "00"],
            }

        frames = [
            sample(1, "▸ /model", "⠋"),
            sample(2, "transcript", "⠙", attributes="11111111"),
            sample(3, "▸ /model", "⠹"),
        ]
        self.assertEqual(input_text(frames[0], 3), (True, "/mod"))
        self.assertEqual(suggestions(frames[0], 3), [1])
        self.assertEqual(suggestions(frames[1], 3), [])
        result = summarize(frames, 3, [1])
        self.assertEqual(result["input_changes"], 0)
        self.assertEqual(result["picker_changes"], 2)
        self.assertEqual(result["prompt_changes"], 2)

    def test_fixture_waits_until_resumed_and_finishes_the_stream(self):
        reached_pause = threading.Event()
        resume = threading.Event()
        fixture = ChatFixture.__new__(ChatFixture)
        body = b'{"stream":true,"model":"fixture"}'
        fixture.rfile = io.BytesIO(body)
        fixture.wfile = io.BytesIO()
        fixture.headers = {"Content-Length": str(len(body))}
        fixture.path = "/v1/chat/completions"
        fixture.send_response = lambda status: self.assertEqual(status, 200)
        fixture.send_header = lambda *args: None
        fixture.end_headers = lambda: None

        def hold(timeout):
            reached_pause.set()
            return resume.wait(timeout)

        fixture.server = SimpleNamespace(requests=0, resume=SimpleNamespace(wait=hold))
        thread = threading.Thread(target=fixture.do_POST)
        thread.start()
        try:
            self.assertTrue(reached_pause.wait(5))
            first = fixture.wfile.getvalue().decode()
            self.assertIn(TRANSCRIPT, first)
            self.assertNotIn(RESUMED, first)
        finally:
            resume.set()
            thread.join(timeout=5)
        self.assertFalse(thread.is_alive())
        final = fixture.wfile.getvalue().decode()
        self.assertIn(RESUMED, final)
        self.assertIn('"finish_reason": "stop"', final)
        self.assertTrue(final.endswith("data: [DONE]\n\n"))
        self.assertEqual(fixture.server.requests, 1)



if __name__ == "__main__":
    unittest.main()
