#!/usr/bin/env python3
"""Extract Cross Days' runtime GPK key from an owned process memory image.

The protected 2010 executable intentionally stores an all-zero CIPHERCODE
resource on disk.  A memory dump made while the user's own copy is running
contains the unpacked resource.  This helper writes only the 16-byte key;
the engine reads it from ``CrossDays.key`` beside the user's install.
"""
from __future__ import annotations

import argparse
import pathlib
import struct


def u16(data: bytes, at: int) -> int:
    return struct.unpack_from("<H", data, at)[0]


def u32(data: bytes, at: int) -> int:
    return struct.unpack_from("<I", data, at)[0]


def rva_to_loaded_image(data: bytes, rva: int) -> int:
    # A dump of the module image has section data at its RVA.  Fall back to a
    # normal PE file mapping for dumps produced by tools that preserve files.
    if rva < len(data):
        return rva
    pe = u32(data, 0x3C)
    sections = u16(data, pe + 6)
    opt = pe + 24
    opt_size = u16(data, pe + 20)
    for i in range(sections):
        s = opt + opt_size + i * 40
        va, raw, raw_size = u32(data, s + 12), u32(data, s + 20), u32(data, s + 16)
        if va <= rva < va + raw_size:
            return raw + rva - va
    raise ValueError(f"RVA 0x{rva:x} is not in a mapped section")


def resource(data: bytes) -> bytes:
    pe = u32(data, 0x3C)
    opt = pe + 24
    magic = u16(data, opt)
    resource_rva = u32(data, opt + (96 if magic == 0x10B else 112) + 16)
    base = rva_to_loaded_image(data, resource_rva)

    def entries(offset: int):
        at = base + offset
        count = u16(data, at + 12) + u16(data, at + 14)
        out = []
        for i in range(count):
            name, value = struct.unpack_from("<II", data, at + 16 + i * 8)
            if name & 0x80000000:
                p = base + (name & 0x7FFFFFFF)
                name = data[p + 2 : p + 2 + u16(data, p) * 2].decode("utf-16le")
            else:
                name = None
            out.append((name, value & 0x7FFFFFFF, bool(value & 0x80000000)))
        return out

    code = next((v for n, v, directory in entries(0) if n == "CODE" and directory), None)
    if code is None:
        raise ValueError("CODE resource not found")
    cipher = next((v for n, v, directory in entries(code) if n == "CIPHERCODE" and directory), None)
    if cipher is None:
        raise ValueError("CIPHERCODE resource not found")
    _, leaf, _ = entries(cipher)[0]
    data_entry = base + leaf
    rva, size = u32(data, data_entry), u32(data, data_entry + 4)
    at = rva_to_loaded_image(data, rva)
    value = data[at : at + size]
    if len(value) != 16 or not any(value):
        raise ValueError("CIPHERCODE is missing or still all zero; dump after Cross Days starts")
    return value


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("memory_dump", type=pathlib.Path)
    parser.add_argument("output", type=pathlib.Path, nargs="?", default=pathlib.Path("CrossDays.key"))
    args = parser.parse_args()
    value = resource(args.memory_dump.read_bytes())
    args.output.write_bytes(value)
    print(f"wrote {len(value)} bytes to {args.output}")


if __name__ == "__main__":
    main()
