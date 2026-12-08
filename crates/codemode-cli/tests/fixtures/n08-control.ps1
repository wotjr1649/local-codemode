# N-08 대조군(plan §2-16, §4 B-05). 관측기가 소켓·프로세스 활동을 실제로 보는지 보이는 합성 활동이다. 제품과 무관하다.
# 하는 일: loopback UDP socket을 5초 이상 유지하며 자기 포트로 1회 송신, 열고 보내고 200 ms 유지한 뒤 닫는 loopback UDP socket 10회,
# 200 ms 안에 끝나는 자식 프로세스(cmd.exe /d /c exit 0) 10회. 모든 활동의 PID·포트를 -ControlFile에 JSON lines로 적는다.
# 관측기(n08-observe.ps1)가 자기 Job 안에서 실행한다.
# 하지 않는 일: loopback 밖 주소 사용, 외부 접속, 다른 파일 쓰기. 쓰기 경로는 저장소 .local\proofs\native-gate\n08 아래만 허용한다.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$ControlFile)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
$Proofs = Join-Path $Root '.local\proofs\native-gate\n08'
New-Item -ItemType Directory -Force -Path $Proofs | Out-Null
$Out = [IO.Path]::GetFullPath($ControlFile)
if (-not $Out.StartsWith($Proofs + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'control file must live under .local\proofs\native-gate\n08' }
$Loop = [Net.IPAddress]::Loopback
function Note($kind, $data) {
    $data['kind'] = $kind
    # 자식 기록은 자식 PID를 그대로 둔다. 덮어쓰면 관측기가 놓친 자식도 검출로 세어진다.
    if (-not $data.ContainsKey('pid')) { $data['pid'] = $PID }
    $data['t'] = [DateTime]::UtcNow.ToString('o')
    ($data | ConvertTo-Json -Compress) | Add-Content -LiteralPath $Out -Encoding utf8
}
function Send-Self($udp) {
    $port = $udp.Client.LocalEndPoint.Port
    [void]$udp.Send([byte[]](0x63), 1, '127.0.0.1', $port)
    return $port
}

$long = [Net.Sockets.UdpClient]::new([Net.IPEndPoint]::new($Loop, 0))
try {
    $port = Send-Self $long
    Note 'udp-long' @{ port = $port }
    # 긴 socket을 쥔 채 짧은 활동을 한다. 긴 socket은 열린 뒤 최소 5초 유지한다.
    $until = [DateTime]::UtcNow.AddSeconds(5)
    for ($i = 0; $i -lt 10; $i++) {
        $s = [Net.Sockets.UdpClient]::new([Net.IPEndPoint]::new($Loop, 0))
        try { $p = Send-Self $s; Note 'udp-short' @{ port = $p }; Start-Sleep -Milliseconds 200 } finally { $s.Close() }
        $kid = Start-Process -FilePath "$env:SystemRoot\System32\cmd.exe" -ArgumentList '/d', '/c', 'exit 0' -WindowStyle Hidden -PassThru
        # 관측기가 PID와 생성 시각이 모두 맞을 때만 이 기록으로 자식을 확정한다(읽지 못하면 0).
        $kct = 0; try { $kct = $kid.StartTime.ToFileTimeUtc() } catch { }
        Note 'child' @{ pid = $kid.Id; ct = $kct }
        [void]$kid.WaitForExit(200)
        Start-Sleep -Milliseconds 100
    }
    $left = ($until - [DateTime]::UtcNow).TotalMilliseconds
    if ($left -gt 0) { Start-Sleep -Milliseconds ([int]$left) }
} finally {
    $long.Close()
}
Note 'done' @{}
