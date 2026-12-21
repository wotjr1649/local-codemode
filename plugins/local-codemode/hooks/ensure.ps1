# local-codemode SessionStart hook body (change install-layout, spec S2). ASCII only, Windows PowerShell 5.1.
# Prints nothing on stdout and never fails the Host: it exits 0 and writes at most one fixed line to stderr.
# Order: (1) read and validate release.json beside the plugin; (2) stop when bin\current equals its version and bin\<V>
# holds the three executables; (3) stop when the guard child-not-reaped exists in the root; (4) obtain codemode.exe of
# release.json (production: the fixed GET of its url; the smoke copy: a local path) into a new LA\staging\hook-<random>
# directory, check its sha256 and run it as "codemode.exe install --release-json <the plugin's file>"; (5) remove that
# directory only after the child is confirmed gone, else delete nothing. A busy installer (exit 4, not an error) and an
# installer that left the guard behind also keep that directory.
# The hook takes no lock and never writes or removes the guard: only the installer does. The functions take the root as an argument so tests can dot-source this file; the body runs only when it is
# not dot-sourced.
param()
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:EnsOwner = 'wotjr1649'
$script:EnsRepo = 'local-codemode'
$script:EnsClientName = 'local-codemode-installer'
$script:EnsMaxFileBytes = 64MB
# Redirects: the first GET is the exact codemode.exe asset URL of release.json; a redirect target must be https on one of
# these hosts, at most EnsMaxRedirects redirects are followed, every hop is checked before its request.
$script:EnsRedirectHosts = @('github.com', 'objects.githubusercontent.com', 'release-assets.githubusercontent.com', 'github-releases.githubusercontent.com')
$script:EnsMaxRedirects = 5
# Child processes: stdout is read concurrently up to this many bytes (an overflow fails the call and kills the child);
# stderr is drained and dropped; everything runs inside one absolute deadline.
$script:EnsNativeOutCap = 65536
$script:EnsInstallerSec = 900
# After a kill the runner waits at most this long in total (separate from the work deadline) for the child to exit and for both
# pipes to reach EOF; without that confirmation the result carries NotReaped = $true and the hook deletes nothing.
$script:EnsReapMs = 2000
# The in-flight guard of codemode.exe (it creates it before every child and deletes it after a confirmed reap; this hook never
# writes or deletes it): while it exists in the root the hook stops before any state change.
$script:EnsMarker = 'child-not-reaped'
$script:EnsPayloads = @('codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe')
$script:EnsProblemLine = 'local-codemode hook: the install or update did not complete (see the README)'

# ---- Replaceable edges (tests replace these) ------------------------------------------------------------------------

function Write-EnsureErr([string]$Text) { [Console]::Error.WriteLine($Text) }

# One GET with the fixed client name and no automatic redirect (tests replace this edge). Returns Code, Location and Stream:
# a redirect answer carries its Location header and no stream (its body is never read); a 200 carries the response stream.
function Invoke-EnsureHttpHop([string]$Url) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $req = [Net.HttpWebRequest]::Create($Url)
    $req.Method = 'GET'
    $req.UserAgent = $script:EnsClientName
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

# The first URL: the exact codemode.exe asset URL of some release of this repository.
function Test-EnsureFirstUrl([string]$Url) {
    $prefix = 'https://github.com/' + $script:EnsOwner + '/' + $script:EnsRepo + '/releases/download/v'
    if (-not $Url.StartsWith($prefix, [StringComparison]::Ordinal)) { return $false }
    return ($Url.Substring($prefix.Length) -cmatch '^[0-9]+\.[0-9]+\.[0-9]+/codemode\.exe$')
}

# A redirect target: an absolute https URL with no user info and the default port, on one of the recorded asset hosts.
function Test-EnsureRedirectTarget([string]$Location) {
    if ([string]::IsNullOrEmpty($Location)) { return $false }
    $u = $null
    if (-not [Uri]::TryCreate($Location, [UriKind]::Absolute, [ref]$u)) { return $false }
    if ($u.Scheme -cne 'https') { return $false }
    if (-not [string]::IsNullOrEmpty($u.UserInfo)) { return $false }
    if (-not $u.IsDefaultPort) { return $false }
    return ($script:EnsRedirectHosts -ccontains $u.Host)
}

