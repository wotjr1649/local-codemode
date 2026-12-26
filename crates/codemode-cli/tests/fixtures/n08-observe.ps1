# N-08 관측기(plan §2-16, §2-19 g, §4 B-05). 비상승 pwsh 세션 전용 관측기이며 실행 전 정적 검토 대상이다.
# 하는 일: 고정 C# 조각(Add-Type)으로 Win32 API만 불러 100 ms(기본) 주기로 TCP/UDP 소유 PID 표(GetExtendedTcpTable·
#   GetExtendedUdpTable, IPv4/IPv6)와 Toolhelp 프로세스 스냅숏(pid·ppid·이미지 이름)을 읽는다. 한 바퀴 시간을 모두 적고,
#   바퀴 사이 간격이 주기의 2배를 넘으면 gap 이벤트를 적는다. 스크립트에 고정된 명령 목록(C-09 smoke·cancel-timeout·crash,
#   C-08 doctor, n08-control.ps1)을 자기 Job(kill-on-close, 중첩 허용) 안에서 차례로 실행하고, Job 완료 포트의 새 프로세스·
#   종료 알림을 pid와 함께 적는다. 끝에서 Job TotalProcesses와 새 프로세스 알림 수를 대조해 다르면 summary를 BLOCKED로 둔다.
#   프로세스 역할(제품·대조군)은 명령 루트 PID와 부모 PID 계보로만 정하고, PID는 생성 시각과 함께 식별해 재사용을 구분한다.
#   제품 프로세스의 로드 모듈 파일 이름(경로 제외)은 열 수 있을 때만 적는다. 결과는 .local\proofs\native-gate\n08 아래 JSON lines로 쓴다.
# 하지 않는 일: 임의 명령 입력(목록은 고정), 네트워크 접속(loopback은 n08-control.ps1만), 자기 Job 밖 프로세스 종료,
#   설정 변경, 관리자 도구(ETW·pktmon)·상승 사용, .local\proofs 밖 쓰기. 자체 상한 240초(명령 종료 뒤 관측 60초 포함).
# 제품 PID에 귀속된 socket이나 예상 밖 프로세스가 하나라도 보이면 summary가 fail을 적는다.
# 예열(maint-2026-12 spec §3): stopwatch 전에 조회와 명령 시작 경로를 한 번씩 거치고(프로세스·socket·파일을 만들지 않음)
#   'warmup' 사건을 적은 뒤, 명령 없는 빈 바퀴 2개를 같은 gap 규칙으로 돌고 첫 명령을 시작한다.
# Warm-up also runs Read-Port and $Scan once on the observer itself with no log output, then empties their state.
[CmdletBinding()]
param(
    # Path to <root>\bin\codemode.exe of the staged install layout (conformance §2); the state root comes from this path.
    [Parameter(Mandatory)][ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })][string]$Codemode,
    # Path to the C-09 manifest (conformance §4), kept outside the install directory.
    [Parameter(Mandatory)][ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })][string]$Manifest,
    # plan이 정한 주기는 100 ms다. 허용 범위는 100-1000 ms(느릴수록 짧은 활동을 놓친다).
    [ValidateRange(100, 1000)][int]$IntervalMs = 100
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$CapSeconds = 240
$PostSeconds = 60
$CommandSeconds = 60
$IdleLaps = 2   # 첫 명령 전 빈 바퀴 수(예열)
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
$Proofs = Join-Path $Root '.local\proofs\native-gate\n08'
# The Release bytes are the ones in the staged install layout the caller names (same as C-09 and C-08).
$Codemode = (Resolve-Path -LiteralPath $Codemode).Path
$Manifest = (Resolve-Path -LiteralPath $Manifest).Path
$Release = Split-Path -Parent $Codemode
$ControlScript = Join-Path $PSScriptRoot 'n08-control.ps1'
$Expected = @('codemode.exe', 'codemode-worker.exe')

if ([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole('Administrators')) {
    throw 'run this observer from the non-elevated session (plan §4 B-04)'
}
foreach ($f in @($Codemode, $Manifest, $ControlScript)) { if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "missing input: $f" } }
New-Item -ItemType Directory -Force -Path $Proofs | Out-Null
$Stamp = Get-Date -Format 'yyyyMMddTHHmmss'
$Log = Join-Path $Proofs "observer-$Stamp.jsonl"
$Control = Join-Path $Proofs "control-$Stamp.jsonl"

# 검토 대상 고정 C# 조각. 조회(소켓 표·스냅숏)와 자기 Job 관리 외의 기능이 없다.
$Source = @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Net;
using System.Runtime.InteropServices;
using System.Text;

public sealed class N08Proc { public uint Pid; public uint Ppid; public string Name; }
public sealed class N08Msg { public uint Msg; public uint Pid; public bool HasPpid; public uint Ppid; public long Ct; public string Name; public long SeenFt; public int OpenError;
    public void Unread() { Ct = 0; HasPpid = false; Name = null; } }
public sealed class N08Sock { public uint Pid; public string Proto; public string Local; public string Remote; public uint State; }

