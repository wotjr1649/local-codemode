//! 실행별 외부 Job과 Worker 전용 Job(spec §5). 이름 없이 상속 불가로 만들며 핸들은 Host만 가진다.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOB_OBJECT_LIMIT_PROCESS_TIME, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECTINFOCLASS, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};

use super::check;
use crate::Policy;

/// Job 한도. 설정값과 조회값을 그대로 비교한다. breakaway 플래그는 넣지 않는다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    pub flags: u32,
    pub active_processes: u32,
    pub process_memory: usize,
    /// Per-process user time in 100 ns units; 0 is none.
    pub process_time: i64,
}

impl Limits {
    /// kill-on-close, 프로세스별 commit, 활성 프로세스는 Worker 몫에 launcher 1을 더한다.
    /// shortcut: 활성 2는 콘솔 호스트·PSEC helper가 계수되지 않는다는 가정이다. B-04 실측으로 확정한다.
    pub fn outer(policy: &Policy) -> Self {
        Self {
            flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            active_processes: policy.max_processes() + 1,
            process_memory: policy.process_memory_bytes() as usize,
            process_time: 0,
        }
    }

    /// Host가 만드는 일반 자식용(plan §2-22 d): kill-on-close만 둔다.
    pub fn kill_on_close() -> Self {
        Self {
            flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            active_processes: 0,
            process_memory: 0,
            process_time: 0,
        }
    }

    pub fn worker_only(policy: &Policy) -> Self {
        let process_time = policy
            .cpu_limit()
            .map_or(0, |time| (time.as_nanos() / 100) as i64);
        let timed = match process_time {
            0 => 0,
            _ => JOB_OBJECT_LIMIT_PROCESS_TIME,
        };
        Self {
            flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS | timed,
            active_processes: policy.max_processes(),
            process_memory: 0,
            process_time,
        }
    }
}

/// 조회 버퍼보다 많은 프로세스가 있으면 조회가 실패하므로 그 자체로 거부 사유다.
#[repr(C)]
struct PidList {
    assigned: u32,
    listed: u32,
    ids: [usize; 8],
}

pub struct Job(OwnedHandle);

