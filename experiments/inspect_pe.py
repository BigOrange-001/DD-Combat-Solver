"""Portable Executable reader used to validate the Steam build."""

from pathlib import Path
import re
import struct
import json
import sys


class PE:
    def __init__(self, path):
        self.data = Path(path).read_bytes()
        pe = self.u32(0x3c)
        if self.data[pe:pe + 4] != b"PE\0\0":
            raise ValueError("Not a PE file")
        count, opt_size = self.unpack("H", pe + 6), self.unpack("H", pe + 20)
        opt = pe + 24
        if self.unpack("H", opt) != 0x20b:
            raise ValueError("Expected PE32+")
        self.base = self.unpack("Q", opt + 24)
        self.entry = self.u32(opt + 16)
        self.directories = [self.unpack("II", opt + 112 + i * 8) for i in range(16)]
        self.sections = []
        for i in range(count):
            pos = opt + opt_size + i * 40
            name = self.data[pos:pos+8].rstrip(b"\0").decode()
            virtual_size, va, raw_size, raw = self.unpack("IIII", pos + 8)
            self.sections.append((name, va, virtual_size, raw, raw_size))

    def unpack(self, fmt, offset):
        values = struct.unpack_from("<" + fmt, self.data, offset)
        return values[0] if len(values) == 1 else values

    def u32(self, offset):
        return self.unpack("I", offset)

    def offset(self, rva):
        for _, va, size, raw, raw_size in self.sections:
            if va <= rva < va + min(size, raw_size):
                return raw + rva - va
        raise ValueError(f"Unmapped RVA {rva:x}")

    def rva(self, offset):
        if offset < min(section[3] for section in self.sections):
            return offset
        for _, va, _, raw, raw_size in self.sections:
            if raw <= offset < raw + raw_size:
                return va + offset - raw
        raise ValueError("Unmapped offset")

    def string(self, offset):
        return self.data[offset:self.data.index(b"\0", offset)].decode("ascii", errors="replace")

    def imports(self):
        pos = self.offset(self.directories[1][0])
        result = {}
        while True:
            lookup, _, _, name, iat = self.unpack("IIIII", pos)
            if not name:
                return result
            dll = self.string(self.offset(name))
            entries = []
            thunk = self.offset(lookup or iat)
            while (value := self.unpack("Q", thunk)):
                entries.append(f"ordinal:{value & 0xffff}" if value >> 63 else self.string(self.offset(value) + 2))
                thunk += 8
            result[dll] = entries
            pos += 20

    def exports(self):
        address, size = self.directories[0]
        if not address:
            return []
        pos = self.offset(address)
        base, functions, count, funcs, names, ordinals = self.unpack("IIIIII", pos + 16)
        result = []
        for i in range(count):
            name = self.string(self.offset(self.u32(self.offset(names) + 4 * i)))
            ordinal = self.unpack("H", self.offset(ordinals) + 2 * i) + base
            result.append((name, ordinal))
        return result
