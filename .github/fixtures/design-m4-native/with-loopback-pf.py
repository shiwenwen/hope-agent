"""Apply a temporary UID-scoped filter on a disposable GitHub macOS VM."""
import os
from pathlib import Path
import re
import socket
import subprocess
import sys

PF = ("/usr/bin/sudo", "-n", "/sbin/pfctl")


def pf(*args, rules=None):
    result = subprocess.run([*PF, *args], input=rules, text=True,
                            capture_output=True, check=False, timeout=15)
    if result.returncode != 0:
        raise RuntimeError(f"pfctl {args}: {result.stdout}{result.stderr}")
    return result.stdout, result.stderr


def packets(anchor, label):
    rows = pf("-a", anchor, "-s", "labels")[0].splitlines()
    return sum(int(row.split()[2]) for row in rows if row.startswith(label + " "))


def verify_filter(anchor):
    with socket.socket() as server:
        server.bind(("127.0.0.1", 0))
        server.listen(1)
        with socket.create_connection(server.getsockname(), timeout=2), server.accept()[0]:
            pass
    for protocol, mode in (("tcp", socket.SOCK_STREAM), ("udp", socket.SOCK_DGRAM)):
        label = "design_m4_ipv4_" + protocol
        before = packets(anchor, label)
        with socket.socket(socket.AF_INET, mode) as client:
            client.settimeout(1.5)
            try:
                client.connect(("192.0.2.1", 48663))
                if mode == socket.SOCK_STREAM:
                    raise AssertionError("non-loopback TCP connected")
                client.send(b"synthetic")
            except OSError:
                pass
        assert packets(anchor, label) > before, f"PF did not count the IPv4 {protocol} probe"
    print("PF_M4_PREFLIGHT=loopback connected; temporary filter counted blocked TCP/UDP packets", flush=True)


assert sys.platform == "darwin" and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
assert Path(os.environ["RUNNER_TEMP"]).is_dir()
uid = os.getuid()
assert uid != 0
assert len(sys.argv) > 1
assert 'anchor "com.apple/*"' in pf("-sr")[0], "runner lacks its stock filter anchor"
anchor = f"com.apple/hope-agent-m4-{os.getpid()}"
assert not pf("-a", anchor, "-sr")[0].strip()
rules = "\n".join([
    f'block drop out quick {family} proto {protocol} from any to ! {loopback} user = {uid} label "design_m4_{label}_{protocol}"'
    for family, label, loopback in (("inet", "ipv4", "127.0.0.0/8"), ("inet6", "ipv6", "::1"))
    for protocol in ("tcp", "udp")
]) + "\n"
pf("-a", anchor, "-nf", "-", rules=rules)
token = None
try:
    pf("-a", anchor, "-f", "-", rules=rules)
    enabled = "\n".join(pf("-E"))
    match = re.search(r"(?im)^Token\s*:\s*(\d+)\s*$", enabled)
    assert match, "PF did not report its enable reference"
    token = match[1]
    effective = pf("-a", anchor, "-sr")[0]
    assert effective.count("block drop out quick") == 4 and "inet6" in effective, effective
    verify_filter(anchor)
    subprocess.run(sys.argv[1:], check=True, timeout=520)
finally:
    try:
        pf("-a", anchor, "-F", "rules")
        assert not pf("-a", anchor, "-sr")[0].strip()
    finally:
        if token is not None:
            pf("-X", token)
    print("PF_M4_TEARDOWN=temporary rules flushed and enable reference released", flush=True)