impl Job {
    pub fn create(limits: Limits) -> io::Result<Self> {
        // SAFETY: 기본 보안 속성(상속 불가)의 이름 없는 Job을 만든다. 실패하면 null이다.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        let job = Self(super::owned(raw)?);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = limits.flags;
        info.BasicLimitInformation.ActiveProcessLimit = limits.active_processes;
        info.ProcessMemoryLimit = limits.process_memory;
        info.BasicLimitInformation.PerProcessUserTimeLimit = limits.process_time;
        // SAFETY: 크기를 알려 준 지역 구조체를 OS가 읽기만 한다.
        check(unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            )
        })?;
        Ok(job)
    }

    pub fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    pub fn assign(&self, process: HANDLE) -> io::Result<()> {
        // SAFETY: 두 핸들 모두 호출 동안 살아 있는 유효 핸들이다.
        check(unsafe { AssignProcessToJobObject(self.raw(), process) })
    }

    pub fn contains(&self, process: HANDLE) -> io::Result<bool> {
        let mut inside = 0;
        // SAFETY: 유효 핸들과 지역 출력 변수만 넘긴다.
        check(unsafe { IsProcessInJob(process, self.raw(), &mut inside) })?;
        Ok(inside != 0)
    }

    pub fn pids(&self) -> io::Result<Vec<u32>> {
        let mut list = PidList {
            assigned: 0,
            listed: 0,
            ids: [0; 8],
        };
        // SAFETY: JobObjectBasicProcessIdList 형식의 지역 버퍼다.
        unsafe { self.query(JobObjectBasicProcessIdList, &mut list) }?;
        if list.assigned != list.listed {
            return Err(io::Error::other("job process list truncated"));
        }
        let ids = list.ids.iter().take(list.listed as usize);
        Ok(ids.map(|&id| id as u32).collect())
    }

    /// (누적 프로세스 수, 활성 프로세스 수).
    pub fn accounting(&self) -> io::Result<(u32, u32)> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: 정보 종류와 구조체가 일치한다.
        unsafe { self.query(JobObjectBasicAccountingInformation, &mut info) }?;
        Ok((info.TotalProcesses, info.ActiveProcesses))
    }

    pub fn limits(&self) -> io::Result<Limits> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: 정보 종류와 구조체가 일치한다.
        unsafe { self.query(JobObjectExtendedLimitInformation, &mut info) }?;
        Ok(Limits {
            flags: info.BasicLimitInformation.LimitFlags,
            active_processes: info.BasicLimitInformation.ActiveProcessLimit,
            process_memory: info.ProcessMemoryLimit,
            process_time: info.BasicLimitInformation.PerProcessUserTimeLimit,
        })
    }

    /// Job 안 프로세스 하나가 쓴 최대 commit(바이트).
    pub fn peak_process_memory(&self) -> io::Result<usize> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: 정보 종류와 구조체가 일치한다.
        unsafe { self.query(JobObjectExtendedLimitInformation, &mut info) }?;
        Ok(info.PeakProcessMemoryUsed)
    }

    /// Job 안의 모든 프로세스를 Host 정지 전용 종료 코드로 끝낸다(spec §6). 기다리지 않는다.
    pub fn terminate(&self) -> io::Result<()> {
        // SAFETY: 이 Job의 유효 핸들이다.
        check(unsafe { TerminateJobObject(self.raw(), crate::HOST_STOP_EXIT) })
    }

    /// until까지 활성 프로세스 수가 0이 되는지 본다. 조회 실패는 None이다.
    pub fn wait_empty(&self, until: Instant) -> Option<bool> {
        loop {
            if self.accounting().ok()?.1 == 0 {
                return Some(true);
            }
            if Instant::now() >= until {
                return Some(false);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// # Safety
    /// T는 class가 요구하는 repr(C) 구조체여야 한다.
    unsafe fn query<T>(&self, class: JOBOBJECTINFOCLASS, out: &mut T) -> io::Result<()> {
        // SAFETY: 호출자가 class와 T의 일치를 보장하고, 크기를 함께 넘긴다.
        check(unsafe {
            QueryInformationJobObject(
                self.raw(),
                class,
                (out as *mut T).cast(),
                size_of::<T>() as u32,
                null_mut(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p0_job_limits() {
        let outer = Limits::outer(&Policy::P0);
        assert_eq!(
            (outer.active_processes, outer.process_memory),
            (2, 128 * 1024 * 1024)
        );
        assert_ne!(outer.flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);
        let worker = Limits::worker_only(&Policy::P0);
        assert_eq!((worker.active_processes, worker.process_memory), (1, 0));
        // breakaway 허용 플래그(BREAKAWAY_OK 0x800, SILENT_BREAKAWAY_OK 0x1000)는 없다.
        assert_eq!((outer.flags | worker.flags) & 0x1800, 0);
        assert_eq!(worker.process_time, 0);
    }

    /// long-parallel-runs spec S8: the commit limit is for eight scripts, and the CPU limit is the Worker's alone.
    #[test]
    fn shared_job_limits_reach_the_os() {
        let outer = Limits::outer(&Policy::SHARED);
        assert_eq!(
            (outer.active_processes, outer.process_memory as u64),
            (2, crate::SHARED_COMMIT_BYTES)
        );
        assert_eq!(outer.process_time, 0);
        let worker = Limits::worker_only(&Policy::SHARED);
        assert_eq!(worker.process_time, 240 * 10_000_000);
        assert_ne!(worker.flags & JOB_OBJECT_LIMIT_PROCESS_TIME, 0);
        let cpu = Limits::worker_only(&Policy::conformance("budget-cpu"));
        assert_eq!(cpu.process_time, 2 * 10_000_000);
        // A real Job object reads back what was set, as the Ready observation compares it.
        // The one-run policy too: an unset CPU limit must read back as none.
        let one = [Limits::outer(&Policy::P0), Limits::worker_only(&Policy::P0)];
        for limits in [outer, worker, cpu].into_iter().chain(one) {
            let job = Job::create(limits).unwrap();
            assert_eq!(job.limits().unwrap(), limits);
        }
    }
}
