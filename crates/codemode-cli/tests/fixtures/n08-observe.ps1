# N-08 관측기(plan §2-16, §4 B-05). 비상승 pwsh 세션 전용 읽기 전용 관측기이며 실행 전 정적 검토 대상이다.
# 하는 일: 1초(기본) 주기로 프로세스 목록과 TCP/UDP endpoint를 읽어, 소유 PID(릴리스 codemode.exe·codemode-worker.exe와 그
# 자손)와 대조군 PID(n08-control.ps1과 그 자손)에 귀속된 프로세스·socket을 .local\proofs\native-gate\n08 아래에 JSON lines로 적는다.
# 하지 않는 일: 네트워크 접속, 프로세스 생성·종료, 설정 변경, 관리자 도구(ETW·pktmon) 사용, 저장소 .local\proofs 밖에 쓰기.
# 자체 상한 240초(종료 뒤 관측 60초 포함). 제품 PID 귀속 socket이나 예상 밖 프로세스가 하나라도 보이면 summary가 fail을 적는다.
[CmdletBinding()]
param(
    # plan이 정한 주기는 1000 ms다. 더 짧은 값은 소유자가 정할 때만 쓴다(검출률이 올라가고 부하가 는다).
    [ValidateRange(100, 1000)][int]$IntervalMs = 1000,
    [string]$ReleaseDir = 'target\x86_64-pc-windows-msvc\release'
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$CapSeconds = 240
$PostSeconds = 60
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
$Proofs = Join-Path $Root '.local\proofs\native-gate\n08'
$Release = (Resolve-Path (Join-Path $Root $ReleaseDir)).Path
$ProductImages = @('codemode.exe', 'codemode-worker.exe') | ForEach-Object { Join-Path $Release $_ }
$Expected = @('codemode.exe', 'codemode-worker.exe')

if ([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole('Administrators')) {
    throw 'run this observer from the non-elevated session (plan §4 B-04)'
}
New-Item -ItemType Directory -Force -Path $Proofs | Out-Null
$Stamp = Get-Date -Format 'yyyyMMddTHHmmss'
$Log = Join-Path $Proofs "observer-$Stamp.jsonl"
$Control = Join-Path $Proofs "control-$Stamp.jsonl"
function Write-Event($kind, $data) {
    $data['kind'] = $kind
    $data['t'] = [DateTime]::UtcNow.ToString('o')
    ($data | ConvertTo-Json -Compress -Depth 4) | Add-Content -LiteralPath $Log -Encoding utf8
}

$role = @{}      # pid -> product | control
$names = @{}     # pid -> name
$seenSock = @{}  # 'pid|proto|local' -> true
$productSockets = 0
$unexpected = 0
$lastProduct = $null
$started = [DateTime]::UtcNow
Write-Host "control file for n08-control.ps1: $Control"
Write-Event 'start' @{ control_file = $Control; interval_ms = $IntervalMs; cap_s = $CapSeconds; release = $Release }

while (([DateTime]::UtcNow - $started).TotalSeconds -lt $CapSeconds) {
    $procs = Get-CimInstance -ClassName Win32_Process -Property ProcessId, ParentProcessId, Name, ExecutablePath, CommandLine
    foreach ($p in $procs) {
        $id = [int]$p.ProcessId
        if ($role.ContainsKey($id)) { continue }
        $parentRole = $role[[int]$p.ParentProcessId]
        $kind = $null
        if ($p.ExecutablePath -and $ProductImages -contains $p.ExecutablePath) { $kind = 'product' }
        elseif ($p.CommandLine -and $p.CommandLine -like '*n08-control.ps1*' -and $id -ne $PID) { $kind = 'control' }
        elseif ($parentRole) { $kind = $parentRole }
        if ($kind) {
            $role[$id] = $kind
            $names[$id] = $p.Name
            $odd = ($kind -eq 'product') -and ($Expected -notcontains $p.Name)
            if ($odd) { $unexpected++ }
            Write-Event 'process' @{ pid = $id; ppid = [int]$p.ParentProcessId; name = $p.Name; role = $kind; unexpected = $odd }
        }
    }
    $alive = @($procs | ForEach-Object { [int]$_.ProcessId } | Where-Object { $role[$_] -eq 'product' })
    if ($alive.Count -gt 0) { $lastProduct = [DateTime]::UtcNow }
    $owned = @($role.Keys)
    if ($owned.Count -gt 0) {
        $tcp = @(Get-NetTCPConnection -ErrorAction SilentlyContinue | Where-Object { $owned -contains [int]$_.OwningProcess })
        $udp = @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object { $owned -contains [int]$_.OwningProcess })
        foreach ($c in $tcp) {
            $k = "$($c.OwningProcess)|tcp|$($c.LocalAddress):$($c.LocalPort)>$($c.RemoteAddress):$($c.RemotePort)"
            if ($seenSock[$k]) { continue }
            $seenSock[$k] = $true
            if ($role[[int]$c.OwningProcess] -eq 'product') { $productSockets++ }
            Write-Event 'socket' @{ pid = [int]$c.OwningProcess; proto = 'tcp'; local = "$($c.LocalAddress):$($c.LocalPort)"; remote = "$($c.RemoteAddress):$($c.RemotePort)"; state = "$($c.State)"; role = $role[[int]$c.OwningProcess] }
        }
        foreach ($c in $udp) {
            $k = "$($c.OwningProcess)|udp|$($c.LocalAddress):$($c.LocalPort)"
            if ($seenSock[$k]) { continue }
            $seenSock[$k] = $true
            if ($role[[int]$c.OwningProcess] -eq 'product') { $productSockets++ }
            Write-Event 'socket' @{ pid = [int]$c.OwningProcess; proto = 'udp'; local = "$($c.LocalAddress):$($c.LocalPort)"; role = $role[[int]$c.OwningProcess] }
        }
    }
    # 제품 프로세스가 한 번이라도 보인 뒤 마지막으로 보인 시각에서 PostSeconds가 지나면 끝낸다.
    if ($lastProduct -and ([DateTime]::UtcNow - $lastProduct).TotalSeconds -ge $PostSeconds) { break }
    Start-Sleep -Milliseconds $IntervalMs
}

# 대조군 검출률: n08-control.ps1이 적은 파일을 읽어 관측기가 본 것과 맞춘다.
$ctl = @(if (Test-Path -LiteralPath $Control) { Get-Content -LiteralPath $Control | ForEach-Object { $_ | ConvertFrom-Json } })
$shortUdp = @($ctl | Where-Object kind -eq 'udp-short')
$shortKids = @($ctl | Where-Object kind -eq 'child')
$longUdp = @($ctl | Where-Object kind -eq 'udp-long')
$hitUdp = @($shortUdp | Where-Object { $seenSock.ContainsKey("$($_.pid)|udp|127.0.0.1:$($_.port)") }).Count
$hitKids = @($shortKids | Where-Object { $role.ContainsKey([int]$_.pid) }).Count
$hitLong = @($longUdp | Where-Object { $seenSock.ContainsKey("$($_.pid)|udp|127.0.0.1:$($_.port)") }).Count
$summary = @{
    product_seen = ($null -ne $lastProduct)
    product_sockets = $productSockets
    unexpected_product_processes = $unexpected
    control_long_udp = "$hitLong/$($longUdp.Count)"
    control_short_udp = "$hitUdp/$($shortUdp.Count)"
    control_short_children = "$hitKids/$($shortKids.Count)"
    verdict_hint = if ($productSockets -gt 0 -or $unexpected -gt 0) { 'fail' } elseif (-not $lastProduct) { 'blocked: no product process observed' } else { 'review: compare control rates with the plan threshold (9/10)' }
}
Write-Event 'summary' $summary
$summary | ConvertTo-Json -Compress
