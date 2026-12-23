#Requires -Version 7
<#
Measurement harness of docs/changes/perf-effect-proof (spec S2, S3, S7, S8). It prepares a disposable install
root, times run_code against direct calls without a Host, writes per-arm Host configurations, runs Codex and Claude
Code arms and samples memory. It never reads or writes the real install root and never changes the user's Host
configuration.

  Prepare: -Root <new dir> -Assets <dir with one release's published assets and SHA256SUMS> -Synth <synth exe>
  Gate:    -Root -Smoke PASS|FAIL      record the conformance smoke (C-09 form) run on the disposable copies
  Batch:   -Root -TreeConfirmed -Model <full id> -Effort <level>
                                        new batch after 'tether --list' showed no run left: core doctor again; records
                                        the Claude Code version, model and effort
  Latency: -Root [-BaseRoot <older root>] -Out <new dir> [-Seed <n>]
                                       spec S8.1, both releases in one run; run it under 'tether --timeout 3600'
  Concurrency: -Root <new root per -Parallel> -Out <new dir> -Parallel <1..16> [-Repeat 3]
                                       simultaneous run_code calls, one Gateway each, with CPU time and memory per phase from
                                       a Job; run it under 'tether --timeout 900'. -Parallel 1 -Repeat 10 is the footprint.
  SelfTest:                            checks the arithmetic, stop rule, reply matching, phases, arm files and run order; starts no process
  Config:  -Root -HostName claude|codex -Arm O|Native|G|H -Scale N -Out <dir>
  Codex:   -Root -Arm -Scale -Task T1..T6 -Position <n> -Out <run dir>
  Order:   -Root -Seed <n> -Out <new order.json> [-Pilot <dir of pilot run dirs>]
                                        the seeded blocks of the pilot, or with -Pilot of the main runs (S8.2, S8.3)
  Claude:  -Root -OrderFile <order.json> -Position <n> -Out <new run dir> -Pane <herdr pane id>
                                        the first run of an arm in a batch is its pre-run check (S3), without a prompt
  Contain: -Out <run dir> -- <command>  the S3 wrapper: runs the command in a Job named for the run
Latency and Concurrency exit 4 when they stopped at a CleanupFailed or a lock. Concurrency exits 5 when its sampler did
not complete, a process refused to be opened or no Worker was seen. Both write their results first.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)][ValidateSet('Prepare', 'Gate', 'Batch', 'Latency', 'Concurrency', 'SelfTest', 'Config', 'Codex', 'Order', 'Claude', 'Contain')][string]$Mode,
    [string]$Root, [string]$BaseRoot, [string]$Assets, [string]$Synth, [string]$Out, [string]$Pane,
    [string]$Model, [string]$Effort, [string]$OrderFile, [string]$Pilot,
    [Parameter(ValueFromRemainingArguments)][string[]]$Command,
    [ValidateSet('claude', 'codex')][string]$HostName,
    [ValidateSet('O', 'Native', 'G', 'H')][string]$Arm,
    [ValidateRange(1, 8)][int]$Scale = 8,
    [string]$Task, [int]$Position, [int]$Seed = 1,
    [ValidateRange(1, 16)][int]$Parallel,
    [ValidateRange(1, 10)][int]$Repeat = 3,
    [ValidateSet('PASS', 'FAIL')][string]$Smoke,
    [switch]$TreeConfirmed
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
if ($Root) { $Root = [System.IO.Path]::GetFullPath($Root) }
if ($BaseRoot) { $BaseRoot = [System.IO.Path]::GetFullPath($BaseRoot) }
if ($Out) { $Out = [System.IO.Path]::GetFullPath($Out) }
$taskFile = Join-Path $here 'tasks.json'
$spec = Get-Content -Raw $taskFile | ConvertFrom-Json
$images = 'codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe'
$deadline = 900
$maxRequests = 40
$iterations = 30
# Student t(0.975) at the 29 degrees of freedom of a complete cell.
$t95 = 2.045230
# The footprint's idle phases, before the first run and after the last (S8.1 names 10 s for the tail).
$idleSeconds = 10
# v0.4.0 gets the run limit of v0.3.1.
$runSeconds = 20
# At least the Host-visible worst case of a run_code call (53 s in v0.3.1, timeout_seconds + 87 s in v0.4.0; gateway 11.8).
$replyWaitMs = 110000
# A concurrency run holds its run_code for three calls of 5 s, below the 20 s execution limit.
$holdCalls = 3
$holdDelayMs = 5000

