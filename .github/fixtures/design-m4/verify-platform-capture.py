"""Check a synthetic six-image Design review against an on-disk baseline."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import struct


EXPECTED = {
    (scenario, width, height)
    for scenario in ("empty", "error")
    for width, height in ((1440, 900), (768, 1024), (390, 844))
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def image_map(quality_dir, items):
    images = {}
    for item in items.values():
        width, height = (item["viewport"][key] for key in ("width", "height"))
        identity = (item["scenarioId"], width, height)
        require(identity in EXPECTED and identity not in images, f"unexpected image {identity}")
        name = item["imageHash"]
        require(re.fullmatch(r"[a-f0-9]{64}", name), f"invalid image key for {identity}")
        png = quality_dir / "screenshots" / f"{name}.png"
        require(png.is_file() and not png.is_symlink(), f"missing or linked {png.name}")
        require(24 <= png.stat().st_size <= 32 * 1024 * 1024, f"PNG size out of range: {png.name}")
        raw = png.read_bytes()
        require(raw.startswith(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"), f"bad PNG header: {png.name}")
        require(struct.unpack(">II", raw[16:24]) == (width, height), f"wrong dimensions: {png.name}")
        images[identity] = (name, hashlib.sha256(raw).hexdigest())
    require(set(images) == EXPECTED, "incomplete review or baseline")
    return images


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path, help="quality/manifest.json from the synthetic fixture")
    parser.add_argument("review_id")
    parser.add_argument("--restored-from", help="expected prior revision after a restore")
    parser.add_argument("--zero-diff", action="store_true", help="require a zero-difference replay")
    args = parser.parse_args()
    raw = args.manifest.read_bytes()
    manifest = json.loads(raw)
    quality_dir = args.manifest.parent
    review = next(row for row in manifest["reviews"] if row["run"]["reviewId"] == args.review_id)
    revision_id = manifest["revisionId"]
    revision = next(row for row in manifest["revisions"] if row["id"] == revision_id)
    images = image_map(quality_dir, review["entries"])
    require(len({name for name, _ in images.values()}) == 6, "fixture needs six distinct captures")
    require(image_map(quality_dir, manifest["baselines"]) == images, "active image set differs from review")
    require(image_map(quality_dir, revision["baselines"]) == images, "active revision image set differs from review")
    if args.restored_from:
        require(revision["restoredFrom"] == args.restored_from, "wrong restored revision")
    run = review["run"]
    if args.zero_diff:
        require(run["baselineRevision"] == revision_id, "replay used a different revision")
        rows = {
            (row["scenarioId"], row["viewport"]["width"], row["viewport"]["height"]): row
            for row in run["diffs"]
        }
        require(len(run["diffs"]) == len(rows) == 6 and rows.keys() == images.keys(), "wrong replay matrix")
        for identity, row in rows.items():
            name, _ = images[identity]
            require(row["currentHash"] == row["baselineHash"] == name and row["changedRatio"] == 0,
                    f"nonzero difference or wrong image at {identity}")

    print(json.dumps({
        "reviewId": args.review_id,
        "revisionId": revision_id,
        "restoredFrom": revision.get("restoredFrom"),
        "artifactHash": run["artifactHash"],
        "scenariosHash": run["scenariosHash"],
        "manifestSha256": hashlib.sha256(raw).hexdigest(),
        "zeroDiffChecked": args.zero_diff,
        "images": [
            {"scenarioId": scenario, "width": width, "height": height, "imageHash": name, "sha256": digest}
            for (scenario, width, height), (name, digest) in sorted(images.items())
        ],
    }, indent=2))


if __name__ == "__main__":
    main()
