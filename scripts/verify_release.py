#!/usr/bin/env python3
"""Verify the deployment ELF and generate its SHA-256 manifest."""
import hashlib
from pathlib import Path
import struct
import sys


def verify_elf(data):
    if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01":
        raise ValueError("Expected a 64-bit little-endian ELF")
    kind, machine = struct.unpack_from("<HH", data, 16)
    if kind not in (2, 3) or machine != 62:
        raise ValueError("Expected a Linux x86-64 executable")
    program_headers, = struct.unpack_from("<Q", data, 32)
    entry_size, count = struct.unpack_from("<HH", data, 54)
    if entry_size != 56 or not count or program_headers + entry_size * count > len(data):
        raise ValueError("Invalid ELF program header table")
    for start in range(program_headers, program_headers + count * entry_size, entry_size):
        kind, _, offset, _, _, size = struct.unpack_from("<IIQQQQ", data, start)
        if kind == 3:  # PT_INTERP
            raise ValueError("Linked with an ELF interpreter")
        if kind == 2:  # PT_DYNAMIC (also present in static PIE)
            if offset + size > len(data) or size % 16:
                raise ValueError("Invalid ELF dynamic section")
            for tag, _ in struct.iter_unpack("<QQ", data[offset:offset + size]):
                if tag == 0:  # DT_NULL
                    break
                if tag == 1:  # DT_NEEDED
                    raise ValueError("Linked with a shared library")


def main():
    binary = Path(sys.argv[1])
    data = binary.read_bytes()
    verify_elf(data)
    manifest = f"{hashlib.sha256(data).hexdigest()}  {binary.name}\n"
    binary.with_name(binary.name + ".sha256").write_text(manifest, encoding="ascii")
    print(manifest, end="")


if __name__ == "__main__":
    main()
