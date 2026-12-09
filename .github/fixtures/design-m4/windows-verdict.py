"""Verify a Windows Design M4 fixture and print a receipt from synthetic data only."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys

out = Path(sys.argv[1])
head = sys.argv[2]


def read(name):
    return json.loads((out / name).read_bytes())


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


source = read('image-and-source-readback.json')
identities = read('browser-runtime-identity.json')
cleanup = read('fixture-cleanup.json')
assert source['operating_system'].startswith('Windows-'), source['operating_system']
assert source['head'] == source['executed_binary_source_head'] == identities['head'] == head
assert source['browser_runtime_identity_sha256'] == sha(out / 'browser-runtime-identity.json')
assert [phase['phase'] for phase in identities['phases']] == ['seed', 'reopen']
assert [phase['phase'] for phase in cleanup] == ['seed', 'reopen']
browser_pids = set()
for phase in identities['phases']:
    for role in ('ui', 'capture'):
        identity = phase[role]
        assert 'Windows' in identity['user_agent']
        browser_pids.add(identity['pid'])
assert len(browser_pids) == 4
assert all(phase['test_passed'] and phase['loopback_listener_closed']
           and not phase['owned_browser_processes'] and phase['native_manifests_unchanged']
           for phase in cleanup)

ids = read('fixture-ids.json')
project = out / 'http-fixture' / 'design' / 'projects' / ids['project']
manifest_path = project / 'artifacts' / ids['artifact'] / 'quality' / 'manifest.json'
assert source['manifest_sha256'] == sha(manifest_path)
manifest = json.loads(manifest_path.read_bytes())
flow = read('superseded-baseline-evidence.json')
label_fonts = read('narrow-label-fonts.json')
assert label_fonts and all(any(f['glyphCount'] > 0 for f in label['fonts']) for label in label_fonts)
assert manifest['revisionId'] == flow['reaccepted']['id']
assert flow['holdReadback']['noRepeatedPost']
assert flow['reopen']['returnedFocus'] and flow['reopen']['escapeDismissed']
review = next(row['run'] for row in manifest['reviews']
              if row['run']['baselineRevision'] == manifest['revisionId']
              and len(row['run']['diffs']) == 6)
verifier = Path(__file__).with_name('verify-platform-capture.py')
receipt = json.loads(subprocess.check_output([
    sys.executable, str(verifier), str(manifest_path), review['reviewId'], '--zero-diff',
]))
assert len(receipt['images']) == 6
summary = {
    'head': head,
    'tree': source['source_tree'],
    'platform': source['operating_system'],
    'server_sha256': source['server_binary_sha256'],
    'frontend_sha256': source['served_frontend_sha256'],
    'fixture_sha256': source['fixture_sha256'],
    'scenario_driver_sha256': source['test_sha256'],
    'launcher_sha256': source['launcher_sha256'],
    'narrow_review_sha256': sha(out / 'narrow-viewport-review.png'),
    'static_findings_review_sha256': sha(out / 'static-findings-review.png'),
    'browser_identities': identities,
    'narrow_label_fonts': sorted({f['familyName'] for label in label_fonts for f in label['fonts'] if f['glyphCount'] > 0}),
    'six_image_readback': receipt,
    'loopback_cleanup': cleanup,
    'lost_ack_no_repeated_post': flow['holdReadback']['noRepeatedPost'],
    'focus_returned': flow['reopen']['returnedFocus'],
    'windows_write_failure_fixture': 'not_exercised',
}
print('DESIGN_M4_WINDOWS_VERIFIED=' + json.dumps(summary, ensure_ascii=True, separators=(',', ':')))
