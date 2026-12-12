"""Prepare a source-free full remote schematic trial for one Codex model.

usage: prepare.py <name> <model>
"""
from pathlib import Path
import hashlib, json, shutil, subprocess, sys

base = Path(__file__).resolve().parent
name, model = sys.argv[1], sys.argv[2]
root = base / name
effort, deadline_s, max_turns = "medium", 1800, 120
binary = Path("/home/okhsunrog/code/rust/foilfern/target/release/foilfern-mcp")
repo = binary.parents[2]
snapshot = base / "snapshot-workspace"
# Task text of the recorded GPT-6.2 Sol trial (API 63 binary), whose limits
# already match: 120 turns, 30 minutes.
recorded = repo / "docs/benchmarks/esk8-remote-sol62/prompt.txt"
recorded_root = "/home/okhsunrog/tmp_zfs/codex_tmp/foilfern-remote-sol62/sol"
EXTRA = (
    "Before placing IC support circuitry by explicit coordinates, try design_preview "
    "anchors on at least one support group (for example the nRF52840 DEC decoupling) "
    "and use them where they work. Report in design-notes.md where anchors, blocks or "
    "automatic wire groups did not fit and why."
)

head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
info = json.loads(subprocess.check_output([str(binary), "call", "server_info", "{}"]))["response"]["structuredContent"]["result"]
assert info["build"]["source_commit"] == head, (info["build"], head)
assert info["build"]["tracked_source_state"] == "clean"
assert info["build"]["cargo_profile"] == "release"
catalog = json.loads(subprocess.check_output([str(binary), "tools"]))

if root.exists():
    sys.exit(f"{root} exists; remove it to prepare a fresh trial")
for sub in ["bin", "case/work", "tmp", "uv-cache", "codex-state"]:
    (root / sub).mkdir(parents=True)
shutil.copy2(binary, root / "bin/foilfern-mcp")
shutil.copytree(snapshot, root / "workspace")
calls = [
    {"tool": "library_rescan"},
    {"tool": "project_create", "arguments": {"name": "Esk8 Remote", "directory": str(root / "case/project"), "author": "okhsunrog", "create_board": False}},
    {"tool": "project_save"},
]
subprocess.run([str(root / "bin/foilfern-mcp"), "--workspace", str(root / "workspace"), "batch", "-"], input=json.dumps(calls), text=True, check=True, stdout=subprocess.DEVNULL)
shutil.copy2(Path.home() / ".codex/auth.json", root / "codex-state/auth.json")
(root / "codex-state/auth.json").chmod(0o600)
(root / "tools.json").write_text(json.dumps(catalog, indent=2) + "\n")
(root / "pyproject.toml").write_text('[project]\nname="remote-trial"\nversion="0.1.0"\nrequires-python=">=3.13"\ndependencies=[]\n')

old = recorded.read_text()
task = old[: old.index("SERVER STARTING INSTRUCTIONS")].replace(recorded_root, str(root))
assert "120 model turns and a 30-minute session deadline" in task and recorded_root not in task
marker = "Use orderly functional grouping and appropriate schematic pages."
assert task.count(marker) == 1
task = task.replace(marker, marker + " " + EXTRA, 1)
prompt = task + "SERVER STARTING INSTRUCTIONS\n" + catalog["instructions"] + "\n\nFULL TOOL CATALOG\n"
prompt += "\n\n".join(f"## {t['name']}\n\n{t.get('description', '')}" for t in catalog["tools"])
(root / "case/prompt.txt").write_text(prompt)
fixture = {
    "model": model, "reasoning_effort": effort, "client": subprocess.check_output(["codex", "--version"], text=True).strip(),
    "source_access": False, "binary": info, "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
    "normalized_prompt_sha256": hashlib.sha256(prompt.replace(str(root), "@ROOT@").encode()).hexdigest(),
    "catalog_tools": len(catalog["tools"]), "cpu_affinity": [0, 1], "deadline_s": deadline_s,
    "max_model_turns": max_turns, "scenario": "esk8_remote_full", "prompt_extra": EXTRA,
    "workspace_snapshot": "library files of the API 63 trial snapshot; index rebuilt at preparation",
}
(root / "case/fixture.json").write_text(json.dumps(fixture, indent=2) + "\n")
print(json.dumps({k: fixture[k] for k in ["model", "reasoning_effort", "sha256", "normalized_prompt_sha256", "catalog_tools"]}))
