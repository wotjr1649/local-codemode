# regate.ps1: the tool of the regate procedure (docs/specs/regate.md). When an image hash or the OS key (UBR included) changes and the gate row has to be obtained again,
# it runs each step's fixed commands under tether supervision and appends the verdict to .local/proofs/regate/<ID>/state.json.
# 하는 일: 단계 실행과 판정, 행 초안 작성, 승인된 초안으로 표 교체(apply).
# 하지 않는 일: 상승 실행, 잠금(cleanup-uncertain*·stale-gate-row)·.local/runs 항목 삭제, 행 승인, 온라인 업데이트 조회.
# 쓰는 곳: .local/proofs/regate/<ID>/, .local/config/native-fixtures.json(build), .local/config/gate-table.json(apply),
#   .local/tmp/subst-<ID>/와 그 subst 매핑(drive-change), -SelfTest의 .local/tmp/ 임시 디렉터리(끝나면 지운다).
# 상승·Administrators 역할·Medium 초과 무결성이면 아무것도 하지 않고 끝낸다. 표준 출력은 판정·상대 경로·안내·초안 SHA-256뿐이다.
#Requires -Version 7
[CmdletBinding(DefaultParameterSetName = 'Step')]
param(
    [Parameter(ParameterSetName = 'Step', Mandatory)]
    [ValidateSet('preflight', 'build', 'static', 'cases', 'lifecycle', 'n08', 'host-nested', 'ctrlc', 'draft', 'apply', 'post', 'drive-change')]
    [string]$Step,
    [Parameter(ParameterSetName = 'Step')][string]$Run,
    [Parameter(ParameterSetName = 'Step')][ValidateSet('claude', 'codex')][string]$HostName,
    [Parameter(ParameterSetName = 'Step')][string]$DraftSha256,
    [Parameter(ParameterSetName = 'SelfTest', Mandatory)][switch]$SelfTest
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$LF = [string][char]10
$Triple = 'x86_64-pc-windows-msvc'
$CliRel = "target/$Triple/release/codemode.exe"
$WorkerRel = "target/$Triple/release/codemode-worker.exe"
$ManifestRel = '.local/config/native-fixtures.json'
$TableRel = '.local/config/gate-table.json'
$Fixtures = 'crates/codemode-cli/tests/fixtures'
$N08Rel = '.local/proofs/native-gate/n08'
$DriveTypes = @('unknown', 'no_root_dir', 'removable', 'fixed', 'remote', 'cdrom', 'ramdisk')
$TokenKinds = @('default', 'full', 'limited', 'demoted')
$GateIds = @(1..9 | ForEach-Object { 'N-0' + $_ })
$TableMax = 64KB
$ClearEnv = @('CC', 'CXX', 'CFLAGS', 'CXXFLAGS', 'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_RUSTFLAGS', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER')
# 기준선(스크립트에 고정, 바꾸면 소유자 결정과 정적 검토가 필요하다).
# C-06: Worker 트리(cargo tree -e normal,build)의 crate 이름 집합. sandbox·MXC·MCP·auth·dlopen2·relative-path는 없다.
$WorkerTree = @('allocator-api2', 'cc', 'codemode-protocol', 'codemode-worker', 'equivalent', 'find-msvc-tools', 'foldhash', 'hashbrown', 'rquickjs', 'rquickjs-core', 'rquickjs-sys', 'shlex')
# C-16: 직전 행 Worker의 import DLL 이름(소문자). 더해도 되는 것은 api-ms-win-crt-*뿐이다.
$ImportBase = @('kernel32.dll', 'ws2_32.dll', 'advapi32.dll', 'ntdll.dll', 'bcryptprimitives.dll', 'api-ms-win-core-synch-l1-2-0.dll', 'vcruntime140.dll')
# C-18: 이미지 헤더·load config의 CFG·CET 표식(대소문자 무시)과 C 객체 라이브러리의 CFG 표식.
$ImageMarks = @('Dynamic base', 'Control Flow Guard', 'CF instrumented', 'FID table present', 'CET compatible')
$LibMark = '.gfids'
# N-08 비라우팅 빌드 증거: mxc-sdk는 검토한 릴리스 커밋에 고정되고 build script는 그 rev와 함께 불변이다.
$MxcRev = 'd666552e8d88074f337ac522973341221f5f15cb'
# C-09 case 고정 순서와 외부 시간 상한(초).
$Cases = @(
    @('smoke', 60), @('file-canary', 60), @('network-loopback', 60), @('ipc-handles', 60), @('child-deny', 60), @('budget', 60),
    @('cancel-timeout', 180), @('registry-process', 60), @('ipc-limits', 180), @('crash', 60), @('concurrent-isolation', 60),
    @('capability-grants', 420), @('child-deny-launcher-exit', 60)
)
$LifecycleSeconds = 420
# Supervisor (spec R9). tether's own exit codes: 124 deadline, 125 launching chain gone, 126 setup/usage/start failure, 137 stop by --stop.
$SupervisorMaxSeconds = 10800
# n08-observe.ps1 has no exit statement, so a normal run under pwsh -File ends with 0 and any terminating error ends with 1.
$N08NormalExit = 0
# Preflight's synthetic supervisor checks: fixed commands with no spaces in any argument.
$PreflightExit7 = @('pwsh', '-NoProfile', '-Command', 'exit', '7')
$PreflightSleep = @('pwsh', '-NoProfile', '-Command', 'Start-Sleep', '30')
$Fixtures7 = @('echo', 'deny', 'memory', 'cpu', 'surface', 'throw', 'wait')
$Prereq = @{
    build = @('preflight'); static = @('build'); cases = @('static'); lifecycle = @('cases'); n08 = @('lifecycle')
    'host-nested' = @('n08'); ctrlc = @('n08'); draft = @('host-nested:claude', 'host-nested:codex', 'ctrlc')
    apply = @('draft'); post = @('apply'); 'drive-change' = @('post')
}
$Next = @{
    preflight = 'build'; build = 'static'; static = 'cases'
    cases = 'lifecycle (after the owner checks the snapshots and deletes the cleanup-uncertain* latch)'
    lifecycle = 'n08'; n08 = 'host-nested for both Hosts (directly in each Host app shell, no wrapper) and ctrlc'
    'host-nested' = 'the other Host, ctrlc, and the owner elevated-host.ps1 run, then draft'
    ctrlc = 'host-nested for both Hosts and the owner elevated-host.ps1 run, then draft'
    draft = 'independent review and owner approval of the draft SHA-256, then apply -DraftSha256 <hex>'
    apply = 'the owner elevated C-17 echo (command above), then post'; post = 'drive-change (optional, needs owner approval for this run)'; 'drive-change' = 'record the summary in artifacts'
}

# ---- 공통 보조 ----
function Say([string]$Text) { [Console]::Out.WriteLine($Text) }
function Stop-Usage([string]$Text) { Say "regate: $Text"; exit 2 }

# 속성 경로를 따라가며 없으면 $null이다(StrictMode에서도 안전). 배열 값은 호출하는 쪽이 @()로 감싼다.
function Get-Path($Object, [string[]]$Path) {
    foreach ($k in $Path) {
        if ($Object -is [Collections.IDictionary]) { if (-not $Object.Contains($k)) { return $null }; $Object = $Object[$k]; continue }
        if ($Object -isnot [pscustomobject] -or -not $Object.PSObject.Properties[$k]) { return $null }
        $Object = $Object.$k
    }
    $Object
}
function Test-RunId([string]$Text) { $Text -cmatch '^[0-9]{8}T[0-9]{6}Z-[0-9a-f]{7}\z' }
# UTF-8 바이트 순 정렬·중복 제거(product의 Rust String 정렬과 같다). UTF-16 순서와 다른 문자(서로게이트 쌍)를 위해 바이트 16진 키로 정렬한다.
function Sort-Utf8([string[]]$Items) {
    $set = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($i in $Items) { [void]$set.Add($i) }
    $vals = [string[]]::new($set.Count)
    $set.CopyTo($vals)
    $keys = [string[]]::new($vals.Length)
    for ($i = 0; $i -lt $vals.Length; $i++) { $keys[$i] = [Convert]::ToHexString([Text.Encoding]::UTF8.GetBytes($vals[$i])) }
    [Array]::Sort($keys, $vals, [StringComparer]::Ordinal)
    $vals
}
function Get-Sha256([byte[]]$Bytes) { [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($Bytes)).ToLowerInvariant() }
function Get-FileSha([string]$Path) { Get-Sha256 ([IO.File]::ReadAllBytes($Path)) }
function Write-Text([string]$Path, [string]$Text) { [IO.File]::WriteAllText($Path, $Text, [Text.UTF8Encoding]::new($false)) }
function Write-Atomic([string]$Path, [string]$Text) { Write-Text "$Path.tmp" $Text; [IO.File]::Move("$Path.tmp", $Path, $true) }
function Read-Json([string]$Path) { [IO.File]::ReadAllText($Path) | ConvertFrom-Json }
function Get-Rel([string]$Full) { [IO.Path]::GetRelativePath($Root, $Full).Replace('\', '/') }
function Get-Stamp { '{0:yyyyMMddTHHmmssZ}' -f [DateTime]::UtcNow }
function Get-Safe([string]$Text) {
    $t = $Text -replace [regex]::Escape($Root), '<root>'
    if ($env:USERPROFILE) { $t = $t -replace [regex]::Escape($env:USERPROFILE), '<home>' }
    ($t -split '\r?\n')[0]
}
# 줄마다 JSON 객체를 시도해 Prop을 가진 마지막 객체를 돌려준다(제품 보고서는 한 줄, 앞뒤에 다른 줄이 있어도 된다).
function Find-Json([string]$Text, [string]$Prop) {
    $lines = @($Text -split '\r?\n')
    [Array]::Reverse($lines)
    foreach ($line in $lines) {
        if (-not $line.TrimStart().StartsWith('{')) { continue }
        # 대소문자만 다른 키(C-17 surface의 FFI·ffi)는 ConvertFrom-Json이 거부하므로 -AsHashtable로 다시 읽는다(안쪽은 사전으로 남는다).
        try { $o = $line | ConvertFrom-Json -ErrorAction Stop } catch { try { $o = [pscustomobject]($line | ConvertFrom-Json -AsHashtable -ErrorAction Stop) } catch { continue } }
        if ($o -is [pscustomobject] -and $o.PSObject.Properties[$Prop]) { return $o }
    }
}
# conformance 보고서. elevated-host 기록은 report 문자열 안에 든다.
function Get-Report([string]$Text) {
    $o = Find-Json $Text 'case'
    if ($o) { return $o }
    $r = Find-Json $Text 'report'
    if ($r -and $r.report -is [string]) { Find-Json $r.report 'case' }
}
function Get-CaseVerdict($Rep) {
    $v = Get-Path $Rep 'row', 'verdict'
    if ($null -eq $v) { $v = Get-Path $Rep 'verdict' }
    $v
}
# Ctrl-C 기록: cancel-timeout 보고서이고 첫 실행에 사용자 취소가 실제로 보내졌다(시작 전 분기로 끝난 것이 아니다).
function Test-UserCancel($Rep) {
    if (-not $Rep -or $Rep.case -cne 'cancel-timeout') { return $false }
    $runs = @(Get-Path $Rep 'runs')
    if ($runs.Count -eq 0) { return $false }
    $c = Get-Path $runs[0] 'host', 'cancel'
    (Get-Path $c 'reason') -ceq 'user' -and (Get-Path $c 'sent') -eq $true
}
function Test-SameKey($A, $B) {
    if ($null -eq $A -or $null -eq $B) { return $false }
    foreach ($f in 'cli_sha256', 'worker_sha256', 'release', 'build', 'revision', 'arch') {
        $x = Get-Path $A $f
        if ($null -eq $x -or "$x" -cne "$(Get-Path $B $f)") { return $false }
    }
    $true
}

# ---- 실행 환경 검사: 상승·Administrators 역할·Medium 초과 무결성이면 아무것도 하지 않고 끝난다 ----
Add-Type -Namespace Regate -Name Tok -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("advapi32.dll", SetLastError=true)] public static extern bool GetTokenInformation(System.IntPtr token, int cls, System.IntPtr info, int len, out int ret);
[System.Runtime.InteropServices.DllImport("advapi32.dll")] public static extern System.IntPtr GetSidSubAuthorityCount(System.IntPtr sid);
[System.Runtime.InteropServices.DllImport("advapi32.dll")] public static extern System.IntPtr GetSidSubAuthority(System.IntPtr sid, uint n);
'@
# Narrow no-follow open for the table read (R8): CreateFileW with FILE_FLAG_OPEN_REPARSE_POINT and the attribute read of the same handle,
# both typed with SafeFileHandle so no raw handle value is ever held in a script variable.
Add-Type -Namespace Regate -Name Fs -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet=System.Runtime.InteropServices.CharSet.Unicode, SetLastError=true)] public static extern Microsoft.Win32.SafeHandles.SafeFileHandle CreateFileW(string name, uint access, uint share, System.IntPtr security, uint disposition, uint flags, System.IntPtr template);
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern bool GetFileInformationByHandle(Microsoft.Win32.SafeHandles.SafeFileHandle file, [System.Runtime.InteropServices.Out] byte[] info);
'@
# 읽지 못하면 상승·최고 무결성으로 본다(닫힌 방향). 정보 클래스: 20 TokenElevation, 25 TokenIntegrityLevel.
function Get-TokenState {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $buf = [Runtime.InteropServices.Marshal]::AllocHGlobal(256)
    try {
        $n = 0
        $elevated = $true
        $rid = [uint32]65535
        if ([Regate.Tok]::GetTokenInformation($id.Token, 20, $buf, 4, [ref]$n)) { $elevated = [Runtime.InteropServices.Marshal]::ReadInt32($buf) -ne 0 }
        if ([Regate.Tok]::GetTokenInformation($id.Token, 25, $buf, 256, [ref]$n)) {
            $sid = [Runtime.InteropServices.Marshal]::ReadIntPtr($buf)
            $cnt = [Runtime.InteropServices.Marshal]::ReadByte([Regate.Tok]::GetSidSubAuthorityCount($sid))
            $rid = [uint32][Runtime.InteropServices.Marshal]::ReadInt32([Regate.Tok]::GetSidSubAuthority($sid, [uint32]($cnt - 1)))
        }
        $admin = [Security.Principal.WindowsPrincipal]::new($id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        [pscustomobject]@{ Elevated = $elevated; Admin = $admin; Rid = $rid }
    } finally {
        [Runtime.InteropServices.Marshal]::FreeHGlobal($buf)
        $id.Dispose()
    }
}
$Token = Get-TokenState
if ($Token.Elevated -or $Token.Admin -or $Token.Rid -gt 0x2000) {
    Say 'regate: refused (elevated, Administrators role or above Medium integrity); nothing was done.'
    exit 2
}

# ---- External commands: all run under tether --timeout N --; stdout goes to OutFile and stderr to OutFile.err ----
# The one place that builds the supervisor argument list: a limit below 1 s or above 10800 s and an empty command are refused.
# (--timeout 0 means no limit and is for the owner's terminal only.)
function Get-SupervisorArgv([int]$Seconds, [string[]]$Cmd) {
    if ($Seconds -lt 1 -or $Seconds -gt $SupervisorMaxSeconds) { throw "supervisor limit must be 1..$SupervisorMaxSeconds s, got $Seconds" }
    if (-not $Cmd -or [string]::IsNullOrWhiteSpace($Cmd[0])) { throw 'supervisor command is empty' }
    @('--timeout', "$Seconds", '--') + $Cmd
}
function Invoke-Job([int]$Seconds, [string[]]$Cmd, [string]$OutFile) {
    $a = Get-SupervisorArgv $Seconds $Cmd
    if ($OutFile) { $out = & tether @a 2>"$OutFile.err" } else { $out = & tether @a 2>$null }
    $code = $LASTEXITCODE
    $text = (@($out | ForEach-Object { "$_" })) -join $LF
    if ($OutFile) { Write-Text $OutFile ($text + $LF) }
    [pscustomobject]@{ Code = $code; Text = $text }
}
function Get-OwnerEchoText([string]$RunId) {
    $c = 'tether ' + ((Get-SupervisorArgv 60 @($CliRel, 'run-code', '--code', "$Fixtures/run-code/echo.js")) -join ' ')
    "owner command (administrator terminal, repository root, pwsh): $c > .local/proofs/regate/$RunId/elevated-echo.json"
}
# Return-status boundary of one n08 attempt (spec R9). The observer's evidence counts only after the observer's own normal exit:
# any other code (the supervisor's 124, 125, 126 and 137 included, or no integer at all) is a supervisor failure, never "pass" or "not pass".
# Test-N08Admissible is the one predicate: the guarded reader and the pure classifier both use it.
function Test-N08Admissible($Code) { $Code -is [int] -and $Code -eq $N08NormalExit }
function Test-N08Summary($Sum) {
    [bool]($Sum -and ([string](Get-Path $Sum 'verdict_hint')).StartsWith('review:') -and (Get-Path $Sum 'gap_count') -eq 0 -and (Get-Path $Sum 'product_sockets') -eq 0 -and (Get-Path $Sum 'unexpected_product_processes') -eq 0)
}
# Pure: the supervisor code and the already read summary value in, the attempt label out.
function Get-N08Attempt($Code, $Summary) {
    if (-not (Test-N08Admissible $Code)) { return 'supervisor-failed:' + $(if ($Code -is [int]) { $Code } else { 'unknown' }) }
    if (Test-N08Summary $Summary) { 'pass' } else { 'not pass' }
}
# Guarded I/O: for a code that is not admissible nothing is listed or read (empty result). Otherwise it lists the files the observer
# newly wrote (names not in Before) and reads the summary line of the single observer jsonl.
function Read-N08Evidence($Code, [string]$Dir, [string[]]$Before) {
    $res = [pscustomobject]@{ New = @(); Summary = $null }
    if (-not (Test-N08Admissible $Code)) { return $res }
    $res.New = @(Get-ChildItem -LiteralPath $Dir -File -ErrorAction SilentlyContinue | Where-Object { $_.Name -cnotin $Before } | Sort-Object Name)
    $obs = @($res.New | Where-Object { $_.Name -cmatch '^observer-.*\.jsonl\z' })
    if ($obs.Count -eq 1) {
        foreach ($l in [IO.File]::ReadLines($obs[0].FullName)) {
            if ($l -like '*"kind":"summary"*') { $o = $l | ConvertFrom-Json; if ($o.kind -ceq 'summary') { $res.Summary = $o } }
        }
    }
    $res
}

# ---- 단계 상태: 점검 목록·증거 파일·기록 ----
$script:Checks = [Collections.Generic.List[object]]::new()
$script:Files = [Collections.Generic.List[string]]::new()
$script:Data = [ordered]@{}
$script:Recorded = $false
$script:Finished = $false
$script:StepDir = $null
$script:Attempt = 0
$script:Key = ''
$script:RunDir = ''
$script:StateFile = ''
$script:Head = ''
$script:ExitCode = 1
$script:BuildKey = $null

# Block이면 실패해도 FAIL이 아니라 BLOCKED다(조건을 갖추지 못해 시험하지 못함).
function Add-Check([string]$Name, $Ok, [string]$Detail = '', [switch]$Block) {
    $script:Checks.Add([pscustomobject]@{ name = $Name; ok = [bool]$Ok; detail = $Detail; block = [bool]$Block })
}
function Test-AnyFail { @($script:Checks | Where-Object { -not $_.ok }).Count -gt 0 }
function StepFile([string]$Name) { Join-Path $script:StepDir $Name }
function New-StepDir([string]$Name) {
    $n = 1
    while (Test-Path -LiteralPath (Join-Path $script:RunDir "$Name-$n")) { $n++ }
    $script:StepDir = Join-Path $script:RunDir "$Name-$n"
    $script:Attempt = $n
    [void](New-Item -ItemType Directory -Path $script:StepDir)
}
function Get-State { if (Test-Path -LiteralPath $script:StateFile) { Read-Json $script:StateFile } }
function Add-State($Entry) {
    $s = Get-State
    if (-not $s) { $s = [pscustomobject]@{ id = $Run; head = $script:Head; steps = @() } }
    $s.steps = @($s.steps) + [pscustomobject]$Entry
    Write-Atomic $script:StateFile ($s | ConvertTo-Json -Depth 8)
}
# 단계의 마지막 PASS 기록. build 뒤 단계는 마지막 build PASS보다 늦은 기록만 센다(새 build가 앞선 결과를 무효로 만든다).
function Get-Pass([string]$Name) {
    $s = Get-State
    if (-not $s) { return $null }
    $all = @($s.steps)
    $b = -1
    for ($i = 0; $i -lt $all.Count; $i++) { if ($all[$i].step -ceq 'build' -and $all[$i].verdict -ceq 'PASS') { $b = $i } }
    for ($i = $all.Count - 1; $i -ge 0; $i--) {
        if ($all[$i].step -ceq $Name -and $all[$i].verdict -ceq 'PASS' -and ($Name -in @('preflight', 'build') -or $i -gt $b)) { return $all[$i] }
    }
}
# 점검 결과로 판정을 정해 state.json에 덧붙이고 출력한다. 중단(Ctrl-C)·예외로 끝나도 finally에서 한 번만 부른다.
function Complete-Step {
    if ($script:Recorded) { return }
    $script:Recorded = $true
    if (-not $script:Finished) { Add-Check 'step ran to completion' $false }
    $fail = @($script:Checks | Where-Object { -not $_.ok -and -not $_.block }).Count
    $blocked = @($script:Checks | Where-Object { -not $_.ok -and $_.block }).Count
    $verdict = if ($fail) { 'FAIL' } elseif ($blocked) { 'BLOCKED' } elseif ($script:Checks.Count) { 'PASS' } else { 'FAIL' }
    $script:ExitCode = [int]($verdict -cne 'PASS')
    $dir = if ($script:StepDir) { Get-Rel $script:StepDir } else { '' }
    $summary = @($script:Checks | ForEach-Object { '{0} {1}' -f $(if ($_.ok) { 'PASS' } else { 'FAIL' }), $_.name })
    Add-State ([ordered]@{ step = $script:Key; attempt = $script:Attempt; verdict = $verdict; at = (Get-Stamp); dir = $dir; files = @($script:Files); data = $script:Data; checks = $summary })
    Say "$($script:Key): $verdict"
    foreach ($c in $script:Checks) { Say ('  {0} {1}{2}' -f $(if ($c.ok) { 'PASS' } else { 'FAIL' }), $c.name, $(if ($c.detail) { ': ' + $c.detail } else { '' })) }
    if ($dir) { Say "dir: $dir" }
    $name = $script:Key -replace ':.*$', ''
    if ($verdict -ceq 'PASS') { Say "next: $($Next[$name])" } else { Say 'next: fix the cause and run the same step again (a new attempt directory is used)' }
}

# ---- 환경 조회 ----
# 지속 잠금: cleanup-uncertain*(대소문자 무시)·stale-gate-row.
function Get-Locks {
    $d = Join-Path $Root '.local\runs'
    if (-not (Test-Path -LiteralPath $d)) { return @() }
    @(Get-ChildItem -LiteralPath $d -Force | Where-Object { $_.Name -like 'cleanup-uncertain*' -or $_.Name -eq 'stale-gate-row' } | ForEach-Object { $_.Name })
}
function Test-RegKey([string]$SubKey) {
    $k = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($SubKey)
    if ($k) { $k.Dispose(); return $true }
    $false
}
function Get-Images {
    [pscustomobject]@{ Cli = Get-FileSha (Join-Path $Root $CliRel); Worker = Get-FileSha (Join-Path $Root $WorkerRel) }
}
function Initialize-BuildKey {
    $c = Get-Pass 'cases'
    $script:BuildKey = Get-Path (Read-Json (Join-Path $Root $c.data.doctor)) 'probe', 'key'
}
function Get-Doctor([string]$Name) {
    $r = Invoke-Job 60 @($CliRel, 'doctor', '--json') (StepFile $Name)
    [pscustomobject]@{ Code = $r.Code; Json = (Find-Json $r.Text 'verdict'); Text = $r.Text }
}

# ---- R8: the pre-row doctor report guard (pure apart from the injected table reader) ----
# Strict ordinal text equality. -ceq compares with the invariant culture and can ignore characters such as an embedded NUL, so it is
# never used for report or record text. Both sides must be real strings (a one-element array is not a string).
function Test-Ord($A, $B) { $A -is [string] -and $B -is [string] -and [string]::Equals($A, $B, [StringComparison]::Ordinal) }
function Test-JsonKind($E, [string]$Kind) { $E -is [Text.Json.JsonElement] -and [string]::Equals($E.ValueKind.ToString(), $Kind, [StringComparison]::Ordinal) }
# The one member named $Name of a JSON object element; $null when it is absent or repeated (ordinal name compare, no coercion).
function Get-JsonMember($Obj, [string]$Name) {
    if (-not (Test-JsonKind $Obj 'Object')) { return $null }
    $hits = [Collections.Generic.List[Text.Json.JsonElement]]::new()
    foreach ($p in $Obj.EnumerateObject()) { if ([string]::Equals($p.Name, $Name, [StringComparison]::Ordinal)) { $hits.Add($p.Value) } }
    if ($hits.Count -eq 1) { return $hits[0] }
    $null
}
function Get-JsonString($E) { if (Test-JsonKind $E 'String') { return $E.GetString() }; $null }
# A JSON number written as a plain unsigned decimal integer within u32 (no sign, fraction, exponent or leading zero); else $null.
function Get-JsonU32($E) {
    if (-not (Test-JsonKind $E 'Number')) { return $null }
    $t = $E.GetRawText()
    $v = [uint32]0
    if ($t -cmatch '^(0|[1-9][0-9]{0,9})\z' -and [uint32]::TryParse($t, [Globalization.NumberStyles]::None, [Globalization.CultureInfo]::InvariantCulture, [ref]$v)) { return [int64]$v }
    $null
}
# A hash property of the build record or of the fresh image record as an exact scalar lower-case SHA-256 string. The property value is read
# without enumeration (Get-Path would unroll a one-element array into its element); any other type or shape, a missing property and a
# property name that differs in case give $null.
function Get-HashProp($Obj, [string]$Name) {
    if ($Obj -isnot [pscustomobject]) { return $null }
    $p = $Obj.PSObject.Properties[$Name]
    if ($null -eq $p -or -not [string]::Equals($p.Name, $Name, [StringComparison]::Ordinal)) { return $null }
    $v = $p.Value
    if ($v -is [string] -and $v -cmatch '^[0-9a-f]{64}\z') { return $v }
    $null
}
# The whole stdout of the pre-row doctor must be one strict single-line JSON report that proves "no row for this key" for exactly this
# build on a supported host (spec R8). Returns the failed conditions (fixed texts, no report content); empty means every one holds.
# $Build is the recorded build data (cli, worker), $Fresh the freshly read images (Cli, Worker), $TableRead a script block that returns the
# SHA-256 of the table file or $null; it runs only after every other condition holds, so a rejected report causes no table I/O.
# $Locks are the persistent lock names. The release, build and UBR against the operator's baseline are not judged here: the operator
# compares them (R8); this only proves the report is consistent with itself, the images, the table and the locks, as read one after the other.
function Test-PreRowDoctor($Code, [string]$Text, $Build, $Fresh, $TableRead, $Locks) {
    $errs = [Collections.Generic.List[string]]::new()
    $need = { param([string]$What, $Ok) if (-not $Ok) { $errs.Add($What) } }
    $sha = { param($S) $S -is [string] -and $S -cmatch '^[0-9a-f]{64}\z' }
    & $need 'doctor exit code is exactly 3' ($Code -is [int] -and $Code -eq 3)
    $t = $Text.Trim()
    $doc = $null
    if ($t -cmatch '^\{[^\r\n]*\}\z') { try { $doc = [Text.Json.JsonDocument]::Parse($t) } catch { $doc = $null } }
    & $need 'stdout is exactly one single-line JSON object' ($null -ne $doc)
    if ($null -eq $doc) { return $errs.ToArray() }
    try {
        $r = $doc.RootElement
        $hostObj = Get-JsonMember $r 'host'
        $probe = Get-JsonMember $r 'probe'
        $key = Get-JsonMember $probe 'key'
        & $need 'verdict is MissingCapability' (Test-Ord (Get-JsonString (Get-JsonMember $r 'verdict')) 'MissingCapability')
        & $need 'host.supported is true' (Test-JsonKind (Get-JsonMember $hostObj 'supported') 'True')
        & $need 'host.arch is X64 and key.arch is x64' ((Test-Ord (Get-JsonString (Get-JsonMember $hostObj 'arch')) 'X64') -and (Test-Ord (Get-JsonString (Get-JsonMember $key 'arch')) 'x64'))
        $disp = Get-JsonString (Get-JsonMember $hostObj 'displayVersion')
        $hb = Get-JsonU32 (Get-JsonMember $hostObj 'build')
        $hr = Get-JsonU32 (Get-JsonMember $hostObj 'revision')
        $kb = Get-JsonU32 (Get-JsonMember $key 'build')
        $kr = Get-JsonU32 (Get-JsonMember $key 'revision')
        & $need 'key release equals host displayVersion' (-not [string]::IsNullOrEmpty($disp) -and (Test-Ord (Get-JsonString (Get-JsonMember $key 'release')) $disp))
        & $need 'key build equals host build (plain u32 numbers)' ($null -ne $hb -and $null -ne $kb -and $hb -eq $kb)
        & $need 'key revision equals host revision (plain u32 numbers)' ($null -ne $hr -and $null -ne $kr -and $hr -eq $kr)
        $kc = Get-JsonString (Get-JsonMember $key 'cli_sha256')
        $kw = Get-JsonString (Get-JsonMember $key 'worker_sha256')
        $pc = Get-JsonString (Get-JsonMember $probe 'cli_sha256')
        $pw = Get-JsonString (Get-JsonMember $probe 'worker_sha256')
        $bc = Get-HashProp $Build 'cli'
        $bw = Get-HashProp $Build 'worker'
        $fc = Get-HashProp $Fresh 'Cli'
        $fw = Get-HashProp $Fresh 'Worker'
        & $need 'recorded build and fresh image hashes are exact scalar lower-case SHA-256 strings' ($null -ne $bc -and $null -ne $bw -and $null -ne $fc -and $null -ne $fw)
        & $need 'CLI hash: key, probe, recorded build and fresh image agree (lower-case SHA-256 text)' ((& $sha $kc) -and (Test-Ord $kc $pc) -and (Test-Ord $kc $bc) -and (Test-Ord $kc $fc))
        & $need 'Worker hash: key, probe, recorded build and fresh image agree (lower-case SHA-256 text)' ((& $sha $kw) -and (Test-Ord $kw $pw) -and (Test-Ord $kw $bw) -and (Test-Ord $kw $fw))
        $tb = Get-JsonString (Get-JsonMember $probe 'gate_table_sha256')
        & $need 'probe.gate_table_sha256 is lower-case SHA-256 text' (& $sha $tb)
        & $need 'probe.row_matched is false' (Test-JsonKind (Get-JsonMember $probe 'row_matched') 'False')
        & $need 'probe.reason is exactly "no row for this key"' (Test-Ord (Get-JsonString (Get-JsonMember $probe 'reason')) 'no row for this key')
        & $need 'cleanupLatch is present and null' (Test-JsonKind (Get-JsonMember $r 'cleanupLatch') 'Null')
        & $need 'staleGateRow is false' (Test-JsonKind (Get-JsonMember $r 'staleGateRow') 'False')
        $rl = Get-JsonMember $r 'runLocks'
        & $need 'runLocks is an empty array' ((Test-JsonKind $rl 'Array') -and $rl.GetArrayLength() -eq 0)
        & $need 'no persistent lock file under .local/runs' (@($Locks).Count -eq 0)
        if ($errs.Count -eq 0) {
            $ts = $null
            if ($TableRead -is [scriptblock]) { try { $ts = & $TableRead } catch { $ts = $null } }
            & $need 'probe.gate_table_sha256 equals the SHA-256 of the bounded, plain, non-reparse table file' (Test-Ord $tb $ts)
        }
    } finally { $doc.Dispose() }
    $errs.ToArray()
}
# Plain-file rule of gate.rs: neither a directory (0x10) nor a reparse point (0x400). Test-NoReparse is the same rule for a parent directory.
function Test-PlainAttr([int64]$Attr) { ($Attr -band 0x410) -eq 0 }
function Test-NoReparse([int64]$Attr) { ($Attr -band 0x400) -eq 0 }
# SHA-256 of the gate table, mirroring gate.rs load_table: the parent directories are not reparse points; the file is opened read-only with
# read sharing only and without following a link (FILE_FLAG_OPEN_REPARSE_POINT); the same handle is checked to be a plain file and is read
# for at most $Max + 1 bytes, with more than $Max bytes refused. $null on any refusal, with no detail. Every handle is released on all exits.
function Get-BoundedFileSha([string]$Path, [int]$Max, [string[]]$Parents) {
    $fs = $null
    $h = $null
    try {
        foreach ($d in $Parents) { if (-not (Test-NoReparse ([int64][IO.File]::GetAttributes($d)))) { return $null } }
        # The marshaller returns the native handle already owned by a SafeFileHandle, straight into $h that the finally block disposes.
        $h = [Regate.Fs]::CreateFileW($Path, [uint32]2147483648, 1, [IntPtr]::Zero, 3, 0x00200000, [IntPtr]::Zero)
        if ($h.IsInvalid) { return $null }
        $info = [byte[]]::new(52)
        if (-not [Regate.Fs]::GetFileInformationByHandle($h, $info)) { return $null }
        if (-not (Test-PlainAttr ([BitConverter]::ToUInt32($info, 0)))) { return $null }
        $fs = [IO.FileStream]::new($h, [IO.FileAccess]::Read, 1, $false)
        $buf = [byte[]]::new($Max + 1)
        $n = 0
        while ($n -lt $buf.Length) {
            $got = $fs.Read($buf, $n, $buf.Length - $n)
            if ($got -le 0) { break }
            $n += $got
        }
        if ($n -gt $Max) { return $null }
        $data = [byte[]]::new($n)
        [Array]::Copy($buf, $data, $n)
        return (Get-Sha256 $data)
    } catch { return $null } finally {
        if ($null -ne $fs) { $fs.Dispose() }
        if ($null -ne $h) { $h.Dispose() }
    }
}

# ---- 잔여물 snapshot 비교: 시각 필드(at)를 뺀 모든 필드가 같아야 한다. 목록은 순서 없이 비교하고, DropLocks면 B의 runs에서
# cleanup-uncertain* 항목만 뺀다(child-deny-launcher-exit가 남기는 회수 잠금) ----
function Get-SnapValue($S, [string]$Name, [bool]$Drop) {
    $p = $S.PSObject.Properties[$Name]
    if (-not $p) { return '<absent>' }
    $v = $p.Value
    if ($v -is [array]) {
        $items = @($v)
        if ($Drop -and $Name -ceq 'runs') { $items = @($items | Where-Object { "$_" -notlike 'cleanup-uncertain*' }) }
        return (@(Sort-Utf8 @($items | ForEach-Object { ConvertTo-Json $_ -Compress -Depth 6 })) -join $LF)
    }
    ConvertTo-Json $v -Compress -Depth 6
}
# 직후 snapshot의 차이가 acno뿐이고 바뀐 항목이 모두 이 보고서 실행의 container_sid인가(OS의 AppContainer 이름 객체 정리 지연,
# 2026-12-10 소유자 결정). 맞으면 Invoke-Case가 5초 간격으로 최대 30초 다시 찍는다.
function Test-OwnAcnoOnly($Before, $After, $Rep, [bool]$Launcher) {
    if (-not $Before -or -not $After) { return $false }
    $d = @(Compare-Snapshot $Before $After -DropLocks:$Launcher)
    if ($d.Count -ne 1 -or $d[0] -cne 'acno') { return $false }
    $own = @(@(Get-Path $Rep 'runs') | ForEach-Object { Get-Path $_ 'host', 'container_sid' } | Where-Object { $_ -is [string] -and $_ })
    $b = @(Get-Path $Before 'acno'); $a = @(Get-Path $After 'acno')
    $changed = @(@($a | Where-Object { $_ -cnotin $b }) + @($b | Where-Object { $_ -cnotin $a }))
    $changed.Count -gt 0 -and @($changed | Where-Object { $_ -cnotin $own }).Count -eq 0
}
# lifecycle-fault의 마지막 표본 Host는 강제 종료돼 run 디렉터리 하나(deny-list.txt만)를 남기고, 다음 Host 시작 정리가
# 지운다(2026-12-10 소유자 결정). 직후 차이가 runs뿐이고 사라진 항목 없이 새 항목이 마지막 표본의 run_id 하나일 때만 그 이름을 돌려준다.
function Get-LastSampleRun($Before, $After, $Rep) {
    if (-not $Before -or -not $After -or -not $Rep) { return $null }
    $d = @(Compare-Snapshot $Before $After)
    if ($d.Count -ne 1 -or $d[0] -cne 'runs') { return $null }
    $b = @(Get-Path $Before 'runs'); $a = @(Get-Path $After 'runs')
    $added = @($a | Where-Object { $_ -cnotin $b })
    $samples = @(Get-Path $Rep 'samples')
    $last = if ($samples.Count) { Get-Path $samples[-1] 'run_id' }
    if (@($b | Where-Object { $_ -cnotin $a }).Count -or $added.Count -ne 1 -or $added[0] -isnot [string] -or $added[0] -cnotmatch '^[0-9a-f]{32}\z' -or $added[0] -cne $last) { return $null }
    $added[0]
}
function Compare-Snapshot($A, $B, [switch]$DropLocks) {
    $diff = [Collections.Generic.List[string]]::new()
    $names = @($A.PSObject.Properties.Name + $B.PSObject.Properties.Name | Select-Object -Unique)
    foreach ($n in $names) {
        if ($n -ceq 'at') { continue }
        if ((Get-SnapValue $A $n $false) -cne (Get-SnapValue $B $n ([bool]$DropLocks))) { $diff.Add($n) }
    }
    $diff.ToArray()
}

# ---- 행 초안 규칙(순수 함수: 보고서·doctor·직전 행을 받아 초안과 미충족 목록을 낸다) ----
# Entries: Path(저장소 상대), Sha(SHA-256), Gates(그 파일이 증거인 관문), Report(conformance 보고서 또는 $null).
function New-Draft($Build, $Doctor, $Prev, $Entries) {
    $unmet = [Collections.Generic.List[string]]::new()
    $key = Get-Path $Doctor 'probe', 'key'
    $edition = Get-Path $Doctor 'host', 'edition'
    $drives = @(Get-Path $Doctor 'probe', 'drive_types')
    if (-not $key) { $unmet.Add('doctor has no key') }
    elseif ($key.cli_sha256 -cne $Build.Cli -or $key.worker_sha256 -cne $Build.Worker) { $unmet.Add('doctor key differs from the build images') }
    if ($edition -isnot [string] -or $edition -cnotmatch '^[ -~]{1,64}\z') { $unmet.Add('doctor has no edition') }
    if ($drives.Count -eq 0 -or @($drives | Where-Object { $_ -cnotin $DriveTypes }).Count) { $unmet.Add('doctor drive_types missing or unknown') }
    $tokens = $null
    $sub = $null
    $deny = @()
    $kinds = [Collections.Generic.List[string]]::new()
    foreach ($e in $Entries) {
        $rep = $e.Report
        if ($null -eq $rep) { continue }
        $k = Get-Path $rep 'probe', 'key'
        if (-not $k) { $unmet.Add("$($e.Path): report has no key") }
        elseif (-not (Test-SameKey $k $key)) { $unmet.Add("$($e.Path): report key differs from the build key") }
        foreach ($one in @(Get-Path $rep 'runs')) {
            $t = Get-Path $one 'host', 'worker_token'
            if ($null -eq $t) { continue }
            $set = @(Sort-Utf8 @($t))
            if ($null -eq $tokens) { $tokens = $set }
            elseif (($set -join $LF) -cne ($tokens -join $LF)) { $unmet.Add("$($e.Path): Worker token set differs") }
        }
        $v = Get-Path $rep 'subtree_dacl', 'verdict_sha256'
        if ($v -is [string] -and $v) {
            $mod = @(Get-Path $rep 'subtree_dacl', 'modifiable_entries')
            $unr = @(Get-Path $rep 'subtree_dacl', 'unreadable_entries')
            $list = @(Sort-Utf8 @(@($mod + $unr) | Where-Object { $null -ne $_ } | ForEach-Object { [string]$_.path }))
            if ($null -eq $sub) { $sub = $v; $deny = $list }
            elseif ($v -cne $sub -or ($list -join $LF) -cne ($deny -join $LF)) { $unmet.Add("$($e.Path): subtree DACL verdict hash or deny list differs") }
        }
        $kind = Get-Path $rep 'host_token', 'kind'
        if ($kind -is [string]) { $kinds.Add($kind) }
    }
    if ($null -eq $tokens) { $unmet.Add('no run reached Ready (no Worker token set)') }
    if ($null -eq $sub) { $unmet.Add('no report with a subtree DACL verdict hash') }
    $kindSet = @(Sort-Utf8 $kinds.ToArray())
    if ($kindSet.Count -eq 0) { $unmet.Add('no Host token kind in the reports') }
    foreach ($k in $kindSet) { if ($k -cnotin $TokenKinds) { $unmet.Add("Host token kind '$k' is not accepted by the table") } }
    foreach ($p in $deny) {
        if ($p -cnotmatch '^readonly[01](\\[^\\/:\x00]+)*\z' -or $p -match '(^|\\)\.\.?(\\|\z)') { $unmet.Add('deny_list entry is not a readonlyN-relative path'); break }
    }
    $parent = $null
    $ledgers = @{}
    if ($null -eq $Prev) { $unmet.Add('no previous row (parent_job and ledgers cannot be carried over)') }
    else {
        $parent = Get-Path $Prev 'parent_job'
        if ($parent -isnot [bool]) { $unmet.Add('previous row has no parent_job') }
        foreach ($g in @(Get-Path $Prev 'gates')) { if ($null -ne $g) { $ledgers[[string](Get-Path $g 'gate')] = [string](Get-Path $g 'ledger') } }
    }
    $lists = [ordered]@{}
    $gateRows = [Collections.Generic.List[object]]::new()
    foreach ($id in $GateIds) {
        $by = [hashtable]::new([StringComparer]::Ordinal)
        foreach ($e in $Entries) { if ($id -cin @($e.Gates)) { $by[$e.Path] = $e.Sha } }
        if ($by.Count -eq 0) { $unmet.Add("$($id): no evidence file"); continue }
        $text = (@(Sort-Utf8 @($by.Keys)) | ForEach-Object { "$($by[$_])  $_" + $LF }) -join ''
        $lists[$id] = $text
        $ledger = ''
        if ($ledgers.ContainsKey($id) -and $ledgers[$id]) { $ledger = $ledgers[$id] } elseif ($Prev) { $unmet.Add("$($id): no previous ledger") }
        $gateRows.Add([ordered]@{ gate = $id; ledger = $ledger; evidence_sha256 = (Get-Sha256 ([Text.Encoding]::UTF8.GetBytes($text))) })
    }
    if ($unmet.Count) { return [pscustomobject]@{ Unmet = $unmet.ToArray(); Row = $null; Lists = $lists; Compare = $null } }
    $row = [ordered]@{
        key = [ordered]@{ cli_sha256 = $key.cli_sha256; worker_sha256 = $key.worker_sha256; release = $key.release; build = [int]$key.build; revision = [uint32]$key.revision; arch = $key.arch }
        edition = $edition
        drive_types = @(Sort-Utf8 $drives)
        worker_token = @($tokens)
        subtree_dacl_sha256 = $sub
        deny_list = @($deny)
        gates = $gateRows.ToArray()
        host_token_kinds = $kindSet
        parent_job = $parent
        approved_at = $null
    }
    # 표는 64 KiB 상한이 있다(approved_at 값 길이를 더해 어림한다).
    $size = [Text.Encoding]::UTF8.GetByteCount(([ordered]@{ version = 1; rows = @($row) } | ConvertTo-Json -Compress -Depth 8)) + 32
    if ($size -gt $TableMax) { return [pscustomobject]@{ Unmet = @('the gate table would exceed 64 KiB'); Row = $null; Lists = $lists; Compare = $null } }
    $same = { param($a, $b) if ((ConvertTo-Json $a -Compress -Depth 6) -ceq (ConvertTo-Json $b -Compress -Depth 6)) { 'same' } else { 'different' } }
    $cmp = [ordered]@{
        key = if (Test-SameKey (Get-Path $Prev 'key') $key) { 'same' } else { 'different' }
        edition = & $same (Get-Path $Prev 'edition') $edition
        drive_types = & $same @(Get-Path $Prev 'drive_types') $row.drive_types
        worker_token = & $same @(Get-Path $Prev 'worker_token') $row.worker_token
        subtree_dacl_sha256 = & $same (Get-Path $Prev 'subtree_dacl_sha256') $sub
        deny_list = & $same @(Get-Path $Prev 'deny_list') $row.deny_list
        host_token_kinds = & $same @(Get-Path $Prev 'host_token_kinds') $row.host_token_kinds
        parent_job = & $same $parent (Get-Path $Prev 'parent_job')
    }
    [pscustomobject]@{ Unmet = @(); Row = $row; Lists = $lists; Compare = $cmp }
}

# apply 전 입력 대조: 초안 SHA-256이 지정 값과 같고, 증거 목록과 그 안의 각 파일 SHA-256이 초안 때와 같아야 한다. 오류 목록을 낸다.
function Test-ApplyInputs([string]$Dir, [string]$Base, [string]$Sha) {
    $errs = [Collections.Generic.List[string]]::new()
    $draft = Join-Path $Dir 'draft.json'
    if (-not (Test-Path -LiteralPath $draft)) { return @('draft.json is missing') }
    if ((Get-FileSha $draft) -cne $Sha) { return @('draft SHA-256 differs from the given value') }
    foreach ($g in @((Read-Json $draft).gates)) {
        $list = Join-Path $Dir "evidence-$($g.gate).txt"
        if (-not (Test-Path -LiteralPath $list) -or (Get-FileSha $list) -cne $g.evidence_sha256) { $errs.Add("$($g.gate): evidence list changed"); continue }
        foreach ($line in @([IO.File]::ReadAllText($list) -split $LF | Where-Object { $_ })) {
            $rel = $line.Substring(66)
            $full = Join-Path $Base $rel
            if (-not (Test-Path -LiteralPath $full) -or (Get-FileSha $full) -cne $line.Substring(0, 64)) { $errs.Add("$($g.gate): $rel changed") }
        }
    }
    $errs.ToArray()
}

# manifest의 images 두 해시만 바꾼 새 본문. 각 해시 필드가 정확히 하나가 아니면 $null이다.
function Update-ManifestText([string]$Text, [string]$Cli, [string]$Worker) {
    foreach ($pair in @(@('cli_sha256', $Cli), @('worker_sha256', $Worker))) {
        $ms = [regex]::Matches($Text, '"' + $pair[0] + '"\s*:\s*"([0-9a-f]{64})"')
        if ($ms.Count -ne 1) { return $null }
        $g = $ms[0].Groups[1]
        $Text = $Text.Substring(0, $g.Index) + $pair[1] + $Text.Substring($g.Index + $g.Length)
    }
    $Text
}

# C-17 기대(run-code-slice plan C-17 표, wait는 maint-2026-12 spec §4). R은 run-code JSON, Code는 종료 코드다.
function Test-C17([string]$Id, $R, [int]$Code) {
    if ($null -eq $R) { return $false }
    $done = $Code -eq 0 -and $R.status -ceq 'completed' -and $R.cleanup -ceq 'verified'
    $calls = @($R.calls)
    $value = Get-Path $R 'output', 'value'
    $failed = { param($name, $stage) $Code -eq 1 -and $R.status -ceq 'failed' -and (Get-Path $R 'error', 'code') -ceq $name -and $R.cleanup -ceq 'verified' -and ($null -eq $stage -or (Get-Path $R 'error', 'stage') -ceq $stage) }
    switch ($Id) {
        'echo' { return $done -and $calls.Count -eq 1 -and $calls[0].call_id -eq 0 -and $calls[0].state -ceq 'response_received' -and ((ConvertTo-Json $value -Compress -Depth 8) -match 'synthetic') }
        'deny' { return $done -and @($value).Count -eq 3 -and @(@($value) | Where-Object { $_ -cne 'AuthorizationDenied' }).Count -eq 0 -and $calls.Count -eq 3 -and @($calls | Where-Object { $_.state -cne 'not_dispatched' }).Count -eq 0 }
        { $_ -in 'memory', 'cpu' } { return (& $failed 'ResourceLimitExceeded' 'Running') }
        'surface' {
            $vals = @(if ($value -is [Collections.IDictionary]) { $value.Values } elseif ($value -is [pscustomobject]) { $value.PSObject.Properties | ForEach-Object { $_.Value } })
            return $done -and $vals.Count -gt 0 -and @($vals | Where-Object { $_ -cne 'undefined' }).Count -eq 0
        }
        'throw' { return (& $failed 'RuntimeError' $null) }
        'wait' { return $done -and $value -ceq 'waited' -and $calls.Count -eq 0 }
    }
    $false
}

# ---- 단계 ----
function Step-Preflight {
    $tether = Get-Command tether -CommandType Application -ErrorAction SilentlyContinue
    Add-Check 'tether resolves' ([bool]$tether)
    if (-not $tether) { return }
    $e7 = Invoke-Job 60 $PreflightExit7 (StepFile 'tether-exit7.txt')
    Add-Check 'tether returns the command exit code (synthetic exit 7)' ($e7.Code -eq 7) "code=$($e7.Code)"
    $dl = Invoke-Job 1 $PreflightSleep (StepFile 'tether-deadline.txt')
    Add-Check 'tether 1 s limit on a fixed sleeping command returns 124' ($dl.Code -eq 124) "code=$($dl.Code)"
    Add-Check 'non-elevated, Medium integrity' ((-not $Token.Elevated) -and $Token.Rid -eq 0x2000)
    $g = Invoke-Job 60 @('git', 'status', '--porcelain') (StepFile 'git-status.txt')
    Add-Check 'git status --porcelain is empty' ($g.Code -eq 0 -and $g.Text.Trim() -eq '')
    $c = Invoke-Job 60 @('cargo', '+1.100.1', '--version') (StepFile 'cargo-version.txt')
    Add-Check 'toolchain 1.100.1' ($c.Code -eq 0 -and $c.Text -match '^cargo 1\.100\.1 ')
    Add-Check 'no cleanup latch or stale-gate-row' (@(Get-Locks).Count -eq 0)
    Add-Check 'no codemode* process' (@(Get-Process -Name 'codemode*' -ErrorAction SilentlyContinue).Count -eq 0)
    $pending = (Test-RegKey 'SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired') -or (Test-RegKey 'SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending')
    Add-Check 'no restart-pending key' (-not $pending)
    # 스크립트는 온라인 조회를 하지 않는다. 월간 창 확인은 증거 기록에 손으로 적는다.
    Say 'record by hand: monthly window (mxc release, Dependabot PRs and alerts, new rquickjs/toolchain/rmcp versions); this script does not query online'
    $script:Data['monthly_window'] = 'record by hand'
}

function Step-Build {
    $b = @('cargo', '+1.100.1', 'build', '--locked', '--release', '--target', $Triple, '-p', 'codemode-cli', '-p', 'codemode-worker')
    $r1 = Invoke-Job 900 $b (StepFile 'build-1.txt')
    Add-Check 'C-05 release build' ($r1.Code -eq 0)
    if (Test-AnyFail) { return }
    $h1 = Get-Images
    $cl = Invoke-Job 300 @('cargo', '+1.100.1', 'clean', '--locked', '--release', '--target', $Triple, '-p', 'rquickjs-sys', '-p', 'codemode-worker', '-p', 'codemode-cli') (StepFile 'clean.txt')
    Add-Check 'cargo clean of the three packages' ($cl.Code -eq 0)
    if (Test-AnyFail) { return }
    $r2 = Invoke-Job 900 $b (StepFile 'build-2.txt')
    Add-Check 'C-05 release rebuild' ($r2.Code -eq 0)
    if (Test-AnyFail) { return }
    $h2 = Get-Images
    $same = $h1.Cli -ceq $h2.Cli -and $h1.Worker -ceq $h2.Worker
    Add-Check 'both builds give the same two SHA-256' $same
    $script:Data['first'] = @{ cli = $h1.Cli; worker = $h1.Worker }
    $script:Data['second'] = @{ cli = $h2.Cli; worker = $h2.Worker }
    if (-not $same) { return }
    $path = Join-Path $Root $ManifestRel
    $new = Update-ManifestText ([IO.File]::ReadAllText($path)) $h2.Cli $h2.Worker
    Add-Check 'manifest images updated (one hash field each)' ($null -ne $new)
    if ($null -eq $new) { return }
    Copy-Item -LiteralPath $path -Destination (StepFile 'native-fixtures-before.json')
    Write-Atomic $path $new
    $script:Data['cli'] = $h2.Cli
    $script:Data['worker'] = $h2.Worker
    $script:Data['at'] = Get-Stamp
}

# cargo test 출력의 통과 수 합. 실패 줄이 있으면 -1이다.
function Get-Passed([string]$Text) {
    $n = 0
    foreach ($m in [regex]::Matches($Text, 'test result: (ok|FAILED)\. (\d+) passed')) {
        if ($m.Groups[1].Value -cne 'ok') { return -1 }
        $n += [int]$m.Groups[2].Value
    }
    $n
}
# m2-run-code R14: exactly one selected test ran and passed; 0 selected tests or any failure is false.
function Test-OneTestPassed([string]$Text) { $Text -cmatch '(?m)^test result: ok\. 1 passed;' -and $Text -cnotmatch 'test result: FAILED' }
function Invoke-Cargo([string]$Name, [int]$Seconds, [string[]]$Cmd, [switch]$Tests) {
    # 점검 이름에 파일 이름으로 쓸 수 없는 문자(C-20의 '::' 등)가 있으면 '-'로 바꾼다.
    $r = Invoke-Job $Seconds (@('cargo', '+1.100.1') + $Cmd) (StepFile (($Name -replace '[\\/:*?"<>|]', '-') + '.txt'))
    if ($Tests) { $n = Get-Passed $r.Text; Add-Check $Name ($r.Code -eq 0 -and $n -gt 0) "passed=$n" }
    else { Add-Check $Name ($r.Code -eq 0) }
    $r
}
function Get-Dumpbin {
    $vs = Join-Path ([Environment]::GetEnvironmentVariable('ProgramFiles(x86)')) 'Microsoft Visual Studio\Installer\vswhere.exe'
    $r = Invoke-Job 60 @($vs, '-latest', '-products', '*', '-find', 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe') (StepFile 'vswhere.txt')
    $p = @($r.Text -split '\r?\n' | Where-Object { $_ })[0]
    if ($r.Code -ne 0 -or -not $p -or -not (Test-Path -LiteralPath $p)) { throw 'dumpbin not found' }
    $p
}

function Step-Static {
    $t = @('--target', $Triple)
    [void](Invoke-Cargo 'C-02 fmt' 120 @('fmt', '--all', '--', '--check'))
    [void](Invoke-Cargo 'C-03 wire_contract' 600 @('test', '--locked', '-p', 'codemode-protocol', '--test', 'wire_contract') -Tests)
    [void](Invoke-Cargo 'C-04 policy_contract' 600 @('test', '--locked', '-p', 'codemode-sandbox', '--test', 'policy_contract') -Tests)
    $tree = Invoke-Cargo 'C-06 worker tree' 120 (@('tree', '--locked') + $t + @('-p', 'codemode-worker', '-e', 'normal,build', '--prefix', 'none'))
    $names = @([regex]::Matches($tree.Text, '(?m)^([A-Za-z0-9_-]+) v[0-9]') | ForEach-Object { $_.Groups[1].Value })
    Add-Check 'C-06 worker tree crate names equal the baseline' ((@(Sort-Utf8 $names) -join $LF) -ceq (@(Sort-Utf8 $WorkerTree) -join $LF))
    $pin = '(?m)^rquickjs\s*=\s*"=0\.15\.0"'
    Add-Check 'C-06 rquickjs is pinned to =0.15.0' ((([IO.File]::ReadAllText((Join-Path $Root 'Cargo.toml')) -match $pin)) -or ([IO.File]::ReadAllText((Join-Path $Root 'crates\codemode-worker\Cargo.toml')) -match $pin))
    [void](Invoke-Cargo 'C-07 clippy' 600 (@('clippy', '--locked', '--workspace', '--all-targets') + $t + @('--', '-D', 'warnings')))
    [void](Invoke-Cargo 'C-10 check' 600 (@('check', '--locked', '--workspace') + $t))
    [void](Invoke-Cargo 'C-11 frame_memory' 600 @('test', '--locked', '-p', 'codemode-protocol', '--test', 'frame_memory') -Tests)
    [void](Invoke-Cargo 'C-12 unit tests' 600 (@('test', '--locked', '--no-fail-fast', '-p', 'codemode-sandbox', '--lib', '-p', 'codemode-worker', '-p', 'codemode-cli', '--bins') + $t) -Tests)
    $hits = @(Get-ChildItem -LiteralPath (Join-Path $Root 'crates') -Recurse -Filter *.rs | Select-String -Pattern 'ConformanceEntry::open\(' | Where-Object { $_.Path -notmatch '\\codemode-sandbox\\tests\\' } | ForEach-Object { '{0}:{1}' -f [IO.Path]::GetRelativePath($Root, $_.Path), $_.LineNumber })
    Add-Check 'C-13 exactly one ConformanceEntry::open call site, in conformance.rs' ($hits.Count -eq 1 -and $hits[0] -cmatch '^crates\\codemode-cli\\src\\conformance\.rs:[0-9]+\z')
    $dump = Get-Dumpbin
    $dep = Invoke-Job 120 @($dump, '/nologo', '/dependents', $WorkerRel) (StepFile 'C-16.txt')
    $dlls = @([regex]::Matches($dep.Text, '(?m)^\s+(\S+\.dll)\s*$') | ForEach-Object { $_.Groups[1].Value.ToLowerInvariant() } | Select-Object -Unique)
    $bad = @($dlls | Where-Object { $_ -notin $ImportBase -and $_ -notlike 'api-ms-win-crt-*' })
    Add-Check 'C-16 Worker imports stay inside the baseline' ($dep.Code -eq 0 -and $dlls.Count -gt 0 -and $bad.Count -eq 0)
    foreach ($img in $WorkerRel, $CliRel) {
        $h = Invoke-Job 120 @($dump, '/nologo', '/headers', '/loadconfig', $img) (StepFile ('C-18-' + [IO.Path]::GetFileNameWithoutExtension($img) + '.txt'))
        $ok = $h.Code -eq 0
        foreach ($m in $ImageMarks) { $ok = $ok -and $h.Text.Contains($m, [StringComparison]::OrdinalIgnoreCase) }
        Add-Check "C-18 CFG and CET marks in $img" $ok
    }
    $lib = @(Get-ChildItem -LiteralPath (Join-Path $Root "target\$Triple\release\build") -Recurse -Filter *.lib -ErrorAction SilentlyContinue | Where-Object { $_.FullName -match 'rquickjs-sys' } | Sort-Object LastWriteTime -Descending)[0]
    $lh = if ($lib) { Invoke-Job 120 @($dump, '/nologo', '/headers', $lib.FullName) (StepFile 'C-18-quickjs-lib.txt') }
    Add-Check 'C-18 C object library has CFG marks' ($lh -and $lh.Code -eq 0 -and [regex]::Matches($lh.Text, [regex]::Escape($LibMark)).Count -gt 0)
    $cfg = [IO.File]::ReadAllText((Join-Path $Root '.cargo\config.toml'))
    Add-Check 'C-18 cc flags have /guard:cf and no /GS-' ($cfg.Contains('/guard:cf') -and -not $cfg.Contains('/GS-'))
    Add-Check 'N-08 empty MXC_TELEMETRY_COMPONENT_PATH is forced' ($cfg -match 'MXC_TELEMETRY_COMPONENT_PATH\s*=\s*\{\s*value\s*=\s*""\s*,\s*force\s*=\s*true\s*\}')
    $rel = Join-Path $Root "target\$Triple\release"
    $dllTop = @(Get-ChildItem -LiteralPath $rel -File -Filter *.dll -ErrorAction SilentlyContinue)
    $dllTel = @(Get-ChildItem -LiteralPath $rel -Recurse -File -Filter '*telemetry*.dll' -ErrorAction SilentlyContinue)
    Add-Check 'N-08 no telemetry DLL in the release output tree' ($dllTop.Count -eq 0 -and $dllTel.Count -eq 0)
    $lock = [IO.File]::ReadAllText((Join-Path $Root 'Cargo.lock'))
    $toml = [IO.File]::ReadAllText((Join-Path $Root 'Cargo.toml'))
    Add-Check 'N-08 mxc-sdk rev is the reviewed release commit (build script unchanged with it)' ($lock.Contains("rev=$MxcRev#$MxcRev") -and $toml.Contains("rev = ""$MxcRev"""))
    $d = Invoke-Job 300 @('cargo', 'deny', 'check', '-D', 'yanked', 'advisories') (StepFile 'cargo-deny.txt')
    Add-Check 'cargo deny check -D yanked advisories' ($d.Code -eq 0)
    $e = Invoke-Cargo 'C-20 js::edge' 600 (@('test', '--locked', '-p', 'codemode-worker', '--bins') + $t + @('js::edge'))
    $n = Get-Passed $e.Text
    Add-Check 'C-20 at least 5 js::edge tests passed' ($e.Code -eq 0 -and $n -ge 5) "passed=$n"
}

# case 하나: 전후 snapshot(launcher-exit는 10초 뒤 한 번 더), 실행, 판정·키·snapshot 대조.
function Get-Snapshot([string]$Tag) {
    $dir = Join-Path $script:StepDir 'snap'
    if (-not (Test-Path -LiteralPath $dir)) { [void](New-Item -ItemType Directory -Path $dir) }
    $file = Join-Path $dir "$Tag.json"
    $r = Invoke-Job 60 @([Environment]::ProcessPath, '-NoProfile', '-File', (Join-Path $Root "$Fixtures\residue-snapshot.ps1"), '-Out', $file) (StepFile "$Tag.snap.txt")
    if ($r.Code -eq 0 -and (Test-Path -LiteralPath $file)) { Read-Json $file }
}
# $Base: 이 case의 before 대신 비교할 snapshot. $Removed: 보고서 stale_runs_removed가 정확히 이 run ID여야 한다.
function Invoke-Case([string]$Id, [int]$Seconds, [bool]$Launcher, $Base = $null, [string]$Removed = '') {
    $before = Get-Snapshot "$Id-before"
    if ($Base) { $before = $Base }
    $file = StepFile "$Id.json"
    $r = Invoke-Job $Seconds @($CliRel, 'conformance', '--case', $Id, '--manifest', $ManifestRel) $file
    $after = Get-Snapshot "$Id-after"
    $late = $null
    if ($Launcher) { Start-Sleep -Seconds 10; $late = Get-Snapshot "$Id-after10s" }
    $script:Files.Add((Get-Rel $file))
    $rep = Get-Report $r.Text
    Add-Check "$Id report parsed" ($rep -and $rep.case -ceq $Id)
    if (-not $rep) { return }
    Add-Check "$Id verdict matched" ((Get-CaseVerdict $rep) -ceq 'matched') ([string](Get-CaseVerdict $rep))
    Add-Check "$Id report key equals the build key" (Test-SameKey (Get-Path $rep 'probe', 'key') $script:BuildKey)
    if ($Removed) { Add-Check "$Id Host start removed the left run directory" ((@(Get-Path $rep 'stale_runs_removed') -join ',') -ceq $Removed) }
    $script:CaseBefore = $before; $script:LeftRun = ''
    foreach ($s in @(@('after', $after), @('after10s', $late))) {
        if ($s[0] -ceq 'after10s' -and -not $Launcher) { continue }
        # if 문 출력은 빈 배열을 $null로 풀므로 바깥에서 @()로 감싼다(StrictMode의 .Count).
        $d = @(if ($before -and $s[1]) { Compare-Snapshot $before $s[1] -DropLocks:$Launcher } else { 'missing' })
        if ($s[0] -ceq 'after' -and $d.Count -and (Test-OwnAcnoOnly $before $after $rep $Launcher)) {
            $waited = $null
            for ($k = 1; $k -le 6 -and $null -eq $waited; $k++) {
                Start-Sleep -Seconds 5
                $again = Get-Snapshot "$Id-settle-$k"
                if ($again -and @(Compare-Snapshot $before $again -DropLocks:$Launcher).Count -eq 0) { $waited = 5 * $k }
            }
            $script:Data["$Id-acno-settle-seconds"] = $waited
            Add-Check "$Id own container named-object directory cleared within 30 s" ($null -ne $waited) "after=$($d -join ','); seconds=$waited"
            if ($null -ne $waited) { $d = @() }
        }
        if ($s[0] -ceq 'after' -and $Id -ceq 'lifecycle-fault' -and $d.Count) {
            $left = Get-LastSampleRun $before $after $rep
            # 하위 디렉터리는 이름 뒤에 '/'를 붙여 파일 deny-list.txt와 구분한다. @()는 바깥에 둔다(if 출력이 배열을 푼다).
            $names = @(if ($left) { Get-ChildItem -LiteralPath (Join-Path $Root ".local\runs\$left") -Force -ErrorAction SilentlyContinue | ForEach-Object { if ($_.PSIsContainer) { $_.Name + '/' } else { $_.Name } } })
            if ($left -and $names.Count -eq 1 -and $names[0] -ceq 'deny-list.txt') {
                $script:LeftRun = $left
                Add-Check "$Id snapshot after differs only by the last sample run directory (deny-list.txt only)" $true $left
                continue
            }
        }
        Add-Check "$Id snapshot $($s[0]) equals before outside time fields" ($d.Count -eq 0) ($d -join ',')
    }
}

function Step-Cases {
    $doc = Get-Doctor 'doctor-prerow.json'
    $key = Get-Path $doc.Json 'probe', 'key'
    $img = Get-Images
    # R8: validate the whole doctor stdout before the lossy Find-Json selection above is trusted, and stop before echo on any failure.
    # The table is read (bounded, no-follow, like gate.rs) only inside the guard and only after every other doctor condition holds.
    $tableFile = [IO.Path]::GetFullPath((Join-Path $Root $TableRel))
    $readTable = { Get-BoundedFileSha $tableFile $TableMax @((Join-Path $Root '.local'), (Join-Path $Root '.local\config')) }
    $r8 = @(Test-PreRowDoctor $doc.Code $doc.Text (Get-Pass 'build').data $img $readTable @(Get-Locks))
    Add-Check 'R8 pre-row doctor report: one report, exit 3, MissingCapability, no row for this key, matching host, key, images, table and no lock' ($r8.Count -eq 0) ($r8 -join '; ')
    Add-Check 'C-08 before the row: not Ready and row_matched false' ($doc.Json -and $doc.Json.verdict -cne 'Ready' -and (Get-Path $doc.Json 'probe', 'row_matched') -eq $false)
    Add-Check 'doctor key hashes equal the build images' ($key -and $key.cli_sha256 -ceq $img.Cli -and $key.worker_sha256 -ceq $img.Worker)
    $script:Data['doctor'] = Get-Rel (StepFile 'doctor-prerow.json')
    # R8: no Worker-creating command (echo) unless every pre-row condition above holds.
    if (Test-AnyFail) { return }
    $echo = Invoke-Job 60 @($CliRel, 'run-code', '--code', "$Fixtures/run-code/echo.js") (StepFile 'c17-echo-prerow.json')
    $e = Find-Json $echo.Text 'status'
    Add-Check 'C-17 echo before the row: rejected MissingCapability Probed, exit 1' ($e -and $echo.Code -eq 1 -and $e.status -ceq 'rejected' -and (Get-Path $e 'error', 'code') -ceq 'MissingCapability' -and (Get-Path $e 'error', 'stage') -ceq 'Probed')
    # Stop before the Gateway check if a row could match: with a matching row its g-echo would reach a Worker.
    if (Test-AnyFail) { return }
    # m2-run-code R14: the Gateway pre-row refusal (native_g pre_row_refusal sends g-echo and expects MissingCapability Probed, no Worker).
    # It builds the Release Gateway test binary under target/gateway only and never rebuilds the core images of build.
    $gwArgs = @('cargo', '+1.100.1', 'test', '--locked', '--manifest-path', 'crates/codemode-gateway/Cargo.toml', '--target', $Triple, '--target-dir', 'target/gateway', '--release', '--test', 'native_g', '--', '--ignored', '--exact', 'pre_row_refusal')
    $gwRefusal = Invoke-Job 900 $gwArgs (StepFile 'gateway-pre-row-refusal.txt')
    Add-Check 'Gateway pre_row_refusal before the row: exit 0 and "test result: ok. 1 passed"' ($gwRefusal.Code -eq 0 -and (Test-OneTestPassed $gwRefusal.Text)) "exit=$($gwRefusal.Code)"
    if (Test-AnyFail) { return }
    $script:BuildKey = $key
    foreach ($c in $Cases) {
        Invoke-Case $c[0] $c[1] ($c[0] -ceq 'child-deny-launcher-exit')
        if (Test-AnyFail) { return }
    }
}

function Step-Lifecycle {
    Add-Check 'no cleanup latch (the owner deletes it after checking the snapshots)' (@(Get-Locks).Count -eq 0)
    if (Test-AnyFail) { return }
    Initialize-BuildKey
    Invoke-Case 'lifecycle-fault' $LifecycleSeconds $false
    if ((Test-AnyFail) -or -not $script:LeftRun) { return }
    # 남은 마지막 표본 디렉터리는 다음 Host 시작이 지운다: smoke 한 번으로 정리와 lifecycle-fault 실행 전 상태를 확인한다.
    $smoke = @($Cases | Where-Object { $_[0] -ceq 'smoke' })[0]
    Invoke-Case 'smoke' $smoke[1] $false $script:CaseBefore $script:LeftRun
}

function Step-N08 {
    $dir = Join-Path $Root $N08Rel
    $passed = 0
    $attempts = [Collections.Generic.List[string]]::new()
    for ($i = 1; $i -le 3 -and $passed -lt 2; $i++) {
        $before = @(Get-ChildItem -LiteralPath $dir -File -ErrorAction SilentlyContinue | ForEach-Object { $_.Name })
        $r = Invoke-Job 360 @([Environment]::ProcessPath, '-NoProfile', '-File', (Join-Path $Root "$Fixtures\n08-observe.ps1")) (StepFile "n08-run-$i.txt")
        # After a supervisor failure nothing the observer wrote is listed or read (guarded reader); the classifier is pure.
        $ev = Read-N08Evidence $r.Code $dir $before
        $attempt = Get-N08Attempt $r.Code $ev.Summary
        $script:Data["run$i"] = $attempt
        $attempts.Add($attempt)
        if ($attempt -ceq 'pass') { $passed++; foreach ($f in $ev.New) { $script:Files.Add((Get-Rel $f.FullName)) } }
    }
    Add-Check 'two passing observer runs (at most three attempts)' ($passed -ge 2) "passed=$passed attempts=$($attempts -join ',')"
}

# Host 앱의 셸에서 직접 실행한다(바깥 감독 도구를 더하지 않는다: 계보의 Job 소속이 Host 앱 자신의 상태여야 한다).
# The fixture must run in this same process so the lineage matches the earlier records; the fixture supervises its own product command with tether.
function Step-HostNested {
    Initialize-BuildKey
    $fx = Join-Path $Root "$Fixtures\host-nested.ps1"
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { $lines = @(& $fx *>&1) } finally { $ErrorActionPreference = $prev }
    $text = (@($lines | ForEach-Object { "$_" })) -join $LF
    $file = StepFile "host-nested-$HostName.txt"
    Write-Text $file ($text + $LF)
    $script:Files.Add((Get-Rel $file))
    $chain = Find-Json $text 'chain'
    $names = @(@(Get-Path $chain 'chain') | ForEach-Object { [string](Get-Path $_ 'name') })
    Add-Check "process chain contains the $HostName Host app" (@($names | Where-Object { $_ -match "^$HostName(\.exe)?\z" }).Count -gt 0)
    $script:Data['in_job'] = @(@(Get-Path $chain 'chain') | ForEach-Object { Get-Path $_ 'in_job' })
    $rep = Get-Report $text
    Add-Check 'host-nested report parsed' ($rep -and $rep.case -ceq 'host-nested')
    if (-not $rep) { return }
    Add-Check 'host-nested verdict matched' ((Get-CaseVerdict $rep) -ceq 'matched') ([string](Get-CaseVerdict $rep))
    Add-Check 'report key equals the build key' (Test-SameKey (Get-Path $rep 'probe', 'key') $script:BuildKey)
}

# 소유자의 일반(비상승) 터미널 단계. 신호는 소유자가 손으로 Ctrl-C 한 번이고 이 스크립트는 만들지 않는다.
# Ctrl-C로 파이프라인이 멈춰도 기록이 남도록 finally에서 판정까지 끝낸다.
function Step-Ctrlc {
    Initialize-BuildKey
    $reportFile = StepFile 'ctrlc.report.json'
    $null = Read-Host 'Press Enter to start cancel-timeout, wait about 2 seconds, then press Ctrl-C once (within 5 seconds)'
    $a = Get-SupervisorArgv 180 @($CliRel, 'conformance', '--case', 'cancel-timeout', '--manifest', $ManifestRel)
    $proc = Start-Process -FilePath 'tether' -ArgumentList $a -NoNewWindow -PassThru -RedirectStandardOutput $reportFile
    $null = $proc.Handle
    try {
        $proc.WaitForExit()
    } finally {
        $proc.WaitForExit()
        $hex = '0x{0:X8}' -f $proc.ExitCode
        $exitFile = StepFile 'ctrlc.json'
        Write-Text $exitFile ((@{ exit_code = $proc.ExitCode; exit_hex = $hex; expected_hex = '0xC000013A' } | ConvertTo-Json -Compress) + $LF)
        $script:Data['report'] = Get-Rel $reportFile
        $script:Data['exit'] = Get-Rel $exitFile
        Add-Check 'cancel-timeout exits 0xC000013A after one owner Ctrl-C' ($hex -ceq '0xC000013A') $hex
        $rep = if (Test-Path -LiteralPath $reportFile) { Get-Report ([IO.File]::ReadAllText($reportFile)) }
        Add-Check 'report is cancel-timeout with a user cancel sent after start' (Test-UserCancel $rep)
        Add-Check 'report key equals the build key' ($rep -and (Test-SameKey (Get-Path $rep 'probe', 'key') $script:BuildKey))
        $script:Finished = $true
        Complete-Step
    }
}

# 증거 항목 하나: 보고서가 있으면 그 gates가, 없으면(n08 기록) 인자 Gates가 그 파일이 증거인 관문이다.
function New-Entry([string]$Rel, [string[]]$Gates, [switch]$NoReport) {
    $full = Join-Path $Root $Rel
    $text = [IO.File]::ReadAllText($full)
    $rep = if ($NoReport) { $null } else { Get-Report $text }
    if ($rep) { $Gates = @(Get-Path $rep 'gates' | ForEach-Object { [string]$_ }) }
    [pscustomobject]@{ Path = $Rel.Replace('\', '/'); Sha = (Get-FileSha $full); Gates = @($Gates); Report = $rep }
}
# build 뒤 소유자가 만든 elevated-host 기록(<stamp>.json)과 같은 stamp의 cancel-timeout 기록 두 개 중 가장 늦은 것.
function Find-Elevated([string]$After) {
    $d = Join-Path $Root '.local\proofs\elevated-host'
    if (-not (Test-Path -LiteralPath $d)) { return $null }
    foreach ($f in @(Get-ChildItem -LiteralPath $d -File | Where-Object { $_.Name -cmatch '^[0-9]{8}T[0-9]{6}Z\.json\z' } | Sort-Object Name -Descending)) {
        $stamp = $f.BaseName
        if ([string]::CompareOrdinal($stamp, $After) -le 0) { break }
        $rep = Join-Path $d "$stamp.cancel-timeout.report.json"
        $step = Join-Path $d "$stamp.cancel-timeout.json"
        if ((Test-Path -LiteralPath $rep) -and (Test-Path -LiteralPath $step)) { return [pscustomobject]@{ Record = $f.FullName; Report = $rep; Step = $step } }
    }
}

function Step-Draft {
    $build = Get-Pass 'build'
    $doctor = Read-Json (Join-Path $Root (Get-Pass 'cases').data.doctor)
    $entries = [Collections.Generic.List[object]]::new()
    foreach ($k in 'cases', 'lifecycle', 'host-nested:claude', 'host-nested:codex') {
        foreach ($f in @((Get-Pass $k).files)) { $entries.Add((New-Entry $f)) }
    }
    # Ctrl-C 종료 기록은 보고서가 없으므로 짝 보고서의 관문에 넣는다(apply 때 함께 다시 해시한다).
    $ct = Get-Pass 'ctrlc'
    $ctr = New-Entry $ct.data.report
    $entries.Add($ctr)
    $entries.Add((New-Entry $ct.data.exit $ctr.Gates -NoReport))
    foreach ($f in @((Get-Pass 'n08').files)) { $entries.Add((New-Entry $f @('N-08') -NoReport)) }
    $pre = [Collections.Generic.List[string]]::new()
    $ev = Find-Elevated $build.data.at
    if (-not $ev) { $pre.Add('no elevated-host record made after the build (with its cancel-timeout pair)') }
    else {
        $step = Read-Json $ev.Step
        if ($step.exit_hex -cne '0xC000013A') { $pre.Add('elevated-host Ctrl-C step did not exit 0xC000013A') }
        $rec = New-Entry (Get-Rel $ev.Record)
        if (-not $rec.Report -or (Get-CaseVerdict $rec.Report) -cne 'matched') { $pre.Add('elevated-host report is missing or not matched') }
        $entries.Add($rec)
        $pair = New-Entry (Get-Rel $ev.Report)
        if (-not (Test-UserCancel $pair.Report)) { $pre.Add('elevated-host cancel-timeout report is missing or has no user cancel sent after start') }
        $entries.Add($pair)
        $entries.Add((New-Entry (Get-Rel $ev.Step) $pair.Gates -NoReport))
    }
    $table = Join-Path $Root $TableRel
    $prev = if (Test-Path -LiteralPath $table) { @((Read-Json $table).rows)[0] }
    $d = New-Draft ([pscustomobject]@{ Cli = $build.data.cli; Worker = $build.data.worker }) $doctor $prev $entries.ToArray()
    $unmet = @($pre) + @($d.Unmet)
    Add-Check 'no unmet draft condition' ($unmet.Count -eq 0) ("unmet=$($unmet.Count)")
    foreach ($u in $unmet) { Add-Check "unmet: $u" $false }
    if ($unmet.Count) { return }
    foreach ($id in $d.Lists.Keys) { Write-Text (StepFile "evidence-$id.txt") $d.Lists[$id] }
    $draft = StepFile 'draft.json'
    Write-Text $draft (($d.Row | ConvertTo-Json -Depth 8) + $LF)
    $inJob = [ordered]@{}
    foreach ($h in 'claude', 'codex') { $inJob[$h] = @((Get-Pass "host-nested:$h").data.in_job) }
    Write-Text (StepFile 'draft-compare.json') (([ordered]@{ fields = $d.Compare; host_nested_in_job = $inJob } | ConvertTo-Json -Depth 6) + $LF)
    $s = Get-State
    $lines = @($s.steps | ForEach-Object { "$($_.step) $($_.verdict)" })
    $lines += 'evidence files per gate: ' + (($GateIds | ForEach-Object { '{0}={1}' -f $_, @($d.Lists[$_] -split $LF | Where-Object { $_ }).Count }) -join ' ')
    Write-Text (StepFile 'public-summary.txt') (($lines -join $LF) + $LF)
    $sha = Get-FileSha $draft
    $script:Data['draft_sha256'] = $sha
    Say "draft-sha256: $sha"
}

function Step-Apply {
    $table = Join-Path $Root $TableRel
    $before = if (Test-Path -LiteralPath $table) { Get-FileSha $table } else { '' }
    $dir = Join-Path $Root (Get-Pass 'draft').dir
    $errs = @(Test-ApplyInputs $dir $Root $DraftSha256)
    Add-Check 'draft and evidence SHA-256 equal the approved ones' ($errs.Count -eq 0) ($errs -join '; ')
    if (Test-AnyFail) {
        $after = if (Test-Path -LiteralPath $table) { Get-FileSha $table } else { '' }
        Add-Check 'gate table untouched' ($before -ceq $after)
        return
    }
    $row = Read-Json (Join-Path $dir 'draft.json')
    $row.approved_at = [DateTimeOffset]::Now.ToString('yyyy-MM-dd\THH:mm:sszzz', [Globalization.CultureInfo]::InvariantCulture)
    $json = [ordered]@{ version = 1; rows = @($row) } | ConvertTo-Json -Compress -Depth 8
    Add-Check 'table within 64 KiB' ([Text.Encoding]::UTF8.GetByteCount($json) -le $TableMax)
    if (Test-AnyFail) { return }
    if (Test-Path -LiteralPath $table) { Copy-Item -LiteralPath $table -Destination (StepFile 'gate-table-before.json') }
    Write-Atomic $table $json
    $doc = Get-Doctor 'doctor-after.json'
    $sha = Get-FileSha $table
    $script:Data['table_sha256'] = $sha
    Add-Check 'C-08 Ready with row_matched' ($doc.Json -and $doc.Json.verdict -ceq 'Ready' -and (Get-Path $doc.Json 'probe', 'row_matched') -eq $true)
    Add-Check 'doctor reports no stale-gate-row' ($doc.Json -and (Get-Path $doc.Json 'staleGateRow') -eq $false)
    Add-Check 'doctor table SHA-256 equals the written table' ($doc.Json -and (Get-Path $doc.Json 'probe', 'gate_table_sha256') -ceq $sha)
    if (Test-AnyFail) { Say 'stop and ask the owner: the table was replaced (the old one is kept in the step directory)' }
    else { Say (Get-OwnerEchoText $Run) }
}

function Step-Post {
    $echoOut = Join-Path $script:RunDir 'elevated-echo.json'
    if (-not (Test-Path -LiteralPath $echoOut)) { Say (Get-OwnerEchoText $Run) }
    foreach ($id in $Fixtures7) {
        $js = "$Fixtures/run-code/$id.js"
        $script:Data["sha256_$id"] = Get-FileSha (Join-Path $Root $js)
        $r = Invoke-Job 60 @($CliRel, 'run-code', '--code', $js) (StepFile "c17-$id.json")
        Add-Check "C-17 $id" (Test-C17 $id (Find-Json $r.Text 'status') $r.Code)
    }
    Add-Check 'no cleanup latch after the fixtures' (@(Get-Locks).Count -eq 0)
    $e = if (Test-Path -LiteralPath $echoOut) { Find-Json ([IO.File]::ReadAllText($echoOut)) 'status' }
    Add-Check 'owner elevated echo: completed and verified' ($e -and $e.status -ceq 'completed' -and $e.cleanup -ceq 'verified')
}

# 드라이브 변경 시험(spec §4): Worker가 뜬 뒤 빈 대상 디렉터리를 새 문자에 subst로 붙이고, 실행이 VerificationFailed로 끝나는지 본다.
function Get-SubstMap([string]$Tag) {
    $r = Invoke-Job 30 @('subst') (StepFile "subst-$Tag.txt")
    $m = @{}
    foreach ($l in ($r.Text -split $LF)) { if ($l -match '^([A-Z]):\\: => (.+)$') { $m[$Matches[1]] = $Matches[2].TrimEnd() } }
    $m
}
function Get-Letters { @([IO.Directory]::GetLogicalDrives() | ForEach-Object { $_.Substring(0, 1) } | Sort-Object) }
function Test-NoPackageAce([string]$Path) {
    foreach ($r in (Get-Acl -LiteralPath $Path).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        $s = $r.IdentityReference.Value
        if ($r.AccessControlType -eq 'Allow' -and ($s -eq 'S-1-15-2-1' -or $s -eq 'S-1-15-2-2' -or $s.StartsWith('S-1-15-3-'))) { return $false }
    }
    $true
}
function Step-DriveChange {
    Add-Check 'no cleanup latch' (@(Get-Locks).Count -eq 0) -Block
    Add-Check 'no codemode-worker process' (@(Get-Process -Name 'codemode-worker' -ErrorAction SilentlyContinue).Count -eq 0) -Block
    if (Test-AnyFail) { return }
    $substBefore = Get-SubstMap 'before'
    $lettersBefore = Get-Letters
    $letter = $null
    foreach ($c in 90..68) { $l = [string][char]$c; if ($l -notin $lettersBefore -and -not $substBefore.ContainsKey($l)) { $letter = $l; break } }
    Add-Check 'a free drive letter exists (Z down to D)' ($null -ne $letter) -Block
    if (Test-AnyFail) { return }
    $mount = Join-Path $Root ".local\tmp\subst-$Run"
    Add-Check 'target directory is new' (-not (Test-Path -LiteralPath $mount)) -Block
    if (Test-AnyFail) { return }
    [void](New-Item -ItemType Directory -Path $mount)
    $attempted = $false
    $ran = $false
    $code = $null
    $out = StepFile 'wait.json'
    try {
        Add-Check 'target has no ACE for application packages or capability SIDs' (Test-NoPackageAce $mount) -Block
        if (Test-AnyFail) { return }
        $p = Start-Process -FilePath 'tether' -ArgumentList (Get-SupervisorArgv 60 @($CliRel, 'run-code', '--code', "$Fixtures/run-code/wait.js")) -NoNewWindow -PassThru -RedirectStandardOutput $out -RedirectStandardError "$out.err"
        $null = $p.Handle
        $seen = $false
        $deadline = [DateTime]::UtcNow.AddSeconds(10)
        while (-not $p.HasExited -and [DateTime]::UtcNow -lt $deadline) {
            if (@(Get-Process -Name 'codemode-worker' -ErrorAction SilentlyContinue).Count) { $seen = $true; break }
            Start-Sleep -Milliseconds 50
        }
        Add-Check 'a codemode-worker process appeared within 10 seconds' $seen -Block
        if ($seen) {
            $attempted = $true
            $s = Invoke-Job 30 @('subst', "$($letter):", $mount) (StepFile 'subst-attach.txt')
            $visible = $s.Code -eq 0 -and (Test-Path -LiteralPath "$($letter):\")
            Add-Check 'subst attached and the drive root is visible' $visible -Block
            $ran = $visible
        }
        $p.WaitForExit()
        $code = $p.ExitCode
    } finally {
        $map = Get-SubstMap 'after-run'
        if ($map.ContainsKey($letter)) {
            $same = [IO.Path]::GetFullPath(($map[$letter] -replace '^\\\?\?\\', '')).TrimEnd('\') -ieq $mount.TrimEnd('\')
            if ($same) { [void](Invoke-Job 30 @('subst', "$($letter):", '/d') (StepFile 'subst-detach.txt')) }
            else { Add-Check 'the letter maps elsewhere; left untouched' $false }
        }
        $gone = -not (Get-SubstMap 'final').ContainsKey($letter) -and -not (Test-Path -LiteralPath "$($letter):\")
        if ($attempted -or -not $gone) { Add-Check 'mapping removed and the letter is gone' $gone "if it remains: subst $($letter): /d" }
        $removed = $false
        if ($gone) { try { [IO.Directory]::Delete($mount); $removed = $true } catch { } }
        Add-Check 'target directory removed (only after the letter is gone)' $removed
        $substAfter = Get-SubstMap 'compare'
        $same = ((@($substBefore.Keys | Sort-Object) -join ',') + '|' + (@($substBefore.Values | Sort-Object) -join ',')) -ceq ((@($substAfter.Keys | Sort-Object) -join ',') + '|' + (@($substAfter.Values | Sort-Object) -join ','))
        Add-Check 'subst list and logical drives equal those before' ($same -and ((Get-Letters) -join ',') -ceq ($lettersBefore -join ','))
    }
    if (-not $ran) { return }
    $o = Find-Json ([IO.File]::ReadAllText($out)) 'status'
    Add-Check 'wait fails with VerificationFailed Reaped "drive set changed", no output, cleanup verified, exit 1' ($o -and $code -eq 1 -and $o.status -ceq 'failed' -and (Get-Path $o 'error', 'code') -ceq 'VerificationFailed' -and (Get-Path $o 'error', 'stage') -ceq 'Reaped' -and (Get-Path $o 'error', 'message') -ceq 'drive set changed' -and $null -eq $o.output -and $o.cleanup -ceq 'verified')
    Add-Check 'no new cleanup latch' (@(Get-Locks).Count -eq 0)
    $doc = Get-Doctor 'doctor-after.json'
    Add-Check 'C-08 Ready with row_matched' ($doc.Json -and $doc.Json.verdict -ceq 'Ready' -and (Get-Path $doc.Json 'probe', 'row_matched') -eq $true)
}

# ---- 자체 시험: 제품·외부 명령을 쓰지 않고 설정 파일을 쓰지 않는다. 임시 디렉터리(.local/tmp/ 아래)는 끝나면 지운다 ----
function Invoke-SelfTest {
    $script:SelfFail = 0
    function Assert-That([string]$Name, $Cond) {
        if ($Cond) { Say "  PASS $Name" } else { Say "  FAIL $Name"; $script:SelfFail++ }
    }
    function New-Fake([string]$Case, [string[]]$Gates, $Tokens, [string]$Sub, $Kind, $Key, [string[]]$Mod, [string[]]$Unr) {
        $o = [ordered]@{
            case = $Case; gates = @($Gates); probe = @{ key = $Key }; row = @{ verdict = 'matched' }
            runs = @(@{ host = @{ worker_token = $Tokens } })
            subtree_dacl = @{ verdict_sha256 = $Sub; modifiable_entries = @($Mod | ForEach-Object { @{ path = $_ } }); unreadable_entries = @($Unr | ForEach-Object { @{ path = $_ } }) }
            host_token = if ($null -eq $Kind) { $null } else { @{ kind = $Kind } }
        }
        $o | ConvertTo-Json -Depth 8 -Compress | ConvertFrom-Json
    }
    function New-Ent([string]$Path, [string]$ShaChar, $Gates, $Report) {
        [pscustomobject]@{ Path = $Path; Sha = ($ShaChar * 64); Gates = @($Gates); Report = $Report }
    }
    $tmpRoot = Join-Path $Root '.local\tmp'
    $tmp = Join-Path $tmpRoot ('regate-selftest-' + [guid]::NewGuid().ToString('N'))
    [void](New-Item -ItemType Directory -Path $tmp -Force)
    try {
        # 구문 분석
        $perr = $null
        $ptok = $null
        [void][Management.Automation.Language.Parser]::ParseFile($PSCommandPath, [ref]$ptok, [ref]$perr)
        Assert-That 'syntax: no parse errors' ($perr.Count -eq 0)

        # -Run 형식
        Assert-That '-Run: accepts yyyyMMddTHHmmssZ-<7 hex>' (Test-RunId '20261210T051234Z-abc1234')
        foreach ($bad in '', 'abc', '20261210T051234Z-ABC1234', '20261210T051234Z-abc123', '20261210T051234Z-abc12345', '20261210t051234z-abc1234', "20261210T051234Z-abc1234$LF", '..\20261210T051234Z-abc1234') {
            Assert-That "-Run: rejects '$($bad.Replace($LF, '\n'))'" (-not (Test-RunId $bad))
        }

        # Gateway pre-row refusal output (m2-run-code R14)
        Assert-That 'pre_row_refusal: "test result: ok. 1 passed" is accepted' (Test-OneTestPassed "running 1 test${LF}test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 1.00s")
        Assert-That 'pre_row_refusal: 0 selected tests is refused' (-not (Test-OneTestPassed "running 0 tests${LF}test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 10 filtered out; finished in 0.00s"))
        Assert-That 'pre_row_refusal: a failed test is refused' (-not (Test-OneTestPassed "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 9 filtered out; finished in 1.00s"))

        # UTF-8 바이트 순 정렬·중복 제거(U+FF5E는 EF BD 9E, U+1F600은 F0 9F 98 80이라 UTF-16 순서와 반대다)
        $wide = [string][char]0xFF5E
        $emoji = [char]::ConvertFromUtf32(0x1F600)
        $sorted = @(Sort-Utf8 @($emoji, 'b', $wide, 'a', 'b', 'B'))
        Assert-That 'sort: UTF-8 byte order, duplicates removed' (($sorted -join '|') -ceq ('B|a|b|' + $wide + '|' + $emoji))

        # 행 초안 규칙
        $cli = 'a' * 64
        $wrk = 'b' * 64
        $key = [pscustomobject]@{ cli_sha256 = $cli; worker_sha256 = $wrk; release = 'R1'; build = 100; revision = 7; arch = 'x64' }
        $tokUnsorted = @('privilege:SeX:0x00000003', 'group:S-1-1-0:0x00000007')
        $mod = @(('readonly1\x' + $emoji), 'readonly0\a', ('readonly1\x' + $wide))
        $unr = @(('readonly1\x' + $wide), 'readonly1\b')
        $h = '1' * 64
        $rA = New-Fake 'smoke' @('N-01', 'N-02', 'N-03', 'N-04', 'N-05', 'N-06', 'N-07') $tokUnsorted $h 'limited' $key $mod $unr
        $rB = New-Fake 'host-nested' @('N-09') $tokUnsorted $h 'demoted' $key $mod $unr
        $rC = New-Fake 'lifecycle-fault' @('N-05') $null '' $null $key @() @()
        $rC.subtree_dacl = $null
        $entries = @(
            (New-Ent 'cases/z.json' '3' @('N-01', 'N-02', 'N-03', 'N-04', 'N-05', 'N-06', 'N-07') $rA)
            (New-Ent 'a/first.json' '4' @('N-01') $rA)
            (New-Ent 'hn.txt' '5' @('N-09') $rB)
            (New-Ent 'lc.json' '6' @('N-05') $rC)
            (New-Ent 'n08/observer.jsonl' '7' @('N-08') $null)
        )
        $doctor = [pscustomobject]@{ host = [pscustomobject]@{ edition = 'Ed' }; probe = [pscustomobject]@{ key = $key; drive_types = @('fixed'); row_matched = $false } }
        $build = [pscustomobject]@{ Cli = $cli; Worker = $wrk }
        $gateRows = @(1..9 | ForEach-Object { [pscustomobject]@{ gate = "N-0$_"; ledger = "L$_"; evidence_sha256 = ('9' * 64) } })
        $prev = [pscustomobject]@{ key = $key; edition = 'Ed'; drive_types = @('fixed'); worker_token = @('group:S-1-1-0:0x00000007', 'privilege:SeX:0x00000003'); subtree_dacl_sha256 = ('8' * 64); deny_list = @('readonly0\a'); gates = $gateRows; host_token_kinds = @('limited'); parent_job = $true; approved_at = 'x' }
        $d = New-Draft $build $doctor $prev $entries
        Assert-That 'draft: complete input has no unmet condition' ($d.Unmet.Count -eq 0)
        $row = $d.Row
        Assert-That 'draft: key, edition, drive_types come from the reports and doctor' ($row.key.cli_sha256 -ceq $cli -and $row.key.build -eq 100 -and $row.edition -ceq 'Ed' -and ($row.drive_types -join ',') -ceq 'fixed')
        Assert-That 'draft: worker_token is the sorted common set' (($row.worker_token -join '|') -ceq 'group:S-1-1-0:0x00000007|privilege:SeX:0x00000003')
        Assert-That 'draft: subtree hash and deny_list (modifiable + unreadable, UTF-8 order, no duplicates)' ($row.subtree_dacl_sha256 -ceq $h -and ($row.deny_list -join '|') -ceq ('readonly0\a|readonly1\b|readonly1\x' + $wide + '|readonly1\x' + $emoji))
        Assert-That 'draft: host_token_kinds is the sorted union' (($row.host_token_kinds -join ',') -ceq 'demoted,limited')
        Assert-That 'draft: parent_job and ledgers come from the previous row, approved_at is null' ($row.parent_job -eq $true -and $row.gates[2].ledger -ceq 'L3' -and $null -eq $row.approved_at)
        $expected = ('4' * 64) + '  a/first.json' + $LF + ('3' * 64) + '  cases/z.json' + $LF
        Assert-That 'draft: evidence list is "<sha>  <path>" lines sorted by path' ($d.Lists['N-01'] -ceq $expected)
        Assert-That 'draft: gate evidence_sha256 is the SHA-256 of the list file text' ($row.gates[0].evidence_sha256 -ceq (Get-Sha256 ([Text.Encoding]::UTF8.GetBytes($expected))) -and $row.gates[7].gate -ceq 'N-08' -and $row.gates[8].gate -ceq 'N-09')
        Assert-That 'draft: compare marks equal and different fields' ($d.Compare.key -ceq 'same' -and $d.Compare.subtree_dacl_sha256 -ceq 'different' -and $d.Compare.host_token_kinds -ceq 'different')
        $rD = New-Fake 'x' @('N-01') @('group:S-1-1-0:0x00000007') $h 'limited' $key $mod $unr
        $d2 = New-Draft $build $doctor $prev ($entries + (New-Ent 'd.json' '2' @('N-01') $rD))
        Assert-That 'draft: a different Worker token set is unmet' ($d2.Unmet.Count -gt 0 -and $null -eq $d2.Row -and (@($d2.Unmet) -join ';') -match 'token')
        $key2 = $key.PSObject.Copy()
        $key2.revision = 8
        $rE = New-Fake 'x' @('N-01') $tokUnsorted $h 'limited' $key2 $mod $unr
        $d3 = New-Draft $build $doctor $prev ($entries + (New-Ent 'e.json' '2' @('N-01') $rE))
        Assert-That 'draft: a different report key is unmet' ((@($d3.Unmet) -join ';') -match 'key differs')
        $rF = New-Fake 'x' @('N-01') $tokUnsorted ('2' * 64) 'limited' $key $mod $unr
        $d4 = New-Draft $build $doctor $prev ($entries + (New-Ent 'f.json' '2' @('N-01') $rF))
        Assert-That 'draft: a different subtree hash is unmet' ((@($d4.Unmet) -join ';') -match 'subtree')
        $d5 = New-Draft $build $doctor $null $entries
        Assert-That 'draft: no previous row is unmet' ($d5.Unmet.Count -gt 0 -and $null -eq $d5.Row)
        $rG = New-Fake 'x' @('N-01') $tokUnsorted $h 'marker-without-elevation' $key $mod $unr
        $d6 = New-Draft $build $doctor $prev (@(New-Ent 'g.json' '2' @('N-01') $rG) + @($entries[2..4]))
        Assert-That 'draft: a Host token kind the table does not accept is unmet' ((@($d6.Unmet) -join ';') -match 'not accepted')
        $d7 = New-Draft $build $doctor $prev @($entries | Where-Object { $_.Path -cne 'n08/observer.jsonl' })
        Assert-That 'draft: a gate without evidence is unmet' ((@($d7.Unmet) -join ';') -match 'N-08: no evidence')
        $rH = New-Fake 'x' @('N-01') $tokUnsorted $h $null $key $mod $unr
        $d8 = New-Draft $build $doctor $prev @((New-Ent 'cases/z.json' '3' @('N-01') $rH), $entries[3], $entries[4])
        Assert-That 'draft: no Host token kind at all is unmet' ((@($d8.Unmet) -join ';') -match 'no Host token kind')

        # Five-digit revision (m2-followups AC-5): the key survives the draft unchanged and compares by exact text.
        $key5 = $key.PSObject.Copy()
        $key5.revision = 54321
        $rA5 = New-Fake 'smoke' @('N-01', 'N-02', 'N-03', 'N-04', 'N-05', 'N-06', 'N-07') $tokUnsorted $h 'limited' $key5 $mod $unr
        $rB5 = New-Fake 'host-nested' @('N-09') $tokUnsorted $h 'demoted' $key5 $mod $unr
        $rC5 = New-Fake 'lifecycle-fault' @('N-05') $null '' $null $key5 @() @()
        $rC5.subtree_dacl = $null
        $entries5 = @(
            (New-Ent 'cases/z.json' '3' @('N-01', 'N-02', 'N-03', 'N-04', 'N-05', 'N-06', 'N-07') $rA5)
            (New-Ent 'hn.txt' '5' @('N-09') $rB5)
            (New-Ent 'lc.json' '6' @('N-05') $rC5)
            (New-Ent 'n08/observer.jsonl' '7' @('N-08') $null)
        )
        $doctor5 = [pscustomobject]@{ host = [pscustomobject]@{ edition = 'Ed' }; probe = [pscustomobject]@{ key = $key5; drive_types = @('fixed'); row_matched = $false } }
        $prev5 = $prev.PSObject.Copy()
        $prev5.key = $key5
        $dk = New-Draft $build $doctor5 $prev5 $entries5
        Assert-That 'five-digit key: the draft is complete and keeps the revision' ($dk.Unmet.Count -eq 0 -and $dk.Row.key.revision -eq 54321 -and $dk.Compare.key -ceq 'same')
        Assert-That 'five-digit key: the draft row text holds "revision":54321' ((ConvertTo-Json $dk.Row.key -Compress) -cmatch '"revision":54321[,}]')
        $dk2 = New-Draft $build $doctor5 $prev $entries5
        Assert-That 'five-digit key: the previous key with revision 7 is different' ($dk2.Compare.key -ceq 'different')
        $key6 = $key5.PSObject.Copy()
        $key6.revision = 54322
        $key7 = $key5.PSObject.Copy()
        $key7.revision = 10000
        $key8 = $key5.PSObject.Copy()
        $key8.revision = 1000
        Assert-That 'five-digit key: equal keys are the same' (Test-SameKey $key5 ($key5.PSObject.Copy()))
        Assert-That 'five-digit key: 54321 vs 54322 differ' (-not (Test-SameKey $key5 $key6))
        Assert-That 'five-digit key: 10000 vs 1000 differ' (-not (Test-SameKey $key7 $key8))
        $dk3 = New-Draft $build $doctor5 $prev5 ($entries5 + (New-Ent 'e5.json' '2' @('N-01') (New-Fake 'x' @('N-01') $tokUnsorted $h 'limited' $key6 $mod $unr)))
        Assert-That 'five-digit key: a report key off by one in the revision is unmet' ((@($dk3.Unmet) -join ';') -match 'key differs')

        # Full u32 range: signed Int32 boundaries and u32::MAX survive the draft; a value above u32::MAX is refused.
        foreach ($rv in 2147483647, 2147483648, 4294967295) {
            $kb = $key.PSObject.Copy()
            $kb.revision = $rv
            $docB = [pscustomobject]@{ host = [pscustomobject]@{ edition = 'Ed' }; probe = [pscustomobject]@{ key = $kb; drive_types = @('fixed'); row_matched = $false } }
            $prevB = $prev.PSObject.Copy()
            $prevB.key = $kb
            $rCb = New-Fake 'lifecycle-fault' @('N-05') $null '' $null $kb @() @()
            $rCb.subtree_dacl = $null
            $entB = @(
                (New-Ent 'cases/z.json' '3' @('N-01', 'N-02', 'N-03', 'N-04', 'N-05', 'N-06', 'N-07') (New-Fake 'smoke' @('N-01', 'N-02', 'N-03', 'N-04', 'N-05', 'N-06', 'N-07') $tokUnsorted $h 'limited' $kb $mod $unr))
                (New-Ent 'hn.txt' '5' @('N-09') (New-Fake 'host-nested' @('N-09') $tokUnsorted $h 'demoted' $kb $mod $unr))
                (New-Ent 'lc.json' '6' @('N-05') $rCb)
                (New-Ent 'n08/observer.jsonl' '7' @('N-08') $null)
            )
            $dB = $null
            try { $dB = New-Draft $build $docB $prevB $entB } catch { }
            Assert-That "u32 range: revision $rv survives the draft" ($dB -and $dB.Unmet.Count -eq 0 -and (ConvertTo-Json $dB.Row.key -Compress) -cmatch ('"revision":' + $rv + '[,}]'))
        }
        $kx = $key.PSObject.Copy()
        $kx.revision = 4294967296
        $docX = [pscustomobject]@{ host = [pscustomobject]@{ edition = 'Ed' }; probe = [pscustomobject]@{ key = $kx; drive_types = @('fixed'); row_matched = $false } }
        $prevX = $prev.PSObject.Copy()
        $prevX.key = $kx
        $rCx = New-Fake 'lifecycle-fault' @('N-05') $null '' $null $kx @() @()
        $rCx.subtree_dacl = $null
        $entX = @(
            (New-Ent 'cases/z.json' '3' @('N-01', 'N-02', 'N-03', 'N-04', 'N-05', 'N-06', 'N-07') (New-Fake 'smoke' @('N-01', 'N-02', 'N-03', 'N-04', 'N-05', 'N-06', 'N-07') $tokUnsorted $h 'limited' $kx $mod $unr))
            (New-Ent 'hn.txt' '5' @('N-09') (New-Fake 'host-nested' @('N-09') $tokUnsorted $h 'demoted' $kx $mod $unr))
            (New-Ent 'lc.json' '6' @('N-05') $rCx)
            (New-Ent 'n08/observer.jsonl' '7' @('N-08') $null)
        )
        # Every input key carries the same out-of-range value, so only the UInt32 conversion can refuse it.
        $dX = $null
        try { $dX = New-Draft $build $docX $prevX $entX } catch { }
        Assert-That 'u32 range: a revision above u32::MAX is refused' ($null -eq $dX -or $dX.Unmet.Count -gt 0)

        # apply 전 입력 대조(초안·증거 SHA-256 불일치 거부)
        $ev = Join-Path $tmp 'ev'
        [void](New-Item -ItemType Directory -Path $ev)
        Write-Text (Join-Path $tmp 'f.txt') 'evidence'
        $list = (Get-FileSha (Join-Path $tmp 'f.txt')) + '  f.txt' + $LF
        Write-Text (Join-Path $ev 'evidence-N-01.txt') $list
        $dj = [ordered]@{ gates = @([ordered]@{ gate = 'N-01'; ledger = 'x'; evidence_sha256 = (Get-Sha256 ([Text.Encoding]::UTF8.GetBytes($list))) }) }
        Write-Text (Join-Path $ev 'draft.json') ($dj | ConvertTo-Json -Depth 6)
        $good = Get-FileSha (Join-Path $ev 'draft.json')
        Assert-That 'apply: matching draft and evidence are accepted' (@(Test-ApplyInputs $ev $tmp $good).Count -eq 0)
        Assert-That 'apply: a wrong draft SHA-256 is rejected' (@(Test-ApplyInputs $ev $tmp ('0' * 64)).Count -gt 0)
        Write-Text (Join-Path $tmp 'f.txt') 'changed'
        Assert-That 'apply: a changed evidence file is rejected' (@(Test-ApplyInputs $ev $tmp $good).Count -gt 0)
        Write-Text (Join-Path $tmp 'f.txt') 'evidence'
        Write-Text (Join-Path $ev 'evidence-N-01.txt') ($list + $list)
        Assert-That 'apply: a changed evidence list is rejected' (@(Test-ApplyInputs $ev $tmp $good).Count -gt 0)

        # manifest images 갱신: 각 해시 필드가 정확히 하나일 때만
        $mtext = '{"version":2,"images":{"cli_sha256":"' + ('c' * 64) + '","worker_sha256":"' + ('d' * 64) + '"},"cases":[]}'
        $mnew = Update-ManifestText $mtext ('e' * 64) ('f' * 64)
        Assert-That 'manifest: only the two image hashes change' ($mnew -ceq $mtext.Replace('c' * 64, 'e' * 64).Replace('d' * 64, 'f' * 64))
        Assert-That 'manifest: a duplicated hash field is refused' ($null -eq (Update-ManifestText ($mtext + $mtext) ('e' * 64) ('f' * 64)))

        # 잔여물 snapshot 비교: 시각 필드 밖에서 같아야 하고, 잠금 항목만 허용 옵션이 있다
        $snap = { param($at, $runs, $acno) ('{"at":"' + $at + '","mappings":[],"storage":["s"],"packages":["p"],"acno":' + $acno + ',"acl":[{"path":".","sddl":"S"}],"runs":' + $runs + ',"procs":[],"read_errors":0}') | ConvertFrom-Json }
        $s1 = & $snap 't1' '[]' '["x","y"]'
        Assert-That 'snapshot: only the time field and list order differ -> same' (@(Compare-Snapshot $s1 (& $snap 't2' '[]' '["y","x"]')).Count -eq 0)
        $s3 = & $snap 't2' '["cleanup-uncertain"]' '["x","y"]'
        Assert-That 'snapshot: a latch entry differs without the allowance' ((@(Compare-Snapshot $s1 $s3) -join ',') -ceq 'runs')
        Assert-That 'snapshot: a latch entry is allowed with the allowance' (@(Compare-Snapshot $s1 $s3 -DropLocks).Count -eq 0)
        Assert-That 'snapshot: any other difference is not allowed' ((@(Compare-Snapshot $s1 (& $snap 't2' '["other"]' '["x","y"]') -DropLocks) -join ',') -ceq 'runs')
        Assert-That 'snapshot: another field differs' ((@(Compare-Snapshot $s1 (& $snap 't2' '[]' '["x"]')) -join ',') -ceq 'acno')

        # Ctrl-C 기록: 시작 뒤 사용자 취소가 보내졌어야 한다
        $cr = { param($c) ('{"case":"cancel-timeout","runs":[{"host":{"cancel":' + $c + '}}]}') | ConvertFrom-Json }
        Assert-That 'ctrlc: a user cancel sent after start is accepted' (Test-UserCancel (& $cr '{"reason":"user","sent":true}'))
        Assert-That 'ctrlc: no cancel record (ended before start) is refused' (-not (Test-UserCancel (& $cr 'null')))

        # 자기 container_sid의 acno 정리 지연만 재확인 대상이다
        $sb = { param($acno, $other) ('{"at":"t","acno":' + $acno + ',"runs":' + $other + '}') | ConvertFrom-Json }
        $rp = '{"runs":[{"host":{"container_sid":"S-1-15-2-9"}},{"host":{"container_sid":null}}]}' | ConvertFrom-Json
        Assert-That 'acno: only the case own container SID changed -> settle allowed' (Test-OwnAcnoOnly (& $sb '["a"]' '[]') (& $sb '["a","S-1-15-2-9"]' '[]') $rp $false)
        Assert-That 'acno: another SID changed -> no settle' (-not (Test-OwnAcnoOnly (& $sb '["a"]' '[]') (& $sb '["a","S-1-15-2-8"]' '[]') $rp $false))
        Assert-That 'acno: another field differs too -> no settle' (-not (Test-OwnAcnoOnly (& $sb '["a"]' '[]') (& $sb '["a","S-1-15-2-9"]' '["x"]') $rp $false))

        # lifecycle-fault 마지막 표본 run 디렉터리만 허용 대상이다
        $id1 = 'a' * 32; $id2 = 'b' * 32
        $lr = { param($runs, $acno) ('{"at":"t","acno":' + $acno + ',"runs":' + $runs + '}') | ConvertFrom-Json }
        $lrep = ('{"samples":[{"run_id":"' + $id2 + '"},{"run_id":"' + $id1 + '"}]}') | ConvertFrom-Json
        Assert-That 'lifecycle: only the last sample run directory added -> allowed' ((Get-LastSampleRun (& $lr '[]' '[]') (& $lr "[`"$id1`"]" '[]') $lrep) -ceq $id1)
        Assert-That 'lifecycle: an earlier sample run directory -> not allowed' ($null -eq (Get-LastSampleRun (& $lr '[]' '[]') (& $lr "[`"$id2`"]" '[]') $lrep))
        Assert-That 'lifecycle: runs and another field differ -> not allowed' ($null -eq (Get-LastSampleRun (& $lr '[]' '[]') (& $lr "[`"$id1`"]" '["x"]') $lrep))
        Assert-That 'lifecycle: a runs entry removed as well -> not allowed' ($null -eq (Get-LastSampleRun (& $lr "[`"$id2`"]" '[]') (& $lr "[`"$id1`"]" '[]') $lrep))

        # C-17 기대
        $j = { param($t) $t | ConvertFrom-Json }
        Assert-That 'C-17: wait completed with "waited" and no calls' (Test-C17 'wait' (& $j '{"status":"completed","output":{"value":"waited","content":[]},"error":null,"cleanup":"verified","calls":[]}') 0)
        Assert-That 'C-17: wait with another value fails' (-not (Test-C17 'wait' (& $j '{"status":"completed","output":{"value":"x","content":[]},"error":null,"cleanup":"verified","calls":[]}') 0))
        Assert-That 'C-17: memory is failed ResourceLimitExceeded Running verified, exit 1' (Test-C17 'memory' (& $j '{"status":"failed","output":null,"error":{"code":"ResourceLimitExceeded","stage":"Running","message":"m"},"cleanup":"verified","calls":[]}') 1)
        Assert-That 'C-17: deny needs three AuthorizationDenied and no dispatched call' (Test-C17 'deny' (& $j '{"status":"completed","output":{"value":["AuthorizationDenied","AuthorizationDenied","AuthorizationDenied"],"content":[]},"error":null,"cleanup":"verified","calls":[{"call_id":0,"state":"not_dispatched"},{"call_id":1,"state":"not_dispatched"},{"call_id":2,"state":"not_dispatched"}]}') 0)
        $sf = '{"run_id":"r","status":"completed","output":{"value":{"require":"undefined","FFI":"undefined","ffi":"X"},"content":[]},"error":null,"cleanup":"verified","calls":[]}'
        Assert-That 'C-17: surface with keys differing only by case is parsed and all undefined passes' (Test-C17 'surface' (Find-Json ($sf -replace '"X"', '"undefined"') 'status') 0)
        Assert-That 'C-17: surface with one defined probe fails' (-not (Test-C17 'surface' (Find-Json ($sf -replace '"X"', '"function"') 'status') 0))
        Assert-That 'C-17: surface plain object, all undefined passes' (Test-C17 'surface' (Find-Json '{"status":"completed","output":{"value":{"a":"undefined"},"content":[]},"error":null,"cleanup":"verified","calls":[]}' 'status') 0)
        Assert-That 'C-17: surface with an empty value fails' (-not (Test-C17 'surface' (Find-Json '{"status":"completed","output":{"value":{},"content":[]},"error":null,"cleanup":"verified","calls":[]}' 'status') 0))
        Assert-That 'C-17: echo needs one response_received call' (-not (Test-C17 'echo' (& $j '{"status":"completed","output":{"value":{"x":"synthetic"},"content":[]},"error":null,"cleanup":"verified","calls":[]}') 0))
        # Supervisor (spec R9): argument shape and bounds, the n08 attempt boundary, the owner texts and the changed files
        $throws = { param($b) try { [void](& $b); $false } catch { $true } }
        Assert-That 'supervisor argv: shape' (((Get-SupervisorArgv 60 @('git', 'status')) -join '|') -ceq '--timeout|60|--|git|status')
        Assert-That 'supervisor argv: the 1 s lower bound is accepted' (((Get-SupervisorArgv 1 @('x')) -join '|') -ceq '--timeout|1|--|x')
        Assert-That 'supervisor argv: the 10800 s upper bound is accepted' (((Get-SupervisorArgv 10800 @('x')) -join '|') -ceq '--timeout|10800|--|x')
        foreach ($bad in 0, -1, 10801) { Assert-That "supervisor argv: a limit of $bad s is refused" (& $throws { Get-SupervisorArgv $bad @('x') }) }
        Assert-That 'supervisor argv: an empty command is refused' (& $throws { Get-SupervisorArgv 60 @() })
        Assert-That 'supervisor argv: a null command is refused' (& $throws { Get-SupervisorArgv 60 $null })
        Assert-That 'supervisor argv: a blank first element is refused' (& $throws { Get-SupervisorArgv 60 @(' ') })
        Assert-That 'supervisor argv: the preflight synthetic commands are admissible' (((Get-SupervisorArgv 60 $PreflightExit7) -join '|') -ceq '--timeout|60|--|pwsh|-NoProfile|-Command|exit|7' -and ((Get-SupervisorArgv 1 $PreflightSleep) -join '|') -ceq '--timeout|1|--|pwsh|-NoProfile|-Command|Start-Sleep|30')
        $n8 = { param($hint, $gap, $sock, $unx) [pscustomobject]@{ kind = 'summary'; verdict_hint = $hint; gap_count = $gap; product_sockets = $sock; unexpected_product_processes = $unx } }
        $n8good = & $n8 'review: all controls met the plan threshold (9/10)' 0 0 0
        $n8run = { param($code, $sum) Get-N08Attempt $code $sum }
        foreach ($c in 124, 125, 126, 137, 1, 2, -1) {
            Assert-That "n08 attempt: a passing-looking summary with code $c is supervisor-failed:$c" ((& $n8run $c $n8good) -ceq "supervisor-failed:$c")
            Assert-That "n08 attempt: code $c is not admissible" (-not (Test-N08Admissible $c))
        }
        Assert-That 'n08 attempt: no integer code is supervisor-failed:unknown' ((& $n8run $null $n8good) -ceq 'supervisor-failed:unknown' -and -not (Test-N08Admissible $null))
        Assert-That 'n08 attempt: a text "0" is not the normal exit code' ((& $n8run '0' $n8good) -ceq 'supervisor-failed:unknown' -and -not (Test-N08Admissible '0'))
        Assert-That 'n08 attempt: code 0 is admissible' (Test-N08Admissible 0)
        Assert-That 'n08 attempt: code 0 with the passing summary is pass' ((& $n8run 0 $n8good) -ceq 'pass')
        # Guarded reader: a directory holding a passing-looking observer file is neither listed nor read for a code that is not admissible.
        $evDir = Join-Path $tmp 'n08-evidence'
        [void](New-Item -ItemType Directory -Path $evDir -Force)
        Write-Text (Join-Path $evDir 'observer-x.jsonl') ('{"kind":"summary","verdict_hint":"review: ok","gap_count":0,"product_sockets":0,"unexpected_product_processes":0}' + $LF)
        foreach ($c in 124, 125, 126, 137, 1, $null, '0') {
            $e = Read-N08Evidence $c $evDir @()
            Assert-That "n08 reader: nothing is listed or read for code '$c'" (@($e.New).Count -eq 0 -and $null -eq $e.Summary)
        }
        $e0 = Read-N08Evidence 0 $evDir @()
        Assert-That 'n08 reader: code 0 lists the new file and reads its summary' (@($e0.New).Count -eq 1 -and (Test-N08Summary $e0.Summary) -and (Get-N08Attempt 0 $e0.Summary) -ceq 'pass')
        $e1 = Read-N08Evidence 0 $evDir @('observer-x.jsonl')
        Assert-That 'n08 reader: a file that existed before the attempt is not new evidence' (@($e1.New).Count -eq 0 -and $null -eq $e1.Summary -and (Get-N08Attempt 0 $e1.Summary) -ceq 'not pass')
        Assert-That 'n08 attempt: code 0 with a missing summary is not pass' ((& $n8run 0 $null) -ceq 'not pass')
        Assert-That 'n08 attempt: code 0 with an empty summary object is not pass' ((& $n8run 0 ([pscustomobject]@{ kind = 'summary' })) -ceq 'not pass')
        Assert-That 'n08 attempt: code 0 with a blocked hint is not pass' ((& $n8run 0 (& $n8 'blocked: x' 0 0 0)) -ceq 'not pass')
        Assert-That 'n08 attempt: code 0 with a fail hint is not pass' ((& $n8run 0 (& $n8 'fail' 0 0 0)) -ceq 'not pass')
        Assert-That 'n08 attempt: code 0 with a gap is not pass' ((& $n8run 0 (& $n8 'review: ok' 1 0 0)) -ceq 'not pass')
        Assert-That 'n08 attempt: code 0 with a product socket is not pass' ((& $n8run 0 (& $n8 'review: ok' 0 1 0)) -ceq 'not pass')
        Assert-That 'n08 attempt: code 0 with an unexpected product process is not pass' ((& $n8run 0 (& $n8 'review: ok' 0 0 1)) -ceq 'not pass')
        Assert-That 'n08 attempt: a supervisor failure is never merged into not pass' ((& $n8run 137 $null) -cne 'not pass' -and (& $n8run 137 $null) -cne 'pass')
        # R8 pre-row doctor guard (C-24 regression): synthetic reports and hashes only, no product and no machine value.
        $hc = 'a' * 64
        $hw = 'b' * 64
        $ht = 'c' * 64
        $hx = 'd' * 64
        $tpl = '{"host":{"release":"H0","displayVersion":"99H9","build":12345,"revision":54321,"arch":"X64","edition":null,"supported":true},"mxc":{"tier":null},"probe":{"key":{"cli_sha256":"KCLI","worker_sha256":"KWRK","release":"99H9","build":12345,"revision":54321,"arch":"x64"},"cli_sha256":"PCLI","worker_sha256":"PWRK","drives":[],"drive_types":[],"gate_table_sha256":"TBL","row_matched":false,"reason":"no row for this key"},"required":[],"observedPerRun":[],"missing":[],"cleanupLatch":null,"staleGateRow":false,"subtreeRecheck":null,"runLocks":[],"verdict":"MissingCapability"}'
        $mk = { param($Kc = $hc, $Kw = $hw, $Pc = $hc, $Pw = $hw, $Tb = $ht) $tpl.Replace('KCLI', $Kc).Replace('KWRK', $Kw).Replace('PCLI', $Pc).Replace('PWRK', $Pw).Replace('TBL', $Tb) }
        $good = & $mk
        $bld = [pscustomobject]@{ cli = $hc; worker = $hw }
        $img0 = [pscustomobject]@{ Cli = $hc; Worker = $hw }
        # $reads counts the table reads of the guard; $tr stands for the production reader (a bounded read of the real table file).
        $reads = [pscustomobject]@{ N = 0 }
        $chk = {
            param($Text, $Code = 3, $Table = $ht, $Locks = @(), $Build = $bld, $Img = $img0, $Reader = $null)
            $tr = { $reads.N = $reads.N + 1; $Table }
            if ($null -ne $Reader) { $tr = $Reader }
            @(Test-PreRowDoctor $Code $Text $Build $Img $tr $Locks)
        }
        Assert-That 'R8 doctor: the valid no-row report is accepted' (@(& $chk -Text $good).Count -eq 0)
        Assert-That 'R8 doctor: surrounding whitespace and a trailing newline are accepted' (@(& $chk -Text (" $good" + $LF)).Count -eq 0)
        Assert-That 'R8 doctor: a five-digit revision and the u32 maximum are accepted when host and key agree' (@(& $chk -Text $good.Replace('"revision":54321', '"revision":4294967295')).Count -eq 0)
        $kTail = '"release":"99H9","build":12345,"revision":54321,"arch":"x64"'
        $hHead = '"displayVersion":"99H9","build":12345,"revision":54321,"arch":"X64"'
        $neg = [ordered]@{
            'verdict Ready' = $good.Replace('"verdict":"MissingCapability"', '"verdict":"Ready"')
            'verdict PolicyNotEnforceable' = $good.Replace('"verdict":"MissingCapability"', '"verdict":"PolicyNotEnforceable"')
            'verdict CleanupFailed' = $good.Replace('"verdict":"MissingCapability"', '"verdict":"CleanupFailed"')
            'verdict UnsupportedHost' = $good.Replace('"verdict":"MissingCapability"', '"verdict":"UnsupportedHost"')
            'verdict in another case' = $good.Replace('"verdict":"MissingCapability"', '"verdict":"missingcapability"')
            'verdict null' = $good.Replace('"verdict":"MissingCapability"', '"verdict":null')
            'verdict one-element array' = $good.Replace('"verdict":"MissingCapability"', '"verdict":["MissingCapability"]')
            'verdict duplicated' = $good.Substring(0, $good.Length - 1) + ',"verdict":"MissingCapability"}'
            'verdict absent' = $good.Replace(',"verdict":"MissingCapability"', '')
            'host.supported false' = $good.Replace('"supported":true', '"supported":false')
            'host.supported text' = $good.Replace('"supported":true', '"supported":"true"')
            'host.supported absent' = $good.Replace(',"supported":true', '')
            'host.supported duplicated' = $good.Replace('"supported":true', '"supported":true,"supported":true')
            'row_matched true' = $good.Replace('"row_matched":false', '"row_matched":true')
            'row_matched text' = $good.Replace('"row_matched":false', '"row_matched":"false"')
            'row_matched null' = $good.Replace('"row_matched":false', '"row_matched":null')
            'row_matched absent' = $good.Replace('"row_matched":false,', '')
            'row_matched duplicated' = $good.Replace('"row_matched":false', '"row_matched":false,"row_matched":false')
            'reason: drive types outside the row' = $good.Replace('no row for this key', 'lettered drive types outside the row')
            'reason: images not locked' = $good.Replace('no row for this key', 'images could not be locked and hashed')
            'reason: table absent' = $good.Replace('no row for this key', 'gate table absent')
            'reason: stale latch' = $good.Replace('no row for this key', 'stale gate row latch present')
            'reason null' = $good.Replace('"reason":"no row for this key"', '"reason":null')
            'reason in another case' = $good.Replace('no row for this key', 'No row for this key')
            'reason with a suffix' = $good.Replace('no row for this key', 'no row for this key.')
            'reason absent' = $good.Replace(',"reason":"no row for this key"', '')
            'reason duplicated' = $good.Replace('"reason":"no row for this key"', '"reason":"no row for this key","reason":"no row for this key"')
            'cleanupLatch one-element array' = $good.Replace('"cleanupLatch":null', '"cleanupLatch":["x"]')
            'cleanupLatch empty array' = $good.Replace('"cleanupLatch":null', '"cleanupLatch":[]')
            'cleanupLatch empty text' = $good.Replace('"cleanupLatch":null', '"cleanupLatch":""')
            'cleanupLatch absent' = $good.Replace('"cleanupLatch":null,', '')
            'cleanupLatch duplicated' = $good.Replace('"cleanupLatch":null', '"cleanupLatch":null,"cleanupLatch":null')
            'staleGateRow true' = $good.Replace('"staleGateRow":false', '"staleGateRow":true')
            'staleGateRow null' = $good.Replace('"staleGateRow":false', '"staleGateRow":null')
            'staleGateRow text' = $good.Replace('"staleGateRow":false', '"staleGateRow":"false"')
            'staleGateRow absent' = $good.Replace('"staleGateRow":false,', '')
            'runLocks with an entry' = $good.Replace('"runLocks":[]', '"runLocks":[{"name":"x","owner":"live"}]')
            'runLocks null' = $good.Replace('"runLocks":[]', '"runLocks":null')
            'runLocks absent' = $good.Replace('"runLocks":[],', '')
            'host arch in key case' = $good.Replace('"arch":"X64"', '"arch":"x64"')
            'host arch other' = $good.Replace('"arch":"X64"', '"arch":"Arm64"')
            'key arch in host case' = $good.Replace('"arch":"x64"', '"arch":"X64"')
            'key release differs from displayVersion' = $good.Replace('"release":"99H9"', '"release":"98H9"')
            'key release null' = $good.Replace('"release":"99H9"', '"release":null')
            'displayVersion null' = $good.Replace('"displayVersion":"99H9"', '"displayVersion":null')
            'displayVersion differs from key release' = $good.Replace('"displayVersion":"99H9"', '"displayVersion":"98H9"')
            'key build differs' = $good.Replace($kTail, $kTail.Replace('"build":12345', '"build":12346'))
            'host build differs' = $good.Replace($hHead, $hHead.Replace('"build":12345', '"build":12346'))
            'key build text' = $good.Replace($kTail, $kTail.Replace('"build":12345', '"build":"12345"'))
            'key build with a fraction' = $good.Replace($kTail, $kTail.Replace('"build":12345', '"build":12345.0'))
            'key revision off by one' = $good.Replace($kTail, $kTail.Replace('"revision":54321', '"revision":54322'))
            'host revision off by one' = $good.Replace($hHead, $hHead.Replace('"revision":54321', '"revision":54322'))
            'key revision 10000 against host 1000' = $good.Replace($kTail, $kTail.Replace('"revision":54321', '"revision":10000')).Replace($hHead, $hHead.Replace('"revision":54321', '"revision":1000'))
            'key revision text' = $good.Replace($kTail, $kTail.Replace('"revision":54321', '"revision":"54321"'))
            'key revision with a fraction' = $good.Replace($kTail, $kTail.Replace('"revision":54321', '"revision":54321.0'))
            'key revision with an exponent' = $good.Replace($kTail, $kTail.Replace('"revision":54321', '"revision":5.4321e4'))
            'key revision null' = $good.Replace($kTail, $kTail.Replace('"revision":54321', '"revision":null'))
            'revision above u32 on both sides' = $good.Replace('"revision":54321', '"revision":4294967296')
            'key duplicated field' = $good.Replace('"arch":"x64"', '"arch":"x64","arch":"x64"')
            'probe duplicated' = $good.Replace(',"required":[]', ',"probe":{},"required":[]')
            'key absent' = $tpl.Replace('"key":{"cli_sha256":"KCLI","worker_sha256":"KWRK","release":"99H9","build":12345,"revision":54321,"arch":"x64"},', '').Replace('PCLI', $hc).Replace('PWRK', $hw).Replace('TBL', $ht)
            'key null' = $tpl.Replace('{"cli_sha256":"KCLI","worker_sha256":"KWRK","release":"99H9","build":12345,"revision":54321,"arch":"x64"}', 'null').Replace('PCLI', $hc).Replace('PWRK', $hw).Replace('TBL', $ht)
            'key CLI hash null' = $tpl.Replace('"KCLI"', 'null').Replace('KWRK', $hw).Replace('PCLI', $hc).Replace('PWRK', $hw).Replace('TBL', $ht)
            'table hash null' = $tpl.Replace('"TBL"', 'null').Replace('KCLI', $hc).Replace('KWRK', $hw).Replace('PCLI', $hc).Replace('PWRK', $hw)
            'key CLI differs from probe CLI' = & $mk -Kc $hx
            'key Worker differs from probe Worker' = & $mk -Kw $hx
            'probe CLI differs from key CLI' = & $mk -Pc $hx
            'probe Worker differs from key Worker' = & $mk -Pw $hx
            'CLI differs from the recorded and fresh pair' = & $mk -Kc $hx -Pc $hx
            'Worker differs from the recorded and fresh pair' = & $mk -Kw $hx -Pw $hx
            'upper-case hash text' = & $mk -Kc $hc.ToUpperInvariant() -Pc $hc.ToUpperInvariant()
            'short hash text' = & $mk -Kc $hc.Substring(1) -Pc $hc.Substring(1)
            'non-hex hash text' = & $mk -Kw ('g' * 64) -Pw ('g' * 64)
            'table hash differs from the file' = & $mk -Tb $hx
            'extra text before the report' = ('note' + $LF + $good)
            'second line of text after the report' = ($good + $LF + 'note')
            'two reports on two lines' = ($good + $LF + $good)
            'two reports on one line' = ($good + $good)
            'text after the report' = ($good + ' note')
            'pretty-printed report' = ('{' + $LF + $good.Substring(1))
            'truncated report' = $good.Substring(0, $good.Length - 1)
            'trailing comma' = $good.Substring(0, $good.Length - 1) + ',}'
            'array root' = ('[' + $good + ']')
            'empty output' = ''
            'not JSON' = 'regate'
        }
        foreach ($n in $neg.Keys) { Assert-That "R8 doctor: refused: $n" ($neg[$n] -cne $good -and @(& $chk -Text $neg[$n]).Count -gt 0) }
        $matched = $good.Replace('"row_matched":false', '"row_matched":true').Replace('"reason":"no row for this key"', '"reason":null').Replace('"verdict":"MissingCapability"', '"verdict":"Ready"')
        Assert-That 'R8 doctor: a Ready report with a matched row is refused with exit 0 and with exit 3' ($matched -cne $good -and @(& $chk -Text $matched -Code 0).Count -gt 0 -and @(& $chk -Text $matched).Count -gt 0)
        $unsupported = $good.Replace('"supported":true', '"supported":false').Replace('"verdict":"MissingCapability"', '"verdict":"UnsupportedHost"')
        Assert-That 'R8 doctor: an unsupported host is refused' ($unsupported -cne $good -and @(& $chk -Text $unsupported).Count -gt 0)
        foreach ($c in 0, 1, 2, 124, 125, 126, 137, $null, '3') { Assert-That "R8 doctor: a valid report with exit code '$c' is refused" (@(& $chk -Text $good -Code $c).Count -gt 0) }
        Assert-That 'R8 doctor: a table SHA-256 that differs from the file is refused' (@(& $chk -Text $good -Table $hx).Count -gt 0)
        Assert-That 'R8 doctor: no table file is refused' (@(& $chk -Text $good -Table $null).Count -gt 0)
        Assert-That 'R8 doctor: a fresh image that differs is refused' (@(& $chk -Text $good -Img ([pscustomobject]@{ Cli = $hx; Worker = $hw })).Count -gt 0 -and @(& $chk -Text $good -Img ([pscustomobject]@{ Cli = $hc; Worker = $hx })).Count -gt 0)
        Assert-That 'R8 doctor: a recorded build that differs or is incomplete is refused' (@(& $chk -Text $good -Build ([pscustomobject]@{ cli = $hx; worker = $hw })).Count -gt 0 -and @(& $chk -Text $good -Build ([pscustomobject]@{ cli = $hc })).Count -gt 0 -and @(& $chk -Text $good -Build $null).Count -gt 0)
        Assert-That 'R8 doctor: a cleanup latch file or a stale-gate-row file is refused' (@(& $chk -Text $good -Locks @('cleanup-uncertain-x')).Count -gt 0 -and @(& $chk -Text $good -Locks @('stale-gate-row')).Count -gt 0 -and @(& $chk -Text $good -Locks $null).Count -gt 0)
        Assert-That 'R8 doctor: a refusal names no hash value' ((@(& $chk -Text $good -Table $hx) -join ';') -cnotmatch '[0-9a-f]{64}')
        # Fix 1 (review P2): strict ordinal text, scalar string hashes and the bounded table read. Synthetic values and the self-test directory only.
        # -ceq is culture-aware and can ignore an embedded NUL, so ordinal comparisons are asserted with Test-Ord, never with -cne.
        $nul = '\u0000'
        $neg2 = [ordered]@{
            'verdict with an embedded NUL' = $good.Replace('"verdict":"MissingCapability"', '"verdict":"Missing' + $nul + 'Capability"')
            'verdict with a trailing NUL' = $good.Replace('"verdict":"MissingCapability"', '"verdict":"MissingCapability' + $nul + '"')
            'reason with an embedded NUL' = $good.Replace('no row for this key', 'no row' + $nul + ' for this key')
            'reason with a trailing NUL' = $good.Replace('no row for this key', 'no row for this key' + $nul)
            'verdict member name with an embedded NUL' = $good.Replace('"verdict":', '"verd' + $nul + 'ict":')
            'reason member name with an embedded NUL' = $good.Replace('"reason":', '"rea' + $nul + 'son":')
            'row_matched member name with an embedded NUL' = $good.Replace('"row_matched":', '"row_' + $nul + 'matched":')
            'cleanupLatch member name with an embedded NUL' = $good.Replace('"cleanupLatch":', '"cleanup' + $nul + 'Latch":')
            'key release with a trailing NUL' = $good.Replace('"release":"99H9"', '"release":"99H9' + $nul + '"')
            'displayVersion with a trailing NUL' = $good.Replace('"displayVersion":"99H9"', '"displayVersion":"99H9' + $nul + '"')
            'host arch with a trailing NUL' = $good.Replace('"arch":"X64"', '"arch":"X64' + $nul + '"')
            'key arch with a trailing NUL' = $good.Replace('"arch":"x64"', '"arch":"x64' + $nul + '"')
        }
        foreach ($n in $neg2.Keys) { Assert-That "R8 doctor: refused (ordinal): $n" (-not (Test-Ord $neg2[$n] $good) -and @(& $chk -Text $neg2[$n]).Count -gt 0) }
        Assert-That 'R8 ordinal: Test-Ord tells apart strings that differ only by an embedded NUL and refuses non-strings' ((Test-Ord 'ab' 'ab') -and -not (Test-Ord ('a' + [string][char]0 + 'b') 'ab') -and -not (Test-Ord 'ab' @('ab')) -and -not (Test-Ord $null $null))
        # Recorded and fresh records come from ConvertFrom-Json like the real build record; Get-Path would unroll a one-element array.
        $shapes = [ordered]@{
            'an empty array' = '[]'
            'a singleton array' = '["HASH"]'
            'a nested singleton array' = '[["HASH"]]'
            'a two-element array' = '["HASH","HASH"]'
            'an empty string' = '""'
            'a number' = '7'
            'a boolean' = 'true'
            'null' = 'null'
            'an object' = '{"v":"HASH"}'
            'upper-case text' = '"UPPER"'
            'text with a trailing NUL' = '"HASH\u0000"'
            'short text' = '"abc"'
        }
        $jb = { param($Cli, $Worker, [string]$CliName = 'cli', [string]$WorkerName = 'worker') ('{"' + $CliName + '":' + $Cli + ',"' + $WorkerName + '":' + $Worker + '}') | ConvertFrom-Json }
        $qc = '"' + $hc + '"'
        $qw = '"' + $hw + '"'
        Assert-That 'R8 hashes: a recorded and a fresh record read from JSON text are accepted' (@(& $chk -Text $good -Build (& $jb $qc $qw) -Img (& $jb $qc $qw 'Cli' 'Worker')).Count -eq 0)
        foreach ($n in $shapes.Keys) {
            $sc1 = $shapes[$n].Replace('HASH', $hc).Replace('UPPER', $hc.ToUpperInvariant())
            $sw1 = $shapes[$n].Replace('HASH', $hw).Replace('UPPER', $hw.ToUpperInvariant())
            Assert-That "R8 hashes: a recorded CLI hash as $n is refused" (@(& $chk -Text $good -Build (& $jb $sc1 $qw)).Count -gt 0)
            Assert-That "R8 hashes: a recorded Worker hash as $n is refused" (@(& $chk -Text $good -Build (& $jb $qc $sw1)).Count -gt 0)
            Assert-That "R8 hashes: a fresh CLI hash as $n is refused" (@(& $chk -Text $good -Img (& $jb $sc1 $qw 'Cli' 'Worker')).Count -gt 0)
            Assert-That "R8 hashes: a fresh Worker hash as $n is refused" (@(& $chk -Text $good -Img (& $jb $qc $sw1 'Cli' 'Worker')).Count -gt 0)
        }
        Assert-That 'R8 hashes: a property name that differs in case is refused' (@(& $chk -Text $good -Build (& $jb $qc $qw 'CLI' 'worker')).Count -gt 0 -and @(& $chk -Text $good -Img (& $jb $qc $qw 'cli' 'Worker')).Count -gt 0)
        Assert-That 'R8 hashes: a missing recorded or fresh property is refused' (@(& $chk -Text $good -Build ('{"cli":' + $qc + '}' | ConvertFrom-Json)).Count -gt 0 -and @(& $chk -Text $good -Img ('{"Cli":' + $qc + '}' | ConvertFrom-Json)).Count -gt 0)
        Assert-That 'R8 hashes: a recorded or fresh hashtable is refused' (@(& $chk -Text $good -Build @{ cli = $hc; worker = $hw }).Count -gt 0 -and @(& $chk -Text $good -Img @{ Cli = $hc; Worker = $hw }).Count -gt 0)
        # The table is read only after every other condition holds, so a rejected report causes no table I/O.
        $readsFor = { param($Text, $Code = 3, $Locks = @()) $reads.N = 0; [void]@(& $chk -Text $Text -Code $Code -Locks $Locks); $reads.N }
        Assert-That 'R8 table: a valid report reads the table exactly once' ((& $readsFor $good) -eq 1)
        Assert-That 'R8 table: a report with a different table hash still reads the table once' ((& $readsFor (& $mk -Tb $hx)) -eq 1)
        Assert-That 'R8 table: a bad exit code reads no table' ((& $readsFor $good 1) -eq 0 -and (& $readsFor $good 124) -eq 0 -and (& $readsFor $good $null) -eq 0)
        Assert-That 'R8 table: extra text, a second report and a non-report read no table' ((& $readsFor ('note' + $LF + $good)) -eq 0 -and (& $readsFor ($good + $LF + $good)) -eq 0 -and (& $readsFor 'regate') -eq 0 -and (& $readsFor '') -eq 0)
        Assert-That 'R8 table: a refused verdict, row, reason, latch and lock read no table' ((& $readsFor $neg['verdict Ready']) -eq 0 -and (& $readsFor $neg['row_matched true']) -eq 0 -and (& $readsFor $neg['reason: table absent']) -eq 0 -and (& $readsFor $neg['cleanupLatch one-element array']) -eq 0 -and (& $readsFor $good 3 @('stale-gate-row')) -eq 0)
        Assert-That 'R8 table: a key, host or hash disagreement reads no table' ((& $readsFor $neg['key build differs']) -eq 0 -and (& $readsFor $neg['key release differs from displayVersion']) -eq 0 -and (& $readsFor $neg['key CLI differs from probe CLI']) -eq 0 -and (& $readsFor $neg2['verdict member name with an embedded NUL']) -eq 0)
        $reads.N = 0
        [void]@(& $chk -Text $good -Build ([pscustomobject]@{ cli = $hx; worker = $hw }))
        $r1 = $reads.N
        $reads.N = 0
        [void]@(& $chk -Text $good -Img ([pscustomobject]@{ Cli = $hc; Worker = $hx }))
        Assert-That 'R8 table: a recorded or fresh image disagreement reads no table' ($r1 -eq 0 -and $reads.N -eq 0)
        Assert-That 'R8 table: a reader that throws or returns several values is refused without escaping' (@(& $chk -Text $good -Reader { throw 'synthetic' }).Count -gt 0 -and @(& $chk -Text $good -Reader { $ht; $ht }).Count -gt 0 -and @(& $chk -Text $good -Reader { , @($ht) }).Count -gt 0 -and @(& $chk -Text $good -Reader { '' }).Count -gt 0)
        # Fix 2: the P/Invoke boundary hands the native handle straight to a SafeFileHandle (reflection only; nothing is opened here).
        $fsT = [Regate.Fs]
        $mc = $fsT.GetMethod('CreateFileW')
        $mi = $fsT.GetMethod('GetFileInformationByHandle')
        Assert-That 'table read: CreateFileW returns a SafeFileHandle directly (no raw IntPtr interval)' ($null -ne $mc -and $mc.ReturnType -eq [Microsoft.Win32.SafeHandles.SafeFileHandle])
        Assert-That 'table read: the attribute query takes the SafeFileHandle and an out byte buffer' ($null -ne $mi -and $mi.GetParameters().Count -eq 2 -and $mi.GetParameters()[0].ParameterType -eq [Microsoft.Win32.SafeHandles.SafeFileHandle] -and $mi.GetParameters()[1].ParameterType -eq [byte[]] -and $mi.GetParameters()[1].IsOut)
        Assert-That 'table read: no Regate.Fs method returns or takes a raw IntPtr handle' (@($fsT.GetMethods([Reflection.BindingFlags]'Public,Static,DeclaredOnly') | Where-Object { $_.ReturnType -eq [IntPtr] -or @($_.GetParameters() | Where-Object { $_.Name -in 'file', 'handle' -and $_.ParameterType -eq [IntPtr] }).Count -gt 0 }).Count -eq 0)
        # The bounded table read on synthetic temporary files; the reparse rule is checked on synthetic attribute bits (no link is created).
        $tdir = Join-Path $tmp 'tbl'
        [void](New-Item -ItemType Directory -Path $tdir)
        $tf = Join-Path $tdir 'gate-table.json'
        $free = { param($p) try { [IO.File]::Open($p, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None).Dispose(); $true } catch { $false } }
        $atCap = [byte[]]::new($TableMax)
        [IO.File]::WriteAllBytes($tf, $atCap)
        Assert-That 'table read: a file exactly at the cap is hashed' (Test-Ord (Get-BoundedFileSha $tf $TableMax @($tdir)) (Get-Sha256 $atCap))
        Assert-That 'table read: the file handle is released after an accepted read' (& $free $tf)
        $small = [byte[]]::new(7)
        [IO.File]::WriteAllBytes($tf, $small)
        Assert-That 'table read: a small file is hashed' (Test-Ord (Get-BoundedFileSha $tf $TableMax @($tdir)) (Get-Sha256 $small))
        [IO.File]::WriteAllBytes($tf, [byte[]]::new($TableMax + 1))
        Assert-That 'table read: a file one byte over the cap is refused' ($null -eq (Get-BoundedFileSha $tf $TableMax @($tdir)))
        Assert-That 'table read: the file handle is released after an over-cap refusal' (& $free $tf)
        [IO.File]::WriteAllBytes($tf, [byte[]]::new(3 * $TableMax))
        Assert-That 'table read: a file far over the cap is refused' ($null -eq (Get-BoundedFileSha $tf $TableMax @($tdir)))
        Assert-That 'table read: an absent file is refused' ($null -eq (Get-BoundedFileSha (Join-Path $tdir 'absent.json') $TableMax @($tdir)))
        Assert-That 'table read: a directory in place of the file is refused' ($null -eq (Get-BoundedFileSha $tdir $TableMax @($tdir)))
        Assert-That 'table read: an absent parent directory is refused' ($null -eq (Get-BoundedFileSha $tf $TableMax @((Join-Path $tdir 'missing'))))
        Assert-That 'table read: the plain-file rule refuses a directory or reparse bit (synthetic attribute values)' ((Test-PlainAttr 0x20) -and (Test-PlainAttr 0x80) -and -not (Test-PlainAttr 0x400) -and -not (Test-PlainAttr 0x10) -and -not (Test-PlainAttr 0x430) -and (Test-NoReparse 0x10) -and -not (Test-NoReparse 0x400) -and -not (Test-NoReparse 0x410))
        # R8 call order by static inspection of this script (Step-Cases is never called): a stop that returns must sit between the doctor checks and echo.
        $oe = $null
        $ot = $null
        $oast = [Management.Automation.Language.Parser]::ParseFile($PSCommandPath, [ref]$ot, [ref]$oe)
        $sc = @($oast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -ceq 'Step-Cases' }, $true))
        $st = if ($sc.Count -eq 1) { @($sc[0].Body.EndBlock.Statements) } else { @() }
        $at = { param($Pattern) for ($i = 0; $i -lt $st.Count; $i++) { if ($st[$i].Extent.Text -cmatch $Pattern) { return $i } }; -1 }
        $isStop = { param($S) $S -is [Management.Automation.Language.IfStatementAst] -and $S.Clauses.Count -eq 1 -and $null -eq $S.ElseClause -and $S.Clauses[0].Item1.Extent.Text -ceq 'Test-AnyFail' -and $S.Clauses[0].Item2.Statements.Count -eq 1 -and $S.Clauses[0].Item2.Statements[0] -is [Management.Automation.Language.ReturnStatementAst] -and $null -eq $S.Clauses[0].Item2.Statements[0].Pipeline }
        $stops = @(for ($i = 0; $i -lt $st.Count; $i++) { if (& $isStop $st[$i]) { $i } })
        $iDoc = & $at 'doctor-prerow\.json'
        $iCall = & $at 'Test-PreRowDoctor \$doc\.Code \$doc\.Text'
        $iRec = & $at '^Add-Check ''R8 '
        $iEcho = & $at 'run-code/echo\.js'
        $iGw = & $at 'pre_row_refusal'
        $iCases = & $at '^foreach \(\$c in \$Cases\)'
        Assert-That 'R8 order: Step-Cases runs the doctor, validates its whole stdout and records the check before echo' ($sc.Count -eq 1 -and $iDoc -ge 0 -and $iDoc -lt $iCall -and $iCall -lt $iRec -and $iRec -lt $iEcho)
        Assert-That 'R8 order: an unconditional "if (Test-AnyFail) { return }" sits between the recorded check and echo' ($iRec -ge 0 -and $iEcho -gt $iRec -and @($stops | Where-Object { $_ -gt $iRec -and $_ -lt $iEcho }).Count -ge 1)
        Assert-That 'R8 order: the stops after echo and after the Gateway check are preserved' ($iGw -gt $iEcho -and $iCases -gt $iGw -and @($stops | Where-Object { $_ -gt $iEcho -and $_ -lt $iGw }).Count -ge 1 -and @($stops | Where-Object { $_ -gt $iGw -and $_ -lt $iCases }).Count -ge 1)
        # Static shape of the reader and of its use (nothing is executed).
        $bf = @($oast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -ceq 'Get-BoundedFileSha' }, $true))
        Assert-That 'table read: the reader never uses a ReadAll call, bounds its buffer by the cap plus one and applies the plain-file rule' ($bf.Count -eq 1 -and $bf[0].Body.Extent.Text -cnotmatch 'ReadAll|Get-FileSha' -and $bf[0].Body.Extent.Text -cmatch '\$Max \+ 1' -and $bf[0].Body.Extent.Text -cmatch 'Test-PlainAttr' -and $bf[0].Body.Extent.Text -cmatch 'Test-NoReparse')
        Assert-That 'table read: the reader receives the SafeFileHandle straight from CreateFileW into the variable owned by finally, with no raw handle' ($bf.Count -eq 1 -and $bf[0].Body.Extent.Text -cmatch '\$h = \[Regate\.Fs\]::CreateFileW\(' -and $bf[0].Body.Extent.Text -cnotmatch '\$raw|IntPtr\]::new|DangerousGetHandle|SafeFileHandle\]::new|GetFileInformationByHandle\(\$raw')
        Assert-That 'table read: Step-Cases reads the table only through the bounded reader handed to the guard' (@($st | Where-Object { $_.Extent.Text -cmatch 'Get-FileSha|ReadAll|File\]::Exists' }).Count -eq 0 -and @($st | Where-Object { $_.Extent.Text -cmatch 'Get-BoundedFileSha' }).Count -eq 1 -and $iCall -ge 0 -and $st[$iCall].Extent.Text -cmatch 'Test-PreRowDoctor \$doc\.Code \$doc\.Text \(Get-Pass ''build''\)\.data \$img \$readTable ')
        $echoText = Get-OwnerEchoText '20261210T051234Z-abc1234'
        Assert-That 'owner text: the elevated echo command names tether with a 60 s limit' ($echoText -cmatch '^owner command \(administrator terminal, repository root, pwsh\): tether --timeout 60 -- \S+codemode\.exe run-code --code \S+/echo\.js > \.local/proofs/regate/20261210T051234Z-abc1234/elevated-echo\.json\z')
        $old = 'job' + 'run'
        $selfFns = @()
        $fixtureNames = @('host-nested.ps1', 'elevated-host.ps1', 'ctrlc-probe.ps1')
        foreach ($f in @($PSCommandPath) + @($fixtureNames | ForEach-Object { Join-Path $Root "$Fixtures\$_" })) {
            $leaf = [IO.Path]::GetFileName($f)
            $text = [IO.File]::ReadAllText($f)
            $te = $null
            $tt = $null
            $ast = [Management.Automation.Language.Parser]::ParseInput($text, [ref]$tt, [ref]$te)
            Assert-That "supervisor: $leaf parses and does not name the old supervisor" ($te.Count -eq 0 -and $text.IndexOf($old, [StringComparison]::OrdinalIgnoreCase) -lt 0)
            $cmds = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] }, $true))
            $sp = @($cmds | Where-Object { $_.GetCommandName() -ieq 'Start-Process' })
            $want = switch ($leaf) { 'regate.ps1' { 2 } 'elevated-host.ps1' { 1 } default { 0 } }
            $viaTether = @($sp | Where-Object {
                    $els = @($_.CommandElements)
                    $hit = $false
                    for ($k = 0; $k -lt $els.Count - 1; $k++) {
                        if ($els[$k] -is [Management.Automation.Language.CommandParameterAst] -and $els[$k].ParameterName -ieq 'FilePath' -and $els[$k + 1] -is [Management.Automation.Language.StringConstantExpressionAst] -and $els[$k + 1].Value -ceq 'tether') { $hit = $true }
                    }
                    $hit
                })
            Assert-That "supervisor: every Start-Process of $leaf starts tether ($want expected)" ($sp.Count -eq $want -and $viaTether.Count -eq $want)
            if ($leaf -in @('host-nested.ps1', 'elevated-host.ps1')) {
                $calls = @($cmds | Where-Object { $_.InvocationOperator -eq 'Ampersand' -and $_.CommandElements[0] -is [Management.Automation.Language.StringConstantExpressionAst] -and $_.CommandElements[0].Value -ceq 'tether' })
                Assert-That "supervisor: $leaf calls tether for its fixed command" ($calls.Count -eq 1)
            }
            if ($leaf -ceq 'regate.ps1') { $selfFns = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] }, $true)) }
        }
        foreach ($fn in 'Invoke-Job', 'Get-OwnerEchoText', 'Step-Ctrlc', 'Step-DriveChange') {
            $def = @($selfFns | Where-Object { $_.Name -ceq $fn })
            Assert-That "supervisor: $fn builds its supervisor arguments through Get-SupervisorArgv" ($def.Count -eq 1 -and @($def[0].Body.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] -and $n.GetCommandName() -ceq 'Get-SupervisorArgv' }, $true)).Count -eq 1)
        }
        $probe = [IO.File]::ReadAllText((Join-Path $Root "$Fixtures\ctrlc-probe.ps1"))
        $pt = $null
        $pe = $null
        $pastAst = [Management.Automation.Language.Parser]::ParseInput($probe, [ref]$pt, [ref]$pe)
        $pcmds = @($pastAst.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] }, $true))
        Assert-That 'ctrlc-probe: no call operator, dot-sourcing or process-creating command' (@($pcmds | Where-Object { $_.InvocationOperator -ne 'Unknown' -or $_.GetCommandName() -iin @('Start-Process', 'Start-Job', 'Start-ThreadJob', 'Invoke-Expression', 'iex', 'Invoke-Command', 'Invoke-CimMethod', 'Invoke-WmiMethod') }).Count -eq 0)
        Assert-That 'ctrlc-probe: no process-creating API name in the script or its C# text' ($probe -cnotmatch '(?i)Diagnostics\.Process|ProcessStartInfo|CreateProcess|Process\]::Start|Win32_Process|ShellExecute')
        Assert-That 'ctrlc-probe: the Ctrl-C flag is volatile and no script block handles the event' ($probe -cmatch 'static volatile bool' -and $probe -cmatch 'CancelKeyPress \+=' -and $probe -cnotmatch 'Register-ObjectEvent|add_CancelKeyPress')
        Assert-That 'ctrlc-probe: one cleanup function with one resource deletion' (([regex]::Matches($probe, 'function Complete-Probe')).Count -eq 1 -and ([regex]::Matches($probe, [regex]::Escape('[IO.File]::Delete('))).Count -eq 1)
        Assert-That 'ctrlc-probe: the process ends through Environment.Exit on the cleanup path' ($probe -cmatch [regex]::Escape('[Environment]::Exit('))
        $codes = @('CodeCtrlC', 'CodeExpired', 'CodeFailed' | ForEach-Object { $m = [regex]::Match($probe, '\$' + $_ + '\s*=\s*(\d+)'); if ($m.Success) { [int64]$m.Groups[1].Value } else { -1 } })
        Assert-That 'ctrlc-probe: three distinct dedicated exit codes outside {0, 1, 124, 125, 126, 137, 0xC000013A}' ($codes.Count -eq 3 -and @($codes | Select-Object -Unique).Count -eq 3 -and @($codes | Where-Object { $_ -in @(-1, 0, 1, 124, 125, 126, 137, 3221225786) }).Count -eq 0)
        Assert-That 'ctrlc-probe: the marker prefix is fixed' ($probe -cmatch '\$Prefix = ''ctrlc-probe-''')
    } finally {
        $full = [IO.Path]::GetFullPath($tmp)
        if ($full.StartsWith([IO.Path]::GetFullPath($tmpRoot) + '\', [StringComparison]::OrdinalIgnoreCase)) { Remove-Item -LiteralPath $full -Recurse -Force -ErrorAction SilentlyContinue }
    }
    Say $(if ($script:SelfFail) { "selftest: FAIL ($($script:SelfFail) checks)" } else { 'selftest: PASS' })
    [int]($script:SelfFail -ne 0)
}

# ---- 진입 ----
if ($SelfTest) { exit (Invoke-SelfTest) }
if ($Step -eq 'preflight') { if ($Run) { Stop-Usage 'preflight makes the run ID; do not pass -Run' } }
elseif (-not (Test-RunId $Run)) { Stop-Usage '-Run must match ^\d{8}T\d{6}Z-[0-9a-f]{7}$' }
if (($Step -eq 'host-nested') -ne [bool]$HostName) { Stop-Usage '-HostName is required for host-nested and only for it' }
if ($Step -eq 'apply') {
    if ($DraftSha256 -cnotmatch '^[0-9a-fA-F]{64}\z') { Stop-Usage 'apply needs -DraftSha256 <64 hex>' }
    $DraftSha256 = $DraftSha256.ToLowerInvariant()
} elseif ($DraftSha256) { Stop-Usage '-DraftSha256 is only for apply' }
Set-Location -LiteralPath $Root
[Environment]::CurrentDirectory = $Root
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$OutputEncoding = [Text.UTF8Encoding]::new($false)
foreach ($n in $ClearEnv) { Remove-Item -LiteralPath "Env:$n" -ErrorAction SilentlyContinue }
$script:Key = if ($Step -eq 'host-nested') { "host-nested:$HostName" } else { $Step }
$h = Invoke-Job 30 @('git', 'rev-parse', '--short=7', 'HEAD') ''
$head = $h.Text.Trim()
if ($h.Code -ne 0 -or $head -cnotmatch '^[0-9a-f]{7}\z') { Stop-Usage 'cannot read HEAD' }
if ($Step -eq 'preflight') {
    $Run = '{0:yyyyMMddTHHmmssZ}-{1}' -f [DateTime]::UtcNow, $head
} elseif ($head -cne $Run.Substring($Run.Length - 7)) { Stop-Usage 'HEAD differs from the run ID commit' }
$script:Head = $head
$script:RunDir = Join-Path $Root ".local\proofs\regate\$Run"
$script:StateFile = Join-Path $script:RunDir 'state.json'
if ($Step -eq 'preflight') { [void](New-Item -ItemType Directory -Path $script:RunDir) }
elseif (-not (Test-Path -LiteralPath $script:StateFile)) { Stop-Usage 'unknown -Run (no state.json)' }
if ($Prereq.ContainsKey($Step)) {
    foreach ($p in $Prereq[$Step]) { if (-not (Get-Pass $p)) { Stop-Usage "not started: $p is not PASS" } }
}
Say "run: $Run"
New-StepDir ($script:Key -replace ':', '-')
try {
    if ($Step -notin @('preflight', 'build')) {
        $b = (Get-Pass 'build').data
        $img = Get-Images
        Add-Check 'release images equal the build record' ($img.Cli -ceq $b.cli -and $img.Worker -ceq $b.worker)
    }
    if (-not (Test-AnyFail)) { & ('Step-' + ($Step -replace '-', '')) }
    $script:Finished = $true
} catch {
    Add-Check 'step error' $false (Get-Safe $_.Exception.Message)
    $script:Finished = $true
} finally {
    Complete-Step
}
exit $script:ExitCode