# A GET that follows redirects by hand; returns the response stream. Every hop is checked before its request; throws on a
# refused hop (the hook turns any throw into its one fixed stderr line).
function Invoke-EnsureHttpGet([string]$Url) {
    $current = $Url
    $followed = 0
    while ($true) {
        if ($followed -eq 0) {
            if (-not (Test-EnsureFirstUrl $current)) { throw 'url refused' }
        } elseif (-not (Test-EnsureRedirectTarget $current)) {
            throw 'redirect refused'
        }
        $hop = Invoke-EnsureHttpHop $current
        $code = [int]$hop['Code']
        if ($code -eq 200) { return ,($hop['Stream']) }
        if ($null -ne $hop['Stream']) { $hop['Stream'].Dispose() }
        if (-not (@(301, 302, 303, 307, 308) -contains $code)) { throw 'unexpected status' }
        if ($followed -ge $script:EnsMaxRedirects) { throw 'too many redirects' }
        $followed++
        $current = [string]$hop['Location']
    }
}

# Runs the verified codemode.exe as "install --release-json <the plugin's file>"; returns its exit code. Its output is
# discarded (the hook prints nothing on stdout).
function Invoke-EnsureInstaller([string]$ExePath, [string]$ReleaseJsonPath) {
    $r = Invoke-EnsureNative $ExePath @('install', '--release-json', $ReleaseJsonPath) $script:EnsInstallerSec 0
    if (Test-EnsureNotReaped $r) { Stop-EnsureNotReaped }
    return [int]$r.Exit
}

# ---- Helpers ---------------------------------------------------------------------------------------------------------

function ConvertTo-EnsureArgText([string]$Text) {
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
function Confirm-EnsurePipeEof($Task, $Stream, $Buf, [bool]$Eof, $Sw, [long]$LimitMs) {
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

# Kills the direct child and confirms, inside ONE reap deadline of EnsReapMs, that it exited and that each pipe reached EOF
# (Confirm-EnsurePipeEof). Returns $false when either is not confirmed; "a read task completed" alone never confirms anything.
function Stop-EnsureChild($P, $Ot, $So, $Ob, [bool]$OutEof, $Et, $Se, $Eb, [bool]$ErrEof) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try { $P.Kill() } catch { }
    $exited = $false
    try { $exited = $P.WaitForExit($script:EnsReapMs) } catch { $exited = $false }
    if (-not $exited) { return $false }
    if (-not (Confirm-EnsurePipeEof $Ot $So $Ob $OutEof $sw $script:EnsReapMs)) { return $false }
    if (-not (Confirm-EnsurePipeEof $Et $Se $Eb $ErrEof $sw $script:EnsReapMs)) { return $false }
    return $true
}

# True when a runner result says a child could not be confirmed stopped; the caller then throws and the hook keeps its files.
function Test-EnsureNotReaped($Result) {
    return (($Result -is [hashtable]) -and $Result.ContainsKey('NotReaped') -and ($Result['NotReaped'] -eq $true))
}
function Stop-EnsureNotReaped {
    $ex = New-Object System.Exception 'child_not_reaped'
    $ex.Data['NotReaped'] = $true
    throw $ex
}

# Runs a native program with redirected streams (no shell) inside ONE absolute deadline of TimeoutSec seconds that covers the
# start, the output and the exit. Returns Exit and Out. stdout is read while the child runs: at most OutCap bytes (OutCap 0
# discards stdout); stderr is drained and dropped. A timeout, an output over the cap or a pipe that stays open past the
# deadline kills the child and returns Exit -1 with an empty Out, never a successful empty output.
# After the kill the child must be seen to exit and both pipes must reach EOF within EnsReapMs; otherwise the result also
# carries NotReaped = $true (a descendant may still run) and the Process object is left undisposed so nothing blocks.
function Invoke-EnsureNative([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $limitMs = [long]$TimeoutSec * 1000
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $File
    $psi.Arguments = (@($ArgList | ForEach-Object { ConvertTo-EnsureArgText ([string]$_) }) -join ' ')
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
                if ($n -le 0) { $et = $null; $eeof = $true } else { $et = $se.ReadAsync($eb, 0, $eb.Length) }
            }
        }
        if (-not $bad) {
            $left = $limitMs - $sw.ElapsedMilliseconds
            if (($left -le 0) -or (-not $p.WaitForExit([int][Math]::Min($left, 2000000000)))) { $bad = $true }
        }
        if ($bad) {
            # A pipe that a grandchild still holds keeps a read pending; closing it could block, so then the object is abandoned.
            if (-not (Stop-EnsureChild $p $ot $so $ob $oeof $et $se $eb $eeof)) { $abandon = $true }
            return @{ Exit = -1; Out = ''; NotReaped = $abandon }
        }
        $exit = [int]$p.ExitCode
        return @{ Exit = $exit; Out = [Text.Encoding]::UTF8.GetString($outMem.ToArray()); NotReaped = $false }
    } catch {
        if (-not (Stop-EnsureChild $p $ot $so $ob $oeof $et $se $eb $eeof)) {
            $abandon = $true
            return @{ Exit = -1; Out = ''; NotReaped = $true }
        }
        throw
    } finally {
        if (-not $abandon) { $p.Dispose() }
    }
}

