#!/usr/bin/env python3
"""Find PackDecryptor's 48-byte index key in a user-supplied loaded DLL dump.

No key or commercial content is bundled. Dump PackDecryptor.dll after the
user's own Windows game has initialized it, then run:
  python extract-crossdays-packkey.py loaded-dll.bin game/Packs/Script.GPK game/CrossDays.packkey
The ordinary GPK version needs no packkey. Backup directories are never read.
"""
from pathlib import Path
import argparse
import struct


def find_key(module: bytes, pack: bytes) -> bytes:
    if len(pack) < 32:
        raise ValueError("pack is shorter than its footer")
    start = len(pack) - 32
    known = b"STKFile0PIDX" + bytes(4) + b"STKFile0PACKFILE"
    positions = list(range(12)) + list(range(16, 32))
    candidates = set()
    anchor = (start + positions[0]) % 48
    expected = pack[start] ^ known[0]
    search = 0
    while True:
        found = module.find(bytes([expected]), search)
        if found < 0:
            break
        search = found + 1
        at = found - anchor
        if at < 0 or at + 48 > len(module):
            continue
        key = module[at:at + 48]
        if not all(pack[start + i] ^ key[(start + i) % 48] == known[i] for i in positions):
            continue
        footer = bytes(b ^ key[(start + i) % 48] for i, b in enumerate(pack[start:]))
        index_len = struct.unpack_from("<I", footer, 12)[0]
        if 0 < index_len <= start:
            candidates.add(key)
    if len(candidates) != 1:
        raise ValueError(f"expected one validated runtime key, found {len(candidates)}")
    return candidates.pop()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("loaded_module", type=Path)
    parser.add_argument("pack", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    key = find_key(args.loaded_module.read_bytes(), args.pack.read_bytes())
    if args.output.exists() and args.output.read_bytes() != key:
        raise SystemExit("output exists with different contents; preserve it before retrying")
    args.output.write_bytes(key)
    print(f"Validated and wrote {len(key)} runtime-derived bytes to {args.output}")


if __name__ == "__main__":
    main()
