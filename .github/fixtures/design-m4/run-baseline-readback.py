import argparse
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import signal
import socket
import subprocess
import sys
import time
from urllib.request import ProxyHandler, Request, build_opener

scripts = Path(__file__).resolve().parent
parser = argparse.ArgumentParser(description="Run the synthetic Design workflow in an installed Chromium browser.")
parser.add_argument("--repo", required=True, type=Path)
parser.add_argument("--server", required=True, type=Path, help="Freshly built hope-agent-server")
parser.add_argument("--chrome", required=True, type=Path, help="Existing compatible Chromium executable")
parser.add_argument("--head", required=True)
parser.add_argument("--output", required=True, type=Path, help="New evidence directory outside the worktree")
args = parser.parse_args()
repo, binary, chrome, out = (value.resolve() for value in (args.repo, args.server, args.chrome, args.output))
fixture = out / "http-fixture"
windows = sys.platform == "win32"
if not windows and os.geteuid() == 0:
    parser.error("Use an unprivileged test account.")
assert binary.is_file() and chrome.is_file()
assert not out.is_relative_to(repo) and not out.exists()
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    address = sock.getsockname()
base = f"http://127.0.0.1:{address[1]}"
loopback = build_opener(ProxyHandler({}))
frontend_hash = hashlib.sha256((repo/'dist/index.html').read_bytes()).hexdigest()
stamp = lambda: dt.datetime.now(dt.timezone.utc).isoformat()
read = lambda p: json.loads(p.read_text(encoding="utf-8"))
sha = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()

def save(name, value):
    (out/name).write_text(json.dumps(value, ensure_ascii=False, indent=2)+'\n', encoding="utf-8")

def git(*args):
    return subprocess.check_output(['git',*args], cwd=repo, text=True).strip()

assert not git("status", "--porcelain")
assert git("rev-parse", "HEAD") == args.head
out.mkdir(mode=0o700)
fixture.mkdir(mode=0o700)
cfg = read(scripts / "synthetic-config.json")
assert not cfg["mcpServers"] and not cfg["channels"]["accounts"] and not cfg["autoUpdate"]["checkEnabled"]
assert all(not p["enabled"] and not p["apiKey"] and not p["models"] and not p["authProfiles"] for p in cfg["providers"])
cfg["server"] = {"bindAddr": f"127.0.0.1:{address[1]}"}
cfg["browser"] = {
    "extension": {"enabled": False, "allowRawCdp": False},
    "profiles": {"managed": {
        "executablePath": str(chrome),
        "userDataDir": str(fixture / "browser-profile"),
        "headless": True,
        "extraArgs": ["--disable-background-networking", "--disable-component-update", "--disable-sync"],
    }},
}
(fixture / "config.json").write_text(json.dumps(cfg), encoding="utf-8")

def manifest_readback():
    home = Path.home()
    name = "com.hope_agent.chrome"
    if windows:
        import winreg
        key = r"Software\Google\Chrome\NativeMessagingHosts" + "\\" + name
        registered = None
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as handle:
                registered = winreg.QueryValueEx(handle, "")[0]
        except FileNotFoundError:
            pass
        local = Path(os.environ.get("LOCALAPPDATA", home / "AppData" / "Local"))
        candidates = {local / "HopeAgent" / "extension" / (name + ".json")}
    else:
        registered = None
        if sys.platform == "darwin":
            parent = home / "Library" / "Application Support"
            browsers = ["Google/Chrome", "Google/Chrome Beta", "Google/Chrome Dev",
                        "Google/Chrome Canary", "Chromium", "Microsoft Edge", "BraveSoftware/Brave-Browser"]
        else:
            parent = home / ".config"
            browsers = ["google-chrome", "google-chrome-beta", "google-chrome-unstable",
                        "chromium", "microsoft-edge", "BraveSoftware/Brave-Browser"]
        candidates = {parent / browser / "NativeMessagingHosts" / (name + ".json") for browser in browsers}
    files = []
    for manifest in sorted(candidates):
        if manifest.exists():
            files.append(dict(path=str(manifest), sha256=sha(manifest), mtime_ns=manifest.stat().st_mtime_ns))
        else:
            files.append(dict(path=str(manifest), sha256=None, mtime_ns=None))
    registry = hashlib.sha256(str(registered).encode()).hexdigest() if registered is not None else None
    return dict(files=files, registry_sha256=registry)

def wait_for(fn, seconds, description):
    deadline = time.monotonic()+seconds
    while time.monotonic()<deadline:
        try:
            if value:=fn():
                return value
        except OSError:
            pass
        time.sleep(0.15)
    raise RuntimeError('Timed out waiting for '+description)

def create(path, value):
    request = Request(base+path, data=json.dumps(value).encode(), headers={'Content-Type':'application/json'}, method='POST')
    with loopback.open(request,timeout=20) as response:
        return json.load(response)

