# local-codemode installer (change p5-distribution, spec S6). ASCII only, Windows PowerShell 5.1 and PowerShell 7.
# Installs, updates or removes the build under the fixed root %LOCALAPPDATA%\local-codemode. There is no root
# parameter: the functions take the root as an argument so tests can dot-source this file and pass their own, and the
# script body runs only when the file is not dot-sourced.
# Exit codes: 0 ok, 1 error, 2 usage, 3 OS or core refused, 4 busy, 5 verification failed.
# Network (installer): only the "latest release" API URL and the asset URLs of the chosen release on github.com, each a
# GET with the fixed client name, each file capped. Provenance: gh makes its own requests. Nothing downloaded is ever
# evaluated as text; the downloaded install.ps1 is only copied, never run by this script.
param(
    [string]$Action = 'Install',
    [string]$Version,
    [string]$ReleaseJson,
    [switch]$NoProvenance,
    [switch]$Purge,
    [switch]$Yes
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Constants of the release (the repository and the workflow that signs its attestations).
$script:Owner = 'wotjr1649'
$script:Repo = 'local-codemode'
$script:SignerWorkflow = 'wotjr1649/local-codemode/.github/workflows/release.yml'
$script:ClientName = 'local-codemode-installer'
$script:MaxFileBytes = 64MB
# Redirects: the first GET keeps the exact API/asset URL rules; a redirect target must be https on one of these hosts, at most
# MaxRedirects redirects are followed, and every hop is checked before its request is made. NOTE: these GitHub asset hosts are
# NOT yet observed against a real release; they must be recorded from a real release in P5b (plan: release run).
$script:RedirectHosts = @('github.com', 'objects.githubusercontent.com', 'release-assets.githubusercontent.com', 'github-releases.githubusercontent.com')
$script:MaxRedirects = 5
# Child processes: stdout is read concurrently up to this many bytes (an overflow fails the call and kills the child),
# stderr is kept only up to NativeErrCap bytes (the rest is drained and dropped), all inside one absolute deadline.
$script:NativeOutCap = 65536
$script:NativeErrCap = 8192
# After a kill the runner waits at most this long in total (separate from the work deadline) for the child to exit and for both
# pipes to reach EOF; without that confirmation the result is NotReaped and no caller takes a destructive step.
$script:NativeReapMs = 2000
$script:Exes = @('codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe')
$script:Payloads = @('codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe', 'install.ps1')
# Members of the root this script may recover or remove (install.ps1.new is its own temporary name). child-not-reaped is the
# in-flight guard of a child process: created (create-new) before every child, deleted after a confirmed reap, left in place
# when the child is not confirmed stopped or this script dies meanwhile; no action ever removes a guard it did not just create.
$script:Members = @('staging', 'bin.old', 'bin', 'install.ps1', 'install.ps1.old', 'install.ps1.new', 'expected-version', 'child-not-reaped')
$script:NotReapedMarker = 'child-not-reaped'
$script:NotReapedLine = 'install.ps1: a child process could not be confirmed stopped; every file was left as it is; close Host sessions or restart Windows, then delete the file child-not-reaped in the install folder and run again.'
$script:NotReapedMarkerText = 'local-codemode: a child process could not be confirmed stopped; close Host sessions or restart Windows, then delete this file.'
$script:GuardLine = 'install.ps1: the guard file child-not-reaped in the install folder could not be created or removed; every file was left as it is; delete that file if it exists, then run again.'
# The root whose lock this run holds (set only while the lock is held); the child guard is created there.
$script:HeldRoot = $null
$script:UsageLine = 'install.ps1: usage: install.ps1 [-Action Install|Update|Uninstall] [-Version vX.Y.Z] [-ReleaseJson <file>] [-NoProvenance] [-Purge] [-Yes]'
$script:LF = [string][char]10
$script:CR = [string][char]13

# ---- Replaceable edges (tests replace these) ------------------------------------------------------------------------

function Write-Msg([string]$Text) { Write-Host $Text }
function Write-Err([string]$Text) { [Console]::Error.WriteLine($Text) }

# Called at fixed points of an install; a no-op here. Tests replace it to inject a failure or a simulated kill.
function Invoke-InstallerStep([string]$Name) { }

function Read-Confirmation([string]$Prompt) {
    $answer = Read-Host $Prompt
    return (($answer -ieq 'yes') -or ($answer -ieq 'y'))
}

# One GET with the fixed client name and no automatic redirect (tests replace this edge). Returns Code, Location and Stream:
# a redirect answer carries its Location header and no stream (its body is never read); a 200 carries the response stream.
function Invoke-HttpHop([string]$Url) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $req = [Net.HttpWebRequest]::Create($Url)
    $req.Method = 'GET'
    $req.UserAgent = $script:ClientName
    $req.AllowAutoRedirect = $false
    $req.Timeout = 60000
    $req.ReadWriteTimeout = 60000
    $resp = $req.GetResponse()
    $code = [int]$resp.StatusCode
    if (($code -ge 300) -and ($code -lt 400)) {
        $loc = [string]$resp.Headers['Location']
        $resp.Close()
        return @{ Code = $code; Location = $loc; Stream = $null }
    }
    return @{ Code = $code; Location = $null; Stream = $resp.GetResponseStream() }
}

# A GET that follows redirects by hand; returns the response stream (the caller caps and disposes it). Every hop is checked
# before its request: the first URL by Test-AllowedUrl, a redirect target by Test-RedirectTarget; at most MaxRedirects hops.
function Invoke-HttpGet([string]$Url) {
    $current = $Url
    $followed = 0
    while ($true) {
        if ($followed -eq 0) {
            if (-not (Test-AllowedUrl $current)) { Stop-Install 5 'url_refused' 'not an allowed release URL' }
        } elseif (-not (Test-RedirectTarget $current)) {
            Stop-Install 5 'redirect_refused' 'a redirect target is not an allowed asset host'
        }
        $hop = Invoke-HttpHop $current
        $code = [int]$hop['Code']
        if ($code -eq 200) { return ,($hop['Stream']) }
        if ($null -ne $hop['Stream']) { $hop['Stream'].Dispose() }
        if (-not (@(301, 302, 303, 307, 308) -contains $code)) { Stop-Install 1 'download_failed' 'unexpected status' }
        if ($followed -ge $script:MaxRedirects) { Stop-Install 5 'redirect_refused' 'too many redirects' }
        $followed++
        $current = [string]$hop['Location']
    }
}

# gh on the path, or $null.
function Find-Gh {
    $cmd = Get-Command -Name 'gh' -CommandType Application -ErrorAction SilentlyContinue
    if ($null -eq $cmd) { return $null }
    return @($cmd)[0].Source
}

# gh attestation verify for one file; returns the runner result (Exit, NotReaped). gh makes its own requests with the user's credentials.
function Invoke-GhVerify([string]$Gh, [string]$File, [string]$RepoSlug, [string]$Signer) {
    return (Invoke-Native $Gh @('attestation', 'verify', $File, '--repo', $RepoSlug, '--signer-workflow', $Signer) 180 0)
}

