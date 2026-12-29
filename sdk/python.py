#!/usr/bin/env python3
"""Thin synchronous Python wrapper around Hermorah's newline-JSON RPC."""
import json
import os
import subprocess


class HermorahSession:
    def __init__(self, binary=None, args=None):
        binary = binary or os.environ.get("HERMORAH_BIN", "hermorah")
        self.process = subprocess.Popen(
            [binary, "--rpc", *(args or [])],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self.counter = 0

    def _write(self, command):
        self.process.stdin.write(json.dumps(command) + "\n")
        self.process.stdin.flush()

    def prompt(self, text, attachments=None):
        self.counter += 1
        self._write({"type": "prompt", "id": f"prompt-{self.counter}", "prompt": text, "attachments": attachments or []})

    def respond(self, request_id, response="once"):
        self._write({"type": "permission", "request_id": request_id, "response": response})

    def cancel(self):
        self._write({"type": "cancel"})

    def next_event(self):
        line = self.process.stdout.readline()
        return json.loads(line) if line else None

    def close(self):
        self._write({"type": "quit"})
        self.process.stdin.close()
        self.process.wait()


if __name__ == "__main__":
    session = HermorahSession()
    session.prompt("Hello")
    while True:
        event = session.next_event()
        if event is None:
            break
        print(json.dumps(event))
        if event.get("event", {}).get("type") == "turn_finished":
            session.close()
            break