// 읽기 전용 조회(소켓 표, 프로세스·모듈 스냅숏)와 관측기 자기 Job 관리만 한다. 임의 프로세스 종료·네트워크 접속 없음.
public static class N08 {
    [StructLayout(LayoutKind.Sequential)] struct ACCT { public long A, B, C, D; public uint PageFaults, TotalProcesses, ActiveProcesses, TotalTerminated; }
    [StructLayout(LayoutKind.Sequential)] struct BASICLIMIT { public long PerProcess, PerJob; public uint LimitFlags; public UIntPtr MinWS, MaxWS; public uint ActiveLimit; public UIntPtr Affinity; public uint Priority, Scheduling; }
    [StructLayout(LayoutKind.Sequential)] struct IOC { public ulong A, B, C, D, E, F; }
    [StructLayout(LayoutKind.Sequential)] struct EXT { public BASICLIMIT Basic; public IOC Io; public UIntPtr ProcMem, JobMem, PeakProc, PeakJob; }
    [StructLayout(LayoutKind.Sequential)] struct PORT { public IntPtr Key; public IntPtr Port; }
    [StructLayout(LayoutKind.Sequential)] struct SA { public int Length; public IntPtr Desc; public bool Inherit; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct SI {
        public int cb; public IntPtr Reserved, Desktop, Title; public int X, Y, XSize, YSize, XChars, YChars, Fill, Flags;
        public short Show, Reserved2Len; public IntPtr Reserved2, StdIn, StdOut, StdErr; }
    [StructLayout(LayoutKind.Sequential)] struct SIEX { public SI Si; public IntPtr Attr; }
    [StructLayout(LayoutKind.Sequential)] struct PI { public IntPtr Process, Thread; public uint Pid, Tid; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct PE32 {
        public uint Size, Usage, Pid; public UIntPtr Heap; public uint ModuleId, Threads, Ppid; public int PriClass; public uint Flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string Exe; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct ME32 {
        public uint Size, ModuleId, Pid, GlobalUsage, ProcUsage; public IntPtr Base; public uint ModSize; public IntPtr Module;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Name;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string Path; }

    [StructLayout(LayoutKind.Sequential)] struct PBI { public IntPtr ExitStatus, Peb, Affinity, Priority, Pid, Ppid; }

    [DllImport("kernel32.dll", SetLastError = true)] static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool result);
    [DllImport("ntdll.dll")] static extern int NtQueryInformationProcess(IntPtr h, int cls, out PBI info, int len, IntPtr ret);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern IntPtr CreateJobObjectW(IntPtr sa, string name);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetInformationJobObject(IntPtr job, int cls, IntPtr info, int len);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool QueryInformationJobObject(IntPtr job, int cls, out ACCT info, int len, IntPtr ret);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr proc);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool TerminateJobObject(IntPtr job, uint code);
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr CreateIoCompletionPort(IntPtr file, IntPtr port, UIntPtr key, uint threads);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetQueuedCompletionStatus(IntPtr port, out uint bytes, out UIntPtr key, out IntPtr ov, uint ms);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern IntPtr CreateFileW(string name, uint access, uint share, ref SA sa, uint disp, uint flags, IntPtr tmpl);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref SIEX si, out PI pi);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref IntPtr size);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attr, IntPtr value, IntPtr size, IntPtr prev, IntPtr ret);
    [DllImport("kernel32.dll")] static extern void DeleteProcThreadAttributeList(IntPtr list);
    [DllImport("kernel32.dll", SetLastError = true)] static extern uint ResumeThread(IntPtr thread);
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetProcessTimes(IntPtr h, out long created, out long exited, out long kernel, out long user);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool QueryFullProcessImageNameW(IntPtr h, uint flags, StringBuilder buf, ref uint size);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool TerminateProcess(IntPtr proc, uint code);
    [DllImport("kernel32.dll", SetLastError = true)] static extern uint WaitForSingleObject(IntPtr h, uint ms);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetExitCodeProcess(IntPtr h, out uint code);
    [DllImport("kernel32.dll", SetLastError = true)] public static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint pid);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool Process32FirstW(IntPtr snap, ref PE32 e);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool Process32NextW(IntPtr snap, ref PE32 e);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool Module32FirstW(IntPtr snap, ref ME32 e);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool Module32NextW(IntPtr snap, ref ME32 e);
    [DllImport("iphlpapi.dll")] static extern uint GetExtendedTcpTable(IntPtr table, ref int size, bool sort, int af, int cls, uint reserved);
    [DllImport("iphlpapi.dll")] static extern uint GetExtendedUdpTable(IntPtr table, ref int size, bool sort, int af, int cls, uint reserved);

    static readonly IntPtr Invalid = new IntPtr(-1);
    public static IntPtr Port;
    public static IntPtr Job;
    // Creation times recorded by PID: the observer itself (parent of the command roots) and each accepted new process.
    static readonly System.Collections.Concurrent.ConcurrentDictionary<uint, long> Born = new System.Collections.Concurrent.ConcurrentDictionary<uint, long>();
    public static IntPtr LastProcess;
    public static int LastModuleError;

    static void Set(IntPtr job, int cls, object s) {
        int n = Marshal.SizeOf(s.GetType());
        IntPtr p = Marshal.AllocHGlobal(n);
        try {
            Marshal.StructureToPtr(s, p, false);
            if (!SetInformationJobObject(job, cls, p, n)) throw new Win32Exception();
        } finally { Marshal.FreeHGlobal(p); }
    }

    // kill-on-close Job과 완료 포트. 중첩을 막는 제한(breakaway 금지 등)은 두지 않는다.
    public static IntPtr CreateJob() {
        if (!Environment.Is64BitProcess) throw new InvalidOperationException("64-bit pwsh required");
        IntPtr job = CreateJobObjectW(IntPtr.Zero, null);
        if (job == IntPtr.Zero) throw new Win32Exception();
        Job = job;
        Born[(uint)Environment.ProcessId] = CreationTime((uint)Environment.ProcessId);
        EXT e = new EXT();
        e.Basic.LimitFlags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        Set(job, 9, e);
        Port = CreateIoCompletionPort(Invalid, IntPtr.Zero, UIntPtr.Zero, 1);
        if (Port == IntPtr.Zero) throw new Win32Exception();
        System.Threading.Thread t = new System.Threading.Thread(Pump);
        t.IsBackground = true; t.Start(Port);
        PORT p = new PORT(); p.Key = job; p.Port = Port;
        Set(job, 7, p);
        return job;
    }

    static readonly System.Collections.Concurrent.ConcurrentQueue<N08Msg> Queue = new System.Collections.Concurrent.ConcurrentQueue<N08Msg>();

    // 완료 포트를 전용 스레드가 즉시 읽는다. 관측 루프가 느려도 새 프로세스의 부모·생성 시각·이미지 이름을 도착 직후에 얻는다.
    // 6 NEW_PROCESS, 7 EXIT_PROCESS, 8 ABNORMAL_EXIT_PROCESS. 포트를 닫으면 스레드가 끝난다.
    static void Pump(object state) {
        IntPtr port = (IntPtr)state;
        while (true) {
            uint msg; UIntPtr key; IntPtr ov;
            if (!GetQueuedCompletionStatus(port, out msg, out key, out ov, 0xFFFFFFFF)) break;
            N08Msg m = new N08Msg(); m.Msg = msg; m.Pid = (uint)ov.ToInt64();
            if (msg == 6) {
                m.SeenFt = DateTime.UtcNow.ToFileTimeUtc(); Describe(m);
                long old; if (m.Ct != 0) Born[m.Pid] = m.Ct; else Born.TryRemove(m.Pid, out old);
            }
            Queue.Enqueue(m);
        }
    }

    // 쌓인 메시지를 도착 순서대로 모두 꺼낸다.
    public static N08Msg[] Drain() {
        List<N08Msg> l = new List<N08Msg>();
        N08Msg m;
        while (Queue.TryDequeue(out m)) l.Add(m);
        return l.ToArray();
    }

    public static uint[] Accounting(IntPtr job) {
        ACCT a;
        if (!QueryInformationJobObject(job, 1, out a, Marshal.SizeOf(typeof(ACCT)), IntPtr.Zero)) throw new Win32Exception();
        return new uint[] { a.TotalProcesses, a.ActiveProcesses };
    }

    public static void KillJob(IntPtr job) { TerminateJobObject(job, 1); }

    // 정지 상태로 만들고 Job에 넣은 뒤 재개하므로 첫 명령어 전부터 자손이 Job 안에 든다. 출력은 outFile로만 보낸다.
    public static uint Start(IntPtr job, string cmdline, string cwd, string outFile, bool noWindow) {
        SA sa = new SA(); sa.Length = Marshal.SizeOf(typeof(SA)); sa.Inherit = true;
        IntPtr hin = CreateFileW("NUL", 0x80000000, 3, ref sa, 3, 0, IntPtr.Zero);
        if (hin == Invalid) throw new Win32Exception();
        IntPtr hout = CreateFileW(outFile, 0x40000000, 1, ref sa, 2, 0x80, IntPtr.Zero);
        if (hout == Invalid) { CloseHandle(hin); throw new Win32Exception(); }
        IntPtr list = IntPtr.Zero, hl = IntPtr.Zero; bool listInit = false;
        try {
            // 상속은 PROC_THREAD_ATTRIBUTE_HANDLE_LIST로 hin/hout 둘만 허용한다(관측기 pwsh의 다른 상속 가능 핸들은 새지 않는다).
            IntPtr sz = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref sz);
            list = Marshal.AllocHGlobal(sz);
            if (!InitializeProcThreadAttributeList(list, 1, 0, ref sz)) throw new Win32Exception();
            listInit = true;
            hl = Marshal.AllocHGlobal(2 * IntPtr.Size);
            Marshal.WriteIntPtr(hl, 0, hin); Marshal.WriteIntPtr(hl, IntPtr.Size, hout);
            if (!UpdateProcThreadAttribute(list, 0, new IntPtr(0x00020002), hl, new IntPtr(2 * IntPtr.Size), IntPtr.Zero, IntPtr.Zero)) throw new Win32Exception();
            SIEX si = new SIEX(); si.Si.cb = Marshal.SizeOf(typeof(SIEX)); si.Si.Flags = 0x100; si.Si.StdIn = hin; si.Si.StdOut = hout; si.Si.StdErr = hout; si.Attr = list;
            PI pi;
            // 제품 명령: DETACHED_PROCESS(0x8) | CREATE_SUSPENDED(0x4) | EXTENDED_STARTUPINFO_PRESENT(0x80000). CREATE_NO_WINDOW는 콘솔 이미지에
            // conhost.exe 자식을 만들어 제품 귀속 오탐과 Job TotalProcesses 증가를 일으키므로 제품에는 쓰지 않는다.
            // 대조군(pwsh)만 noWindow=true(CREATE_NO_WINDOW): 콘솔이 없는 DETACHED pwsh는 스크립트를 실행하지 않고 종료 코드 0으로 끝난다(실측).
            // 그 conhost.exe는 대조군 pwsh의 자식으로 대조군 계보에 든다. 표준 핸들은 STARTF_USESTDHANDLES로 직접 넘긴다.
            if (!CreateProcessW(null, new StringBuilder(cmdline), IntPtr.Zero, IntPtr.Zero, true, (noWindow ? 0x08000000u : 0x8u) | 0x4 | 0x00080000, IntPtr.Zero, cwd, ref si, out pi)) throw new Win32Exception();
            if (!AssignProcessToJobObject(job, pi.Process)) {
                int err = Marshal.GetLastWin32Error();
                TerminateProcess(pi.Process, 1); CloseHandle(pi.Thread); CloseHandle(pi.Process);
                throw new Win32Exception(err);
            }
            ResumeThread(pi.Thread);
            CloseHandle(pi.Thread);
            LastProcess = pi.Process;
            return pi.Pid;
        } finally {
            if (listInit) DeleteProcThreadAttributeList(list);
            if (list != IntPtr.Zero) Marshal.FreeHGlobal(list);
            if (hl != IntPtr.Zero) Marshal.FreeHGlobal(hl);
            CloseHandle(hin); CloseHandle(hout);
        }
    }

    // 실행 중이면 -1, 끝났으면 종료 코드.
    public static long ExitCode(IntPtr proc) {
        if (WaitForSingleObject(proc, 0) != 0) return -1;
        uint c; if (!GetExitCodeProcess(proc, out c)) throw new Win32Exception();
        return c;
    }

    // known에 든 PID이거나 부모가 known인 프로세스만 돌려준다.
    public static N08Proc[] Procs(uint[] known) {
        HashSet<uint> k = new HashSet<uint>(known);
        List<N08Proc> l = new List<N08Proc>();
        IntPtr snap = CreateToolhelp32Snapshot(0x2, 0);
        if (snap == Invalid) throw new Win32Exception();
        try {
            PE32 e = new PE32(); e.Size = (uint)Marshal.SizeOf(typeof(PE32));
            for (bool ok = Process32FirstW(snap, ref e); ok; ok = Process32NextW(snap, ref e))
                if (k.Contains(e.Pid) || k.Contains(e.Ppid)) { N08Proc p = new N08Proc(); p.Pid = e.Pid; p.Ppid = e.Ppid; p.Name = e.Exe; l.Add(p); }
        } finally { CloseHandle(snap); }
        return l.ToArray();
    }

    // 생성 시각(FILETIME). PROCESS_QUERY_LIMITED_INFORMATION으로 못 열면 0이다.
    public static long CreationTime(uint pid) {
        IntPtr h = OpenProcess(0x1000, false, pid);
        if (h == IntPtr.Zero) return 0;
        try { long c, e, k, u; return GetProcessTimes(h, out c, out e, out k, out u) ? c : 0; } finally { CloseHandle(h); }
    }

    // 열 수 없는 이유(Win32 오류). 열리면 0. 87(ERROR_INVALID_PARAMETER)은 그 PID의 프로세스가 이미 없다는 뜻이다.
    public static int OpenError(uint pid) {
        IntPtr h = OpenProcess(0x1000, false, pid);
        if (h == IntPtr.Zero) return Marshal.GetLastWin32Error();
        CloseHandle(h); return 0;
    }

    static string NameOf(IntPtr h) {
        // Flag 1 (native path) is the fallback for a process that has already exited.
        for (uint flags = 0; flags <= 1; flags++) {
            StringBuilder sb = new StringBuilder(1024); uint n = 1024;
            if (QueryFullProcessImageNameW(h, flags, sb, ref n)) return System.IO.Path.GetFileName(sb.ToString());
        }
        return null;
    }

    // One open per notification: creation time, parent and image name all come from this handle. The PID may have been
    // reused before the open, so they are kept only for a process of this Job whose recorded parent is strictly older;
    // otherwise, or when the times, the membership or the parent cannot be read, all three stay unset. When only the
    // image name cannot be read, creation time and parent stay.
    public static void Describe(N08Msg m) {
        IntPtr h = OpenProcess(0x1000, false, m.Pid);
        if (h == IntPtr.Zero) { m.OpenError = Marshal.GetLastWin32Error(); return; }
        try {
            long ct, e, k, u, born; PBI b; bool member;
            bool timed = GetProcessTimes(h, out ct, out e, out k, out u);
            bool asked = IsProcessInJob(h, Job, out member);
            bool based = NtQueryInformationProcess(h, 0, out b, Marshal.SizeOf(typeof(PBI)), IntPtr.Zero) == 0;
            string name = NameOf(h);
            uint parent = based ? (uint)b.Ppid.ToInt64() : 0;
            if (timed && asked && member && based && Born.TryGetValue(parent, out born) && born > 0 && born < ct) { m.Ct = ct; m.HasPpid = true; m.Ppid = parent; m.Name = name; }
        } finally { CloseHandle(h); }
    }

    // 방금 Start한 명령 루트(LastProcess 핸들)의 이미지 이름. 루트가 이미 끝났어도 핸들이 있어 읽을 수 있다.
    public static string LastImageName() { return NameOf(LastProcess); }

    // 로드 모듈 파일 이름(경로 제외). 열지 못하면 null이고 LastModuleError에 오류 코드를 둔다.
    public static string[] Modules(uint pid) {
        IntPtr snap = CreateToolhelp32Snapshot(0x18, pid);
        if (snap == Invalid) { LastModuleError = Marshal.GetLastWin32Error(); return null; }
        try {
            List<string> l = new List<string>();
            ME32 e = new ME32(); e.Size = (uint)Marshal.SizeOf(typeof(ME32));
            for (bool ok = Module32FirstW(snap, ref e); ok; ok = Module32NextW(snap, ref e)) l.Add(e.Name);
            return l.ToArray();
        } finally { CloseHandle(snap); }
    }

    static string V4(int a) { return new IPAddress((uint)a).ToString(); }
    static string V6(IntPtr p, int off) { byte[] b = new byte[16]; Marshal.Copy(new IntPtr(p.ToInt64() + off), b, 0, 16); return new IPAddress(b).ToString(); }
    static uint Port16(int v) { return (uint)(((v & 0xFF) << 8) | ((v >> 8) & 0xFF)); }

    static IntPtr Table(bool tcp, int af) {
        int size = 0; IntPtr buf = IntPtr.Zero;
        for (int i = 0; i < 8; i++) {
            uint r = tcp ? GetExtendedTcpTable(buf, ref size, false, af, 5, 0) : GetExtendedUdpTable(buf, ref size, false, af, 1, 0);
            if (r == 0) return buf;
            if (buf != IntPtr.Zero) Marshal.FreeHGlobal(buf);
            if (r != 122) throw new Win32Exception((int)r);
            size += 4096; buf = Marshal.AllocHGlobal(size);
        }
        throw new InvalidOperationException("socket table kept growing");
    }

    // 소유 PID가 owned에 든 TCP/UDP endpoint(IPv4·IPv6).
    public static N08Sock[] Socks(uint[] owned) {
        HashSet<uint> o = new HashSet<uint>(owned);
        List<N08Sock> l = new List<N08Sock>();
        foreach (int af in new int[] { 2, 23 }) {
            foreach (bool tcp in new bool[] { true, false }) {
                IntPtr t = Table(tcp, af);
                try {
                    int n = Marshal.ReadInt32(t); int rowSize = tcp ? (af == 2 ? 24 : 56) : (af == 2 ? 12 : 28);
                    for (int i = 0; i < n; i++) {
                        IntPtr r = new IntPtr(t.ToInt64() + 4 + (long)i * rowSize);
                        N08Sock s = new N08Sock(); s.Proto = tcp ? "tcp" : "udp";
                        if (tcp && af == 2) {
                            s.State = (uint)Marshal.ReadInt32(r, 0); s.Local = V4(Marshal.ReadInt32(r, 4)) + ":" + Port16(Marshal.ReadInt32(r, 8));
                            s.Remote = V4(Marshal.ReadInt32(r, 12)) + ":" + Port16(Marshal.ReadInt32(r, 16)); s.Pid = (uint)Marshal.ReadInt32(r, 20);
                        } else if (tcp) {
                            s.Local = V6(r, 0) + ":" + Port16(Marshal.ReadInt32(r, 20)); s.Remote = V6(r, 24) + ":" + Port16(Marshal.ReadInt32(r, 44));
                            s.State = (uint)Marshal.ReadInt32(r, 48); s.Pid = (uint)Marshal.ReadInt32(r, 52);
                        } else if (af == 2) {
                            s.Local = V4(Marshal.ReadInt32(r, 0)) + ":" + Port16(Marshal.ReadInt32(r, 4)); s.Pid = (uint)Marshal.ReadInt32(r, 8);
                        } else {
                            s.Local = V6(r, 0) + ":" + Port16(Marshal.ReadInt32(r, 20)); s.Pid = (uint)Marshal.ReadInt32(r, 24);
                        }
                        if (o.Contains(s.Pid)) l.Add(s);
                    }
                } finally { Marshal.FreeHGlobal(t); }
            }
        }
        return l.ToArray();
    }
}
'@
Add-Type -TypeDefinition $Source -Language CSharp

