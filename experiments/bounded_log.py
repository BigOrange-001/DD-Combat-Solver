"""One compact failure log per run; passing commands never create a log."""

# Storage guard precedes module-level writers and imports.
if __name__=='__main__':
    import sys as _storage_sys
    _storage_sys.dont_write_bytecode=True
    from storage_budget import install as _install_storage_budget
    _install_storage_budget()

import json,subprocess,time,threading,os,sys
from pathlib import Path
from storage_budget import LOG_LIMIT,batch,checked

class HeadTail:
    def __init__(self,limit=LOG_LIMIT):
        if limit<2:raise ValueError('head/tail needs at least two bytes')
        self.limit=limit;self.head=bytearray();self.tail=bytearray();self.total=0
    def feed(self,data):
        self.total+=len(data);n=self.limit//2
        if len(self.head)<n:
            prefix=data[:n-len(self.head)];self.head.extend(prefix);data=data[len(prefix):]
        if data:self.tail=(self.tail+data)[-(self.limit-n):]
    def bytes(self):return bytes(self.head+self.tail)

class QuietConsole:
    """Anonymous pipe suitable for both Popen and the private desktop adapter."""
    def __init__(self,path,context):self.path=path;self.context=context;self.buffer=HeadTail(1024*1024)
    def __enter__(self):
        read_fd,write_fd=os.pipe();self.reader=os.fdopen(read_fd,'rb',buffering=0);self.writer=os.fdopen(write_fd,'wb',buffering=0)
        def drain():
            try:
                for chunk in iter(lambda:self.reader.read(65536),b''):self.buffer.feed(chunk)
            finally:self.reader.close()
        self.thread=threading.Thread(target=drain,daemon=True);self.thread.start();return self.writer
    def __exit__(self,kind,error,traceback):
        self.writer.close()
        # An exception must reach the caller's owned-process cleanup even if
        # a descendant still holds stdout. Keep draining bounded memory until
        # EOF; never block that cleanup by joining an active producer here.
        self.thread.join(timeout=1 if error is not None else None)
        if error is not None:
            data=self.buffer.bytes()
            try:failure(self.path,dict(self.context,error=str(error)[:2048],console_bytes=self.buffer.total,
                        console_head=data[:4096].decode('utf-8','replace'),console_tail=data[-4096:].decode('utf-8','replace')))
            except RuntimeError as blocked:sys.stderr.write('Failure file not written: '+str(blocked)+'\n')

def failure(path,details):
    """Append only short locating data, never a full state or command output."""
    path=checked(path);line=(json.dumps(details,ensure_ascii=False,separators=(',',':'))+'\n').encode()
    if len(line)>65536:raise ValueError('Failure context must fit 64 KB; reference stored hashes instead')
    current=path.stat().st_size if path.exists() else 0
    batch(min(LOG_LIMIT,current+len(line)));path.parent.mkdir(parents=True,exist_ok=True)
    if path.exists() and path.stat().st_size+len(line)>LOG_LIMIT:
        with path.open('rb') as stream:
            head=stream.read(LOG_LIMIT//2);stream.seek(max(0,path.stat().st_size-(LOG_LIMIT//2-len(line))))
            tail=stream.read()
        with path.open('wb') as stream:stream.write(head+tail+line)
    else:
        with path.open('ab') as stream:stream.write(line)

def capture_process(process,output,timeout=None):
    """Wait for the owned process, not an inherited pipe writer's EOF."""
    def drain():
        try:
            read=getattr(process.stdout,'read1',process.stdout.read)
            for chunk in iter(lambda:read(65536),b''):output.feed(chunk)
        except (OSError,ValueError):pass
        finally:process.stdout.close()
    reader=threading.Thread(target=drain,daemon=True);reader.start()
    try:return process.wait(timeout=timeout)
    except BaseException:
        if process.poll() is None:process.kill()
        raise
    # A service can keep a pipe open after our entire owned job exited.
    # The reader owns closure; closing a blocked buffered reader here hangs.
    finally:reader.join(timeout=1)


def run(command,*,log,context,cwd=None,timeout=None,env=None,completion=None):
    """Bound pipe memory. No file on success; failure has one locating record.

    Output is intentionally not archived. A specific RNG investigation uses
    the separate evidence channel, not generic process console logs.
    """
    batch(0);started=time.monotonic();output=HeadTail(1024*1024)
    # communicate() would buffer all output; drain continuously instead.
    process=subprocess.Popen(command,cwd=cwd,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
    code=capture_process(process,output,timeout)
    incomplete=completion is not None and not completion()
    if code or incomplete:
        failure(log,dict(context,returncode=code,seconds=round(time.monotonic()-started,3),console_bytes=output.total,
                         missing_completion_marker=incomplete,console_context=output.bytes()[-8192:].decode('utf-8','replace')))
        if code:raise subprocess.CalledProcessError(code,command)
        raise RuntimeError('Command exited zero without required completion evidence')
    return {'passed':1,'failed':0,'seconds':round(time.monotonic()-started,3)}
