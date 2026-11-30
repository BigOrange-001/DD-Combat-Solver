"""Read specified fields from copied/dev saves; preserve untyped DSON data as hex.

Independent implementation from the documented file format, not a game-state simulator.
"""

# Storage guard precedes module-level writers and imports.
if __name__=='__main__':
    import sys as _storage_sys
    _storage_sys.dont_write_bytecode=True
    from storage_budget import install as _install_storage_budget
    _install_storage_budget()

from pathlib import Path
import struct
import json
import sys


def fields(path, decode_names=()):
    return fields_bytes(Path(path).read_bytes(), decode_names)


def fields_bytes(data, decode_names=()):
    if data.lstrip().startswith(b"{"):
        result = []
        def walk(value, prefix):
            if isinstance(value, dict):
                for key, item in value.items():
                    result.append({"name": key, "path": prefix + "/" + key, "json_value": item})
                    walk(item, prefix + "/" + key)
            elif isinstance(value, list):
                for i, item in enumerate(value): walk(item, prefix + "/" + str(i))
        walk(json.loads(data), "")
        return result
    if len(data) < 64 or data[:4] != b"\x01\xb1\0\0":
        raise ValueError("Unknown save format; refusing to infer")
    u32 = lambda offset: struct.unpack_from("<I", data, offset)[0]
    if u32(8) != 64: raise ValueError("Unknown DSON header")
    count, table, length, start = u32(44), u32(48), u32(56), u32(60)
    if count > 1_000_000 or table + count * 12 > len(data) or start + length != len(data):
        raise ValueError("Invalid DSON table bounds")
    entries = [struct.unpack_from("<III", data, table + 12*i) for i in range(count)]
    boundaries = sorted(set([e[1] for e in entries] + [length]))
    ends = dict(zip(boundaries, boundaries[1:]))
    result = []
    for hash_value, offset, info in entries:
        size = (info & 0x7fc) >> 2
        if offset not in ends or not size or offset + size > ends[offset]:
            raise ValueError("Invalid DSON field bounds")
        name = data[start+offset:start+offset+size]
        if name[-1:] != b"\0": raise ValueError("Unterminated field name")
        name = name[:-1].decode("utf-8")
        computed = 0
        for byte in name.encode("utf-8"): computed = (computed * 53 + byte) & 0xffffffff
        if computed != hash_value: raise ValueError("DSON name hash mismatch")
        begin, end = start + offset + size, start + ends[offset]
        aligned = (begin + 3) & ~3
        entry = {"name": name, "object": bool(info & 1), "name_hash": f"0x{hash_value:08x}",
                 "field_info": f"0x{info:08x}", "raw_hex": data[begin:end].hex(), "offset": begin}
        # Only these previously observed field schemas are decoded. Others remain raw.
        if entry["object"] or name not in decode_names:
            result.append(entry)
            continue
        if name in {"in_area", "area_to", "last_room_id", "retreat_room", "dungeon"}:
            if aligned + 4 > end: raise ValueError("Truncated known string")
            size = u32(aligned)
            if not size or aligned + 4 + size > end or data[aligned+3+size] != 0:
                entry["value_unavailable"] = "Field uses an unknown encoding; raw bytes retained"
            else:
                entry["value"] = data[aligned+4:aligned+3+size].decode("utf-8")
        elif name in {"areatile", "tile_to"}:
            if aligned + 4 > end: raise ValueError("Truncated known int")
            entry["value"] = struct.unpack_from("<i", data, aligned)[0]
        elif name in {"inbattle", "in_doorway"}:
            if begin >= end or data[begin] not in (0, 1): raise ValueError("Invalid known bool")
            entry["value"] = bool(data[begin])
        result.append(entry)
    return result


if __name__ == "__main__":
    wanted = set(sys.argv[2:])
    print(json.dumps([f for f in fields(sys.argv[1], wanted) if not wanted or f["name"] in wanted], indent=2, ensure_ascii=False))