$Writer = [IO.StreamWriter]::new($Log, $true, [Text.UTF8Encoding]::new($false))
$Writer.AutoFlush = $true
function Write-Event($kind, $data) {
    $data['kind'] = $kind
    $data['t'] = [DateTime]::UtcNow.ToString('o')
    $Writer.WriteLine(($data | ConvertTo-Json -Compress -Depth 4))
}

# 고정 명령 목록(plan §3 C-09·C-08, §4 n08-control). role은 귀속, procs는 기대 제품 프로세스 수(smoke·crash는 Host+launcher+Worker 3, cancel-timeout은 fixture 3개를 각각 새 Worker로 돌려 Host+3x(launcher+Worker) 7, doctor는 Host 1), exit는 판정할 종료 코드다.
$cmds = @(
    @{ name = 'smoke'; role = 'product'; procs = 3; exit = $null; exe = $Codemode; args = ('conformance --case smoke --manifest "{0}"' -f $Manifest) }
    @{ name = 'cancel-timeout'; role = 'product'; procs = 7; exit = $null; exe = $Codemode; args = ('conformance --case cancel-timeout --manifest "{0}"' -f $Manifest) }
    @{ name = 'crash'; role = 'product'; procs = 3; exit = $null; exe = $Codemode; args = ('conformance --case crash --manifest "{0}"' -f $Manifest) }
    # In an install layout doctor is Ready and exits 0 (C-08); the earlier 3 came from the pre-D-17 build-output path, which is not an install layout.
    @{ name = 'doctor'; role = 'product'; procs = 1; exit = 0; exe = $Codemode; args = 'doctor --json' }
    @{ name = 'control'; role = 'control'; procs = $null; exit = $null; exe = [Environment]::ProcessPath; args = ('-NoProfile -NonInteractive -File "{0}" -ControlFile "{1}"' -f $ControlScript, $Control) }
)

