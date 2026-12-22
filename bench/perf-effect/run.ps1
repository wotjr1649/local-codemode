#Requires -Version 7
<#
Measurement harness of docs/changes/perf-effect-proof (spec S2, S3, S7, S8). It prepares a disposable install
root, times run_code against direct calls without a Host, writes per-arm Host configurations, runs Codex and Claude
Code arms and samples memory. It never reads or writes the real install root and never changes the user's Host
configuration.

  Prepare: -Root <new dir> -Assets <dir with one release's published assets and SHA256SUMS> -Synth <synth exe>
  Gate:    -Root -Smoke PASS|FAIL      record the conformance smoke (C-09 form) run on the disposable copies
  Batch:   -Root -TreeConfirmed        new batch after 'tether --list' showed no run left: core doctor again
  Latency: -Root -Out <new dir> [-Seed <n>]   spec S8.1; run it under 'tether --timeout 3600'
  Concurrency: -Root <new root per -Parallel> -Out <new dir> -Parallel <1..16> [-Repeat 3]
                                       simultaneous run_code calls, one Gateway each; run it under 'tether --timeout 900'
  SelfTest:                            checks the arithmetic, stop rule and reply matching; starts no process
  Config:  -Root -HostName claude|codex -Arm O|Native|G|H -Scale N -Out <dir>
  Codex:   -Root -Arm -Scale -Task T1..T6 -Position <n> -Out <run dir>
  Claude:  -Root -Arm -Scale -Task -Position <n> -Out <run dir> -Pane <herdr pane id>
  Sample:  -RootPid <pid> -Out <csv> -StopFile <path>
