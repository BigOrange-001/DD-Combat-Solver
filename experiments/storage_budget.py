"""Fixed storage limits. No production override or confirmation bypass.

Small designated reports remain writable when bulk storage is closed. Cleanup
may only discard confirmed disposable files, or replace duplicate byte content
with verified same-volume hardlinks without increasing stored payload bytes.
"""
import argparse,builtins,io,json,os,shutil,sys,threading,weakref
from pathlib import Path

ROOT=Path(__file__).resolve().parents[1]
WORK=ROOT/'work'
GB=1_000_000_000
WORK_LIMIT=200*GB
FREE_MINIMUM=100*GB
BATCH_LIMIT=10*GB
CHECK_INTERVAL=GB
LOG_LIMIT=50_000_000
NIGHT_REPORT=WORK/'NIGHT-REPORT-20261114.md'
NIGHT_REPORT_LIMIT=1_000_000

class StorageLimitError(RuntimeError):pass

def enforce(work_bytes,free_bytes,expected_bytes=0):
    if type(expected_bytes) is not int or expected_bytes<0:raise StorageLimitError('Storage budget: expected batch bytes must be a nonnegative integer')
    if work_bytes>WORK_LIMIT:raise StorageLimitError(f'Storage budget: work={work_bytes} exceeds {WORK_LIMIT}; bulk writing stopped')
    if free_bytes<FREE_MINIMUM:raise StorageLimitError(f'Storage budget: free={free_bytes} below {FREE_MINIMUM}; writing stopped')
    if expected_bytes>BATCH_LIMIT:raise StorageLimitError(f'Storage budget: expected batch={expected_bytes} exceeds {BATCH_LIMIT}; not executed; report for user decision')
    if work_bytes+expected_bytes>WORK_LIMIT:raise StorageLimitError('Storage budget: batch reservation would exceed work limit; not executed')
    if free_bytes-expected_bytes<FREE_MINIMUM:raise StorageLimitError('Storage budget: batch reservation would cross free-space minimum; not executed')

def checked(path):
    name=os.fsdecode(os.fspath(path))
    if name.startswith('\\\\?\\'):name=name[4:]
    path=Path(name).absolute()
    for p in (path,*path.parents):
        if p.is_symlink() or p.is_junction():raise StorageLimitError('Storage budget: redirected path refused: '+str(p))
    return path

def measure(root=None):
    if root is None:root=WORK
    # Rolling retirement and hash-replay cleanup can remove a directory
    # between scandir/stat calls. Retry the WHOLE inventory, never treat an
    # unvisited subtree as zero or ignore a permission/reparse failure.
    for attempt in range(3):
        try:return _measure_once(root)
        except FileNotFoundError as error:
            if attempt==2:
                raise StorageLimitError('Storage budget: inventory changed during three complete scans; bulk writing stopped') from error


def _measure_once(root):
    root=checked(root)
    if os.name=='nt' and root.exists():
        from inventory_ntfs322 import UnsupportedVolume, census
        try:
            return dict(census(root),free_bytes=shutil.disk_usage(ROOT.anchor).free)
        except UnsupportedVolume:
            pass
    return _stat_inventory(root)


def _stat_inventory(root):
    root=checked(root);seen=set();count=0;logical=0;unique=0
    if not root.exists():return {'files':0,'logical_bytes':0,'work_bytes':0,'distinct_files':0,'free_bytes':shutil.disk_usage(ROOT.anchor).free}
    stack=[root]
    while stack:
        with os.scandir(stack.pop()) as entries:
            for e in entries:
                s=e.stat(follow_symlinks=False)
                if getattr(s,'st_file_attributes',0)&0x400:raise StorageLimitError('Storage budget: redirected inventory path '+e.path)
                if e.is_dir(follow_symlinks=False):stack.append(e.path)
                elif e.is_file(follow_symlinks=False):
                    # Windows DirEntry.stat returns zero inode/link count.
                    s=os.stat(e.path,follow_symlinks=False);count+=1;logical+=s.st_size
                    key=(s.st_dev,s.st_ino) if s.st_ino else ('path',e.path)
                    if key not in seen:seen.add(key);unique+=s.st_size
    return {'files':count,'logical_bytes':logical,'work_bytes':unique,'distinct_files':len(seen),'free_bytes':shutil.disk_usage(ROOT.anchor).free}

_lock=threading.RLock()
_snapshot=None
_charged=0
_since_check=0
_batch_written=0
_installed=False
_inside=threading.local()
_writers=weakref.WeakSet()

def check(expected_bytes=0,refresh=True):
    global _snapshot,_charged,_since_check
    with _lock:
        if refresh or _snapshot is None:
            for writer in list(_writers):
                if not writer.closed:writer.flush()
            _snapshot=measure();_charged=0;_since_check=0
        free=shutil.disk_usage(ROOT.anchor).free
        enforce(_snapshot['work_bytes']+_charged,free,expected_bytes)
        return dict(_snapshot,free_bytes=free)

def charge(size):
    """Reserve growth before a write; remeasure at each 1 GB boundary."""
    global _charged,_since_check,_batch_written
    if type(size) is not int or size<0:raise StorageLimitError('Storage budget: invalid write reservation')
    with _lock:
        if _batch_written+size>BATCH_LIMIT:raise StorageLimitError('Storage budget: this CLI batch would write over 10 GB; stopped before write')
        if _snapshot is None or _since_check+size>=CHECK_INTERVAL:check(refresh=True)
        enforce(_snapshot['work_bytes']+_charged,shutil.disk_usage(ROOT.anchor).free,size)
        _charged+=size;_since_check+=size;_batch_written+=size

