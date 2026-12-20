#Requires -Version 7
<#
Measurement harness of docs/changes/perf-effect-proof (spec S2, S3, S7, S8). It prepares a disposable install
root, writes per-arm Host configurations, runs Codex and Claude Code arms and samples memory. It never reads or
writes the real install root and never changes the user's Host configuration.

  Prepare: -Root <new dir> -Assets <dir with the v0.1.1 assets and SHA256SUMS> -Synth <synth exe>
  Gate:    -Root -Smoke PASS|FAIL      record the conformance smoke (C-09 form) run on the disposable copies
  Batch:   -Root -TreeConfirmed        new batch after 'tether --list' showed no run left: core doctor again
  Config:  -Root -HostName claude|codex -Arm O|Native|G|H -Scale N -Out <dir>
  Codex:   -Root -Arm -Scale -Task T1..T6 -Position <n> -Out <run dir>
  Claude:  -Root -Arm -Scale -Task -Position <n> -Out <run dir> -Pane <herdr pane id>
  Sample:  -RootPid <pid> -Out <csv> -StopFile <path>
#>
param(
    [Parameter(Mandatory)][ValidateSet('Prepare', 'Gate', 'Batch', 'Config', 'Codex', 'Claude', 'Sample')][string]$Mode,
    [string]$Root, [string]$Assets, [string]$Synth, [string]$Out, [string]$StopFile, [string]$Pane,
    [ValidateSet('claude', 'codex')][string]$HostName,
    [ValidateSet('O', 'Native', 'G', 'H')][string]$Arm,
    [ValidateRange(1, 8)][int]$Scale = 8,
    [string]$Task, [int]$Position, [int]$RootPid,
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

function Synth-Tool-Count {
    # S2 preflight: one synthetic server answers tools/list over stdio (revision 2025-11-25).
    $psi = [System.Diagnostics.ProcessStartInfo]::new((Synth-Path))
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.UseShellExecute = $false
    $p = [System.Diagnostics.Process]::Start($psi)
    try {
        $send = { param($o) $p.StandardInput.WriteLine(($o | ConvertTo-Json -Depth 5 -Compress)); $p.StandardInput.Flush() }
        $read = { $t = $p.StandardOutput.ReadLineAsync(); if (-not $t.Wait(10000)) { Fail 'synth did not answer within 10 s' }; $t.Result | ConvertFrom-Json }
        & $send @{ jsonrpc = '2.0'; id = 1; method = 'initialize'; params = @{ protocolVersion = '2025-11-25'; capabilities = @{}; clientInfo = @{ name = 'perf-effect'; version = '0' } } }
        $null = & $read
        & $send @{ jsonrpc = '2.0'; method = 'notifications/initialized' }
        & $send @{ jsonrpc = '2.0'; id = 2; method = 'tools/list' }
        @((& $read).result.tools).Count
    } finally { if (-not $p.HasExited) { $p.Kill($true) } }
}

function Assert-Ready([string]$hostName) {
    # S8: no model run unless every S2 and S3 precondition holds; a missing one makes the arm BLOCKED.
    $statePath = Join-Path $Root 'state.json'
    if (-not (Test-Path $statePath)) { Fail 'BLOCKED: the root was not prepared' }
    $state = Load $statePath
    foreach ($name in $images) { if ((Hash (Join-Path $Root "bin\$name")) -ne $state.hashes.$name) { Fail "BLOCKED: $name changed since Prepare" } }
    if ($state.smoke -ne 'PASS') { Fail 'BLOCKED: no conformance smoke PASS recorded' }
    if (Test-Path (Join-Path $Root 'batch.stopped')) { Fail 'BLOCKED: the batch is stopped; confirm the tree exit and start a new batch' }
    if (-not (Test-Path (Join-Path $Root 'batch.json'))) { Fail 'BLOCKED: no batch with a core doctor Ready' }
    if ((Hash (Synth-Path)) -ne $state.synthHash) { Fail 'BLOCKED: the synthetic server changed since Prepare' }
    if ($state.toolCount -ne 16) { Fail 'BLOCKED: the synthetic server does not list 16 tools' }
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
