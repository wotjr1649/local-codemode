#Requires -Version 7
# residue-snapshot.ps1 (plan §2-16, spec §6): B-04 smoke 재관측의 읽기 전용 전후 snapshot. 실행 전 정적 검토 대상이다.
# 읽는 것: HKCU AppContainer Mappings(+Moniker)·Storage 하위 키 이름, %LOCALAPPDATA%\Packages 디렉터리 이름, 이 세션의
#   AppContainerNamedObjects 이름(NtOpenDirectoryObject DIRECTORY_QUERY), codemode* 프로세스 이름·PID,
#   and, under the state root given by -StateRoot (K12), the SDDL of the root, runs, bin, bin\codemode.exe and
#   bin\codemode-worker.exe and the names under runs. No fixed repository path is read.
#   families: the package family names installed for this user (from the full names under HKCU
#   AppModel\Repository\Packages), each with the AppContainer SID derived from the name (userenv.dll, a calculation only).
# 쓰는 것: -Out 으로 받은, 저장소 .local\ 아래의 새 .json 파일 하나뿐(덮어쓰지 않는다). stdout에는 아무것도 내지 않고,
#   오류 메시지에는 경로·SID를 넣지 않는다. 개인 경로·SID는 .local\ 의 그 파일에만 남는다.
#   The report names the state-root paths by their relative labels only, never by the absolute root.
# 하지 않는 일: 레지스트리·파일·ACL·프로세스·서비스 변경, 네트워크, -Out 밖 쓰기, 작업 디렉터리 의존.
# The form -Compare <before> <after> is the one exception to the lines above on output: it reads only the two snapshot
# files, writes no file and prints each group's number of added and removed entries to stdout, never a SID or a path.
# An installed app's entry (conformance section 3) is counted as other_app, not as added or removed.
# Exit 0: no difference; 1: a difference; 2: an error, an incomplete snapshot included.
[CmdletBinding(DefaultParameterSetName = 'Snapshot')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Snapshot', Position = 0)]
    [ValidateNotNullOrEmpty()]
    [string]$Out,
    # The state root to observe (the install root of the product: it holds runs and bin). It must exist; a relative
    # value is resolved against the repository root, never the working directory.
    [Parameter(Mandatory, ParameterSetName = 'Snapshot', Position = 1)]
    [ValidateNotNullOrEmpty()]
    [string]$StateRoot,
    [Parameter(Mandatory, ParameterSetName = 'Compare')]
    [switch]$Compare,
    # Not mandatory: a missing file must end as an error (2), not as PowerShell's own binding failure (1, "differs").
    [Parameter(ParameterSetName = 'Compare', Position = 0)]
    [string]$Before,
    [Parameter(ParameterSetName = 'Compare', Position = 1)]
    [string]$After
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# 실패하면 경로·SID 없는 고정 메시지 하나만 stderr에 내고 0이 아닌 코드로 끝낸다.
try {

    # 저장소 루트는 이 스크립트 위치(crates\codemode-cli\tests\fixtures)에서 네 단계 위다. cwd를 쓰지 않는다.
    # It only bounds -Out; no repository path is observed.
    $Root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..\..'))
    # Returns before anything of this PC is observed.
    if ($Compare) {
        $groups = 'mappings', 'storage', 'packages', 'acno', 'acl', 'runs', 'procs'
        $snapshots = foreach ($file in @($Before, $After)) {
            $s = Get-Content -LiteralPath ([IO.Path]::GetFullPath($file, $Root)) -Raw | ConvertFrom-Json
            # Complete as native_g.rs requires it; under strict mode a missing field throws by itself.
            $null = $s.at
            if (@($groups | Where-Object { $s.$_ -isnot [array] }).Count -ne 0 -or
                $s.families -isnot [array] -or
                $s.acno_last_status -cne '0x8000001A' -or $s.read_errors -isnot [long] -or $s.read_errors -ne 0) {
                throw 'incomplete snapshot'
            }
            $s
        }
        $old, $new = $snapshots
        $registered = @($old.mappings | ForEach-Object { $_.sid })
        $installed = @($new.families | ForEach-Object { $_.sid })
        # Names and SIDs are compared ordinally: -eq is linguistic and passes over ignorable characters.
        function Test-Same($One, $Other) { [string]::Equals($One, $Other, 'OrdinalIgnoreCase') }
        $appSids = [Collections.Generic.HashSet[string]]::new([string[]](@($registered) + @($installed)), [StringComparer]::OrdinalIgnoreCase)
        # Whether an entry of a snapshot is an installed app's: the name is an installed family of that snapshot, and the
        # SID that goes with it (the mapping itself, or every mapping of that moniker) is the one derived from the name.
        function Test-AppEntry($Snapshot, [string]$Group, $Entry) {
            $name = [string]($Group -eq 'mappings' ? $Entry.moniker : $Entry)
            $family = @($Snapshot.families | Where-Object { Test-Same $_.name $name })
            if ($family.Count -ne 1) { return $false }
            $keys = $Group -eq 'mappings' ? $Entry : ($Snapshot.mappings | Where-Object { Test-Same $_.moniker $name })
            foreach ($key in $keys) { if (-not (Test-Same $key.sid $family[0].sid)) { return $false } }
            return $true
        }
        $differs = $false
        foreach ($group in $groups) {
            $was = @($old.$group | ForEach-Object { ConvertTo-Json -InputObject $_ -Compress })
            $is = @($new.$group | ForEach-Object { ConvertTo-Json -InputObject $_ -Compress })
            $added = @($new.$group | Where-Object { $was -cnotcontains (ConvertTo-Json -InputObject $_ -Compress) })
            $removed = @($old.$group | Where-Object { $is -cnotcontains (ConvertTo-Json -InputObject $_ -Compress) })
            $line = "$group added=$($added.Count) removed=$($removed.Count)"
            if ($group -eq 'acno') {
                # A run's SID is new for that run, so an app registered before it, or installed, is never the product's.
                $own = @($added | Where-Object { -not $appSids.Contains([string]$_) }).Count
                $line = "acno added=$own removed=$($removed.Count) other_app=$($added.Count - $own)"
                # Conformance section 3: a removed named-object entry is Windows deferred cleanup, not residue.
                if ($own -ne 0) { $differs = $true }
            } elseif ($group -in 'mappings', 'storage', 'packages') {
                $more = @($added | Where-Object { -not (Test-AppEntry $new $group $_) }).Count
                $less = @($removed | Where-Object { -not (Test-AppEntry $old $group $_) }).Count
                $other = $added.Count - $more + $removed.Count - $less
                $line = "$group added=$more removed=$less other_app=$other"
                if ($more -ne 0 -or $less -ne 0) { $differs = $true }
            } elseif ($added.Count -ne 0 -or $removed.Count -ne 0) {
                $differs = $true
            }
            $line
        }
        exit [int]$differs
    }
    $Local = Join-Path $Root '.local'
    $Target = [IO.Path]::GetFullPath($Out, $Root)
    if (-not $Target.StartsWith($Local + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
        [IO.Path]::GetExtension($Target) -ne '.json') {
        throw 'Out must be a .json file under the repository .local directory'
    }
    if (Test-Path -LiteralPath $Target) {
        throw 'Out already exists; snapshots are never overwritten'
    }
    $State = [IO.Path]::GetFullPath($StateRoot, $Root)
    if (-not (Test-Path -LiteralPath $State -PathType Container)) {
        throw 'the StateRoot directory must already exist'
    }
    if ((Get-Item -LiteralPath $State -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'the StateRoot must not be a reparse point'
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
public static class AcSid {
  [DllImport("userenv.dll", CharSet = CharSet.Unicode)] static extern int DeriveAppContainerSidFromAppContainerName(string name, out IntPtr sid);
  [DllImport("advapi32.dll")] static extern IntPtr FreeSid(IntPtr sid);
  // A calculation from the name only: nothing is created or registered. Null when it fails.
  public static string Of(string name) {
    IntPtr p;
    if (DeriveAppContainerSidFromAppContainerName(name, out p) != 0) return null;
    try { return new System.Security.Principal.SecurityIdentifier(p).Value; } finally { FreeSid(p); }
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
    # A full name is Name_Version_Architecture_ResourceId_PublisherId; the family name is Name_PublisherId.
    $names = @{}
    $repository = 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages'
    Get-ChildItem -LiteralPath $repository -ErrorAction SilentlyContinue -ErrorVariable +readErrors |
        ForEach-Object {
            $parts = $_.PSChildName.Split('_')
            if ($parts.Count -eq 5) { $names["$($parts[0])_$($parts[4])"] = $true } else { [void]$readErrors.Add('package') }
        }
    $families = @($names.Keys | Sort-Object | ForEach-Object {
            $sid = [AcSid]::Of($_)
            if ($sid) { [pscustomobject]@{ name = $_; sid = $sid } } else { [void]$readErrors.Add('family') }
        })
    $session = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
    $acno = [ObjDir]::List("\Sessions\$session\AppContainerNamedObjects")
    $acnoStatus = '0x{0:X8}' -f [ObjDir]::LastStatus
    # Only these five paths under the state root are read; the report keeps their labels relative to it.
    $paths = @('.', 'runs', 'bin', 'bin\codemode.exe', 'bin\codemode-worker.exe')
    $acl = foreach ($p in $paths) {
        $full = Join-Path $State $p
        $sddl = $null
        if (Test-Path -LiteralPath $full) {
            $found = Get-Acl -LiteralPath $full -ErrorAction SilentlyContinue -ErrorVariable +readErrors
            if ($found) { $sddl = $found.Sddl }
        }
        [pscustomobject]@{ path = $p; sddl = $sddl }
    }
    # A state root that has no runs yet (nothing has created it) has no names; a runs directory that cannot be listed
    # counts as a read error.
    $runsDir = Join-Path $State 'runs'
    $runs = @()
    if (Test-Path -LiteralPath $runsDir -PathType Container) {
        $runs = @(Get-ChildItem -LiteralPath $runsDir -Force -ErrorAction SilentlyContinue -ErrorVariable +readErrors |
            ForEach-Object { $_.Name })
    }
    $procs = @(Get-Process -Name 'codemode*' -ErrorAction SilentlyContinue |
        ForEach-Object { [pscustomobject]@{ name = $_.ProcessName; pid = $_.Id } })

    [pscustomobject]@{
        at = (Get-Date).ToString('o')
        mappings = $mappings
        storage = $storage
        packages = $packages
        families = $families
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
    exit ($Compare ? 2 : 1)
}
