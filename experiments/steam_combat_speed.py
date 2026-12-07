"""Temporary time scaling for verified Steam single-player playback."""

import ctypes as C
from ctypes import wintypes as W
import math
import struct

from steam_live_snapshot import ALTERNATE_CAMPAIGN_RVA, CAMPAIGN_RVA, K, ROOT_RVA

# Steam 28385 multiplies the frame delta by the engine scale and then by
# the combat rule clamped to [0.05, 2.0].
ENGINE_SCALE_RVA = 0x2A6D4AC
COMBAT_SCALE_RVA = 0x2ADD9AC
UNSCALED_FRAME_RVA = 0x2A6E704

K.WriteProcessMemory.argtypes = [W.HANDLE, C.c_void_p, C.c_void_p, C.c_size_t, C.POINTER(C.c_size_t)]
K.WriteProcessMemory.restype = W.BOOL


class CombatSpeed:
    def __init__(self, memory):
        self.memory = memory
        self.address = memory.base + ENGINE_SCALE_RVA
        self.original = self.applied = None

    def write(self, value):
        memory = self.memory
        handle = K.OpenProcess(0x1000 | 0x20 | 0x08, False, memory.pid)
        if not handle:
            raise C.WinError(C.get_last_error())
        try:
            times = [W.FILETIME() for _ in range(4)]
            if not K.GetProcessTimes(handle, *(C.byref(item) for item in times)):
                raise C.WinError(C.get_last_error())
            birth = (times[0].dwHighDateTime << 32) | times[0].dwLowDateTime
            if birth != memory.birth():
                raise ValueError("战斗倍速的游戏进程已更换。")
            count = C.c_size_t()
            if not K.WriteProcessMemory(handle, self.address, value, len(value), C.byref(count)):
                raise C.WinError(C.get_last_error())
            if count.value != len(value):
                raise ValueError("战斗倍速写入不完整。")
        finally:
            K.CloseHandle(handle)

    def restore(self):
        if self.applied is None:
            return
        if self.memory.read(self.address, 4) == self.applied:
            self.write(self.original)
        self.original = self.applied = None

    def update(self, speed, root):
        if speed is None or not root:
            self.restore()
            return
        memory = self.memory
        if (memory.unpack("<Q", memory.base + ROOT_RVA)[0] != root
                or not memory.unpack("<I", root + 0x4B20)[0]
                or not memory.unpack("<Q", memory.base + CAMPAIGN_RVA)[0]
                or memory.read(memory.base + ALTERNATE_CAMPAIGN_RVA, 1) != b"\0"
                or memory.read(memory.base + UNSCALED_FRAME_RVA, 1) != b"\0"):
            self.restore()
            raise ValueError("当前不是可调速的单机战役战斗。")
        rule, = memory.unpack("<f", memory.base + COMBAT_SCALE_RVA)
        current = memory.read(self.address, 4)
        if not math.isfinite(rule) or not 0 < struct.unpack("<f", current)[0] <= 400:
            raise ValueError("游戏时间倍率无效。")
        if self.applied is not None and current != self.applied:
            self.original = self.applied = None
            raise ValueError("游戏已更改时间倍率。")
        # The next tick validates this same engine-scale bound.
        target = struct.pack("<f", min(400.0, speed / min(2.0, max(0.05, rule))))
        if current != target:
            if self.original is None:
                self.original = current
            self.write(target)
            self.applied = target
            if memory.read(self.address, 4) != target:
                raise ValueError("战斗倍速未通过写入核对。")
