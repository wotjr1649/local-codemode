# Tests for plugins/local-codemode/hooks/ensure.ps1 (change install-layout, spec S2 and S9). Plain assertions, one printed
# line per row, a nonzero exit when any row fails. Run under both shells:
#   pwsh -NoProfile -File scripts/ensure.tests.ps1
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/ensure.tests.ps1
# Every row uses its own LOCALAPPDATA directory under the ignored .local\ensure-tests\<random> and never the real one.
# Decision rows dot-source the hook and replace its edges (the HTTP hop, stderr and, where noted, the installer run); the
# end-to-end rows run the real hook logic in child processes against the fixed stand-in installer, the install_fixture
# example of codemode-cli (built by "cargo test --locked --workspace"; set CODEMODE_INSTALL_FIXTURE to use another path).
# Nothing here uses the network, the real install or the real state.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$tRepo = [IO.Path]::GetFullPath([IO.Path]::Combine($PSScriptRoot, '..'))
$tEnsureScript = [IO.Path]::Combine($tRepo, 'plugins', 'local-codemode', 'hooks', 'ensure.ps1')
. $tEnsureScript
# The real definition, kept before the stand-ins below replace it.
$script:RealEnsureInstaller = (Get-Item -LiteralPath 'function:Invoke-EnsureInstaller').ScriptBlock
$script:RealEnsureMaxFileBytes = $script:EnsMaxFileBytes

$tFixture = $env:CODEMODE_INSTALL_FIXTURE
if ([string]::IsNullOrEmpty($tFixture)) { $tFixture = [IO.Path]::Combine($tRepo, 'target', 'debug', 'examples', 'install_fixture.exe') }
if (-not [IO.File]::Exists($tFixture)) {
    Write-Host 'the install_fixture example is not built: run cargo test --locked --workspace (or cargo build --example install_fixture -p codemode-cli) first'
    exit 1
}
$tVer = '0.3.0'
$tBase = [IO.Path]::Combine($tRepo, '.local', 'ensure-tests', [Guid]::NewGuid().ToString('N').Substring(0, 8))
[void][IO.Directory]::CreateDirectory($tBase)

$script:tRows = 0
$script:tFailed = 0
$script:tCaseN = 0
$script:Fx = $null
$script:tLinks = @()

# ---- Assertions and the row runner -----------------------------------------------------------------------------------

function Assert-True($Cond, [string]$Msg) { if (-not $Cond) { throw ('assertion failed: ' + $Msg) } }
function Assert-Eq($Actual, $Expected, [string]$Msg) {
    if (-not (([string]$Actual) -ceq ([string]$Expected))) { throw ('expected [' + $Expected + '] but got [' + $Actual + '] ' + $Msg) }
}
function Row([string]$RowLabel, [scriptblock]$RowBody) {
    $script:tRows++
    try {
        [void](& $RowBody)
        Write-Host ('ok   ' + $RowLabel)
    } catch {
        $script:tFailed++
        Write-Host ('FAIL ' + $RowLabel + ' :: ' + $_.Exception.Message)
    }
}

# ---- File helpers ----------------------------------------------------------------------------------------------------

function Member([string]$Root, [string]$Name) { return [IO.Path]::Combine($Root, $Name) }
function Test-Entry([string]$Path) { return ([IO.File]::Exists($Path) -or [IO.Directory]::Exists($Path)) }
function Get-HostExe {
    $exe = Member $PSHOME 'powershell.exe'
    if ($PSVersionTable.PSEdition -eq 'Core') { $exe = Member $PSHOME 'pwsh.exe' }
    return $exe
}
function Read-Text([string]$Path) { return [IO.File]::ReadAllText($Path) }

