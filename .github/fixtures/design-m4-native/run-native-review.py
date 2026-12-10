import hashlib
import json
import os
from pathlib import Path
import re
import signal
import socket
import sqlite3
import subprocess
import sys
import time

fixture = Path(__file__).resolve().parent
binary = Path(sys.argv[1]).resolve(strict=True)
output = Path(sys.argv[2]).resolve()
expected_head = sys.argv[3]
assert sys.platform == "darwin" and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
assert os.getuid() != 0 and output.is_relative_to(Path(os.environ["RUNNER_TEMP"]).resolve())
output.mkdir(mode=0o700)
fake_home = output / "user"
fake_home.mkdir()
data = fake_home / ".hope-agent"
data.mkdir()
chrome = Path("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
assert chrome.is_file()
sha = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
read = lambda path: json.loads(path.read_text())

config = read(fixture / "synthetic-config.json")
assert not config["mcpServers"] and not config["channels"]["accounts"]
assert not config["autoUpdate"]["checkEnabled"] and not config["autoUpdate"]["autoDownload"]
assert all(not p["enabled"] and not p["apiKey"] and not p["models"] for p in config["providers"])
config["server"] = {"bindAddr": "127.0.0.1:0"}
config["browser"] = {
    "extension": {"enabled": False, "allowRawCdp": False},
    "profiles": {"managed": {
        "executablePath": str(chrome),
        "userDataDir": str(output / "capture-profile"),
        "headless": True,
        "extraArgs": ["--disable-background-networking", "--disable-component-update", "--disable-sync"],
    }},
}
(data / "config.json").write_text(json.dumps(config))
env = {key: os.environ[key] for key in ("PATH", "TMPDIR", "LANG", "USER", "LOGNAME") if key in os.environ}
env.update(HOME=str(fake_home), HA_DATA_DIR=str(data), HA_EVAL_NETWORK="deny")
sandbox = output / "loopback.sb"
sandbox.write_text('(version 1)\n(allow default)\n(deny network-outbound)\n'
                   '(allow network-outbound (remote ip "localhost:*"))\n')
launcher = ["/usr/bin/sandbox-exec", "-f", str(sandbox)]
network_test = """
import errno, socket, sys
with socket.create_connection(('127.0.0.1', int(sys.argv[1])), 2):
    pass
with socket.socket() as sock:
    sock.settimeout(2)
    try:
        sock.connect(('192.0.2.1', 80))
    except OSError as error:
        assert error.errno in (errno.EPERM, errno.EACCES), error
    else:
        raise AssertionError('non-loopback connection was allowed')
"""
with socket.socket() as listener:
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    subprocess.run([*launcher, sys.executable, "-c", network_test, str(listener.getsockname()[1])],
                   env=env, check=True, timeout=8)


def manifests():
    targets = ("Google/Chrome", "Google/Chrome Beta", "Google/Chrome Dev",
               "Google/Chrome Canary", "Chromium", "Microsoft Edge", "BraveSoftware/Brave-Browser")
    values = []
    for home in (Path.home(), fake_home):
        for target in targets:
            path = home / "Library/Application Support" / target / "NativeMessagingHosts/com.hope_agent.chrome.json"
            values.append(sha(path) if path.is_file() else None)
    return values


def logs():
    db = data / "logs.db"
    if not db.exists():
        return []
    try:
        with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=1) as conn:
            values = conn.execute("select message from logs where source = ? order by id", ("native_m4_fixture",)).fetchall()
    except sqlite3.OperationalError:
        return []
    return [json.loads(message) for (message,) in values]


def capture_processes():
    rows = subprocess.check_output(["ps", "-axo", "pid=,args="], text=True)
    return [int(row.split()[0]) for row in rows.splitlines() if str(output / "capture-profile") in row]


def capture_version():
    plist = chrome.parent.parent / "Info.plist"
    return subprocess.check_output(["/usr/libexec/PlistBuddy", "-c", "Print CFBundleShortVersionString", plist], text=True).strip()