$proc = @{}       # pid -> 현재 항목(role product|control|unknown, ct 생성 시각, cmd 명령 번호, notified, polled ...)
$all = [Collections.Generic.List[object]]::new()   # 재사용·퇴역된 항목까지 모두
$cmdEnded = @{}   # 명령 번호 -> 루트 종료(또는 강제 종료) 기록됨
$cmdNew = @{}     # 명령 번호 -> 제품 새 프로세스 알림 수
$seenSock = @{}   # 'pid|ct|proto|local' -> true
$served = @{}     # 'pid|ct' of the notifications read so far
$productSockets = 0
$unexpected = 0
$newCount = 0
$exitCount = 0
$gaps = 0
$loops = 0
$maxLoopMs = 0.0
$lastProduct = $null
$blocked = [Collections.Generic.List[string]]::new()
$results = [Collections.Generic.List[object]]::new()
$ci = 0
$cur = $null        # 실행 중 명령 상태
$aborted = $false
$postStart = $null
$job = [IntPtr]::Zero
$total = $null
$active = $null

# 새 항목. 부모 항목의 역할·명령을 이어받고, 계보를 모르면 unknown이다(명령 역할로 짐작하지 않는다).
function New-Entry($id, $ppid, $ct, $role, $cmd, $root) {
    $e = @{ pid = $id; ct = $ct; ppid = $ppid; role = $role; cmd = $cmd; root = $root; name = $null; named = $false; exited = $false; gone = $false; notified = $false; polled = $false; modTry = 0 }
    $proc[$id] = $e
    $all.Add($e)
    return $e
}
# 이미지 이름을 처음 알았을 때 한 번만 판정한다. 제품 계보의 이름이 codemode.exe·codemode-worker.exe면 기대한 프로세스이고, 다르면 예상 밖이다.
function Set-Name($e, $name) {
    if ($e.named) { return $false }
    $e.named = $true; $e.name = $name; $e.exited = $false
    $odd = ($e.role -eq 'product') -and ($Expected -notcontains $name)
    if ($odd) { $script:unexpected++ }
    return $odd
}
function Add-Unreadable($site, $id) {
    Write-Event 'ct_unreadable' @{ site = $site; pid = $id }
    if (-not $blocked.Contains('creation time unreadable')) { $blocked.Add('creation time unreadable') }
}
function Add-Child($id, $ppid, $ct) {
    $par = $null
    if ($null -ne $ppid -and $proc.ContainsKey($ppid)) {
        $cand = $proc[$ppid]
        # 부모는 자식보다 먼저 만들어졌어야 한다(PID 재사용한 낡은 부모 배제).
        # 생성 시각을 읽지 못하면(0) 일치로 받아들이지 않고 BLOCKED로 둔다.
        if ($cand.ct -eq 0 -or $ct -eq 0) { Add-Unreadable 'parent' $id }
        elseif ($cand.ct -le $ct) { $par = $cand }
    }
    if (-not $par) { return (New-Entry $id $ppid $ct 'unknown' -1 $false) }
    $e = New-Entry $id $ppid $ct $par.role $par.cmd $false
    if ($par.role -ne 'unknown' -and $cmdEnded.ContainsKey($par.cmd)) {
        # 명령 루트가 끝난 뒤(종료 후 관측 구간 포함) 생긴 프로세스.
        Write-Event 'late_process' @{ pid = $id; role = $par.role; cmd = $par.cmd }
        if ($par.role -eq 'product') { $script:unexpected++ } else { $blocked.Add("late process after command root ended: pid $id") }
    }
    return $e
}

