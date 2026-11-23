#!/usr/bin/env python3
"""Verify Linux STCP ELF architecture, vermagic, and optionally SHA-256."""
import argparse
import hashlib
from pathlib import Path
import struct
import sys


def fail(message):
    raise ValueError(message)


def inspect(path):
    data = path.read_bytes()
    if len(data) < 64 or data[:4] != b'\x7fELF' or data[4] != 2 or data[5] != 1:
        fail('not a little-endian ELF64 object')
    machine = struct.unpack_from('<H', data, 18)[0]
    if machine not in (62, 183):
        fail(f'unsupported ELF machine {machine}')
    shoff = struct.unpack_from('<Q', data, 40)[0]
    shentsize, shnum, shstrndx = struct.unpack_from('<HHH', data, 58)
    if not shnum or shentsize < 64 or shoff + shentsize * shnum > len(data):
        fail('invalid ELF section headers')
    if shstrndx >= shnum: fail('invalid section string table index')
    def section(i):
        base = shoff + i * shentsize
        return struct.unpack_from('<IIQQQQIIQQ', data, base)
    strings_hdr = section(shstrndx)
    strings = data[strings_hdr[4]:strings_hdr[4]+strings_hdr[5]]
    if len(strings) != strings_hdr[5]: fail('invalid section name table')
    modinfo = None
    for i in range(shnum):
        s = section(i)
        off = s[0]
        if off >= len(strings): continue
        end = strings.find(b'\0', off)
        if end < 0: continue
        if strings[off:end] == b'.modinfo':
            modinfo = data[s[4]:s[4]+s[5]]
            if len(modinfo) != s[5]: fail('invalid .modinfo bounds')
            break
    if modinfo is None: fail('missing .modinfo section')
    fields = {}
    for entry in modinfo.split(b'\0'):
        if b'=' in entry:
            key, value = entry.split(b'=', 1)
            fields[key] = value
    vermagic = fields.get(b'vermagic', b'').decode('ascii', 'replace').split(' ')[0]
    if not vermagic: fail('missing vermagic')
    return machine, vermagic, hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('module', type=Path)
    parser.add_argument('--arch', required=True, choices=('x86_64', 'arm64'))
    parser.add_argument('--release', required=True)
    parser.add_argument('--sha256')
    args = parser.parse_args()
    machine, release, digest = inspect(args.module)
    expected_machine = {'x86_64': 62, 'arm64': 183}[args.arch]
    if machine != expected_machine:
        fail(f'architecture mismatch: ELF e_machine={machine}, expected {args.arch} ({expected_machine})')
    if release != args.release:
        fail(f'vermagic mismatch: module={release}, expected={args.release}')
    if args.sha256 and digest.lower() != args.sha256.lower():
        fail(f'SHA-256 mismatch: actual={digest}, expected={args.sha256}')
    print(f'[OK] {args.module}: arch={args.arch} vermagic={release} sha256={digest}')


if __name__ == '__main__':
    try: main()
    except (OSError, ValueError) as exc:
        print(f'[FAIL] STCP module verification: {exc}', file=sys.stderr)
        sys.exit(1)
