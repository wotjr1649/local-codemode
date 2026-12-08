# N-09 host-nested(plan §4 B-05): 설치된 Host(Claude Code·Codex)의 셸에서 사용자가 직접 실행하는 고정 명령이다.
# 하는 일: 상위 프로세스 계보와 각 프로세스의 Job 소속 여부를 기록하고, 고정 C-09 형식 명령 하나를 jobrun으로 실행한다.
# 하지 않는 일: 자격 증명 접근, Host 설정 변경, 인자로 받은 명령 실행. 인자는 받지 않는다.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
Set-Location $Root
Add-Type -Namespace HostNested -Name Native -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern System.IntPtr OpenProcess(uint access, bool inherit, uint pid);
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern bool IsProcessInJob(System.IntPtr process, System.IntPtr job, out bool result);
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern bool CloseHandle(System.IntPtr handle);
'@
# 상위 Host 프로세스는 PROCESS_QUERY_LIMITED_INFORMATION(0x1000)으로만 연다.
function InJob($id) {
    $handle = [HostNested.Native]::OpenProcess(0x1000, $false, [uint32]$id)
    if ($handle -eq [IntPtr]::Zero) { return $null }
    try {
        $r = $false
        if ([HostNested.Native]::IsProcessInJob($handle, [IntPtr]::Zero, [ref]$r)) { return $r }
        return $null
    } finally {
        [void][HostNested.Native]::CloseHandle($handle)
    }
}
$chain = @()
$id = $PID
for ($i = 0; $i -lt 6 -and $id; $i++) {
    $p = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId=$id" -Property ProcessId, ParentProcessId, Name
    if (-not $p) { break }
    $chain += [pscustomobject]@{ pid = [int]$p.ProcessId; name = $p.Name; in_job = (InJob $id) }
    $id = [int]$p.ParentProcessId
}
[pscustomobject]@{ pwsh = "$($PSVersionTable.PSVersion)"; chain = $chain } | ConvertTo-Json -Compress -Depth 4
$cmd = @('--timeout', '60', '--', 'target/x86_64-pc-windows-msvc/release/codemode.exe', 'conformance', '--case', 'host-nested', '--manifest', '.local/config/native-fixtures.json')
& jobrun @cmd
exit $LASTEXITCODE
