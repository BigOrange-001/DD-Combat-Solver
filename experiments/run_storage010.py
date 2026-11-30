"""Fixed-budget native build/analysis runner; no passing console log file."""

# Storage guard precedes module-level writers and imports.
if __name__=='__main__':
    import sys as _storage_sys
    _storage_sys.dont_write_bytecode=True
    from storage_budget import install as _install_storage_budget
    _install_storage_budget()

import argparse,sys,time
from pathlib import Path
from storage_budget import install,batch,StorageLimitError,WORK
from bounded_log import HeadTail,failure,capture_process
import subprocess

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--expected-bytes',type=int,required=True)
    parser.add_argument('--quiet',action='store_true')
    parser.add_argument('command',nargs=argparse.REMAINDER)
    arg=parser.parse_args();command=arg.command[1:] if arg.command[:1]==['--'] else arg.command
    if not command:parser.error('Native command required')
    started=time.monotonic()
    try:
        install();batch(arg.expected_bytes)
        if arg.quiet:
            process=subprocess.Popen(command,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,storage_expected_bytes=arg.expected_bytes,storage_cleanup_after_root=True)
            output=HeadTail(1024*1024)
            code=capture_process(process,output)
            if code:
                failure(WORK/'run-failures.jsonl',{'stage':'native-command','program':Path(command[0]).name,'returncode':code,
                        'head':output.bytes()[:4096].decode('utf-8','replace'),'tail':output.bytes()[-4096:].decode('utf-8','replace')})
            print(f'passed={int(code==0)} failed={int(code!=0)} seconds={time.monotonic()-started:.3f}')
        else:
            process=subprocess.Popen(command,storage_expected_bytes=arg.expected_bytes,storage_cleanup_after_root=True);code=process.wait()
        raise SystemExit(code)
    except StorageLimitError as error:print(str(error),file=sys.stderr);raise SystemExit(78)
