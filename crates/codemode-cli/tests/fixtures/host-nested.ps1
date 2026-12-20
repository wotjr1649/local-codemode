# N-09 host-nested(plan §4 B-05): 설치된 Host(Claude Code·Codex)의 셸에서 사용자가 직접 실행하는 고정 명령이다.
# What it does: records the parent process lineage and each process's Job membership, and runs one fixed C-09 form command under tether.
# tether is the owner's private supervisor; another supervisor that enforces the timeout and reports the process-tree exit may stand in, with the command adapted by the person running it.
# 하지 않는 일: 자격 증명 접근, Host 설정 변경, 인자로 받은 명령 실행. The only arguments are the two paths below; they are used only as the codemode.exe and manifest arguments of the fixed command.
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
Add-Type -Namespace HostNested -Name Native -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern System.IntPtr OpenProcess(uint access, bool inherit, uint pid);
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern bool IsProcessInJob(System.IntPtr process, System.IntPtr job, out bool result);
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern bool CloseHandle(System.IntPtr handle);
[System.Runtime.InteropServices.DllImport("advapi32.dll", SetLastError=true)] public static extern bool OpenProcessToken(System.IntPtr process, uint access, out System.IntPtr token);
[System.Runtime.InteropServices.DllImport("advapi32.dll", SetLastError=true)] public static extern bool GetTokenInformation(System.IntPtr token, int cls, System.IntPtr info, int len, out int ret);
[System.Runtime.InteropServices.DllImport("advapi32.dll")] public static extern bool IsTokenRestricted(System.IntPtr token);
[System.Runtime.InteropServices.DllImport("advapi32.dll")] public static extern System.IntPtr GetSidSubAuthorityCount(System.IntPtr sid);
[System.Runtime.InteropServices.DllImport("advapi32.dll")] public static extern System.IntPtr GetSidSubAuthority(System.IntPtr sid, uint n);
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
# 토큰 모드(Host 권한 모드 대신 관측 가능한 값): 무결성 RID, 제한 토큰, AppContainer. TOKEN_QUERY(0x8)로만 읽고 못 읽으면 null이다.
function TokenMode($id) {
    $handle = [HostNested.Native]::OpenProcess(0x1000, $false, [uint32]$id)
    if ($handle -eq [IntPtr]::Zero) { return $null }
    $tok = [IntPtr]::Zero
    try {
        if (-not [HostNested.Native]::OpenProcessToken($handle, 0x8, [ref]$tok)) { return $null }
        $buf = [Runtime.InteropServices.Marshal]::AllocHGlobal(256)
        try {
            $n = 0
            $il = $null
            if ([HostNested.Native]::GetTokenInformation($tok, 25, $buf, 256, [ref]$n)) {
                $sid = [Runtime.InteropServices.Marshal]::ReadIntPtr($buf)
                $cnt = [Runtime.InteropServices.Marshal]::ReadByte([HostNested.Native]::GetSidSubAuthorityCount($sid))
                $il = '0x{0:X4}' -f [uint32][Runtime.InteropServices.Marshal]::ReadInt32([HostNested.Native]::GetSidSubAuthority($sid, [uint32]($cnt - 1)))
            }
            $ac = $null
            if ([HostNested.Native]::GetTokenInformation($tok, 29, $buf, 4, [ref]$n)) { $ac = [Runtime.InteropServices.Marshal]::ReadInt32($buf) -ne 0 }
            return [pscustomobject]@{ integrity = $il; restricted = [HostNested.Native]::IsTokenRestricted($tok); app_container = $ac }
        } finally { [Runtime.InteropServices.Marshal]::FreeHGlobal($buf) }
    } finally {
        if ($tok -ne [IntPtr]::Zero) { [void][HostNested.Native]::CloseHandle($tok) }
        [void][HostNested.Native]::CloseHandle($handle)
    }
}
# 실행 파일 버전만 남긴다(경로는 남기지 않는다).
function ExeVersion($path) {
    if (-not $path) { return $null }
    try { $v = (Get-Item -LiteralPath $path).VersionInfo; return "$($v.ProductVersion)".Trim() } catch { return $null }
}
$chain = @()
$id = $PID
for ($i = 0; $i -lt 6 -and $id; $i++) {
    $p = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId=$id" -Property ProcessId, ParentProcessId, Name, ExecutablePath
    if (-not $p) { break }
    $chain += [pscustomobject]@{ pid = [int]$p.ProcessId; name = $p.Name; in_job = (InJob $id); version = (ExeVersion $p.ExecutablePath); token = (TokenMode $id) }
    $id = [int]$p.ParentProcessId
}
# 이 셸이 로드한 모듈: 파일 이름(소문자, 정렬)의 개수와 SHA-256만 남긴다.
$mods = @((Get-Process -Id $PID).Modules | ForEach-Object { $_.ModuleName.ToLowerInvariant() } | Sort-Object -Unique)
$modHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($mods -join "`n"))).ToLowerInvariant()
[pscustomobject]@{ pwsh = "$($PSVersionTable.PSVersion)"; chain = $chain; modules = [pscustomobject]@{ count = $mods.Count; sha256 = $modHash } } | ConvertTo-Json -Compress -Depth 5
$cmd = @('--timeout', '60', '--', $Codemode, 'conformance', '--case', 'host-nested', '--manifest', $Manifest)
& tether @cmd
exit $LASTEXITCODE