def run(phase):
    path = output / (phase + ".log")
    seen = len(logs())
    with path.open("w") as app_log:
        child = subprocess.Popen([*launcher, str(binary)], env=env, stdout=app_log, stderr=subprocess.STDOUT,
                                 start_new_session=True)
        chrome_seen = set()
        try:
            deadline = time.monotonic() + 240
            while time.monotonic() < deadline:
                chrome_seen.update(capture_processes())
                for result in logs()[seen:]:
                    if result["step"] == "error":
                        raise RuntimeError(result)
                    if result["step"] == phase:
                        assert chrome_seen, "managed capture Chrome never observed"
                        return result, {"appPid": child.pid, "capturePids": sorted(chrome_seen)}
                if child.poll() is not None:
                    raise RuntimeError(f"native process exited before {phase} with {child.returncode}")
                time.sleep(0.35)
            raise TimeoutError(phase)
        except (RuntimeError, TimeoutError, AssertionError):
            # Report only fixture messages and the last app log lines from the disposable VM.
            print(path.read_text(errors="replace").splitlines()[-32:], flush=True)
            raise
        finally:
            try:
                os.killpg(child.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                child.wait(8)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait(5)
            for _ in range(20):
                remaining = capture_processes()
                if not remaining:
                    break
                for pid in remaining:
                    try:
                        os.kill(pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                time.sleep(0.2)
            assert not capture_processes(), "owned Chrome processes survived shutdown"


def sorted_revision_images(entries):
    return sorted(item["imageHash"] for item in entries.values())


before = manifests()
try:
    seed, seed_processes = run("seed")
    ids = [seed["projectId"], seed["artifactId"]]
    assert all(re.fullmatch(r"[a-fA-F0-9-]{36}", value) for value in ids)
    quality = data / "design/projects" / ids[0] / "artifacts" / ids[1] / "quality"
    seeded_disk = read(quality / "manifest.json")
    assert seed["accepted"]["revisionId"] == seeded_disk["revisionId"]
    reopen, reopen_processes = run("reopen")
finally:
    assert before == manifests(), "native messaging host manifests changed"
assert seed_processes["appPid"] != reopen_processes["appPid"]
assert reopen["before"] == seed["accepted"]
latest = read(quality / "manifest.json")
revisions = {revision["id"]: revision for revision in latest["revisions"]}
assert latest["revisionId"] == reopen["restored"]["revisionId"]
assert revisions[latest["revisionId"]]["restoredFrom"] == seed["original"]["revisionId"]
assert revisions[latest["revisionId"]]["operationId"] == reopen["restored"]["operationId"]
assert sorted_revision_images(latest["baselines"]) == sorted_revision_images(revisions[seed["original"]["revisionId"]]["baselines"])
assert sorted_revision_images(seeded_disk["baselines"]) == sorted(row["current"] for row in seed["compared"])
assert sorted_revision_images(latest["baselines"]) == sorted(row["baseline"] for row in seed["compared"])

verified_pairs = []
reviews = {entry["run"]["reviewId"]: entry["run"] for entry in latest["reviews"]}
for phase, rows, review_id, equal in (
    ("changed", seed["compared"], seed["changedReview"], False),
    ("reopen", reopen["compared"], reopen["replayReview"], True),
    ("restored", reopen["restoredPairs"], reopen["confirmationReview"], False),
):
    diffs = {(item["scenarioId"], item["viewport"]["width"], item["viewport"]["height"]): item
             for item in reviews[review_id]["diffs"]}
    assert len(diffs) == len(rows) == 6
    for row in rows:
        size = row["viewport"]["width"], row["viewport"]["height"]
        diff = diffs.pop((row["scenarioId"], *size))
        assert (diff["changedRatio"] == 0) is equal
        assert (row["current"] == row["baseline"]) is equal
        images = []
        for side in ("current", "baseline"):
            image_hash = row[side]
            assert image_hash == diff[side + "Hash"] and re.fullmatch("[0-9a-f]{64}", image_hash)
            png = quality / "screenshots" / (image_hash + ".png")
            header = png.read_bytes()[:24]
            assert header[:8] == b"\x89PNG\r\n\x1a\n"
            assert tuple(int.from_bytes(header[k:k+4], "big") for k in (16, 20)) == size
            images.append({"side": side, "imageHash": image_hash, "sha256": sha(png)})
        verified_pairs.append({"phase": phase, "scenario": row["scenarioId"], "viewport": size,
                               "changedRatio": diff["changedRatio"], "images": images})

runtime = {"macos": subprocess.check_output(["sw_vers", "-productVersion"], text=True).strip(),
           "webkit": subprocess.check_output(["/usr/libexec/PlistBuddy", "-c", "Print CFBundleVersion",
             "/System/Library/Frameworks/WebKit.framework/Resources/Info.plist"], text=True).strip(),
           "chrome": capture_version(), "image": os.environ.get("ImageVersion"), "source": expected_head,
           "binarySha256": sha(binary), "loopback_only_app_and_child_launch": True}
verdict = {"status": "passed", "runtime": runtime, "seed": seed, "reopen": reopen,
           "seedProcesses": seed_processes, "reopenProcesses": reopen_processes,
           "nativeMessagingManifestsUnchanged": True, "pairs": verified_pairs}
(output / "native-verdict.json").write_text(json.dumps(verdict, ensure_ascii=False, indent=2))
print("NATIVE_M4_VERDICT=" + json.dumps(verdict, ensure_ascii=False), flush=True)