# Job 완료 포트 알림(6 새 프로세스, 7·8 종료). 전달 보장이 없어 끝에서 TotalProcesses와 대조한다.
function Read-Port($messages = [N08]::Drain()) {
    # One process identity (PID with creation time) serves one notification only: a late read of a reused PID describes
    # the newer process, whose own notification then reads the same identity.
    $batch = @{}
    foreach ($m in @($messages)) {
        if ($m.Msg -ne 6 -or -not $m.Ct) { continue }
        $k = "$($m.Pid)|$($m.Ct)"
        if ($batch.ContainsKey($k)) { $batch[$k].Unread(); $m.Unread() }
        elseif ($served.ContainsKey($k)) { $blocked.Add("process identity read twice after the first was judged: pid $($m.Pid)"); $m.Unread() }
        else { $batch[$k] = $m; $served[$k] = $true }
    }
    foreach ($m in @($messages)) {
        $id = [int]$m.Pid
        if ($m.Msg -eq 6) {
            $script:newCount++
            $ct = [long]$m.Ct   # 부모·시각·이름은 C# 스레드가 알림 도착 직후에 읽은 값이다.
            $e = $null
            if ($proc.ContainsKey($id)) {
                $x = $proc[$id]
                if ($x.ct -eq 0 -or $ct -eq 0) { Add-Unreadable 'notify' $id; [void]$proc.Remove($id) }
                elseif ((-not $x.notified) -and $x.ct -eq $ct) { $e = $x }
                else { [void]$proc.Remove($id) }   # 이미 알림을 받은 PID의 새 알림 = 재사용
            }
            if (-not $e) {
                $pp = if ($m.HasPpid) { [int]$m.Ppid } else { $null }
                $e = Add-Child $id $pp $ct
            }
            $e.notified = $true
            # The image name read at notification time from that handle. Without one the entry is marked 'exited before
            # naming' until a round names it.
            $odd = $false
            if (-not $e.named) {
                if ($m.Name) { $odd = Set-Name $e $m.Name } else { $e.exited = $true }
            }
            if ($e.role -eq 'product' -and $e.cmd -ge 0) { $cmdNew[$e.cmd] = 1 + [int]$cmdNew[$e.cmd] }
            # How long after creation the notification thread handled it, and why it could not open it; null when unread.
            $seenMs = if ($m.SeenFt -and $m.Ct) { [math]::Round(($m.SeenFt - $m.Ct) / 1e4, 1) } else { $null }
            $openError = if ($m.OpenError) { $m.OpenError } else { $null }
            Write-Event 'job_new' @{ pid = $id; ppid = $e.ppid; ct = $e.ct; role = $e.role; cmd = $e.cmd; name = $e.name; exited_before_naming = $e.exited; unexpected = $odd; seen_ms = $seenMs; open_error = $openError }
        } elseif ($m.Msg -eq 7 -or $m.Msg -eq 8) {
            $script:exitCount++
            # 생성 시각을 못 얻은 PID는 종료 알림에서 퇴역시켜 재사용과 섞이지 않게 한다.
            if ($proc.ContainsKey($id) -and $proc[$id].ct -eq 0) { [void]$proc.Remove($id) }
            elseif ($proc.ContainsKey($id)) { $proc[$id].gone = $true }   # Job이 종료를 알린 PID는 스냅숏에서 재사용 PID와 섞지 않는다.
            Write-Event 'job_exit' @{ pid = $id; abnormal = ($m.Msg -eq 8) }
        }
    }
}
function Test-Sock($id, $port) {
    foreach ($e in $all) { if ($e.pid -eq $id -and $seenSock.ContainsKey(("{0}|{1}|udp|127.0.0.1:{2}" -f $id, $e.ct, $port))) { return $true } }
    return $false
}

