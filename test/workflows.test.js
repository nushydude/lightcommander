"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");

const dir = path.resolve(__dirname, "..", ".github", "workflows");
const workflows = fs
  .readdirSync(dir)
  .filter((name) => /\.ya?ml$/.test(name))
  .map((name) => ({
    name,
    lines: fs.readFileSync(path.join(dir, name), "utf8").split(/\r?\n/),
  }));

/** Splits a workflow into its jobs, by the two-space indent of the job names. */
function jobsOf(lines) {
  const jobs = new Map();
  let current = null;
  for (const line of lines.slice(lines.indexOf("jobs:") + 1)) {
    const header = line.match(/^ {2}([\w-]+):\s*$/);
    if (header) {
      current = [];
      jobs.set(header[1], current);
    } else {
      current?.push(line);
    }
  }
  return jobs;
}

test("every workflow action is pinned to a full commit SHA with its version in a comment", () => {
  let seen = 0;
  for (const { name, lines } of workflows) {
    lines.forEach((line, i) => {
      if (!/^\s*(-\s+)?uses:/.test(line)) return;
      seen++;
      assert.match(line, /uses: [\w./-]+@[0-9a-f]{40} # \S+/, `${name}:${i + 1}`);
    });
  }
  assert.ok(seen > 0, "no actions found");
});

test("only the release publish job can write repository contents, and it runs no repository code", () => {
  const writers = [];
  for (const { name, lines } of workflows) {
    assert.ok(lines.includes("jobs:"), name);
    assert.ok(!lines.some((line) => /write-all/.test(line)), name);
    const top = lines.slice(0, lines.indexOf("jobs:"));
    assert.ok(top.includes("permissions:"), `${name} must restrict the default token`);
    assert.ok(!top.some((line) => /contents:\s*write/.test(line)), name);
    for (const [job, body] of jobsOf(lines)) {
      if (body.some((line) => /contents:\s*write/.test(line))) writers.push({ job, body });
    }
  }
  assert.deepEqual(writers.map((w) => w.job), ["publish-release"]);
  const text = writers[0].body.join("\n");
  assert.doesNotMatch(text, /actions\/checkout|rust-cache|setup-node|\b(node|npm|cargo)\s/);
  assert.match(text, /sha256sum --check --strict/);
});