# Processes whose image lies under the directory: objects with Name and Id.
function Get-ImageProcesses([string]$BinDir) {
    $prefix = $BinDir.TrimEnd('\') + '\'
    $found = @()
    try {
        foreach ($p in @(Get-CimInstance -ClassName Win32_Process -Property ProcessId, Name, ExecutablePath)) {
            $path = $p.ExecutablePath
            if ($path -and $path.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
                $found += [pscustomobject]@{ Name = [string]$p.Name; Id = [int]$p.ProcessId }
            }
        }
    } catch {
        Stop-Install 1 'process_list_failed' 'cannot list processes'
    }
    return $found
}

# The version of the installed Gateway, or $null when it is missing or does not answer.
function Get-InstalledVersion([string]$BinDir) {
    $exe = [IO.Path]::Combine($BinDir, 'codemode-gateway.exe')
    if (-not (Test-Entry $exe)) { return $null }
    if (Test-Reparse $exe) { return $null }
    $r = $null
    try {
        $r = Invoke-GuardedChild { Invoke-Native $exe @('version') 15 $script:NativeOutCap }
    } catch {
        # A stop of this script (guard, unconfirmed child) and a simulated kill pass; any other failure reads as "missing".
        if ((Test-Killed $_) -or ($null -ne (Get-ExceptionData $_.Exception 'ExitCode'))) { throw }
        return $null
    }
    if ($r.Exit -ne 0) { return $null }
    $t = ([string]$r.Out).Trim()
    if ($t -cmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { return $t }
    return $null
}

# The staged core's own "doctor --json" (no Worker, no file written). Returns Exit, Out, Err.
function Invoke-StagedCore([string]$CoreExe) {
    return (Invoke-Native $CoreExe @('doctor', '--json') 30 $script:NativeOutCap)
}

# The new Gateway's setup command. Returns Exit, Out, Err.
function Invoke-GatewaySetup([string]$GatewayExe) {
    return (Invoke-Native $GatewayExe @('setup') 60 $script:NativeOutCap)
}

# ---- Small helpers ---------------------------------------------------------------------------------------------------

function ConvertTo-ArgText([string]$Text) {
    if ($Text.Length -gt 0 -and $Text -notmatch '[\s"]') { return $Text }
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append([char]34)
    $slashes = 0
    foreach ($c in $Text.ToCharArray()) {
        if ($c -eq [char]92) {
            $slashes++
        } elseif ($c -eq [char]34) {
            [void]$sb.Append([char]92, ($slashes * 2 + 1))
            [void]$sb.Append([char]34)
            $slashes = 0
        } else {
            if ($slashes -gt 0) { [void]$sb.Append([char]92, $slashes) }
            $slashes = 0
            [void]$sb.Append($c)
        }
    }
    if ($slashes -gt 0) { [void]$sb.Append([char]92, ($slashes * 2)) }
    [void]$sb.Append([char]34)
    return $sb.ToString()
}

# True only when the pipe is confirmed at EOF before the shared reap deadline: a stream whose last read returned 0 bytes. A
# completed read with a positive count is not EOF: its bytes are discarded (nothing is kept) and the stream is read again with
# the same buffer until a 0-byte read. A faulted, canceled, timed-out or unreadable stream is not confirmed. Task is the last
# read (completed or pending) or $null; Eof says the main loop already saw the 0-byte read.
function Confirm-PipeEof($Task, $Stream, $Buf, [bool]$Eof, $Sw, [long]$LimitMs) {
    if ($Eof) { return $true }
    if (($null -eq $Stream) -or ($null -eq $Buf)) { return $false }
    $t = $Task
    while ($true) {
        if ($null -eq $t) {
            if ($Sw.ElapsedMilliseconds -ge $LimitMs) { return $false }
            try { $t = $Stream.ReadAsync($Buf, 0, $Buf.Length) } catch { return $false }
        }
        if (-not $t.IsCompleted) {
            $left = $LimitMs - $Sw.ElapsedMilliseconds
            if ($left -le 0) { return $false }
            try { [void]$t.Wait([int]$left) } catch { }
            if (-not $t.IsCompleted) { return $false }
        }
        if ($t.IsFaulted -or $t.IsCanceled) { return $false }
        if ([int]$t.Result -le 0) { return $true }
        $t = $null
    }
}

# Kills the direct child and confirms, inside ONE reap deadline of NativeReapMs, that it exited and that each pipe reached EOF
# (Confirm-PipeEof). Returns $false when either is not confirmed; "a read task completed" alone never confirms anything.
function Stop-NativeChild($P, $Ot, $So, $Ob, [bool]$OutEof, $Et, $Se, $Eb, [bool]$ErrEof) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try { $P.Kill() } catch { }
    $exited = $false
    try { $exited = $P.WaitForExit($script:NativeReapMs) } catch { $exited = $false }
    if (-not $exited) { return $false }
    if (-not (Confirm-PipeEof $Ot $So $Ob $OutEof $sw $script:NativeReapMs)) { return $false }
    if (-not (Confirm-PipeEof $Et $Se $Eb $ErrEof $sw $script:NativeReapMs)) { return $false }
    return $true
}

# Runs a native program with redirected streams (no shell) inside ONE absolute deadline of TimeoutSec seconds that covers the
# start, the output and the exit. Returns Exit, Out, Err. stdout is read while the child runs: at most OutCap bytes (OutCap 0
# discards stdout); stderr keeps at most NativeErrCap bytes and drops the rest. A timeout, an output over the cap or a pipe
# that stays open past the deadline kills the child and returns Exit -1 with empty Out and Err, never a successful empty output.
# After the kill the child must be seen to exit and both pipes must reach EOF within NativeReapMs; otherwise the result also
# carries NotReaped = $true (a descendant may still run) and the Process object is left undisposed so nothing blocks.
function Invoke-Native([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $limitMs = [long]$TimeoutSec * 1000
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $File
    $psi.Arguments = (@($ArgList | ForEach-Object { ConvertTo-ArgText ([string]$_) }) -join ' ')
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.WorkingDirectory = [IO.Path]::GetDirectoryName($File)
    $p = [System.Diagnostics.Process]::Start($psi)
    $abandon = $false
    $ot = $null
    $et = $null
    $so = $null
    $se = $null
    $ob = $null
    $eb = $null
    $oeof = $false
    $eeof = $false
    try {
        $so = $p.StandardOutput.BaseStream
        $se = $p.StandardError.BaseStream
        $ob = New-Object byte[] 8192
        $eb = New-Object byte[] 8192
        $p.StandardInput.Close()
        $outMem = New-Object System.IO.MemoryStream
        $errMem = New-Object System.IO.MemoryStream
        $ot = $so.ReadAsync($ob, 0, $ob.Length)
        $et = $se.ReadAsync($eb, 0, $eb.Length)
        $bad = $false
        while ((-not $bad) -and (($null -ne $ot) -or ($null -ne $et))) {
            $left = $limitMs - $sw.ElapsedMilliseconds
            if ($left -le 0) { $bad = $true; break }
            $waitFor = @()
            if ($null -ne $ot) { $waitFor += $ot }
            if ($null -ne $et) { $waitFor += $et }
            [void][System.Threading.Tasks.Task]::WaitAny([System.Threading.Tasks.Task[]]$waitFor, [int][Math]::Min($left, 100))
            if (($null -ne $ot) -and $ot.IsCompleted) {
                if ($ot.IsFaulted -or $ot.IsCanceled) { $bad = $true; break }
                $n = [int]$ot.Result
                if ($n -le 0) {
                    $ot = $null
                    $oeof = $true
                } else {
                    if ($OutCap -gt 0) {
                        if (($outMem.Length + $n) -gt $OutCap) { $bad = $true; break }
                        $outMem.Write($ob, 0, $n)
                    }
                    $ot = $so.ReadAsync($ob, 0, $ob.Length)
                }
            }
            if (($null -ne $et) -and $et.IsCompleted) {
                if ($et.IsFaulted -or $et.IsCanceled) { $bad = $true; break }
                $n = [int]$et.Result
                if ($n -le 0) {
                    $et = $null
                    $eeof = $true
                } else {
                    $room = $script:NativeErrCap - [int]$errMem.Length
                    if ($room -gt 0) { $errMem.Write($eb, 0, [Math]::Min($n, $room)) }
                    $et = $se.ReadAsync($eb, 0, $eb.Length)
                }
            }
        }
        if (-not $bad) {
            $left = $limitMs - $sw.ElapsedMilliseconds
            if (($left -le 0) -or (-not $p.WaitForExit([int][Math]::Min($left, 2000000000)))) { $bad = $true }
        }
        if ($bad) {
            # A pipe that a grandchild still holds keeps a read pending; closing it could block, so then the object is abandoned.
            if (-not (Stop-NativeChild $p $ot $so $ob $oeof $et $se $eb $eeof)) { $abandon = $true }
            return @{ Exit = -1; Out = ''; Err = ''; NotReaped = $abandon }
        }
        $exit = [int]$p.ExitCode
        return @{ Exit = $exit; Out = [Text.Encoding]::UTF8.GetString($outMem.ToArray()); Err = [Text.Encoding]::UTF8.GetString($errMem.ToArray()); NotReaped = $false }
    } catch {
        if (-not (Stop-NativeChild $p $ot $so $ob $oeof $et $se $eb $eeof)) {
            $abandon = $true
            return @{ Exit = -1; Out = ''; Err = ''; NotReaped = $true }
        }
        throw
    } finally {
        if (-not $abandon) { $p.Dispose() }
    }
}

# Stops the run with an exit code and a closed identifier (never a file content).
function Stop-Install([int]$Code, [string]$Id, [string]$Detail) {
    $text = $Id
    if ($Detail) { $text = $Id + ': ' + $Detail }
    $ex = New-Object System.Exception $text
    $ex.Data['ExitCode'] = $Code
    $ex.Data['Id'] = $Id
    throw $ex
}

# True when a runner result says a child could not be confirmed stopped.
function Test-NotReaped($Result) {
    return (($Result -is [hashtable]) -and $Result.ContainsKey('NotReaped') -and ($Result['NotReaped'] -eq $true))
}

# Refuses every action while the guard file exists (called right after the lock is taken, before recovery, swap or any delete).
# Nothing is touched; this script never removes a guard it did not create in the same child call: the user deletes it after
# the child is gone.
function Assert-NoChildMarker([string]$Root) {
    if (Test-Entry (Join-Member $Root $script:NotReapedMarker)) {
        Write-Err $script:NotReapedLine
        Stop-Install 3 'child_not_reaped'
    }
}

# The fixed failure for an unconfirmed child: exit 3, no value echoed. The guard file stays where it is (it was created before
# the child started); NoCleanup tells the rollback handler to leave every file where it is; every later action refuses until
# the user deletes the guard.
function Stop-NotReaped {
    Write-Err $script:NotReapedLine
    $ex = New-Object System.Exception 'child_not_reaped'
    $ex.Data['ExitCode'] = 3
    $ex.Data['Id'] = 'child_not_reaped'
    $ex.Data['NoCleanup'] = $true
    throw $ex
}

# The fixed failure for a guard that cannot be created or removed: exit 3, NoCleanup, no value or path echoed.
function Stop-GuardFailed {
    Write-Err $script:GuardLine
    $ex = New-Object System.Exception 'child_guard_failed'
    $ex.Data['ExitCode'] = 3
    $ex.Data['Id'] = 'child_guard_failed'
    $ex.Data['NoCleanup'] = $true
    throw $ex
}

# Creates <root>\child-not-reaped with create-new semantics (one fixed ASCII line) in the root whose lock this run holds, and
# returns its path. An existing entry of any kind (file, directory, link) makes the create fail and is never opened, followed
# or overwritten; any failure stops the run before a child is started.
function New-ChildGuard {
    $root = $script:HeldRoot
    if ([string]::IsNullOrEmpty($root)) { Stop-GuardFailed }
    $path = Join-Member $root $script:NotReapedMarker
    $created = $false
    $failed = $false
    $fs = $null
    try {
        $fs = New-Object System.IO.FileStream($path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        $created = $true
        $bytes = [Text.Encoding]::ASCII.GetBytes($script:NotReapedMarkerText + $script:LF)
        $fs.Write($bytes, 0, $bytes.Length)
        $fs.Flush()
    } catch {
        $failed = $true
    } finally {
        if ($null -ne $fs) { try { $fs.Dispose() } catch { $failed = $true } }
    }
    if ($failed) {
        # Only our own just-created file is removed (best effort); a guard that stays only blocks the next action.
        if ($created) { try { [IO.File]::Delete($path) } catch { } }
        Stop-GuardFailed
    }
    return $path
}

# Deletes the guard this call created (the exact path New-ChildGuard returned) after a confirmed reap; a failed delete leaves it
# and stops the run.
function Remove-ChildGuard([string]$Path) {
    try { [IO.File]::Delete($Path) } catch { Stop-GuardFailed }
}

# Runs one child call inside the in-flight guard: the guard is created before the child starts (a failure stops the run with
# no child started), deleted after a confirmed reap (a normal result, an ordinary failure or a thrown error), and left in place
# when the result says NotReaped (the run then stops with Stop-NotReaped) or when the run is killed meanwhile (a simulated
# kill passes untouched). ChildBlock returns the runner result.
function Invoke-GuardedChild([scriptblock]$ChildBlock) {
    $guardPath = New-ChildGuard
    $guardResult = $null
    try {
        $guardResult = & $ChildBlock
    } catch {
        if (Test-Killed $_) { throw }
        Remove-ChildGuard $guardPath
        throw
    }
    if (Test-NotReaped $guardResult) { Stop-NotReaped }
    Remove-ChildGuard $guardPath
    return $guardResult
}

function Get-ExceptionData($Ex, [string]$Key) {
    $e = $Ex
    while ($null -ne $e) {
        if ($e.Data.Contains($Key)) { return $e.Data[$Key] }
        $e = $e.InnerException
    }
    return $null
}

# A simulated kill (tests only) carries Data['SimulatedKill']; it passes every handler untouched, like a killed process.
function Test-Killed($ErrorRecord) {
    return ($null -ne (Get-ExceptionData $ErrorRecord.Exception 'SimulatedKill'))
}

function Get-Prop($Obj, [string]$Name) {
    if ($null -eq $Obj) { return $null }
    $p = $Obj.PSObject.Properties[$Name]
    if ($null -eq $p) { return $null }
    return $p.Value
}

function Get-InstallRoot {
    $base = $env:LOCALAPPDATA
    if ([string]::IsNullOrEmpty($base)) { Stop-Install 1 'no_local_app_data' 'LOCALAPPDATA is not set' }
    return [IO.Path]::Combine($base, 'local-codemode')
}

function Join-Member([string]$Root, [string]$Name) { return [IO.Path]::Combine($Root, $Name) }

# -1 when the path does not exist (a dangling link counts as existing), else the attribute bits.
function Get-EntryAttributes([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return -1 }
    return [int]$item.Attributes
}
function Test-Entry([string]$Path) { return ((Get-EntryAttributes $Path) -ge 0) }
function Test-Reparse([string]$Path) {
    $a = Get-EntryAttributes $Path
    return (($a -ge 0) -and (($a -band 0x400) -ne 0))
}
function Test-Directory([string]$Path) {
    $a = Get-EntryAttributes $Path
    return (($a -ge 0) -and (($a -band 0x10) -ne 0))
}

function Get-FileSha256([string]$Path) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $fs = [IO.File]::OpenRead($Path)
        try { $bytes = $sha.ComputeHash($fs) } finally { $fs.Dispose() }
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

# ---- Reparse rule and deletion ---------------------------------------------------------------------------------------

# Refuses (reparse_refused) when anything in the tree is a reparse point; deletes nothing.
function Assert-NoReparseTree([string]$Path) {
    $a = Get-EntryAttributes $Path
    if ($a -lt 0) { return }
    if (($a -band 0x400) -ne 0) { Stop-Install 1 'reparse_refused' ([IO.Path]::GetFileName($Path)) }
    if (($a -band 0x10) -ne 0) {
        foreach ($child in [IO.Directory]::GetFileSystemEntries($Path)) { Assert-NoReparseTree $child }
    }
}

# Deletes a file or a directory tree bottom-up and non-following: a reparse point is refused before anything below it
# is touched, and a link itself is never deleted.
function Remove-TreeSafe([string]$Path) {
    $a = Get-EntryAttributes $Path
    if ($a -lt 0) { return }
    if (($a -band 0x400) -ne 0) { Stop-Install 1 'reparse_refused' ([IO.Path]::GetFileName($Path)) }
    if (($a -band 0x10) -ne 0) {
        foreach ($child in [IO.Directory]::GetFileSystemEntries($Path)) { Remove-TreeSafe $child }
        [IO.Directory]::Delete($Path, $false)
    } else {
        if (($a -band 1) -ne 0) { [IO.File]::SetAttributes($Path, [IO.FileAttributes]::Normal) }
        [IO.File]::Delete($Path)
    }
}

# The layout this script itself creates: bin and bin.old hold only the three executables, staging holds bin and dl.
# Anything else is an unknown member: it is kept and the removal stops with a fixed error.
function Assert-KnownLayout([string]$Path, [string]$Kind) {
    if (-not (Test-Entry $Path)) { return }
    if (-not (Test-Directory $Path)) { Stop-Install 1 'unknown_member' ([IO.Path]::GetFileName($Path)) }
    foreach ($entry in [IO.Directory]::GetFileSystemEntries($Path)) {
        $name = [IO.Path]::GetFileName($entry)
        $isDir = Test-Directory $entry
        $known = $false
        if ($Kind -eq 'bin') {
            $known = ($script:Exes -contains $name) -and (-not $isDir)
        } elseif ($Kind -eq 'dl') {
            $known = (@('install.ps1', 'SHA256SUMS') -contains $name) -and (-not $isDir)
        } else {
            if ($isDir -and ($name -ieq 'bin')) { Assert-KnownLayout $entry 'bin'; $known = $true }
            elseif ($isDir -and ($name -ieq 'dl')) { Assert-KnownLayout $entry 'dl'; $known = $true }
        }
        if (-not $known) { Stop-Install 1 'unknown_member' ([IO.Path]::GetFileName($Path) + '\' + $name) }
    }
}

# Checks that one named member of the root can be removed: no link anywhere inside it, no unknown entry. Deletes nothing.
function Assert-Removable([string]$Root, [string]$Name) {
    $path = Join-Member $Root $Name
    if (-not (Test-Entry $path)) { return }
    Assert-NoReparseTree $path
    if (($Name -eq 'bin') -or ($Name -eq 'bin.old')) { Assert-KnownLayout $path 'bin' }
    elseif ($Name -eq 'staging') { Assert-KnownLayout $path 'staging' }
    elseif (Test-Directory $path) { Stop-Install 1 'unknown_member' $Name }
}

# Removes one named member of the root (never through a link, never an unknown entry).
function Remove-Member([string]$Root, [string]$Name) {
    $path = Join-Member $Root $Name
    if (-not (Test-Entry $path)) { return }
    Assert-Removable $Root $Name
    Remove-TreeSafe $path
}

function Move-Member([string]$From, [string]$To) {
    if (Test-Directory $From) { [IO.Directory]::Move($From, $To) } else { [IO.File]::Move($From, $To) }
}

# The reparse rule for the root and every named member (and the lock file), before anything is deleted.
function Assert-NoReparseMembers([string]$Root) {
    if (Test-Reparse $Root) { Stop-Install 1 'reparse_refused' 'root' }
    foreach ($name in ($script:Members + @('install.lock'))) {
        if (Test-Reparse (Join-Member $Root $name)) { Stop-Install 1 'reparse_refused' $name }
    }
}

# ---- Lock ------------------------------------------------------------------------------------------------------------

function Test-IsIOException($Ex) {
    $e = $Ex
    while ($null -ne $e) {
        if ($e -is [System.IO.IOException]) { return $true }
        $e = $e.InnerException
    }
    return $false
}

# install.lock opened with no sharing and held by the returned stream; a second holder exits 4.
function Open-InstallLock([string]$Root) {
    $path = Join-Member $Root 'install.lock'
    if (Test-Reparse $path) { Stop-Install 1 'reparse_refused' 'install.lock' }
    try {
        $fs = New-Object System.IO.FileStream($path, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    } catch {
        if (Test-IsIOException $_.Exception) { Stop-Install 4 'busy' 'another install.ps1 run holds the lock' }
        throw
    }
    return ,$fs
}

# ---- Network edges ---------------------------------------------------------------------------------------------------

function Get-AssetUrl([string]$Ver, [string]$Name) {
    return ('https://github.com/' + $script:Owner + '/' + $script:Repo + '/releases/download/v' + $Ver + '/' + $Name)
}

# Only two URL forms are ever requested first: the latest-release API URL and the asset URLs of one release.
function Test-AllowedUrl([string]$Url) {
    $api = 'https://api.github.com/repos/' + $script:Owner + '/' + $script:Repo + '/releases/latest'
    if ($Url -ceq $api) { return $true }
    $prefix = 'https://github.com/' + $script:Owner + '/' + $script:Repo + '/releases/download/v'
    if (-not $Url.StartsWith($prefix, [StringComparison]::Ordinal)) { return $false }
    $rest = $Url.Substring($prefix.Length)
    return ($rest -cmatch '^[0-9]+\.[0-9]+\.[0-9]+/(codemode-gateway\.exe|codemode\.exe|codemode-worker\.exe|install\.ps1|SHA256SUMS)$')
}

# A redirect target: an absolute https URL with no user info and the default port, on one of the recorded asset hosts. A
# relative or malformed Location is refused.
function Test-RedirectTarget([string]$Location) {
    if ([string]::IsNullOrEmpty($Location)) { return $false }
    $u = $null
    if (-not [Uri]::TryCreate($Location, [UriKind]::Absolute, [ref]$u)) { return $false }
    if ($u.Scheme -cne 'https') { return $false }
    if (-not [string]::IsNullOrEmpty($u.UserInfo)) { return $false }
    if (-not $u.IsDefaultPort) { return $false }
    return ($script:RedirectHosts -ccontains $u.Host)
}

# Copies a stream to a sink and stops with exit 5 when it exceeds the cap. Returns the byte count.
function Copy-StreamCapped($In, $Out, [long]$Cap) {
    $buf = New-Object byte[] 81920
    $total = [long]0
    while ($true) {
        $n = $In.Read($buf, 0, $buf.Length)
        if ($n -le 0) { break }
        $total += $n
        if ($total -gt $Cap) { Stop-Install 5 'oversize' 'a download exceeds the size cap' }
        $Out.Write($buf, 0, $n)
    }
    return $total
}

function Save-Remote([string]$Url, [string]$Dest) {
    if (-not (Test-AllowedUrl $Url)) { Stop-Install 5 'url_refused' 'not an allowed release URL' }
    try {
        $in = Invoke-HttpGet $Url
        try {
            $out = [IO.File]::Create($Dest)
            try { [void](Copy-StreamCapped $in $out $script:MaxFileBytes) } finally { $out.Dispose() }
        } finally {
            $in.Dispose()
        }
    } catch {
        if ($null -ne (Get-ExceptionData $_.Exception 'ExitCode')) { throw }
        Stop-Install 1 'download_failed' ([IO.Path]::GetFileName($Dest))
    }
}

function Get-RemoteText([string]$Url) {
    if (-not (Test-AllowedUrl $Url)) { Stop-Install 5 'url_refused' 'not an allowed release URL' }
    try {
        $in = Invoke-HttpGet $Url
        try {
            $ms = New-Object System.IO.MemoryStream
            [void](Copy-StreamCapped $in $ms $script:MaxFileBytes)
            return [Text.Encoding]::UTF8.GetString($ms.ToArray())
        } finally {
            $in.Dispose()
        }
    } catch {
        if ($null -ne (Get-ExceptionData $_.Exception 'ExitCode')) { throw }
        Stop-Install 1 'download_failed' 'latest release'
    }
}

function Copy-LocalFile([string]$Source, [string]$Dest) {
    if (-not [IO.File]::Exists($Source)) { Stop-Install 5 'release_json_invalid' 'a path entry is not a file' }
    if ((New-Object System.IO.FileInfo $Source).Length -gt $script:MaxFileBytes) { Stop-Install 5 'oversize' 'a file exceeds the size cap' }
    [IO.File]::Copy($Source, $Dest, $true)
}

function Get-LatestTag {
    $url = 'https://api.github.com/repos/' + $script:Owner + '/' + $script:Repo + '/releases/latest'
    $text = Get-RemoteText $url
    try { $o = $text | ConvertFrom-Json } catch { Stop-Install 1 'latest_unreadable' 'the release answer is not JSON' }
    $tag = Get-Prop $o 'tag_name'
    if (($tag -isnot [string]) -or ($tag -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+$')) { Stop-Install 1 'latest_unreadable' 'no usable tag' }
    return $tag
}

# ---- release.json and SHA256SUMS -------------------------------------------------------------------------------------

function Test-Keys($Obj, [string[]]$Expected) {
    if (($null -eq $Obj) -or ($Obj -isnot [System.Management.Automation.PSCustomObject])) { return $false }
    $names = @($Obj.PSObject.Properties | ForEach-Object { $_.Name } | Sort-Object)
    $want = @($Expected | Sort-Object)
    return (($names -join ',') -ceq ($want -join ','))
}

# Strict reader of S1's release.json: exactly version and the four payload entries, each url or (smoke copy) path plus
# a lowercase sha256; every url is the exact asset URL of that version. Returns Version, Kind, Assets.
function Read-ReleaseManifest([string]$Path) {
    if (-not [IO.File]::Exists($Path)) { Stop-Install 1 'release_json_missing' 'the -ReleaseJson file does not exist' }
    if ((New-Object System.IO.FileInfo $Path).Length -gt 1048576) { Stop-Install 5 'release_json_invalid' 'too large' }
    try { $o = [IO.File]::ReadAllText($Path) | ConvertFrom-Json } catch { Stop-Install 5 'release_json_invalid' 'not JSON' }
    if (-not (Test-Keys $o @('version', 'assets'))) { Stop-Install 5 'release_json_invalid' 'members' }
    $ver = $o.version
    if (($ver -isnot [string]) -or ($ver -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+$')) { Stop-Install 5 'release_json_invalid' 'version' }
    if (-not (Test-Keys $o.assets $script:Payloads)) { Stop-Install 5 'release_json_invalid' 'assets' }
    $kind = $null
    $assets = @{}
    foreach ($name in $script:Payloads) {
        $entry = Get-Prop $o.assets $name
        $hasUrl = ($null -ne $entry) -and ($null -ne $entry.PSObject.Properties['url'])
        $field = 'path'
        if ($hasUrl) { $field = 'url' }
        if (-not (Test-Keys $entry @($field, 'sha256'))) { Stop-Install 5 'release_json_invalid' ('entry ' + $name) }
        if ($null -eq $kind) { $kind = $field } elseif ($kind -ne $field) { Stop-Install 5 'release_json_invalid' 'mixed url and path' }
        $sha = $entry.sha256
        if (($sha -isnot [string]) -or ($sha -cnotmatch '^[0-9a-f]{64}$')) { Stop-Install 5 'release_json_invalid' ('sha256 of ' + $name) }
        $value = $entry.$field
        if ($value -isnot [string]) { Stop-Install 5 'release_json_invalid' ($field + ' of ' + $name) }
        if ($field -eq 'url') {
            if ($value -cne (Get-AssetUrl $ver $name)) { Stop-Install 5 'release_json_invalid' ('url of ' + $name) }
            $assets[$name] = @{ Url = $value; Path = $null; Sha256 = $sha }
        } else {
            if (-not [IO.Path]::IsPathRooted($value)) { Stop-Install 5 'release_json_invalid' ('path of ' + $name) }
            $assets[$name] = @{ Url = $null; Path = $value; Sha256 = $sha }
        }
    }
    return @{ Version = $ver; Kind = $kind; Assets = $assets }
}

# Strict SHA256SUMS reader: lines "<64 lowercase hex> *<name>" for exactly the four payloads, nothing else.
function ConvertFrom-Sums([byte[]]$Bytes) {
    foreach ($b in $Bytes) { if (($b -gt 127) -or ($b -eq 0)) { Stop-Install 5 'sums_malformed' 'characters' } }
    $text = [Text.Encoding]::ASCII.GetString($Bytes)
    if ($text.Length -eq 0) { Stop-Install 5 'sums_malformed' 'empty' }
    $lines = $text.Split([char]10)
    if ($lines[$lines.Length - 1].Length -eq 0) { $lines = $lines[0..($lines.Length - 2)] }
    $map = @{}
    foreach ($raw in $lines) {
        $line = $raw
        if ($line.EndsWith($script:CR)) { $line = $line.Substring(0, $line.Length - 1) }
        if (-not ($line -cmatch '^([0-9a-f]{64}) \*([A-Za-z0-9._-]+)$')) { Stop-Install 5 'sums_malformed' 'line' }
        $hash = $Matches[1]
        $name = $Matches[2]
        if (-not ($script:Payloads -ccontains $name)) { Stop-Install 5 'sums_malformed' 'extra line' }
        if ($map.ContainsKey($name)) { Stop-Install 5 'sums_malformed' 'duplicate line' }
        $map[$name] = $hash
    }
    foreach ($name in $script:Payloads) {
        if (-not $map.ContainsKey($name)) { Stop-Install 5 'sums_malformed' 'missing line' }
    }
    return $map
}

# ---- Install and Update ----------------------------------------------------------------------------------------------

# Automatic recovery by state (spec S6 step 2). An ambiguous pair stops the run and deletes nothing.
function Invoke-Recovery([string]$Root) {
    $bin = Join-Member $Root 'bin'
    $binOld = Join-Member $Root 'bin.old'
    $script1 = Join-Member $Root 'install.ps1'
    $scriptOld = Join-Member $Root 'install.ps1.old'
    $ambiguous = @()
    Assert-Removable $Root 'staging'
    Assert-Removable $Root 'install.ps1.new'
    if ((Test-Entry $bin) -and (Test-Entry $binOld)) { $ambiguous += @('bin', 'bin.old') }
    if ((Test-Entry $script1) -and (Test-Entry $scriptOld)) { $ambiguous += @('install.ps1', 'install.ps1.old') }
    if ($ambiguous.Count -gt 0) { Stop-Install 1 'recovery_ambiguous' ($ambiguous -join ', ') }
    if ((-not (Test-Entry $bin)) -and (Test-Entry $binOld)) {
        Move-Member $binOld $bin
        Write-Msg 'restored bin from bin.old (an earlier run was interrupted)'
    }
    if ((-not (Test-Entry $script1)) -and (Test-Entry $scriptOld)) {
        Move-Member $scriptOld $script1
        Write-Msg 'restored install.ps1 from install.ps1.old (an earlier run was interrupted)'
    }
    Remove-Member $Root 'staging'
    Remove-Member $Root 'install.ps1.new'
}

function Save-Payloads([string]$Root, $Manifest, [string]$Ver) {
    $stBin = [IO.Path]::Combine($Root, 'staging', 'bin')
    $stDl = [IO.Path]::Combine($Root, 'staging', 'dl')
    $dest = @{}
    foreach ($n in $script:Exes) { $dest[$n] = Join-Member $stBin $n }
    $dest['install.ps1'] = Join-Member $stDl 'install.ps1'
    $dest['SHA256SUMS'] = Join-Member $stDl 'SHA256SUMS'
    if (($null -ne $Manifest) -and ($Manifest.Kind -eq 'path')) {
        $dir = $null
        foreach ($n in $script:Payloads) {
            $src = $Manifest.Assets[$n].Path
            $d = [IO.Path]::GetDirectoryName($src)
            if ($null -eq $dir) { $dir = $d }
            elseif ($d -ine $dir) { Stop-Install 5 'release_json_invalid' 'path entries differ in directory' }
            Copy-LocalFile $src $dest[$n]
        }
        Copy-LocalFile (Join-Member $dir 'SHA256SUMS') $dest['SHA256SUMS']
    } else {
        foreach ($n in ($script:Payloads + @('SHA256SUMS'))) {
            $url = Get-AssetUrl $Ver $n
            if (($null -ne $Manifest) -and ($n -ne 'SHA256SUMS')) { $url = $Manifest.Assets[$n].Url }
            Save-Remote $url $dest[$n]
        }
    }
    return $dest
}

function Assert-PayloadHashes($Dest, $Manifest) {
    $sums = ConvertFrom-Sums ([IO.File]::ReadAllBytes($Dest['SHA256SUMS']))
    foreach ($n in $script:Payloads) {
        $h = Get-FileSha256 $Dest[$n]
        if ($h -cne $sums[$n]) { Stop-Install 5 'hash_mismatch' $n }
        if (($null -ne $Manifest) -and ($h -cne $Manifest.Assets[$n].Sha256)) { Stop-Install 5 'hash_mismatch' ($n + ' (release.json)') }
    }
}

function Assert-Provenance($Dest, $Manifest, [bool]$SkipProvenance) {
    $slug = $script:Owner + '/' + $script:Repo
    if ($null -ne $Manifest) {
        Write-Msg 'provenance: the hashes pinned by -ReleaseJson are the anchor; gh was not run'
        return
    }
    if ($SkipProvenance) {
        Write-Msg 'provenance NOT verified (-NoProvenance given); only the SHA256SUMS hashes were checked'
        return
    }
    $gh = Find-Gh
    if ($null -eq $gh) {
        Write-Msg 'provenance NOT verified: gh (GitHub CLI) was not found; only the SHA256SUMS hashes were checked.'
        Write-Msg ('To verify, install gh and run for each downloaded file: gh attestation verify <file> --repo ' + $slug + ' --signer-workflow ' + $script:SignerWorkflow)
        return
    }
    foreach ($n in $script:Payloads) {
        $gv = Invoke-GuardedChild { Invoke-GhVerify $gh $Dest[$n] $slug $script:SignerWorkflow }
        if ([int]$gv.Exit -ne 0) {
            Write-Err 'install.ps1: provenance verification failed. If gh is not logged in or is too old, run "gh auth login" or update gh; to continue on the hashes alone, use -NoProvenance.'
            Stop-Install 5 'provenance_failed' $n
        }
    }
}

# The closed sets of the core's osCheck (the Gateway's parse_os_check uses the same ones). A member that is absent, of another
# type or outside its set makes the whole reply bad; no value of the reply is ever echoed.
$script:OsPrechecks = @('os_too_old', 'arch_not_x64', 'os_unreadable')
$script:OsProbes = @('ready', 'skipped', 'MissingCapability')
$script:OsHints = @('install_latest_cumulative_update')

function Test-OsCheckMember($Obj, [string]$Name, [string[]]$Closed, [bool]$NullOk) {
    $prop = $Obj.PSObject.Properties[$Name]
    if ($null -eq $prop) { return $false }
    $v = $prop.Value
    if ($null -eq $v) { return $NullOk }
    if ($v -isnot [string]) { return $false }
    return ($Closed -ccontains $v)
}

function Test-OsCheck($Os) {
    if (($null -eq $Os) -or ($Os -isnot [System.Management.Automation.PSCustomObject])) { return $false }
    return ((Test-OsCheckMember $Os 'precheck' $script:OsPrechecks $true) -and (Test-OsCheckMember $Os 'probe' $script:OsProbes $false) -and (Test-OsCheckMember $Os 'hint' $script:OsHints $true))
}

function Assert-StagedCore([string]$CoreExe) {
    $r = $null
    try {
        $r = Invoke-GuardedChild { Invoke-StagedCore $CoreExe }
    } catch {
        # A stop of this script (guard, unconfirmed child) and a simulated kill pass; any other failure reads as "not runnable".
        if ((Test-Killed $_) -or ($null -ne (Get-ExceptionData $_.Exception 'ExitCode'))) { throw }
        $r = $null
    }
    $os = $null
    if ($null -ne $r) {
        try { $os = Get-Prop ($r.Out | ConvertFrom-Json) 'osCheck' } catch { $os = $null }
    }
    if (-not (Test-OsCheck $os)) {
        Write-Err 'install.ps1: the staged core could not be run or its reply could not be read; nothing was installed.'
        Stop-Install 3 'core_not_runnable'
    }
    $pre = $os.precheck
    $probe = $os.probe
    if (($null -eq $pre) -and ($probe -ceq 'ready')) { return }
    # An osCheck refusal: the readable sentence and the valid hint line are both built before the run stops.
    $lines = @()
    if ($null -ne $pre) {
        $lines += 'install.ps1: Windows 11 24H2 or later on x64 is required'
        $id = $pre
    } else {
        $lines += 'install.ps1: this PC did not pass the isolation support check'
        $id = $probe
    }
    if ($os.hint -ceq 'install_latest_cumulative_update') {
        $lines += 'install.ps1: hint: install the latest Windows cumulative update, restart, and run the installer again'
    }
    foreach ($line in $lines) { Write-Err $line }
    Stop-Install 3 'os_refused' $id
}

# Undoes a failed run before the commit point: restores bin and install.ps1 and removes only what this run created.
# A settings file is never touched.
function Undo-Install([string]$Root, $St) {
    $left = @()
    $bin = Join-Member $Root 'bin'
    $binOld = Join-Member $Root 'bin.old'
    $script1 = Join-Member $Root 'install.ps1'
    $scriptOld = Join-Member $Root 'install.ps1.old'
    if ($St.NewScript) {
        try { Remove-TreeSafe $script1 } catch { if (Test-Killed $_) { throw }; $left += 'install.ps1' }
    }
    if ($St.MovedScript) {
        try { Move-Member $scriptOld $script1 } catch { if (Test-Killed $_) { throw }; $left += 'install.ps1.old' }
    }
    if ($St.NewBin) {
        try { Remove-TreeSafe $bin } catch { if (Test-Killed $_) { throw }; $left += 'bin' }
    }
    if ($St.MovedBin) {
        try { Move-Member $binOld $bin } catch { if (Test-Killed $_) { throw }; $left += 'bin.old' }
    }
    if ($St.Tmp) {
        try { Remove-TreeSafe (Join-Member $Root 'install.ps1.new') } catch { if (Test-Killed $_) { throw }; $left += 'install.ps1.new' }
    }
    if ($St.Staging) {
        try { Remove-Member $Root 'staging' } catch { if (Test-Killed $_) { throw }; $left += 'staging' }
    }
    if ($left.Count -gt 0) {
        Write-Err ('install.ps1: rollback incomplete: ' + ($left -join ', '))
    } elseif ($St.MovedBin -or $St.NewBin -or $St.MovedScript -or $St.NewScript) {
        Write-Err 'install.ps1: rolled back; bin and install.ps1 are as before'
    }
}

function Invoke-InstallOrUpdate([string]$Root, [string]$Action, [string]$Version, [string]$ReleaseJson, [bool]$SkipProvenance) {
    $bin = Join-Member $Root 'bin'
    $binOld = Join-Member $Root 'bin.old'
    $script1 = Join-Member $Root 'install.ps1'
    $scriptOld = Join-Member $Root 'install.ps1.old'
    $staging = Join-Member $Root 'staging'

    Invoke-Recovery $Root

    $manifest = $null
    if ($ReleaseJson) {
        $manifest = Read-ReleaseManifest $ReleaseJson
        $tag = 'v' + $manifest.Version
        if ($Version -and ($Version -cne $tag)) { Stop-Install 2 'usage' '-Version differs from the -ReleaseJson version' }
    } elseif ($Version) {
        $tag = $Version
    } else {
        $tag = Get-LatestTag
    }
    $ver = $tag.Substring(1)

    if ($Action -eq 'Install') {
        $current = Get-InstalledVersion $bin
        if ($current -ceq $ver) {
            Write-Msg ('local-codemode ' + $ver + ' is already installed; nothing to do')
            return 0
        }
    }

    $st = @{ Staging = $false; MovedBin = $false; NewBin = $false; MovedScript = $false; NewScript = $false; Tmp = $false; Committed = $false }
    try {
        $st.Staging = $true
        [void][IO.Directory]::CreateDirectory([IO.Path]::Combine($staging, 'bin'))
        [void][IO.Directory]::CreateDirectory([IO.Path]::Combine($staging, 'dl'))
        $dest = Save-Payloads $Root $manifest $ver
        Assert-PayloadHashes $dest $manifest
        Assert-Provenance $dest $manifest $SkipProvenance
        Assert-StagedCore (Join-Member ([IO.Path]::Combine($staging, 'bin')) 'codemode.exe')
        Invoke-InstallerStep 'staged'

        # Swap: bin to bin.old, staging\bin to bin, the previous script to install.ps1.old. All kept until the commit.
        if (Test-Entry $bin) {
            Invoke-InstallerStep 'before-bin-old'
            Move-Member $bin $binOld
            $st.MovedBin = $true
            Invoke-InstallerStep 'after-bin-old'
        }
        Invoke-InstallerStep 'before-bin-new'
        Move-Member ([IO.Path]::Combine($staging, 'bin')) $bin
        $st.NewBin = $true
        Invoke-InstallerStep 'after-bin-new'
        if (Test-Entry $script1) {
            Invoke-InstallerStep 'before-script-old'
            Move-Member $script1 $scriptOld
            $st.MovedScript = $true
            Invoke-InstallerStep 'after-script-old'
        }

        # Setup of the new Gateway: nonzero exits restore the old build (an existing settings file is never changed).
        Invoke-InstallerStep 'before-setup'
        $setup = Invoke-GuardedChild { Invoke-GatewaySetup (Join-Member $bin 'codemode-gateway.exe') }
        $setupText = ([string]$setup.Out).Trim()
        if ($setupText.Length -gt 0 -and $setupText.Length -le 1000) { Write-Msg $setupText }
        $setupErr = ([string]$setup.Err).Trim()
        if ($setupErr.Length -gt 0 -and $setupErr.Length -le 1000) { Write-Err $setupErr }
        if ($setup.Exit -ne 0) {
            $code = 1
            if (($setup.Exit -ge 1) -and ($setup.Exit -le 5)) { $code = [int]$setup.Exit }
            Stop-Install $code 'setup_failed' ('exit ' + $setup.Exit)
        }
        Invoke-InstallerStep 'after-setup'

        # The new script under a temporary name, then renamed to install.ps1.
        Invoke-InstallerStep 'before-script-new'
        $tmp = Join-Member $Root 'install.ps1.new'
        $st.Tmp = $true
        [IO.File]::Copy($dest['install.ps1'], $tmp, $true)
        Move-Member $tmp $script1
        $st.Tmp = $false
        $st.NewScript = $true
        # Commit point: setup succeeded and the new install.ps1 is in place.
        $st.Committed = $true
    } catch {
        if (Test-Killed $_) { throw }
        if ((-not $st.Committed) -and ($null -eq (Get-ExceptionData $_.Exception 'NoCleanup'))) { Undo-Install $Root $st }
        throw
    }
    Invoke-InstallerStep 'after-script-new'

    # After the commit nothing is rolled back; a failed cleanup is reported as such.
    $incomplete = @()
    foreach ($member in @('install.ps1.old', 'staging', 'bin.old')) {
        try {
            Invoke-InstallerStep ('before-cleanup-' + $member)
            Remove-Member $Root $member
        } catch {
            if (Test-Killed $_) { throw }
            $incomplete += $member
        }
    }
    if ($incomplete.Count -gt 0) {
        Write-Msg ('local-codemode ' + $ver + ' installed, cleanup incomplete: ' + ($incomplete -join ', '))
    } else {
        Write-Msg ('local-codemode ' + $ver + ' installed')
    }
    return 0
}

# ---- Uninstall -------------------------------------------------------------------------------------------------------

function Invoke-Uninstall([string]$Root, [bool]$DoPurge, [bool]$Confirmed, $Ctx) {
    if (-not $DoPurge) {
        $members = @('bin', 'bin.old', 'staging', 'install.ps1', 'install.ps1.old', 'install.ps1.new', 'expected-version')
        foreach ($member in $members) { Assert-Removable $Root $member }
        foreach ($member in $members) { Remove-Member $Root $member }
        Write-Msg 'local-codemode uninstalled; settings, records and run directories were kept (use -Purge to remove them)'
        return 0
    }
    Write-Msg ('-Purge permanently deletes this directory and everything in it, including settings and records: ' + $Root)
    if (-not $Confirmed) {
        if (-not (Read-Confirmation 'Type yes to delete it')) {
            Write-Err 'install.ps1: purge cancelled; nothing was deleted'
            return 1
        }
    }
    Assert-NoReparseTree $Root
    Invoke-InstallerStep 'before-purge'
    foreach ($entry in [IO.Directory]::GetFileSystemEntries($Root)) {
        if ([IO.Path]::GetFileName($entry) -ieq 'install.lock') { continue }
        Remove-TreeSafe $entry
    }
    # Last: close the handle, then remove the lock and the empty root, each non-recursively.
    $Ctx.Lock.Dispose()
    $Ctx.Lock = $null
    Invoke-InstallerStep 'purge-gap'
    try {
        [IO.File]::Delete((Join-Member $Root 'install.lock'))
    } catch {
        Stop-Install 4 'purge_incomplete' 'install.lock is in use; nothing else was deleted'
    }
    try {
        [IO.Directory]::Delete($Root, $false)
    } catch {
        Stop-Install 1 'purge_incomplete' 'the root is not empty; nothing else was deleted'
    }
    Write-Msg 'local-codemode purged'
    return 0
}

# ---- Entry -----------------------------------------------------------------------------------------------------------

function Invoke-InstallerCore([string]$Root, [string]$Action, [string]$Version, [string]$ReleaseJson, [bool]$SkipProvenance, [bool]$DoPurge, [bool]$Confirmed) {
    $ctx = @{ Lock = $null }
    $heldBefore = $script:HeldRoot
    try {
        if (@('Install', 'Update', 'Uninstall') -cnotcontains $Action) { Stop-Install 2 'usage' '-Action is Install, Update or Uninstall' }
        if ($Version -and ($Version -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+$')) { Stop-Install 2 'usage' '-Version is vX.Y.Z' }
        if ($DoPurge -and ($Action -ne 'Uninstall')) { Stop-Install 2 'usage' '-Purge belongs to -Action Uninstall' }
        if (($Action -eq 'Uninstall') -and ($Version -or $ReleaseJson -or $SkipProvenance)) { Stop-Install 2 'usage' 'Uninstall takes no -Version, -ReleaseJson or -NoProvenance' }
        if (-not [IO.Path]::IsPathRooted($Root)) { Stop-Install 2 'usage' 'the root must be an absolute path' }
        $Root = [IO.Path]::GetFullPath($Root).TrimEnd('\')
        if (($Action -eq 'Uninstall') -and (-not (Test-Entry $Root))) {
            Write-Msg 'local-codemode is not installed; nothing to do'
            return 0
        }
        if (Test-Reparse $Root) { Stop-Install 1 'reparse_refused' 'root' }
        if ((Test-Entry $Root) -and (-not (Test-Directory $Root))) { Stop-Install 1 'root_not_directory' 'the root is not a directory' }
        if ($Action -ne 'Uninstall') { [void][IO.Directory]::CreateDirectory($Root) }
        $ctx.Lock = Open-InstallLock $Root
        Assert-NoReparseMembers $Root
        $script:HeldRoot = $Root
        # Step 1: an unconfirmed child of an earlier run stops every action before anything else is read or changed.
        Assert-NoChildMarker $Root
        # Step 2: no recovery or swap while a process runs from bin.
        $running = @(Get-ImageProcesses (Join-Member $Root 'bin'))
        if ($running.Count -gt 0) {
            foreach ($p in $running) { Write-Err ('install.ps1: running from bin: ' + $p.Name + ' (' + $p.Id + ')') }
            Write-Err 'install.ps1: close those Host sessions and run again'
            Stop-Install 4 'busy' 'a process runs from bin'
        }
        if ($Action -eq 'Uninstall') { return (Invoke-Uninstall $Root $DoPurge $Confirmed $ctx) }
        return (Invoke-InstallOrUpdate $Root $Action $Version $ReleaseJson $SkipProvenance)
    } catch {
        if (Test-Killed $_) { throw }
        $code = Get-ExceptionData $_.Exception 'ExitCode'
        if ($null -eq $code) {
            Write-Err ('install.ps1: unexpected error: ' + $_.Exception.Message)
            return 1
        }
        Write-Err ('install.ps1: ' + $_.Exception.Message)
        return [int]$code
    } finally {
        $script:HeldRoot = $heldBefore
        if ($null -ne $ctx.Lock) { $ctx.Lock.Dispose() }
    }
}

# Returns the exit code (the last value written to the pipeline).
function Invoke-Installer {
    param(
        [string]$Root,
        [string]$Action = 'Install',
        [string]$Version,
        [string]$ReleaseJson,
        [switch]$NoProvenance,
        [switch]$Purge,
        [switch]$Yes
    )
    # An undeclared argument lands in $args: usage error (exit 2) before any root lookup or action; the values are not printed.
    if (@($args).Count -gt 0) { Write-Err $script:UsageLine; return 2 }
    $out = @(Invoke-InstallerCore $Root $Action $Version $ReleaseJson ([bool]$NoProvenance) ([bool]$Purge) ([bool]$Yes))
    return [int]$out[$out.Count - 1]
}

if ($MyInvocation.InvocationName -ne '.') {
    # Same rule at the file entry (the param block has no CmdletBinding, so an undeclared argument is not rejected by binding).
    if (@($args).Count -gt 0) { Write-Err $script:UsageLine; exit 2 }
    $rootForRun = $null
    try { $rootForRun = Get-InstallRoot } catch { Write-Err 'install.ps1: LOCALAPPDATA is not set'; exit 1 }
    $exitCode = Invoke-Installer -Root $rootForRun -Action $Action -Version $Version -ReleaseJson $ReleaseJson -NoProvenance:$NoProvenance -Purge:$Purge -Yes:$Yes
    exit $exitCode
}