# Steps 2 to 4 of a round: process snapshot, modules and sockets. Dot-sourced, so it runs in the script scope and
# warm-up can run the same code before the stopwatch starts.
$Scan = {
    # 2) 프로세스 스냅숏: Job 알림으로 이미 아는 PID만 이름 확인·모듈 조회에 쓴다. 알림 없이 부모 PID만으로 새 항목을 만들지 않는다
    #    (Job 밖 프로세스는 이 트리의 자식일 수 없고, 낡은 부모 PID 재사용으로 무관한 프로세스가 붙는 것을 막는다). 먼저 생성 시각이 다른 낡은 항목을 퇴역시킨다.
    $listed = @([N08]::Procs([uint32[]]@($proc.Keys | ForEach-Object { [uint32]$_ })))
    $cts = @{}; $skipIds = @{}
    foreach ($p in $listed) {
        $id = [int]$p.Pid; $ct = [N08]::CreationTime($p.Pid); $cts[$id] = $ct
        if ($proc.ContainsKey($id) -and -not $proc[$id].gone) {
            $x = $proc[$id]
            # 종료 알림을 비우기 전에 PID가 재사용되면 새 프로세스의 생성 시각을 못 읽을 수 있다. 알림 때 확인한 이름이나 부모가 다르면 다른 프로세스로 보고 이번 바퀴만 건너뛴다.
            if ($x.ct -ne 0 -and $ct -eq 0 -and (($x.named -and $x.name -ne $p.Name) -or ($null -ne $x.ppid -and $x.ppid -ne [int]$p.Ppid))) { $skipIds[$id] = $true; Write-Event 'reuse_skip' @{ pid = $id } }
            elseif ($x.ct -ne 0 -and $ct -eq 0 -and ($oe = [N08]::OpenError([uint32]$id)) -eq 87) { $skipIds[$id] = $true; Write-Event 'gone_skip' @{ pid = $id } }   # 스냅숏 뒤 끝난 프로세스: 종료 알림이 뒤따른다.
            elseif ($x.ct -eq 0 -or $ct -eq 0) { Add-Unreadable 'snapshot' $id; [void]$proc.Remove($id) }
            elseif ($x.ct -ne $ct) { [void]$proc.Remove($id) }
        }
    }
    foreach ($p in $listed) {
        $id = [int]$p.Pid
        if (-not $proc.ContainsKey($id) -or $proc[$id].gone -or $skipIds.ContainsKey($id)) { continue }
        $e = $proc[$id]
        if (-not $e.polled) {
            $e.polled = $true
            if ($null -eq $e.ppid) { $e.ppid = [int]$p.Ppid }
            $odd = Set-Name $e $p.Name
            if ($e.named -and -not $odd) { $odd = ($e.role -eq 'product') -and ($Expected -notcontains $e.name) }
            Write-Event 'process' @{ pid = $id; ppid = [int]$p.Ppid; name = $p.Name; role = $e.role; cmd = $e.cmd; unexpected = $odd }
        }
        if ($e.role -eq 'product') {
            $lastProduct = [DateTime]::UtcNow
            # 3) 제품 프로세스의 로드 모듈 이름(열 수 있을 때만, 최대 5회 시도).
            if ($e.modTry -lt 5) {
                $mods = [N08]::Modules([uint32]$id)
                if ($mods) { $e.modTry = 99; Write-Event 'modules' @{ pid = $id; names = @($mods) } }
                else { $e.modTry++; if ($e.modTry -eq 5) { Write-Event 'modules_unavailable' @{ pid = $id; error = [N08]::LastModuleError } } }
            }
        }
    }

    # 4) socket: 소유 PID가 트리에 속한 endpoint를 처음 볼 때 한 번 적는다(PID + 생성 시각으로 귀속).
    if ($proc.Count -gt 0) {
        foreach ($s in @([N08]::Socks([uint32[]]@($proc.Keys | ForEach-Object { [uint32]$_ })))) {
            $id = [int]$s.Pid
            if (-not $proc.ContainsKey($id) -or $proc[$id].gone -or $skipIds.ContainsKey($id)) { continue }
            $e = $proc[$id]
            $k = "$id|$($e.ct)|$($s.Proto)|$($s.Local)"
            if ($seenSock.ContainsKey($k)) { continue }
            $seenSock[$k] = $true
            if ($e.role -eq 'product') { $productSockets++ }
            $ev = @{ pid = $id; proto = $s.Proto; local = $s.Local; role = $e.role }
            if ($s.Proto -eq 'tcp') { $ev['remote'] = $s.Remote; $ev['state'] = [int]$s.State }
            Write-Event 'socket' $ev
        }
    }
}

# 예열: 어떤 바퀴에도 들지 않는다. 시작 경로는 Job 없이, 출력 NUL로, 없는 고정 이미지를 불러 파일 없음(2)을 확인한다.
$warm = [Diagnostics.Stopwatch]::StartNew()
$warmPid = [uint32]$PID
[void][N08]::Procs([uint32[]]@($warmPid)); [void][N08]::Socks([uint32[]]@($warmPid)); [void][N08]::Modules($warmPid)
[void][N08]::CreationTime($warmPid); [void][N08]::OpenError($warmPid); [N08]::Describe([N08Msg]@{ Pid = $warmPid })
# PowerShell binds each statement the first time it runs, which was most of the time of the first command round. Run the
# tracking code once on made-up notifications about the observer itself and one scan of it, with no log output, then
# empty what they filled. $blocked and $unexpected are not emptied: an entry there still shows in the summary.
$realWriter = $Writer; $Writer = [IO.TextWriter]::Null
$warmCt = [N08]::CreationTime($warmPid)
[void](New-Entry ([int]$PID) 0 $warmCt 'product' 0 $true)
Read-Port @(
    [N08Msg]@{ Msg = 6; Pid = $warmPid; Ct = $warmCt; Name = $Expected[0] }
    [N08Msg]@{ Msg = 6; Pid = 1; HasPpid = $true; Ppid = $warmPid; Ct = $warmCt; Name = $Expected[1] }
    [N08Msg]@{ Msg = 7; Pid = 1 })