function Get-EnsureAttributes([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return -1 }
    return [int]$item.Attributes
}
function Test-EnsureReparse([string]$Path) {
    $a = Get-EnsureAttributes $Path
    return (($a -ge 0) -and (($a -band 0x400) -ne 0))
}

function Get-EnsureProp($Obj, [string]$Name) {
    if ($null -eq $Obj) { return $null }
    $p = $Obj.PSObject.Properties[$Name]
    if ($null -eq $p) { return $null }
    return $p.Value
}

function Test-EnsureKeys($Obj, [string[]]$Expected) {
    if (($null -eq $Obj) -or ($Obj -isnot [System.Management.Automation.PSCustomObject])) { return $false }
    $names = @($Obj.PSObject.Properties | ForEach-Object { $_.Name } | Sort-Object)
    $want = @($Expected | Sort-Object)
    return (($names -join ',') -ceq ($want -join ','))
}

function Get-EnsureRoot {
    $base = $env:LOCALAPPDATA
    if ([string]::IsNullOrEmpty($base)) { return $null }
    return [IO.Path]::Combine($base, 'local-codemode')
}

function Get-EnsureSha256([string]$Path) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $fs = [IO.File]::OpenRead($Path)
        try { $bytes = $sha.ComputeHash($fs) } finally { $fs.Dispose() }
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

# True when the marker exists in an existing, non-link root (the root is only looked at, never created).
function Test-EnsureMarker([string]$Root) {
    if ([string]::IsNullOrEmpty($Root)) { return $false }
    $ra = Get-EnsureAttributes $Root
    if (($ra -lt 0) -or (($ra -band 0x400) -ne 0)) { return $false }
    return ((Get-EnsureAttributes ([IO.Path]::Combine($Root, $script:EnsMarker))) -ge 0)
}