def seed():
    project = create('/api/design/projects', {'input':{'title':'TSX visual review fixture'}})
    source = (scripts/'cart-state.tsx.txt').read_text(encoding='utf-8')
    artifacts = []
    upgraded = source.replace('Compiled cart state</h1>', 'Revised cart component</h1>')
    assert upgraded != source
    css = 'main { padding: 28px; min-height: 260px; color: #101010; } #status { font-size: 32px; }'
    for title, body in [('Compiled cart state',source),('Changed compiled cart',upgraded)]:
        artifact = create('/api/design/artifacts', {'input':{'projectId':project['id'],'kind':'component','title':title,'bodyHtml':body,'css':css}})
        assert artifact['kind']=='component' and artifact['status']=='ready', artifact['status']
        folder = fixture/'design/projects'/project['id']/'artifacts'/artifact['id']
        assert 'React.createElement("main"' in (folder/'index.html').read_text(encoding="utf-8")
        artifacts.append((artifact,folder))
    (original,original_dir),(_,changed_dir) = artifacts
    version = original_dir/'versions/2/source'
    version.mkdir(parents=True)
    for file in (changed_dir/'source').iterdir():
        (version/file.name).write_bytes(file.read_bytes())
    static_project = create('/api/design/projects', {'input':{'title':'Deterministic findings fixture'}})
    body = '<main><header><h1>Static check</h1></header><section><h2>Order details</h2><p>Review the items in your order before choosing delivery.</p><p>Each order is packed independently and can be edited before payment.</p></section><button hidden></button></main>'
    static_artifact = create('/api/design/artifacts', {'input':{'projectId':static_project['id'],'kind':'web','title':'Static check page','bodyHtml':body}})
    assert static_artifact['status'] == 'ready', static_artifact['status']
    save('fixture-ids.json',{'project':project['id'],'artifact':original['id'],
                            'staticProject': static_project['id'], 'staticArtifact': static_artifact['id']})