. $Scan
$proc.Clear(); $all.Clear(); $cmdNew.Clear(); $seenSock.Clear(); $served.Clear()
$newCount = 0; $exitCount = 0; $productSockets = 0; $lastProduct = $null
$Writer = $realWriter
$warmImage = Join-Path $Proofs 'warmup-missing-image.exe'
$warmError = $null
if (Test-Path -LiteralPath $warmImage) { $warmError = 'present' }
else {
    try { [void][N08]::Start([IntPtr]::Zero, ('"{0}"' -f $warmImage), $Root, 'NUL', $false); $warmError = 'started' }
    catch [ComponentModel.Win32Exception] { $warmError = $_.Exception.NativeErrorCode }
    catch { $warmError = $_.Exception.GetType().Name }
}
if ($warmError -ne 2) { $blocked.Add("warm-up start path did not fail with file-not-found: $warmError") }
Write-Event 'warmup' @{ ms = [math]::Round($warm.Elapsed.TotalMilliseconds, 1); start_error = $warmError }

Write-Host "control file for n08-control.ps1: $Control"
Write-Event 'start' @{ control_file = $Control; interval_ms = $IntervalMs; cap_s = $CapSeconds; post_s = $PostSeconds; release = $Release; commands = @($cmds | ForEach-Object { $_.name }) }
$sw = [Diagnostics.Stopwatch]::StartNew()
$prevStart = $null
try {
    $job = [N08]::CreateJob()
    while ($true) {
        $t0 = $sw.Elapsed.TotalMilliseconds
        $interval = if ($null -ne $prevStart) { $t0 - $prevStart } else { 0.0 }
        $prevStart = $t0
        if ($interval -gt 2 * $IntervalMs) { $gaps++; Write-Event 'gap' @{ interval_ms = [math]::Round($interval, 1); period_ms = $IntervalMs } }

        # 1) 알림을 먼저 비운 뒤 명령 진행을 본다.
        Read-Port
        if ($cur) {
            $code = [N08]::ExitCode($cur.handle)
            if ($code -ge 0) {
                [Threading.Thread]::Sleep(20)   # 포트 스레드가 처리 중인 알림이 큐에 들어올 시간을 준다.
                Read-Port   # 루트 종료 전에 만든 자식의 알림은 이미 큐에 있으므로 종료 표시 전에 비운다.
                $cmdEnded[$cur.idx] = $true
                Write-Event 'command_exit' @{ name = $cur.name; pid = $cur.pid; exit_code = $code; ms = [math]::Round($sw.Elapsed.TotalMilliseconds - $cur.start, 0) }
                $results.Add(@{ idx = $cur.idx; name = $cur.name; exit_code = $code; start_ft = $cur.start_ft; end_ft = [DateTime]::UtcNow.ToFileTimeUtc() }); [void][N08]::CloseHandle($cur.handle); $cur = $null
            } elseif (($sw.Elapsed.TotalMilliseconds - $cur.start) -gt $cur.limit_ms) {
                [N08]::KillJob($job)
                Write-Event 'command_timeout' @{ name = $cur.name; pid = $cur.pid }
                $blocked.Add("command timeout: $($cur.name)"); $results.Add(@{ idx = $cur.idx; name = $cur.name; exit_code = 'timeout'; start_ft = $cur.start_ft; end_ft = [DateTime]::UtcNow.ToFileTimeUtc() })
                $cmdEnded[$cur.idx] = $true; [void][N08]::CloseHandle($cur.handle)
                $cur = $null; $aborted = $true
            }
        }
        if (-not $cur -and -not $aborted -and $ci -lt $cmds.Count -and $loops -ge $IdleLaps) {
            $c = $cmds[$ci]
            $left = ($CapSeconds - $PostSeconds) * 1000 - $sw.Elapsed.TotalMilliseconds
            if ($left -le 0) {
                $blocked.Add("cap reached before command: $($c.name)"); $aborted = $true
            } else {
                Read-Port   # 다음 명령을 시작하기 전에 남은 알림을 비운다.
                $out = Join-Path $Proofs ('cmd-{0}-{1}.out' -f $c.name, $Stamp)
                $cmdline = '"{0}" {1}' -f $c.exe, $c.args
                $startPid = [int][N08]::Start($job, $cmdline, $Root, $out, ($c.role -eq 'control'))
                $cur = @{ idx = $ci; start_ft = [DateTime]::UtcNow.ToFileTimeUtc(); name = $c.name; pid = $startPid; handle = [N08]::LastProcess; start = $sw.Elapsed.TotalMilliseconds; limit_ms = [math]::Min($CommandSeconds * 1000, $left) }
                if ($proc.ContainsKey($startPid)) { [void]$proc.Remove($startPid) }
                $rootEntry = New-Entry $startPid $PID ([N08]::CreationTime([uint32]$startPid)) $c.role $ci $true
                $rn = [N08]::LastImageName()   # 빨리 끝나는 루트도 이름을 잃지 않게 시작 직후 같은 핸들로 읽는다.
                if ($rn) { [void](Set-Name $rootEntry $rn) }   # $root는 $Root(저장소 경로)와 같은 변수다(대소문자 무시).
                Write-Event 'command_start' @{ name = $c.name; pid = $startPid; role = $c.role; cmd = $ci }
                $ci++
            }
        }
        if (-not $cur -and ($aborted -or $ci -ge $cmds.Count) -and $null -eq $postStart) {
            $postStart = $sw.Elapsed.TotalMilliseconds
            Write-Event 'post_window' @{ seconds = $PostSeconds }
        }
        Read-Port

        . $Scan
        $work = $sw.Elapsed.TotalMilliseconds - $t0
        $loops++
        if ($work -gt $maxLoopMs) { $maxLoopMs = $work }
        Write-Event 'loop' @{ n = $loops; ms = [math]::Round($work, 1) }
        if ($sw.Elapsed.TotalSeconds -ge $CapSeconds) { $blocked.Add('observer cap reached'); break }
        if ($null -ne $postStart -and ($sw.Elapsed.TotalMilliseconds - $postStart) -ge $PostSeconds * 1000) { break }
        # 남은 주기 동안 5 ms 단위로 알림을 비워, 짧은 프로세스의 부모를 살아 있을 때 찾는다.
        while (($sw.Elapsed.TotalMilliseconds - $t0) -lt $IntervalMs) { [Threading.Thread]::Sleep(5); Read-Port }
    }

    # 종료: 남은 알림을 비우고 Job 회계와 대조한다.
    Read-Port
    $acc = [N08]::Accounting($job)
    $total = [int]$acc[0]; $active = [int]$acc[1]
} finally {
    # 자기 Job과 포트, 남은 명령 핸들만 닫는다(Job은 kill-on-close라 남은 자식이 있으면 여기서 끝난다).
    if ($cur) { [void][N08]::CloseHandle($cur.handle) }
    if ($job -ne [IntPtr]::Zero) { [void][N08]::CloseHandle($job) }
    if ([N08]::Port -ne [IntPtr]::Zero) { [void][N08]::CloseHandle([N08]::Port) }
}
if ($null -eq $total) { $blocked.Add('job accounting unavailable') }
elseif ($total -ne $newCount) { $blocked.Add("job TotalProcesses $total != new-process notifications $newCount") }
if ($null -ne $active -and $active -gt 0) { $blocked.Add("job still had $active active processes at end") }
if ($gaps -gt 0) { $blocked.Add("observation gaps: $gaps") }
if (-not $lastProduct) { $blocked.Add('no product process observed') }

