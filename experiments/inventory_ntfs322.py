"""Enumerate NTFS directory metadata once, retaining exact hardlink IDs."""
import ctypes as C
from ctypes import wintypes as W


K=C.WinDLL('kernel32',use_last_error=True)
K.CreateFileW.argtypes=[W.LPCWSTR,W.DWORD,W.DWORD,C.c_void_p,W.DWORD,W.DWORD,W.HANDLE]
K.CreateFileW.restype=W.HANDLE
K.GetFileInformationByHandleEx.argtypes=[W.HANDLE,C.c_int,C.c_void_p,W.DWORD]
K.GetFileInformationByHandleEx.restype=W.BOOL
K.GetFileInformationByHandle.argtypes=[W.HANDLE,C.c_void_p]
K.GetFileInformationByHandle.restype=W.BOOL
K.GetVolumeInformationByHandleW.argtypes=[W.HANDLE,W.LPWSTR,W.DWORD,
    C.POINTER(W.DWORD),C.POINTER(W.DWORD),C.POINTER(W.DWORD),W.LPWSTR,W.DWORD]
K.GetVolumeInformationByHandleW.restype=W.BOOL
K.CloseHandle.argtypes=[W.HANDLE]
K.CloseHandle.restype=W.BOOL

DIRECTORY=0x10
REPARSE_POINT=0x400
ATTRIBUTE_TAG_INFO=9
FILE_ID_BOTH_DIRECTORY_INFO=10
UNSUPPORTED=(1,50,87)


class UnsupportedVolume(Exception):
    pass


class DirectoryEntry(C.Structure):
    _fields_=[('next',W.DWORD),('index',W.DWORD),('birth',C.c_int64),('access',C.c_int64),
        ('write',C.c_int64),('change',C.c_int64),('size',C.c_int64),('allocation',C.c_int64),
        ('attributes',W.DWORD),('name_bytes',W.DWORD),('ea',W.DWORD),('short_bytes',C.c_byte),
        ('short_name',C.c_wchar*12),('file_id',C.c_uint64),('name',C.c_wchar*1)]


class FileInformation(C.Structure):
    _fields_=[('attributes',W.DWORD),('birth',W.FILETIME),('access',W.FILETIME),
        ('write',W.FILETIME),('volume',W.DWORD),('size_high',W.DWORD),('size_low',W.DWORD),
        ('links',W.DWORD),('identity_high',W.DWORD),('identity_low',W.DWORD)]


def verify_alias_size(path,identity):
    from storage_budget import StorageLimitError
    handle=K.CreateFileW('\\\\?\\'+str(path),0x80,7,None,3,0x00200000,None)
    if not handle or handle==C.c_void_p(-1).value:
        raise C.WinError(C.get_last_error())
    try:
        info=FileInformation()
        if not K.GetFileInformationByHandle(handle,C.byref(info)):
            raise C.WinError(C.get_last_error())
        if info.attributes&(REPARSE_POINT|DIRECTORY):
            raise StorageLimitError('Storage census encountered redirected or replaced file '+str(path))
        if (info.identity_high<<32|info.identity_low)!=identity:
            raise FileNotFoundError('Storage alias changed identity during inventory')
        return info.size_high<<32|info.size_low
    finally:
        K.CloseHandle(handle)


def volume(handle):
    name=C.create_unicode_buffer(32)
    if not K.GetVolumeInformationByHandleW(handle,None,0,None,None,None,name,len(name)):
        error=C.get_last_error()
        if error in UNSUPPORTED:
            raise UnsupportedVolume
        raise C.WinError(error)
    if name.value!='NTFS':
        raise UnsupportedVolume


def entries(directory,buffer,root):
    from storage_budget import StorageLimitError
    # Open the entry itself, and refuse reparse points even if the path changed
    # since its parent directory was enumerated.
    path='\\\\?\\'+str(directory)
    handle=K.CreateFileW(path,0x81,7,None,3,0x02200000,None)
    if not handle or handle==C.c_void_p(-1).value:
        raise C.WinError(C.get_last_error())
    try:
        attributes=(W.DWORD*2)()
        if not K.GetFileInformationByHandleEx(handle,ATTRIBUTE_TAG_INFO,attributes,C.sizeof(attributes)):
            raise C.WinError(C.get_last_error())
        if attributes[0]&REPARSE_POINT or not attributes[0]&DIRECTORY:
            raise StorageLimitError('Storage census encountered redirected directory '+str(directory))
        if root:
            volume(handle)
        length=C.sizeof(buffer)
        while True:
            if not K.GetFileInformationByHandleEx(handle,FILE_ID_BOTH_DIRECTORY_INFO,buffer,length):
                error=C.get_last_error()
                if error==18:  # ERROR_NO_MORE_FILES
                    return
                if error in UNSUPPORTED:
                    raise UnsupportedVolume
                raise C.WinError(error)
            offset=0
            while True:
                row=DirectoryEntry.from_buffer(buffer,offset)
                name_start=offset+DirectoryEntry.name.offset
                if row.name_bytes%2 or name_start+row.name_bytes>length:
                    raise StorageLimitError('Invalid storage directory entry length')
                name=buffer[name_start:name_start+row.name_bytes].decode('utf-16-le','surrogatepass')
                if name not in ('.','..'):
                    yield name,row.attributes,row.file_id,row.size
                if not row.next:
                    break
                if row.next<DirectoryEntry.name.offset+row.name_bytes or row.next%8 or offset+row.next+C.sizeof(DirectoryEntry)>length:
                    raise StorageLimitError('Invalid storage directory entry offset')
                offset+=row.next
    finally:
        K.CloseHandle(handle)


def census(root):
    from storage_budget import StorageLimitError
    # File reference IDs are unique on this one NTFS volume. No directory may
    # redirect us onto another volume or into an unrelated filesystem tree.
    if root.drive.startswith('\\'):
        raise UnsupportedVolume
    stack=[root]
    buffer=C.create_string_buffer(64*1024)
    seen={}
    count=logical=0
    while stack:
        folder=stack.pop()
        for name,attributes,identity,size in entries(folder,buffer,folder==root):
            if attributes&REPARSE_POINT:
                raise StorageLimitError('Storage budget: redirected inventory path '+str(folder/name))
            if attributes&DIRECTORY:
                stack.append(folder/name)
                continue
            if size<0:
                raise StorageLimitError('Invalid storage file length')
            key=identity or folder/name
            previous=seen.setdefault(key,size)
            if previous!=size:
                if not identity:
                    raise FileNotFoundError('Storage file without NTFS identity changed during inventory')
                # The directory index can retain different lengths for the
                # same hardlinked file. Verify the alias by an actual handle
                # and charge at least every observed length, even on shrink.
                seen[key]=max(previous,size,verify_alias_size(folder/name,identity))
            count+=1
            logical+=size
    return dict(files=count,logical_bytes=logical,work_bytes=sum(seen.values()),distinct_files=len(seen))
