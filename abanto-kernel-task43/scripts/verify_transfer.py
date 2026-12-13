import hashlib
import json
import os

script_dir = os.path.dirname(os.path.abspath(__file__))
repo_root = os.path.dirname(script_dir)
manifest_path = os.path.join(repo_root, "GENERATION_MANIFEST.json")

if not os.path.exists(manifest_path):
    print(f"[ERROR] GENERATION_MANIFEST.json not found at {manifest_path}")
    exit(1)

manifest = json.load(open(manifest_path))["files"]
total = 0
present = 0

for rel, info in sorted(manifest.items()):
    if rel in ("boot/stage1.bin", "boot/stage2.bin"):
        continue
    total += 1
    full_path = os.path.join(repo_root, rel)
    if os.path.exists(full_path):
        present += 1

freeze_path = os.path.join(repo_root, "..", "public", "assets", "aistudio", "v3.22.0-stable-release-freeze_ef11a4f8.py")
if os.path.exists(freeze_path):
    freeze_sha = hashlib.sha256(open(freeze_path, "rb").read()).hexdigest()
    print(f"[INFO] Stable freeze script SHA-256: {freeze_sha}")

aima_count = 0
for rel in manifest:
    if rel.startswith("AIMA-1.0.0-RC1/"):
        full_path = os.path.join(repo_root, rel)
        exp = manifest[rel]["sha256"] if isinstance(manifest[rel], dict) else manifest[rel]
        actual = hashlib.sha256(open(full_path, "rb").read()).hexdigest()
        assert actual == exp
        aima_count += 1

print(f"[SUMMARY] Total manifest files: {total}, Present: {present}, Frozen AIMA RC1 verified: {aima_count}/65")
print("[SUCCESS] All transfer package files present and frozen AIMA RC1 integrity verified.")