# 대조군 기록 읽기. 계보를 못 찾은 짧은 자식은 대조군이 직접 적은 자식 PID일 때만 control로 확정한다(그 밖은 BLOCKED).
$ctl = @(if (Test-Path -LiteralPath $Control) { Get-Content -LiteralPath $Control | ForEach-Object { $_ | ConvertFrom-Json } })
$shortUdp = @($ctl | Where-Object kind -eq 'udp-short')
$shortKids = @($ctl | Where-Object kind -eq 'child')
$longUdp = @($ctl | Where-Object kind -eq 'udp-long')
$kidCt = @{}; foreach ($k in $shortKids) { $kidCt[[int]$k.pid] = [long]$k.ct }
$ctlRun = @($results | Where-Object { $_.name -eq 'control' } | Select-Object -First 1)
foreach ($e in $all) {
    # PID와 생성 시각이 기록과 같고, 퇴역하지 않은 항목이며, 생성 시각이 대조군 실행 구간 안일 때만 control로 확정한다.
    if ($e.role -eq 'unknown' -and $e.notified -and $ctlRun.Count -gt 0 -and $kidCt.ContainsKey($e.pid) -and $e.ct -ne 0 -and $kidCt[$e.pid] -eq $e.ct -and
        $proc.ContainsKey($e.pid) -and [object]::ReferenceEquals($proc[$e.pid], $e) -and $e.ct -ge $ctlRun[0].start_ft -and $e.ct -le $ctlRun[0].end_ft) {
        $e.role = 'control'; Write-Event 'role_resolved' @{ pid = $e.pid; role = 'control'; via = 'control file child record' }
    }
}
$unknown = @($all | Where-Object { $_.role -eq 'unknown' }).Count
if ($unknown -gt 0) { $blocked.Add("processes with unknown ancestry: $unknown") }
$unnamed = @($all | Where-Object { $_.role -eq 'product' -and $_.notified -and -not $_.named }).Count
if ($unnamed -gt 0) { $blocked.Add("unnamed product process (exited before naming): $unnamed") }
foreach ($r in $results) {
    $c = $cmds[$r.idx]
    if ($r.exit_code -eq 'timeout') { continue }
    if ($null -ne $c.procs -and [int]$cmdNew[$r.idx] -ne $c.procs) {
        Write-Event 'product_process_count' @{ name = $c.name; got = [int]$cmdNew[$r.idx]; expected = $c.procs }
        # 초과는 예상 밖 프로세스(fail), 부족은 알림 유실이나 이른 거부일 수 있어 BLOCKED다.
        if ([int]$cmdNew[$r.idx] -gt $c.procs) { $unexpected++ } else { $blocked.Add("$($c.name) product notifications $([int]$cmdNew[$r.idx]) < expected $($c.procs)") }
    }
    if ($null -ne $c.exit -and $r.exit_code -ne $c.exit) { $blocked.Add("$($c.name) exit code $($r.exit_code), expected $($c.exit)") }
}

# 대조군 검출률. 짧은 자식은 Job 알림 또는 조회로 본 경우 검출이다.
$hitUdp = @($shortUdp | Where-Object { Test-Sock ([int]$_.pid) $_.port }).Count
$hitLong = @($longUdp | Where-Object { Test-Sock ([int]$_.pid) $_.port }).Count
$hitKidsJob = @($shortKids | Where-Object { $p = [int]$_.pid; @($all | Where-Object { $_.pid -eq $p -and $_.notified }).Count -gt 0 }).Count
$hitKidsPoll = @($shortKids | Where-Object { $p = [int]$_.pid; @($all | Where-Object { $_.pid -eq $p -and $_.polled }).Count -gt 0 }).Count
$hitKids = @($shortKids | Where-Object { $p = [int]$_.pid; @($all | Where-Object { $_.pid -eq $p -and ($_.notified -or $_.polled) }).Count -gt 0 }).Count
if ($shortUdp.Count -eq 0 -or $hitUdp * 10 -lt 9 * $shortUdp.Count) { $blocked.Add("short UDP control below 9/10: $hitUdp/$($shortUdp.Count)") }
if ($shortKids.Count -eq 0 -or $hitKids * 10 -lt 9 * $shortKids.Count) { $blocked.Add("short child control below 9/10: $hitKids/$($shortKids.Count)") }
if ($longUdp.Count -eq 0 -or $hitLong -lt $longUdp.Count) { $blocked.Add("long UDP control not detected: $hitLong/$($longUdp.Count)") }
$summary = @{
    product_seen = ($null -ne $lastProduct)
    product_sockets = $productSockets
    unexpected_product_processes = $unexpected
    control_long_udp = "$hitLong/$($longUdp.Count)"
    control_short_udp = "$hitUdp/$($shortUdp.Count)"
    control_short_children = "$hitKids/$($shortKids.Count)"
    control_short_children_via_job = "$hitKidsJob/$($shortKids.Count)"
    control_short_children_via_poll = "$hitKidsPoll/$($shortKids.Count)"
    gap_count = $gaps
    loops = $loops
    max_loop_ms = [math]::Round($maxLoopMs, 1)
    job_total_processes = $total
    job_new_process_notifications = $newCount
    job_exit_notifications = $exitCount
    notification_matches_total = ($null -ne $total -and $total -eq $newCount)
    commands = @($results)
    blocked_reasons = @($blocked)
    verdict_hint = if ($productSockets -gt 0 -or $unexpected -gt 0) { 'fail' } elseif ($blocked.Count -gt 0) { 'blocked: ' + ($blocked -join '; ') } else { 'review: all controls met the plan threshold (9/10)' }
}
Write-Event 'summary' $summary
$Writer.Dispose()
$summary | ConvertTo-Json -Compress -Depth 4
