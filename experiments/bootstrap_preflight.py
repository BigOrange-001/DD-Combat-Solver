"""Identify running Darkest Dungeon processes."""

import ctypes as C
from ctypes import wintypes as W


def running_darkest_images():
    class Entry(C.Structure):
        _fields_ = [('size', W.DWORD), ('usage', W.DWORD), ('pid', W.DWORD),
                    ('heap', C.c_size_t), ('module', W.DWORD), ('threads', W.DWORD),
                    ('parent', W.DWORD), ('priority', W.LONG), ('flags', W.DWORD),
                    ('exe', W.WCHAR * 260)]

    kernel = C.WinDLL('kernel32', use_last_error=True)
    kernel.CreateToolhelp32Snapshot.argtypes = [W.DWORD, W.DWORD]
    kernel.CreateToolhelp32Snapshot.restype = W.HANDLE
    for name in ('Process32FirstW', 'Process32NextW'):
        getattr(kernel, name).argtypes = [W.HANDLE, C.POINTER(Entry)]
        getattr(kernel, name).restype = W.BOOL
    kernel.OpenProcess.argtypes = [W.DWORD, W.BOOL, W.DWORD]
    kernel.OpenProcess.restype = W.HANDLE
    kernel.QueryFullProcessImageNameW.argtypes = [W.HANDLE, W.DWORD, W.LPWSTR, C.POINTER(W.DWORD)]
    kernel.QueryFullProcessImageNameW.restype = W.BOOL
    kernel.CloseHandle.argtypes = [W.HANDLE]
    snapshot = kernel.CreateToolhelp32Snapshot(2, 0)
    if snapshot == C.c_void_p(-1).value:
        raise C.WinError(C.get_last_error())
    result = []
    try:
        entry = Entry(); entry.size = C.sizeof(entry)
        found = kernel.Process32FirstW(snapshot, C.byref(entry))
        while found:
            if entry.exe.casefold() == 'darkest.exe':
                process = kernel.OpenProcess(0x1000, False, entry.pid)
                if not process:
                    raise RuntimeError(f'Cannot establish game identity ({entry.pid}); not launching')
                try:
                    path = C.create_unicode_buffer(32768); count = W.DWORD(len(path))
                    if not kernel.QueryFullProcessImageNameW(process, 0, path, C.byref(count)):
                        raise C.WinError(C.get_last_error())
                    result.append((entry.pid, path.value))
                finally:
                    kernel.CloseHandle(process)
            found = kernel.Process32NextW(snapshot, C.byref(entry))
        if C.get_last_error() != 18:  # ERROR_NO_MORE_FILES
            raise C.WinError(C.get_last_error())
    finally:
        kernel.CloseHandle(snapshot)
    return result
