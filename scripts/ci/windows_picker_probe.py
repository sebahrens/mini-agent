#!/usr/bin/env python3
"""Exercise the published TUI on Windows ConPTY with an offline, paused SSE turn."""

from __future__ import annotations

import argparse
import http.server
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import threading
import time

from stub_provider import Handler, stream_chunks
from windows_console import Screen, enable_vt_output, run

WIDTH, HEIGHT = 100, 32
HOLD = 10.25
TRANSCRIPT = "picker-probe transcript line 10"
RESUMED = "picker-probe resumed SSE"
SUGGESTION = re.compile(r"^ *(?:▸ +)?/[a-z][a-z0-9-]*(?: |$)")


class ChatFixture(Handler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path != "/v1/chat/completions" or not body.get("stream"):
            self.send_error(400, "expected a streamed Chat Completions request")
            return
        server = self.server
        server.requests += 1
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        initial, final = stream_chunks(body["model"])
        initial["choices"][0]["delta"]["content"] = "".join(
            f"picker-probe transcript line {line}\n" for line in range(24)
        )
        self.send_chunk(initial)
        if server.resume.wait(45):
            initial["choices"][0]["delta"] = {"content": RESUMED}
            self.send_chunk(initial)
            self.send_chunk(final)
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()

    def send_chunk(self, chunk):
        self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
        self.wfile.flush()


def child(binary, output, work, port):
    for kind in ("CONFIG", "DATA", "CACHE", "STATE"):
        directory = work / kind.lower()
        directory.mkdir()
        os.environ[f"MINI_AGENT_{kind}_DIR"] = str(directory)
    os.environ.update({
        "HTTP_PROXY": "http://127.0.0.1:1", "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1", "NO_PROXY": "127.0.0.1",
    })
    (work / "config" / "config.toml").write_text(
        'provider = "probe"\nmodel = "gpt-4o"\n'
        'mcp_servers = {}\nenable_exa_mcp = false\nenable_context7_mcp = false\n'
        'enable_grepapp_mcp = false\nmodels_catalog_refresh_days = 0\nupdate_check = false\n'
        '[api_keys]\nprobe = "fixture-token"\n'
        '[custom_providers.probe]\nprovider_type = "openai"\n'
        f'base_url = "http://127.0.0.1:{port}/v1"\napi_style = "completions"\n',
        encoding="utf-8",
    )
    # Hosted elevated runners can create files owned by Administrators. Give
    # only this fresh fixture tree the current token's owner so mini-agent can
    # establish its normal private ACLs.
    user = subprocess.check_output(["whoami.exe"], text=True).strip()
    ownership = subprocess.run(
        ["icacls.exe", work, "/setowner", user, "/T", "/Q"],
        capture_output=True, text=True,
    )
    if ownership.returncode:
        raise RuntimeError(f"cannot set fixture owner: {ownership.stdout}{ownership.stderr}")
    screen = Screen(WIDTH, HEIGHT)
    command = [binary, "--provider", "probe", "--no-session", "--no-tools", "--no-sandbox"]
    with (
        open("CONIN$", "rb") as console_input,
        open("CONOUT$", "wb") as console_output,
        (output / "app-stderr.log").open("wb") as app_stderr,
    ):
        enable_vt_output(console_output)
        return sample_application(command, work, output, screen, console_input, console_output, app_stderr)


def sample_application(command, work, output, screen, console_input, console_output, app_stderr):
    with subprocess.Popen(
        command, cwd=work, stdin=console_input, stdout=console_output, stderr=app_stderr,
    ) as app:
        try:
            with (output / "screen.jsonl").open("w", buffering=1, encoding="utf-8") as capture:
                previous = None
                last_sample = last_write = time.perf_counter_ns()
                max_gap = count = 0
                while app.poll() is None:
                    rows = screen.sample()
                    now = time.perf_counter_ns()
                    count += 1
                    max_gap = max(max_gap, now - last_sample)
                    if rows != previous or now - last_write >= 500_000_000:
                        capture.write(json.dumps({
                            "ns": now, "samples": count, "max_gap_ns": max_gap,
                            "rows": [text for text, _ in rows],
                            "attributes": [attrs.hex() for _, attrs in rows],
                        }) + "\n")
                        previous, last_write, max_gap = rows, now, 0
                    last_sample = now
                    time.sleep(0.005)
            (output / "app-exit.txt").write_text(f"{app.returncode}\n", encoding="utf-8")
            return app.returncode
        finally:
            if app.poll() is None:
                app.kill()


def input_text(sample, input_row):
    row = sample["rows"][input_row]
    if row == ">":
        return False, ""
    if row.startswith("> "):
        return False, row[2:]
    if re.match(r"^[\u2800-\u28ff*](?: |$)", row):
        return True, row[2:]
    return None, None


def suggestions(sample, input_row):
    # The separator is directly above the input. Picker rows end above it.
    return [
        index for index in range(input_row - 1)
        if SUGGESTION.match(sample["rows"][index])
    ]


def summarize(samples, input_row, popup_rows):
    tracked_rows = sorted(set(popup_rows).union(*(suggestions(sample, input_row) for sample in samples)))

    def picker_cells(sample):
        return tuple(
            (sample["rows"][index], sample["attributes"][index]) for index in tracked_rows
        )

    def input_cells(sample):
        # Drop the two prompt columns, including the animated running marker.
        return input_text(sample, input_row)[1], sample["attributes"][input_row][8:]

    def transitions(key):
        return sum(key(left) != key(right) for left, right in zip(samples, samples[1:]))

    return {
        "native_samples": samples[-1]["samples"] - samples[0]["samples"] + 1,
        "max_sample_gap_ms": max(sample["max_gap_ns"] for sample in samples) / 1e6,
        "input_changes": transitions(input_cells),
        "picker_changes": transitions(picker_cells),
        "prompt_changes": transitions(lambda sample: sample["rows"][input_row][:2]),
        "start_ns": samples[0]["ns"], "end_ns": samples[-1]["ns"],
        "duration_ms": (samples[-1]["ns"] - samples[0]["ns"]) / 1e6,
        "input_row": input_row,
        "picker_rows": popup_rows,
        "input": input_text(samples[-1], input_row)[1],
        "suggestions": [samples[-1]["rows"][index] for index in suggestions(samples[-1], input_row)],
    }


def probe(binary, output, work):
    fixture = http.server.ThreadingHTTPServer(("127.0.0.1", 0), ChatFixture)
    fixture.resume = threading.Event()
    fixture.requests = 0
    threading.Thread(target=fixture.serve_forever, daemon=True).start()
    windows = platform.win32_ver()
    version = subprocess.check_output([binary, "--version"], cwd=work, text=True).strip()
    summary = {
        "binary_version": version, "console": "Windows ConPTY / ReadConsoleOutputW",
        "windows": windows, "runner_image": os.environ.get("ImageVersion"),
        "columns": WIDTH, "rows": HEIGHT, "states": {},
    }

    def drive(keys):
        with (output / "actions.jsonl").open("w", buffering=1) as actions:
            def send(data):
                actions.write(json.dumps({"ns": time.perf_counter_ns(), "keys": data.decode()}) + "\n")
                keys.write(data)

            screen_file = output / "screen.jsonl"
            deadline = time.monotonic() + 20
            while not screen_file.exists() and time.monotonic() < deadline:
                time.sleep(0.02)

            with screen_file.open(encoding="utf-8") as capture:
                def wait_for(predicate, timeout):
                    deadline = time.monotonic() + timeout
                    while time.monotonic() < deadline:
                        position = capture.tell()
                        line = capture.readline()
                        if line.endswith("\n"):
                            sample = json.loads(line)
                            if predicate(sample):
                                return sample
                        else:
                            capture.seek(position)
                            time.sleep(0.01)
                    raise RuntimeError(f"screen condition not reached in {timeout}s")

                startup = wait_for(lambda sample: ">" in sample["rows"][-5:], 20)
                input_row = startup["rows"].index(">", HEIGHT - 5)

                def observe(label, typed, running, picker, transcript=None):
                    actions.write(json.dumps({"ns": time.perf_counter_ns(), "observe": label}) + "\n")

                    def expected(sample):
                        rows = suggestions(sample, input_row)
                        return (
                            input_text(sample, input_row) == (running, typed)
                            and bool(rows) == picker
                            and (typed in ("", "/") or not picker or any(
                                "/model" in sample["rows"][row] for row in rows
                            ))
                            and (transcript is None or any(transcript in row for row in sample["rows"]))
                        )

                    first = wait_for(expected, 12)
                    start = wait_for(
                        lambda sample: sample["ns"] >= first["ns"] + 250_000_000 and expected(sample), 4,
                    )
                    rows = suggestions(start, input_row)
                    if not rows:
                        # Track the previously occupied band after dismissal, too.
                        previous = next(reversed(summary["states"].values()), {})
                        rows = previous.get("picker_rows", [])
                    samples = [start]
                    until = start["ns"] + int(HOLD * 1e9)
                    while samples[-1]["ns"] < until:
                        samples.append(wait_for(lambda sample: True, 4))
                    summary["states"][label] = summarize(samples, input_row, rows)
                    summary["states"][label]["unexpected_screen_records"] = sum(
                        not expected(sample) for sample in samples
                    )
                    if not expected(samples[-1]):
                        raise RuntimeError(f"{label} ended without its expected native screen")

                send(b"probe request\r")
                wait_for(lambda sample: any(TRANSCRIPT in row for row in sample["rows"]), 15)
                send(b"/mod")
                observe("active-mod", "/mod", True, True, TRANSCRIPT)
                actions.write(json.dumps({"ns": time.perf_counter_ns(), "fixture": "resume"}) + "\n")
                fixture.resume.set()
                observe("after-turn-mod", "/mod", False, True, TRANSCRIPT)
                send(b"\x1b")
                wait_for(lambda sample: (
                    input_text(sample, input_row) == (False, "/")
                    and not suggestions(sample, input_row)
                ), 5)
                send(b"\x7fordinary")
                observe("idle-text", "ordinary", False, False, RESUMED)
                send(b"\x7f" * len("ordinary") + b"/")
                observe("idle-slash", "/", False, True)
                send(b"mod")
                observe("idle-mod", "/mod", False, True)
                send(b"el")
                observe("idle-model", "/model", False, True)
                send(b"\x7f")
                observe("idle-backspace", "/mode", False, True)
                send(b"\x1b")
                observe("idle-escape", "/", False, False)
                send(b"\x7f/quit\r")

    try:
        run(
            [sys.executable, str(Path(__file__).resolve()), str(binary), str(output),
             str(work), "--fixture-port", str(fixture.server_port)],
            WIDTH, HEIGHT, output, drive,
        )
        if fixture.requests != 1:
            raise RuntimeError(f"expected one local completion, got {fixture.requests}")
    finally:
        fixture.resume.set()
        fixture.shutdown()
        fixture.server_close()
        summary["fixture_requests"] = fixture.requests
        if (output / "conpty.bin").exists() and (output / "conpty-chunks.jsonl").exists():
            data = (output / "conpty.bin").read_bytes()
            chunks = [
                json.loads(line) for line in (output / "conpty-chunks.jsonl").read_text().splitlines()
            ]
            for state in summary["states"].values():
                emitted = b"".join(
                    data[chunk["offset"]:chunk["offset"] + chunk["size"]]
                    for chunk in chunks if state["start_ns"] <= chunk["ns"] <= state["end_ns"]
                )
                state.update(conpty_bytes=len(emitted), conpty_model_tokens=emitted.count(b"/model"))
        print(json.dumps(summary, indent=2))
        (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("work", type=Path)
    parser.add_argument("--fixture-port", type=int)
    args = parser.parse_args()
    paths = tuple(path.resolve() for path in (args.binary, args.output, args.work))
    if args.fixture_port is not None:
        return child(*paths, args.fixture_port)
    paths[1].mkdir()
    paths[2].mkdir()
    probe(*paths)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