def batch(expected_bytes):
    # Within one process the file wrappers and descendant-job IO meter keep
    # the inventory conservative; rescan each GB instead of every tiny JSON.
    if type(expected_bytes) is not int or expected_bytes<0:raise StorageLimitError('Storage budget: invalid batch byte estimate')
    if _batch_written+expected_bytes>BATCH_LIMIT:raise StorageLimitError(f'Storage budget: combined CLI batch estimate={_batch_written+expected_bytes} exceeds {BATCH_LIMIT}; not executed')
    return check(expected_bytes,refresh=_snapshot is None)

def remaining_batch_bytes():return max(0,BATCH_LIMIT-_batch_written)

def _report_allowed(path):
    # Explicit user allowance: analyses/documents while the hard cap is hit.
    # This is a single bounded report, never a data/output-directory exception.
    return path in (NIGHT_REPORT,WORK/'REPORT-011.md')

def _managed(path):
    # The quota applies to the entire project command, including a caller's
    # alternate output path. Another drive is not a quota bypass.
    return True

class _Writer:
    """Charge all writes, including overwrites, before issuing the write.

    Conservative accounting is reset by a real inventory every GB. This never
    treats truncation or replacing an old file as free capacity in advance.
    """
    def __init__(self,stream):self._stream=stream;_writers.add(self)
    def __getattr__(self,name):return getattr(self._stream,name)
    def __enter__(self):return self
    def __exit__(self,*args):return self._stream.__exit__(*args)
    def __iter__(self):return self
    def __next__(self):return next(self._stream)
    def write(self,value):
        written=0
        for offset in range(0,len(value),1024*1024):
            part=value[offset:offset+1024*1024]
            length=len(part.encode(self._stream.encoding or 'utf-8',errors=self._stream.errors or 'strict')) if isinstance(part,str) else len(part)
            # Text files may translate LF to CRLF on Windows.
            if isinstance(part,str) and os.name=='nt':length+=part.count('\n')
            charge(length);written+=self._stream.write(part)
        return written
    def writelines(self,values):
        for value in values:self.write(value)
    def truncate(self,size=None):
        size=self._stream.tell() if size is None else size
        charge(max(0,size-os.fstat(self._stream.fileno()).st_size))
        return self._stream.truncate(size)

class _ReportWriter(_Writer):
    def write(self,value):
        size=len(value.encode(self._stream.encoding or 'utf-8')) if isinstance(value,str) else len(value)
        if isinstance(value,str) and os.name=='nt':size+=value.count('\n')
        if self._stream.tell()+size>NIGHT_REPORT_LIMIT:raise StorageLimitError('Night report exceeds 1 MB; summaries only')
        return self._stream.write(value)
    def truncate(self,size=None):
        size=self._stream.tell() if size is None else size
        if size>NIGHT_REPORT_LIMIT:raise StorageLimitError('Night report exceeds 1 MB')
        return self._stream.truncate(size)

_original_open=builtins.open
_original_io_open=io.open
def _wrapped_opener(opener):
    def opening(file,mode='r',*args,**kwargs):
        stream=opener(file,mode,*args,**kwargs)
        if isinstance(file,(str,bytes,os.PathLike)) and any(c in mode for c in 'wax+'):
            path=checked(file)
            if _report_allowed(path):return _ReportWriter(stream)
            if _managed(path):return _Writer(stream)
        return stream
    return opening

def _audit(event,args):
    if getattr(_inside,'active',False):return
    if event=='subprocess.Popen':
        # The child may use Win32/fd I/O which bypasses Python's open hook.
        # Refuse launch while over budget; guarded native batches additionally
        # require the external job-meter runner, not an unmetered Popen.
        check(0,refresh=_snapshot is None);return
    if event=='os.mkdir':
        name=args[0]
        if isinstance(name,(str,bytes,os.PathLike)) and _managed(checked(name)):check(0,refresh=_snapshot is None)
        return
    if event=='shutil.copyfile':
        source,destination=args
        if _managed(checked(destination)):charge(os.stat(source,follow_symlinks=False).st_size)
        return
    if event!='open':return
    name,mode,flags=args
    if not isinstance(name,(str,bytes,os.PathLike)):return
    writing=any(c in (mode or '') for c in 'wax+') or isinstance(flags,int) and bool(flags&(os.O_WRONLY|os.O_RDWR|os.O_CREAT|os.O_TRUNC|os.O_APPEND))
    if not writing:return
    try:
        _inside.active=True
        path=checked(os.fsdecode(name))
        if _report_allowed(path):
            if path.is_file() and os.stat(path,follow_symlinks=False).st_nlink>1:raise StorageLimitError('Night report must not alias a shared CAS object')
            return
        if path.is_relative_to(WORK) and path.is_file() and os.stat(path,follow_symlinks=False).st_nlink>1:
            raise StorageLimitError('Storage budget: shared immutable CAS alias; write a NEW output/version instead: '+str(path))
        if _managed(path):
            check(0,refresh=_snapshot is None)
    finally:_inside.active=False

def install():
    global _installed
    if _installed:return
    sys.dont_write_bytecode=True
    sys.addaudithook(_audit)
    builtins.open=_wrapped_opener(_original_open);io.open=_wrapped_opener(_original_io_open)
    from storage_process import install as install_process_meter
    install_process_meter()
    _installed=True

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('command',choices=['measure','check']);p.add_argument('--expected-bytes',type=int,default=0);a=p.parse_args()
    try:
        result=measure() if a.command=='measure' else check(a.expected_bytes)
        print(json.dumps(result,separators=(',',':')))
    except StorageLimitError as e:print(str(e),file=sys.stderr);raise SystemExit(78)
