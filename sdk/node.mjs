#!/usr/bin/env node
// Works with Node and Bun. Set HERMORAH_BIN to the Hermorah executable.
import { spawn } from "node:child_process";
import readline from "node:readline";

export class HermorahSession {
  #child;
  #lines;
  #queue = [];
  #waiters = [];
  #counter = 0;

  constructor({ binary = process.env.HERMORAH_BIN || "hermorah", args = [] } = {}) {
    this.#child = spawn(binary, ["--rpc", ...args], { stdio: ["pipe", "pipe", "inherit"] });
    this.#lines = readline.createInterface({ input: this.#child.stdout });
    this.#lines.on("line", (line) => {
      const event = JSON.parse(line);
      const waiter = this.#waiters.shift();
      if (waiter) waiter(event);
      else this.#queue.push(event);
    });
  }

  #write(command) {
    this.#child.stdin.write(JSON.stringify(command) + "\n");
  }

  prompt(text, attachments = []) {
    this.#write({ type: "prompt", id: `prompt-${++this.#counter}`, prompt: text, attachments });
  }

  respond(requestId, response = "once") {
    this.#write({ type: "permission", request_id: requestId, response });
  }

  cancel() {
    this.#write({ type: "cancel" });
  }

  nextEvent() {
    if (this.#queue.length) return Promise.resolve(this.#queue.shift());
    return new Promise((resolve) => this.#waiters.push(resolve));
  }

  close() {
    this.#write({ type: "quit" });
    this.#child.stdin.end();
  }
}