def stop(child):
    if windows:
        if child.poll() is None:
            subprocess.run(["taskkill", "/PID", str(child.pid), "/T", "/F"], capture_output=True, timeout=12)
        child.wait(timeout=10)
        return
    try:
        os.killpg(child.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        child.wait(timeout=8)
    except subprocess.TimeoutExpired:
        os.killpg(child.pid, signal.SIGKILL)
        child.wait(timeout=5)

def fixture_chrome_pids(profile=out):
    marker = "--user-data-dir=" + str(profile)
    if windows:
        env = dict(os.environ, HA_M4_PROFILE_PREFIX=marker)
        query = ("Get-CimInstance Win32_Process -Filter \"Name = 'chrome.exe' OR Name = 'chromium.exe' OR Name = 'msedge.exe'\" "
                 "| Where-Object { $_.CommandLine -and $_.CommandLine.Contains($env:HA_M4_PROFILE_PREFIX) } "
                 "| ForEach-Object { $_.ProcessId }")
        listing = subprocess.check_output(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", query], env=env, text=True, timeout=15)
        return [int(line) for line in listing.splitlines() if line.strip()]
    listing = subprocess.check_output(["ps", "-axo", "pid=,args="], text=True, timeout=8)
    return [int(line.strip().split(maxsplit=1)[0]) for line in listing.splitlines() if marker in line]

def read_browser_identity(port, pid, profile):
    assert 0 < port < 65536 and pid in fixture_chrome_pids(profile), "expected isolated browser is not running"
    with loopback.open(f"http://127.0.0.1:{port}/json/version", timeout=5) as response:
        info = json.load(response)
    assert re.fullmatch(r"(?:HeadlessChrome|Chrome|Chromium)/[0-9.]+", info["Browser"])
    return {"pid": pid, "browser": info["Browser"], "revision": info["WebKit-Version"],
            "javascript_engine": info["V8-Version"], "protocol": info["Protocol-Version"],
            "user_agent": info["User-Agent"]}


def capture_identity(server_log, ui_identity):
    profile = fixture / "browser-profile"
    launches = re.findall(r"Spawned Chrome pid=(\d+) port=(\d+) udd=(.+)$",
                          server_log.read_text(encoding="utf-8"), re.MULTILINE)
    matches = [(int(pid), int(port)) for pid, port, udd in launches if Path(udd.strip()) == profile]
    assert len(matches) == 1, "expected exactly one managed Chrome launch for the fixture profile"
    pid, port = matches[0]
    assert pid != ui_identity["pid"], "UI and capture browser must be separate processes"
    return read_browser_identity(port, pid, profile)


def closed():
    with socket.socket() as sock:
        sock.settimeout(1)
        return sock.connect_ex(address) != 0

env = {k:os.environ[k] for k in ('PATH','TMPDIR','TMP','TEMP','LANG','SYSTEMROOT','WINDIR','LOCALAPPDATA','APPDATA','USERPROFILE') if k in os.environ}
env['HA_DATA_DIR'] = str(fixture)
original_manifests = manifest_readback()
phases = []
browser_versions = []
browser_roles = []
process_options = {} if windows else {'start_new_session': True}
def run(phase):
    assert closed()
    assert not fixture_chrome_pids()
    children = []
    served_hash = None
    started = stamp()
    test_passed = False
    try:
        server_log = out/f'{phase}-server.log'
        with server_log.open('w') as log:
            server = subprocess.Popen([str(binary),'server','start','--bind',f'127.0.0.1:{address[1]}'],cwd=repo,env=env,stdout=log,stderr=subprocess.STDOUT,**process_options)
        children.append(server)
        def request_app():
            assert server.poll() is None, 'server exited'
            with loopback.open(base+'/',timeout=2) as response:
                return response.read()
        served = wait_for(request_app,35,'loopback server')
        served_hash = hashlib.sha256(served).hexdigest()
        assert served_hash==frontend_hash
        if phase=='seed':
            seed()
        profile = out/f'{phase}-ui-profile'
        args = ['--headless=new','--disable-background-networking','--disable-component-update','--no-first-run','--no-default-browser-check','--disable-sync',
                '--remote-debugging-port=0','--window-size=1440,1000','--lang=zh-CN','--user-data-dir='+str(profile),'about:blank']
        with (out/f'{phase}-chrome.log').open('w') as log:
            browser = subprocess.Popen([chrome,*args],cwd=repo,env=env,stdout=log,stderr=subprocess.STDOUT,**process_options)
        children.append(browser)
        wait_for(lambda: (profile/'DevToolsActivePort').is_file(),25,'isolated Chrome')
        debug_port = (profile/'DevToolsActivePort').read_text().splitlines()[0].strip()
        assert debug_port.isascii() and debug_port.isdecimal()
        ui_identity = read_browser_identity(int(debug_port), browser.pid, profile)
        browser_versions.append(ui_identity["browser"])
        with (out/f'{phase}-ui.log').open('w') as log:
            subprocess.run(['node',str(scripts/'baseline-readback.mjs'),phase,str(out),base+'/'], cwd=repo, env=env, check=True, stdout=log,stderr=subprocess.STDOUT,timeout=150)
        managed_identity = capture_identity(server_log, ui_identity)
        browser_roles.append({"phase": phase, "ui": ui_identity, "capture": managed_identity})
        test_passed = True
    finally:
        for child in reversed(children):
            stop(child)
        wait_for(lambda: not fixture_chrome_pids() and closed(),10,'fixture cleanup')
        current = manifest_readback()
        phases.append(dict(phase=phase,started_at=started, stopped_at=stamp(), test_passed=test_passed,
                           server_pid=children[0].pid if children else None,chrome_pid=children[1].pid if len(children)>1 else None,
                           frontend_sha256=served_hash, loopback_listener_closed=closed(),owned_browser_processes=fixture_chrome_pids(),
                           native_manifests_unchanged=current==original_manifests))
        save("native-host-readback.json", dict(at=stamp(), **current,
             unchanged_during_test=current==original_manifests, native_started=False))
        save('fixture-cleanup.json',phases)
        assert current==original_manifests

run('seed')
run('reopen')
save('browser-runtime-identity.json', {
    'head': git('rev-parse', 'HEAD'), 'configured_launcher_sha256': sha(chrome), 'phases': browser_roles,
})
assert phases[0]['server_pid'] != phases[1]['server_pid'] and phases[0]['chrome_pid'] != phases[1]['chrome_pid']
evidence = read(out/'superseded-baseline-evidence.json')
ids = read(out/'fixture-ids.json')
art = fixture/'design/projects'/ids['project']/'artifacts'/ids['artifact']
images = art/'quality/screenshots'
hashes = {}
for revision in ('original','later','restored','reaccepted'):
    hashes[revision] = {digest:sha(images/(digest+'.png')) for digest in evidence[revision]['hashes']}
save('image-and-source-readback.json',dict(head=git('rev-parse','HEAD'),source_tree=git('rev-parse','HEAD^{tree}'),server_binary_sha256=sha(binary),
     executed_binary_source_head=git('rev-parse','HEAD'), served_frontend_sha256=phases[1]['frontend_sha256'],
     fixture_sha256=sha(scripts/'cart-state.tsx.txt'), test_sha256=sha(scripts/'baseline-readback.mjs'),
     launcher_sha256=sha(Path(__file__)), config_template_sha256=sha(scripts/'synthetic-config.json'),chrome=browser_versions,
     browser_runtime_identity_sha256=sha(out/'browser-runtime-identity.json'), evidence_sha256=sha(out/'superseded-baseline-evidence.json'), manifest_sha256=sha(art/'quality/manifest.json'),image_sha256=hashes,
     screenshot_sha256=sha(out/'superseded-baseline-review.png'), phases=phases,operating_system=platform.platform()))