Latency and Concurrency exit 4 when they stopped at a CleanupFailed or a lock; their results are written first.
#>
param(
    [Parameter(Mandatory)][ValidateSet('Prepare', 'Gate', 'Batch', 'Latency', 'Concurrency', 'SelfTest', 'Config', 'Codex', 'Claude', 'Sample')][string]$Mode,
    [string]$Root, [string]$Assets, [string]$Synth, [string]$Out, [string]$StopFile, [string]$Pane,
    [ValidateSet('claude', 'codex')][string]$HostName,
    [ValidateSet('O', 'Native', 'G', 'H')][string]$Arm,
    [ValidateRange(1, 8)][int]$Scale = 8,
    [string]$Task, [int]$Position, [int]$RootPid, [int]$Seed = 1,
    [ValidateRange(1, 16)][int]$Parallel,
    [ValidateRange(1, 10)][int]$Repeat = 3,
    [ValidateSet('PASS', 'FAIL')][string]$Smoke,
    [switch]$TreeConfirmed
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
if ($Root) { $Root = [System.IO.Path]::GetFullPath($Root) }
if ($Out) { $Out = [System.IO.Path]::GetFullPath($Out) }
$taskFile = Join-Path $here 'tasks.json'
$spec = Get-Content -Raw $taskFile | ConvertFrom-Json
$images = 'codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe'
$deadline = 900
$maxRequests = 40
$iterations = 30
# At least the Host-visible worst case of a run_code call (53 s, gateway 11.8).
$replyWaitMs = 60000
# A concurrency run holds its run_code for three calls of 5 s, below the 20 s execution limit.
$holdCalls = 3
$holdDelayMs = 5000

function Fail([string]$why, [int]$code = 2) { Write-Error "perf-effect: $why" -ErrorAction Continue; exit $code }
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
        $s.revision = ($reply | ConvertFrom-Json).result.protocolVersion
        Send-Line $s '{"jsonrpc":"2.0","method":"notifications/initialized"}'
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
function New-Requests([string]$path, [string]$server, [int]$calls, [ref]$nextId) {
    if ($path -eq 'direct') {
        foreach ($i in 0..($calls - 1)) {
            $id = ++$nextId.Value
            @{ id = $id; line = (Request-Line $id 'tools/call' @{ name = 'echo'; arguments = @{ i = $i } }) }
        }
    } else {
        $code = "let ok = 0; for (let i = 0; i < $calls; i++) { if (tools.call('$server', 'echo', { i }).structuredContent.i === i) ok++; } ok"
        $id = ++$nextId.Value
        @{ id = $id; line = (Request-Line $id 'tools/call' @{ name = 'run_code'; arguments = @{ code = $code } }) }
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
    $requests = @(New-Requests $path $server $calls $nextId)
    $timed = Invoke-Timed $s $requests $replyWaitMs
    if (Test-Replies $path $calls $timed.replies) { return @{ ms = $timed.ms; failure = $null } }
    $last = if ($timed.replies.Count -eq $requests.Count) { $timed.replies[-1] }
    @{ ms = [double]::PositiveInfinity; failure = (Reply-Fields $last) }
}

# A CleanupFailed reply or a lock left behind ends the measurement: every later run would only be refused.
function Test-Stop($fields, [int]$locks) { $fields.code -eq 'CleanupFailed' -or $locks -gt 0 }

# Only meaningful between rounds: the Gateway answers after its core exited, so no lock here belongs to a live run.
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

# The rows of one sample share its time. Per image: the most processes alive at once, the largest one process and
# the largest sum over one sample.
function Memory-Peaks([object[]]$rows) {
    foreach ($image in $rows | Group-Object image | Sort-Object Name) {
        $samples = @($image.Group | Group-Object time)
        $peak = [ordered]@{ image = $image.Name; count = [int]($samples | Measure-Object Count -Maximum).Maximum }
        foreach ($kind in 'privateBytes', 'workingSet') {
            $peak["${kind}PeakOne"] = [long]($image.Group | Measure-Object $kind -Maximum).Maximum
            $peak["${kind}PeakSum"] = [long]($samples | ForEach-Object { ($_.Group | Measure-Object $kind -Sum).Sum } | Measure-Object -Maximum).Maximum
        }
        $peak
    }
}

# Samples every 200 ms the processes whose executable is one of $paths, so another install's processes stay out.
function Start-RootSampler([string[]]$paths, [string]$dir) {
    $stop = Join-Path $dir 'sampler.stop'
    $job = Start-ThreadJob -ArgumentList $paths, (Join-Path $dir 'memory.csv'), $stop {
        param([string[]]$paths, [string]$csv, [string]$stop)
        $names = @($paths | ForEach-Object { [System.IO.Path]::GetFileNameWithoutExtension($_) })
        $own = @{}
        'time,pid,image,privateBytes,workingSet' | Set-Content -Encoding utf8NoBOM $csv
        $clock = [System.Diagnostics.Stopwatch]::StartNew()
        while (-not (Test-Path $stop)) {
            $tick = $clock.ElapsedMilliseconds
            $now = (Get-Date).ToUniversalTime().ToString('o')
            $lines = foreach ($p in Get-Process -Name $names -ErrorAction Ignore) {
                $key = "$($p.Id) $($p.ProcessName)"
                if ($null -eq $own[$key]) {
                    $path = try { $p.MainModule.FileName } catch { }
                    if (-not $path) { $path = (Get-CimInstance Win32_Process -Filter "ProcessId = $($p.Id)" -ErrorAction Ignore).ExecutablePath }
                    if ($path) { $own[$key] = $paths -contains $path }
                }
                if ($own[$key]) { "$now,$($p.Id),$($p.ProcessName).exe,$($p.PrivateMemorySize64),$($p.WorkingSet64)" }
            }
            if ($lines) { Add-Content -Encoding utf8NoBOM $csv $lines }
            Start-Sleep -Milliseconds ([int][Math]::Max(0, 200 - ($clock.ElapsedMilliseconds - $tick)))
        }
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

function Write-Config([string]$hostName, [string]$dir, [string]$work) {
    New-Item -ItemType Directory -Force $dir | Out-Null
    if (Via-Gateway) {
        # S2: the Gateway reads <root>\settings.json once at start; one file per arm and scale.
        $servers = [ordered]@{}
        foreach ($s in Servers) { $servers[$s] = [ordered]@{ transport = 'stdio'; command = (Synth-Path) } }
        Save ([ordered]@{ version = 3; mode = $(if ($Arm -eq 'H') { 'H' } else { 'G' }); servers = $servers }) (Join-Path $Root 'settings.json')
    }
    if ($hostName -eq 'claude') {
        $mcp = [ordered]@{}
        if (Via-Gateway) {
            $mcp['codemode'] = [ordered]@{ command = (Gateway-Path); args = @('serve', '--host', 'claude-code') }
            $allow = @('mcp__codemode')
        } else {
            foreach ($s in Servers) { $mcp[$s] = [ordered]@{ command = (Synth-Path); args = @() } }
            $allow = @(Servers | ForEach-Object { "mcp__$_" })
        }
        $deny = @($spec.claudeDeny)
        if (Code-Mode) { $allow += 'REPL' } else { $deny += 'REPL' }
        Save @{ mcpServers = $mcp } (Join-Path $dir 'mcp.json')
        Save ([ordered]@{ permissions = [ordered]@{ allow = $allow; deny = $deny }; disableAllHooks = $true }) (Join-Path $dir 'settings.json')
        $envPart = if (Code-Mode) { '$env:CLAUDE_CODE_EXPERIMENTAL_CODE_MODE = "1"' } else { 'Remove-Item Env:CLAUDE_CODE_EXPERIMENTAL_CODE_MODE -ErrorAction Ignore' }
        # The pane writes tether's own exit code (124 deadline, 137 stopped) for the runner to judge.
        $cmd = "Set-Location '$work'; $envPart; tether --timeout $deadline -- claude --strict-mcp-config --mcp-config '$dir\mcp.json' --setting-sources project --settings '$dir\settings.json' --permission-mode dontAsk; Set-Content -Encoding utf8NoBOM '$dir\exit.txt' `$LASTEXITCODE"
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

function Start-Sampler([int]$rootPid, [string]$dir) {
    $stop = Join-Path $dir 'sampler.stop'
    $job = Start-ThreadJob { param($s, $r, $o, $f) & $s -Mode Sample -RootPid $r -Out $o -StopFile $f } -ArgumentList $PSCommandPath, $rootPid, (Join-Path $dir 'memory.csv'), $stop
    @{ job = $job; stop = $stop }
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
    if ($meta.exit -ne 0 -or $meta.stopped -or @($r.deviations).Count -gt 0) {
        Fail "run ended with exit $($meta.exit), stopped=$($meta.stopped), deviations $(@($r.deviations) -join '; '); batch stopped" 3
    }
    "run done: success=$($r.success)"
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
        Core-Doctor
        Remove-Item -ErrorAction Ignore (Join-Path $Root 'batch.stopped')
        $id = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ')
        Save ([ordered]@{ id = $id; doctor = 'Ready'; at = (Now) }) (Join-Path $Root 'batch.json')
        "batch $id started"
    }
    'Latency' {
        $state = Assert-Prepared
        if (-not $Out) { Fail 'Latency needs -Out' }
        New-RunDir | Remove-Item
        Core-Doctor
        $delays = [ordered]@{ nodelay = 0; delay500 = 500 }
        $servers = [ordered]@{}
        foreach ($name in $delays.Keys) {
            $servers[$name] = [ordered]@{ transport = 'stdio'; command = (Synth-Path) }
            if ($delays[$name]) { $servers[$name].args = @('--delay-ms', "$($delays[$name])") }
        }
        Save ([ordered]@{ version = 3; mode = 'G'; servers = $servers }) (Join-Path $Root 'settings.json')
        $items = foreach ($cell in @(@('nodelay', 1), @('nodelay', 4), @('nodelay', 16), @('delay500', 16))) {
            foreach ($path in 'direct', 'runCode') { @{ cell = "$($cell[0])-$($cell[1])"; server = $cell[0]; calls = $cell[1]; path = $path; ms = [System.Collections.Generic.List[double]]::new() } }
        }
        $sessions = [ordered]@{}
        $first = [ordered]@{}
        $firstFailures = [ordered]@{}
        $rows = [System.Collections.Generic.List[object]]::new()
        $nextId = 1
        $stopped = $null
        try {
            foreach ($name in $delays.Keys) {
                $arguments = @(if ($delays[$name]) { '--delay-ms', "$($delays[$name])" })
                $sessions[$name] = Open-Mcp (Synth-Path) $arguments $replyWaitMs
            }
            $sessions.gateway = Open-Mcp (Gateway-Path) @('serve', '--host', 'claude-code') $replyWaitMs
            foreach ($name in $delays.Keys) {
                foreach ($path in 'direct', 'runCode') {
                    $label = "$name $path"
                    if ($stopped) { $first[$label] = 'NOT_RUN'; continue }
                    $session = if ($path -eq 'direct') { $sessions[$name] } else { $sessions.gateway }
                    $call = Measure-Call $session $path $name 1 ([ref]$nextId)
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
                    $row = [ordered]@{ iteration = $iteration + 1; position = ++$slot; cell = $item.cell; path = $item.path; ms = 'NOT_RUN' }
                    if (-not $stopped) {
                        $session = if ($item.path -eq 'direct') { $sessions[$item.server] } else { $sessions.gateway }
                        $call = Measure-Call $session $item.path $item.server $item.calls ([ref]$nextId)
                        $item.ms.Add($call.ms)
                        $row.ms = Ms $call.ms
                        if ($call.failure) { $row += $call.failure }
                        if (Test-Stop $call.failure 0) { $stopped = "CleanupFailed at iteration $($row.iteration) position $($row.position)" }
                    }
                    $rows.Add($row)
                    # Kept as the run goes, so that a stopped run still leaves its rows.
                    Add-Content -Encoding utf8NoBOM (Join-Path $Out 'rows.jsonl') ($rows[-1] | ConvertTo-Json -Compress)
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
        Copy-Item -ErrorAction Ignore (Join-Path $Root 'records\claude-code-G.json') (Join-Path $Out 'gateway-record.json')
        $scan = foreach ($n in 1..$iterations) {
            if ($stopped) { break }
            $reply = tether --timeout 60 -- (Join-Path $Root 'bin\codemode.exe') doctor --json
            $took = if ($LASTEXITCODE -eq 0) { ($reply | ConvertFrom-Json).denyScan.took_ms }
            if ($null -eq $took) { [double]::PositiveInfinity } else { [double]$took }
        }
        $cells = for ($i = 0; $i -lt $items.Count; $i += 2) {
            $direct = $items[$i]; $runCode = $items[$i + 1]
            [ordered]@{ cell = $direct.cell; calls = $direct.calls; delayMs = $delays[$direct.server] } + (Cell-Stats $runCode.ms $direct.ms $iterations)
        }
        $revisions = [ordered]@{}
        foreach ($name in $sessions.Keys) { $revisions[$name] = $sessions[$name].revision }
        Save ([ordered]@{ at = (Now); seed = $Seed; iterations = $iterations; replyWaitMs = $replyWaitMs
                executableHashes = $state.hashes; synthHash = $state.synthHash; scriptHash = (Hash $PSCommandPath)
                stopped = $stopped; revisions = $revisions; firstCallMs = $first; firstCallFailures = $firstFailures; cells = @($cells)
                denyScanMs = $(if ($scan) { Stats $scan } else { 'NOT_RUN' }); denyScanRawMs = @($scan | ForEach-Object { Ms $_ })
                gatewayRecord = (Test-Path (Join-Path $Out 'gateway-record.json')); rows = $rows }) (Join-Path $Out 'latency.json')
        $failed = @($rows | Where-Object { $_.ms -eq 'failed' }).Count
        if ($stopped) {
            "latency stopped: $stopped; $failed failed iterations, the rest NOT_RUN; results in latency.json"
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
        $nextId = 1
        $stopped = $null
        $sampler = $null
        try {
            foreach ($n in 1..$Parallel) { $sessions.Add((Open-Mcp (Gateway-Path) @('serve', '--host', 'claude-code') $replyWaitMs)) }
            # One untimed warm-up of one call per Gateway, one after another.
            foreach ($n in 1..$Parallel) {
                if ($stopped) { break }
                $request = @(New-Requests 'runCode' 'hold' 1 ([ref]$nextId))[0]
                $timed = @(Invoke-Together @($sessions[$n - 1]) @($request) $replyWaitMs)[0]
                $fields = Reply-Fields $timed.reply
                $warmUps.Add([ordered]@{ gateway = $n; ms = $timed.ms } + $fields)
                if (Test-Stop $fields (Lock-Count)) { $stopped = "CleanupFailed or a lock at the warm-up of gateway $n" }
            }
            $sampled = @((Join-Path $Root 'bin\codemode.exe'), (Join-Path $Root 'bin\codemode-worker.exe'), (Gateway-Path), (Synth-Path))
            $sampler = Start-RootSampler $sampled $Out
            foreach ($round in 1..$Repeat) {
                $rows = if ($stopped) {
                    foreach ($n in 1..$Parallel) { [ordered]@{ round = $round; gateway = $n; ms = 'NOT_RUN' } }
                } else {
                    $requests = @(foreach ($n in 1..$Parallel) { @(New-Requests 'runCode' 'hold' $holdCalls ([ref]$nextId))[0] })
                    $timed = @(Invoke-Together $sessions.ToArray() $requests $replyWaitMs)
                    foreach ($n in 1..$Parallel) {
                        $reply = $timed[$n - 1].reply
                        $ok = $reply -and (Test-Replies 'runCode' $holdCalls @($reply))
                        [ordered]@{ round = $round; gateway = $n; ms = $timed[$n - 1].ms; ok = [bool]$ok
                            costMs = $(if ($ok) { Run-Cost $timed[$n - 1].ms }) } + (Reply-Fields $reply)
                    }
                }
                $rows = @($rows)
                foreach ($row in $rows) {
                    $runs.Add($row)
                    Add-Content -Encoding utf8NoBOM (Join-Path $Out 'runs.jsonl') ($row | ConvertTo-Json -Compress)
                }
                if (-not $stopped) {
                    $locks = Lock-Count
                    if (@($rows | Where-Object { Test-Stop $_ $locks }).Count) { $stopped = "CleanupFailed or a lock in round $round" }
                }
            }
        } finally {
            if ($sampler) { Stop-Sampler $sampler }
            foreach ($s in $sessions) { try { $s.in.Close() } catch { } }
            for ($n = 0; $n -lt $sessions.Count; $n++) {
                Stop-Stdio $sessions[$n]
                Set-Content -Encoding utf8NoBOM (Join-Path $Out "gateway-$($n + 1).stderr.txt") $sessions[$n].errors.Result
            }
        }
        $memory = @(Memory-Peaks @(Import-Csv (Join-Path $Out 'memory.csv')))
        Save ([ordered]@{ at = (Now); parallel = $Parallel; repeat = $Repeat; holdMs = $holdCalls * $holdDelayMs; replyWaitMs = $replyWaitMs
                executableHashes = $state.hashes; synthHash = $state.synthHash; scriptHash = (Hash $PSCommandPath)
                revisions = @($sessions | ForEach-Object { $_.revision }); stopped = $stopped; locks = (Lock-Count)
                warmUps = @($warmUps); runs = @($runs); memory = $memory }) (Join-Path $Out 'concurrency.json')
        $failed = @($runs | Where-Object { $_.ms -ne 'NOT_RUN' -and -not $_.ok }).Count
        if ($stopped) {
            "concurrency stopped: $stopped; $failed failed runs; results in concurrency.json"
            exit 4
        }
        "concurrency done: $failed failed runs; results in concurrency.json"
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
        $whole = Cell-Stats @(3, 4) @(1, 1) 2
        Check 'a complete cell' "$($whole.complete) $($whole.runCode.p95) $($whole.added.p50)" 'True 4 2'
        $cut = Cell-Stats @(3) @(1, 1) 2
        Check 'an incomplete cell' "$($cut.complete) $($null -eq $cut.runCode -and $null -eq $cut.direct -and $null -eq $cut.added)" 'False True'
        Check 'start and end cost' (Run-Cost 16500.5) 1500.5
        $samples = @('1,a.exe,10,1', '1,a.exe,20,2', '2,a.exe,25,9', '2,b.exe,7,7') | ConvertFrom-Csv -Header time, image, privateBytes, workingSet
        Check 'memory peaks' ((Memory-Peaks $samples | ForEach-Object { $_.Values -join ',' }) -join ' ') 'a.exe,2,25,30,9,9 b.exe,1,7,7,7,7'
        # Two sessions: a notification is skipped, and a stream that ends leaves its run without a reply.
        $fake = { param($text) @{ in = [System.IO.StringWriter]::new(); out = [System.IO.StringReader]::new($text); pending = $null } }
        $pair = @((& $fake (@('{"method":"notifications/message"}', '{"id":7,"result":{}}') -join "`n")), (& $fake ''))
        $both = @(Invoke-Together $pair @(@{ id = 7; line = 'a' }, @{ id = 8; line = 'b' }) 1000)
        Check 'replies together' "$($both[0].reply)|$($null -eq $both[1].reply)|$($null -eq $both[1].ms)" '{"id":7,"result":{}}|True|True'
        Check 'each request written' (($pair | ForEach-Object { $_.in.ToString().Trim() }) -join '') 'ab'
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
        $sampler = Start-Sampler $proc.Id $Out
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
        } finally { Stop-Sampler $sampler }
        $meta.exit = $proc.ExitCode
        Set-Content -Encoding utf8NoBOM (Join-Path $Out 'stderr.txt') $stderr.Result
        Finish $Out $meta
    }
    'Claude' {
        $def = $spec.tasks | Where-Object id -eq $Task
        if (-not $def) { Fail "unknown task $Task" }
        if (-not $Pane) { Fail 'Claude runs need -Pane' }
        $batch = Assert-Ready 'claude'
        $work = New-RunDir
        $launch = Write-Config 'claude' $Out $work
        $meta = Base-Meta 'claude' $batch
        $meta.arguments = $launch
        $meta.stopped = $false
        herdr pane run $Pane $launch | Out-Null
        $mcpPath = Join-Path $Out 'mcp.json'
        $tetherPid = $null
        foreach ($i in 1..60) {
            $hit = Get-CimInstance Win32_Process -Filter "Name = 'tether.exe'" | Where-Object { "$($_.CommandLine)".Contains($mcpPath) } | Select-Object -First 1
            if ($hit) { $tetherPid = [int]$hit.ProcessId; break }
            Start-Sleep -Milliseconds 500
        }
        if (-not $tetherPid) { Fail 'BLOCKED: the Claude Code session did not start' }
        $meta.start = Now
        $sampler = Start-Sampler $tetherPid $Out
        $transcript = $null
        try {
            # S3: the lead runs /mcp and /permissions in the pane, then creates precheck.ok (or precheck.fail).
            $ok = Join-Path $Out 'precheck.ok'; $bad = Join-Path $Out 'precheck.fail'
            $waited = 0
            while (-not (Test-Path $ok) -and -not (Test-Path $bad) -and $waited -lt 300) { Start-Sleep 1; $waited++ }
            if (-not (Test-Path $ok)) {
                $meta.stopped = $true; $meta.blocked = 'pre-run check did not pass'
                herdr pane send-keys $Pane ctrl+c ctrl+c | Out-Null
            } else {
                herdr pane run $Pane $def.prompt.Replace('{N}', "$Scale") | Out-Null
                $projects = Join-Path $HOME ('.claude\projects\' + ($work -replace '[^A-Za-z0-9]', '-'))
                $done = $false
                while (-not $done -and (Get-Process -Id $tetherPid -ErrorAction Ignore)) {
                    Start-Sleep 2
                    if (-not $transcript) { $transcript = Get-ChildItem -ErrorAction Ignore (Join-Path $projects '*.jsonl') | Sort-Object LastWriteTime | Select-Object -Last 1 -ExpandProperty FullName; continue }
                    $entries = Get-Content $transcript | Where-Object { $_.Trim() } | ForEach-Object { try { $_ | ConvertFrom-Json } catch { } }
                    $assistant = @($entries | Where-Object type -eq 'assistant')
                    $ids = @($assistant | ForEach-Object { $_.message.id } | Where-Object { $_ } | Sort-Object -Unique)
                    if ($ids.Count -ge $maxRequests) { $meta.stopped = $true; $meta.limit = "$maxRequests model requests"; break }
                    $last = $assistant | Select-Object -Last 1
                    if ($last -and $last.message.stop_reason -eq 'end_turn') { $done = $true }
                }
                # A finished session ends with /exit (exit 0); a limit stop interrupts it.
                if ($done) { herdr pane run $Pane '/exit' | Out-Null } else { herdr pane send-keys $Pane ctrl+c ctrl+c | Out-Null }
            }
            $exitFile = Join-Path $Out 'exit.txt'
            foreach ($i in 1..30) { if (Test-Path $exitFile) { break }; Start-Sleep 1 }
            $meta.exit = if (Test-Path $exitFile) { [int](Get-Content -Raw $exitFile).Trim() } else { $meta.stopped = $true; -1 }
        } catch {
            Stop-Batch "runner error in $Task position $Position"; Fail "runner error: $_; batch stopped" 3
        } finally { Stop-Sampler $sampler }
        $meta.end = Now
        if ($transcript) { Copy-Item $transcript (Join-Path $Out 'transcript.jsonl'); $meta.transcript = 'transcript.jsonl' }
        if ($meta.blocked) { Save $meta (Join-Path $Out 'run.json'); Stop-Batch "BLOCKED $Arm $($Task): $($meta.blocked)"; Fail "BLOCKED: $($meta.blocked); batch stopped" 3 }
        if (-not $transcript) { Save $meta (Join-Path $Out 'run.json'); Stop-Batch "no transcript for $Task position $Position"; Fail 'no transcript found; batch stopped' 3 }
        Finish $Out $meta
    }
    'Sample' {
        # S7: working set every 100 ms over the tree under -RootPid; membership is refreshed every second.
        'time,pid,name,workingSet,peakWorkingSet,startTime' | Set-Content -Encoding utf8NoBOM $Out
        $members = @($RootPid); $refreshed = Get-Date
        while (-not (Test-Path $StopFile)) {
            if (((Get-Date) - $refreshed).TotalSeconds -ge 1) {
                $all = Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId
                $set = [System.Collections.Generic.HashSet[int]]::new(); $null = $set.Add($RootPid)
                do { $before = $set.Count; foreach ($p in $all) { if ($set.Contains([int]$p.ParentProcessId)) { $null = $set.Add([int]$p.ProcessId) } } } while ($set.Count -ne $before)
                $members = @($set); $refreshed = Get-Date
            }
            $now = Now
            Get-Process -Id $members -ErrorAction Ignore | ForEach-Object {
                $st = try { $_.StartTime.ToUniversalTime().ToString('o') } catch { '' }
                "$now,$($_.Id),$($_.ProcessName),$($_.WorkingSet64),$($_.PeakWorkingSet64),$st"
            } | Add-Content -Encoding utf8NoBOM $Out
            Start-Sleep -Milliseconds 100
        }
    }
}