function Fail([string]$why, [int]$code = 2) { Write-Error "perf-effect: $why" -ErrorAction Continue; exit $code }
function Test-Under([string]$dir, [string[]]$parents) { [bool]($parents | Where-Object { "$dir\".StartsWith("$_\", [StringComparison]::OrdinalIgnoreCase) }) }
# Only disposable roots: nothing under the real install or the real state.
$real = (Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'local-codemode'), (Join-Path ([Environment]::GetFolderPath('UserProfile')) '.local-codemode')
if ($Command -and $Mode -ne 'Contain') { Fail "unknown arguments: $Command" }
foreach ($dir in $Root, $BaseRoot, $Out) { if ($dir -and (Test-Under $dir $real)) { Fail 'BLOCKED: a root or output under the real install or state' } }
function Servers { 1..$Scale | ForEach-Object { "s$_" } }
function Synth-Path { Join-Path $Root 'synth\codemode-synth-server.exe' }
function Gateway-Path { Join-Path $Root 'bin\codemode-gateway.exe' }
function Code-Mode { $Arm -in 'Native', 'H' }
function Via-Gateway { $Arm -in 'G', 'H' }
function Now { (Get-Date).ToUniversalTime().ToString('o') }
function Save($obj, [string]$path) { $obj | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8NoBOM $path }
function Load([string]$path) { Get-Content -Raw $path | ConvertFrom-Json }
function Hash([string]$path) { (Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant() }

function Core-Doctor {
    # S2: the core doctor of C-08 must exit 0, name this root as the state root and report Ready.
    $outFile = Join-Path $Root 'doctor.json'
    $start = @{ FilePath = (Join-Path $Root 'bin\codemode.exe'); ArgumentList = @('doctor', '--json'); NoNewWindow = $true; PassThru = $true; RedirectStandardOutput = $outFile }
    $p = Start-Process @start
    if (-not $p.WaitForExit(60000)) { $p.Kill($true); Fail 'core doctor exceeded 60 s' }
    $doctor = Load $outFile
    if ($p.ExitCode -ne 0 -or $doctor.verdict -ne 'Ready') { Fail "core doctor verdict $($doctor.verdict), exit $($p.ExitCode)" }
    if ("$($doctor.stateRoot)".TrimEnd('\') -ne (Resolve-Path $Root).Path.TrimEnd('\')) { Fail 'core doctor does not name this root as the state root' }
}

# CPU and memory accounting over one Windows Job; times are in units of 100 ns.
function Use-Accounting {
    if ('PerfEffect.Job' -as [type]) { return }
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace PerfEffect {
    public static class Job {
        [StructLayout(LayoutKind.Sequential)] struct Totals { public long User, Kernel, PeriodUser, PeriodKernel; public uint PageFaults, Total, Active, Terminated; }
        [StructLayout(LayoutKind.Sequential)] struct BasicLimit { public long ProcessTime, JobTime; public uint Flags; public UIntPtr MinWorkingSet, MaxWorkingSet; public uint ActiveLimit; public UIntPtr Affinity; public uint Priority, Scheduling; }
        [StructLayout(LayoutKind.Sequential)] struct IoCounters { public ulong ReadOps, WriteOps, OtherOps, ReadBytes, WriteBytes, OtherBytes; }
        [StructLayout(LayoutKind.Sequential)] struct ExtendedLimit { public BasicLimit Basic; public IoCounters Io; public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory; }
        [StructLayout(LayoutKind.Sequential)] struct MemoryCounters { public uint Size, PageFaults; public UIntPtr PeakWorkingSet, WorkingSet, PeakPagedPool, PagedPool, PeakNonPagedPool, NonPagedPool, Commit, PeakCommit; }

        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern IntPtr CreateJobObjectW(IntPtr attributes, string name);
        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern IntPtr OpenJobObjectW(uint access, bool inherit, string name);
        [DllImport("kernel32.dll", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
        [DllImport("kernel32.dll", SetLastError = true)] static extern bool QueryInformationJobObject(IntPtr job, int kind, out Totals info, int size, IntPtr returned);
        [DllImport("kernel32.dll", SetLastError = true)] static extern bool QueryInformationJobObject(IntPtr job, int kind, out ExtendedLimit info, int size, IntPtr returned);
        [DllImport("kernel32.dll", SetLastError = true)] static extern bool QueryInformationJobObject(IntPtr job, int kind, IntPtr info, int size, IntPtr returned);
        [DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
        [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
        [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetProcessTimes(IntPtr process, out long created, out long exited, out long kernel, out long user);
        [DllImport("psapi.dll", SetLastError = true)] static extern bool GetProcessMemoryInfo(IntPtr process, ref MemoryCounters counters, int size);
        [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr handle);

        static void Check(bool ok) { if (!ok) throw new Win32Exception(); }

        // No limits and no breakaway are set, so the Job only counts.
        public static IntPtr Create(string name) {
            IntPtr job = CreateJobObjectW(IntPtr.Zero, string.IsNullOrEmpty(name) ? null : name);
            Check(job != IntPtr.Zero);
            return job;
        }
        public static IntPtr Open(string name) {
            IntPtr job = OpenJobObjectW(0x4, false, name);
            Check(job != IntPtr.Zero);
            return job;
        }
        public static void AssignSelf(IntPtr job) { Check(AssignProcessToJobObject(job, GetCurrentProcess())); }

        // CPU time of user and kernel, all processes so far, active processes.
        public static long[] Accounting(IntPtr job) {
            Totals t;
            Check(QueryInformationJobObject(job, 1, out t, Marshal.SizeOf<Totals>(), IntPtr.Zero));
            return new long[] { t.User + t.Kernel, t.Total, t.Active };
        }
        public static long PeakCommit(IntPtr job) {
            ExtendedLimit e;
            Check(QueryInformationJobObject(job, 9, out e, Marshal.SizeOf<ExtendedLimit>(), IntPtr.Zero));
            return (long)e.PeakJobMemory.ToUInt64();
        }
        public static int[] ProcessIds(IntPtr job) {
            int size = 8 + 1024 * IntPtr.Size;
            IntPtr buffer = Marshal.AllocHGlobal(size);
            try {
                Check(QueryInformationJobObject(job, 3, buffer, size, IntPtr.Zero));
                int[] ids = new int[Marshal.ReadInt32(buffer, 4)];
                for (int i = 0; i < ids.Length; i++) ids[i] = (int)Marshal.ReadIntPtr(buffer, 8 + i * IntPtr.Size).ToInt64();
                return ids;
            } finally { Marshal.FreeHGlobal(buffer); }
        }

        public static IntPtr Self() { return GetCurrentProcess(); }
        // Query-limited; zero when the process is gone or refuses, and only a refusal is error 5.
        public static IntPtr OpenQuery(int pid, out bool refused) {
            IntPtr process = OpenProcess(0x1000, false, pid);
            refused = process == IntPtr.Zero && Marshal.GetLastWin32Error() == 5;
            return process;
        }
        // Creation time and CPU time of user and kernel; readable after the exit too.
        public static long[] Times(IntPtr process) {
            long created, exited, kernel, user;
            Check(GetProcessTimes(process, out created, out exited, out kernel, out user));
            return new long[] { created, kernel + user };
        }
        // Commit, peak commit, working set, peak working set; null when they cannot be read.
        public static long[] Memory(IntPtr process) {
            MemoryCounters c = new MemoryCounters();
            if (!GetProcessMemoryInfo(process, ref c, Marshal.SizeOf<MemoryCounters>())) return null;
            return new long[] { (long)c.Commit.ToUInt64(), (long)c.PeakCommit.ToUInt64(), (long)c.WorkingSet.ToUInt64(), (long)c.PeakWorkingSet.ToUInt64() };
        }
    }
}
'@
}

function New-AccountingJob {
    Use-Accounting
    $handle = [PerfEffect.Job]::Create($null)
    [PerfEffect.Job]::AssignSelf($handle)
    $handle
}

# The Job's CPU total and the script's own.
function Cpu-Mark([IntPtr]$handle) { @{ job = [PerfEffect.Job]::Accounting($handle)[0]; own = [PerfEffect.Job]::Times([PerfEffect.Job]::Self())[1] } }
# The CPU time in ms of the Job's other processes between two marks.
function Cpu-Used($before, $after) { (($after.job - $before.job) - ($after.own - $before.own)) / 10000.0 }
# What no seen process accounts for: processes that lived between two samples.
function Short-Lived([double]$tree, [double[]]$seen) { $tree - ($seen | Measure-Object -Sum).Sum }

function Start-Stdio([string]$exe, [string[]]$arguments) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new($exe)
    foreach ($a in $arguments) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.UseShellExecute = $false
    $p = [System.Diagnostics.Process]::Start($psi)
    # stderr is drained so that a full pipe cannot stall the server.
    @{ process = $p; in = $p.StandardInput; out = $p.StandardOutput; errors = $p.StandardError.ReadToEndAsync(); pending = $null; revision = $null }
}

function Stop-Stdio($s) {
    # Closing stdin lets the Gateway finish a run and clean up, which takes at most 46 s (gateway 11.8).
    try { $s.in.Close() } catch { }
    if (-not $s.process.WaitForExit(60000)) { $s.process.Kill($true) }
}

function Request-Line([int]$id, [string]$method, $params) {
    $m = [ordered]@{ jsonrpc = '2.0'; id = $id; method = $method }
    if ($params) { $m.params = $params }
    $m | ConvertTo-Json -Depth 5 -Compress
}

function Send-Line($s, [string]$line) { $s.in.Write("$line`n"); $s.in.Flush() }

# The reply to request $id, or $null after $waitMs or at the end of the stream. Any other line, such as a
# notification or the late reply of a failed iteration, is skipped.
function Read-Reply($s, [int]$id, [int]$waitMs) {
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        if (-not $s.pending) { $s.pending = $s.out.ReadLineAsync() }
        if (-not $s.pending.Wait([int][Math]::Max(0, $waitMs - $clock.ElapsedMilliseconds))) { return $null }
        $line = $s.pending.Result; $s.pending = $null
        if ($null -eq $line) { return $null }
        if ($line -match "`"id`":$id[,}]") { return $line }
    }
}

function Open-Mcp([string]$exe, [string[]]$arguments, [int]$waitMs) {
    $s = Start-Stdio $exe $arguments
    try {
        Send-Line $s (Request-Line 1 'initialize' @{ protocolVersion = '2025-11-25'; capabilities = @{}; clientInfo = @{ name = 'perf-effect'; version = '0' } })
        $reply = Read-Reply $s 1 $waitMs
        if (-not $reply) { throw "no initialize reply within $waitMs ms" }
        $result = ($reply | ConvertFrom-Json).result
        $s.revision = $result.protocolVersion
        $s.version = $result.serverInfo.version
        Send-Line $s '{"jsonrpc":"2.0","method":"notifications/initialized"}'
    } catch { Stop-Stdio $s; throw }
    $s
}

function Test-AsyncRunCode([string]$reply) {
    $tool = @(($reply | ConvertFrom-Json).result.tools) | Where-Object name -eq 'run_code'
    $null -ne $tool.inputSchema.properties.timeout_seconds
}

# A Gateway session of the root in $Root. v0.4.0's run_code takes timeout_seconds and its tool calls return Promises;
# v0.3.1's are synchronous.
function Open-Gateway {
    $s = Open-Mcp (Gateway-Path) @('serve', '--host', 'claude-code') $replyWaitMs
    try {
        Send-Line $s (Request-Line 2 'tools/list')
        $reply = Read-Reply $s 2 $replyWaitMs
        if (-not $reply) { throw 'no tools/list reply' }
        $s.async = Test-AsyncRunCode $reply
    } catch { Stop-Stdio $s; throw }
    $s
}

function Synth-Tool-Count {
    # S2 preflight: one synthetic server answers tools/list over stdio (revision 2025-11-25).
    try { $s = Open-Mcp (Synth-Path) @() 10000 } catch { Fail 'synth did not answer within 10 s' }
    try {
        Send-Line $s (Request-Line 2 'tools/list')
        $reply = Read-Reply $s 2 10000
        if (-not $reply) { Fail 'synth did not answer within 10 s' }
        @(($reply | ConvertFrom-Json).result.tools).Count
    } finally { Stop-Stdio $s }
}

# S8.1: the requests of one iteration, built before the timer starts.
# $async stays untyped: a direct session has no value for it, which a [bool] parameter refuses.
function New-Requests([string]$path, [string]$server, [int]$calls, [ref]$nextId, $async) {
    if ($path -eq 'direct') {
        foreach ($i in 0..($calls - 1)) {
            $id = ++$nextId.Value
            @{ id = $id; line = (Request-Line $id 'tools/call' @{ name = 'echo'; arguments = @{ i = $i } }) }
        }
    } else {
        $echo = "tools.call('$server', 'echo', { i })"
        $code = if ($path -eq 'parallel') {
            # All at once in one script; the Worker keeps at most 8 open.
            "const all = await Promise.all(Array.from({ length: $calls }, (_, i) => $echo)); all.filter((r, i) => r.structuredContent.i === i).length"
        } else {
            $call = if ($async) { "(await $echo)" } else { $echo }
            "let ok = 0; for (let i = 0; i < $calls; i++) { if ($call.structuredContent.i === i) ok++; } ok"
        }
        $arguments = @{ code = $code }
        if ($async) { $arguments.timeout_seconds = $runSeconds }
        $id = ++$nextId.Value
        @{ id = $id; line = (Request-Line $id 'tools/call' @{ name = 'run_code'; arguments = $arguments }) }
    }
}

# One timed iteration: from writing the first request to reading the last reply. Nothing is parsed inside it.
function Invoke-Timed($s, [object[]]$requests, [int]$waitMs) {
    $replies = [System.Collections.Generic.List[string]]::new()
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        foreach ($r in $requests) {
            Send-Line $s $r.line
            $reply = Read-Reply $s $r.id $waitMs
            if ($null -eq $reply) { break }
            $replies.Add($reply)
        }
    } catch { } # a broken pipe leaves a reply missing, which fails the iteration
    $clock.Stop()
    @{ ms = $clock.Elapsed.TotalMilliseconds; replies = $replies }
}

function Test-Replies([string]$path, [int]$calls, [string[]]$replies) {
    $results = @($replies | ForEach-Object { ($_ | ConvertFrom-Json).result })
    if ($path -ne 'direct') { return $results.Count -eq 1 -and $results[0].isError -ne $true -and $results[0].structuredContent.value -eq $calls }
    if ($results.Count -ne $calls) { return $false }
    foreach ($i in 0..($calls - 1)) { if ($results[$i].isError -eq $true -or $results[$i].structuredContent.i -ne $i) { return $false } }
    $true
}

# The closed fields of a run_code reply; no free text leaves it.
function Reply-Fields([string]$reply) {
    $message = if ($reply) { $reply | ConvertFrom-Json }
    $codemode = $message.result.structuredContent.codemode
    $limit = if ($codemode.run.error.limit) { $codemode.run.error.limit } else { $codemode.limit }
    $code = if (-not $reply) { 'NoReply' } elseif ($message.error) { 'RpcError' } else { $codemode.error }
    [ordered]@{ code = $code; stage = $codemode.run.error.stage; status = $codemode.run.status
        cleanup = $codemode.run.cleanup; limitKind = $limit.kind; observed = $limit.observed }
}

# The time of one iteration in ms; a failed one is +Infinity, so that it ranks as the slowest (S8.1), and carries
# the fields of its last reply, or NoReply when one is missing.
function Measure-Call($s, [string]$path, [string]$server, [int]$calls, [ref]$nextId) {
    $requests = @(New-Requests $path $server $calls $nextId $s.async)
    $before = Cpu-Mark $accountingJob
    $timed = Invoke-Timed $s $requests $replyWaitMs
    $cpu = Cpu-Used $before (Cpu-Mark $accountingJob)
    if (Test-Replies $path $calls $timed.replies) { return @{ ms = $timed.ms; cpuMs = $cpu; failure = $null } }
    $last = if ($timed.replies.Count -eq $requests.Count) { $timed.replies[-1] }
    @{ ms = [double]::PositiveInfinity; cpuMs = $cpu; failure = (Reply-Fields $last) }
}

# A CleanupFailed reply or a lock left behind ends the measurement: every later run would only be refused.
function Test-Stop($fields, [int]$locks) { $fields.code -eq 'CleanupFailed' -or $locks -gt 0 }
# Why a finished Latency run still counts as stopped, or nothing: a lock left by any release ends the sequence too.
function Latency-Stop([string]$stopped, [object[]]$releases) {
    if ($stopped) { return $stopped }
    $locked = @($releases | Where-Object { $_.locksLeft -gt 0 } | ForEach-Object { $_.version })
    if ($locked) { "a lock left by $($locked -join ', ')" }
}

# A lock is left over only while no Worker lives: between runs in v0.3.1, whose core has exited when the Gateway
# answers, and after the Gateways exited in v0.4.0, whose Worker holds its lock while it lives.
function Lock-Count { @(Get-ChildItem -Force -ErrorAction Ignore (Join-Path $Root 'runs') -Filter 'cleanup-uncertain*').Count }

# Writes request i to session i at the same moment and reads every reply; ms runs from that write to its reply, and
# stays $null with the reply when none came.
function Invoke-Together([object[]]$sessions, [object[]]$requests, [int]$waitMs) {
    $sent = [double[]]::new($sessions.Count)
    $results = @(foreach ($i in 0..($sessions.Count - 1)) { @{ ms = $null; reply = $null } })
    $open = [System.Collections.Generic.List[int]]::new()
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    foreach ($i in 0..($sessions.Count - 1)) {
        $sent[$i] = $clock.Elapsed.TotalMilliseconds
        try { Send-Line $sessions[$i] $requests[$i].line; $open.Add($i) } catch { } # a broken pipe: no reply
    }
    while ($open.Count) {
        $tasks = foreach ($i in $open) {
            if (-not $sessions[$i].pending) { $sessions[$i].pending = $sessions[$i].out.ReadLineAsync() }
            $sessions[$i].pending
        }
        $done = [System.Threading.Tasks.Task]::WaitAny([System.Threading.Tasks.Task[]]@($tasks), [int][Math]::Max(0, $waitMs - $clock.ElapsedMilliseconds))
        if ($done -lt 0) { break }
        $i = $open[$done]
        $line = $sessions[$i].pending.Result; $sessions[$i].pending = $null
        if ($null -eq $line) { $open.RemoveAt($done) }
        elseif ($line -match "`"id`":$($requests[$i].id)[,}]") {
            $results[$i] = @{ ms = $clock.Elapsed.TotalMilliseconds - $sent[$i]; reply = $line }
            $open.RemoveAt($done)
        }
    }
    $results
}

# The sides of a pair take turns at going first.
function Turn([int]$n, [object[]]$sides) { if ($n % 2) { $sides } else { $sides[($sides.Count - 1)..0] } }

# What a run took beyond the 15 s its calls wait: the start and end cost.
function Run-Cost([double]$ms) { [Math]::Round($ms - $holdCalls * $holdDelayMs, 3) }

function Nearest-Rank([double[]]$values, [int]$percent) {
    $sorted = [double[]]$values.Clone()
    [Array]::Sort($sorted)
    $sorted[[int][Math]::Ceiling($percent * $sorted.Length / 100.0) - 1]
}

function Paired-Difference([double[]]$runCode, [double[]]$direct) {
    foreach ($i in 0..($runCode.Length - 1)) {
        if ([double]::IsInfinity($runCode[$i]) -or [double]::IsInfinity($direct[$i])) { [double]::PositiveInfinity } else { $runCode[$i] - $direct[$i] }
    }
}

# One seeded Fisher-Yates shuffle of 0..$count-1 per iteration.
function Shuffled-Order([int]$seed, [int]$iterations, [int]$count) {
    $random = [Random]::new($seed)
    foreach ($n in 1..$iterations) {
        $order = [int[]](0..($count - 1))
        for ($j = $count - 1; $j -gt 0; $j--) { $k = $random.Next($j + 1); $order[$j], $order[$k] = $order[$k], $order[$j] }
        , $order
    }
}

function Ms([double]$value) { if ([double]::IsInfinity($value)) { 'failed' } else { [Math]::Round($value, 3) } }

function Stats([double[]]$values) {
    [ordered]@{ p50 = (Ms (Nearest-Rank $values 50)); p95 = (Ms (Nearest-Rank $values 95)); failures = @($values | Where-Object { [double]::IsInfinity($_) }).Count }
}

# S8.1: percentiles only for a cell that ran every iteration on both paths.
function Cell-Stats([double[]]$runCode, [double[]]$direct, [int]$planned) {
    $complete = $runCode.Length -eq $planned -and $direct.Length -eq $planned
    [ordered]@{ complete = $complete; ran = [ordered]@{ direct = $direct.Length; runCode = $runCode.Length }
        direct = $(if ($complete) { Stats $direct }); runCode = $(if ($complete) { Stats $runCode })
        added = $(if ($complete) { Stats (Paired-Difference $runCode $direct) }) }
}

# CPU per run of a complete cell. A failed iteration ranks highest, as for the time, so its cell's mean is 'failed'.
function Cpu-Stats([double[]]$values) {
    $failures = @($values | Where-Object { [double]::IsInfinity($_) }).Count
    $mean = [double]::PositiveInfinity; $half = 0.0
    if (-not $failures) {
        $mean = ($values | Measure-Object -Average).Average
        $squares = 0.0
        foreach ($value in $values) { $squares += ($value - $mean) * ($value - $mean) }
        $half = $t95 * [Math]::Sqrt($squares / ($values.Length - 1) / $values.Length)
    }
    [ordered]@{ mean = (Ms $mean); low = (Ms ($mean - $half)); high = (Ms ($mean + $half))
        p50 = (Ms (Nearest-Rank $values 50)); p95 = (Ms (Nearest-Rank $values 95)); failures = $failures }
}

# A cell without a direct pair.
function Lone-Stats([double[]]$values, [double[]]$cpu, [int]$planned) {
    $complete = $values.Length -eq $planned
    [ordered]@{ complete = $complete; ran = $values.Length; runCode = $(if ($complete) { Stats $values }); cpuMs = $(if ($complete) { Cpu-Stats $cpu }) }
}

# The timed items of one iteration: per cell one direct item, shared by the releases, and one run_code item per release.
function New-Items([object[]]$sides) {
    function Item($cell, $server, $calls, $path, $side) {
        @{ cell = $cell; server = $server; calls = $calls; path = $path; side = $side; ms = [System.Collections.Generic.List[double]]::new(); cpu = [System.Collections.Generic.List[double]]::new() }
    }
    foreach ($pair in @(@('nodelay', 1), @('nodelay', 4), @('nodelay', 16), @('delay500', 16))) {
        $cell = "$($pair[0])-$($pair[1])"
        Item $cell $pair[0] $pair[1] 'direct' $null
        foreach ($side in $sides) { Item $cell $pair[0] $pair[1] 'runCode' $side }
    }
    # S8.1: the 16 delayed calls at once, only where the release has parallel calls; no direct pair.
    foreach ($side in $sides | Where-Object { $_.session.async }) { Item 'delay500-16-parallel' 'delay500' 16 'parallel' $side }
}

# One row per release and cell; a release is paired with the direct times of the same iterations.
function Cell-Table([object[]]$items, $delays, [int]$planned) {
    foreach ($item in $items | Where-Object { $_.side }) {
        $head = [ordered]@{ version = $item.side.version; cell = $item.cell; calls = $item.calls; delayMs = $delays[$item.server] }
        if ($item.path -eq 'parallel') { $head + (Lone-Stats $item.ms $item.cpu $planned); continue }
        $direct = $items | Where-Object { $_.path -eq 'direct' -and $_.cell -eq $item.cell }
        $stats = Cell-Stats $item.ms $direct.ms $planned
        $stats.cpuMs = $(if ($stats.complete) {
                [ordered]@{ direct = (Cpu-Stats $direct.cpu); runCode = (Cpu-Stats $item.cpu); added = (Cpu-Stats (Paired-Difference $item.cpu $direct.cpu)) }
            })
        $head + $stats
    }
}

# The rows of one sample share its time. Per image: the most processes alive at once, the largest one process and the
# largest sum over one sample (*PeakOne, *PeakSum: what the samples of this phase saw), the highest OS peak counter of
# one process (*SinceStart: the OS keeps it from the process start, so an earlier phase may have set it), and the CPU
# time used beyond what $seen holds (each process's cumulative time at the end of the earlier phases; updated here).
function Memory-Peaks([object[]]$rows, [hashtable]$seen = @{}) {
    foreach ($image in $rows | Group-Object image | Sort-Object Name) {
        # The last row of an ended process carries only its CPU time.
        $alive = @($image.Group | Where-Object alive -eq '1')
        $samples = @($alive | Group-Object time)
        $peak = [ordered]@{ image = $image.Name; count = [int]($samples | Measure-Object Count -Maximum).Maximum }
        foreach ($kind in 'privateBytes', 'workingSet') {
            $peak["${kind}PeakOne"] = [long]($alive | Measure-Object $kind -Maximum).Maximum
            $peak["${kind}PeakSum"] = [long]($samples | ForEach-Object { ($_.Group | Measure-Object $kind -Sum).Sum } | Measure-Object -Maximum).Maximum
        }
        foreach ($kind in 'peakCommit', 'peakWorkingSet') { $peak["${kind}SinceStart"] = [long]($alive | Measure-Object $kind -Maximum).Maximum }
        $cpu = 0.0
        foreach ($process in $image.Group | Group-Object pid, created) {
            $total = ($process.Group | ForEach-Object { [double]$_.cpuMs } | Measure-Object -Maximum).Maximum
            $cpu += $total - [double]$seen[$process.Name]
            $seen[$process.Name] = $total
        }
        $peak.cpuMs = [Math]::Round($cpu, 3)
        $peak
    }
}

# Each row gets the phase of the last mark at or before its time; both times have the fixed-width 'o' form.
function Add-Phases([object[]]$rows, [object[]]$marks) {
    foreach ($row in $rows) {
        $mark = $marks | Where-Object { [string]::CompareOrdinal($_.time, $row.time) -le 0 } | Select-Object -Last 1
        $row | Add-Member -NotePropertyName phase -NotePropertyValue $mark.phase -PassThru
    }
}

# Memory-Peaks per phase, in the order of the rows, which is the order of time.
function Phase-Peaks([object[]]$rows) {
    $seen = @{}
    foreach ($phase in $rows | ForEach-Object phase | Get-Unique) {
        [ordered]@{ phase = $phase; images = @(Memory-Peaks @($rows | Where-Object phase -eq $phase) $seen) }
    }
}

# Without a complete sampler, every process opened and a Worker among them, the memory and CPU of the phases are wrong.
function Sampler-Check([string]$state, $refused, [object[]]$rows) {
    $worker = [bool]($rows | Where-Object image -eq 'codemode-worker.exe')
    [ordered]@{ state = $state; refused = $refused; worker = $worker
        ok = $state -eq 'Completed' -and $null -ne $refused -and $refused -eq 0 -and $worker }
}

# Samples every $interval ms the processes of the Job, each through one handle kept from its first sighting; the last row of
# an ended process has its final CPU time. Its output is the number of processes that refused to be opened.
function Start-JobSampler([IntPtr]$handle, [string]$dir, [int]$interval = 200) {
    $stop = Join-Path $dir 'sampler.stop'
    $job = Start-ThreadJob -ArgumentList $handle, (Join-Path $dir 'memory.csv'), $stop, $interval {
        param([IntPtr]$handle, [string]$csv, [string]$stop, [int]$interval)
        $open = @{}
        $refused = @{}
        'time,pid,created,image,alive,privateBytes,workingSet,peakCommit,peakWorkingSet,cpuMs' | Set-Content -Encoding utf8NoBOM $csv
        $clock = [System.Diagnostics.Stopwatch]::StartNew()
        while (-not (Test-Path $stop)) {
            $tick = $clock.ElapsedMilliseconds
            $now = (Get-Date).ToUniversalTime().ToString('o')
            $ids = [PerfEffect.Job]::ProcessIds($handle)
            foreach ($id in $ids) {
                if ($open.ContainsKey($id)) { continue }
                $denied = $false
                $process = [PerfEffect.Job]::OpenQuery($id, [ref]$denied)
                if ($process -eq [IntPtr]::Zero) { if ($denied) { $refused[$id] = $true }; continue }
                $name = (Get-Process -Id $id -ErrorAction Ignore).ProcessName
                $open[$id] = @{ handle = $process; image = "$(if ($name) { $name } else { 'unknown' }).exe"; created = [PerfEffect.Job]::Times($process)[0] }
            }
            # A held handle keeps its process ID from being reused.
            $lines = foreach ($id in @($open.Keys)) {
                $p = $open[$id]
                $alive = $ids -contains $id
                $m = $(if ($alive) { [PerfEffect.Job]::Memory($p.handle) }) ?? @(0, 0, 0, 0)
                $cpu = [PerfEffect.Job]::Times($p.handle)[1] / 10000.0
                "$now,$id,$($p.created),$($p.image),$([int]$alive),$($m[0]),$($m[2]),$($m[1]),$($m[3]),$cpu"
                if (-not $alive) { $null = [PerfEffect.Job]::CloseHandle($p.handle); $open.Remove($id) }
            }
            if ($lines) { Add-Content -Encoding utf8NoBOM $csv $lines }
            Start-Sleep -Milliseconds ([int][Math]::Max(0, $interval - ($clock.ElapsedMilliseconds - $tick)))
        }
        $refused.Count
    }
    @{ job = $job; stop = $stop }
}

function Assert-Prepared {
    # S2: a prepared root whose files are unchanged and whose smoke passed; returns its state.
    if (-not $Root -or -not (Test-Path (Join-Path $Root 'state.json'))) { Fail 'BLOCKED: the root was not prepared' }
    $state = Load (Join-Path $Root 'state.json')
    foreach ($name in $images) { if ((Hash (Join-Path $Root "bin\$name")) -ne $state.hashes.$name) { Fail "BLOCKED: $name changed since Prepare" } }
    if ($state.smoke -ne 'PASS') { Fail 'BLOCKED: no conformance smoke PASS recorded' }
    if ((Hash (Synth-Path)) -ne $state.synthHash) { Fail 'BLOCKED: the synthetic server changed since Prepare' }
    if ($state.toolCount -ne 16) { Fail 'BLOCKED: the synthetic server does not list 16 tools' }
    $state
}

function Assert-Ready([string]$hostName) {
    # S8: no model run unless every S2 and S3 precondition holds; a missing one makes the arm BLOCKED.
    $null = Assert-Prepared
    if (Test-Path (Join-Path $Root 'batch.stopped')) { Fail 'BLOCKED: the batch is stopped; confirm the tree exit and start a new batch' }
    if (-not (Test-Path (Join-Path $Root 'batch.json'))) { Fail 'BLOCKED: no batch with a core doctor Ready' }
    if ($hostName -eq 'codex') {
        $homeDir = Join-Path $Root 'codex-empty-home'; New-Item -ItemType Directory -Force $homeDir | Out-Null
        $old = $env:CODEX_HOME; $env:CODEX_HOME = $homeDir
        try { $listed = & codex @(Codex-Overrides) mcp list --json | ConvertFrom-Json } finally { $env:CODEX_HOME = $old }
        $names = @($listed | ForEach-Object { $_.name }) | Sort-Object
        $want = @(if (Via-Gateway) { 'codemode' } else { Servers }) | Sort-Object
        if (($names -join ',') -ne ($want -join ',')) { Fail "BLOCKED: codex mcp list shows $($names -join ',') instead of $($want -join ',')" }
    }
    (Load (Join-Path $Root 'batch.json')).id
}

function Codex-Overrides {
    $a = [System.Collections.Generic.List[string]]::new()
    if (Via-Gateway) {
        $a.Add('-c'); $a.Add("mcp_servers.codemode.command='$(Gateway-Path)'")
        $a.Add('-c'); $a.Add("mcp_servers.codemode.args=['serve','--host','codex']")
    } else {
        foreach ($s in Servers) { $a.Add('-c'); $a.Add("mcp_servers.$s.command='$(Synth-Path)'") }
    }
    $a
}

# The files of one arm (S3). They hold nothing of a run, so every run of an arm in a batch must write equal ones.
function Arm-Files {
    $registered = [ordered]@{}
    $shift = 0
    # S4: instance sK holds other records than s1.
    foreach ($s in Servers) { $registered[$s] = [ordered]@{ command = (Synth-Path); args = @('--shift', "$(($shift++))") } }
    $mcp = $registered
    $gateway = $null
    $tools = @(Servers | ForEach-Object { "mcp__$_" })
    if (Via-Gateway) {
        # S2: the Gateway reads <root>\settings.json once at start; one file per arm and scale.
        $servers = [ordered]@{}
        foreach ($s in Servers) { $servers[$s] = [ordered]@{ transport = 'stdio' } + $registered[$s] }
        $gateway = [ordered]@{ version = 3; mode = $(if ($Arm -eq 'H') { 'H' } else { 'G' }); servers = $servers }
        $mcp = [ordered]@{ codemode = [ordered]@{ command = (Gateway-Path); args = @('serve', '--host', 'claude-code') } }
        $tools = @('mcp__codemode')
    }
    $code = @('REPL', 'Poll')
    $settings = [ordered]@{
        permissions = [ordered]@{
            allow = @($tools) + 'ToolSearch' + @(if (Code-Mode) { $code })
            deny = @($spec.claudeDeny) + @(if (-not (Code-Mode)) { $code })
        }
        disableAllHooks = $true
    }
    # S3: the same in every arm but for code mode. No CLAUDE.md file or auto memory is loaded, no claude.ai server is
    # fetched, and an inherited CLAUDE_CODE_EFFORT_LEVEL would override --effort.
    $environment = @(
        '$env:DISABLE_AUTOUPDATER = "1"'
        '$env:CLAUDE_CODE_DISABLE_CLAUDE_MDS = "1"'
        '$env:ENABLE_CLAUDEAI_MCP_SERVERS = "false"'
        'Remove-Item Env:ENABLE_TOOL_SEARCH, Env:MAX_MCP_OUTPUT_TOKENS, Env:CLAUDE_CODE_EFFORT_LEVEL -ErrorAction Ignore'
        if (Code-Mode) { '$env:CLAUDE_CODE_EXPERIMENTAL_CODE_MODE = "1"' } else { 'Remove-Item Env:CLAUDE_CODE_EXPERIMENTAL_CODE_MODE -ErrorAction Ignore' }
    ) -join '; '
    @{ mcp = @{ mcpServers = $mcp }; settings = $settings; gateway = $gateway; environment = $environment }
}

# S2: the transcript records the full ID, so an alias would make every run invalid.
function Model-Id([string]$model) { $model -cmatch '^claude-[a-z0-9-]+$' }

function Quote([string]$text) { "'$($text.Replace("'", "''"))'" }

# The line typed into the pane. pwsh -File does not take '--', so the S3 wrapper is started with -Command, which needs
# the exit code handed on. The pane writes tether's own code (124 deadline, 137 stopped) for the runner to judge, in
# an encoding that Windows PowerShell has too, should the pane run it.
function Launch-Line([string]$dir, [string]$work, [string]$environment) {
    $wrapper = "& $(Quote $PSCommandPath) -Mode Contain -Out $(Quote $dir) -- tether --timeout $deadline -- claude --strict-mcp-config --mcp-config $(Quote "$dir\mcp.json") --setting-sources project --settings $(Quote "$dir\settings.json") --permission-mode dontAsk --model $(Quote $Model) --effort $(Quote $Effort); exit `$LASTEXITCODE"
    "Set-Location $(Quote $work); $environment; pwsh -NoProfile -Command $(Quote $wrapper); Set-Content -Encoding ascii $(Quote "$dir\exit.txt") `$LASTEXITCODE"
}

function Write-Config([string]$hostName, [string]$dir, [string]$work) {
    New-Item -ItemType Directory -Force $dir | Out-Null
    $files = Arm-Files
    if ($files.gateway) { Save $files.gateway (Join-Path $Root 'settings.json') }
    if ($hostName -eq 'claude') {
        Save $files.mcp (Join-Path $dir 'mcp.json')
        Save $files.settings (Join-Path $dir 'settings.json')
        $cmd = Launch-Line $dir $work $files.environment
        Set-Content -Encoding utf8NoBOM (Join-Path $dir 'launch.txt') $cmd
        $cmd
    } else {
        $a = [System.Collections.Generic.List[string]]::new()
        foreach ($f in $spec.codexDisable) { $a.Add('--disable'); $a.Add($f) }
        $a.Add($(if (Code-Mode) { '--enable' } else { '--disable' })); $a.Add('code_mode_host')
        foreach ($kv in "approval_policy='never'", "web_search='disabled'") { $a.Add('-c'); $a.Add($kv) }
        foreach ($x in Codex-Overrides) { $a.Add($x) }
        Save $a (Join-Path $dir 'codex-args.json')
        "codex arguments written: $($a.Count)"
    }
}

# The runner and the wrapper name a run's Job from its directory.
function Job-Name([string]$dir) {
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($dir.TrimEnd('\').ToLowerInvariant())
    'perf-effect-' + [Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData($bytes)).Substring(0, 32)
}

# 'done' when the model has ended its turn and no code result is still to come, or an API error ended the session;
# 'limit' at the request limit (S8.4); nothing while the session goes on.
function Session-State([string[]]$lines) {
    $requests = @{}; $pending = @{}; $ended = $false; $failed = $false
    foreach ($line in $lines) {
        $e = $null
        try { $e = $line | ConvertFrom-Json } catch { }
        # The virtual entry pairs of calls inside code are no request and end nothing.
        if ($e.isVirtual) { continue }
        if ($e.type -eq 'assistant') {
            $failed = [bool]$e.isApiErrorMessage
            if ($e.message.id -and -not $failed) { $requests[$e.message.id] = $true }
            $ended = $e.message.stop_reason -eq 'end_turn'
            continue
        }
        if ($e.type -notin 'user', 'attachment') { continue }
        # Code that runs on answers "(dispatched #n)" at once; its result comes later as a repl-eval event, which
        # starts another turn.
        foreach ($block in @($e.message.content) | Where-Object type -eq 'tool_result') {
            $ended = $false
            $text = if ($block.content -is [string]) { $block.content } else { @($block.content.text) -join '' }
            if ($text -match '^\(dispatched #(\d+)\)') { $pending[$Matches[1]] = $true }
        }
        foreach ($event in [regex]::Matches($line, 'kind=\\*"repl-eval\\*"[^>]*?eval=\\*"(\d+)')) { $pending.Remove($event.Groups[1].Value); $ended = $false }
    }
    if ($requests.Count -ge $maxRequests) { 'limit' } elseif ($failed -or ($ended -and -not $pending.Count)) { 'done' }
}

# S8.3: s pooled over the six G and Native pilot cells, s80 = 1.398·s, n = ⌈1728·s80²⌉ within 20..70.
function Main-Size([object[]]$rows, [string[]]$tasks) {
    $squares = 0.0; $df = 0
    foreach ($cellArm in 'G', 'Native') {
        foreach ($cellTask in $tasks) {
            $logs = @($rows | Where-Object { $_.stage -eq 'pilot' -and $_.status -eq 'ok' -and $_.arm -eq $cellArm -and $_.task -eq $cellTask } | ForEach-Object { [Math]::Log($_.tokens.total) })
            if ($logs.Count -ne $spec.pilot.repetitions) { throw "pilot cell $cellArm $cellTask has $($logs.Count) runs, not $($spec.pilot.repetitions)" }
            $mean = ($logs | Measure-Object -Average).Average
            foreach ($x in $logs) { $squares += ($x - $mean) * ($x - $mean) }
            $df += $logs.Count - 1
        }
    }
    $s = [Math]::Sqrt($squares / $df)
    @{ s = $s; n = [int][Math]::Min(70, [Math]::Max(20, [Math]::Ceiling(1728 * [Math]::Pow(1.398 * $s, 2)))) }
}

function New-Block([string[]]$arms, [string[]]$tasks) { foreach ($a in $arms) { foreach ($t in $tasks) { @{ arm = $a; task = $t } } } }
# S8.2: one block per repetition, each holding the nine cells.
function Pilot-Blocks([string[]]$tasks, [int]$repetitions) { foreach ($b in 1..$repetitions) { , @(New-Block 'O', 'G', 'Native' $tasks) } }
# S8.3: n blocks of the G and Native cells; the O cells join 20 of them, evenly spread.
function Main-Blocks([int]$n, [string[]]$tasks) {
    foreach ($b in 1..$n) {
        $arms = @('G', 'Native') + @(if ([Math]::Floor(20 * $b / $n) -gt [Math]::Floor(20 * ($b - 1) / $n)) { 'O' })
        , @(New-Block $arms $tasks)
    }
}
function Block-Order([object[]]$blocks, [int]$seed) {
    $random = [Random]::new($seed)
    $position = 0; $block = 0
    foreach ($cells in $blocks) {
        $block++
        foreach ($cell in $cells | Sort-Object { $random.Next() }) { [ordered]@{ position = ++$position; block = $block; arm = $cell.arm; task = $cell.task } }
    }
}

# Whether $count processes of one image run in the Job within $seconds.
function Wait-Images([IntPtr]$job, [string]$name, [int]$count, [int]$seconds) {
    foreach ($i in 1..($seconds * 2)) {
        $ids = @([PerfEffect.Job]::ProcessIds($job))
        if (@(Get-Process -Id $ids -ErrorAction Ignore | Where-Object ProcessName -eq $name).Count -ge $count) { return $true }
        Start-Sleep -Milliseconds 500
    }
    $false
}

function Stop-Sampler($s) { New-Item -ItemType File -Force $s.stop | Out-Null; $s.job | Wait-Job -Timeout 10 | Out-Null }

function Stop-Batch([string]$why) { Set-Content -Encoding utf8NoBOM (Join-Path $Root 'batch.stopped') "$why at $(Now)" }

function Finish([string]$dir, $meta) {
    Save $meta (Join-Path $dir 'run.json')
    # S8: a stop, a timeout or a nonzero exit stops the batch before anything else can fail.
    if ($meta.exit -ne 0 -or $meta.stopped) { Stop-Batch "$($meta.host) $Arm $Task position $Position exit $($meta.exit) stopped $($meta.stopped)" }
    $parseArgs = @{ HostName = $meta.host; Arm = $Arm; Task = $Task; Scale = $Scale; Run = $dir }
    if ($meta.host -eq 'claude') { $parseArgs.Transcript = Join-Path $dir 'transcript.jsonl' }
    try { $row = & (Join-Path $here 'parse.ps1') @parseArgs; $r = $row | ConvertFrom-Json }
    catch { Stop-Batch "parse failed for $Task position $Position"; Fail "parse failed: $_; batch stopped" 3 }
    Set-Content -Encoding utf8NoBOM (Join-Path $dir 'row.json') $row
    if (@($r.deviations).Count -gt 0) { Stop-Batch "deviation in $Task position $Position" }
    # S2: another version or model than recorded.
    if ($r.status -eq 'invalid') { Stop-Batch "invalid $Task position $Position" }
    if ($meta.exit -ne 0 -or $meta.stopped -or @($r.deviations).Count -gt 0 -or $r.status -eq 'invalid') {
        Fail "run ended with exit $($meta.exit), stopped=$($meta.stopped), status $($r.status), deviations $(@($r.deviations) -join '; '); batch stopped" 3
    }
    if ($r.status -eq 'NOT_RUN') { "run NOT_RUN: an API error ended it; run position $Position once more after the last block" }
    else { "run done: success=$($r.success)" }
}

function New-RunDir {
    # S2: every model run gets a new, empty run directory; existing state is kept and refused.
    if ((Test-Path $Out) -and (Get-ChildItem -Force $Out)) { Fail 'the run directory must be new or empty' }
    New-Item -ItemType Directory -Force (Join-Path $Out 'work') | Out-Null
    Join-Path $Out 'work'
}

function Base-Meta([string]$hostName, [string]$batch) {
    $version = if ($hostName -eq 'codex') { (& codex --version) -join ' ' } else { (& claude --version) -join ' ' }
    $state = Load (Join-Path $Root 'state.json')
    [ordered]@{ host = $hostName; hostVersion = $version; arm = $Arm; task = $Task; scale = $Scale; batch = $batch; position = $Position
        taskFileHash = (Hash $taskFile); executableHashes = $state.hashes }
}

switch ($Mode) {
    'Prepare' {
        if ((Test-Path $Root) -and (Get-ChildItem -Force $Root)) { Fail 'the root must be new or empty' }
        $sums = @{}
        foreach ($line in Get-Content (Join-Path $Assets 'SHA256SUMS')) {
            if ($line -match '^([0-9a-fA-F]{64}) [ *]?(\S+)$') { $sums[$Matches[2]] = $Matches[1].ToLowerInvariant() }
        }
        New-Item -ItemType Directory -Force (Join-Path $Root 'bin'), (Join-Path $Root 'synth') | Out-Null
        $hashes = [ordered]@{}
        foreach ($name in $images) {
            $src = Join-Path $Assets $name
            $hashes[$name] = Hash $src
            if ($sums[$name] -ne $hashes[$name]) { Fail "$name does not match SHA256SUMS" }
            Copy-Item $src (Join-Path $Root "bin\$name")
        }
        Copy-Item $Synth (Synth-Path)
        Core-Doctor
        $count = Synth-Tool-Count
        Save ([ordered]@{ hashes = $hashes; synthHash = (Hash (Synth-Path)); toolCount = $count; preparedAt = (Now); smoke = $null }) (Join-Path $Root 'state.json')
        "prepared: hashes match SHA256SUMS, core doctor Ready, synth lists $count tools; record the smoke next (Gate)"
    }
    'Gate' {
        $state = Load (Join-Path $Root 'state.json')
        $state.smoke = $Smoke
        Save $state (Join-Path $Root 'state.json')
        "smoke recorded: $Smoke"
    }
    'Batch' {
        if (-not $TreeConfirmed) { Fail "run 'tether --list' first and pass -TreeConfirmed when no run is left" }
        if (-not $Model -or -not $Effort) { Fail 'a batch records the model ID and the effort level: -Model, -Effort' }
        if (-not (Model-Id $Model)) { Fail "-Model takes the full model ID, not an alias: $Model" }
        Core-Doctor
        Remove-Item -ErrorAction Ignore (Join-Path $Root 'batch.stopped')
        $id = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ')
        Save ([ordered]@{ id = $id; doctor = 'Ready'; at = (Now); hostVersion = (& claude --version) -join ' '; model = $Model; effort = $Effort; checked = @{} }) (Join-Path $Root 'batch.json')
        "batch $id started"
    }
    'Latency' {
        if (-not $Out) { Fail 'Latency needs -Out' }
        if (-not $Root -or $Root -eq $BaseRoot) { Fail 'Latency needs -Root, and a -BaseRoot other than it' }
        # Before the first child, so that every server and product process is counted.
        $accountingJob = New-AccountingJob
        $delays = [ordered]@{ nodelay = 0; delay500 = 500 }
        $servers = [ordered]@{}
        # -BaseRoot is the older release of the comparison. -Root comes last, so that $Root is it again afterwards.
        $sides = @(foreach ($Root in @($BaseRoot, $Root | Where-Object { $_ })) {
            $state = Assert-Prepared
            Core-Doctor
            foreach ($name in $delays.Keys) {
                $servers[$name] = [ordered]@{ transport = 'stdio'; command = (Synth-Path) }
                if ($delays[$name]) { $servers[$name].args = @('--delay-ms', "$($delays[$name])") }
            }
            Save ([ordered]@{ version = 3; mode = 'G'; servers = $servers }) (Join-Path $Root 'settings.json')
            @{ root = $Root; state = $state; session = $null; version = $null; firstRuns = [System.Collections.Generic.List[double]]::new(); firstCpu = [System.Collections.Generic.List[double]]::new(); scan = [System.Collections.Generic.List[double]]::new() }
        })
        if (@($sides.state.synthHash | Sort-Object -Unique).Count -ne 1) { Fail 'BLOCKED: the roots hold different synthetic servers' }
        New-RunDir | Remove-Item
        $sessions = [ordered]@{}
        $first = [ordered]@{}
        $firstFailures = [ordered]@{}
        $rows = [System.Collections.Generic.List[object]]::new()
        # Ids 1 and 2 are each session's initialize and tools/list.
        $nextId = 2
        $stopped = $null
        # Kept as the run goes, so that a stopped run still leaves its rows.
        function Add-Row($row) {
            $rows.Add($row)
            Add-Content -Encoding utf8NoBOM (Join-Path $Out 'rows.jsonl') ($row | ConvertTo-Json -Compress)
        }
        try {
            foreach ($name in $delays.Keys) {
                $arguments = @(if ($delays[$name]) { '--delay-ms', "$($delays[$name])" })
                $sessions[$name] = Open-Mcp (Synth-Path) $arguments $replyWaitMs
            }
            foreach ($side in $sides) {
                $Root = $side.root
                $side.session = Open-Gateway
                $side.version = $side.session.version
                if ($sessions.Contains("gateway-$($side.version)")) { Stop-Stdio $side.session; throw 'both roots hold one version' }
                $sessions["gateway-$($side.version)"] = $side.session
            }
            $items = @(New-Items $sides)
            # The first warm-up run_code of a session is the one that starts a shared Worker.
            foreach ($name in $delays.Keys) {
                foreach ($side in @($null) + $sides) {
                    $label = if ($side) { "$($side.version) $name runCode" } else { "$name direct" }
                    if ($stopped) { $first[$label] = 'NOT_RUN'; continue }
                    $call = if ($side) { Measure-Call $side.session 'runCode' $name 1 ([ref]$nextId) } else { Measure-Call $sessions[$name] 'direct' $name 1 ([ref]$nextId) }
                    $first[$label] = Ms $call.ms
                    if ($call.failure) { $firstFailures[$label] = $call.failure }
                    if (Test-Stop $call.failure 0) { $stopped = "CleanupFailed at the warm-up $label" }
                }
            }
            $iteration = 0
            foreach ($order in Shuffled-Order $Seed $iterations $items.Count) {
                $slot = 0
                foreach ($index in $order) {
                    $item = $items[$index]
                    $row = [ordered]@{ iteration = $iteration + 1; position = ++$slot; cell = $item.cell; path = $item.path; version = $item.side.version; ms = 'NOT_RUN'; cpuMs = $null }
                    if (-not $stopped) {
                        $session = if ($item.side) { $item.side.session } else { $sessions[$item.server] }
                        $call = Measure-Call $session $item.path $item.server $item.calls ([ref]$nextId)
                        $item.ms.Add($call.ms)
                        $item.cpu.Add($(if ($call.failure) { [double]::PositiveInfinity } else { $call.cpuMs }))
                        $row.ms = Ms $call.ms
                        $row.cpuMs = Ms $call.cpuMs
                        if ($call.failure) { $row += $call.failure }
                        if (Test-Stop $call.failure 0) { $stopped = "CleanupFailed at iteration $($row.iteration) position $($row.position)" }
                    }
                    Add-Row $row
                }
                $iteration++
            }
        } finally {
            foreach ($name in $sessions.Keys) {
                Stop-Stdio $sessions[$name]
                Set-Content -Encoding utf8NoBOM (Join-Path $Out "$name.stderr.txt") $sessions[$name].errors.Result
            }
        }
        # The Gateway's last record holds the revision it negotiated with the synthetic servers.
        foreach ($side in $sides) { Copy-Item -ErrorAction Ignore (Join-Path $side.root 'records\claude-code-G.json') (Join-Path $Out "gateway-record-$($side.version).json") }
        # The cells above reuse a shared Worker, so the first run of a session is sampled apart: a new Gateway per
        # sample, the releases taking turns.
        foreach ($n in 1..$iterations) {
            $slot = 0
            foreach ($side in Turn $n $sides) {
                $row = [ordered]@{ iteration = $n; position = ++$slot; cell = 'session-first'; path = 'runCode'; version = $side.version; ms = 'NOT_RUN'; cpuMs = $null }
                if (-not $stopped) {
                    $Root = $side.root
                    # A Gateway that does not start is a failed sample, not the end of the run.
                    $call = @{ ms = [double]::PositiveInfinity; failure = (Reply-Fields $null) }
                    try {
                        $session = Open-Gateway
                        try { $call = Measure-Call $session 'runCode' 'nodelay' 1 ([ref]$nextId) } finally { Stop-Stdio $session }
                    } catch { }
                    $side.firstRuns.Add($call.ms)
                    $side.firstCpu.Add($(if ($call.failure) { [double]::PositiveInfinity } else { $call.cpuMs }))
                    $row.ms = Ms $call.ms
                    if ($null -ne $call.cpuMs) { $row.cpuMs = Ms $call.cpuMs }
                    if ($call.failure) { $row += $call.failure }
                    if (Test-Stop $call.failure 0) { $stopped = "CleanupFailed at the session-first sample $n" }
                }
                Add-Row $row
            }
        }
        foreach ($n in 1..$iterations) {
            foreach ($side in Turn $n $sides) {
                if ($stopped) { break }
                $reply = tether --timeout 60 -- (Join-Path $side.root 'bin\codemode.exe') doctor --json
                $took = if ($LASTEXITCODE -eq 0) { ($reply | ConvertFrom-Json).denyScan.took_ms }
                $side.scan.Add($(if ($null -eq $took) { [double]::PositiveInfinity } else { [double]$took }))
            }
        }
        $cells = Cell-Table $items $delays $iterations
        $revisions = [ordered]@{}
        foreach ($name in $sessions.Keys) { $revisions[$name] = $sessions[$name].revision }
        $releases = foreach ($side in $sides) {
            $Root = $side.root
            [ordered]@{ version = $side.version; executableHashes = $side.state.hashes
                sessionFirstRun = (Lone-Stats $side.firstRuns $side.firstCpu $iterations)
                denyScanMs = $(if ($side.scan.Count) { Stats $side.scan } else { 'NOT_RUN' }); denyScanRawMs = @($side.scan | ForEach-Object { Ms $_ })
                gatewayRecord = (Test-Path (Join-Path $Out "gateway-record-$($side.version).json")); locksLeft = (Lock-Count) }
        }
        Save ([ordered]@{ at = (Now); seed = $Seed; iterations = $iterations; replyWaitMs = $replyWaitMs
                synthHash = $sides[0].state.synthHash; scriptHash = (Hash $PSCommandPath)
                stopped = $stopped; revisions = $revisions; releases = @($releases); firstCallMs = $first; firstCallFailures = $firstFailures
                cells = @($cells); rows = $rows }) (Join-Path $Out 'latency.json')
        $failed = @($rows | Where-Object { $_.ms -eq 'failed' }).Count
        $why = Latency-Stop $stopped @($releases)
        if ($why) {
            "latency stopped: $why; $failed failed iterations; results in latency.json"
            exit 4
        }
        "latency done: $failed failed iterations; results in latency.json"
    }
    'Concurrency' {
        $state = Assert-Prepared
        if (-not $Out -or -not $Parallel) { Fail 'Concurrency needs -Out and -Parallel' }
        New-RunDir | Remove-Item
        Core-Doctor
        $servers = [ordered]@{ hold = [ordered]@{ transport = 'stdio'; command = (Synth-Path); args = @('--delay-ms', "$holdDelayMs") } }
        Save ([ordered]@{ version = 3; mode = 'G'; servers = $servers }) (Join-Path $Root 'settings.json')
        $sessions = [System.Collections.Generic.List[object]]::new()
        $warmUps = [System.Collections.Generic.List[object]]::new()
        $runs = [System.Collections.Generic.List[object]]::new()
        $nextId = 2
        $stopped = $null
        $sampler = $null
        # Made after the doctor, so that the Job holds only this script and what its Gateways start: its peak commit and
        # CPU time are the footprint's.
        $accountingJob = New-AccountingJob
        $start = Cpu-Mark $accountingJob
        $marks = [System.Collections.Generic.List[object]]::new()
        function Add-Mark([string]$phase) { $marks.Add(@{ time = (Now); phase = $phase }) }
        try {
            foreach ($n in 1..$Parallel) { $sessions.Add((Open-Gateway)) }
            $async = $sessions[0].async
            Add-Mark 'idle-before'
            $sampler = Start-JobSampler $accountingJob $Out
            Start-Sleep $idleSeconds
            Add-Mark 'first'
            # One untimed warm-up per Gateway with the round's code, one after another.
            foreach ($n in 1..$Parallel) {
                if ($stopped) { break }
                $request = @(New-Requests 'runCode' 'hold' $holdCalls ([ref]$nextId) $async)[0]
                $before = Cpu-Mark $accountingJob
                $timed = @(Invoke-Together @($sessions[$n - 1]) @($request) $replyWaitMs)[0]
                $cpu = Cpu-Used $before (Cpu-Mark $accountingJob)
                $fields = Reply-Fields $timed.reply
                $warmUps.Add([ordered]@{ gateway = $n; ms = $timed.ms; cpuMs = (Ms $cpu) } + $fields)
                if (Test-Stop $fields $(if ($async) { 0 } else { Lock-Count })) { $stopped = "CleanupFailed or a lock at the warm-up of gateway $n" }
            }
            if (-not $stopped) { Add-Mark 'rounds' }
            foreach ($round in 1..$Repeat) {
                $rows = if ($stopped) {
                    foreach ($n in 1..$Parallel) { [ordered]@{ round = $round; gateway = $n; ms = 'NOT_RUN' } }
                } else {
                    $requests = @(foreach ($n in 1..$Parallel) { @(New-Requests 'runCode' 'hold' $holdCalls ([ref]$nextId) $async)[0] })
                    $before = Cpu-Mark $accountingJob
                    $timed = @(Invoke-Together $sessions.ToArray() $requests $replyWaitMs)
                    $cpu = Cpu-Used $before (Cpu-Mark $accountingJob)
                    foreach ($n in 1..$Parallel) {
                        $reply = $timed[$n - 1].reply
                        $ok = $reply -and (Test-Replies 'runCode' $holdCalls @($reply))
                        [ordered]@{ round = $round; gateway = $n; ms = $timed[$n - 1].ms; ok = [bool]$ok
                            costMs = $(if ($ok) { Run-Cost $timed[$n - 1].ms }); roundCpuMs = (Ms $cpu) } + (Reply-Fields $reply)
                    }
                }
                $rows = @($rows)
                foreach ($row in $rows) {
                    $runs.Add($row)
                    Add-Content -Encoding utf8NoBOM (Join-Path $Out 'runs.jsonl') ($row | ConvertTo-Json -Compress)
                }
                if (-not $stopped) {
                    $locks = if ($async) { 0 } else { Lock-Count }
                    if (@($rows | Where-Object { Test-Stop $_ $locks }).Count) { $stopped = "CleanupFailed or a lock in round $round" }
                }
            }
            if (-not $stopped) {
                Add-Mark 'idle-after'
                Start-Sleep $idleSeconds
            }
        } finally {
            if ($sampler) { Stop-Sampler $sampler }
            # Read before the Gateways are closed, so that their shutdown is not counted.
            $peakCommit = [PerfEffect.Job]::PeakCommit($accountingJob)
            $treeCpu = Cpu-Used $start (Cpu-Mark $accountingJob)
            foreach ($s in $sessions) { try { $s.in.Close() } catch { } }
            for ($n = 0; $n -lt $sessions.Count; $n++) {
                Stop-Stdio $sessions[$n]
                Set-Content -Encoding utf8NoBOM (Join-Path $Out "gateway-$($n + 1).stderr.txt") $sessions[$n].errors.Result
            }
        }
        $locks = Lock-Count
        if ($locks -and -not $stopped) { $stopped = 'a lock left after the Gateways exited' }
        $samples = @(Add-Phases @(Import-Csv (Join-Path $Out 'memory.csv')) $marks)
        $seenCpu = @($samples | Where-Object pid -ne "$PID" | Group-Object pid, created | ForEach-Object { ($_.Group | ForEach-Object { [double]$_.cpuMs } | Measure-Object -Maximum).Maximum })
        $tree = [ordered]@{ peakCommit = $peakCommit; cpuMs = (Ms $treeCpu); shortLivedCpuMs = (Ms (Short-Lived $treeCpu $seenCpu)) }
        $samplerState = Sampler-Check "$($sampler.job.State)" ($sampler.job | Receive-Job -ErrorAction Ignore) $samples
        Save ([ordered]@{ at = (Now); parallel = $Parallel; repeat = $Repeat; holdMs = $holdCalls * $holdDelayMs; replyWaitMs = $replyWaitMs
                executableHashes = $state.hashes; synthHash = $state.synthHash; scriptHash = (Hash $PSCommandPath)
                revisions = @($sessions | ForEach-Object { $_.revision }); stopped = $stopped; locks = $locks
                warmUps = @($warmUps); runs = @($runs); tree = $tree; phases = @(Phase-Peaks $samples); sampler = $samplerState }) (Join-Path $Out 'concurrency.json')
        $failed = @($runs | Where-Object { $_.ms -ne 'NOT_RUN' -and -not $_.ok }).Count
        $seen = "sampler $($samplerState.state), refused $($samplerState.refused ?? 'unknown'), worker $(if ($samplerState.worker) { 'seen' } else { 'not seen' })"
        if ($stopped) {
            "concurrency stopped: $stopped; $failed failed runs; $seen; results in concurrency.json"
            exit 4
        }
        if (-not $samplerState.ok) {
            "concurrency sampling incomplete: $failed failed runs; $seen; results in concurrency.json"
            exit 5
        }
        "concurrency done: $failed failed runs; $seen; results in concurrency.json"
    }
    'SelfTest' {
        function Check([string]$what, $got, $want) { if ("$got" -ne "$want") { Fail "self-test $($what): got '$got', want '$want'" 1 } }
        $thirty = [double[]](30..1)
        Check 'p50 of 30' (Nearest-Rank $thirty 50) 15
        Check 'p95 of 30' (Nearest-Rank $thirty 95) 29
        # The fastest value turned into a failure: it now ranks last.
        $thirty[29] = [double]::PositiveInfinity
        Check 'p50 with a failure' (Nearest-Rank $thirty 50) 16
        Check 'p95 with a failure' (Nearest-Rank $thirty 95) 30
        Check 'failure count' (Stats $thirty).failures 1
        $same = { param($seed) (Shuffled-Order $seed 30 8 | ForEach-Object { $_ -join '' }) -join ' ' }
        Check 'same seed, same order' (& $same 7) (& $same 7)
        if ((& $same 7) -eq (& $same 8)) { Fail 'self-test: another seed gave the same order' 1 }
        foreach ($order in Shuffled-Order 7 30 8) { Check 'each item once' (($order | Sort-Object) -join '') '01234567' }
        $inf = [double]::PositiveInfinity
        Check 'paired differences' ((Paired-Difference @(10, 20, $inf, 40) @(1, 2, 3, $inf) | ForEach-Object { Ms $_ }) -join ' ') '9 18 failed failed'
        $lines = '{"id":4,"result":{}}', '{"method":"notifications/message"}', '{"id":50,"result":{}}', '{"id":5,"result":{}}'
        $s = @{ out = [System.IO.StringReader]::new($lines -join "`n"); pending = $null }
        Check 'reply by id' (Read-Reply $s 5 1000) $lines[3]
        Check 'end of stream' ($null -eq (Read-Reply $s 6 1000)) $true
        $echo = @(0, 1 | ForEach-Object { "{`"result`":{`"structuredContent`":{`"i`":$_}}}" })
        Check 'direct replies' (Test-Replies 'direct' 2 $echo) $true
        Check 'a missing reply' (Test-Replies 'direct' 3 $echo) $false
        Check 'run_code value' (Test-Replies 'runCode' 16 '{"result":{"structuredContent":{"value":16}}}') $true
        Check 'run_code error' (Test-Replies 'runCode' 16 '{"result":{"isError":true,"structuredContent":{"value":16}}}') $false
        $fields = { param($reply) (Reply-Fields $reply).Values -join ',' }
        $locked = '{"id":1,"result":{"isError":true,"content":[{"type":"text","text":"free text"}],"structuredContent":{"codemode":{"error":"CleanupFailed","run":{"status":"failed","cleanup":"unknown","error":{"code":"CleanupFailed","stage":"Probed","message":"free text"}}}}}}'
        Check 'fields of a refused run' (& $fields $locked) 'CleanupFailed,Probed,failed,unknown,,'
        $limited = '{"id":1,"result":{"isError":true,"structuredContent":{"codemode":{"error":"ResourceLimitExceeded","run":{"status":"failed","cleanup":"verified","error":{"stage":"Running","limit":{"kind":"js_time","observed":4000}}}}}}}'
        Check 'fields of a limit' (& $fields $limited) 'ResourceLimitExceeded,Running,failed,verified,js_time,4000'
        $gatewayLimit = '{"id":1,"result":{"isError":true,"structuredContent":{"codemode":{"error":"ResourceLimitExceeded","limit":{"kind":"host_response_bytes","observed":7}}}}}'
        Check 'fields of a Gateway limit' (& $fields $gatewayLimit) 'ResourceLimitExceeded,,,,host_response_bytes,7'
        Check 'fields of no reply' (& $fields $null) 'NoReply,,,,,'
        Check 'fields of an RPC error' (& $fields '{"id":1,"error":{"code":-32603,"message":"free text"}}') 'RpcError,,,,,'
        Check 'stop at CleanupFailed' (Test-Stop (Reply-Fields $locked) 0) $true
        Check 'stop at a lock' (Test-Stop (Reply-Fields $limited) 1) $true
        Check 'no stop at another failure' (Test-Stop (Reply-Fields $limited) 0) $false
        Check 'no stop after a pass' (Test-Stop $null 0) $false
        $free = @{ version = '0.3.1'; locksLeft = 0 }
        Check 'no Latency stop without a lock' ($null -eq (Latency-Stop $null @($free))) $true
        Check 'Latency stop at a lock' (Latency-Stop $null @($free, @{ version = '0.4.0'; locksLeft = 1 })) 'a lock left by 0.4.0'
        Check 'Latency keeps its own reason' (Latency-Stop 'CleanupFailed at x' @(@{ version = '0.4.0'; locksLeft = 1 })) 'CleanupFailed at x'
        $with = @{ image = 'codemode-worker.exe' }
        Check 'sampling complete' (Sampler-Check 'Completed' 0 @($with)).ok $true
        foreach ($bad in @(@('Running', 0, $with), @('Completed', 1, $with), @('Completed', $null, $with), @('Completed', 0, @{ image = 'pwsh.exe' }))) {
            Check "sampling incomplete: $($bad[0]) $($bad[1]) $($bad[2].image)" (Sampler-Check $bad[0] $bad[1] @($bad[2])).ok $false
        }
        Use-Accounting
        $denied = $true
        # No process has an ID this high: an open that finds none is not a refusal.
        Check 'a gone process' "$([PerfEffect.Job]::OpenQuery(0x7FFFFFF0, [ref]$denied)) $denied" '0 False'
        $whole = Cell-Stats @(3, 4) @(1, 1) 2
        Check 'a complete cell' "$($whole.complete) $($whole.runCode.p95) $($whole.added.p50)" 'True 4 2'
        $cut = Cell-Stats @(3) @(1, 1) 2
        Check 'an incomplete cell' "$($cut.complete) $($null -eq $cut.runCode -and $null -eq $cut.direct -and $null -eq $cut.added)" 'False True'
        Check 'start and end cost' (Run-Cost 16500.5) 1500.5
        # Process 11 of a.exe ends in the second phase: its last row adds only CPU time.
        $columns = 'time', 'pid', 'created', 'image', 'alive', 'privateBytes', 'workingSet', 'peakCommit', 'peakWorkingSet', 'cpuMs'
        $samples = @('1,10,1,a.exe,1,10,1,15,2,100', '1,11,1,a.exe,1,20,2,25,3,50', '2,10,1,a.exe,1,25,9,30,10,130', '2,12,1,b.exe,1,7,7,8,8,5',
            '3,10,1,a.exe,1,5,5,30,10,200', '3,11,1,a.exe,0,0,0,0,0,80') | ConvertFrom-Csv -Header $columns
        $tagged = @(Add-Phases $samples @(@{ time = '1'; phase = 'idle-before' }, @{ time = '3'; phase = 'first' }))
        Check 'phase tags' (($tagged | ForEach-Object phase) -join ' ') 'idle-before idle-before idle-before idle-before first first'
        $phases = @(Phase-Peaks $tagged)
        $peaks = { param($phase) ($phase.images | ForEach-Object { $_.Values -join ',' }) -join ' ' }
        Check 'phases in order' (($phases | ForEach-Object { $_.phase }) -join ' ') 'idle-before first'
        Check 'peaks of the first phase' (& $peaks $phases[0]) 'a.exe,2,25,30,9,9,30,10,180 b.exe,1,7,7,7,7,8,8,5'
        Check 'peaks of the second phase' (& $peaks $phases[1]) 'a.exe,1,5,5,5,5,30,10,100'
        Use-Accounting
        # Raw values in 100 ns: the Job gained 90 ms, of which 30 ms were the script's own.
        $used = Cpu-Used @{ job = 1000000; own = 200000 } @{ job = 1900000; own = 500000 }
        Check 'CPU of the others' $used 60
        Check 'short-lived remainder' (Short-Lived $used @(40, 5)) 15
        Check 'remainder with none seen' (Short-Lived $used @()) 60
        $cpu = Cpu-Stats ([double[]](1..30))
        Check 'CPU mean and interval' "$($cpu.mean) $($cpu.low) $($cpu.high) $($cpu.p50) $($cpu.p95)" '15.5 12.213 18.787 15 29'
        $cpu = Cpu-Stats @(1, 2, [double]::PositiveInfinity)
        Check 'CPU with a failure' "$($cpu.mean) $($cpu.low) $($cpu.p50) $($cpu.failures)" 'failed failed 2 1'
        # Two sessions: a notification is skipped, and a stream that ends leaves its run without a reply.
        $fake = { param($text) @{ in = [System.IO.StringWriter]::new(); out = [System.IO.StringReader]::new($text); pending = $null } }
        $pair = @((& $fake (@('{"method":"notifications/message"}', '{"id":7,"result":{}}') -join "`n")), (& $fake ''))
        $both = @(Invoke-Together $pair @(@{ id = 7; line = 'a' }, @{ id = 8; line = 'b' }) 1000)
        Check 'replies together' "$($both[0].reply)|$($null -eq $both[1].reply)|$($null -eq $both[1].ms)" '{"id":7,"result":{}}|True|True'
        Check 'each request written' (($pair | ForEach-Object { $_.in.ToString().Trim() }) -join '') 'ab'
        $id = 2
        Check 'a direct session has no code form' @(New-Requests 'direct' 'nodelay' 2 ([ref]$id) $null).Count 2
        # The code form of each release, and the parallel script.
        $sent = { param($path, $async) $id = 2; (@(New-Requests $path 'delay500' 16 ([ref]$id) $async)[0].line | ConvertFrom-Json).params.arguments }
        $old = & $sent 'runCode' $false
        Check 'v0.3.1 code' $old.code "let ok = 0; for (let i = 0; i < 16; i++) { if (tools.call('delay500', 'echo', { i }).structuredContent.i === i) ok++; } ok"
        Check 'v0.3.1 arguments' $old.PSObject.Properties.Name 'code'
        $new = & $sent 'runCode' $true
        Check 'v0.4.0 code' $new.code "let ok = 0; for (let i = 0; i < 16; i++) { if ((await tools.call('delay500', 'echo', { i })).structuredContent.i === i) ok++; } ok"
        Check 'v0.4.0 run limit' $new.timeout_seconds 20
        Check 'parallel code' (& $sent 'parallel' $true).code "const all = await Promise.all(Array.from({ length: 16 }, (_, i) => tools.call('delay500', 'echo', { i }))); all.filter((r, i) => r.structuredContent.i === i).length"
        Check 'parallel replies' (Test-Replies 'parallel' 16 '{"result":{"structuredContent":{"value":16}}}') $true
        $tools = '{"id":2,"result":{"tools":[{"name":"search_tools","inputSchema":{"properties":{}}},{"name":"run_code","inputSchema":{"properties":{"code":{}TIMEOUT}}}]}}'
        Check 'async run_code' (Test-AsyncRunCode $tools.Replace('TIMEOUT', ',"timeout_seconds":{}')) $true
        Check 'sync run_code' (Test-AsyncRunCode $tools.Replace('TIMEOUT', '')) $false
        Check 'turns of two' "$(Turn 1 @('a', 'b')) $(Turn 2 @('a', 'b')) $(Turn 3 @('a', 'b'))" 'a b b a a b'
        Check 'turns of one' "$(Turn 1 @('a')) $(Turn 2 @('a'))" 'a a'
        $lone = Lone-Stats @(3, 4) @(5, 7) 2
        Check 'a complete lone cell' "$($lone.complete) $($lone.runCode.p50) $($lone.runCode.p95) $($lone.cpuMs.mean)" 'True 3 4 6'
        Check 'an incomplete lone cell' $($null -eq (Lone-Stats @(3) @(5) 2).cpuMs) $true
        Check 'under the real state' (Test-Under 'C:\u\.Local-Codemode\x' @('C:\u\.local-codemode')) $true
        Check 'the real state itself' (Test-Under 'C:\u\.local-codemode' @('C:\u\.local-codemode')) $true
        Check 'a sibling of the real state' (Test-Under 'C:\u\.local-codemode-x' @('C:\u\.local-codemode')) $false
        $sides = @(@{ version = 'a'; session = @{ async = $false } }, @{ version = 'b'; session = @{ async = $true } })
        $items = @(New-Items $sides)
        $named = { param($list) ($list | ForEach-Object { "$($_.cell)/$($_.path)/$($_.side.version)" }) -join ' ' }
        Check 'items of one cell' (& $named $items[0..2]) 'nodelay-1/direct/ nodelay-1/runCode/a nodelay-1/runCode/b'
        Check 'items of two releases' "$($items.Count) $(& $named $items[-1])" '13 delay500-16-parallel/parallel/b'
        Check 'items of v0.3.1 alone' @(New-Items @($sides[0])).Count 8
        # Direct takes 1 ms, release a 11 ms, release b 3 ms, CPU twice that; the parallel cell has no direct pair.
        foreach ($item in $items) { $ms = if (-not $item.side) { 1 } elseif ($item.side.version -eq 'a') { 11 } else { 3 }; foreach ($n in 1, 2) { $item.ms.Add($ms); $item.cpu.Add(2 * $ms) } }
        $table = @(Cell-Table $items ([ordered]@{ nodelay = 0; delay500 = 500 }) 2)
        Check 'table rows' $table.Count 9
        Check 'added per release' "$($table[0].version) $($table[0].added.p50) $($table[1].version) $($table[1].added.p50)" 'a 10 b 2'
        Check 'added CPU per release' "$($table[0].cpuMs.direct.mean) $($table[0].cpuMs.added.mean) $($table[1].cpuMs.added.mean) $($table[1].cpuMs.added.low)" '2 20 4 4'
        Check 'parallel row' "$($table[-1].cell) $($table[-1].delayMs) $($table[-1].runCode.p50) $($table[-1].cpuMs.mean) $($table[-1].Contains('added'))" 'delay500-16-parallel 500 3 6 False'

        # Arm files: what each arm allows, denies, sets and registers.
        $Root = Join-Path $here 'selftest-root'
        $Scale = 8
        foreach ($Arm in 'O', 'G', 'Native') {
            $files = Arm-Files
            $allow = $files.settings.permissions.allow; $deny = $files.settings.permissions.deny
            $registered = if ($Arm -eq 'G') { $files.gateway.servers } else { $files.mcp.mcpServers }
            Check "$Arm servers" (@($files.mcp.mcpServers.Keys) -join ' ') $(if ($Arm -eq 'G') { 'codemode' } else { 's1 s2 s3 s4 s5 s6 s7 s8' })
            Check "$Arm shifts" (@($registered.Values | ForEach-Object { $_.args -join ' ' }) -join ',') ((0..7 | ForEach-Object { "--shift $_" }) -join ',')
            Check "$Arm allows ToolSearch" ('ToolSearch' -in $allow) $true
            Check "$Arm code tools" "$('REPL' -in $allow) $('Poll' -in $allow) $('REPL' -in $deny) $('Poll' -in $deny)" $(if ($Arm -eq 'Native') { 'True True False False' } else { 'False False True True' })
            Check "$Arm denies Bash" ('Bash' -in $deny) $true
            Check "$Arm code mode variable" $files.environment.Contains('$env:CLAUDE_CODE_EXPERIMENTAL_CODE_MODE = "1"') ($Arm -eq 'Native')
            Check "$Arm environment" ($files.environment.StartsWith('$env:DISABLE_AUTOUPDATER = "1"; $env:CLAUDE_CODE_DISABLE_CLAUDE_MDS = "1"; $env:ENABLE_CLAUDEAI_MCP_SERVERS = "false"; Remove-Item Env:ENABLE_TOOL_SEARCH, Env:MAX_MCP_OUTPUT_TOKENS, Env:CLAUDE_CODE_EFFORT_LEVEL')) $true
            Check "$Arm denies the built-in artifacts server" ('mcp__claude-artifacts' -in $deny) $true
        }
        # S3: nothing but the servers, the code tools and the code mode variable differs between the arms.
        $shared = @(foreach ($Arm in 'O', 'G', 'Native') {
                $files = Arm-Files
                $settings = $files.settings
                $settings.permissions.allow = @($settings.permissions.allow | Where-Object { $_ -notmatch '^(mcp__.*|REPL|Poll)$' })
                $settings.permissions.deny = @($settings.permissions.deny | Where-Object { $_ -notin 'REPL', 'Poll' })
                (ConvertTo-Json $settings -Depth 6 -Compress) + (@($files.environment -split '; ' | Where-Object { $_ -notmatch 'CODE_MODE' }) -join '; ')
            })
        Check 'the same settings in every arm' @($shared | Sort-Object -Unique).Count 1
        Check 'a full model ID, no alias' "$(Model-Id 'claude-opus-5-6') $(Model-Id 'opus') $(Model-Id 'Claude-Opus-5-6') $(Model-Id 'claude-opus-5-6[1m]')" 'True False False False'
        Check 'no tool of the deny list is one an arm allows' @($spec.claudeDeny | Where-Object { $_ -in 'ToolSearch', 'REPL', 'Poll' }).Count 0
        $Model = 'm'; $Effort = 'high'
        $line = Launch-Line 'D:\r u\1' 'D:\r u\1\work' 'x'
        # As typed into the pane, inside the quotes of -Command each quote is doubled.
        Check 'the S3 launch' $line.Contains("-Mode Contain -Out ''D:\r u\1'' -- tether --timeout 900 -- claude --strict-mcp-config --mcp-config ''D:\r u\1\mcp.json'' --setting-sources project --settings ''D:\r u\1\settings.json'' --permission-mode dontAsk --model ''m'' --effort ''high''; exit `$LASTEXITCODE'; Set-Content") $true
        Check 'one Job name per run directory' "$((Job-Name 'D:\a') -eq (Job-Name 'd:\A\')) $((Job-Name 'D:\a') -eq (Job-Name 'D:\b'))" 'True False'

        # S8.3's n from pilot spreads: two runs per cell at e^(7±s/√2) have the pooled s.
        $pilotRows = { param($s) foreach ($a in 'G', 'Native') { foreach ($t in 'T1', 'T3', 'T7') { foreach ($sign in -1, 1) {
                        [pscustomobject]@{ stage = 'pilot'; status = 'ok'; arm = $a; task = $t; tokens = [pscustomobject]@{ total = [Math]::Exp(7 + $sign * $s / [Math]::Sqrt(2)) } } } } } }
        Check 'n at the floor, between and at the cap' ((0, 0.12, 0.2 | ForEach-Object { (Main-Size @(& $pilotRows $_) 'T1', 'T3', 'T7').n }) -join ' ') '20 49 70'
        Check 's of the pilot' ([Math]::Round((Main-Size @(& $pilotRows 0.12) 'T1', 'T3', 'T7').s, 4)) 0.12
        $counts = { param($order) ($order | Group-Object { "$($_.arm)" } | Sort-Object Name | ForEach-Object { "$($_.Name) $($_.Count)" }) -join ', ' }
        $cellCounts = { param($order) @($order | Group-Object { "$($_.arm) $($_.task)" } | ForEach-Object Count | Sort-Object -Unique) -join ' ' }
        $pilotOrder = @(Block-Order @(Pilot-Blocks 'T1', 'T3', 'T7' 2) 7)
        Check 'pilot: 18 runs, each cell twice' "$($pilotOrder.Count) $(& $cellCounts $pilotOrder)" '18 2'
        foreach ($n in 20, 49, 70) {
            $main = @(Block-Order @(Main-Blocks $n 'T1', 'T3', 'T7') 7)
            Check "main of n $n" "$($main.Count): $(& $counts $main)" "$(6 * $n + 60): G $(3 * $n), Native $(3 * $n), O 60"
            Check "O cells of n $n" (@($main | Where-Object { $_.arm -eq 'O' } | Group-Object { $_.task } | ForEach-Object Count | Sort-Object -Unique) -join ' ') 20
            Check "positions and blocks of n $n" "$($main[0].position) $($main[-1].position) $($main[-1].block)" "1 $(6 * $n + 60) $n"
        }
        $written = { param($seed) (Block-Order @(Main-Blocks 20 'T1', 'T3', 'T7') $seed | ForEach-Object { "$($_.arm)$($_.task)" }) -join ' ' }
        Check 'same seed, same blocks' (& $written 3) (& $written 3)
        Check 'another seed, another order' ((& $written 3) -eq (& $written 4)) $false

        # The end of a session.
        $said = { param($id, $stop) @{ type = 'assistant'; message = @{ id = $id; stop_reason = $stop; content = @() } } | ConvertTo-Json -Depth 6 -Compress }
        $result = { param($text) @{ type = 'user'; message = @{ content = @(@{ type = 'tool_result'; content = $text }) } } | ConvertTo-Json -Depth 6 -Compress }
        $result1 = & $result 'ok'
        $arrived = @{ type = 'attachment'; attachment = @{ type = 'poll_events'; envelopes = @('<event nonce="x" kind="repl-eval" at="t" eval="1" status="settled">') } } | ConvertTo-Json -Depth 6 -Compress
        Check 'an ended turn' (Session-State @($result1, (& $said 'm2' 'end_turn'))) 'done'
        Check 'a tool call in flight' "$(Session-State @(& $said 'm1' 'tool_use'))" ''
        $running = @((& $said 'm1' 'tool_use'), (& $result '(dispatched #1)'), (& $said 'm2' 'end_turn'))
        Check 'an ended turn with code still running' "$(Session-State $running)" ''
        Check 'the code result starts another turn' "$(Session-State ($running + $arrived))" ''
        Check 'and that turn ends the session' (Session-State ($running + $arrived + (& $said 'm3' 'end_turn'))) 'done'
        $error1 = @{ type = 'assistant'; isApiErrorMessage = $true; message = @{ id = 'e'; stop_reason = 'stop_sequence'; content = @() } } | ConvertTo-Json -Depth 6 -Compress
        Check 'an API error' (Session-State ($running + $error1)) 'done'
        Check 'the request limit' (Session-State @(1..40 | ForEach-Object { & $said "m$_" 'tool_use' })) 'limit'
        $virtual = { param($id) @{ type = 'assistant'; isVirtual = $true; message = @{ id = $id; stop_reason = 'tool_use'; content = @() } } | ConvertTo-Json -Depth 6 -Compress }
        Check 'a virtual entry is no request' "$(Session-State @(1..40 | ForEach-Object { & $virtual "v$_" }))" ''
        Check 'and no turn that goes on' (Session-State @((& $said 'm1' 'end_turn'), (& $virtual 'v1'))) 'done'
        'self-test passed'
    }
    'Config' { Write-Config $HostName $Out (Join-Path $Out 'work') }
    'Codex' {
        $def = $spec.tasks | Where-Object id -eq $Task
        if (-not $def) { Fail "unknown task $Task" }
        $batch = Assert-Ready 'codex'
        $work = New-RunDir
        Write-Config 'codex' $Out $work | Out-Null
        $extra = Load (Join-Path $Out 'codex-args.json')
        $argv = @('--timeout', "$deadline", '--', 'codex', 'exec', '--json', '--ephemeral', '--ignore-user-config', '--ignore-rules',
            '--skip-git-repo-check', '--sandbox', 'read-only', '-C', $work) + $extra + @($def.prompt.Replace('{N}', "$Scale"))
        $meta = Base-Meta 'codex' $batch
        $meta.arguments = $argv
        $psi = [System.Diagnostics.ProcessStartInfo]::new('tether')
        foreach ($a in $argv) { $psi.ArgumentList.Add($a) }
        $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.UseShellExecute = $false
        $proc = [System.Diagnostics.Process]::new(); $proc.StartInfo = $psi
        $null = $proc.Start()
        $meta.start = Now
        try {
            $stderr = $proc.StandardError.ReadToEndAsync()
            # S7: each stdout line is stamped as it is read, on this thread, independent of any wait.
            $events = [System.IO.StreamWriter]::new((Join-Path $Out 'events.jsonl'))
            while ($null -ne ($line = $proc.StandardOutput.ReadLine())) {
                $events.WriteLine((@{ t = (Now); line = $line } | ConvertTo-Json -Compress))
            }
            $events.Close()
            $proc.WaitForExit()
            $meta.end = Now
        } catch {
            if (-not $proc.HasExited) { $proc.Kill($true) }
            Stop-Batch "runner error in $Task position $Position"; Fail "runner error: $_; batch stopped" 3
        }
        $meta.exit = $proc.ExitCode
        Set-Content -Encoding utf8NoBOM (Join-Path $Out 'stderr.txt') $stderr.Result
        Finish $Out $meta
    }
    'Order' {
        if (-not $Out) { Fail 'Order needs -Out' }
        if (Test-Path $Out) { Fail 'an order is recorded once; -Out exists' }
        $null = Assert-Ready 'claude'
        $batch = Load (Join-Path $Root 'batch.json')
        $tasks = @($spec.pilot.tasks)
        if ($Pilot) {
            $rows = @(Get-ChildItem -Recurse -File -Filter row.json $Pilot | ForEach-Object { Load $_.FullName })
            $size = Main-Size $rows $tasks
            $plan = [ordered]@{ stage = 'main'; seed = $Seed; s = $size.s; n = $size.n }
            $blocks = @(Main-Blocks $size.n $tasks)
        } else {
            $plan = [ordered]@{ stage = 'pilot'; seed = $Seed }
            $blocks = @(Pilot-Blocks $tasks $spec.pilot.repetitions)
        }
        # One stage keeps one version, model and effort (S2), so every run is checked against these.
        $plan += [ordered]@{ scale = $spec.pilot.scale; hostVersion = $batch.hostVersion; model = $batch.model; effort = $batch.effort
            taskFileHash = (Hash $taskFile); rows = @(Block-Order $blocks $Seed) }
        Save $plan $Out
        "order written: $($plan.stage), $($plan.rows.Count) runs$(if ($Pilot) { ", s $([Math]::Round($plan.s, 4)), n $($plan.n)" })"
    }
    'Claude' {
        if (-not $Pane -or -not $OrderFile -or -not $Position -or -not $Out) { Fail 'Claude runs need -OrderFile, -Position, -Out and -Pane' }
        $batchId = Assert-Ready 'claude'
        $batch = Load (Join-Path $Root 'batch.json')
        $plan = Load $OrderFile
        $row = $plan.rows | Where-Object position -eq $Position
        if (-not $row) { Fail "the order has no position $Position" }
        foreach ($name in 'hostVersion', 'model', 'effort') { if ($batch.$name -ne $plan.$name) { Fail "BLOCKED: the batch's $name differs from the order's" } }
        if (((& claude --version) -join ' ') -ne $batch.hostVersion) { Fail "BLOCKED: claude --version differs from the batch's" }
        if ((Hash $taskFile) -ne $plan.taskFileHash) { Fail 'BLOCKED: the task file changed since the order was written' }
        $Arm = $row.arm; $Task = $row.task; $Scale = $plan.scale; $Model = $batch.model; $Effort = $batch.effort
        $def = $spec.tasks | Where-Object id -eq $Task
        $work = New-RunDir
        $launch = Write-Config 'claude' $Out $work
        $armHashes = [ordered]@{ mcp = (Hash (Join-Path $Out 'mcp.json')); settings = (Hash (Join-Path $Out 'settings.json'))
            gateway = $(if (Via-Gateway) { Hash (Join-Path $Root 'settings.json') }) }
        $checked = $batch.checked.$Arm
        if ($checked -and (ConvertTo-Json $checked -Compress) -ne (ConvertTo-Json $armHashes -Compress)) {
            Stop-Batch "BLOCKED $($Arm): arm files changed"; Fail "BLOCKED: the files of arm $Arm differ from the checked ones; batch stopped" 3
        }
        $meta = Base-Meta 'claude' $batchId
        $meta += [ordered]@{ model = $Model; effort = $Effort; stage = $plan.stage; seed = $plan.seed; arguments = $launch; stopped = $false }
        Use-Accounting
        herdr pane run $Pane $launch | Out-Null
        $contain = $null
        foreach ($i in 1..120) {
            try { $contain = Load (Join-Path $Out 'contain.json') } catch { }
            if ($contain) { break }
            Start-Sleep -Milliseconds 500
        }
        if (-not $contain) { Stop-Batch "no session for $Task position $Position"; Fail 'BLOCKED: the Claude Code session did not start; batch stopped' 3 }
        $meta.start = Now
        $transcript = $null; $sampler = $null
        try {
            $job = [PerfEffect.Job]::Open((Job-Name $Out))
            $denied = $false
            $harness = @(foreach ($processId in $contain.wrapperPid, $contain.commandPid) { [PerfEffect.Job]::OpenQuery($processId, [ref]$denied) })
            $sampler = Start-JobSampler $job $Out 100
            if (-not $checked) {
                # S3: the lead runs /mcp, /permissions and /context in the pane, then creates precheck.ok (or
                # precheck.fail). This session gets no prompt, so no run carries the check's cost.
                $ok = Join-Path $Out 'precheck.ok'; $bad = Join-Path $Out 'precheck.fail'
                $waited = 0
                while (-not (Test-Path $ok) -and -not (Test-Path $bad) -and $waited -lt 600) { Start-Sleep 1; $waited++ }
                if (-not (Test-Path $ok)) { $meta.blocked = 'pre-run check did not pass' }
            } elseif (-not (Wait-Images $job $(if (Via-Gateway) { 'codemode-gateway' } else { 'codemode-synth-server' }) $(if (Via-Gateway) { 1 } else { $Scale }) 120)) {
                $meta.blocked = 'the session did not start its MCP servers'
            } else {
                Start-Sleep $idleSeconds
                # S7: one accounting snapshot when the prompt is sent.
                $own = ($harness | ForEach-Object { [PerfEffect.Job]::Times($_)[1] } | Measure-Object -Sum).Sum
                Save ([ordered]@{ time = (Now); cpuMs = [PerfEffect.Job]::Accounting($job)[0] / 10000.0; harnessCpuMs = $own / 10000.0 }) (Join-Path $Out 'prompt.json')
                herdr pane run $Pane $def.prompt.Replace('{N}', "$Scale") | Out-Null
                $projects = Join-Path $HOME ('.claude\projects\' + ($work -replace '[^A-Za-z0-9]', '-'))
                $state = $null
                while (-not $state -and (Get-Process -Id $contain.commandPid -ErrorAction Ignore)) {
                    Start-Sleep 2
                    if (-not $transcript) { $transcript = Get-ChildItem -ErrorAction Ignore (Join-Path $projects '*.jsonl') | Sort-Object LastWriteTime | Select-Object -Last 1 -ExpandProperty FullName; continue }
                    $state = Session-State @(Get-Content $transcript)
                }
                if ($state -eq 'limit') { $meta.stopped = $true; $meta.limit = "$maxRequests model requests" }
            }
            if ($meta.blocked) { $meta.stopped = $true }
            # A finished session ends with /exit (exit 0); a limit or a block interrupts it.
            if ($meta.stopped) { herdr pane send-keys $Pane ctrl+c ctrl+c | Out-Null } else { herdr pane run $Pane '/exit' | Out-Null }
            $exitFile = Join-Path $Out 'exit.txt'
            foreach ($i in 1..60) { if (Test-Path $exitFile) { break }; Start-Sleep 1 }
            $meta.exit = if (Test-Path $exitFile) { [int](Get-Content -Raw $exitFile).Trim() } else { $meta.stopped = $true; -1 }
        } catch {
            Stop-Batch "runner error in $Task position $Position"; Fail "runner error: $_; batch stopped" 3
        } finally {
            if ($sampler) {
                # A few more ticks, so that the ended processes get their last row.
                Start-Sleep -Milliseconds 300
                Stop-Sampler $sampler
            }
        }
        $meta.end = Now
        $meta.sampler = [ordered]@{ state = "$($sampler.job.State)"; refused = ($sampler.job | Receive-Job -ErrorAction Ignore) }
        # S7: a metric the source cannot give is not available.
        if ($meta.sampler.state -ne 'Completed' -or $meta.sampler.refused -ne 0) { Rename-Item (Join-Path $Out 'memory.csv') 'memory.incomplete.csv' }
        if ($meta.blocked) { Save $meta (Join-Path $Out 'run.json'); Stop-Batch "BLOCKED $Arm $($Task): $($meta.blocked)"; Fail "BLOCKED: $($meta.blocked); batch stopped" 3 }
        if (-not $checked) {
            if ($meta.exit -ne 0) { Stop-Batch "pre-run check session of $Arm exit $($meta.exit)"; Fail "the check session ended with exit $($meta.exit); batch stopped" 3 }
            $batch.checked | Add-Member -NotePropertyName $Arm -NotePropertyValue $armHashes
            Save $batch (Join-Path $Root 'batch.json')
            return "arm $Arm checked for this batch; run position $Position again with a new -Out"
        }
        if (-not $transcript) { Save $meta (Join-Path $Out 'run.json'); Stop-Batch "no transcript for $Task position $Position"; Fail 'no transcript found; batch stopped' 3 }
        Copy-Item $transcript (Join-Path $Out 'transcript.jsonl'); $meta.transcript = 'transcript.jsonl'
        Finish $Out $meta
    }
    'Contain' {
        if (-not $Out -or -not $Command) { Fail 'Contain needs -Out and a command after --' }
        New-Item -ItemType Directory -Force $Out | Out-Null
        Use-Accounting
        # No limits and no breakaway: the Job only counts the wrapper and everything it starts.
        $job = [PerfEffect.Job]::Create((Job-Name $Out))
        [PerfEffect.Job]::AssignSelf($job)
        $psi = [System.Diagnostics.ProcessStartInfo]::new($Command[0])
        foreach ($a in $Command | Select-Object -Skip 1) { $psi.ArgumentList.Add($a) }
        $psi.UseShellExecute = $false
        $child = [System.Diagnostics.Process]::Start($psi)
        # The handle keeps the child's times readable after its exit.
        $handle = $child.Handle
        Save ([ordered]@{ wrapperPid = $PID; commandPid = $child.Id }) (Join-Path $Out 'contain.json')
        $child.WaitForExit()
        # The harness's own CPU time, start-up included, as the Job counts it (S7).
        $own = [PerfEffect.Job]::Times([PerfEffect.Job]::Self())[1] + [PerfEffect.Job]::Times($handle)[1]
        Save ([ordered]@{ wrapperPid = $PID; cpuMs = [PerfEffect.Job]::Accounting($job)[0] / 10000.0; harnessCpuMs = $own / 10000.0
                peakCommit = [PerfEffect.Job]::PeakCommit($job) }) (Join-Path $Out 'job.json')
        exit $child.ExitCode
    }
}
