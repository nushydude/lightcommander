"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { execFileSync } = require("node:child_process");

const REPO_ROOT = path.resolve(__dirname, "..");
const SCRIPT_PATH = path.join(REPO_ROOT, "scripts", "capture-screenshots.py");

test("capture-screenshots.py does not hardcode Public Documents Workspace", () => {
  const source = fs.readFileSync(SCRIPT_PATH, "utf8");
  assert.doesNotMatch(source, /Public\\Documents/i);
  assert.doesNotMatch(source, /Public\/Documents/i);
});

test("showcase_session isolates fixtures and preserves existing Workspace sentinel on success and failure", () => {
  const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "lc_shots_test_"));
  const sentinelDir = path.join(sandbox, "Workspace");
  const sentinelFile = path.join(sentinelDir, "keep-me.txt");
  fs.mkdirSync(sentinelDir, { recursive: true });
  fs.writeFileSync(sentinelFile, "user-owned-sentinel", "utf8");

  const pyCode = [
    "import importlib.util, json, sys",
    "from pathlib import Path",
    "script = Path(sys.argv[1])",
    "sandbox = Path(sys.argv[2])",
    "spec = importlib.util.spec_from_file_location('capture_screenshots', script)",
    "mod = importlib.util.module_from_spec(spec)",
    "spec.loader.exec_module(mod)",
    "",
    "# Success path",
    "with mod.showcase_session(base_dir=sandbox) as (ws, settings_path):",
    "    assert ws.name == 'Workspace'",
    "    assert ws.parent != sandbox",
    "    assert ws.parent.parent == sandbox",
    "    assert (ws / 'README.md').is_file()",
    "    assert (ws / 'app-icon.png').is_file()",
    "    data = json.loads(settings_path.read_text(encoding='utf-8'))",
    "    assert data['pins'][0]['path'] == str(ws)",
    "    owned_root = ws.parent",
    "assert not owned_root.exists()",
    "",
    "# Failure path",
    "failed_root = None",
    "try:",
    "    with mod.showcase_session(base_dir=sandbox) as (ws2, _):",
    "        failed_root = ws2.parent",
    "        assert failed_root != owned_root",
    "        raise RuntimeError('simulated capture failure')",
    "except RuntimeError:",
    "    pass",
    "assert failed_root is not None and not failed_root.exists()",
    "print('OK')",
  ].join("\n");

  try {
    const out = execFileSync("python", ["-c", pyCode, SCRIPT_PATH, sandbox], {
      encoding: "utf8",
    });
    assert.equal(out.trim(), "OK");
    assert.equal(fs.readFileSync(sentinelFile, "utf8"), "user-owned-sentinel");
  } finally {
    fs.rmSync(sandbox, { recursive: true, force: true });
  }
});
