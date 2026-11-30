"""Windows lifetime group for one launched development child and its clones."""

# Storage guard precedes module-level writers and imports.
if __name__=='__main__':
    import sys as _storage_sys
    _storage_sys.dont_write_bytecode=True
    from storage_budget import install as _install_storage_budget
    _install_storage_budget()

import ctypes as C
from ctypes import wintypes as W
import time


class BasicLimits(C.Structure):
    _fields_ = [("process_time", C.c_int64), ("job_time", C.c_int64), ("flags", W.DWORD),
                ("min_working", C.c_size_t), ("max_working", C.c_size_t), ("active_limit", W.DWORD),
                ("affinity", C.c_size_t), ("priority", W.DWORD), ("scheduling", W.DWORD)]


class ExtendedLimits(C.Structure):
    _fields_ = [("basic", BasicLimits), ("io", C.c_uint64 * 6), ("process_memory", C.c_size_t),
                ("job_memory", C.c_size_t), ("peak_process_memory", C.c_size_t), ("peak_job_memory", C.c_size_t)]


class OwnedJob:
    def __init__(self, process_memory_limit=None):
        if C.sizeof(BasicLimits) != 64 or C.sizeof(ExtendedLimits) != 144:
            raise RuntimeError("Unsupported Windows x64 job ABI")
        self.api = C.WinDLL("kernel32", use_last_error=True)
        for name, args, result in [
            ("CreateJobObjectW", [C.c_void_p, W.LPCWSTR], W.HANDLE),
            ("SetInformationJobObject", [W.HANDLE, C.c_int, C.c_void_p, W.DWORD], W.BOOL),
            ("AssignProcessToJobObject", [W.HANDLE, W.HANDLE], W.BOOL),
            ("QueryInformationJobObject", [W.HANDLE, C.c_int, C.c_void_p, W.DWORD, C.c_void_p], W.BOOL),
            ("CloseHandle", [W.HANDLE], W.BOOL),
            ("TerminateJobObject", [W.HANDLE,W.UINT], W.BOOL),
        ]:
            function = getattr(self.api, name); function.argtypes = args; function.restype = result
        self.handle = self.api.CreateJobObjectW(None, None)
        if not self.handle: raise C.WinError(C.get_last_error())
        limits = ExtendedLimits(); limits.basic.flags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if process_memory_limit is not None:
            limits.basic.flags |= 0x100  # JOB_OBJECT_LIMIT_PROCESS_MEMORY
            limits.process_memory = process_memory_limit
        if not self.api.SetInformationJobObject(self.handle, 9, C.byref(limits), C.sizeof(limits)):
            error = C.get_last_error(); self.close(); raise C.WinError(error)

    def attach(self, process_handle):
        if not self.api.AssignProcessToJobObject(self.handle, int(process_handle)):
            raise C.WinError(C.get_last_error())

    def close(self):
        if self.handle:
            self.api.CloseHandle(self.handle); self.handle = None

    def accounting(self):
        data = C.create_string_buffer(48)
        if not self.api.QueryInformationJobObject(self.handle, 1, data, len(data), None):
            raise C.WinError(C.get_last_error())
        return {"total_processes": W.DWORD.from_buffer(data, 36).value,
                "active_processes": W.DWORD.from_buffer(data, 40).value,
                "terminated_by_job": W.DWORD.from_buffer(data, 44).value}

    def io_written(self):
        # JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION: 48 + 48 bytes.
        data=C.create_string_buffer(96)
        if not self.api.QueryInformationJobObject(self.handle,8,data,len(data),None):raise C.WinError(C.get_last_error())
        return C.c_uint64.from_buffer(data,80).value

    def process_ids(self):
        size=4096
        while size<=1024*1024:
            data=C.create_string_buffer(size)
            if self.api.QueryInformationJobObject(self.handle,3,data,size,None):
                count=W.DWORD.from_buffer(data,4).value
                return [C.c_size_t.from_buffer(data,8+i*C.sizeof(C.c_size_t)).value for i in range(count)]
            if C.get_last_error()!=234:raise C.WinError(C.get_last_error())
            size*=2
        raise RuntimeError('Storage job process list exceeds bound')

    def pause_members(self):
        # Only handles returned by this owned job are ever suspended. Pausing
        # writers prevents another GB arriving while the inventory is read.
        kernel=self.api
        kernel.OpenProcess.argtypes=[W.DWORD,W.BOOL,W.DWORD];kernel.OpenProcess.restype=W.HANDLE
        nt=C.WinDLL('ntdll');nt.NtSuspendProcess.argtypes=[W.HANDLE];nt.NtSuspendProcess.restype=W.LONG
        handles={}
        try:
            while True:
                new=set(self.process_ids())-handles.keys()
                if not new:return list(handles.values())
                for pid in new:
                    handle=kernel.OpenProcess(0x0800|0x1000,False,pid)
                    if not handle:
                        if pid not in self.process_ids():continue
                        raise C.WinError(C.get_last_error())
                    if nt.NtSuspendProcess(handle)<0:kernel.CloseHandle(handle);raise RuntimeError('Cannot pause owned storage writer')
                    handles[pid]=handle
        except BaseException:
            self.resume_members(list(handles.values()));raise

    def resume_members(self,handles):
        nt=C.WinDLL('ntdll');nt.NtResumeProcess.argtypes=[W.HANDLE];nt.NtResumeProcess.restype=W.LONG
        for handle in handles:
            try:nt.NtResumeProcess(handle)
            finally:self.api.CloseHandle(handle)

    def terminate(self, exit_code=79):
        if not self.handle or not self.api.TerminateJobObject(self.handle,exit_code):
            raise C.WinError(C.get_last_error())

    def wait_empty(self, timeout=2.0):
        deadline=time.monotonic()+timeout
        while True:
            result=self.accounting()
            if result['active_processes']==0 or time.monotonic()>=deadline:
                return result
            time.sleep(.01)

    def __enter__(self): return self
    def __exit__(self, *_): self.close()
