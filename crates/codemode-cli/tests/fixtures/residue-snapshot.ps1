#Requires -Version 7
# residue-snapshot.ps1 (plan §2-16, spec §6): B-04 smoke 재관측의 읽기 전용 전후 snapshot. 실행 전 정적 검토 대상이다.
# 읽는 것: HKCU AppContainer Mappings(+Moniker)·Storage 하위 키 이름, %LOCALAPPDATA%\Packages 디렉터리 이름, 이 세션의
#   AppContainerNamedObjects 이름(NtOpenDirectoryObject DIRECTORY_QUERY), 저장소 고정 경로의 SDDL, .local\runs 이름,
#   codemode* 프로세스 이름·PID.
# 쓰는 것: -Out 으로 받은, 저장소 .local\ 아래의 새 .json 파일 하나뿐(덮어쓰지 않는다). stdout에는 아무것도 내지 않고,
#   오류 메시지에는 경로·SID를 넣지 않는다. 개인 경로·SID는 .local\ 의 그 파일에만 남는다.
# 하지 않는 일: 레지스트리·파일·ACL·프로세스·서비스 변경, 네트워크, -Out 밖 쓰기, 작업 디렉터리 의존.
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateNotNullOrEmpty()]
    [string]$Out
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# 실패하면 경로·SID 없는 고정 메시지 하나만 stderr에 내고 0이 아닌 코드로 끝낸다.
try {

    # 저장소 루트는 이 스크립트 위치(crates\codemode-cli\tests\fixtures)에서 네 단계 위다. cwd를 쓰지 않는다.
    $Root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..\..'))
    $Local = Join-Path $Root '.local'
    $Target = [IO.Path]::GetFullPath($Out, $Root)
    if (-not $Target.StartsWith($Local + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
        [IO.Path]::GetExtension($Target) -ne '.json') {
        throw 'Out must be a .json file under the repository .local directory'
    }
    if (Test-Path -LiteralPath $Target) {
        throw 'Out already exists; snapshots are never overwritten'
    }
    $OutDir = [IO.Path]::GetDirectoryName($Target)
    if (-not (Test-Path -LiteralPath $OutDir -PathType Container)) {
        throw 'the Out directory must already exist'
    }
    # .local 부터 -Out 디렉터리까지 reparse point(link·junction)를 지나지 않아야 한다.
    $dir = Get-Item -LiteralPath $OutDir -Force
    while ($null -ne $dir -and $dir.FullName.TrimEnd('\').Length -ge $Local.Length) {
        if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'the Out path must not pass through a reparse point'
        }
        $dir = $dir.Parent
    }

    Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class ObjDir {
  [StructLayout(LayoutKind.Sequential)] struct US { public ushort Length; public ushort Max; public IntPtr Buf; }
  [StructLayout(LayoutKind.Sequential)] struct OA { public int Length; public IntPtr Root; public IntPtr Name; public uint Attr; public IntPtr Sd; public IntPtr Qos; }
  [DllImport("ntdll.dll")] static extern int NtOpenDirectoryObject(out IntPtr h, uint access, ref OA oa);
  [DllImport("ntdll.dll")] static extern int NtQueryDirectoryObject(IntPtr h, IntPtr buf, int len, [MarshalAs(UnmanagedType.U1)] bool single, [MarshalAs(UnmanagedType.U1)] bool restart, ref uint ctx, out uint ret);
  [DllImport("ntdll.dll")] static extern int NtClose(IntPtr h);
  public static int LastStatus;
  // DIRECTORY_QUERY(0x1)로만 열어 이름을 하나씩 읽는다. 아무것도 만들거나 바꾸지 않는다.
  public static List<string> List(string path) {
    var names = new List<string>();
    US us = new US(); us.Buf = Marshal.StringToHGlobalUni(path); us.Length = (ushort)(path.Length * 2); us.Max = us.Length;
    IntPtr pus = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(US))); Marshal.StructureToPtr(us, pus, false);
    OA oa = new OA(); oa.Length = Marshal.SizeOf(typeof(OA)); oa.Name = pus; oa.Attr = 0x40;
    IntPtr h; IntPtr buf = Marshal.AllocHGlobal(4096);
    try {
      LastStatus = NtOpenDirectoryObject(out h, 0x1, ref oa);
      if (LastStatus != 0) return null;
      try {
        uint ctx = 0, ret; bool first = true;
        while (true) {
          int st = NtQueryDirectoryObject(h, buf, 4096, true, first, ref ctx, out ret); first = false;
          if (st != 0) { LastStatus = st; break; }
          US n = (US)Marshal.PtrToStructure(buf, typeof(US));
          names.Add(Marshal.PtrToStringUni(n.Buf, n.Length / 2));
        }
      } finally { NtClose(h); }
    } finally { Marshal.FreeHGlobal(buf); Marshal.FreeHGlobal(pus); Marshal.FreeHGlobal(us.Buf); }
    return names;
  }
}
'@

    # 읽기 실패는 숨기지 않고 수만 기록한다(빈 목록이 "잔존 없음"으로 읽히지 않게). 오류 내용은 출력하지 않는다.
    $readErrors = [System.Collections.ArrayList]::new()
    $base = 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer'
    $mappings = @(Get-ChildItem -LiteralPath "$base\Mappings" -ErrorAction SilentlyContinue -ErrorVariable +readErrors |
        ForEach-Object {
            $props = Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue -ErrorVariable +readErrors
            $moniker = if ($props -and $props.PSObject.Properties['Moniker']) { $props.Moniker } else { $null }
            [pscustomobject]@{ sid = $_.PSChildName; moniker = $moniker }
        })
    $storage = @(Get-ChildItem -LiteralPath "$base\Storage" -ErrorAction SilentlyContinue -ErrorVariable +readErrors |
        ForEach-Object { $_.PSChildName })
    $packages = @(Get-ChildItem -LiteralPath (Join-Path $env:LOCALAPPDATA 'Packages') -Directory -Force -ErrorAction SilentlyContinue -ErrorVariable +readErrors |
        ForEach-Object { $_.Name })
    $session = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
    $acno = [ObjDir]::List("\Sessions\$session\AppContainerNamedObjects")
    $acnoStatus = '0x{0:X8}' -f [ObjDir]::LastStatus
    # 고정 경로만 본다. 보고서에는 저장소 상대 이름만 남긴다.
    $paths = @(
        '.', '.local', '.local\runs', 'target\x86_64-pc-windows-msvc\release',
        'target\x86_64-pc-windows-msvc\release\codemode.exe',
        'target\x86_64-pc-windows-msvc\release\codemode-worker.exe'
    )
    $acl = foreach ($p in $paths) {
        $full = Join-Path $Root $p
        $sddl = $null
        if (Test-Path -LiteralPath $full) {
            $found = Get-Acl -LiteralPath $full -ErrorAction SilentlyContinue -ErrorVariable +readErrors
            if ($found) { $sddl = $found.Sddl }
        }
        [pscustomobject]@{ path = $p; sddl = $sddl }
    }
    $runs = @(Get-ChildItem -LiteralPath (Join-Path $Root '.local\runs') -Force -ErrorAction SilentlyContinue -ErrorVariable +readErrors |
        ForEach-Object { $_.Name })
    $procs = @(Get-Process -Name 'codemode*' -ErrorAction SilentlyContinue |
        ForEach-Object { [pscustomobject]@{ name = $_.ProcessName; pid = $_.Id } })

    [pscustomobject]@{
        at = (Get-Date).ToString('o')
        mappings = $mappings
        storage = $storage
        packages = $packages
        acno = $acno
        acno_last_status = $acnoStatus
        acl = @($acl)
        runs = $runs
        procs = $procs
        read_errors = $readErrors.Count
    } | ConvertTo-Json -Depth 5 | Out-File -LiteralPath $Target -NoClobber -Encoding utf8NoBOM
}
catch {
    [Console]::Error.WriteLine('residue-snapshot failed')
    exit 1
}
