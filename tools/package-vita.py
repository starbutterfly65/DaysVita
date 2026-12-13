"""Replace a verified VPK's executable without changing its bundled artwork.

Useful when the SDK's CMake .out intermediates are stale or the source checkout
does not contain the release artwork. The input template is never modified.
"""

import argparse
import copy
import hashlib
from pathlib import Path
import tempfile
import zipfile


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    executable_group = parser.add_mutually_exclusive_group(required=True)
    executable_group.add_argument("--self", dest="self_path", type=Path)
    executable_group.add_argument(
        "--keep-eboot", action="store_true",
        help="keep the template's already verified eboot.bin",
    )
    parser.add_argument("--template", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--add", action="append", default=[], metavar="SOURCE=VPK_PATH",
        help="add a resource file at VPK_PATH (repeatable)",
    )
    parser.add_argument(
        "--replace", action="append", default=[], metavar="SOURCE=VPK_PATH",
        help="replace an existing resource at VPK_PATH (repeatable)",
    )
    args = parser.parse_args()
    forbidden = {args.template.resolve()}
    if args.self_path is not None:
        forbidden.add(args.self_path.resolve())
    if args.output.resolve() in forbidden:
        parser.error("Output must differ from both inputs")
    executable = None
    if not args.keep_eboot:
        executable = args.self_path.read_bytes()
        if executable[:4] != b"SCE\0":
            parser.error("Executable is not a Vita SELF")

    def read_resources(items, option):
        resources = {}
        for item in items:
            source_text, separator, archive_path = item.partition("=")
            if not separator or not source_text or not archive_path:
                parser.error(f"invalid {option} {item!r}; expected SOURCE=VPK_PATH")
            source = Path(source_text)
            if not source.is_file():
                parser.error(f"resource file does not exist: {source}")
            if archive_path in resources:
                parser.error(f"duplicate {option} VPK path: {archive_path}")
            resources[archive_path] = source.read_bytes()
        return resources

    additions = read_resources(args.add, "--add")
    replacements = read_resources(args.replace, "--replace")
    if set(additions).intersection(replacements):
        parser.error("a VPK path cannot be both added and replaced")

    args.output.parent.mkdir(parents=True, exist_ok=True)
    temporary = None
    try:
        with zipfile.ZipFile(args.template) as source:
            names = source.namelist()
            if len(names) != len(set(names)) or names.count("eboot.bin") != 1:
                parser.error("Template has duplicate entries or no unique eboot.bin")
            if source.testzip() is not None:
                parser.error("Template failed its CRC check")
            if args.keep_eboot:
                executable = source.read("eboot.bin")
            if not set(replacements).issubset(names):
                parser.error("a replacement target does not exist in the template")
            if set(additions).intersection(names):
                parser.error("An added resource already exists in the template")
            names = names + list(additions)
            with tempfile.NamedTemporaryFile(
                dir=args.output.parent, suffix=".vpk.tmp", delete=False
            ) as file:
                temporary = Path(file.name)
            with zipfile.ZipFile(temporary, "w") as destination:
                for entry in source.infolist():
                    data = executable if entry.filename == "eboot.bin" else replacements.get(
                        entry.filename, source.read(entry)
                    )
                    # ZipFile updates the header offset on write. Keep the
                    # template's ZipInfo untouched for subsequent verification.
                    destination.writestr(copy.copy(entry), data)
                for name, data in additions.items():
                    destination.writestr(name, data, compress_type=zipfile.ZIP_STORED)
            with zipfile.ZipFile(temporary) as result:
                if result.namelist() != names or result.testzip() is not None:
                    raise RuntimeError("Packaged VPK failed its entry/CRC check")
                if result.read("eboot.bin") != executable:
                    raise RuntimeError("Packaged eboot.bin differs from the supplied SELF")
                for name, data in additions.items():
                    if result.read(name) != data:
                        raise RuntimeError(f"Added resource changed: {name}")
                for name, data in replacements.items():
                    if result.read(name) != data:
                        raise RuntimeError(f"Replaced resource changed: {name}")
                for name in source.namelist():
                    if name not in replacements and name != "eboot.bin" and result.read(name) != source.read(name):
                        raise RuntimeError(f"Bundled resource changed: {name}")
        temporary.replace(args.output)
        print(f"VPK: {args.output}")
        print(f"Entries: {len(names)}; resources preserved={len(names) - 1 - len(replacements)}, replaced={len(replacements)}, added={len(additions)}")
        print(f"eboot.bin SHA256: {sha256(executable)}")
        print(f"VPK SHA256: {sha256(args.output.read_bytes())}")
    finally:
        if temporary is not None and temporary.exists():
            temporary.unlink()


if __name__ == "__main__":
    main()
