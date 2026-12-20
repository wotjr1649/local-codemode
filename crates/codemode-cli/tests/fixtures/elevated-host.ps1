# elevated-host(plan §4 B-05·B-06, §2-25 b): 소유자가 관리자(상승) 터미널에서 직접 실행하는 고정 명령이다.
# What it does: records the token mode (integrity, elevation, elevation type, restriction, AppContainer) of this shell and its parent processes, and runs a fixed
# C-09 form command (case elevated-host, one smoke) under tether while sampling the token mode of the codemode.exe chain (elevated parent, demoted
# child Host, launcher) the same way. The record goes to one file under .local/proofs/elevated-host/ only.
# tether is the owner's private supervisor; another supervisor that enforces the timeout and reports the process-tree exit may stand in, with the command adapted by the person running it.
# 하지 않는 일: 자격 증명 접근, OS·Host 설정 변경, 인자로 받은 명령 실행, 콘솔 제어 이벤트 생성(GenerateConsoleCtrlEvent).
# The only arguments are the two paths below, used only in the fixed commands. 상승 셸이 아니면 아무것도 실행하지 않고 끝난다.
# 2단계(plan §2-26 a): 같은 상승 터미널에서 C-09 cancel-timeout을 실행하고, 첫 fixture cancel-timeout이 도는 동안
# (실행 deadline 5초 안) 소유자가 손으로 Ctrl-C를 한 번 누른다. 스크립트는 신호를 만들지 않는다. 비상승 터미널의 같은 단계는
# 이 스크립트가 아니라 소유자가 C-09 명령을 직접 실행한다(plan §2-26 a 소유자 실행 단계).
#Requires -Version 7
[CmdletBinding()]
param(
    # Path to <root>\bin\codemode.exe of the staged install layout (conformance §2); the state root comes from this path.
    [Parameter(Mandatory)][ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })][string]$Codemode,
    # Path to the C-09 manifest (conformance §4), kept outside the install directory.
    [Parameter(Mandatory)][ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })][string]$Manifest
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
$Codemode = (Resolve-Path -LiteralPath $Codemode).Path
$Manifest = (Resolve-Path -LiteralPath $Manifest).Path
Set-Location $Root
Add-Type -Namespace ElevatedHost -Name Native -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern System.IntPtr OpenProcess(uint access, bool inherit, uint pid);
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern bool CloseHandle(System.IntPtr handle);
[System.Runtime.InteropServices.DllImport("advapi32.dll", SetLastError=true)] public static extern bool OpenProcessToken(System.IntPtr process, uint access, out System.IntPtr token);
[System.Runtime.InteropServices.DllImport("advapi32.dll", SetLastError=true)] public static extern bool GetTokenInformation(System.IntPtr token, int cls, System.IntPtr info, int len, out int ret);
[System.Runtime.InteropServices.DllImport("advapi32.dll")] public static extern bool IsTokenRestricted(System.IntPtr token);
[System.Runtime.InteropServices.DllImport("advapi32.dll")] public static extern System.IntPtr GetSidSubAuthorityCount(System.IntPtr sid);
[System.Runtime.InteropServices.DllImport("advapi32.dll")] public static extern System.IntPtr GetSidSubAuthority(System.IntPtr sid, uint n);
'@
# 토큰 모드. 프로세스는 PROCESS_QUERY_LIMITED_INFORMATION(0x1000), 토큰은 TOKEN_QUERY(0x8)로만 연다. 못 읽은 값은 null이다.
# 정보 클래스: 18 TokenElevationType(1 default, 2 full, 3 limited), 20 TokenElevation, 25 TokenIntegrityLevel, 29 TokenIsAppContainer.
$TokenMode = {
    param($id)
    $handle = [ElevatedHost.Native]::OpenProcess(0x1000, $false, [uint32]$id)
    if ($handle -eq [IntPtr]::Zero) { return $null }
    $tok = [IntPtr]::Zero
    try {
        if (-not [ElevatedHost.Native]::OpenProcessToken($handle, 0x8, [ref]$tok)) { return $null }
        $buf = [Runtime.InteropServices.Marshal]::AllocHGlobal(256)
        try {
            $n = 0
            $il = $null
            if ([ElevatedHost.Native]::GetTokenInformation($tok, 25, $buf, 256, [ref]$n)) {
                $sid = [Runtime.InteropServices.Marshal]::ReadIntPtr($buf)
                $cnt = [Runtime.InteropServices.Marshal]::ReadByte([ElevatedHost.Native]::GetSidSubAuthorityCount($sid))
                $il = '0x{0:X4}' -f [uint32][Runtime.InteropServices.Marshal]::ReadInt32([ElevatedHost.Native]::GetSidSubAuthority($sid, [uint32]($cnt - 1)))
            }
            $read = { param($cls) if ([ElevatedHost.Native]::GetTokenInformation($tok, $cls, $buf, 4, [ref]$n)) { [Runtime.InteropServices.Marshal]::ReadInt32($buf) } else { $null } }
            $elevated = & $read 20
            $ac = & $read 29
            return [pscustomobject]@{
                integrity = $il
                elevated = if ($null -eq $elevated) { $null } else { $elevated -ne 0 }
                elevation_type = & $read 18
                restricted = [ElevatedHost.Native]::IsTokenRestricted($tok)
                app_container = if ($null -eq $ac) { $null } else { $ac -ne 0 }
            }
        } finally { [Runtime.InteropServices.Marshal]::FreeHGlobal($buf) }
    } finally {
        if ($tok -ne [IntPtr]::Zero) { [void][ElevatedHost.Native]::CloseHandle($tok) }
        [void][ElevatedHost.Native]::CloseHandle($handle)
    }
}
$self = & $TokenMode $PID
if (-not $self -or $self.elevated -ne $true) {
    Write-Error 'elevated-host: run this from an elevated (administrator) terminal; nothing was run.'
    exit 2
}
$chain = @()
$id = $PID
for ($i = 0; $i -lt 6 -and $id; $i++) {
    $p = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId=$id" -Property ProcessId, ParentProcessId, Name
    if (-not $p) { break }
    $chain += [pscustomobject]@{ pid = [int]$p.ProcessId; name = $p.Name; token = (& $TokenMode $id) }
    $id = [int]$p.ParentProcessId
}
# 실행 중 codemode.exe 사슬 표본: 50 ms마다, 처음 본 프로세스마다 한 번(부모 PID와 토큰 모드). 최대 70초.
$state = [hashtable]::Synchronized(@{ stop = $false; seen = [ordered]@{} })
$sampler = Start-ThreadJob -ArgumentList $state, $TokenMode.ToString() -ScriptBlock {
    param($state, $modeText)
    $mode = [scriptblock]::Create($modeText)
    $until = [DateTime]::UtcNow.AddSeconds(70)
    while (-not $state.stop -and [DateTime]::UtcNow -lt $until) {
        foreach ($p in @(Get-Process -Name codemode -ErrorAction SilentlyContinue)) {
            $key = "$($p.Id)"
            if (-not $state.seen.Contains($key)) {
                $parent = $null
                try { $parent = $p.Parent.Id } catch { }
                $state.seen[$key] = [pscustomobject]@{ pid = $p.Id; parent = $parent; token = (& $mode $p.Id) }
            }
        }
        Start-Sleep -Milliseconds 50
    }
}
$cmd = @('--timeout', '60', '--', $Codemode, 'conformance', '--case', 'elevated-host', '--manifest', $Manifest)
try {
    $out = @(& tether @cmd)
    $code = $LASTEXITCODE
} finally {
    $state.stop = $true
    [void](Wait-Job $sampler -Timeout 5)
    Remove-Job $sampler -Force
}
$record = [pscustomobject]@{
    pwsh = "$($PSVersionTable.PSVersion)"
    chain = $chain
    codemode = @($state.seen.Values)
    exit_code = $code
    report = ($out -join "`n")
}
$dir = Join-Path $Root '.local\proofs\elevated-host'
[void](New-Item -ItemType Directory -Force -Path $dir)
$stamp = '{0:yyyyMMddTHHmmssZ}' -f [DateTime]::UtcNow
$file = Join-Path $dir "$stamp.json"
$record | ConvertTo-Json -Compress -Depth 6 | Set-Content -LiteralPath $file -Encoding utf8NoBOM
$out
Write-Host "elevated-host record: $([IO.Path]::GetRelativePath($Root, $file))"
# 2단계. 기대: host.cancel 사유 user, status cancelled, host.worker_exit 16, Verified 회수, 그 뒤 새 Worker 없음(남은 fixture는
# blocked), 종료 코드 0xC000013A. deadline 전에 누르지 못해 timed_out이면 그 단계는 blocked이고 다시 한다.
# Note: if tether ends its own Job on Ctrl-C, the Host ends before reclamation and the expectation does not hold. Record that result as it is.
# 보고서는 Ctrl-C로 셸 파이프라인이 멈춰도 남도록 파일로 바로 받고, 종료 기록은 finally에서 쓴다.
$answer = Read-Host 'Ctrl-C step: press Enter to start cancel-timeout, then press Ctrl-C once within 5 seconds (type skip to end)'
if ($answer -eq 'skip') { exit $code }
$reportFile = Join-Path $dir "$stamp.cancel-timeout.report.json"
# Start-Process joins the elements with spaces, so quote the two paths (the direct tether calls above keep each element as one argument).
$cancelArgs = @('--timeout', '180', '--', ('"{0}"' -f $Codemode), 'conformance', '--case', 'cancel-timeout', '--manifest', ('"{0}"' -f $Manifest))
$proc = Start-Process -FilePath 'tether' -ArgumentList $cancelArgs -NoNewWindow -PassThru -RedirectStandardOutput $reportFile
try {
    $proc.WaitForExit()
} finally {
    $proc.WaitForExit()
    $step = [pscustomobject]@{ exit_code = $proc.ExitCode; exit_hex = ('0x{0:X8}' -f $proc.ExitCode); expected_hex = '0xC000013A' }
    $stepFile = Join-Path $dir "$stamp.cancel-timeout.json"
    $step | ConvertTo-Json -Compress | Set-Content -LiteralPath $stepFile -Encoding utf8NoBOM
    Write-Host "cancel-timeout step: $([IO.Path]::GetRelativePath($Root, $stepFile)) $($step.exit_hex)"
}
exit $code