# Every entry under the directory as relative path, kind and (files) hash; the install lock file counts as present only. An
# empty staging directory is not an entry (the hook may leave the directory it creates for its own staging directories), so
# an absent directory and an empty one read the same.
function Get-Tree([string]$Dir) {
    if (-not [IO.Directory]::Exists($Dir)) { return '' }
    $list = New-Object System.Collections.ArrayList
    $stack = New-Object System.Collections.Stack
    $stack.Push($Dir)
    while ($stack.Count -gt 0) {
        $d = [string]$stack.Pop()
        foreach ($e in [IO.Directory]::GetFileSystemEntries($d)) {
            $rel = $e.Substring($Dir.Length)
            if ([IO.Directory]::Exists($e)) { [void]$list.Add($rel + '|D'); $stack.Push($e) }
            elseif ([IO.Path]::GetFileName($e) -ieq 'install.lock') { [void]$list.Add($rel + '|F|lock') }
            else { [void]$list.Add($rel + '|F|' + (Get-EnsureSha256 $e)) }
        }
    }
    $arr = [string[]]$list.ToArray()
    $keep = @()
    foreach ($line in $arr) {
        if (($line -ceq '\staging|D') -and (@($arr | Where-Object { $_.StartsWith('\staging\') }).Count -eq 0)) { continue }
        $keep += $line
    }
    $keep = [string[]]$keep
    [Array]::Sort($keep, [StringComparer]::Ordinal)
    return ($keep -join [string][char]10)
}
function Get-HookDirs($c) {
    $s = Member $c.Root 'staging'
    if (-not [IO.Directory]::Exists($s)) { return @() }
    return @([IO.Directory]::GetDirectories($s) | Where-Object { [IO.Path]::GetFileName($_) -like 'hook-*' })
}
function Assert-Quiet($c, [string]$Msg) {
    Assert-Eq @($script:Fx.Err).Count 0 ($Msg + ': nothing on stderr')
}
# What every refused or stopped run leaves out: no version install, no pointer, no hook-written lock.
function Assert-NothingInstalled($c, [string]$Msg) {
    foreach ($n in @('bin', 'install.lock')) { Assert-True (-not (Test-Entry (Member $c.Root $n))) ($Msg + ': ' + $n + ' should be absent') }
}
function New-Junction([string]$Link, [string]$Target) {
    [void](New-Item -ItemType Junction -Path $Link -Target $Target)
    $script:tLinks += $Link
}
function Remove-TestTree([string]$Path) {
    # Links first, so no removal follows one into a target outside the tree.
    foreach ($l in $script:tLinks) { if ([IO.Directory]::Exists($l)) { try { [IO.Directory]::Delete($l, $false) } catch { } } }
    if (Test-Entry $Path) { Remove-Item -LiteralPath $Path -Recurse -Force }
}

# ---- Fixtures --------------------------------------------------------------------------------------------------------

function Reset-Fx {
    $script:Fx = @{
        Err = @(); Urls = @(); UrlMap = @{}; RedirectMap = @{}
        InstallerCalls = @(); InstallerExit = 0; InstallerThrow = $false; RealInstaller = $false; InstallerGuard = $null
    }
}
Reset-Fx

function New-Case {
    $script:tCaseN++
    Reset-Fx
    $dir = Member $tBase ('c' + $script:tCaseN)
    $c = @{
        Dir = $dir
        Local = $dir
        Root = Member $dir 'local-codemode'
        Assets = Member $dir 'assets'
        Outside = Member $dir 'outside'
        Plugin = Member $dir 'plugin'
    }
    $c['Json'] = Member $c.Plugin 'release.json'
    foreach ($k in @('Assets', 'Outside', 'Plugin')) { [void][IO.Directory]::CreateDirectory($c[$k]) }
    [IO.File]::WriteAllText((Member $c.Outside 'sentinel.txt'), 'keep me')
    return $c
}

function Get-AssetUrl([string]$Ver, [string]$Name) {
    return ('https://github.com/wotjr1649/local-codemode/releases/download/v' + $Ver + '/' + $Name)
}

# The three executables: codemode.exe is the fixed stand-in installer, the other two are placeholders.
function New-Assets($c) {
    [IO.File]::Copy($tFixture, (Member $c.Assets 'codemode.exe'), $true)
    [IO.File]::WriteAllText((Member $c.Assets 'codemode-gateway.exe'), 'placeholder gateway')
    [IO.File]::WriteAllText((Member $c.Assets 'codemode-worker.exe'), 'placeholder worker')
    $h = @{}
    foreach ($n in $script:EnsPayloads) { $h[$n] = Get-EnsureSha256 (Member $c.Assets $n) }
    $c['H'] = $h
}
function Get-ReleaseDoc($c, [string]$Kind) {
    $assets = [ordered]@{}
    foreach ($n in $script:EnsPayloads) {
        $e = [ordered]@{}
        if ($Kind -eq 'url') { $e['url'] = (Get-AssetUrl $tVer $n) } else { $e['path'] = (Member $c.Assets $n) }
        $e['sha256'] = $c.H[$n]
        $assets[$n] = $e
    }
    return [ordered]@{ version = $tVer; assets = $assets }
}
function New-ReleaseCase([string]$Kind) {
    $c = New-Case
    New-Assets $c
    [IO.File]::WriteAllText($c.Json, ((Get-ReleaseDoc $c $Kind) | ConvertTo-Json -Depth 6))
    if ($Kind -eq 'url') { $script:Fx.UrlMap[(Get-AssetUrl $tVer 'codemode.exe')] = (Member $c.Assets 'codemode.exe') }
    return $c
}
function Set-Installed($c, [string]$Ver) {
    $bin = Member $c.Root 'bin'
    [void][IO.Directory]::CreateDirectory((Member $bin $Ver))
    foreach ($n in $script:EnsPayloads) { [IO.File]::WriteAllText((Member (Member $bin $Ver) $n), 'placeholder') }
    [IO.File]::WriteAllBytes((Member $bin 'current'), [Text.Encoding]::ASCII.GetBytes($Ver))
}

# ---- Stand-ins for the replaceable edges of the hook ----------------------------------------------------------------

function Write-EnsureErr([string]$Text) { $script:Fx.Err += $Text }
# One hop: a RedirectMap entry answers 302 with that Location (no stream), a UrlMap entry answers 200 with the file, anything
# else 404. Every requested URL is recorded.
function Invoke-EnsureHttpHop([string]$Url) {
    $f = $script:Fx
    $f.Urls += $Url
    if ($f.RedirectMap.ContainsKey($Url)) { return @{ Code = 302; Location = $f.RedirectMap[$Url]; Stream = $null } }
    if ($f.UrlMap.ContainsKey($Url)) { return @{ Code = 200; Location = $null; Stream = [IO.File]::OpenRead($f.UrlMap[$Url]) } }
    return @{ Code = 404; Location = $null; Stream = $null }
}
# The installer run: recorded, with the staged file's hash at the time of the call, unless a row asks for the real runner.
function Invoke-EnsureInstaller([string]$ExePath, [string]$ReleaseJsonPath) {
    $f = $script:Fx
    if ($f.RealInstaller) { return (& $script:RealEnsureInstaller $ExePath $ReleaseJsonPath) }
    $f.InstallerCalls += @{ Exe = $ExePath; Json = $ReleaseJsonPath; Hash = (Get-EnsureSha256 $ExePath); Dir = [IO.Path]::GetDirectoryName($ExePath) }
    if ($f.InstallerThrow) { throw 'installer failed' }
    # An installer whose child was not confirmed gone leaves the guard in the root it holds.
    if ($null -ne $f.InstallerGuard) { [IO.File]::WriteAllText((Member $f.InstallerGuard 'child-not-reaped'), 'left') }
    return $f.InstallerExit
}
function Run-Ensure($c) {
    $r = @(Invoke-Ensure -Root $c.Root -ReleaseJsonPath $c.Json)
    return [string]$r[$r.Count - 1]
}

# ==== Decision rows (edges replaced) =====================================================================================

Row 'fresh: the hook stages codemode.exe under staging\hook-<random>, passes the plugin release.json, installs and removes its staging' {
    $c = New-ReleaseCase 'path'
    Assert-True (-not (Test-Entry $c.Root)) 'root starts absent'
    Assert-Eq (Run-Ensure $c) 'installed' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.InstallerCalls).Count 1 'installer ran once'
    $call = $f.InstallerCalls[0]
    Assert-Eq $call.Json $c.Json 'release.json of the plugin'
    Assert-Eq $call.Hash $c.H['codemode.exe'] 'the staged file passed its hash check'
    Assert-Eq ([IO.Path]::GetFileName($call.Exe)) 'codemode.exe' 'file name'
    Assert-Eq ([IO.Path]::GetDirectoryName($call.Dir)) (Member $c.Root 'staging') 'inside LA\staging'
    Assert-True ([IO.Path]::GetFileName($call.Dir) -cmatch '^hook-[0-9a-f]{32}$') 'a random hook-<id> directory'
    Assert-Quiet $c 'fresh'
    Assert-Eq @(Get-HookDirs $c).Count 0 'the staging directory was removed after the child'
    Assert-NothingInstalled $c 'the stub installer wrote nothing'
}

Row 'current: bin\current equal to the version with the three files stops quietly before anything else' {
    $c = New-ReleaseCase 'path'
    Set-Installed $c $tVer
    $before = Get-Tree $c.Root
    Assert-Eq (Run-Ensure $c) 'current' 'outcome'
    Assert-Eq @($script:Fx.InstallerCalls).Count 0 'nothing ran'
    Assert-Quiet $c 'current'
    Assert-Eq (Get-Tree $c.Root) $before 'no state change'
    # A guard does not matter when the version is already installed.
    [IO.File]::WriteAllText((Member $c.Root 'child-not-reaped'), 'x')
    Assert-Eq (Run-Ensure $c) 'current' 'current wins over the guard'
    Assert-Quiet $c 'current with a guard'
}

Row 'not current: another pointer value, a missing file, an unreadable pointer form or a version directory without the files each run the installer' {
    $variants = [ordered]@{
        'another version' = { param($c) Set-Installed $c '0.2.0' }
        'a missing executable' = { param($c) Set-Installed $c $tVer; [IO.File]::Delete((Member (Member (Member $c.Root 'bin') $tVer) 'codemode-worker.exe')) }
        'a pointer with a line end' = { param($c) Set-Installed $c $tVer; [IO.File]::WriteAllBytes((Member (Member $c.Root 'bin') 'current'), [Text.Encoding]::ASCII.GetBytes($tVer + [string][char]10)) }
        'no pointer' = { param($c) Set-Installed $c $tVer; [IO.File]::Delete((Member (Member $c.Root 'bin') 'current')) }
        'an oversized pointer' = { param($c) Set-Installed $c $tVer; [IO.File]::WriteAllBytes((Member (Member $c.Root 'bin') 'current'), (New-Object byte[] 4096)) }
        'a directory in place of an executable' = { param($c) Set-Installed $c $tVer; $p = Member (Member (Member $c.Root 'bin') $tVer) 'codemode.exe'; [IO.File]::Delete($p); [void][IO.Directory]::CreateDirectory($p) }
    }
    foreach ($label in $variants.Keys) {
        $c = New-ReleaseCase 'path'
        & $variants[$label] $c
        Assert-Eq (Run-Ensure $c) 'installed' ('outcome with ' + $label)
        Assert-Eq @($script:Fx.InstallerCalls).Count 1 ('installer ran with ' + $label)
    }
}

Row 'guard: an existing child-not-reaped stops with the fixed line before any state change; deleted by hand, the hook runs again' {
    $c = New-ReleaseCase 'path'
    [void][IO.Directory]::CreateDirectory($c.Root)
    [IO.File]::WriteAllText((Member $c.Root 'child-not-reaped'), 'x')
    $before = Get-Tree $c.Root
    Assert-Eq (Run-Ensure $c) 'marker' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.Err).Count 1 'one stderr line'
    Assert-Eq $f.Err[0] $script:EnsProblemLine 'the fixed line'
    Assert-Eq @($f.InstallerCalls).Count 0 'no installer ran'
    Assert-Eq @($f.Urls).Count 0 'no request'
    Assert-Eq (Get-Tree $c.Root) $before 'no state change: no staging, no pointer, the guard kept'
    [IO.File]::Delete((Member $c.Root 'child-not-reaped'))
    $f.Err = @()
    Assert-Eq (Run-Ensure $c) 'installed' 'after the manual deletion the hook proceeds'
}

$tBadReleases = [ordered]@{
    'absent release.json' = $null
    'not JSON' = 'nope'
    'empty object' = '{}'
    'version without three parts' = '{"version":"0.3","assets":{}}'
    'only a codemode.exe entry' = '{"version":"0.3.0","assets":{"codemode.exe":{"url":"x","sha256":"x"}}}'
    'uppercase hash' = '{"version":"0.3.0","assets":{"codemode.exe":{"path":"x","sha256":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}}}'
    'a url that is not the exact asset URL' = '{"version":"0.3.0","assets":{"codemode.exe":{"url":"https://example.invalid/codemode.exe","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}}}'
}
foreach ($label in $tBadReleases.Keys) {
    Row ('release: malformed release.json (' + $label + ') stops quietly and runs nothing') {
        $c = New-ReleaseCase 'path'
        if ($null -eq $tBadReleases[$label]) { [IO.File]::Delete($c.Json) } else { [IO.File]::WriteAllText($c.Json, $tBadReleases[$label]) }
        Assert-Eq (Run-Ensure $c) 'no-release' 'outcome'
        Assert-Quiet $c 'malformed'
        Assert-Eq @($script:Fx.InstallerCalls).Count 0 'nothing ran'
        Assert-True (-not (Test-Entry $c.Root)) 'root not created'
    }
}

# Full-schema rows: each mutation leaves the codemode.exe entry valid where the label says so; the hook must end quietly with
# the root NOT created, no GET and no installer call.
$tSchemaRows = [ordered]@{
    'only codemode.exe valid, the other executables missing' = @('path', { param($d) $a = [ordered]@{}; $a['codemode.exe'] = $d['assets']['codemode.exe']; $d['assets'] = $a })
    'only codemode.exe valid, the others malformed (uppercase and non-string hashes)' = @('path', { param($d)
        $d['assets']['codemode-gateway.exe']['sha256'] = ('A' * 64)
        $d['assets']['codemode-worker.exe']['sha256'] = 5 })
    'only codemode.exe valid, the others without a sha256' = @('path', { param($d) foreach ($n in @('codemode-gateway.exe', 'codemode-worker.exe')) { $d['assets'][$n].Remove('sha256') } })
    'an extra member at the top level' = @('path', { param($d) $d['extra'] = 1 })
    'an extra member in a non-codemode.exe asset entry' = @('path', { param($d) $d['assets']['codemode-worker.exe']['more'] = 1 })
    'an extra member in the codemode.exe asset entry' = @('path', { param($d) $d['assets']['codemode.exe']['more'] = 1 })
    'an install.ps1 entry (the v0.2.0 shape)' = @('path', { param($d, $c) $d['assets']['install.ps1'] = [ordered]@{ path = (Member $c.Assets 'codemode.exe'); sha256 = $c.H['codemode.exe'] } })
    'a url and a path in one entry' = @('path', { param($d) $d['assets']['codemode.exe']['url'] = (Get-AssetUrl $tVer 'codemode.exe') })
    'mixed url and path entries' = @('path', { param($d, $c) $d['assets']['codemode-worker.exe'] = [ordered]@{ url = (Get-AssetUrl $tVer 'codemode-worker.exe'); sha256 = $c.H['codemode-worker.exe'] } })
    'a url of another payload for another version' = @('url', { param($d) $d['assets']['codemode-worker.exe']['url'] = (Get-AssetUrl '0.2.0' 'codemode-worker.exe') })
    'a url of another payload that is not the exact asset URL' = @('url', { param($d) $d['assets']['codemode-gateway.exe']['url'] = 'https://example.invalid/codemode-gateway.exe' })
    'a relative path in another payload entry' = @('path', { param($d) $d['assets']['codemode-gateway.exe']['path'] = 'relative.exe' })
    'a non-string version' = @('path', { param($d) $d['version'] = 1 })
}
foreach ($label in $tSchemaRows.Keys) {
    Row ('release: release.json with ' + $label + ' stops quietly: root not created, no GET, no installer') {
        $spec = $tSchemaRows[$label]
        $c = New-ReleaseCase $spec[0]
        $doc = Get-ReleaseDoc $c $spec[0]
        & $spec[1] $doc $c
        [IO.File]::WriteAllText($c.Json, ($doc | ConvertTo-Json -Depth 6))
        Assert-Eq (Run-Ensure $c) 'no-release' 'outcome'
        Assert-Quiet $c 'schema'
        Assert-Eq @($script:Fx.Urls).Count 0 '0 GET calls'
        Assert-Eq @($script:Fx.InstallerCalls).Count 0 '0 installer calls'
        Assert-True (-not (Test-Entry $c.Root)) 'root not created'
    }
}

Row 'release: a complete valid release.json of either form is accepted and yields the codemode.exe entry' {
    foreach ($kind in @('path', 'url')) {
        $c = New-ReleaseCase $kind
        $r = Read-EnsureRelease $c.Json
        Assert-True ($null -ne $r) ($kind + ' accepted')
        Assert-Eq $r.Version $tVer 'version'
        Assert-Eq $r.Kind $kind 'kind'
        Assert-Eq $r.Sha256 $c.H['codemode.exe'] 'the codemode.exe hash'
    }
    # The file shipped with the plugin is a valid release.json of the same schema.
    $real = Read-EnsureRelease ([IO.Path]::Combine($tRepo, 'plugins', 'local-codemode', 'release.json'))
    Assert-True ($null -ne $real) 'the shipped release.json is accepted'
    Assert-Eq $real.Kind 'url' 'the shipped file uses the url form'
}

Row 'url form: exactly the production request for the codemode.exe asset, then the installer; the first URL rule' {
    $c = New-ReleaseCase 'url'
    Assert-Eq (Run-Ensure $c) 'installed' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.Urls).Count 1 'one request'
    Assert-Eq $f.Urls[0] (Get-AssetUrl $tVer 'codemode.exe') 'the codemode.exe URL of the release'
    Assert-Eq $f.InstallerCalls[0].Hash $c.H['codemode.exe'] 'the downloaded file matched its hash'
    $ok = @((Get-AssetUrl '0.3.0' 'codemode.exe'), (Get-AssetUrl '10.20.30' 'codemode.exe'))
    foreach ($u in $ok) { Assert-True (Test-EnsureFirstUrl $u) ('accepted ' + $u) }
    $bad = @((Get-AssetUrl '0.3.0' 'install.ps1'), (Get-AssetUrl '0.3.0' 'codemode-worker.exe'), (Get-AssetUrl '0.3' 'codemode.exe'), 'http://github.com/wotjr1649/local-codemode/releases/download/v0.3.0/codemode.exe',
        'https://github.com/other/local-codemode/releases/download/v0.3.0/codemode.exe', ((Get-AssetUrl '0.3.0' 'codemode.exe') + '?x=1'), ((Get-AssetUrl '0.3.0' 'codemode.exe') + '/'), '')
    foreach ($u in $bad) {
        Assert-True (-not (Test-EnsureFirstUrl $u)) ('refused [' + $u + ']')
        $script:Fx.Urls = @()
        $threw = $false
        try { [void](Invoke-EnsureHttpGet $u) } catch { $threw = $true }
        Assert-True $threw ('the GET refused [' + $u + ']')
        Assert-Eq @($script:Fx.Urls).Count 0 ('no request for [' + $u + ']')
    }
}

Row 'redirect: a followed redirect to an allowed asset host installs; refused hops make no further request and change nothing' {
    $c = New-ReleaseCase 'url'
    $f = $script:Fx
    $url = Get-AssetUrl $tVer 'codemode.exe'
    $file = $f.UrlMap[$url]
    $mid = 'https://release-assets.githubusercontent.com/m/codemode.exe'
    $end = 'https://objects.githubusercontent.com/e/codemode.exe'
    $f.RedirectMap[$url] = $mid
    $f.RedirectMap[$mid] = $end
    $f.UrlMap[$end] = $file
    Assert-Eq (Run-Ensure $c) 'installed' 'outcome'
    Assert-Eq @($f.Urls).Count 3 'one GET per hop'
    Assert-Eq $f.InstallerCalls[0].Hash $c.H['codemode.exe'] 'the file matched its hash'
    foreach ($bad in @('https://evil.example/codemode.exe', 'http://objects.githubusercontent.com/x', '/relative/codemode.exe', '', 'https://', 'https://user@objects.githubusercontent.com/x', 'https://objects.githubusercontent.com:8443/x')) {
        $c = New-ReleaseCase 'url'
        $f = $script:Fx
        $url = Get-AssetUrl $tVer 'codemode.exe'
        $f.RedirectMap[$url] = $bad
        if ($bad.Length -gt 0) { $f.UrlMap[$bad] = $f.UrlMap[$url] }
        $before = Get-Tree $c.Root
        Assert-Eq (Run-Ensure $c) 'problem' ('outcome for [' + $bad + ']')
        Assert-Eq @($f.Urls).Count 1 ('no further request for [' + $bad + ']')
        Assert-Eq @($f.InstallerCalls).Count 0 'nothing ran'
        Assert-Eq @($f.Err).Count 1 'one fixed line'
        Assert-Eq $f.Err[0] $script:EnsProblemLine 'the fixed line'
        Assert-Eq @(Get-HookDirs $c).Count 0 'the staging directory was removed'
        Assert-Eq (Get-Tree $c.Root) $before 'nothing changed'
    }
    $c = New-ReleaseCase 'url'
    $f = $script:Fx
    $url = Get-AssetUrl $tVer 'codemode.exe'
    $hops = @(1..6 | ForEach-Object { 'https://objects.githubusercontent.com/hop' + $_ })
    $f.RedirectMap[$url] = $hops[0]
    for ($i = 0; $i -lt 5; $i++) { $f.RedirectMap[$hops[$i]] = $hops[$i + 1] }
    $f.UrlMap[$hops[5]] = $f.UrlMap[$url]
    Assert-Eq (Run-Ensure $c) 'problem' 'the sixth redirect'
    Assert-Eq @($f.Urls).Count 6 'six requests and no seventh'
    Assert-True (-not (@($f.Urls) -contains $hops[5])) 'the sixth target was never requested'
    Assert-Eq @($f.InstallerCalls).Count 0 'nothing ran'
    Assert-Eq @(Get-HookDirs $c).Count 0 'the staging directory was removed'
}

Row 'refusals: a hash mismatch (url and path forms) runs nothing, changes nothing and keeps one fixed line' {
    foreach ($kind in @('url', 'path')) {
        $c = New-ReleaseCase $kind
        $bad = Member $c.Dir 'bad.exe'
        [IO.File]::WriteAllText($bad, 'not the installer')
        if ($kind -eq 'url') { $script:Fx.UrlMap[(Get-AssetUrl $tVer 'codemode.exe')] = $bad } else { [IO.File]::Copy($bad, (Member $c.Assets 'codemode.exe'), $true) }
        $before = Get-Tree $c.Root
        Assert-Eq (Run-Ensure $c) 'problem' ($kind + ' outcome')
        $f = $script:Fx
        Assert-Eq @($f.InstallerCalls).Count 0 'nothing ran'
        Assert-Eq @($f.Err).Count 1 'one stderr line'
        Assert-Eq $f.Err[0] $script:EnsProblemLine 'the fixed line'
        Assert-Eq @(Get-HookDirs $c).Count 0 'the staging directory was removed'
        Assert-Eq (Get-Tree $c.Root) $before 'nothing changed'
        if ($kind -eq 'path') { Assert-Eq @($f.Urls).Count 0 'the path form makes no request' }
    }
}

Row 'refusals: a file over the size cap (url and path forms) runs nothing and changes nothing; exactly at the cap it passes' {
    $size = ([IO.FileInfo]$tFixture).Length
    try {
        foreach ($kind in @('url', 'path')) {
            $script:EnsMaxFileBytes = $size - 1
            $c = New-ReleaseCase $kind
            $before = Get-Tree $c.Root
            Assert-Eq (Run-Ensure $c) 'problem' ($kind + ' one byte over the cap')
            $f = $script:Fx
            Assert-Eq @($f.InstallerCalls).Count 0 'nothing ran'
            Assert-Eq @($f.Err).Count 1 'one fixed line'
            Assert-Eq @(Get-HookDirs $c).Count 0 'the staging directory was removed'
            Assert-Eq (Get-Tree $c.Root) $before 'nothing changed'
            $script:EnsMaxFileBytes = $size
            $f.Err = @()
            Assert-Eq (Run-Ensure $c) 'installed' ($kind + ' exactly at the cap')
        }
    } finally {
        $script:EnsMaxFileBytes = $script:RealEnsureMaxFileBytes
    }
}

Row 'refusals: a junction as the root or as staging is refused with the one fixed line and its target is untouched' {
    $c = New-ReleaseCase 'path'
    New-Junction $c.Root $c.Outside
    $before = Get-Tree $c.Outside
    Assert-Eq (Run-Ensure $c) 'problem' 'root junction'
    Assert-Eq (Get-Tree $c.Outside) $before 'target untouched'
    Assert-Eq @($script:Fx.Err).Count 1 'one line'
    Assert-Eq @($script:Fx.InstallerCalls).Count 0 'nothing ran'
    $c = New-ReleaseCase 'path'
    [void][IO.Directory]::CreateDirectory($c.Root)
    New-Junction (Member $c.Root 'staging') $c.Outside
    $before = Get-Tree $c.Outside
    Assert-Eq (Run-Ensure $c) 'problem' 'staging junction'
    Assert-Eq (Get-Tree $c.Outside) $before 'target untouched'
    Assert-Eq @($script:Fx.Err).Count 1 'one line'
    Assert-Eq @($script:Fx.InstallerCalls).Count 0 'nothing ran'
}

Row 'installer result: exit 4 is a quiet busy stop that keeps its staging (S2); other failures and a throwing runner give the one fixed line and remove it' {
    $c = New-ReleaseCase 'path'
    $script:Fx.InstallerExit = 4
    Assert-Eq (Run-Ensure $c) 'busy' 'exit 4'
    Assert-Quiet $c 'busy'
    $dirs = @(Get-HookDirs $c)
    Assert-Eq $dirs.Count 1 'busy: the staging directory is kept'
    Assert-True (Test-Entry (Member $dirs[0] 'codemode.exe')) 'busy: with its codemode.exe'
    Assert-True (-not (Test-Entry (Member $c.Root 'child-not-reaped'))) 'busy: no guard written'
    # Busy while another live installer's guard exists: still quiet, staging kept, that guard untouched.
    $c = New-ReleaseCase 'path'
    $script:Fx.InstallerExit = 4
    $script:Fx.InstallerGuard = $c.Root
    Assert-Eq (Run-Ensure $c) 'busy' 'exit 4 with a live guard'
    Assert-Quiet $c 'busy with a live guard'
    Assert-Eq @(Get-HookDirs $c).Count 1 'busy with a live guard: the staging directory is kept'
    Assert-Eq (Read-Text (Member $c.Root 'child-not-reaped')) 'left' 'busy with a live guard: the guard is untouched'
    foreach ($code in @(1, 2, 3, 5, -1)) {
        $c = New-ReleaseCase 'path'
        $script:Fx.InstallerExit = $code
        Assert-Eq (Run-Ensure $c) 'problem' ('exit ' + $code)
        Assert-Eq @($script:Fx.Err).Count 1 'one line'
        Assert-Eq $script:Fx.Err[0] $script:EnsProblemLine 'the fixed line'
        Assert-Eq @(Get-HookDirs $c).Count 0 'staging removed'
    }
    $c = New-ReleaseCase 'path'
    $script:Fx.InstallerThrow = $true
    Assert-Eq (Run-Ensure $c) 'problem' 'installer throws'
    Assert-Eq @($script:Fx.Err).Count 1 'one line'
    Assert-Eq @(Get-HookDirs $c).Count 0 'staging removed'
}

Row 'not reaped: an unconfirmed installer keeps the staging files, prints one fixed line and the hook never writes the guard or the lock' {
    function Invoke-EnsureNative([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        return @{ Exit = -1; Out = 'LEAK_ENSURE_OUT'; NotReaped = $true }
    }
    $c = New-ReleaseCase 'path'
    $script:Fx.RealInstaller = $true
    Assert-Eq (Run-Ensure $c) 'not-reaped' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.Err).Count 1 'one stderr line'
    Assert-Eq $f.Err[0] $script:EnsProblemLine 'the fixed line only'
    $dirs = @(Get-HookDirs $c)
    Assert-Eq $dirs.Count 1 'the staging directory was kept'
    Assert-True (Test-Entry (Member $dirs[0] 'codemode.exe')) 'the staged codemode.exe was kept'
    Assert-NothingInstalled $c 'not reaped'
    Assert-True (-not (Test-Entry (Member $c.Root 'child-not-reaped'))) 'the hook did not write the guard'
    Assert-True ($null -eq (Get-Command -Name 'Write-EnsureMarker' -ErrorAction SilentlyContinue)) 'the hook has no guard writer'
}

Row 'installer result: an installer that returns (exit 3, pipes closed) but left the guard keeps the staging files; the guard is untouched and later runs stop on it' {
    foreach ($code in @(3, 0)) {
        $c = New-ReleaseCase 'path'
        $script:Fx.InstallerExit = $code
        $script:Fx.InstallerGuard = $c.Root
        Assert-Eq (Run-Ensure $c) 'guard-left' ('exit ' + $code + ' outcome')
        Assert-Eq @($script:Fx.Err).Count 1 'one line'
        Assert-Eq $script:Fx.Err[0] $script:EnsProblemLine 'the fixed line'
        $dirs = @(Get-HookDirs $c)
        Assert-Eq $dirs.Count 1 'the staging directory is kept'
        Assert-True (Test-Entry (Member $dirs[0] 'codemode.exe')) 'with its codemode.exe'
        Assert-Eq (Read-Text (Member $c.Root 'child-not-reaped')) 'left' 'the guard is untouched'
        $calls = @($script:Fx.InstallerCalls).Count
        $script:Fx.InstallerGuard = $null
        Assert-Eq (Run-Ensure $c) 'marker' 'a later run stops on the guard'
        Assert-Eq @($script:Fx.InstallerCalls).Count $calls 'and starts no installer'
        Assert-Eq @(Get-HookDirs $c).Count 1 'and makes no staging directory'
    }
}

Row 'the hook has no deferral path, no expected-version writer, no lock and no install.ps1 step' {
    $text = Read-Text $tEnsureScript
    foreach ($word in @('install.ps1', 'expected-version', 'deferred', 'Get-CimInstance', 'install.lock')) {
        Assert-True (-not $text.Contains($word)) ('the hook text has no ' + $word)
    }
    $bytes = [IO.File]::ReadAllBytes($tEnsureScript)
    Assert-True (@($bytes | Where-Object { $_ -gt 126 }).Count -eq 0) 'ASCII only'
}

# ==== Native runners (short real child processes, bounded) ================================================================

Row 'native: Invoke-EnsureNative returns exit code and output, quotes arguments and stops a timeout' {
    foreach ($runner in @('Invoke-EnsureNative')) {
        $r = & $runner (Get-HostExe) @('-NoProfile', '-NonInteractive', '-Command', '[Console]::Out.Write("a b"); exit 7') 60
        Assert-Eq $r.Exit 7 ($runner + ' exit code')
        Assert-Eq $r.Out 'a b' ($runner + ' output with a space and quotes')
        $r = & $runner (Get-HostExe) @('-NoProfile', '-NonInteractive', '-Command', 'Start-Sleep -Seconds 60') 2
        Assert-Eq $r.Exit -1 ($runner + ' timeout')
        Assert-True ($r.NotReaped -eq $false) ($runner + ' timeout of a child without descendants is reaped')
    }
}

# Short child fixtures (a child PowerShell with a fixed script) run through the native runners: the runner must enforce the
# stdout cap, drain stderr, kill the child and keep the total time inside the one deadline. A failure is Exit -1 with an empty
# Out, never a successful empty output.
function Invoke-NativeFixture([string]$Runner, [string]$Code, [int]$TimeoutSec, [int]$Cap) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $r = & $Runner (Get-HostExe) @('-NoProfile', '-NonInteractive', '-Command', $Code) $TimeoutSec $Cap
    $sw.Stop()
    return @{ R = $r; Ms = $sw.ElapsedMilliseconds }
}
function Test-ProcessGone([string]$PidFile) {
    $id = [int]([IO.File]::ReadAllText($PidFile).Trim())
    for ($i = 0; $i -lt 30; $i++) {
        if ($null -eq (Get-Process -Id $id -ErrorAction SilentlyContinue)) { return $true }
        Start-Sleep -Milliseconds 100
    }
    return $false
}

foreach ($runner in @('Invoke-EnsureNative')) {
    Row ('native (' + $runner + '): stdout exactly at the cap passes and one byte over fails with Exit -1 and empty output') {
        $x = Invoke-NativeFixture $runner "[Console]::Out.Write('a' * 1000)" 60 1000
        Assert-Eq $x.R.Exit 0 'at the cap'
        Assert-Eq $x.R.Out.Length 1000 'all bytes kept'
        $x = Invoke-NativeFixture $runner "[Console]::Out.Write('a' * 1001)" 60 1000
        Assert-Eq $x.R.Exit -1 'one byte over the cap'
        Assert-Eq $x.R.Out '' 'an overflow is never an empty success'
    }

    Row ('native (' + $runner + '): a stdout flood fails at the cap at once, the child is killed and the time is far inside the deadline') {
        $c = New-Case
        $pf = Member $c.Dir 'flood.pid'
        $code = 'Set-Content -LiteralPath ''' + $pf + ''' -Value $PID; $b = ''x'' * 65536; while ($true) { [Console]::Out.Write($b) }'
        $x = Invoke-NativeFixture $runner $code 60 65536
        Assert-Eq $x.R.Exit -1 'failure'
        Assert-Eq $x.R.Out '' 'no partial output returned'
        Assert-True ($x.R.NotReaped -eq $false) 'the killed child was confirmed reaped'
        Assert-True ($x.Ms -lt 30000) ('the overflow ended the call long before the 60 s deadline (' + $x.Ms + ' ms)')
        Assert-True (Test-ProcessGone $pf) 'the child was killed'
    }

    Row ('native (' + $runner + '): a finite stderr flood is drained and capped without failing the call') {
        $code = '$b = ''e'' * 65536; for ($i = 0; $i -lt 64; $i++) { [Console]::Error.Write($b) }; [Console]::Out.Write(''ok''); exit 3'
        $x = Invoke-NativeFixture $runner $code 60 65536
        Assert-Eq $x.R.Exit 3 'the exit code of the child'
        Assert-Eq $x.R.Out 'ok' 'stdout intact'
        Assert-True ($x.Ms -lt 50000) ('time (' + $x.Ms + ' ms)')
    }

    Row ('native (' + $runner + '): an endless stderr flood ends at the one deadline, the child is killed and the time stays bounded') {
        $c = New-Case
        $pf = Member $c.Dir 'eflood.pid'
        $code = 'Set-Content -LiteralPath ''' + $pf + ''' -Value $PID; $b = ''e'' * 65536; while ($true) { [Console]::Error.Write($b) }'
        $x = Invoke-NativeFixture $runner $code 4 65536
        Assert-Eq $x.R.Exit -1 'failure at the deadline'
        Assert-Eq $x.R.Out '' 'empty'
        Assert-True ($x.R.NotReaped -eq $false) 'the killed child was confirmed reaped'
        Assert-True ($x.Ms -lt 4000 + 3500) ('total time within the deadline plus the reaping bound (' + $x.Ms + ' ms)')
        Assert-True (Test-ProcessGone $pf) 'the child was killed'
    }

    Row ('native (' + $runner + '): a child that exits while a grandchild keeps the pipe open fails at the one deadline and is reported NotReaped') {
        $c = New-Case
        $gp = Member $c.Dir 'grand.pid'
        $code = '$psi = New-Object System.Diagnostics.ProcessStartInfo; $psi.FileName = ''HOSTEXE''; $psi.Arguments = ''-NoProfile -NonInteractive -Command Start-Sleep -Seconds 40''; $psi.UseShellExecute = $false; $g = [System.Diagnostics.Process]::Start($psi); Set-Content -LiteralPath ''GPIDFILE'' -Value $g.Id; [Console]::Out.Write(''partial'')'
        $code = $code.Replace('HOSTEXE', (Get-HostExe)).Replace('GPIDFILE', $gp)
        try {
            $x = Invoke-NativeFixture $runner $code 5 65536
            Assert-Eq $x.R.Exit -1 'an open pipe past the child exit is a failure'
            Assert-Eq $x.R.Out '' 'never a successful partial output'
            # Checked before the cleanup below: a parent kill does not stop the grandchild, so the pipe stays open and the
            # runner must say it could not confirm the reap (it never reports a clean failure here).
            Assert-True ($x.R.NotReaped -eq $true) 'a pipe still held by a descendant is NotReaped'
            Assert-True ($null -ne (Get-Process -Id ([int]([IO.File]::ReadAllText($gp).Trim())) -ErrorAction SilentlyContinue)) 'the grandchild is indeed still alive'
            Assert-True ($x.Ms -lt 5000 + 2000 + 1500) ('total time within the deadline plus the reap bound plus slack (' + $x.Ms + ' ms)')
        } finally {
            if ([IO.File]::Exists($gp)) {
                $gid = [int]([IO.File]::ReadAllText($gp).Trim())
                Stop-Process -Id $gid -Force -ErrorAction SilentlyContinue
            }
        }
    }

    Row ('native (' + $runner + '): an OVERFLOWED completed read with a descendant still holding the pipe is NotReaped (not a clean failure)') {
        $c = New-Case
        $gp = Member $c.Dir 'ovf.pid'
        $code = '$psi = New-Object System.Diagnostics.ProcessStartInfo; $psi.FileName = ''HOSTEXE''; $psi.Arguments = ''-NoProfile -NonInteractive -Command Start-Sleep -Seconds 40''; $psi.UseShellExecute = $false; $g = [System.Diagnostics.Process]::Start($psi); Set-Content -LiteralPath ''GPIDFILE'' -Value $g.Id; [Console]::Out.Write((''x'' * 5000))'
        $code = $code.Replace('HOSTEXE', (Get-HostExe)).Replace('GPIDFILE', $gp)
        try {
            $x = Invoke-NativeFixture $runner $code 30 1000
            Assert-Eq $x.R.Exit -1 'the overflow is a failure'
            Assert-Eq $x.R.Out '' 'no partial output'
            # Asserted before the cleanup below: the overflowing read had a positive count, which is not EOF.
            Assert-True ($x.R.NotReaped -eq $true) 'a pipe still held by a descendant after an overflow is NotReaped'
            Assert-True ($null -ne (Get-Process -Id ([int]([IO.File]::ReadAllText($gp).Trim())) -ErrorAction SilentlyContinue)) 'the grandchild is indeed still alive'
            Assert-True ($x.Ms -lt 15000) ('the overflow, not the 30 s deadline, ended the call (' + $x.Ms + ' ms)')
        } finally {
            if ([IO.File]::Exists($gp)) { Stop-Process -Id ([int]([IO.File]::ReadAllText($gp).Trim())) -Force -ErrorAction SilentlyContinue }
        }
    }
}

# The reap decision never rests on "a read task completed": a completed read with a positive count is not EOF, and a faulted,
# canceled or timed-out read is not confirmed. Deterministic (no inherited handles): the descendant is modeled by the write end
# of an anonymous pipe that the test keeps open.
function New-PipePair {
    $srv = New-Object System.IO.Pipes.AnonymousPipeServerStream([System.IO.Pipes.PipeDirection]::Out)
    $cli = New-Object System.IO.Pipes.AnonymousPipeClientStream([System.IO.Pipes.PipeDirection]::In, $srv.ClientSafePipeHandle)
    return @{ Srv = $srv; Cli = $cli }
}
function Start-SleepChild {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = Get-HostExe
    $psi.Arguments = '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 60'
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    return [System.Diagnostics.Process]::Start($psi)
}
function Start-CompletedRead($Pair, $Buf, [int]$Bytes) {
    $Pair.Srv.Write((New-Object byte[] $Bytes), 0, $Bytes)
    $Pair.Srv.Flush()
    $t = $Pair.Cli.ReadAsync($Buf, 0, $Buf.Length)
    Assert-True ($t.Wait(5000)) 'the test read completed'
    Assert-Eq $t.Result $Bytes 'a positive count'
    return $t
}

foreach ($stopper in @('Stop-EnsureChild')) {
    Row ('native reap (' + $stopper + '): a completed positive-count read is not EOF while a descendant holds the pipe (stdout and stderr), and EOF after a drain is confirmed') {
        $p = Start-SleepChild
        $buf = New-Object byte[] 8192
        $pp = $null
        $pe = $null
        $pd = $null
        try {
            # stdout: the last completed read had bytes and the write end is still open: not confirmed.
            $pp = New-PipePair
            $ot = Start-CompletedRead $pp $buf 100
            $sw = [System.Diagnostics.Stopwatch]::StartNew()
            $r = & $stopper $p $ot $pp.Cli $buf $false $null $null $null $true
            Assert-True ($r -eq $false) 'a completed positive read with an open write end is not reaped'
            Assert-True ($sw.ElapsedMilliseconds -lt 5000) ('within the reap bound (' + $sw.ElapsedMilliseconds + ' ms)')
            # stderr: the same rule on the other pipe.
            $pe = New-PipePair
            $et = Start-CompletedRead $pe $buf 10
            $r = & $stopper $p $null $null $null $true $et $pe.Cli $buf $false
            Assert-True ($r -eq $false) 'the same for stderr'
            # The descendant is gone: the pending bytes are drained and discarded, then EOF confirms.
            $pd = New-PipePair
            $dt = Start-CompletedRead $pd $buf 100
            $pd.Srv.Write((New-Object byte[] 50), 0, 50)
            $pd.Srv.Dispose()
            $r = & $stopper $p $dt $pd.Cli $buf $false $null $null $null $true
            Assert-True ($r -eq $true) 'drained to a 0-byte read'
        } finally {
            foreach ($q in @($pp, $pe, $pd)) {
                if ($null -ne $q) { try { $q.Srv.Dispose() } catch { }; Start-Sleep -Milliseconds 150; try { $q.Cli.Dispose() } catch { } }
            }
            try { $p.Kill() } catch { }
            $p.Dispose()
        }
    }

    Row ('native reap (' + $stopper + '): a faulted or canceled read is not confirmed, a 0-byte read and an empty drain are') {
        $p = Start-SleepChild
        $buf = New-Object byte[] 64
        try {
            $mem = New-Object System.IO.MemoryStream
            $tcs = New-Object 'System.Threading.Tasks.TaskCompletionSource[int]'
            $tcs.SetException((New-Object System.Exception 'faulted read'))
            Assert-True ((& $stopper $p $tcs.Task $mem $buf $false $null $null $null $true) -eq $false) 'faulted'
            $tcs = New-Object 'System.Threading.Tasks.TaskCompletionSource[int]'
            $tcs.SetCanceled()
            Assert-True ((& $stopper $p $null $null $null $true $tcs.Task $mem $buf $false) -eq $false) 'canceled'
            $tcs = New-Object 'System.Threading.Tasks.TaskCompletionSource[int]'
            $tcs.SetResult(0)
            Assert-True ((& $stopper $p $tcs.Task $mem $buf $false $null $null $null $true) -eq $true) 'a completed 0-byte read is EOF'
            $tcs = New-Object 'System.Threading.Tasks.TaskCompletionSource[int]'
            $tcs.SetResult(40)
            Assert-True ((& $stopper $p $tcs.Task $mem $buf $false $null $null $null $true) -eq $true) 'a positive read over an exhausted stream drains to EOF'
            Assert-True ((& $stopper $p $null $null $null $false $null $null $null $true) -eq $false) 'a stream that cannot be read is not confirmed'
        } finally {
            try { $p.Kill() } catch { }
            $p.Dispose()
        }
    }
}


# ==== End to end: the real hook logic and the fixed stand-in installer in child processes =================================

function Start-HostProcess([string[]]$ArgList, [hashtable]$EnvVars, [bool]$ReadOutput) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = Get-HostExe
    $psi.Arguments = (@($ArgList | ForEach-Object { ConvertTo-EnsureArgText ([string]$_) }) -join ' ')
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($k in $EnvVars.Keys) { $psi.EnvironmentVariables[$k] = [string]$EnvVars[$k] }
    $p = [System.Diagnostics.Process]::Start($psi)
    $p.StandardInput.Close()
    $h = @{ P = $p; Out = $null; Err = $null }
    if ($ReadOutput) { $h.Out = $p.StandardOutput.ReadToEndAsync(); $h.Err = $p.StandardError.ReadToEndAsync() }
    return $h
}
# Waits for the process only: a descendant that kept the pipes open must not hold the test.
function Wait-HostProcess($h, [int]$Ms) {
    if (-not $h.P.WaitForExit($Ms)) { try { $h.P.Kill() } catch { }; throw 'the child process timed out' }
    $res = @{ Exit = $h.P.ExitCode; Out = ''; Err = '' }
    if ($null -ne $h.Out) {
        [void]$h.Out.Wait(10000)
        [void]$h.Err.Wait(10000)
        $res.Out = [string]$h.Out.Result
        $res.Err = [string]$h.Err.Result
    }
    return $res
}
function Wait-Until([scriptblock]$Cond, [int]$Ms, [string]$What) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $Ms) {
        if (& $Cond) { return }
        Start-Sleep -Milliseconds 100
    }
    throw ('timed out waiting for ' + $What)
}
function Get-HostArgs([string]$Script) { return @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $Script) }

# The hook logic as a file in its own child process, so a live installer and a later run can overlap. The stand-in installer's
# mode and the installer deadline come from the environment; stderr goes to a file (a descendant may hold the pipes).
$tDriverText = @'
$ErrorActionPreference = 'Stop'
. $env:ENSURE_SCRIPT
function Write-EnsureErr([string]$Text) { [IO.File]::AppendAllText($env:ENSURE_ERRFILE, $Text + [string][char]10) }
$script:EnsInstallerSec = [int]$env:ENSURE_INSTALLER_SEC
$r = @(Invoke-Ensure -Root $env:ENSURE_ROOT -ReleaseJsonPath $env:ENSURE_JSON)
[IO.File]::WriteAllText($env:ENSURE_RESULT, [string]$r[$r.Count - 1])
'@
function Start-Driver($c, [string]$Name, [string]$Mode, [int]$InstallerSec) {
    $driver = Member $c.Dir 'driver.ps1'
    if (-not [IO.File]::Exists($driver)) { [IO.File]::WriteAllText($driver, $tDriverText) }
    $envVars = @{
        LOCALAPPDATA = $c.Local; INSTALL_FIXTURE_MODE = $Mode
        ENSURE_SCRIPT = $tEnsureScript; ENSURE_ROOT = $c.Root; ENSURE_JSON = $c.Json; ENSURE_INSTALLER_SEC = $InstallerSec
        ENSURE_RESULT = (Member $c.Dir ('result-' + $Name + '.txt')); ENSURE_ERRFILE = (Member $c.Dir ('err-' + $Name + '.txt'))
    }
    return (Start-HostProcess (Get-HostArgs $driver) $envVars $false)
}
function Get-Result($c, [string]$Name) { return (Read-Text (Member $c.Dir ('result-' + $Name + '.txt'))) }
function Get-ErrText($c, [string]$Name) {
    $p = Member $c.Dir ('err-' + $Name + '.txt')
    if (-not [IO.File]::Exists($p)) { return '' }
    return (Read-Text $p)
}
function Get-FixtureLog($c) {
    $p = Member $c.Local 'fixture-installer.log'
    if (-not [IO.File]::Exists($p)) { return @() }
    return @((Read-Text $p) -split [string][char]10 | Where-Object { $_ -ne '' })
}
function Test-LockHeld($c) {
    $p = Member $c.Root 'install.lock'
    if (-not [IO.File]::Exists($p)) { return $false }
    try {
        $fs = New-Object System.IO.FileStream($p, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        $fs.Dispose()
        return $false
    } catch [System.IO.IOException] {
        return $true
    }
}
function Stop-Orphan($c) {
    $p = Member $c.Local 'fixture-orphan.pid'
    if (-not [IO.File]::Exists($p)) { return }
    $id = [int]((Read-Text $p).Trim())
    Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
    Wait-Until { $null -eq (Get-Process -Id $id -ErrorAction SilentlyContinue) } 20000 'the descendant to exit'
}
function Assert-Installed($c, [string]$Msg) {
    Assert-Eq (Read-Text (Member (Member $c.Root 'bin') 'current')) $tVer ($Msg + ' pointer')
    foreach ($n in $script:EnsPayloads) { Assert-True ([IO.File]::Exists((Member (Member (Member $c.Root 'bin') $tVer) $n))) ($Msg + ' ' + $n) }
}

Row 'end to end: the real hook file completes a fresh install, leaves no staging and the next run stops at the current version' {
    $c = New-ReleaseCase 'path'
    $hooks = Member $c.Plugin 'hooks'
    [void][IO.Directory]::CreateDirectory($hooks)
    [IO.File]::Copy($tEnsureScript, (Member $hooks 'ensure.ps1'), $true)
    $envVars = @{ LOCALAPPDATA = $c.Local; INSTALL_FIXTURE_MODE = '' }
    $r = Wait-HostProcess (Start-HostProcess (Get-HostArgs (Member $hooks 'ensure.ps1')) $envVars $true) 120000
    Assert-Eq $r.Exit 0 'exit code'
    Assert-Eq $r.Out '' 'stdout empty'
    Assert-Eq $r.Err '' 'stderr empty'
    Assert-Installed $c 'fresh'
    Assert-Eq @(Get-HookDirs $c).Count 0 'no staging directory left'
    Assert-Eq (@(Get-FixtureLog $c) -join '/') 'start /exit 0' 'the installer ran once'
    Assert-True (-not (Test-Entry (Member $c.Root 'child-not-reaped'))) 'no guard'
    $r = Wait-HostProcess (Start-HostProcess (Get-HostArgs (Member $hooks 'ensure.ps1')) $envVars $true) 120000
    Assert-Eq $r.Exit 0 'second exit code'
    Assert-Eq ($r.Out + $r.Err) '' 'second run quiet'
    Assert-Eq (@(Get-FixtureLog $c) -join '/') 'start /exit 0' 'the second run started no installer'
    Assert-Eq @(Get-HookDirs $c).Count 0 'and made no staging directory'
}

Row 'end to end: the real hook file ends with exit 0 and nothing printed for a malformed release.json, and with one fixed line for a hash mismatch' {
    $c = New-ReleaseCase 'path'
    $hooks = Member $c.Plugin 'hooks'
    [void][IO.Directory]::CreateDirectory($hooks)
    [IO.File]::Copy($tEnsureScript, (Member $hooks 'ensure.ps1'), $true)
    $envVars = @{ LOCALAPPDATA = $c.Local; INSTALL_FIXTURE_MODE = '' }
    [IO.File]::WriteAllText($c.Json, 'nope')
    $r = Wait-HostProcess (Start-HostProcess (Get-HostArgs (Member $hooks 'ensure.ps1')) $envVars $true) 120000
    Assert-Eq $r.Exit 0 'exit code'
    Assert-Eq $r.Out '' 'stdout empty'
    Assert-Eq $r.Err '' 'stderr empty'
    Assert-True (-not (Test-Entry $c.Root)) 'root not created'
    $c = New-ReleaseCase 'path'
    $hooks = Member $c.Plugin 'hooks'
    [void][IO.Directory]::CreateDirectory($hooks)
    [IO.File]::Copy($tEnsureScript, (Member $hooks 'ensure.ps1'), $true)
    [IO.File]::AppendAllText((Member $c.Assets 'codemode.exe'), 'changed')
    $envVars = @{ LOCALAPPDATA = $c.Local; INSTALL_FIXTURE_MODE = '' }
    $r = Wait-HostProcess (Start-HostProcess (Get-HostArgs (Member $hooks 'ensure.ps1')) $envVars $true) 120000
    Assert-Eq $r.Exit 0 'mismatch exit code'
    Assert-Eq $r.Out '' 'stdout empty'
    Assert-Eq $r.Err.Trim() $script:EnsProblemLine 'the one fixed line'
    Assert-True (-not (Test-Entry (Member $c.Root 'bin'))) 'nothing installed'
    Assert-Eq @(Get-HookDirs $c).Count 0 'no staging directory left'
    Assert-True (-not (Test-Entry (Member $c.Local 'fixture-installer.log'))) 'the installer never ran'
}

Row 'end to end: a live installer holds the lock, so a later run is busy and quiet, and the live installer keeps its staging until it finishes' {
    $c = New-ReleaseCase 'path'
    $a = Start-Driver $c 'a' 'hold' 120
    try {
        Wait-Until { (Test-LockHeld $c) -and (@(Get-HookDirs $c).Count -eq 1) } 60000 'the live installer to hold the lock'
        $dirA = @(Get-HookDirs $c)[0]
        Assert-True (Test-Entry (Member $dirA 'codemode.exe')) 'the live installer runs from its staging directory'
        $b = Start-Driver $c 'b' 'ok' 120
        $rb = Wait-HostProcess $b 120000
        Assert-Eq $rb.Exit 0 'second run exit code'
        Assert-Eq (Get-Result $c 'b') 'busy' 'second run outcome'
        Assert-Eq (Get-ErrText $c 'b') '' 'second run quiet'
        Assert-Eq (@(Get-FixtureLog $c) -join '/') 'start hold/start ok/exit 4' 'the second installer found the lock held (exit 4)'
        $dirs = @(Get-HookDirs $c)
        Assert-Eq $dirs.Count 2 'the busy run kept its staging directory too (S2)'
        Assert-True ($dirs -contains $dirA) 'the live installer one is there'
        $dirB = @($dirs | Where-Object { $_ -ne $dirA })[0]
        Assert-True (Test-Entry (Member $dirA 'codemode.exe')) 'its files are kept'
        Assert-True (Test-Entry (Member $dirB 'codemode.exe')) 'the busy run files are kept'
        Assert-True (Test-LockHeld $c) 'the lock is still held'
        Assert-True (-not (Test-Entry (Member $c.Root 'bin'))) 'nothing installed yet'
        Assert-True (-not (Test-Entry (Member $c.Root 'child-not-reaped'))) 'no guard written by anyone'
        [IO.File]::WriteAllText((Member $c.Local 'fixture-release'), 'go')
        $ra = Wait-HostProcess $a 120000
        Assert-Eq $ra.Exit 0 'live run exit code'
        Assert-Eq (Get-Result $c 'a') 'installed' 'live run outcome'
        Assert-Eq (Get-ErrText $c 'a') '' 'live run quiet'
        Assert-Installed $c 'after release'
        Assert-Eq (@(Get-HookDirs $c) -join '|') $dirB 'its staging directory was removed after the child exited; the busy one stays'
        Assert-True (-not (Test-LockHeld $c)) 'the lock was released'
    } finally {
        if (-not $a.P.HasExited) { try { $a.P.Kill() } catch { } }
    }
}

Row 'end to end: an exited installer with an unconfirmed descendant leaves its guard and staging; later runs refuse on the guard alone' {
    $c = New-ReleaseCase 'path'
    $a = Start-Driver $c 'a' 'orphan' 5
    try {
        $ra = Wait-HostProcess $a 120000
        Assert-Eq $ra.Exit 0 'first run exit code'
        Assert-Eq (Get-Result $c 'a') 'not-reaped' 'first run outcome'
        Assert-Eq (Get-ErrText $c 'a') ($script:EnsProblemLine + [string][char]10) 'one fixed line'
        Assert-Eq (@(Get-FixtureLog $c) -join '/') 'start orphan/exit 3' 'the installer exited 3'
        $dirs = @(Get-HookDirs $c)
        Assert-Eq $dirs.Count 1 'the hook kept its staging directory'
        Assert-True (Test-Entry (Member $dirs[0] 'codemode.exe')) 'with the files the descendant may still use'
        $guard = Member $c.Root 'child-not-reaped'
        Assert-Eq (Read-Text $guard) 'fixture' 'the guard the installer left is untouched'
        $id = [int]((Read-Text (Member $c.Local 'fixture-orphan.pid')).Trim())
        Assert-True ($null -ne (Get-Process -Id $id -ErrorAction SilentlyContinue)) 'the descendant is indeed still alive'
        # Apart from the lock file: nothing holds the lock and the lock file is gone, yet later runs still refuse.
        Assert-True (-not (Test-LockHeld $c)) 'the lock is free'
        [IO.File]::Delete((Member $c.Root 'install.lock'))
        $logBefore = @(Get-FixtureLog $c) -join '/'
        $b = Start-Driver $c 'b' 'ok' 120
        $rb = Wait-HostProcess $b 120000
        Assert-Eq $rb.Exit 0 'later run exit code'
        Assert-Eq (Get-Result $c 'b') 'marker' 'later run outcome'
        Assert-Eq (Get-ErrText $c 'b') ($script:EnsProblemLine + [string][char]10) 'later run: one fixed line'
        Assert-Eq (@(Get-FixtureLog $c) -join '/') $logBefore 'the later run started no installer'
        Assert-Eq @(Get-HookDirs $c).Count 1 'no new staging directory'
        Assert-Eq @(Get-HookDirs $c)[0] $dirs[0] 'and the old one is kept'
        Assert-True (-not (Test-Entry (Member $c.Root 'install.lock'))) 'the lock file was not recreated'
        Assert-True (-not (Test-Entry (Member $c.Root 'bin'))) 'nothing installed'
        Assert-Eq (Read-Text $guard) 'fixture' 'the hook did not touch the guard'
    } finally {
        Stop-Orphan $c
    }
}

Row 'end to end: an installer that exits 3 with closed pipes but leaves its guard keeps the hook staging; the guard is untouched and a later run refuses' {
    $c = New-ReleaseCase 'path'
    $a = Start-Driver $c 'a' 'guard' 120
    $ra = Wait-HostProcess $a 120000
    Assert-Eq $ra.Exit 0 'first run exit code'
    Assert-Eq (Get-Result $c 'a') 'guard-left' 'first run outcome'
    Assert-Eq (Get-ErrText $c 'a') ($script:EnsProblemLine + [string][char]10) 'one fixed line'
    Assert-Eq (@(Get-FixtureLog $c) -join '/') 'start guard/exit 3' 'the installer returned 3'
    $dirs = @(Get-HookDirs $c)
    Assert-Eq $dirs.Count 1 'the hook kept its staging directory'
    Assert-True (Test-Entry (Member $dirs[0] 'codemode.exe')) 'with its files'
    $guard = Member $c.Root 'child-not-reaped'
    Assert-Eq (Read-Text $guard) 'fixture' 'the guard the installer left is untouched'
    $b = Start-Driver $c 'b' 'ok' 120
    $rb = Wait-HostProcess $b 120000
    Assert-Eq $rb.Exit 0 'later run exit code'
    Assert-Eq (Get-Result $c 'b') 'marker' 'later run outcome'
    Assert-Eq (@(Get-FixtureLog $c) -join '/') 'start guard/exit 3' 'the later run started no installer'
    Assert-Eq (@(Get-HookDirs $c) -join '|') $dirs[0] 'no new staging directory and the old one is kept'
    Assert-True (-not (Test-Entry (Member $c.Root 'bin'))) 'nothing installed'
    Assert-Eq (Read-Text $guard) 'fixture' 'the hook did not touch the guard'
}

# ==== Summary ============================================================================================================

if ($script:tFailed -eq 0) {
    try {
        Remove-TestTree $tBase
        $parent = [IO.Path]::GetDirectoryName($tBase)
        if (@([IO.Directory]::GetFileSystemEntries($parent)).Count -eq 0) { [IO.Directory]::Delete($parent, $false) }
    } catch {
        Write-Host ('note: the test directory could not be removed: ' + $_.Exception.Message)
    }
} else {
    Write-Host ('kept for inspection: ' + $tBase)
}
Write-Host ('rows: ' + $script:tRows + ' failed: ' + $script:tFailed)
if ($script:tFailed -gt 0) { exit 1 }
exit 0