# Step 1: the plugin's release.json, validated against the whole S1 schema before any state changes (the same rules as
# the reader of codemode.exe's --release-json, kept here so the hook stays self-contained): exactly the members version and
# assets; exactly the three executables; each entry exactly a lowercase sha256 and one of url (the exact asset URL of this
# version) or path (smoke copy only: a rooted local path), one form for all three. Returns what the hook uses (the
# codemode.exe entry) or $null when absent or malformed.
function Read-EnsureRelease([string]$Path) {
    try {
        if (-not [IO.File]::Exists($Path)) { return $null }
        if ((New-Object System.IO.FileInfo $Path).Length -gt 1048576) { return $null }
        try { $o = [IO.File]::ReadAllText($Path) | ConvertFrom-Json } catch { return $null }
        if (-not (Test-EnsureKeys $o @('version', 'assets'))) { return $null }
        $ver = $o.version
        if (($ver -isnot [string]) -or ($ver -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+$')) { return $null }
        if (-not (Test-EnsureKeys $o.assets $script:EnsPayloads)) { return $null }
        $kind = $null
        $result = $null
        foreach ($name in $script:EnsPayloads) {
            $entry = Get-EnsureProp $o.assets $name
            $hasUrl = ($null -ne $entry) -and ($null -ne $entry.PSObject.Properties['url'])
            $field = 'path'
            if ($hasUrl) { $field = 'url' }
            if (-not (Test-EnsureKeys $entry @($field, 'sha256'))) { return $null }
            if ($null -eq $kind) { $kind = $field } elseif ($kind -ne $field) { return $null }
            $sha = $entry.sha256
            if (($sha -isnot [string]) -or ($sha -cnotmatch '^[0-9a-f]{64}$')) { return $null }
            $value = $entry.$field
            if ($value -isnot [string]) { return $null }
            if ($field -eq 'url') {
                $expected = 'https://github.com/' + $script:EnsOwner + '/' + $script:EnsRepo + '/releases/download/v' + $ver + '/' + $name
                if ($value -cne $expected) { return $null }
            } elseif (-not [IO.Path]::IsPathRooted($value)) {
                return $null
            }
            if ($name -eq 'codemode.exe') { $result = @{ Version = $ver; Kind = $field; Source = $value; Sha256 = $sha } }
        }
        return $result
    } catch {
        return $null
    }
}

# Step 2: true when bin\current holds exactly the version (ASCII, no line end) and bin\<V> holds the three executables.
function Test-EnsureInstalled([string]$Root, [string]$Ver) {
    $bin = [IO.Path]::Combine($Root, 'bin')
    $pointer = [IO.Path]::Combine($bin, 'current')
    if (-not [IO.File]::Exists($pointer)) { return $false }
    if ((New-Object System.IO.FileInfo $pointer).Length -gt 64) { return $false }
    if ([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($pointer)) -cne $Ver) { return $false }
    foreach ($name in $script:EnsPayloads) {
        if (-not [IO.File]::Exists([IO.Path]::Combine($bin, $Ver, $name))) { return $false }
    }
    return $true
}

# Step 4a: a new LA\staging\hook-<random> directory. Returns its path, or $null when the root or staging is a link (nothing is
# created then); an existing root or staging directory is reused.
function New-EnsureStaging([string]$Root) {
    $staging = [IO.Path]::Combine($Root, 'staging')
    if ((Test-EnsureReparse $Root) -or (Test-EnsureReparse $staging)) { return $null }
    $dir = [IO.Path]::Combine($staging, 'hook-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($dir)
    return $dir
}

# Step 4b: obtain codemode.exe into the staging directory and check its sha256 (url: the fixed GET; path: a local copy).
function Save-EnsureExe($Release, [string]$Dest) {
    if ($Release.Kind -eq 'url') {
        $in = Invoke-EnsureHttpGet $Release.Source
        try {
            $out = [IO.File]::Create($Dest)
            try {
                $buf = New-Object byte[] 81920
                $total = [long]0
                while ($true) {
                    $n = $in.Read($buf, 0, $buf.Length)
                    if ($n -le 0) { break }
                    $total += $n
                    if ($total -gt $script:EnsMaxFileBytes) { throw 'oversize' }
                    $out.Write($buf, 0, $n)
                }
            } finally {
                $out.Dispose()
            }
        } finally {
            $in.Dispose()
        }
    } else {
        if (-not [IO.File]::Exists($Release.Source)) { throw 'missing' }
        if ((New-Object System.IO.FileInfo $Release.Source).Length -gt $script:EnsMaxFileBytes) { throw 'oversize' }
        [IO.File]::Copy($Release.Source, $Dest, $true)
    }
    if ((Get-EnsureSha256 $Dest) -cne $Release.Sha256) { throw 'hash mismatch' }
}

# The hook. Returns a short outcome word (for tests) and never throws.
function Invoke-Ensure {
    param([string]$Root, [string]$ReleaseJsonPath)
    $work = $null
    $keep = $false
    try {
        $release = Read-EnsureRelease $ReleaseJsonPath
        if ($null -eq $release) { return 'no-release' }
        if ([string]::IsNullOrEmpty($Root)) { Write-EnsureErr $script:EnsProblemLine; return 'problem' }
        if (Test-EnsureInstalled $Root $release.Version) { return 'current' }
        # An earlier unconfirmed child: stop before any state change (no staging, no download, no installer, no delete).
        if (Test-EnsureMarker $Root) { Write-EnsureErr $script:EnsProblemLine; return 'marker' }

        $work = New-EnsureStaging $Root
        if ($null -eq $work) { Write-EnsureErr $script:EnsProblemLine; return 'problem' }
        $exe = [IO.Path]::Combine($work, 'codemode.exe')
        Save-EnsureExe $release $exe
        $code = Invoke-EnsureInstaller $exe $ReleaseJsonPath
        # Another installer holds the lock: nothing to report, the next session start checks again; the staging files stay
        # (S2) and a later installer's sweep removes them. Checked before the guard, which may be that live installer's.
        if ($code -eq 4) { $keep = $true; return 'busy' }
        # The installer exited but left the guard: a child of it may still use the staging files (S2).
        if (Test-EnsureMarker $Root) {
            $keep = $true
            Write-EnsureErr $script:EnsProblemLine
            return 'guard-left'
        }
        if ($code -eq 0) { return 'installed' }
        Write-EnsureErr $script:EnsProblemLine
        return 'problem'
    } catch {
        # An unconfirmed child may still use the staging directory: its files stay where they are.
        $notReaped = $_.Exception.Data.Contains('NotReaped')
        if ($notReaped) { $keep = $true }
        try { Write-EnsureErr $script:EnsProblemLine } catch { }
        if ($notReaped) { return 'not-reaped' }
        return 'problem'
    } finally {
        if (($null -ne $work) -and (-not $keep)) {
            try {
                foreach ($f in [IO.Directory]::GetFiles($work)) { [IO.File]::Delete($f) }
                [IO.Directory]::Delete($work, $false)
            } catch { }
        }
    }
}

if ($MyInvocation.InvocationName -ne '.') {
    try {
        $ensureRoot = Get-EnsureRoot
        $pluginDir = [IO.Path]::GetDirectoryName([IO.Path]::GetDirectoryName($MyInvocation.MyCommand.Path))
        [void](Invoke-Ensure -Root $ensureRoot -ReleaseJsonPath ([IO.Path]::Combine($pluginDir, 'release.json')))
    } catch {
        try { Write-EnsureErr $script:EnsProblemLine } catch { }
    }
    exit 0
}
