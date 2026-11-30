"""Meter every Python-launched child and its descendants in an owned job.

Created suspended, attached before execution; never attaches to an existing
user process. Rechecks on each GB and terminates this job only on failure.
"""
import ctypes,os,subprocess,sys,threading,time
from owned_job import OwnedJob

_Popen=subprocess.Popen
_installed=False

class AdapterMeter:
    def __init__(self,handle,reservation,stock=None):
        self._storage_stock011=stock
        self._storage_reservation=reservation;self.storage_error=None;self._storage_done=threading.Event();self._storage_job=OwnedJob()
        try:self._storage_job.attach(handle)
        except BaseException:self._storage_job.close();raise
        threading.Thread(target=self._meter,name='storage-adapter-meter',daemon=True).start()
    def _meter(self):BudgetPopen._meter(self)
    def finished(self,timeout=None):
        if not self._storage_done.wait(timeout):raise RuntimeError('Storage adapter accounting did not finish')
        if self.storage_error:raise self.storage_error

class BudgetPopen(_Popen):
    def __init__(self,*args,**kwargs):
        import storage_budget as budget
        self._storage_point011=None
        self._storage_stock011=None
        self._storage_defer_cleanup=kwargs.pop('storage_defer_job_cleanup',False)
        # A native CLI runner owns the lifetime of background helpers too.
        # Do not apply this to persistent game/adapter sessions implicitly.
        self._storage_cleanup_after_root=kwargs.pop('storage_cleanup_after_root',False)
        self._storage_root_complete=threading.Event()
        # A conservative fixed maximum for legacy children whose output size
        # is unknown. New batch exporters supply a tighter explicit estimate.
        self._storage_reservation=kwargs.pop('storage_expected_bytes',budget.remaining_batch_bytes())
        if type(self._storage_reservation) is not int or not 0<self._storage_reservation<=budget.remaining_batch_bytes():
            raise budget.StorageLimitError('Invalid/excessive native batch estimate; child not launched')
        if not self._storage_reservation:raise budget.StorageLimitError('Storage batch exhausted before child launch')
        budget.batch(self._storage_reservation)
        if os.name!='nt':raise budget.StorageLimitError('Storage child meter requires Windows job accounting')
        if kwargs.get('creationflags',0)&4:raise budget.StorageLimitError('Caller-owned suspended child needs an explicit storage handoff')
        kwargs['creationflags']=kwargs.get('creationflags',0)|4
        process_memory_limit = kwargs.pop('process_memory_limit_bytes', None)
        self.storage_error=None;self._storage_done=threading.Event();self._storage_job=OwnedJob(process_memory_limit)
        try:
            super().__init__(*args,**kwargs);self._storage_job.attach(self._handle)
            nt=ctypes.WinDLL('ntdll');nt.NtResumeProcess.argtypes=[ctypes.c_void_p];nt.NtResumeProcess.restype=ctypes.c_long
            thread=threading.Thread(target=self._meter,name='storage-job-meter',daemon=True);thread.start()
            if nt.NtResumeProcess(int(self._handle))<0:raise RuntimeError('Cannot resume newly owned child')
        except BaseException:
            self._storage_job.close();raise
    def _meter(self):
        import storage_budget as budget
        last=0
        try:
            while True:
                total=self._storage_job.io_written()
                stock=getattr(self,'_storage_stock011',None)
                if stock is None and total>self._storage_reservation:raise budget.StorageLimitError(f'Storage job wrote {total} bytes, exceeding declared reservation {self._storage_reservation}; owned job stopped')
                if (stock is None and total-last>=budget.CHECK_INTERVAL) or (stock is not None and stock.needs_census(total)):
                    handles=self._storage_job.pause_members()
                    try:
                        budget.check(refresh=True)
                        if stock is not None:stock.census(self._storage_job.io_written())
                        last=self._storage_job.io_written()
                    finally:self._storage_job.resume_members(handles)
                budget.enforce(0,budget.shutil.disk_usage(budget.ROOT.anchor).free)
                if self._storage_job.accounting()['active_processes']==0:
                    if stock is not None:
                        stock.census(total);budget.check(refresh=True)
                    elif getattr(self,'_storage_point011',None) is not None:
                        # The juror and its descendants remain bounded by
                        # their own declared per-point reservation above.
                        # Recount actual global storage; retired previous
                        # points are not a cumulative whole-battle batch.
                        budget.check(refresh=True)
                    else:budget.charge(total-last)
                    break
                if getattr(self,'_storage_cleanup_after_root',False) and self._storage_root_complete.is_set():
                    # Cargo/link can leave VCTIP running after a successful
                    # build. Only this launch's owned job is terminated; final
                    # IO is still metered after every member has exited.
                    self._storage_job.terminate(0)
                time.sleep(.05)
        except BaseException as error:
            self.storage_error=error
            sys.stderr.write('Storage budget stopped owned child job: '+str(error)+'\n')
            self._storage_job.terminate(78)
        finally:self._storage_job.close();self._storage_done.set()
    def wait(self,timeout=None):
        code=super().wait(timeout=timeout)
        if self._storage_defer_cleanup:return code
        if self._storage_cleanup_after_root:self._storage_root_complete.set()
        self.finish_storage(timeout)
        return code
    def finish_storage(self,timeout=None):
        if not self._storage_done.wait(timeout):raise subprocess.TimeoutExpired(self.args,timeout)
        if self.storage_error:raise self.storage_error

def install():
    global _installed
    if not _installed:subprocess.Popen=BudgetPopen;_installed=True
