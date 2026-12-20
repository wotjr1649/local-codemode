# ctrlc-probe (spec R9, plan task 8): a fixed, childless synthetic helper that shows how one console Ctrl-C reaches a command run directly
# and the same command run under tether. The owner starts it twice with the commands of the task 8 report and presses Ctrl-C once.
# tether is the owner's private supervisor; another supervisor that enforces the timeout and reports the process-tree exit may stand in, with the command adapted by the person running it.
# What it does: takes one marker directory (an empty, fresh directory directly under .local/tmp/ named with the fixed prefix),
# creates the synthetic resource.tmp there, writes self.json (its process ID and creation time as UTC ticks), then ready, and waits at most 30 s.
# One Ctrl-C is seen through a C# CancelKeyPress handler (a volatile flag, Cancel true) that the main loop polls every 200 ms.
# On the flag it writes received, runs the cleanup and exits with the Ctrl-C code; after 30 s without a signal it writes expired, runs the same
# cleanup and exits with the expiry code. The cleanup waits 1 s, deletes resource.tmp, checks that it is gone and only then writes cleaned.
# PowerShell also processes the same Ctrl-C and may unwind the pipeline into the finally block: that path sees the same flag and runs the same cleanup.
# What it does not do: create any process, run anything it is given, or write outside the marker directory.
#Requires -Version 7
param([string]$MarkerDir)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# Dedicated exit codes, outside {0, 1, 124, 125, 126, 137, 0xC000013A}.
$CodeCtrlC = 41
$CodeExpired = 42
$CodeFailed = 43
$Prefix = 'ctrlc-probe-'
$SelfLimitMs = 30000
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path

function Test-MarkerDir([string]$Path) {
    try {
        if ([string]::IsNullOrWhiteSpace($Path) -or -not [IO.Path]::IsPathRooted($Path)) { return $false }
        $full = [IO.Path]::GetFullPath($Path).TrimEnd('\')
        $tmp = [IO.Path]::GetFullPath((Join-Path $Root '.local\tmp')).TrimEnd('\')
        if (-not [string]::Equals([IO.Path]::GetDirectoryName($full), $tmp, [StringComparison]::OrdinalIgnoreCase)) { return $false }
        if (-not [IO.Path]::GetFileName($full).StartsWith($Prefix, [StringComparison]::Ordinal)) { return $false }
        $info = [IO.DirectoryInfo]::new($full)
        if (-not $info.Exists -or ($info.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $false }
        -not [bool]([IO.Directory]::EnumerateFileSystemEntries($full) | Select-Object -First 1)
    } catch { $false }
}
if (-not (Test-MarkerDir $MarkerDir)) {
    [Console]::Error.WriteLine('ctrlc-probe: refused (the marker directory must be a new, empty directory directly under .local/tmp/ with the prefix ' + $Prefix + '); nothing was created.')
    exit $CodeFailed
}
$Dir = [IO.Path]::GetFullPath($MarkerDir).TrimEnd('\')
$Resource = [IO.Path]::Combine($Dir, 'resource.tmp')
$script:Armed = $false

Add-Type -TypeDefinition @'
namespace CtrlcProbe {
    public static class Hook {
        // CancelKeyPress runs on a thread-pool thread, so the flag is volatile.
        private static volatile bool seen;
        public static bool Seen { get { return seen; } }
        public static void Install() {
            System.Console.CancelKeyPress += delegate (object sender, System.ConsoleCancelEventArgs e) { e.Cancel = true; seen = true; };
        }
    }
}
'@

function Set-Marker([string]$Name) { [IO.File]::WriteAllText([IO.Path]::Combine($Dir, $Name), '') }

# The one cleanup, used by every path. It ends the process: cleaned is written only after resource.tmp is verified gone.
# Plain .NET calls only: it can run while PowerShell is unwinding after the console Ctrl-C.
function Complete-Probe([string]$Outcome, [int]$Code) {
    $ok = $Outcome -cne 'failed'
    if ($ok) { try { Set-Marker $Outcome } catch { $ok = $false } }
    [Threading.Thread]::Sleep(1000)
    try { [IO.File]::Delete($Resource) } catch { $ok = $false }
    if ([IO.File]::Exists($Resource)) { $ok = $false }
    if ($ok) { try { Set-Marker 'cleaned' } catch { $ok = $false } }
    [Environment]::Exit($(if ($ok) { $Code } else { $CodeFailed }))
}

# Reached from finally when the try block did not end the process: the same Ctrl-C unwound the pipeline (the flag may be set a moment later), or an error.
function Complete-Unwound {
    if ($script:Armed) {
        $until = [DateTime]::UtcNow.AddMilliseconds(1000)
        while (-not [CtrlcProbe.Hook]::Seen -and [DateTime]::UtcNow -lt $until) { [Threading.Thread]::Sleep(20) }
    }
    if ([CtrlcProbe.Hook]::Seen) { Complete-Probe 'received' $CodeCtrlC }
    Complete-Probe 'failed' $CodeFailed
}

try {
    [CtrlcProbe.Hook]::Install()
    [IO.File]::WriteAllText($Resource, 'synthetic resource')
    $ticks = (Get-Process -Id $PID).StartTime.ToUniversalTime().Ticks
    [IO.File]::WriteAllText([IO.Path]::Combine($Dir, 'self.json'), ('{{"pid":{0},"start_ticks_utc":{1}}}' -f $PID, $ticks))
    Set-Marker 'ready'
    $script:Armed = $true
    $limit = [DateTime]::UtcNow.AddMilliseconds($SelfLimitMs)
    while (-not [CtrlcProbe.Hook]::Seen -and [DateTime]::UtcNow -lt $limit) { [Threading.Thread]::Sleep(200) }
    if ([CtrlcProbe.Hook]::Seen) { Complete-Probe 'received' $CodeCtrlC }
    Complete-Probe 'expired' $CodeExpired
} finally {
    Complete-Unwound
}
