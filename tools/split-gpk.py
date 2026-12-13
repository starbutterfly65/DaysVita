"""Create and verify bounded sidecar parts for large GPK files."""
from pathlib import Path
import argparse
import hashlib
import os
import shutil

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('packs', type=Path, help='Packs directory to scan')
parser.add_argument('--max-part-mib', type=int, default=1024)
parser.add_argument('--threshold-mib', type=int, default=2048,
                    help='only split packs larger than this (default: 2048 MiB)')
parser.add_argument('--remove-original-after-verify', action='store_true',
                    help='remove originals only after all matching parts are verified')
parser.add_argument('--force', action='store_true', help='replace incomplete or invalid existing sidecars')
args = parser.parse_args()
if args.max_part_mib < 1 or args.threshold_mib < 0:
    parser.error('part size must be positive and threshold cannot be negative')
if not args.packs.is_dir():
    parser.error(f'not a Packs directory: {args.packs}')

part_size = args.max_part_mib * 1024 * 1024
limit = args.threshold_mib * 1024 * 1024
sources = [p for p in sorted(args.packs.iterdir())
           if p.is_file() and p.suffix.lower() == '.gpk' and p.stat().st_size > limit]
pending = []

def sidecars(source, count):
    return [Path(f'{source}.part{i:03}') for i in range(count)]

def checksum(paths):
    digest = hashlib.sha256()
    for path in paths:
        with path.open('rb') as stream:
            while block := stream.read(8 * 1024 * 1024):
                digest.update(block)
    return digest.digest()

for source in sources:
    total = source.stat().st_size
    count = (total + part_size - 1) // part_size
    parts = sidecars(source, count)
    manifest = Path(f'{source}.parts')
    expected = f'{count} {part_size} {total}'
    complete = all(p.is_file() for p in parts) and manifest.is_file()
    if complete:
        try:
            complete = manifest.read_text(encoding='ascii').strip() == expected
            complete = complete and checksum([source]) == checksum(parts)
        except OSError:
            complete = False
    if complete:
        print(f'{source.name}: existing {count}-part set SHA-256 verified', flush=True)
        if args.remove_original_after_verify:
            source.unlink()
            print('  removed original after verification', flush=True)
        continue
    existing = [p for p in parts if p.exists()]
    if manifest.exists():
        existing.append(manifest)
    if existing and not args.force:
        parser.error(f'incomplete or invalid sidecars exist; use --force to replace: {existing[0]}')
    pending.append((source, total, count, parts, manifest))

needed = (max((total for _, total, _, _, _ in pending), default=0)
          if args.remove_original_after_verify
          else sum(total for _, total, _, _, _ in pending))
free = shutil.disk_usage(args.packs).free
if needed > free:
    parser.error(f'not enough free space for temporary parts: need {needed:,} additional bytes, have {free:,}')

for source, total, count, parts, manifest in pending:
    print(f'{source.name}: {total:,} bytes -> {count} parts of at most {part_size:,}', flush=True)
    source_hash = hashlib.sha256()
    with source.open('rb') as src:
        for index, destination in enumerate(parts):
            temporary = destination.with_suffix(destination.suffix + '.tmp')
            remaining = min(part_size, total - index * part_size)
            with temporary.open('wb') as out:
                while remaining:
                    block = src.read(min(8 * 1024 * 1024, remaining))
                    if not block:
                        raise OSError(f'unexpected end of {source}')
                    source_hash.update(block)
                    out.write(block)
                    remaining -= len(block)
            os.replace(temporary, destination)
    sidecar_hash = checksum(parts)
    if source_hash.digest() != sidecar_hash:
        raise OSError(f'SHA-256 mismatch after splitting {source}; original preserved')
    temporary = manifest.with_suffix(manifest.suffix + '.tmp')
    temporary.write_text(f'{count} {part_size} {total}\n', encoding='ascii')
    os.replace(temporary, manifest)
    print(f'  SHA-256 verified: {source_hash.hexdigest()}', flush=True)
    if args.remove_original_after_verify:
        source.unlink()
        print('  removed original after verification', flush=True)
    else:
        print('  original left untouched', flush=True)
