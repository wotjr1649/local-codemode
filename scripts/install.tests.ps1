# Tests for scripts/install.ps1 and plugins/local-codemode/hooks/ensure.ps1 (change p5-distribution, spec S6, S7, S9).
# Plain assertions, one printed line per row, a nonzero exit when any row fails. Run under both shells:
#   pwsh -NoProfile -File scripts/install.tests.ps1
#   powershell.exe -NoProfile -File scripts/install.tests.ps1
# Every row uses its own install root under the ignored .local\install-tests\<random> directory, a synthetic asset
# directory of small stub files, and stand-ins for the network, gh, process listing, the staged core, the Gateway setup
# command and the confirmation prompt. Nothing here reads or writes the real install, the real state, the real registry
# or the network; the only real child processes are the two short ensure.ps1 runs of the "child process" rows.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$tRepo = [IO.Path]::GetFullPath([IO.Path]::Combine($PSScriptRoot, '..'))
$tInstallScript = [IO.Path]::Combine($PSScriptRoot, 'install.ps1')
$tEnsureScript = [IO.Path]::Combine($tRepo, 'plugins', 'local-codemode', 'hooks', 'ensure.ps1')
. $tInstallScript
. $tEnsureScript
# The real definitions, kept before the stand-ins below replace them (rows that test the callers of the native runners).
$script:RealEnsureInstaller = ${function:Invoke-EnsureInstaller}
$script:RealEnsureInstalledVersion = ${function:Get-EnsureInstalledVersion}
$script:RealInstalledVersion = ${function:Get-InstalledVersion}

$tBase = [IO.Path]::Combine($tRepo, '.local', 'install-tests', [Guid]::NewGuid().ToString('N').Substring(0, 8))
[void][IO.Directory]::CreateDirectory($tBase)

$script:tRows = 0
$script:tFailed = 0
$script:tCaseN = 0
$script:tc = $null
$script:tHeld = $null
$script:Fx = $null

# ---- Assertions and the row runner -----------------------------------------------------------------------------------

function Assert-True($Cond, [string]$Msg) { if (-not $Cond) { throw ('assertion failed: ' + $Msg) } }
function Assert-Eq($Actual, $Expected, [string]$Msg) {
    if (-not (([string]$Actual) -ceq ([string]$Expected))) { throw ('expected [' + $Expected + '] but got [' + $Actual + '] ' + $Msg) }
}
function Assert-Has([string]$Text, [string]$Part, [string]$Msg) {
    if (-not $Text.Contains($Part)) { throw ('text lacks [' + $Part + '] ' + $Msg + ' :: ' + $Text) }
}
function Assert-Lacks([string]$Text, [string]$Part, [string]$Msg) {
    if ($Text.Contains($Part)) { throw ('text has [' + $Part + '] ' + $Msg) }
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

# ---- Fixtures --------------------------------------------------------------------------------------------------------

function Reset-Fx {
    $script:Fx = @{
        Out = @(); Err = @(); Urls = @(); UrlMap = @{}; RedirectMap = @{}
        GhPath = 'gh-stand-in'; GhExit = 0; GhCalls = @()
        Procs = @(); ProcCalls = 0
        CoreOut = '{"version":"0.1.0","osCheck":{"precheck":null,"probe":"ready","hint":null}}'
        CoreThrow = $false; CoreCalls = @(); Nested = $null; NestedCode = $null
        SetupExit = 0; SetupCalls = @(); GhNotReaped = $false; CoreNotReaped = $false; SetupNotReaped = $false
        Confirm = $true; ConfirmCalls = 0; ConfirmPrompts = @()
        Steps = @(); Hooks = @{}
        EnsErr = @(); EnsUrls = @(); EnsUrlMap = @{}; EnsRedirectMap = @{}; EnsProcs = @(); EnsRoot = ''
        EnsInstallerCalls = @(); EnsInstallerExit = 0; EnsInstallerThrow = $false; EnsInstallerHook = $null
    }
}
Reset-Fx

function Clear-Calls {
    $f = $script:Fx
    $f.Out = @(); $f.Err = @(); $f.Urls = @(); $f.GhCalls = @(); $f.ProcCalls = 0; $f.CoreCalls = @()
    $f.SetupCalls = @(); $f.ConfirmCalls = 0; $f.ConfirmPrompts = @(); $f.Steps = @()
    $f.EnsErr = @(); $f.EnsUrls = @(); $f.EnsInstallerCalls = @()
}

function New-Case {
    $script:tCaseN++
    Reset-Fx
    $dir = [IO.Path]::Combine($tBase, ('c' + $script:tCaseN))
    $c = @{
        Dir = $dir
        Root = [IO.Path]::Combine($dir, 'local-codemode')
        Assets = [IO.Path]::Combine($dir, 'assets')
        Outside = [IO.Path]::Combine($dir, 'outside')
        Work = [IO.Path]::Combine($dir, 'work')
        Plugin = [IO.Path]::Combine($dir, 'plugin')
        Json = [IO.Path]::Combine($dir, 'plugin', 'release.json')
    }
    foreach ($k in @('Assets', 'Outside', 'Work', 'Plugin')) { [void][IO.Directory]::CreateDirectory($c[$k]) }
    [IO.File]::WriteAllText([IO.Path]::Combine($c.Outside, 'sentinel.txt'), 'keep me')
    $script:tc = $c
    return $c
}

function Write-Sums([string]$Dir, [hashtable]$H) {
    $text = ''
    foreach ($n in $script:Payloads) { $text += $H[$n] + ' *' + $n + $script:LF }
    [IO.File]::WriteAllText([IO.Path]::Combine($Dir, 'SHA256SUMS'), $text)
}

# Stub executables carry their version in their text; install.ps1 is the real script plus a version marker.
function New-Assets([string]$Dir, [string]$Ver) {
    [void][IO.Directory]::CreateDirectory($Dir)
    $h = @{}
    foreach ($n in $script:Exes) {
        [IO.File]::WriteAllText([IO.Path]::Combine($Dir, $n), ('stub ' + $n + ' ' + $Ver + $script:LF))
    }
    [IO.File]::WriteAllText([IO.Path]::Combine($Dir, 'install.ps1'), ([IO.File]::ReadAllText($tInstallScript) + $script:LF + '# stub ' + $Ver + $script:LF))
    foreach ($n in $script:Payloads) { $h[$n] = Get-FileSha256 ([IO.Path]::Combine($Dir, $n)) }
    Write-Sums $Dir $h
    return $h
}

function Get-AssetDir($c, [string]$Ver) { return [IO.Path]::Combine($c.Assets, $Ver) }

function Register-Urls([string]$Ver, [string]$Dir) {
    $f = $script:Fx
    foreach ($n in ($script:Payloads + @('SHA256SUMS'))) {
        $url = Get-AssetUrl $Ver $n
        $f.UrlMap[$url] = [IO.Path]::Combine($Dir, $n)
        $f.EnsUrlMap[$url] = [IO.Path]::Combine($Dir, $n)
    }
    $latest = [IO.Path]::Combine($Dir, 'latest.json')
    [IO.File]::WriteAllText($latest, ('{"tag_name":"v' + $Ver + '"}'))
    $f.UrlMap[('https://api.github.com/repos/' + $script:Owner + '/' + $script:Repo + '/releases/latest')] = $latest
}

function Setup-Online($c, [string]$Ver) {
    $dir = Get-AssetDir $c $Ver
    $h = New-Assets $dir $Ver
    Register-Urls $Ver $dir
    return $h
}

function New-ReleaseJson($c, [string]$Ver, [string]$Kind, [hashtable]$H, [string]$OutPath) {
    $assets = [ordered]@{}
    foreach ($n in $script:Payloads) {
        $entry = [ordered]@{}
        if ($Kind -eq 'url') { $entry['url'] = (Get-AssetUrl $Ver $n) } else { $entry['path'] = [IO.Path]::Combine((Get-AssetDir $c $Ver), $n) }
        $entry['sha256'] = $H[$n]
        $assets[$n] = $entry
    }
    $doc = [ordered]@{ version = $Ver; assets = $assets }
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($OutPath))
    [IO.File]::WriteAllText($OutPath, ($doc | ConvertTo-Json -Depth 6))
    return $OutPath
}

function Read-StubVersion([string]$BinDir) {
    $exe = [IO.Path]::Combine($BinDir, 'codemode-gateway.exe')
    if (-not [IO.File]::Exists($exe)) { return $null }
    $t = [IO.File]::ReadAllText($exe)
    if ($t -cmatch '^stub codemode-gateway\.exe ([0-9.]+)') { return $Matches[1] }
    return $null
}

function New-KillException {
    $ex = New-Object System.Exception 'simulated kill'
    $ex.Data['SimulatedKill'] = $true
    return $ex
}

function Run-Install($c, [hashtable]$P) {
    $a = @{ Root = $c.Root }
    foreach ($k in $P.Keys) { $a[$k] = $P[$k] }
    return (Invoke-Installer @a)
}

# Runs the installer and expects a simulated kill to leave it.
function Run-Kill($c, [hashtable]$P) {
    $killed = $false
    try { [void](Run-Install $c $P) } catch {
        if (-not (Test-Killed $_)) { throw }
        $killed = $true
    }
    Assert-True $killed 'the run should have been killed'
}

function Install-Version($c, [string]$Ver) {
    $h = Setup-Online $c $Ver
    $code = Run-Install $c @{ Action = 'Update'; Version = ('v' + $Ver) }
    Assert-Eq $code 0 ('first install of ' + $Ver)
    Clear-Calls
    return $h
}

function Out-All { return ((@($script:Fx.Out) + @($script:Fx.Err)) -join $script:LF) }
function Member([string]$Root, [string]$Name) { return [IO.Path]::Combine($Root, $Name) }
function Assert-Bin($c, [hashtable]$H, [string]$Msg) {
    foreach ($n in $script:Exes) { Assert-Eq (Get-FileSha256 (Member (Member $c.Root 'bin') $n)) $H[$n] ($Msg + ' bin ' + $n) }
    Assert-Eq (Get-FileSha256 (Member $c.Root 'install.ps1')) $H['install.ps1'] ($Msg + ' install.ps1')
}
function Assert-Gone($c, [string[]]$Names) {
    foreach ($n in $Names) { Assert-True (-not (Test-Entry (Member $c.Root $n))) ($n + ' should be absent') }
}
function Assert-LockFree($c) {
    $fs = New-Object System.IO.FileStream((Member $c.Root 'install.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    $fs.Dispose()
}
function Hold-Lock($c) {
    return (New-Object System.IO.FileStream((Member $c.Root 'install.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None))
}

function Add-SnapshotLines([string]$Base, [string]$Path, $List) {
    foreach ($e in [IO.Directory]::GetFileSystemEntries($Path)) {
        $rel = $e.Substring($Base.Length)
        $a = Get-EntryAttributes $e
        if (($a -band 0x400) -ne 0) { [void]$List.Add($rel + '|L') }
        elseif (($a -band 0x10) -ne 0) { [void]$List.Add($rel + '|D'); Add-SnapshotLines $Base $e $List }
        elseif ([IO.Path]::GetFileName($e) -ieq 'install.lock') { [void]$List.Add($rel + '|F|lock') }
        else { [void]$List.Add($rel + '|F|' + (Get-FileSha256 $e)) }
    }
}
function Get-Snapshot([string]$Dir) {
    $list = New-Object System.Collections.ArrayList
    if (Test-Directory $Dir) { Add-SnapshotLines $Dir $Dir $list }
    $arr = [string[]]$list.ToArray()
    [Array]::Sort($arr, [StringComparer]::Ordinal)
    return ($arr -join $script:LF)
}

function New-Junction([string]$Link, [string]$Target) { [void](New-Item -ItemType Junction -Path $Link -Target $Target) }

function Remove-Links([string]$Path) {
    foreach ($e in [IO.Directory]::GetFileSystemEntries($Path)) {
        $a = Get-EntryAttributes $e
        if (($a -band 0x400) -ne 0) { [IO.Directory]::Delete($e, $false) }
        elseif (($a -band 0x10) -ne 0) { Remove-Links $e }
    }
}
function Remove-TestTree([string]$Path) {
    if (-not (Test-Entry $Path)) { return }
    Remove-Links $Path
    Remove-TreeSafe $Path
}

function Populate-State($c) {
    [void][IO.Directory]::CreateDirectory((Member (Member $c.Root 'runs') 'r1'))
    [IO.File]::WriteAllText((Member (Member (Member $c.Root 'runs') 'r1') 'a.txt'), 'run')
    [IO.File]::WriteAllText((Member $c.Root 'mock-broker.json'), '{}')
    [IO.File]::WriteAllText((Member $c.Root 'expected-version'), ('0.1.0' + $script:LF))
}

# ---- Stand-ins for the replaceable edges of install.ps1 --------------------------------------------------------------

function Write-Msg([string]$Text) { $script:Fx.Out += $Text }
function Write-Err([string]$Text) { $script:Fx.Err += $Text }
function Invoke-InstallerStep([string]$Name) {
    $f = $script:Fx
    $f.Steps += $Name
    if ($f.Hooks.ContainsKey($Name)) { & $f.Hooks[$Name] }
}
function Read-Confirmation([string]$Prompt) {
    $f = $script:Fx
    $f.ConfirmCalls++
    $f.ConfirmPrompts += $Prompt
    return [bool]$f.Confirm
}
# The network edge (one hop, no automatic redirect): every requested URL is recorded; a RedirectMap entry answers 302 with that
# Location (no stream), a UrlMap entry answers 200 with the file.
function Invoke-HttpHop([string]$Url) {
    $f = $script:Fx
    $f.Urls += $Url
    if ($f.RedirectMap.ContainsKey($Url)) { return @{ Code = 302; Location = $f.RedirectMap[$Url]; Stream = $null } }
    if (-not $f.UrlMap.ContainsKey($Url)) { throw 'no stand-in for this URL' }
    return @{ Code = 200; Location = $null; Stream = [IO.File]::OpenRead($f.UrlMap[$Url]) }
}
function Find-Gh { return $script:Fx.GhPath }
function Invoke-GhVerify([string]$Gh, [string]$File, [string]$RepoSlug, [string]$Signer) {
    $script:Fx.GhCalls += ,@($File, $RepoSlug, $Signer)
    if ($script:Fx.GhNotReaped) { return @{ Exit = -1; Out = ''; Err = ''; NotReaped = $true } }
    return @{ Exit = [int]$script:Fx.GhExit; Out = ''; Err = ''; NotReaped = $false }
}
function Get-ImageProcesses([string]$BinDir) {
    $script:Fx.ProcCalls++
    return @($script:Fx.Procs)
}
function Get-InstalledVersion([string]$BinDir) { return (Read-StubVersion $BinDir) }
function Invoke-StagedCore([string]$CoreExe) {
    $f = $script:Fx
    $f.CoreCalls += $CoreExe
    if ($null -ne $f.Nested) { $f.NestedCode = (& $f.Nested) }
    if ($f.CoreThrow) { throw 'the staged core cannot start' }
    if ($f.CoreNotReaped) { return @{ Exit = -1; Out = 'LEAK_CORE_OUT'; Err = 'LEAK_CORE_ERR'; NotReaped = $true } }
    return @{ Exit = 0; Out = $f.CoreOut; Err = '' }
}
# Mirrors the contract of "codemode-gateway setup": no file writes the default, a valid file is kept, an invalid file
# exits 2, and the settings file is never modified otherwise.
function Invoke-GatewaySetup([string]$GatewayExe) {
    $f = $script:Fx
    $f.SetupCalls += $GatewayExe
    if (-not [IO.File]::Exists($GatewayExe)) { return @{ Exit = 1; Out = ''; Err = 'codemode-gateway: setup refused: missing' } }
    if ($f.SetupNotReaped) { return @{ Exit = -1; Out = 'LEAK_SETUP_OUT'; Err = 'LEAK_SETUP_ERR'; NotReaped = $true } }
    if ($f.SetupExit -ne 0) { return @{ Exit = $f.SetupExit; Out = ''; Err = '' } }
    $root = [IO.Path]::GetDirectoryName([IO.Path]::GetDirectoryName($GatewayExe))
    $settings = [IO.Path]::Combine($root, 'settings.json')
    if ([IO.File]::Exists($settings)) {
        if ([IO.File]::ReadAllText($settings) -ceq 'INVALID') { return @{ Exit = 2; Out = ''; Err = 'codemode-gateway: settings invalid: version' } }
        return @{ Exit = 0; Out = '{"setup":"ok","settings":"kept","version":"x"}'; Err = '' }
    }
    [IO.File]::WriteAllText($settings, ('{"version":3,"mode":"G","record":true}' + $script:LF))
    return @{ Exit = 0; Out = '{"setup":"ok","settings":"written","version":"x"}'; Err = '' }
}

# ---- Stand-ins for the replaceable edges of ensure.ps1 ---------------------------------------------------------------

function Write-EnsureErr([string]$Text) { $script:Fx.EnsErr += $Text }
function Invoke-EnsureHttpHop([string]$Url) {
    $f = $script:Fx
    $f.EnsUrls += $Url
    if ($f.EnsRedirectMap.ContainsKey($Url)) { return @{ Code = 302; Location = $f.EnsRedirectMap[$Url]; Stream = $null } }
    if (-not $f.EnsUrlMap.ContainsKey($Url)) { throw 'no stand-in for this URL' }
    return @{ Code = 200; Location = $null; Stream = [IO.File]::OpenRead($f.EnsUrlMap[$Url]) }
}
function Get-EnsureBinProcesses([string]$BinDir) {
    $p = $script:Fx.EnsProcs
    if ($p -is [string]) { throw 'process listing failed' }
    return @($p)
}
function Get-EnsureInstalledVersion([string]$BinDir) { return (Read-StubVersion $BinDir) }
function Invoke-EnsureInstaller([string]$ScriptPath, [string]$ReleaseJsonPath) {
    $f = $script:Fx
    $expected = Member $f.EnsRoot 'expected-version'
    $lockFree = $true
    try { Assert-LockFree @{ Root = $f.EnsRoot } } catch { $lockFree = $false }
    $f.EnsInstallerCalls += ,@{
        Script = $ScriptPath
        Json = $ReleaseJsonPath
        ScriptHash = (Get-FileSha256 $ScriptPath)
        ExpectedBytes = $(if ([IO.File]::Exists($expected)) { [Convert]::ToBase64String([IO.File]::ReadAllBytes($expected)) } else { $null })
        LockFree = $lockFree
    }
    if ($f.EnsInstallerThrow) { throw 'the installer stand-in fails' }
    if ($null -ne $f.EnsInstallerHook) { & $f.EnsInstallerHook $ScriptPath $ReleaseJsonPath }
    return [int]$f.EnsInstallerExit
}

# ==== Installer: constants and static rows ===============================================================================

Row 'static: constants name the repository and the release workflow' {
    Assert-True ($script:Owner.Length -gt 0 -and $script:Repo.Length -gt 0) 'owner and repo are set'
    Assert-Eq $script:SignerWorkflow ($script:Owner + '/' + $script:Repo + '/.github/workflows/release.yml') 'signer workflow'
    Assert-Eq $script:ClientName 'local-codemode-installer' 'client name'
    Assert-Eq $script:MaxFileBytes (64 * 1024 * 1024) 'cap'
}

Row 'static: no PATH, registry or Invoke-Expression use; ASCII only; no drive path or user name' {
    $user = $env:USERNAME
    $leaf = [IO.Path]::GetFileName([string]$env:USERPROFILE)
    foreach ($p in @($tInstallScript, $tEnsureScript, $PSCommandPath)) {
        $text = [IO.File]::ReadAllText($p)
        foreach ($b in [IO.File]::ReadAllBytes($p)) { if ($b -gt 127) { throw ('non-ASCII byte in ' + [IO.Path]::GetFileName($p)) } }
        if ($p -ne $PSCommandPath) {
            if ($text -match '(?i)SetEnvironmentVariable|\bsetx\b|HKCU|HKLM|HKEY_|Registry::|\breg(\.exe)?\s+(add|delete)|Invoke-Expression|\biex\b|\$env:Path') {
                throw ('forbidden construct in ' + [IO.Path]::GetFileName($p))
            }
        }
        if ($text -match '(?i)\b[a-z]:[\\/]') { throw ('drive path in ' + [IO.Path]::GetFileName($p)) }
        foreach ($name in @($user, $leaf)) {
            if ($name -and ($name.Length -ge 2) -and ($text -match ('(?i)\b' + [regex]::Escape($name) + '\b'))) {
                throw ('user name in ' + [IO.Path]::GetFileName($p))
            }
        }
    }
}

Row 'static: the gh call carries --repo and --signer-workflow and the script has no root parameter' {
    $text = [IO.File]::ReadAllText($tInstallScript)
    Assert-Has $text "'--repo'" 'gh --repo'
    Assert-Has $text "'--signer-workflow'" 'gh --signer-workflow'
    $cmd = Get-Command $tInstallScript
    Assert-True (-not $cmd.Parameters.ContainsKey('Root')) 'no Root parameter'
    foreach ($p in @('Action', 'Version', 'ReleaseJson', 'NoProvenance', 'Purge', 'Yes')) { Assert-True $cmd.Parameters.ContainsKey($p) ('parameter ' + $p) }
}

Row 'root: the fixed root is LOCALAPPDATA\local-codemode and an unset LOCALAPPDATA stops' {
    $c = New-Case
    $saved = $env:LOCALAPPDATA
    try {
        $env:LOCALAPPDATA = $c.Dir
        Assert-Eq (Get-InstallRoot) (Member $c.Dir 'local-codemode') 'root'
        $env:LOCALAPPDATA = ''
        $code = $null
        try { [void](Get-InstallRoot) } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
        Assert-Eq $code 1 'unset LOCALAPPDATA'
    } finally {
        $env:LOCALAPPDATA = $saved
    }
}

Row 'urls: only the latest-release API URL and asset URLs of one release are allowed' {
    $api = 'https://api.github.com/repos/' + $script:Owner + '/' + $script:Repo + '/releases/latest'
    $base = 'https://github.com/' + $script:Owner + '/' + $script:Repo + '/releases/download/v0.1.0/'
    Assert-True (Test-AllowedUrl $api) 'api'
    foreach ($n in @('codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe', 'install.ps1', 'SHA256SUMS')) { Assert-True (Test-AllowedUrl ($base + $n)) $n }
    foreach ($bad in @(
        ($api + '?x=1'), ($api + '/'), ('http://api.github.com/repos/' + $script:Owner + '/' + $script:Repo + '/releases/latest'),
        ($base + 'other.exe'), ($base + 'codemode.exe?x'), ($base + '../x'), ($base + 'codemode.exe/'),
        ('https://github.com/other/' + $script:Repo + '/releases/download/v0.1.0/codemode.exe'),
        ('https://example.invalid/' + $script:Repo), 'https://github.com/', '')) {
        Assert-True (-not (Test-AllowedUrl $bad)) ('refused: ' + $bad)
    }
    $c = New-Case
    $code = $null
    try { Save-Remote 'https://example.invalid/x' (Member $c.Dir 'x.bin') } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
    Assert-Eq $code 5 'a refused URL stops'
    Assert-Eq @($script:Fx.Urls).Count 0 'no request was made'
}

# ==== Redirects (installer and hook): every hop is checked before its request ==============================================

Row 'redirect: four asset hosts and five hops are recorded in both scripts and neither follows redirects automatically' {
    $want = 'github.com,objects.githubusercontent.com,release-assets.githubusercontent.com,github-releases.githubusercontent.com'
    Assert-Eq ($script:RedirectHosts -join ',') $want 'installer hosts'
    Assert-Eq ($script:EnsRedirectHosts -join ',') $want 'hook hosts'
    Assert-Eq $script:MaxRedirects 5 'installer hops'
    Assert-Eq $script:EnsMaxRedirects 5 'hook hops'
    foreach ($p in @($tInstallScript, $tEnsureScript)) {
        $text = [IO.File]::ReadAllText($p)
        Assert-Has $text 'AllowAutoRedirect = $false' 'no automatic redirect'
        Assert-Lacks $text 'AllowAutoRedirect = $true' 'no automatic redirect'
        Assert-Has $text 'NOT yet observed against a real release' 'the recorded hosts are marked unobserved'
    }
}

Row 'redirect: a target is accepted only as https on a recorded host with no user info and the default port' {
    foreach ($ok in @('https://github.com/x', 'https://objects.githubusercontent.com/a/b?c=d', 'https://release-assets.githubusercontent.com/x',
        'https://github-releases.githubusercontent.com/x', 'https://OBJECTS.githubusercontent.com/x')) {
        Assert-True (Test-RedirectTarget $ok) ('installer accepts ' + $ok)
        Assert-True (Test-EnsureRedirectTarget $ok) ('hook accepts ' + $ok)
    }
    foreach ($bad in @('', 'http://github.com/x', 'https://evil.example/x', 'https://github.com.evil.example/x', 'https://evilgithub.com/x',
        'https://user@github.com/x', 'https://github.com:8443/x', '/relative/path', 'relative', '//github.com/x', 'https://', 'ftp://github.com/x',
        'https://objects.githubusercontent.com./x', 'file:///x')) {
        Assert-True (-not (Test-RedirectTarget $bad)) ('installer refuses [' + $bad + ']')
        Assert-True (-not (Test-EnsureRedirectTarget $bad)) ('hook refuses [' + $bad + ']')
    }
}

Row 'redirect: github.com to an allowed asset host is followed, one GET per hop, and the install completes' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $dir = Get-AssetDir $c '0.1.0'
    $f = $script:Fx
    $obj = 'https://objects.githubusercontent.com/rel/codemode.exe?sig=1'
    $f.RedirectMap[(Get-AssetUrl '0.1.0' 'codemode.exe')] = $obj
    $f.UrlMap[$obj] = Member $dir 'codemode.exe'
    $mid = 'https://release-assets.githubusercontent.com/hop/install.ps1'
    $end = 'https://objects.githubusercontent.com/rel/install.ps1'
    $f.RedirectMap[(Get-AssetUrl '0.1.0' 'install.ps1')] = $mid
    $f.RedirectMap[$mid] = $end
    $f.UrlMap[$end] = Member $dir 'install.ps1'
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 0 (Out-All)
    Assert-Bin $c $h 'followed redirects'
    Assert-Eq @($f.Urls).Count 8 'five asset requests plus three extra hops'
    Assert-True (@($f.Urls) -contains $obj) 'the redirect target was requested'
    Assert-True (@($f.Urls) -contains $end) 'the second hop target was requested'
}

foreach ($case in @(
    @('another host', 'https://evil.example/codemode-gateway.exe'),
    @('a look-alike host', 'https://objects.githubusercontent.com.evil.example/x'),
    @('http', 'http://objects.githubusercontent.com/x'),
    @('a relative Location', '/releases/x'),
    @('a relative path Location', 'x/y'),
    @('an empty Location', ''),
    @('a malformed Location', 'https://'),
    @('user info', 'https://user@objects.githubusercontent.com/x'),
    @('another port', 'https://objects.githubusercontent.com:8443/x'))) {
    Row ('redirect: ' + $case[0] + ' is refused with exit 5 and no further request is made') {
        $c = New-Case
        [void](Setup-Online $c '0.1.0')
        $f = $script:Fx
        $first = Get-AssetUrl '0.1.0' 'codemode-gateway.exe'
        $f.RedirectMap[$first] = $case[1]
        if ($case[1].Length -gt 0) { $f.UrlMap[$case[1]] = Member (Get-AssetDir $c '0.1.0') 'codemode-gateway.exe' }
        $code = $null
        try { Save-Remote $first (Member $c.Dir 'x.bin') } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
        Assert-Eq $code 5 'verification-failed class'
        Assert-Eq @($f.Urls).Count 1 'only the first request'
        Assert-Eq $f.Urls[0] $first 'the first request'
        Assert-True (-not (Test-Path -LiteralPath (Member $c.Dir 'x.bin'))) 'nothing was written'
        $f.Urls = @()
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 5 (Out-All)
        Assert-Gone $c @('bin', 'staging', 'install.ps1')
        Assert-Eq @($f.CoreCalls).Count 0 'no core run'
        Assert-Eq @($f.Urls).Count 1 'the install stopped at the first refused hop'
    }
}

Row 'redirect: five redirects are followed, a sixth is refused and no seventh request is made' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    $f = $script:Fx
    $first = Get-AssetUrl '0.1.0' 'codemode-gateway.exe'
    $hops = @(1..6 | ForEach-Object { 'https://objects.githubusercontent.com/hop' + $_ })
    $f.RedirectMap[$first] = $hops[0]
    for ($i = 0; $i -lt 5; $i++) { $f.RedirectMap[$hops[$i]] = $hops[$i + 1] }
    # Five redirects reach hop5, which answers 200.
    $f.RedirectMap.Remove($hops[4])
    $f.UrlMap[$hops[4]] = Member (Get-AssetDir $c '0.1.0') 'codemode-gateway.exe'
    $dest = Member $c.Dir 'five.bin'
    Save-Remote $first $dest
    Assert-Eq @($f.Urls).Count 6 'the first request and five followed redirects'
    Assert-True ([IO.File]::Exists($dest)) 'the file arrived'
    # Six redirects: the answer of hop5 is a sixth redirect and is refused.
    $f.Urls = @()
    $f.UrlMap.Remove($hops[4])
    $f.RedirectMap[$hops[4]] = $hops[5]
    $f.UrlMap[$hops[5]] = Member (Get-AssetDir $c '0.1.0') 'codemode-gateway.exe'
    $code = $null
    try { Save-Remote $first (Member $c.Dir 'six.bin') } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
    Assert-Eq $code 5 'verification-failed class'
    Assert-Eq @($f.Urls).Count 6 'six requests and no seventh'
    Assert-True (-not (@($f.Urls) -contains $hops[5])) 'the sixth redirect target was never requested'
    # A redirect loop ends the same way.
    $f.Urls = @()
    $f.RedirectMap[$first] = $first
    $code = $null
    try { Save-Remote $first (Member $c.Dir 'loop.bin') } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
    Assert-Eq $code 5 'a loop on an allowed host ends at the hop limit'
    Assert-Eq @($f.Urls).Count 6 'six requests and no seventh'
}

Row 'redirect: the latest-release API answer is checked the same way' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    $f = $script:Fx
    $api = 'https://api.github.com/repos/' + $script:Owner + '/' + $script:Repo + '/releases/latest'
    $f.RedirectMap[$api] = 'https://evil.example/latest'
    Assert-Eq (Run-Install $c @{}) 5 (Out-All)
    Assert-Eq @($f.Urls).Count 1 'one request'
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
}

Row 'caps: Copy-StreamCapped stops above the cap and passes at the cap' {
    $in = New-Object System.IO.MemoryStream (,([byte[]](1..10)))
    $out = New-Object System.IO.MemoryStream
    Assert-Eq (Copy-StreamCapped $in $out 10) 10 'at the cap'
    $in = New-Object System.IO.MemoryStream (,([byte[]](1..10)))
    $code = $null
    try { [void](Copy-StreamCapped $in (New-Object System.IO.MemoryStream) 9) } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
    Assert-Eq $code 5 'above the cap'
}

Row 'args: ConvertTo-ArgText quotes spaces, quotes and trailing backslashes' {
    Assert-Eq (ConvertTo-ArgText 'plain') 'plain' 'plain'
    Assert-Eq (ConvertTo-ArgText 'a b') '"a b"' 'space'
    Assert-Eq (ConvertTo-ArgText '') '""' 'empty'
    Assert-Eq (ConvertTo-ArgText 'a"b') '"a\"b"' 'quote'
    Assert-Eq (ConvertTo-ArgText 'a b\') '"a b\\"' 'trailing backslash'
}

# ==== Installer: happy path ==============================================================================================

Row 'happy: a fresh Install of the latest release places bin and install.ps1 and runs setup' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $code = Run-Install $c @{}
    $f = $script:Fx
    Assert-Eq $code 0 (Out-All)
    Assert-Bin $c $h 'fresh'
    Assert-Eq @($f.SetupCalls).Count 1 'setup ran once'
    Assert-Eq $f.SetupCalls[0] (Member (Member $c.Root 'bin') 'codemode-gateway.exe') 'setup ran the installed gateway'
    Assert-Eq @($f.CoreCalls).Count 1 'staged core ran once'
    Assert-Eq $f.CoreCalls[0] (Member (Member (Member $c.Root 'staging') 'bin') 'codemode.exe') 'the core ran from staging'
    Assert-True (Test-Entry (Member $c.Root 'settings.json')) 'setup wrote the default settings'
    Assert-Gone $c @('staging', 'bin.old', 'install.ps1.old', 'install.ps1.new', 'expected-version')
    Assert-Eq @($f.Urls).Count 6 'one API request and five asset requests'
    foreach ($u in $f.Urls) { Assert-True (Test-AllowedUrl $u) ('allowed URL ' + $u) }
    Assert-Eq @($f.GhCalls).Count 4 'gh verified the four payloads'
    foreach ($g in $f.GhCalls) {
        Assert-Eq $g[1] ($script:Owner + '/' + $script:Repo) 'gh --repo value'
        Assert-Eq $g[2] $script:SignerWorkflow 'gh --signer-workflow value'
    }
    Assert-LockFree $c
}

Row 'happy: a second Install of the same version is a no-op' {
    $c = New-Case
    $h = Install-Version $c '0.1.0'
    $before = Get-Snapshot $c.Root
    $code = Run-Install $c @{ Version = 'v0.1.0' }
    $f = $script:Fx
    Assert-Eq $code 0 (Out-All)
    Assert-Eq (Get-Snapshot $c.Root) $before 'nothing changed'
    Assert-Eq @($f.Urls).Count 0 'no download'
    Assert-Eq @($f.SetupCalls).Count 0 'no setup'
    Assert-Has (Out-All) 'already installed' 'message'
}

Row 'happy: Update replaces a different version and keeps the settings file' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [IO.File]::WriteAllText((Member $c.Root 'settings.json'), 'user settings')
    $h2 = Setup-Online $c '0.2.0'
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-Eq $code 0 (Out-All)
    Assert-Bin $c $h2 'updated'
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'settings.json'))) 'user settings' 'settings kept'
    Assert-Gone $c @('staging', 'bin.old', 'install.ps1.old', 'install.ps1.new')
    Assert-Eq @($script:Fx.SetupCalls).Count 1 'setup ran'
}

Row 'happy: Update of the same version reinstalls it' {
    $c = New-Case
    $h = Install-Version $c '0.1.0'
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.1.0' }
    Assert-Eq $code 0 (Out-All)
    Assert-Bin $c $h 'reinstalled'
    Assert-Eq @($script:Fx.SetupCalls).Count 1 'setup ran again'
}

Row 'happy: -ReleaseJson with url entries anchors on its hashes and does not run gh' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $json = New-ReleaseJson $c '0.1.0' 'url' $h $c.Json
    $code = Run-Install $c @{ ReleaseJson = $json }
    $f = $script:Fx
    Assert-Eq $code 0 (Out-All)
    Assert-Bin $c $h 'release.json install'
    Assert-Eq @($f.GhCalls).Count 0 'gh not run'
    Assert-Eq @($f.Urls).Count 5 'four payloads and SHA256SUMS'
    Assert-True (-not (@($f.Urls) -contains ('https://api.github.com/repos/' + $script:Owner + '/' + $script:Repo + '/releases/latest'))) 'no API request'
}

Row 'happy: -ReleaseJson with path entries (smoke copy) copies the files and makes no request' {
    $c = New-Case
    $h = New-Assets (Get-AssetDir $c '0.1.0') '0.1.0'
    $json = New-ReleaseJson $c '0.1.0' 'path' $h $c.Json
    $code = Run-Install $c @{ ReleaseJson = $json }
    $f = $script:Fx
    Assert-Eq $code 0 (Out-All)
    Assert-Bin $c $h 'path install'
    Assert-Eq @($f.Urls).Count 0 'no network'
    Assert-Eq @($f.GhCalls).Count 0 'gh not run'
}

Row 'happy: the installer never writes expected-version (only the hook does)' {
    $c = New-Case
    [void][IO.Directory]::CreateDirectory($c.Root)
    [IO.File]::WriteAllText((Member $c.Root 'expected-version'), ('0.0.1' + $script:LF))
    [void](Install-Version $c '0.1.0')
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'expected-version'))) ('0.0.1' + $script:LF) 'stale file untouched'
    $c2 = New-Case
    [void](Install-Version $c2 '0.1.0')
    Assert-Gone $c2 @('expected-version')
}

# ==== Installer: usage ===================================================================================================

Row 'usage: bad parameters exit 2 and create nothing' {
    $cases = @(
        @{ Action = 'Bogus' }, @{ Version = 'v1' }, @{ Version = '0.1.0' }, @{ Action = 'Install'; Purge = $true },
        @{ Action = 'Uninstall'; Version = 'v0.1.0' }, @{ Action = 'Uninstall'; NoProvenance = $true }
    )
    foreach ($p in $cases) {
        $c = New-Case
        Assert-Eq (Run-Install $c $p) 2 (($p.Keys -join ',') + ' ' + (Out-All))
        Assert-True (-not (Test-Entry $c.Root)) 'the root was not created'
    }
    $c = New-Case
    Assert-Eq (Invoke-Installer -Root 'relative\root') 2 'relative root'
}

Row 'usage: -Version that differs from the -ReleaseJson version exits 2' {
    $c = New-Case
    $h = New-Assets (Get-AssetDir $c '0.1.0') '0.1.0'
    $json = New-ReleaseJson $c '0.1.0' 'path' $h $c.Json
    Assert-Eq (Run-Install $c @{ ReleaseJson = $json; Version = 'v0.2.0' }) 2 (Out-All)
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
}

Row 'usage: an undeclared argument to Invoke-Installer (unknown switch or extra positional) is exit 2 before any action, value not printed' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    $before = Get-Snapshot $c.Root
    $code = Invoke-Installer -Root $c.Root -Action Uninstall -Bogus 'CANARY_ARG_5521'
    Assert-Eq $code 2 (Out-All)
    Assert-Has (Out-All) 'usage' 'the fixed usage line'
    Assert-Lacks (Out-All) 'CANARY_ARG_5521' 'the value is never printed'
    Assert-Eq (Get-Snapshot $c.Root) $before 'installed tree unchanged'
    $script:Fx.Out = @(); $script:Fx.Err = @()
    $code = Invoke-Installer $c.Root 'Uninstall' '' '' 'CANARY_ARG_5522'
    Assert-Eq $code 2 (Out-All)
    Assert-Lacks (Out-All) 'CANARY_ARG_5522' 'the value is never printed'
    Assert-Eq (Get-Snapshot $c.Root) $before 'installed tree unchanged (extra positional)'
    $fresh = New-Case
    Assert-Eq (Invoke-Installer -Root $fresh.Root -Nope) 2 'unknown switch on a fresh root'
    Assert-True (-not (Test-Entry $fresh.Root)) 'the root was not created'
}

# ==== Installer: verification ============================================================================================

function Assert-Untouched($c, [string]$Before, [string]$Msg) {
    Assert-Eq (Get-Snapshot $c.Root) $Before ($Msg + ' root unchanged')
}

foreach ($name in @('codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe', 'install.ps1')) {
    Row ('verify: a flipped byte in ' + $name + ' is exit 5 and nothing is swapped') {
        $c = New-Case
        [void](Setup-Online $c '0.1.0')
        $dir = Get-AssetDir $c '0.1.0'
        $bytes = [IO.File]::ReadAllBytes((Member $dir $name))
        $bytes[0] = [byte]($bytes[0] -bxor 1)
        $bad = Member $c.Dir ('bad-' + $name)
        [IO.File]::WriteAllBytes($bad, $bytes)
        $script:Fx.UrlMap[(Get-AssetUrl '0.1.0' $name)] = $bad
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 5 (Out-All)
        Assert-Gone $c @('bin', 'staging', 'install.ps1', 'bin.old')
        Assert-Eq @($script:Fx.SetupCalls).Count 0 'no setup'
        Assert-Eq @($script:Fx.CoreCalls).Count 0 'no core run'
    }
}

Row 'verify: a flipped byte during an Update leaves the installed build as it was' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    [void](Setup-Online $c '0.2.0')
    $dir = Get-AssetDir $c '0.2.0'
    $bytes = [IO.File]::ReadAllBytes((Member $dir 'codemode-worker.exe'))
    $bytes[1] = [byte]($bytes[1] -bxor 1)
    $bad = Member $c.Dir 'bad-worker'
    [IO.File]::WriteAllBytes($bad, $bytes)
    $script:Fx.UrlMap[(Get-AssetUrl '0.2.0' 'codemode-worker.exe')] = $bad
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 5 (Out-All)
    Assert-Untouched $c $before 'after a failed check'
}

function Test-SumsVariant([string]$Label, [scriptblock]$Mutate) {
    Row ('verify: SHA256SUMS ' + $Label + ' is exit 5, bin untouched, staging removed') {
        $c = New-Case
        $h = Setup-Online $c '0.1.0'
        $dir = Get-AssetDir $c '0.1.0'
        & $Mutate $dir $h
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 5 (Out-All)
        Assert-Gone $c @('bin', 'staging', 'install.ps1')
        Assert-Eq @($script:Fx.CoreCalls).Count 0 'no core run'
    }
}
function Get-SumsLines([string]$Dir) { return @([IO.File]::ReadAllText((Member $Dir 'SHA256SUMS')).Split([char]10) | Where-Object { $_.Length -gt 0 }) }
function Set-SumsLines([string]$Dir, [string[]]$Lines) { [IO.File]::WriteAllText((Member $Dir 'SHA256SUMS'), (($Lines -join $script:LF) + $script:LF)) }

Test-SumsVariant 'with an extra line' { param($d, $h) Set-SumsLines $d ((Get-SumsLines $d) + @(('0' * 64) + ' *other.exe')) }
Test-SumsVariant 'with a line for SHA256SUMS itself' { param($d, $h) Set-SumsLines $d ((Get-SumsLines $d) + @(('0' * 64) + ' *SHA256SUMS')) }
Test-SumsVariant 'with a missing line' { param($d, $h) Set-SumsLines $d (@(Get-SumsLines $d)[0..2]) }
Test-SumsVariant 'with a duplicate line' { param($d, $h) Set-SumsLines $d ((Get-SumsLines $d) + @((Get-SumsLines $d)[0])) }
Test-SumsVariant 'with an uppercase hash' { param($d, $h) $l = @(Get-SumsLines $d); $l[0] = $l[0].ToUpperInvariant().Replace(' *CODEMODE', ' *codemode'); Set-SumsLines $d $l }
Test-SumsVariant 'with a text-mode separator (two spaces)' { param($d, $h) $l = @(Get-SumsLines $d); $l[1] = $l[1].Replace(' *', '  '); Set-SumsLines $d $l }
Test-SumsVariant 'with a short hash' { param($d, $h) $l = @(Get-SumsLines $d); $l[2] = $l[2].Substring(1); Set-SumsLines $d $l }
Test-SumsVariant 'with a blank line in the middle' { param($d, $h) $l = @(Get-SumsLines $d); Set-SumsLines $d @($l[0], '', $l[1], $l[2], $l[3]) }
Test-SumsVariant 'with trailing spaces' { param($d, $h) $l = @(Get-SumsLines $d); $l[3] = $l[3] + ' '; Set-SumsLines $d $l }
Test-SumsVariant 'with a non-ASCII byte' { param($d, $h) $b = [IO.File]::ReadAllBytes((Member $d 'SHA256SUMS')); $b[0] = 0xC3; [IO.File]::WriteAllBytes((Member $d 'SHA256SUMS'), $b) }
Test-SumsVariant 'that is empty' { param($d, $h) [IO.File]::WriteAllBytes((Member $d 'SHA256SUMS'), [byte[]]@()) }
Test-SumsVariant 'whose hash line disagrees with the file' { param($d, $h) $l = @(Get-SumsLines $d); $l[0] = ('0' * 64) + ' *codemode-gateway.exe'; Set-SumsLines $d $l }

Row 'verify: SHA256SUMS with CRLF line ends and no final newline is accepted' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $dir = Get-AssetDir $c '0.1.0'
    [IO.File]::WriteAllText((Member $dir 'SHA256SUMS'), ((Get-SumsLines $dir) -join ($script:CR + $script:LF)))
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 0 (Out-All)
}

Row 'verify: an oversize download is exit 5 and nothing is swapped' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    $saved = $script:MaxFileBytes
    try {
        $script:MaxFileBytes = 1024
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 5 (Out-All)
    } finally {
        $script:MaxFileBytes = $saved
    }
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
    Assert-Has (Out-All) 'oversize' 'closed identifier'
}

Row 'verify: an oversize local file (smoke copy) is exit 5' {
    $c = New-Case
    $h = New-Assets (Get-AssetDir $c '0.1.0') '0.1.0'
    $json = New-ReleaseJson $c '0.1.0' 'path' $h $c.Json
    $saved = $script:MaxFileBytes
    try {
        $script:MaxFileBytes = 1024
        Assert-Eq (Run-Install $c @{ ReleaseJson = $json }) 5 (Out-All)
    } finally {
        $script:MaxFileBytes = $saved
    }
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
}

foreach ($case in @(@('gh failing', 1), @('gh too old (unknown command)', 2), @('gh not logged in', 4))) {
    Row ('verify: ' + $case[0] + ' is exit 5 with the fixed message, bin untouched') {
        $c = New-Case
        [void](Setup-Online $c '0.1.0')
        $script:Fx.GhExit = $case[1]
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 5 (Out-All)
        Assert-Has (Out-All) 'gh auth login' 'message'
        Assert-Has (Out-All) '-NoProvenance' 'message'
        Assert-Gone $c @('bin', 'staging', 'install.ps1')
        Assert-Eq @($script:Fx.CoreCalls).Count 0 'no core run'
        Assert-Eq @($script:Fx.GhCalls).Count 1 'stopped at the first failure'
    }
}

Row 'verify: no gh prints the notice and continues on the hashes' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $script:Fx.GhPath = $null
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 0 (Out-All)
    Assert-Has (Out-All) 'provenance NOT verified' 'notice'
    Assert-Has (Out-All) 'gh attestation verify' 'how to verify'
    Assert-Bin $c $h 'installed on hashes'
}

Row 'verify: -NoProvenance is printed, gh is not run, hashes still apply' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0'; NoProvenance = $true }) 0 (Out-All)
    Assert-Has (Out-All) '-NoProvenance' 'printed'
    Assert-Eq @($script:Fx.GhCalls).Count 0 'gh not run'
    $c2 = New-Case
    [void](Setup-Online $c2 '0.1.0')
    $dir = Get-AssetDir $c2 '0.1.0'
    Set-SumsLines $dir @((Get-SumsLines $dir)[0..2])
    Assert-Eq (Run-Install $c2 @{ Version = 'v0.1.0'; NoProvenance = $true }) 5 'hashes still checked'
}

Row 'verify: a -ReleaseJson hash that differs from the file is exit 5 (url and path forms)' {
    foreach ($kind in @('url', 'path')) {
        $c = New-Case
        $h = Setup-Online $c '0.1.0'
        $bad = @{}
        foreach ($k in $h.Keys) { $bad[$k] = $h[$k] }
        $bad['codemode.exe'] = ('0' * 64)
        $json = New-ReleaseJson $c '0.1.0' $kind $bad $c.Json
        Assert-Eq (Run-Install $c @{ ReleaseJson = $json }) 5 ($kind + ' ' + (Out-All))
        Assert-Gone $c @('bin', 'staging', 'install.ps1')
    }
}

Row 'verify: a SHA256SUMS that disagrees with -ReleaseJson is exit 5' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $dir = Get-AssetDir $c '0.1.0'
    $other = @{}
    foreach ($k in $h.Keys) { $other[$k] = $h[$k] }
    $other['codemode-worker.exe'] = ('1' * 64)
    Write-Sums $dir $other
    $json = New-ReleaseJson $c '0.1.0' 'url' $h $c.Json
    Assert-Eq (Run-Install $c @{ ReleaseJson = $json }) 5 (Out-All)
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
}

Row 'verify: a malformed -ReleaseJson is exit 5 and a missing one exit 1; nothing is touched' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $good = New-ReleaseJson $c '0.1.0' 'url' $h $c.Json
    $text = [IO.File]::ReadAllText($good)
    $variants = @{
        'not JSON' = 'nope'
        'extra top-level member' = $text.Replace('"version"', '"extra": 1, "version"')
        'uppercase hash' = $text -replace '"sha256":\s*"([0-9a-f])', '"sha256": "X$1'
        'wrong url host' = $text.Replace('https://github.com/', 'https://example.invalid/')
        'version without three parts' = $text -replace '"version":\s*"0\.1\.0"', '"version": "0.1"'
        'a missing asset' = $text.Replace('"codemode-worker.exe"', '"codemode-other.exe"')
    }
    foreach ($k in $variants.Keys) {
        [IO.File]::WriteAllText($c.Json, $variants[$k])
        $before = Get-Snapshot $c.Root
        Assert-Eq (Run-Install $c @{ ReleaseJson = $c.Json }) 5 $k
        Assert-Gone $c @('bin', 'staging', 'install.ps1')
    }
    $entry = '"path": "relative\\codemode.exe"'
    $mixed = $text -replace '"url":\s*"[^"]*codemode\.exe"', $entry
    [IO.File]::WriteAllText($c.Json, $mixed)
    Assert-Eq (Run-Install $c @{ ReleaseJson = $c.Json }) 5 'mixed url and relative path'
    Assert-Eq (Run-Install $c @{ ReleaseJson = (Member $c.Dir 'absent.json') }) 1 'missing file'
    Assert-Eq @($script:Fx.Urls).Count 0 'no request for a malformed anchor'
}

# ==== Installer: refusals and rollback ===================================================================================

Row 'refuse: a refused staged osCheck (precheck) is exit 3 with the readable sentence; nothing is swapped' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    $script:Fx.CoreOut = '{"osCheck":{"precheck":"os_too_old","probe":"skipped","hint":null}}'
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 3 (Out-All)
    Assert-Has (Out-All) 'Windows 11 24H2 or later on x64 is required' 'sentence'
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
    Assert-Eq @($script:Fx.SetupCalls).Count 0 'no setup'
}

Row 'refuse: a refused staged osCheck (probe with hint) is exit 3 and the installed build stays' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    [void](Setup-Online $c '0.2.0')
    $script:Fx.CoreOut = '{"osCheck":{"precheck":null,"probe":"MissingCapability","hint":"install_latest_cumulative_update"}}'
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 3 (Out-All)
    Assert-Has (Out-All) 'cumulative update' 'hint'
    Assert-Eq (Get-Snapshot $c.Root) $before 'root unchanged'
}

foreach ($case in @(
    @('an unstartable staged core', 'throw', ''),
    @('a staged core with a non-JSON reply', 'ok', 'not json at all'),
    @('a staged core reply without osCheck', 'ok', '{"version":"0.1.0"}'),
    @('a staged core reply with an incomplete osCheck', 'ok', '{"osCheck":{"precheck":null}}'))) {
    Row ('refuse: ' + $case[0] + ' is exit 3 core_not_runnable; nothing is swapped') {
        $c = New-Case
        [void](Setup-Online $c '0.1.0')
        if ($case[1] -eq 'throw') { $script:Fx.CoreThrow = $true } else { $script:Fx.CoreOut = $case[2] }
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 3 (Out-All)
        Assert-Has (Out-All) 'core_not_runnable' 'closed identifier'
        Assert-Gone $c @('bin', 'staging', 'install.ps1')
    }
}

foreach ($case in @(
    @('a hint of a wrong type', '{"osCheck":{"precheck":null,"probe":"ready","hint":5}}'),
    @('a hint that is an array', '{"osCheck":{"precheck":null,"probe":"ready","hint":["install_latest_cumulative_update"]}}'),
    @('an unregistered hint name with a canary', '{"osCheck":{"precheck":null,"probe":"ready","hint":"CANARY_HINT_7731"}}'),
    @('an unregistered precheck with a canary', '{"osCheck":{"precheck":"CANARY_PRE_7731","probe":"skipped","hint":null}}'),
    @('an unregistered probe with a canary', '{"osCheck":{"precheck":null,"probe":"CANARY_PROBE_7731","hint":null}}'),
    @('a precheck of a wrong type', '{"osCheck":{"precheck":7,"probe":"skipped","hint":null}}'),
    @('a null probe', '{"osCheck":{"precheck":null,"probe":null,"hint":null}}'),
    @('a probe of a wrong type', '{"osCheck":{"precheck":null,"probe":["ready"],"hint":null}}'),
    @('a registered name in another case', '{"osCheck":{"precheck":null,"probe":"missingcapability","hint":null}}'),
    @('a missing hint member', '{"osCheck":{"precheck":null,"probe":"ready"}}'),
    @('an osCheck that is not an object', '{"osCheck":"CANARY_OS_7731"}'))) {
    Row ('refuse: ' + $case[0] + ' is a bad response (exit 3 core_not_runnable), nothing is swapped and no value is echoed') {
        $c = New-Case
        [void](Setup-Online $c '0.1.0')
        $script:Fx.CoreOut = $case[1]
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 3 (Out-All)
        Assert-Has (Out-All) 'core_not_runnable' 'closed identifier'
        Assert-Lacks (Out-All) 'CANARY' 'no value of the reply is echoed'
        Assert-Gone $c @('bin', 'staging', 'install.ps1')
        Assert-Eq @($script:Fx.SetupCalls).Count 0 'no setup'
    }
}

Row 'refuse: a precheck refusal that also carries the hint prints the sentence and the hint, exit 3, nothing swapped' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    $script:Fx.CoreOut = '{"osCheck":{"precheck":"arch_not_x64","probe":"skipped","hint":"install_latest_cumulative_update"}}'
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 3 (Out-All)
    Assert-Has (Out-All) 'Windows 11 24H2 or later on x64 is required' 'sentence'
    Assert-Has (Out-All) 'cumulative update' 'the hint is printed'
    Assert-Has (Out-All) 'os_refused: arch_not_x64' 'closed name'
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
    Assert-Eq @($script:Fx.SetupCalls).Count 0 'no setup'
}

Row 'refuse: a doctor reply that is refused overall for lock or state-root reasons but has a ready osCheck does not refuse the install' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $script:Fx.CoreOut = '{"verdict":"refused","refusal":"run_lock","osCheck":{"precheck":null,"probe":"ready","hint":null}}'
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 0 (Out-All)
    Assert-Bin $c $h 'installed'
}

Row 'refuse: a process running from bin is exit 4, prints name and ID, and precedes recovery and any download' {
    $c = New-Case
    [void][IO.Directory]::CreateDirectory($c.Root)
    [IO.File]::WriteAllText((Member $c.Root 'install.lock'), '')
    [void][IO.Directory]::CreateDirectory((Member $c.Root 'bin.old'))
    [IO.File]::WriteAllText((Member (Member $c.Root 'bin.old') 'codemode-gateway.exe'), ('stub codemode-gateway.exe 0.0.9' + $script:LF))
    [void][IO.Directory]::CreateDirectory((Member (Member $c.Root 'staging') 'bin'))
    [void](Setup-Online $c '0.1.0')
    $script:Fx.Procs = @([pscustomobject]@{ Name = 'codemode-gateway.exe'; Id = 4242 })
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 4 (Out-All)
    Assert-Has (Out-All) 'codemode-gateway.exe (4242)' 'name and id'
    Assert-Has (Out-All) 'close those Host sessions' 'advice'
    Assert-Eq (Get-Snapshot $c.Root) ($before) 'no recovery happened'
    Assert-Eq @($script:Fx.Urls).Count 0 'no download'
}

Row 'rollback: a failed second rename reverts the first; the old build and script are back' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [IO.File]::WriteAllText((Member $c.Root 'settings.json'), 'user settings')
    [void](Setup-Online $c '0.2.0')
    $script:Fx.Hooks['before-bin-new'] = { throw 'injected rename failure' }
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-Eq $code 1 (Out-All)
    Assert-Bin $c $h1 'restored'
    Assert-Gone $c @('bin.old', 'staging', 'install.ps1.old', 'install.ps1.new')
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'settings.json'))) 'user settings' 'settings kept'
    Assert-Has (Out-All) 'rolled back' 'report'
}

foreach ($ec in @(1, 2, 3, 9)) {
    Row ('rollback: setup exiting ' + $ec + ' restores bin and install.ps1 and exits with that code (9 maps to 1)') {
        $c = New-Case
        $h1 = Install-Version $c '0.1.0'
        [IO.File]::WriteAllText((Member $c.Root 'settings.json'), 'user settings')
        [void](Setup-Online $c '0.2.0')
        $script:Fx.SetupExit = $ec
        $want = $ec
        if ($ec -gt 5) { $want = 1 }
        Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) $want (Out-All)
        Assert-Bin $c $h1 'restored'
        Assert-Gone $c @('bin.old', 'staging', 'install.ps1.old')
        Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'settings.json'))) 'user settings' 'settings kept'
    }
}

# A step whose child cannot be confirmed stopped (NotReaped) ends the run with the fixed exit 3 and takes no destructive step:
# no rollback, no staging removal, no swap back; whatever the step left is kept for the next run. Nothing the child said is echoed.
function Assert-NotReapedStop($c, [int]$Code) {
    Assert-Eq $Code 3 (Out-All)
    $all = Out-All
    Assert-Has $all 'child_not_reaped' 'the fixed identifier'
    Assert-Has $all 'a child process could not be confirmed stopped' 'the fixed sentence'
    Assert-Lacks $all 'LEAK' 'nothing of the child is echoed'
    Assert-Lacks $all 'rolled back' 'no rollback'
    Assert-Lacks $all 'rollback incomplete' 'no rollback'
}

Row 'not reaped: setup NotReaped keeps the swapped tree exactly as it was (no rollback, no staging removal), exit 3, nothing echoed' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [IO.File]::WriteAllText((Member $c.Root 'settings.json'), 'user settings')
    [void](Setup-Online $c '0.2.0')
    $script:Fx.SetupNotReaped = $true
    $script:Fx.Hooks['before-setup'] = { $script:Fx['AtSetup'] = (Get-Snapshot $script:tc.Root) }
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-NotReapedStop $c $code
    Assert-True ([IO.File]::Exists((Member $c.Root 'child-not-reaped'))) 'the guard created before setup was left in place'
    [IO.File]::Delete((Member $c.Root 'child-not-reaped'))
    Assert-Eq (Get-Snapshot $c.Root) $script:Fx['AtSetup'] 'apart from the guard the tree is as it was when setup started'
    Assert-True (Test-Entry (Member $c.Root 'bin.old')) 'bin.old kept'
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'staging kept'
    Assert-True (Test-Entry (Member $c.Root 'install.ps1.old')) 'install.ps1.old kept'
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'settings.json'))) 'user settings' 'settings kept'
    Assert-LockFree $c
}

Row 'not reaped: staged core NotReaped keeps staging and the installed build, exit 3, nothing echoed' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [void](Setup-Online $c '0.2.0')
    $script:Fx.CoreNotReaped = $true
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-NotReapedStop $c $code
    Assert-Bin $c $h1 'installed build untouched'
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'staging kept'
    Assert-Gone $c @('bin.old', 'install.ps1.old')
    Assert-LockFree $c
}

Row 'not reaped: gh verify NotReaped keeps staging and the installed build, exit 3, no further gh call' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [void](Setup-Online $c '0.2.0')
    $script:Fx.GhNotReaped = $true
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-NotReapedStop $c $code
    Assert-Eq @($script:Fx.GhCalls).Count 1 'the run stopped at the first gh call'
    Assert-Eq @($script:Fx.CoreCalls).Count 0 'the staged core was not run'
    Assert-Bin $c $h1 'installed build untouched'
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'staging kept'
    Assert-LockFree $c
}

Row 'not reaped: the real Get-InstalledVersion stops with exit 3 on a NotReaped version probe instead of answering missing' {
    $c = New-Case
    $bin = Member $c.Root 'bin'
    [void][IO.Directory]::CreateDirectory($bin)
    [IO.File]::WriteAllText((Member $bin 'codemode-gateway.exe'), 'stub')
    function Invoke-Native([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        return @{ Exit = -1; Out = ''; Err = ''; NotReaped = $true }
    }
    $code = $null
    $script:HeldRoot = $c.Root
    try { [void](& $script:RealInstalledVersion $bin) } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' } finally { $script:HeldRoot = $null }
    Assert-Eq $code 3 'exit 3'
    Assert-True ([IO.File]::Exists((Member $c.Root 'child-not-reaped'))) 'the guard was left in place'
    Assert-Has (Out-All) 'could not be confirmed stopped' 'the fixed sentence'
    Assert-True (Test-Entry (Member $bin 'codemode-gateway.exe')) 'nothing deleted'
}

# ---- In-flight guard of a child (child-not-reaped) --------------------------------------------------------------------
# The installer creates the guard before every child and deletes it after a confirmed reap. After a NotReaped stop the guard is in the root and every later action (Install, Update, Uninstall, Purge) refuses with the
# fixed exit 3 before it reads or changes anything else: the tree is byte-identical and no network, gh, core, setup, process
# listing or prompt call happens. Nothing of the child (LEAK_*) is ever echoed.
function Assert-MarkerBlocksActions($c) {
    $marker = Member $c.Root 'child-not-reaped'
    Assert-True ([IO.File]::Exists($marker)) 'the guard file is in place'
    Assert-Eq ([IO.File]::ReadAllText($marker)) ($script:NotReapedMarkerText + $script:LF) 'the fixed marker line'
    Assert-Lacks (Out-All) 'LEAK_' 'nothing of the child is echoed by the failing run'
    $snap = Get-Snapshot $c.Root
    $runs = @(
        @{ Action = 'Install'; Version = 'v0.2.0' },
        @{ Action = 'Update'; Version = 'v0.2.0' },
        @{ Action = 'Uninstall' },
        @{ Action = 'Uninstall'; Purge = $true; Yes = $true })
    foreach ($run in $runs) {
        $label = [string]$run.Action
        if ($run.ContainsKey('Purge')) { $label += ' -Purge' }
        Clear-Calls
        $code = Run-Install $c $run
        $all = Out-All
        Assert-Eq $code 3 ($label + ' :: ' + $all)
        Assert-Has $all 'child_not_reaped' ($label + ' fixed identifier')
        Assert-Has $all 'close Host sessions or restart Windows, then delete the file child-not-reaped' ($label + ' fixed user line')
        Assert-Lacks $all 'LEAK_' ($label + ' nothing of the child is echoed')
        Assert-Lacks $all $c.Root ($label + ' no path value')
        Assert-Eq (Get-Snapshot $c.Root) $snap ($label + ' left staging, bin, bin.old, install.ps1(.old) and settings byte-identical')
        Assert-Eq $script:Fx.ProcCalls 0 ($label + ' refused before the running-image check')
        Assert-Eq $script:Fx.ConfirmCalls 0 ($label + ' refused before any prompt')
        Assert-Eq @($script:Fx.Urls).Count 0 ($label + ' no download')
        Assert-Eq @($script:Fx.GhCalls).Count 0 ($label + ' no gh call')
        Assert-Eq @($script:Fx.CoreCalls).Count 0 ($label + ' no staged core')
        Assert-Eq @($script:Fx.SetupCalls).Count 0 ($label + ' no setup')
        Assert-True ([IO.File]::Exists($marker)) ($label + ' the marker is never removed by an action')
        Assert-LockFree $c
    }
}

Row 'marker: a setup NotReaped stop leaves the guard child-not-reaped; Install, Update, Uninstall and Purge then refuse with exit 3 and leave the tree byte-identical' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [IO.File]::WriteAllText((Member $c.Root 'settings.json'), 'user settings')
    [void](Setup-Online $c '0.2.0')
    $script:Fx.SetupNotReaped = $true
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-NotReapedStop $c $code
    Assert-True (Test-Entry (Member $c.Root 'bin.old')) 'bin.old kept'
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'staging kept'
    Assert-True (Test-Entry (Member $c.Root 'install.ps1.old')) 'install.ps1.old kept'
    Assert-MarkerBlocksActions $c
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'settings.json'))) 'user settings' 'settings kept'
}

Row 'marker: a staged-core NotReaped stop leaves only staging; a second Install keeps it, and after the marker is deleted by hand a normal run succeeds' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    $h2 = Setup-Online $c '0.2.0'
    $script:Fx.CoreNotReaped = $true
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-NotReapedStop $c $code
    Assert-Gone $c @('bin.old', 'install.ps1.old')
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'only staging remains'
    Assert-MarkerBlocksActions $c
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'the second runs did not delete staging'
    Assert-Bin $c $h1 'installed build untouched'
    $script:Fx.CoreNotReaped = $false
    [IO.File]::Delete((Member $c.Root 'child-not-reaped'))
    Clear-Calls
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 0 (Out-All)
    Assert-Bin $c $h2 'the normal run installed 0.2.0'
    Assert-Gone $c @('staging', 'bin.old', 'install.ps1.old', 'child-not-reaped')
}

Row 'marker: a gh NotReaped stop leaves only staging; a second Install keeps it, and after the marker is deleted by hand a normal run succeeds' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    $h2 = Setup-Online $c '0.2.0'
    $script:Fx.GhNotReaped = $true
    $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-NotReapedStop $c $code
    Assert-Eq @($script:Fx.GhCalls).Count 1 'the run stopped at the first gh call'
    Assert-Gone $c @('bin.old', 'install.ps1.old')
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'only staging remains'
    Assert-MarkerBlocksActions $c
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'the second runs did not delete staging'
    $script:Fx.GhNotReaped = $false
    [IO.File]::Delete((Member $c.Root 'child-not-reaped'))
    Clear-Calls
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 0 (Out-All)
    Assert-Bin $c $h2 'the normal run installed 0.2.0'
    Assert-Gone $c @('staging', 'bin.old', 'install.ps1.old', 'child-not-reaped')
}

Row 'marker: a NotReaped installed-version lookup leaves the guard and changes nothing else; the follow-up actions refuse' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    Populate-State $c
    function Get-InstalledVersion([string]$BinDir) { return (& $script:RealInstalledVersion $BinDir) }
    function Invoke-Native([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        return @{ Exit = -1; Out = 'LEAK_PROBE_OUT'; Err = 'LEAK_PROBE_ERR'; NotReaped = $true }
    }
    $before = Get-Snapshot $c.Root
    $code = Run-Install $c @{ Action = 'Install'; Version = 'v0.2.0' }
    Assert-NotReapedStop $c $code
    $marker = Member $c.Root 'child-not-reaped'
    Assert-True ([IO.File]::Exists($marker)) 'the guard was left in place inside the run'
    Assert-LockFree $c
    Assert-MarkerBlocksActions $c
    [IO.File]::Delete($marker)
    Assert-Eq (Get-Snapshot $c.Root) $before 'apart from the guard the tree is unchanged'
}

Row 'marker: a reparse point named child-not-reaped is refused like any named member (exit 1), nothing deleted' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    New-Junction (Member $c.Root 'child-not-reaped') $c.Outside
    try {
        $before = Get-Snapshot $c.Root
        foreach ($run in @(@{ Action = 'Update'; Version = 'v0.2.0' }, @{ Action = 'Uninstall' })) {
            Clear-Calls
            Assert-Eq (Run-Install $c $run) 1 (Out-All)
            Assert-Has (Out-All) 'reparse_refused' 'the fixed identifier'
            Assert-Eq (Get-Snapshot $c.Root) $before 'nothing was deleted'
            Assert-True ([IO.File]::Exists((Member $c.Outside 'sentinel.txt'))) 'the link target is untouched'
        }
    } finally {
        Remove-Links $c.Root
    }
}

# ---- The guard itself: create-new, in flight during every child, removed after a confirmed reap ------------------------------

function New-GuardBlocker($c, [string]$Kind) {
    $p = Member $c.Root 'child-not-reaped'
    if ($Kind -eq 'dir') { [void][IO.Directory]::CreateDirectory($p) } else { [IO.File]::WriteAllText($p, 'precious') }
}
function Remove-GuardBlocker($c, [string]$Kind) {
    $p = Member $c.Root 'child-not-reaped'
    if ($Kind -eq 'dir') { [IO.Directory]::Delete($p, $false) } else { [IO.File]::Delete($p) }
}
function Test-GuardText($c) {
    $p = Member $c.Root 'child-not-reaped'
    return ([IO.File]::Exists($p) -and (([IO.File]::ReadAllText($p)) -ceq ($script:NotReapedMarkerText + $script:LF)))
}
function Note-GuardSeen([string]$Site) {
    $script:Fx['Seen'] += ($Site + ':' + (Test-GuardText $script:tc))
}

Row 'guard: New-ChildGuard creates the fixed line create-new, never overwrites an existing file or opens a directory, and needs a held root' {
    $c = New-Case
    [void][IO.Directory]::CreateDirectory($c.Root)
    $marker = Member $c.Root 'child-not-reaped'
    $script:HeldRoot = $null
    try {
        $code = $null
        try { [void](New-ChildGuard) } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
        Assert-Eq $code 3 'no held root: the guard cannot be created'
        Assert-True (-not (Test-Entry $marker)) 'nothing was created'
        $script:HeldRoot = $c.Root
        $path = New-ChildGuard
        Assert-Eq $path $marker 'the exact path'
        Assert-True (Test-GuardText $c) 'the fixed ASCII line'
        $code = $null
        try { [void](New-ChildGuard) } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
        Assert-Eq $code 3 'an existing guard is not taken over'
        Assert-True (Test-GuardText $c) 'the existing file is unchanged'
        Remove-ChildGuard $path
        Assert-True (-not (Test-Entry $marker)) 'Remove-ChildGuard deleted our own file'
        [IO.File]::WriteAllText($marker, 'precious')
        $code = $null
        try { [void](New-ChildGuard) } catch { $code = Get-ExceptionData $_.Exception 'ExitCode' }
        Assert-Eq $code 3 'an existing foreign file is not overwritten'
        Assert-Eq ([IO.File]::ReadAllText($marker)) 'precious' 'content unchanged (create-new)'
        Assert-Lacks (Out-All) 'precious' 'nothing echoed'
        Assert-Lacks (Out-All) $c.Root 'no path echoed'
    } finally {
        $script:HeldRoot = $null
    }
}

Row 'guard: a guard that cannot be created (existing directory or file) starts no child at any call site, exits 3 with the fixed sentence, keeps the tree and overwrites nothing' {
    function Invoke-Native([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        $script:Fx['NativeCalls'] = [int]$script:Fx['NativeCalls'] + 1
        return @{ Exit = 0; Out = '0.1.0'; Err = ''; NotReaped = $false }
    }
    function Get-InstalledVersion([string]$BinDir) { return (& $script:RealInstalledVersion $BinDir) }
    function Get-ImageProcesses([string]$BinDir) {
        $f = $script:Fx
        $f.ProcCalls++
        if (($f['Armed'] -eq $true) -and ($f['Site'] -ne 'setup')) {
            New-GuardBlocker $script:tc $f['Kind']
            $f['AtInject'] = (Get-Snapshot $script:tc.Root)
        }
        return @()
    }
    foreach ($site in @('probe', 'gh', 'core', 'setup')) {
        foreach ($kind in @('dir', 'file')) {
            $label = $site + '/' + $kind
            $c = New-Case
            $h1 = Install-Version $c '0.1.0'
            [void](Setup-Online $c '0.2.0')
            $f = $script:Fx
            $f['Site'] = $site
            $f['Kind'] = $kind
            $f['Armed'] = $true
            $f['NativeCalls'] = 0
            $f.Hooks['before-setup'] = {
                New-GuardBlocker $script:tc $script:Fx['Kind']
                $script:Fx['AtInject'] = (Get-Snapshot $script:tc.Root)
            }
            $params = @{ Action = 'Update'; Version = 'v0.2.0' }
            if ($site -eq 'probe') { $params = @{ Action = 'Install'; Version = 'v0.2.0' } }
            if (($site -eq 'core') -or ($site -eq 'setup')) { $params['NoProvenance'] = $true }
            $code = Run-Install $c $params
            $all = Out-All
            Assert-Eq $code 3 ($label + ' :: ' + $all)
            Assert-Has $all 'child_guard_failed' ($label + ' fixed identifier')
            Assert-Has $all 'could not be created or removed' ($label + ' fixed sentence')
            Assert-Lacks $all 'child_not_reaped' ($label + ' not the NotReaped line')
            Assert-Lacks $all 'LEAK' ($label + ' nothing of a child')
            Assert-Lacks $all 'precious' ($label + ' no value echoed')
            Assert-Lacks $all $c.Root ($label + ' no path echoed')
            Assert-Lacks $all 'rolled back' ($label + ' no rollback')
            Assert-Lacks $all 'rollback incomplete' ($label + ' no rollback')
            Assert-Eq $f['NativeCalls'] 0 ($label + ' no version probe child')
            Assert-Eq @($f.GhCalls).Count 0 ($label + ' no gh child')
            if ($site -eq 'setup') { Assert-Eq @($f.CoreCalls).Count 1 ($label + ' the core ran before') } else { Assert-Eq @($f.CoreCalls).Count 0 ($label + ' no core child') }
            Assert-Eq @($f.SetupCalls).Count 0 ($label + ' no setup child')
            $p = Member $c.Root 'child-not-reaped'
            if ($kind -eq 'dir') { Assert-True (Test-Directory $p) ($label + ' the directory is untouched') }
            else { Assert-Eq ([IO.File]::ReadAllText($p)) 'precious' ($label + ' the file was not overwritten') }
            if (($site -eq 'probe') -or ($site -eq 'setup')) {
                Assert-Eq (Get-Snapshot $c.Root) $f['AtInject'] ($label + ' the tree is exactly as it was when the guard failed')
            } else {
                Assert-Bin $c $h1 ($label + ' installed build untouched')
                Assert-True (Test-Entry (Member $c.Root 'staging')) ($label + ' staging kept')
                Assert-Gone $c @('bin.old', 'install.ps1.old')
            }
            Assert-LockFree $c
            Remove-GuardBlocker $c $kind
        }
    }
}

Row 'guard: every child call site runs inside the guard and a confirmed reap (normal exit, reaped failure, ordinary error) removes it' {
    function Get-InstalledVersion([string]$BinDir) { return (& $script:RealInstalledVersion $BinDir) }
    function Invoke-Native([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        Note-GuardSeen 'probe'
        if ($script:Fx['Mode'] -eq 'probe-failed') { return @{ Exit = -1; Out = ''; Err = ''; NotReaped = $false } }
        return @{ Exit = 0; Out = '0.1.0'; Err = ''; NotReaped = $false }
    }
    function Invoke-GhVerify([string]$Gh, [string]$File, [string]$RepoSlug, [string]$Signer) {
        Note-GuardSeen 'gh'
        if ($script:Fx['Mode'] -eq 'gh-failed') { return @{ Exit = 1; Out = ''; Err = ''; NotReaped = $false } }
        return @{ Exit = 0; Out = ''; Err = ''; NotReaped = $false }
    }
    function Invoke-StagedCore([string]$CoreExe) {
        Note-GuardSeen 'core'
        if ($script:Fx['Mode'] -eq 'core-killed') { return @{ Exit = -1; Out = ''; Err = ''; NotReaped = $false } }
        if ($script:Fx['Mode'] -eq 'core-threw') { throw 'the staged core cannot start' }
        return @{ Exit = 0; Out = $script:Fx.CoreOut; Err = '' }
    }
    function Invoke-GatewaySetup([string]$GatewayExe) {
        Note-GuardSeen 'setup'
        if ($script:Fx['Mode'] -eq 'setup-failed') { return @{ Exit = 3; Out = ''; Err = ''; NotReaped = $false } }
        return @{ Exit = 0; Out = ''; Err = ''; NotReaped = $false }
    }
    $modes = @(
        @{ Mode = 'normal'; Code = 0; Seen = 'probe:True gh:True gh:True gh:True gh:True core:True setup:True' },
        @{ Mode = 'probe-failed'; Code = 0; Seen = 'probe:True gh:True gh:True gh:True gh:True core:True setup:True' },
        @{ Mode = 'gh-failed'; Code = 5; Seen = 'probe:True gh:True' },
        @{ Mode = 'core-killed'; Code = 3; Seen = 'probe:True gh:True gh:True gh:True gh:True core:True' },
        @{ Mode = 'core-threw'; Code = 3; Seen = 'probe:True gh:True gh:True gh:True gh:True core:True' },
        @{ Mode = 'setup-failed'; Code = 3; Seen = 'probe:True gh:True gh:True gh:True gh:True core:True setup:True' })
    foreach ($m in $modes) {
        $c = New-Case
        [void](Install-Version $c '0.1.0')
        [void](Setup-Online $c '0.2.0')
        $script:Fx['Mode'] = $m.Mode
        $script:Fx['Seen'] = @()
        $code = Run-Install $c @{ Action = 'Install'; Version = 'v0.2.0' }
        Assert-Eq $code $m.Code ($m.Mode + ' :: ' + (Out-All))
        Assert-Eq (@($script:Fx['Seen']) -join ' ') $m.Seen ($m.Mode + ' the guard (fixed line) was in place during each child')
        Assert-Gone $c @('child-not-reaped')
        Assert-LockFree $c
    }
}

Row 'guard: an installer killed while its guard exists leaves it; the next action stops with exit 3 and an unchanged tree' {
    function Get-InstalledVersion([string]$BinDir) { return (& $script:RealInstalledVersion $BinDir) }
    function Invoke-Native([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        if ($script:Fx['KillAt'] -eq 'probe') { throw (New-KillException) }
        return @{ Exit = 0; Out = '0.1.0'; Err = ''; NotReaped = $false }
    }
    function Invoke-GhVerify([string]$Gh, [string]$File, [string]$RepoSlug, [string]$Signer) {
        if ($script:Fx['KillAt'] -eq 'gh') { throw (New-KillException) }
        return @{ Exit = 0; Out = ''; Err = ''; NotReaped = $false }
    }
    function Invoke-StagedCore([string]$CoreExe) {
        if ($script:Fx['KillAt'] -eq 'core') { throw (New-KillException) }
        return @{ Exit = 0; Out = $script:Fx.CoreOut; Err = '' }
    }
    function Invoke-GatewaySetup([string]$GatewayExe) {
        if ($script:Fx['KillAt'] -eq 'setup') { throw (New-KillException) }
        return @{ Exit = 0; Out = '{"setup":"ok"}'; Err = '' }
    }
    foreach ($site in @('probe', 'gh', 'core', 'setup')) {
        $c = New-Case
        $h1 = Install-Version $c '0.1.0'
        [void](Setup-Online $c '0.2.0')
        $script:Fx['KillAt'] = $site
        Run-Kill $c @{ Action = 'Install'; Version = 'v0.2.0' }
        Assert-True (Test-GuardText $c) ($site + ' the guard with the fixed line was left by the killed run')
        Assert-LockFree $c
        $script:Fx['KillAt'] = 'none'
        Assert-MarkerBlocksActions $c
    }
}

Row 'guard: a guard that cannot be removed after a reaped child stops the run (exit 3, fixed sentence), leaves it and rolls nothing back' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [IO.File]::WriteAllText((Member $c.Root 'settings.json'), 'user settings')
    [void](Setup-Online $c '0.2.0')
    function Invoke-GatewaySetup([string]$GatewayExe) {
        $script:Fx.SetupCalls += $GatewayExe
        # An open handle without delete sharing makes the delete of the guard fail.
        $script:Fx['Held'] = New-Object System.IO.FileStream((Member $script:tc.Root 'child-not-reaped'), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
        return @{ Exit = 0; Out = 'LEAK_SETUP_OUT'; Err = '' }
    }
    $script:Fx.Hooks['before-setup'] = { $script:Fx['AtSetup'] = (Get-Snapshot $script:tc.Root) }
    try {
        $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
    } finally {
        if ($null -ne $script:Fx['Held']) { $script:Fx['Held'].Dispose() }
    }
    $all = Out-All
    Assert-Eq $code 3 $all
    Assert-Has $all 'child_guard_failed' 'fixed identifier'
    Assert-Has $all 'could not be created or removed' 'fixed sentence'
    Assert-Lacks $all 'LEAK' 'nothing echoed'
    Assert-Lacks $all $c.Root 'no path echoed'
    Assert-Lacks $all 'rolled back' 'no rollback'
    Assert-Lacks $all 'rollback incomplete' 'no rollback'
    Assert-True (Test-Entry (Member $c.Root 'bin.old')) 'bin.old kept'
    Assert-True (Test-Entry (Member $c.Root 'staging')) 'staging kept'
    Assert-True (Test-Entry (Member $c.Root 'install.ps1.old')) 'install.ps1.old kept'
    Assert-True (Test-GuardText $c) 'the guard stays'
    Assert-LockFree $c
    Assert-MarkerBlocksActions $c
    [IO.File]::Delete((Member $c.Root 'child-not-reaped'))
    Assert-Eq (Get-Snapshot $c.Root) $script:Fx['AtSetup'] 'apart from the guard the tree is as it was when setup started'
}

Row 'rollback: an invalid existing settings file makes setup exit 2 before the commit; the file is kept' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    [void][IO.Directory]::CreateDirectory($c.Root)
    [IO.File]::WriteAllText((Member $c.Root 'settings.json'), 'INVALID')
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 2 (Out-All)
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'settings.json'))) 'INVALID' 'settings kept as it is'
}

Row 'rollback: a failing default-file write (setup exit 1 with no file) leaves no settings file and no bin' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    $script:Fx.SetupExit = 1
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 1 (Out-All)
    Assert-Gone $c @('bin', 'staging', 'install.ps1', 'settings.json')
}

Row 'rollback: the script finalize failing after setup succeeded keeps a settings file replaced in between' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [IO.File]::WriteAllText((Member $c.Root 'settings.json'), 'user settings')
    [void](Setup-Online $c '0.2.0')
    $script:Fx.Hooks['before-script-new'] = {
        [IO.File]::WriteAllText((Member $script:tc.Root 'settings.json'), 'REPLACED AFTER SETUP')
        throw 'injected finalize failure'
    }
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 1 (Out-All)
    Assert-Bin $c $h1 'restored'
    Assert-Gone $c @('bin.old', 'staging', 'install.ps1.old', 'install.ps1.new')
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'settings.json'))) 'REPLACED AFTER SETUP' 'settings kept as changed'
}

Row 'rollback: a fresh install failing after setup wrote the default keeps that settings file and leaves no bin' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    $script:Fx.Hooks['before-script-new'] = { throw 'injected finalize failure' }
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 1 (Out-All)
    Assert-Gone $c @('bin', 'bin.old', 'staging', 'install.ps1', 'install.ps1.new')
    Assert-True (Test-Entry (Member $c.Root 'settings.json')) 'the default settings file stays'
}

Row 'stop: a kill right after the first rename leaves bin missing and the next run restores it' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    $h2 = Setup-Online $c '0.2.0'
    $script:Fx.Hooks['after-bin-old'] = { throw (New-KillException) }
    Run-Kill $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-Gone $c @('bin')
    Assert-True (Test-Entry (Member $c.Root 'bin.old')) 'bin.old kept'
    Assert-LockFree $c
    $script:Fx.Hooks = @{}
    Clear-Calls
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 0 (Out-All)
    Assert-Has (Out-All) 'restored bin' 'recovery message'
    Assert-Bin $c $h2 'next run installed'
    Assert-Gone $c @('bin.old', 'staging', 'install.ps1.old')
}

Row 'stop: a kill after setup succeeded leaves bin with bin.old and the next run is recovery_ambiguous, both kept' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    [void](Setup-Online $c '0.2.0')
    $script:Fx.Hooks['after-setup'] = { throw (New-KillException) }
    Run-Kill $c @{ Action = 'Update'; Version = 'v0.2.0' }
    Assert-True ((Test-Entry (Member $c.Root 'bin')) -and (Test-Entry (Member $c.Root 'bin.old'))) 'bin and bin.old'
    Assert-LockFree $c
    $script:Fx.Hooks = @{}
    Clear-Calls
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 1 (Out-All)
    Assert-Has (Out-All) 'recovery_ambiguous' 'closed identifier'
    Assert-Eq (Get-Snapshot $c.Root) $before 'both kept, nothing deleted'
}

Row 'stop: a kill after the script rename leaves both pairs and the next run is recovery_ambiguous' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    [void](Setup-Online $c '0.2.0')
    $script:Fx.Hooks['after-script-new'] = { throw (New-KillException) }
    Run-Kill $c @{ Action = 'Update'; Version = 'v0.2.0' }
    $script:Fx.Hooks = @{}
    Clear-Calls
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 1 (Out-All)
    Assert-Has (Out-All) 'bin, bin.old' 'names the members'
    Assert-Has (Out-All) 'install.ps1, install.ps1.old' 'names the members'
    Assert-Eq (Get-Snapshot $c.Root) $before 'nothing deleted'
}

Row 'commit: a failing bin.old cleanup after the commit is "installed, cleanup incomplete", exit 0, never a rollback' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    $h2 = Setup-Online $c '0.2.0'
    $script:Fx.Hooks['before-cleanup-bin.old'] = { throw 'injected cleanup failure' }
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 0 (Out-All)
    Assert-Has (Out-All) 'installed, cleanup incomplete: bin.old' 'message'
    Assert-Lacks (Out-All) 'rolled back' 'no rollback report'
    Assert-Bin $c $h2 'the new build stays'
    Assert-True (Test-Entry (Member $c.Root 'bin.old')) 'bin.old left'
    $script:Fx.Hooks = @{}
    Assert-Eq (Run-Install $c @{ Version = 'v0.2.0' }) 1 'the next run stops'
    Assert-Has (Out-All) 'recovery_ambiguous' 'closed identifier'
    Remove-Member $c.Root 'bin.old'
    Assert-Eq (Run-Install $c @{ Version = 'v0.2.0' }) 0 'after the user removed bin.old'
}

Row 'commit: an unknown file inside the old bin is kept and reported as cleanup incomplete' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    [IO.File]::WriteAllText((Member (Member $c.Root 'bin') 'notes.txt'), 'mine')
    $h2 = Setup-Online $c '0.2.0'
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 0 (Out-All)
    Assert-Has (Out-All) 'cleanup incomplete: bin.old' 'message'
    Assert-Eq ([IO.File]::ReadAllText((Member (Member $c.Root 'bin.old') 'notes.txt'))) 'mine' 'user file kept'
    Assert-Bin $c $h2 'new build'
}

# ==== Installer: locks, recovery, deletion ===============================================================================

Row 'lock: a second run exits 4 and touches nothing' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    [void][IO.Directory]::CreateDirectory($c.Root)
    $held = Hold-Lock $c
    try {
        $before = Get-Snapshot $c.Root
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 4 (Out-All)
        Assert-Eq (Get-Snapshot $c.Root) $before 'nothing touched'
        Assert-Eq @($script:Fx.Urls).Count 0 'no request'
    } finally {
        $held.Dispose()
    }
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 0 'free after release'
}

Row 'lock: two concurrent runs - the nested run exits 4 while the first completes' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $script:Fx.Nested = { Run-Install $script:tc @{ Version = 'v0.1.0' } }
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 0 (Out-All)
    Assert-Eq $script:Fx.NestedCode 4 'nested run busy'
    Assert-Bin $c $h 'first run installed'
    $c2 = New-Case
    [void](Setup-Online $c2 '0.1.0')
    $script:Fx.Nested = { Run-Install $script:tc @{ Action = 'Uninstall' } }
    Assert-Eq (Run-Install $c2 @{ Version = 'v0.1.0' }) 0 (Out-All)
    Assert-Eq $script:Fx.NestedCode 4 'nested uninstall busy'
    Assert-True (Test-Entry (Member (Member $c2.Root 'bin') 'codemode.exe')) 'the install was not disturbed'
}

Row 'recovery: a leftover staging is removed and the run goes on' {
    $c = New-Case
    $h = Setup-Online $c '0.1.0'
    $sbin = Member (Member $c.Root 'staging') 'bin'
    [void][IO.Directory]::CreateDirectory($sbin)
    [IO.File]::WriteAllText((Member $sbin 'codemode.exe'), 'partial')
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 0 (Out-All)
    Assert-Bin $c $h 'installed'
    Assert-Gone $c @('staging')
}

Row 'recovery: an unknown member inside staging is kept with the fixed error unknown_member' {
    $c = New-Case
    [void](Setup-Online $c '0.1.0')
    [void][IO.Directory]::CreateDirectory((Member $c.Root 'staging'))
    [IO.File]::WriteAllText((Member (Member $c.Root 'staging') 'notes.txt'), 'mine')
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 1 (Out-All)
    Assert-Has (Out-All) 'unknown_member' 'closed identifier'
    Assert-True (Test-Entry (Member (Member $c.Root 'staging') 'notes.txt')) 'the unknown file is kept'
    Assert-Eq @($script:Fx.Urls).Count 0 'stopped before any download'
}

Row 'recovery: bin missing with bin.old restores it (and a same-version Install is then a no-op)' {
    $c = New-Case
    $h = Install-Version $c '0.1.0'
    [IO.Directory]::Move((Member $c.Root 'bin'), (Member $c.Root 'bin.old'))
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 0 (Out-All)
    Assert-Has (Out-All) 'restored bin' 'message'
    Assert-Bin $c $h 'restored'
    Assert-Gone $c @('bin.old')
    Assert-Eq @($script:Fx.Urls).Count 0 'no download'
}

Row 'recovery: bin with bin.old is recovery_ambiguous and both are kept' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    [void][IO.Directory]::CreateDirectory((Member $c.Root 'bin.old'))
    [IO.File]::WriteAllText((Member (Member $c.Root 'bin.old') 'codemode.exe'), 'older')
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 1 (Out-All)
    Assert-Has (Out-All) 'recovery_ambiguous: bin, bin.old' 'names the members'
    Assert-Eq (Get-Snapshot $c.Root) $before 'both kept'
}

Row 'recovery: install.ps1 with install.ps1.old is recovery_ambiguous; a missing install.ps1 with .old is restored' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    [IO.File]::WriteAllText((Member $c.Root 'install.ps1.old'), 'older script')
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 1 (Out-All)
    Assert-Has (Out-All) 'install.ps1, install.ps1.old' 'names the members'
    Assert-Eq (Get-Snapshot $c.Root) $before 'both kept'
    $c2 = New-Case
    $h = Install-Version $c2 '0.1.0'
    [IO.File]::Move((Member $c2.Root 'install.ps1'), (Member $c2.Root 'install.ps1.old'))
    Assert-Eq (Run-Install $c2 @{ Version = 'v0.1.0' }) 0 (Out-All)
    Assert-Eq (Get-FileSha256 (Member $c2.Root 'install.ps1')) $h['install.ps1'] 'restored script'
    Assert-Gone $c2 @('install.ps1.old')
}

Row 'recovery: unknown members of the root (state) are never touched by Install or Update' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    [IO.File]::WriteAllText((Member $c.Root 'notes.txt'), 'mine')
    [void](Setup-Online $c '0.2.0')
    $stateBefore = Get-Snapshot (Member $c.Root 'runs')
    Assert-Eq (Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }) 0 (Out-All)
    Assert-Eq (Get-Snapshot (Member $c.Root 'runs')) $stateBefore 'runs kept'
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'notes.txt'))) 'mine' 'unknown file kept'
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'mock-broker.json'))) '{}' 'state kept'
}

Row 'reparse: a junction as the root is refused unchanged for every action' {
    foreach ($act in @('Install', 'Update', 'Uninstall')) {
        $c = New-Case
        [void](Setup-Online $c '0.1.0')
        New-Junction $c.Root $c.Outside
        $before = Get-Snapshot $c.Outside
        $p = @{ Action = $act }
        if ($act -ne 'Uninstall') { $p['Version'] = 'v0.1.0' }
        Assert-Eq (Run-Install $c $p) 1 ($act + ' ' + (Out-All))
        Assert-Has (Out-All) 'reparse_refused' 'closed identifier'
        Assert-Eq (Get-Snapshot $c.Outside) $before ($act + ' the target is untouched')
        Assert-True (Test-Reparse $c.Root) 'the junction is still there'
    }
    $c = New-Case
    New-Junction $c.Root $c.Outside
    $before = Get-Snapshot $c.Outside
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall'; Purge = $true; Yes = $true }) 1 'purge'
    Assert-Eq (Get-Snapshot $c.Outside) $before 'purge: the target is untouched'
    Assert-Eq @($script:Fx.Urls).Count 0 'no request'
    Remove-Links $c.Dir
}

foreach ($member in @('staging', 'bin', 'bin.old', 'install.ps1.old', 'expected-version')) {
    Row ('reparse: a junction as ' + $member + ' is refused unchanged with reparse_refused') {
        $c = New-Case
        [void](Setup-Online $c '0.1.0')
        [void][IO.Directory]::CreateDirectory($c.Root)
        New-Junction (Member $c.Root $member) $c.Outside
        $before = Get-Snapshot $c.Outside
        Assert-Eq (Run-Install $c @{ Version = 'v0.1.0' }) 1 (Out-All)
        Assert-Has (Out-All) 'reparse_refused' 'closed identifier'
        Assert-Eq (Get-Snapshot $c.Outside) $before 'the target is untouched'
        Assert-True (Test-Reparse (Member $c.Root $member)) 'the junction is still there'
        Assert-Eq @($script:Fx.Urls).Count 0 'no request'
        Assert-Eq (Run-Install $c @{ Action = 'Uninstall' }) 1 'uninstall refuses too'
        Assert-Eq (Get-Snapshot $c.Outside) $before 'uninstall left the target alone'
        Remove-Links $c.Dir
    }
}

Row 'reparse: a junction nested inside bin.old refuses Uninstall before anything is deleted' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    [void][IO.Directory]::CreateDirectory((Member $c.Root 'bin.old'))
    New-Junction (Member (Member $c.Root 'bin.old') 'link') $c.Outside
    $beforeOutside = Get-Snapshot $c.Outside
    $beforeRoot = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall' }) 1 (Out-All)
    Assert-Has (Out-All) 'reparse_refused' 'closed identifier'
    Assert-Eq (Get-Snapshot $c.Outside) $beforeOutside 'target untouched'
    Assert-Eq (Get-Snapshot $c.Root) $beforeRoot 'nothing deleted'
    Remove-Links $c.Dir
}

# ==== Installer: uninstall ===============================================================================================

Row 'uninstall: a process running from bin is exit 4 and nothing is removed' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    $script:Fx.Procs = @([pscustomobject]@{ Name = 'codemode.exe'; Id = 77 })
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall' }) 4 (Out-All)
    Assert-Has (Out-All) 'codemode.exe (77)' 'name and id'
    Assert-Eq (Get-Snapshot $c.Root) $before 'nothing removed'
}

Row 'uninstall: without -Purge the build is removed and the state stays; a second run is a no-op' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    [IO.Directory]::CreateDirectory((Member $c.Root 'bin.old')) | Out-Null
    [IO.File]::WriteAllText((Member $c.Root 'install.ps1.old'), 'old script')
    $state = Get-Snapshot (Member $c.Root 'runs')
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall' }) 0 (Out-All)
    Assert-Gone $c @('bin', 'bin.old', 'staging', 'install.ps1', 'install.ps1.old', 'expected-version')
    Assert-True (Test-Entry (Member $c.Root 'settings.json')) 'settings kept'
    Assert-Eq (Get-Snapshot (Member $c.Root 'runs')) $state 'run directories kept'
    Assert-Eq @($script:Fx.ConfirmCalls) 0 'no prompt without -Purge'
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall' }) 0 'second run'
}

Row 'uninstall: a missing root is exit 0 and is not created' {
    $c = New-Case
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall' }) 0 (Out-All)
    Assert-True (-not (Test-Entry $c.Root)) 'root not created'
}

Row 'purge: the exact path is shown and a declined confirmation deletes nothing' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    $script:Fx.Confirm = $false
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall'; Purge = $true }) 1 (Out-All)
    Assert-Has (Out-All) $c.Root 'the exact path'
    Assert-Eq $script:Fx.ConfirmCalls 1 'asked once'
    Assert-Eq (Get-Snapshot $c.Root) $before 'nothing deleted'
}

Row 'purge: a confirmed purge removes everything, the lock and the root, and nothing outside the root' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    $outside = Get-Snapshot $c.Outside
    $assets = Get-Snapshot $c.Assets
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall'; Purge = $true }) 0 (Out-All)
    Assert-Eq $script:Fx.ConfirmCalls 1 'asked once'
    Assert-Has (Out-All) $c.Root 'the exact path'
    Assert-True (-not (Test-Entry $c.Root)) 'root removed'
    Assert-Eq (Get-Snapshot $c.Outside) $outside 'outside untouched'
    Assert-Eq (Get-Snapshot $c.Assets) $assets 'siblings untouched'
}

Row 'purge: -Yes skips the prompt' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall'; Purge = $true; Yes = $true }) 0 (Out-All)
    Assert-Eq $script:Fx.ConfirmCalls 0 'no prompt'
    Assert-True (-not (Test-Entry $c.Root)) 'root removed'
}

Row 'purge: the run holds its own lock handle while members go and closes it before the lock and root are removed' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    $script:probe = @{ HeldBefore = $false; Entries = ''; FreeAtGap = $false }
    $script:Fx.Hooks['before-purge'] = {
        try { Assert-LockFree $script:tc } catch { $script:probe.HeldBefore = $true }
    }
    $script:Fx.Hooks['purge-gap'] = {
        $script:probe.Entries = (@([IO.Directory]::GetFileSystemEntries($script:tc.Root) | ForEach-Object { [IO.Path]::GetFileName($_) }) -join ',')
        try { Assert-LockFree $script:tc; $script:probe.FreeAtGap = $true } catch { }
    }
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall'; Purge = $true; Yes = $true }) 0 (Out-All)
    Assert-True $script:probe.HeldBefore 'the lock was held while members were removed'
    Assert-Eq $script:probe.Entries 'install.lock' 'only the lock remained at the gap'
    Assert-True $script:probe.FreeAtGap 'the handle was closed before the lock removal'
    Assert-True (-not (Test-Entry $c.Root)) 'root removed'
}

Row 'purge: a run that takes the lock in the gap makes it exit 4 purge_incomplete; nothing is deleted afterwards' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    $script:Fx.Hooks['purge-gap'] = { $script:tHeld = Hold-Lock $script:tc }
    try {
        Assert-Eq (Run-Install $c @{ Action = 'Uninstall'; Purge = $true; Yes = $true }) 4 (Out-All)
    } finally {
        if ($null -ne $script:tHeld) { $script:tHeld.Dispose(); $script:tHeld = $null }
    }
    Assert-Has (Out-All) 'purge_incomplete' 'closed identifier'
    Assert-Eq (Get-Snapshot $c.Root).Split([char]10).Count 1 'only the lock is left'
    Assert-True (Test-Entry (Member $c.Root 'install.lock')) 'the lock is left'
}

Row 'purge: a member that appears in the gap is kept and reported as purge_incomplete (exit 1)' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    $script:Fx.Hooks['purge-gap'] = { [IO.File]::WriteAllText((Member $script:tc.Root 'late.txt'), 'late') }
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall'; Purge = $true; Yes = $true }) 1 (Out-All)
    Assert-Has (Out-All) 'purge_incomplete' 'closed identifier'
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'late.txt'))) 'late' 'the late member is kept'
}

Row 'purge: a junction member refuses before any deletion and its target is untouched' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    New-Junction (Member (Member (Member $c.Root 'runs') 'r1') 'link') $c.Outside
    $outside = Get-Snapshot $c.Outside
    $root = Get-Snapshot $c.Root
    Assert-Eq (Run-Install $c @{ Action = 'Uninstall'; Purge = $true; Yes = $true }) 1 (Out-All)
    Assert-Has (Out-All) 'reparse_refused' 'closed identifier'
    Assert-Eq (Get-Snapshot $c.Outside) $outside 'target untouched'
    Assert-Eq (Get-Snapshot $c.Root) $root 'nothing deleted'
    $c2 = New-Case
    [void](Install-Version $c2 '0.1.0')
    New-Junction (Member $c2.Root 'state-link') $c2.Outside
    $outside2 = Get-Snapshot $c2.Outside
    Assert-Eq (Run-Install $c2 @{ Action = 'Uninstall'; Purge = $true; Yes = $true }) 1 (Out-All)
    Assert-Eq (Get-Snapshot $c2.Outside) $outside2 'target untouched (top-level junction member)'
    Assert-True (Test-Entry (Member $c2.Root 'bin')) 'bin was not deleted either'
    Remove-Links $c.Dir
    Remove-Links $c2.Dir
}

# ==== ensure.ps1 ==========================================================================================================

function New-EnsureCase([string]$Kind) {
    $c = New-Case
    $dir = Get-AssetDir $c '0.1.0'
    $h = New-Assets $dir '0.1.0'
    Register-Urls '0.1.0' $dir
    [void](New-ReleaseJson $c '0.1.0' $Kind $h $c.Json)
    $script:Fx.EnsRoot = $c.Root
    $c['H'] = $h
    return $c
}
function Run-Ensure($c) {
    $script:Fx.EnsRoot = $c.Root
    $r = @(Invoke-Ensure -Root $c.Root -ReleaseJsonPath $c.Json -WorkBase $c.Work)
    return [string]$r[$r.Count - 1]
}
function Assert-WorkClean($c) { Assert-Eq @([IO.Directory]::GetFileSystemEntries($c.Work)).Count 0 'the hook work directory is cleaned' }
function Set-StubBin($c, [string]$Ver) {
    [void][IO.Directory]::CreateDirectory((Member $c.Root 'bin'))
    [IO.File]::WriteAllText((Member (Member $c.Root 'bin') 'codemode-gateway.exe'), ('stub codemode-gateway.exe ' + $Ver + $script:LF))
}
# What a Gateway start does with the file (S8): one line of at most 16 bytes, a notice only when it differs.
function Get-GatewayNotice([string]$Root, [string]$Own) {
    $p = Member $Root 'expected-version'
    if (-not [IO.File]::Exists($p)) { return $null }
    $b = [IO.File]::ReadAllBytes($p)
    if ($b.Length -gt 16) { return $null }
    $t = [Text.Encoding]::ASCII.GetString($b).TrimEnd([char]10)
    if ($t -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { return $null }
    if ($t -ceq $Own) { return $null }
    return ('version ' + $Own + ' differs from the version the plugin expects (' + $t + ')')
}
$tExpectedBytes = [Convert]::ToBase64String([byte[]](0x30, 0x2E, 0x31, 0x2E, 0x30, 0x0A))

Row 'ensure: root absent creates the root, writes expected-version (ASCII, no BOM) before the installer runs, then installs' {
    $c = New-EnsureCase 'path'
    Assert-True (-not (Test-Entry $c.Root)) 'root starts absent'
    Assert-Eq (Run-Ensure $c) 'updated' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.EnsInstallerCalls).Count 1 'installer ran once'
    $call = $f.EnsInstallerCalls[0]
    Assert-Eq $call.ExpectedBytes $tExpectedBytes 'expected-version existed before the installer call: 0.1.0 and LF only'
    Assert-Eq ([Convert]::ToBase64String([IO.File]::ReadAllBytes((Member $c.Root 'expected-version')))) $tExpectedBytes 'bytes on disk'
    Assert-Eq $call.Json $c.Json 'release.json of the plugin'
    Assert-Eq $call.ScriptHash $c.H['install.ps1'] 'the installer script passed its hash check'
    Assert-True $call.LockFree 'the lock was not held during the installer call'
    Assert-Eq @($f.EnsErr).Count 0 'nothing on stderr'
    Assert-Eq @($f.EnsUrls).Count 0 'the path form makes no request'
    Assert-Gone $c @('expected-version.tmp')
    Assert-WorkClean $c
}

Row 'ensure: a missing binary under an existing root installs' {
    $c = New-EnsureCase 'path'
    [void][IO.Directory]::CreateDirectory($c.Root)
    Assert-Eq (Run-Ensure $c) 'updated' 'outcome'
    Assert-Eq @($script:Fx.EnsInstallerCalls).Count 1 'installer ran'
}

Row 'ensure: an equal version runs nothing, and a stale expected-version is rewritten' {
    $c = New-EnsureCase 'path'
    Set-StubBin $c '0.1.0'
    [IO.File]::WriteAllText((Member $c.Root 'expected-version'), ('0.0.9' + $script:LF))
    Assert-Eq (Run-Ensure $c) 'current' 'outcome'
    Assert-Eq @($script:Fx.EnsInstallerCalls).Count 0 'nothing ran'
    Assert-Eq @($script:Fx.EnsErr).Count 0 'quiet'
    Assert-Eq ([Convert]::ToBase64String([IO.File]::ReadAllBytes((Member $c.Root 'expected-version')))) $tExpectedBytes 'rewritten'
}

Row 'ensure: an identical expected-version is not rewritten' {
    $c = New-EnsureCase 'path'
    Set-StubBin $c '0.1.0'
    $file = Member $c.Root 'expected-version'
    [IO.File]::WriteAllBytes($file, [Convert]::FromBase64String($tExpectedBytes))
    $old = New-Object DateTime 2020, 1, 1, 0, 0, 0, ([DateTimeKind]::Utc)
    [IO.File]::SetLastWriteTimeUtc($file, $old)
    Assert-Eq (Run-Ensure $c) 'current' 'outcome'
    Assert-Eq ([IO.File]::GetLastWriteTimeUtc($file).Ticks) $old.Ticks 'not rewritten'
}

Row 'ensure: a different version updates' {
    $c = New-EnsureCase 'path'
    Set-StubBin $c '0.0.9'
    Assert-Eq (Run-Ensure $c) 'updated' 'outcome'
    Assert-Eq @($script:Fx.EnsInstallerCalls).Count 1 'installer ran'
}

Row 'ensure: a process running from bin defers with the fixed line and runs nothing, but expected-version is written' {
    $c = New-EnsureCase 'path'
    Set-StubBin $c '0.0.9'
    $script:Fx.EnsProcs = @(4242)
    Assert-Eq (Run-Ensure $c) 'deferred' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.EnsErr).Count 1 'one line'
    Assert-Eq $f.EnsErr[0] 'update deferred: close Host sessions and run install.ps1 -Action Update' 'the fixed line'
    Assert-Eq @($f.EnsInstallerCalls).Count 0 'installer not run'
    Assert-Eq @($f.EnsUrls).Count 0 'no request'
    Assert-Eq ([Convert]::ToBase64String([IO.File]::ReadAllBytes((Member $c.Root 'expected-version')))) $tExpectedBytes 'file written before the check'
}

Row 'ensure: a Gateway that read the file before the hook wrote it prints no notice; the next start does' {
    $c = New-EnsureCase 'path'
    Set-StubBin $c '0.0.9'
    $script:Fx.EnsProcs = @(4242)
    $first = Get-GatewayNotice $c.Root '0.0.9'
    Assert-Eq (Run-Ensure $c) 'deferred' 'outcome'
    Assert-True ($null -eq $first) 'the running Gateway read nothing and has no notice'
    Assert-Eq $script:Fx.EnsErr[0] 'update deferred: close Host sessions and run install.ps1 -Action Update' 'the deferral line covers it'
    Assert-Has (Get-GatewayNotice $c.Root '0.0.9') 'differs from the version the plugin expects (0.1.0)' 'a new start sees it'
}

Row 'ensure: with no hook run, an absent or stale expected-version gives no notice and the installer writes nothing (Codex path unmet)' {
    $c = New-Case
    Assert-True ($null -eq (Get-GatewayNotice $c.Root '0.1.0')) 'absent file: no notice'
    [void][IO.Directory]::CreateDirectory($c.Root)
    [IO.File]::WriteAllText((Member $c.Root 'expected-version'), ('0.1.0' + $script:LF))
    Assert-True ($null -eq (Get-GatewayNotice $c.Root '0.1.0')) 'stale file equal to the own version: no notice'
    [void](Install-Version $c '0.2.0')
    Assert-Eq ([IO.File]::ReadAllText((Member $c.Root 'expected-version'))) ('0.1.0' + $script:LF) 'the installer did not write it'
}

$tBadReleases = [ordered]@{
    'absent release.json' = $null
    'not JSON' = 'nope'
    'empty object' = '{}'
    'version without three parts' = '{"version":"0.1","assets":{}}'
    'no install.ps1 entry' = '{"version":"0.1.0","assets":{"codemode.exe":{"url":"x","sha256":"x"}}}'
    'uppercase hash' = '{"version":"0.1.0","assets":{"install.ps1":{"path":"x","sha256":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}}}'
    'extra entry member' = '{"version":"0.1.0","assets":{"install.ps1":{"path":"x","sha256":"0000000000000000000000000000000000000000000000000000000000000000","more":1}}}'
    'a url that is not the exact asset URL' = '{"version":"0.1.0","assets":{"install.ps1":{"url":"https://example.invalid/install.ps1","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}}}'
    'a relative path' = '{"version":"0.1.0","assets":{"install.ps1":{"path":"relative.ps1","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}}}'
}
foreach ($label in $tBadReleases.Keys) {
    Row ('ensure: malformed release.json (' + $label + ') stops quietly and runs nothing') {
        $c = New-EnsureCase 'path'
        if ($null -eq $tBadReleases[$label]) { [IO.File]::Delete($c.Json) } else { [IO.File]::WriteAllText($c.Json, $tBadReleases[$label]) }
        Assert-Eq (Run-Ensure $c) 'no-release' 'outcome'
        Assert-Eq @($script:Fx.EnsErr).Count 0 'quiet'
        Assert-Eq @($script:Fx.EnsInstallerCalls).Count 0 'nothing ran'
        Assert-True (-not (Test-Entry $c.Root)) 'root not created'
    }
}

function Get-ReleaseDoc($c, [string]$Kind) {
    $assets = [ordered]@{}
    foreach ($n in $script:Payloads) {
        $e = [ordered]@{}
        if ($Kind -eq 'url') { $e['url'] = (Get-AssetUrl '0.1.0' $n) } else { $e['path'] = (Member (Get-AssetDir $c '0.1.0') $n) }
        $e['sha256'] = $c.H[$n]
        $assets[$n] = $e
    }
    return [ordered]@{ version = '0.1.0'; assets = $assets }
}

# Full-schema rows: each mutation leaves the install.ps1 entry as it was where the label says so; the hook must end quietly
# with the root NOT created, no GET and no installer call.
$tSchemaRows = [ordered]@{
    'only install.ps1 valid, the other payloads missing' = @('path', { param($d) $a = [ordered]@{}; $a['install.ps1'] = $d['assets']['install.ps1']; $d['assets'] = $a })
    'only install.ps1 valid, the others malformed (uppercase, short and non-string hashes)' = @('path', { param($d)
        $d['assets']['codemode-gateway.exe']['sha256'] = ('A' * 64)
        $d['assets']['codemode.exe']['sha256'] = ('0' * 63)
        $d['assets']['codemode-worker.exe']['sha256'] = 5 })
    'only install.ps1 valid, the others without a sha256' = @('path', { param($d) foreach ($n in @('codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe')) { $d['assets'][$n].Remove('sha256') } })
    'an extra member at the top level' = @('path', { param($d) $d['extra'] = 1 })
    'an extra member in a non-install.ps1 asset entry' = @('path', { param($d) $d['assets']['codemode.exe']['more'] = 1 })
    'an extra member in the install.ps1 asset entry' = @('path', { param($d) $d['assets']['install.ps1']['more'] = 1 })
    'a fifth asset entry' = @('path', { param($d) $d['assets']['other.exe'] = [ordered]@{ path = 'x'; sha256 = ('0' * 64) } })
    'a url and a path in one entry' = @('path', { param($d) $d['assets']['codemode.exe']['url'] = (Get-AssetUrl '0.1.0' 'codemode.exe') })
    'mixed url and path entries' = @('path', { param($d, $c) $d['assets']['codemode.exe'] = [ordered]@{ url = (Get-AssetUrl '0.1.0' 'codemode.exe'); sha256 = $c.H['codemode.exe'] } })
    'a url of another payload for another version' = @('url', { param($d) $d['assets']['codemode-worker.exe']['url'] = (Get-AssetUrl '0.2.0' 'codemode-worker.exe') })
    'a url of another payload that is not the exact asset URL' = @('url', { param($d) $d['assets']['codemode.exe']['url'] = 'https://example.invalid/codemode.exe' })
    'a relative path in another payload entry' = @('path', { param($d) $d['assets']['codemode-gateway.exe']['path'] = 'relative.exe' })
    'a non-string version' = @('path', { param($d) $d['version'] = 1 })
}
foreach ($label in $tSchemaRows.Keys) {
    Row ('ensure: release.json with ' + $label + ' stops quietly: root not created, no GET, no installer') {
        $spec = $tSchemaRows[$label]
        $c = New-EnsureCase $spec[0]
        $doc = Get-ReleaseDoc $c $spec[0]
        & $spec[1] $doc $c
        [IO.File]::WriteAllText($c.Json, ($doc | ConvertTo-Json -Depth 6))
        Assert-Eq (Run-Ensure $c) 'no-release' 'outcome'
        Assert-Eq @($script:Fx.EnsErr).Count 0 'quiet'
        Assert-Eq @($script:Fx.EnsUrls).Count 0 '0 GET calls'
        Assert-Eq @($script:Fx.EnsInstallerCalls).Count 0 '0 installer calls'
        Assert-True (-not (Test-Entry $c.Root)) 'root not created'
        Assert-Gone $c @('expected-version')
    }
}

Row 'ensure: a complete valid release.json of either form is accepted and agrees with the installer reader' {
    foreach ($kind in @('path', 'url')) {
        $c = New-EnsureCase $kind
        $doc = Get-ReleaseDoc $c $kind
        [IO.File]::WriteAllText($c.Json, ($doc | ConvertTo-Json -Depth 6))
        $r = Read-EnsureRelease $c.Json
        Assert-True ($null -ne $r) ($kind + ' accepted by the hook')
        $m = Read-ReleaseManifest $c.Json
        Assert-Eq $m.Kind $kind 'the installer reader agrees'
        Assert-Eq $r.Version $m.Version 'same version'
        Assert-Eq $r.Sha256 $m.Assets['install.ps1'].Sha256 'same install.ps1 hash'
    }
}

Row 'ensure redirect: a followed redirect to an allowed asset host installs; refused hops make no further request and run nothing' {
    $c = New-EnsureCase 'url'
    $f = $script:Fx
    $url = Get-AssetUrl '0.1.0' 'install.ps1'
    $file = $f.EnsUrlMap[$url]
    $mid = 'https://release-assets.githubusercontent.com/m/install.ps1'
    $end = 'https://objects.githubusercontent.com/e/install.ps1'
    $f.EnsRedirectMap[$url] = $mid
    $f.EnsRedirectMap[$mid] = $end
    $f.EnsUrlMap[$end] = $file
    Assert-Eq (Run-Ensure $c) 'updated' 'outcome'
    Assert-Eq @($f.EnsUrls).Count 3 'one GET per hop'
    Assert-Eq $f.EnsInstallerCalls[0].ScriptHash $c.H['install.ps1'] 'the script matched its hash'
    foreach ($bad in @('https://evil.example/install.ps1', 'http://objects.githubusercontent.com/x', '/relative/install.ps1', '', 'https://')) {
        $c = New-EnsureCase 'url'
        $f = $script:Fx
        $url = Get-AssetUrl '0.1.0' 'install.ps1'
        $f.EnsRedirectMap[$url] = $bad
        if ($bad.Length -gt 0) { $f.EnsUrlMap[$bad] = $f.EnsUrlMap[$url] }
        Assert-Eq (Run-Ensure $c) 'problem' ('outcome for [' + $bad + ']')
        Assert-Eq @($f.EnsUrls).Count 1 ('no further request for [' + $bad + ']')
        Assert-Eq @($f.EnsInstallerCalls).Count 0 'nothing ran'
        Assert-Eq @($f.EnsErr).Count 1 'one fixed line'
        Assert-WorkClean $c
    }
    $c = New-EnsureCase 'url'
    $f = $script:Fx
    $url = Get-AssetUrl '0.1.0' 'install.ps1'
    $hops = @(1..6 | ForEach-Object { 'https://objects.githubusercontent.com/hop' + $_ })
    $f.EnsRedirectMap[$url] = $hops[0]
    for ($i = 0; $i -lt 5; $i++) { $f.EnsRedirectMap[$hops[$i]] = $hops[$i + 1] }
    $f.EnsUrlMap[$hops[5]] = $f.EnsUrlMap[$url]
    Assert-Eq (Run-Ensure $c) 'problem' 'the sixth redirect'
    Assert-Eq @($f.EnsUrls).Count 6 'six requests and no seventh'
    Assert-True (-not (@($f.EnsUrls) -contains $hops[5])) 'the sixth target was never requested'
    Assert-Eq @($f.EnsInstallerCalls).Count 0 'nothing ran'
    Assert-WorkClean $c
}

Row 'ensure: a hash mismatch of the script (url form) runs nothing, makes only the production request and cleans up' {
    $c = New-EnsureCase 'url'
    $bad = Member $c.Dir 'bad-install.ps1'
    [IO.File]::WriteAllText($bad, 'not the script')
    $url = Get-AssetUrl '0.1.0' 'install.ps1'
    $script:Fx.EnsUrlMap[$url] = $bad
    Assert-Eq (Run-Ensure $c) 'problem' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.EnsInstallerCalls).Count 0 'nothing ran'
    Assert-Eq @($f.EnsUrls).Count 1 'one request'
    Assert-Eq $f.EnsUrls[0] $url 'the production script URL'
    Assert-Eq @($f.EnsErr).Count 1 'one stderr line'
    Assert-Eq $f.EnsErr[0] $script:EnsProblemLine 'the fixed line'
    Assert-WorkClean $c
}

Row 'ensure: a hash mismatch of the script (smoke path form) runs nothing and makes no request' {
    $c = New-EnsureCase 'path'
    [IO.File]::AppendAllText((Member (Get-AssetDir $c '0.1.0') 'install.ps1'), '# changed')
    Assert-Eq (Run-Ensure $c) 'problem' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.EnsInstallerCalls).Count 0 'nothing ran'
    Assert-Eq @($f.EnsUrls).Count 0 'no request'
    Assert-Eq @($f.EnsErr).Count 1 'one stderr line'
    Assert-WorkClean $c
}

Row 'ensure: the url form makes exactly the production request and then runs the installer' {
    $c = New-EnsureCase 'url'
    Assert-Eq (Run-Ensure $c) 'updated' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.EnsUrls).Count 1 'one request'
    Assert-Eq $f.EnsUrls[0] (Get-AssetUrl '0.1.0' 'install.ps1') 'the install.ps1 URL of the release'
    Assert-Eq $f.EnsInstallerCalls[0].ScriptHash $c.H['install.ps1'] 'the downloaded script matched its hash'
}

Row 'ensure: a busy lock stops quietly without writing or running anything' {
    $c = New-EnsureCase 'path'
    [void][IO.Directory]::CreateDirectory($c.Root)
    $held = Hold-Lock $c
    try {
        Assert-Eq (Run-Ensure $c) 'busy' 'outcome'
    } finally {
        $held.Dispose()
    }
    Assert-Eq @($script:Fx.EnsErr).Count 0 'quiet'
    Assert-Eq @($script:Fx.EnsInstallerCalls).Count 0 'nothing ran'
    Assert-Gone $c @('expected-version')
}

Row 'ensure: a junction as the root is refused with the one fixed line and its target is untouched' {
    $c = New-EnsureCase 'path'
    New-Junction $c.Root $c.Outside
    $before = Get-Snapshot $c.Outside
    Assert-Eq (Run-Ensure $c) 'problem' 'outcome'
    Assert-Eq (Get-Snapshot $c.Outside) $before 'target untouched'
    Assert-Eq @($script:Fx.EnsErr).Count 1 'one line'
    Assert-Eq @($script:Fx.EnsInstallerCalls).Count 0 'nothing ran'
}

Row 'ensure: a failing installer, a throwing installer and a failing process listing never reach the Host' {
    $c = New-EnsureCase 'path'
    $script:Fx.EnsInstallerExit = 1
    Assert-Eq (Run-Ensure $c) 'problem' 'installer exit 1'
    Assert-Eq $script:Fx.EnsErr[0] $script:EnsProblemLine 'the fixed line'
    Assert-Eq @($script:Fx.EnsErr).Count 1 'one line'
    $c = New-EnsureCase 'path'
    $script:Fx.EnsInstallerThrow = $true
    Assert-Eq (Run-Ensure $c) 'problem' 'installer throws'
    Assert-Eq @($script:Fx.EnsErr).Count 1 'one line'
    Assert-WorkClean $c
    $c = New-EnsureCase 'path'
    Set-StubBin $c '0.0.9'
    $script:Fx.EnsProcs = 'THROW'
    Assert-Eq (Run-Ensure $c) 'problem' 'process listing fails'
    Assert-Eq @($script:Fx.EnsErr).Count 1 'one line'
    $c = New-EnsureCase 'path'
    $script:Fx.EnsInstallerExit = 4
    Assert-Eq (Run-Ensure $c) 'deferred' 'a busy installer reads as the deferral'
    Assert-Eq $script:Fx.EnsErr[0] 'update deferred: close Host sessions and run install.ps1 -Action Update' 'the fixed line'
}

Row 'ensure: a NotReaped installer keeps the temporary files and a NotReaped version probe stops before any work; one fixed line, nothing echoed' {
    function Invoke-EnsureNative([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        return @{ Exit = -1; Out = 'LEAK_ENSURE_OUT'; NotReaped = $true }
    }
    function Invoke-EnsureInstaller([string]$ScriptPath, [string]$ReleaseJsonPath) { return (& $script:RealEnsureInstaller $ScriptPath $ReleaseJsonPath) }
    $c = New-EnsureCase 'path'
    Assert-Eq (Run-Ensure $c) 'not-reaped' 'outcome with the installer step'
    $f = $script:Fx
    Assert-Eq @($f.EnsErr).Count 1 'one stderr line'
    Assert-Eq $f.EnsErr[0] $script:EnsProblemLine 'the fixed line only'
    $dirs = @([IO.Directory]::GetDirectories($c.Work))
    Assert-Eq $dirs.Count 1 'the work directory was kept'
    Assert-True (Test-Entry (Member $dirs[0] 'install.ps1')) 'the downloaded script was kept'
    # The version probe: the real Get-EnsureInstalledVersion must not turn NotReaped into "missing" and go on to install.
    function Get-EnsureInstalledVersion([string]$BinDir) { return (& $script:RealEnsureInstalledVersion $BinDir) }
    $c2 = New-EnsureCase 'path'
    Set-StubBin $c2 '0.0.9'
    Assert-Eq (Run-Ensure $c2) 'not-reaped' 'outcome with the version probe'
    Assert-Eq @($script:Fx.EnsInstallerCalls).Count 0 'no installer ran'
    Assert-Eq @([IO.Directory]::GetFileSystemEntries($c2.Work)).Count 0 'no work directory was created'
}

Row 'ensure: the hook never writes child-not-reaped (NotReaped installer, NotReaped version probe, busy lock); only the fixed problem line is printed' {
    function Invoke-EnsureNative([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        return @{ Exit = -1; Out = 'LEAK_ENSURE_OUT'; NotReaped = $true }
    }
    function Invoke-EnsureInstaller([string]$ScriptPath, [string]$ReleaseJsonPath) { return (& $script:RealEnsureInstaller $ScriptPath $ReleaseJsonPath) }
    function Get-EnsureInstalledVersion([string]$BinDir) { return (& $script:RealEnsureInstalledVersion $BinDir) }
    $c = New-EnsureCase 'path'
    Assert-Eq (Run-Ensure $c) 'not-reaped' 'installer step NotReaped'
    Assert-True (Test-Entry $c.Root) 'the root exists (the hook wrote expected-version)'
    Assert-Gone $c @('child-not-reaped')
    Assert-Eq (@($script:Fx.EnsErr) -join $script:LF) $script:EnsProblemLine 'the fixed line only'
    $c2 = New-EnsureCase 'path'
    Set-StubBin $c2 '0.0.9'
    Assert-Eq (Run-Ensure $c2) 'not-reaped' 'version probe NotReaped'
    Assert-Gone $c2 @('child-not-reaped')
    # A busy lock (an unconfirmed installer may still hold it): the hook neither waits for it nor writes anything.
    function Invoke-EnsureNative([string]$File, [string[]]$ArgList, [int]$TimeoutSec, [int]$OutCap = 65536) {
        $script:Fx['HeldLock'] = Hold-Lock $script:tc
        return @{ Exit = -1; Out = 'LEAK_ENSURE_OUT'; NotReaped = $true }
    }
    $c3 = New-EnsureCase 'path'
    try {
        Assert-Eq (Run-Ensure $c3) 'not-reaped' 'installer step NotReaped with the lock held'
        Assert-Gone $c3 @('child-not-reaped')
    } finally {
        if ($null -ne $script:Fx['HeldLock']) { $script:Fx['HeldLock'].Dispose() }
    }
    Assert-True ($null -eq (Get-Command -Name 'Write-EnsureMarker' -ErrorAction SilentlyContinue)) 'the hook has no marker writer'
}

Row 'ensure: an existing marker stops the hook with the fixed problem line before any state change; deleted by hand, the hook runs again' {
    $c = New-EnsureCase 'path'
    [void][IO.Directory]::CreateDirectory($c.Root)
    [IO.File]::WriteAllText((Member $c.Root 'child-not-reaped'), 'x')
    $before = Get-Snapshot $c.Root
    Assert-Eq (Run-Ensure $c) 'marker' 'outcome'
    $f = $script:Fx
    Assert-Eq @($f.EnsErr).Count 1 'one stderr line'
    Assert-Eq $f.EnsErr[0] $script:EnsProblemLine 'the existing fixed line'
    Assert-Eq @($f.EnsInstallerCalls).Count 0 'no installer ran'
    Assert-Gone $c @('expected-version', 'bin')
    Assert-Eq (Get-Snapshot $c.Root) $before 'no state change (no expected-version, the marker kept)'
    Assert-WorkClean $c
    [IO.File]::Delete((Member $c.Root 'child-not-reaped'))
    $f.EnsErr = @()
    Assert-Eq (Run-Ensure $c) 'updated' 'after the manual deletion the hook proceeds'
}

function Invoke-ChildEnsure($c) {
    $hooks = Member $c.Plugin 'hooks'
    [void][IO.Directory]::CreateDirectory($hooks)
    $script1 = Member $hooks 'ensure.ps1'
    [IO.File]::Copy($tEnsureScript, $script1, $true)
    $hostExe = Member $PSHOME 'powershell.exe'
    if ($PSVersionTable.PSEdition -eq 'Core') { $hostExe = Member $PSHOME 'pwsh.exe' }
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $hostExe
    $psi.Arguments = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File ' + (ConvertTo-ArgText $script1)
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.EnvironmentVariables['LOCALAPPDATA'] = $c.Dir
    $psi.EnvironmentVariables['TEMP'] = $c.Work
    $psi.EnvironmentVariables['TMP'] = $c.Work
    $p = [System.Diagnostics.Process]::Start($psi)
    $o = $p.StandardOutput.ReadToEndAsync()
    $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(120000)) { try { $p.Kill() } catch { }; throw 'the child ensure.ps1 run timed out' }
    $p.WaitForExit()
    [void]$o.Wait(10000)
    [void]$e.Wait(10000)
    $res = @{ Exit = $p.ExitCode; Out = [string]$o.Result; Err = [string]$e.Result }
    $p.Dispose()
    return $res
}

Row 'ensure child process: a malformed release.json exits 0 with nothing on stdout or stderr' {
    $c = New-EnsureCase 'path'
    [IO.File]::WriteAllText($c.Json, 'nope')
    $r = Invoke-ChildEnsure $c
    Assert-Eq $r.Exit 0 'exit code'
    Assert-Eq $r.Out '' 'stdout empty'
    Assert-Eq $r.Err '' 'stderr empty'
    Assert-True (-not (Test-Entry $c.Root)) 'root not created'
}

Row 'ensure child process: a script hash mismatch exits 0, stdout empty, one fixed stderr line, expected-version written' {
    $c = New-EnsureCase 'path'
    [IO.File]::AppendAllText((Member (Get-AssetDir $c '0.1.0') 'install.ps1'), '# changed')
    $r = Invoke-ChildEnsure $c
    Assert-Eq $r.Exit 0 'exit code'
    Assert-Eq $r.Out '' 'stdout empty'
    Assert-Eq $r.Err.Trim() $script:EnsProblemLine 'the one fixed line'
    Assert-Eq ([Convert]::ToBase64String([IO.File]::ReadAllBytes((Member $c.Root 'expected-version')))) $tExpectedBytes 'expected-version written'
    Assert-Gone $c @('bin', 'staging', 'install.ps1')
    Assert-Eq @([IO.Directory]::GetFileSystemEntries($c.Work)).Count 0 'the hook cleaned its temporary directory'
}

Row 'ensure chained: root absent, hook copy of install.ps1 from path, installer copy of payloads and SHA256SUMS from path' {
    $c = New-EnsureCase 'path'
    $script:Fx.EnsInstallerHook = {
        param($s, $j)
        $script:Fx.EnsInstallerExit = (Invoke-Installer -Root $script:tc.Root -Action Update -ReleaseJson $j)
    }
    Assert-True (-not (Test-Entry $c.Root)) 'root starts absent'
    Assert-Eq (Run-Ensure $c) 'updated' (Out-All)
    $f = $script:Fx
    Assert-Eq $f.EnsInstallerCalls[0].ExpectedBytes $tExpectedBytes 'expected-version written before the installer ran'
    Assert-Eq ([Convert]::ToBase64String([IO.File]::ReadAllBytes((Member $c.Root 'expected-version')))) $tExpectedBytes 'expected-version on disk'
    Assert-Bin $c $c.H 'chained'
    Assert-Eq @($f.SetupCalls).Count 1 'setup ran'
    Assert-Eq @($f.Urls).Count 0 'no installer request'
    Assert-Eq @($f.EnsUrls).Count 0 'no hook request'
    Assert-Eq @($f.GhCalls).Count 0 'gh not run'
    Assert-Eq @($f.EnsErr).Count 0 'nothing on stderr'
    Assert-Gone $c @('staging', 'bin.old', 'install.ps1.old')
    $f.EnsInstallerHook = $null
    $f.EnsInstallerCalls = @()
    Assert-Eq (Run-Ensure $c) 'current' 'a second hook run finds the same version'
    Assert-Eq @($f.EnsInstallerCalls).Count 0 'and runs nothing'
}

# ==== Native runners and the script body (short real child processes, bounded) ===========================================

function Get-HostExe {
    $exe = Member $PSHOME 'powershell.exe'
    if ($PSVersionTable.PSEdition -eq 'Core') { $exe = Member $PSHOME 'pwsh.exe' }
    return $exe
}

Row 'native: Invoke-Native and Invoke-EnsureNative return exit code and output, quote arguments and stop a timeout' {
    foreach ($runner in @('Invoke-Native', 'Invoke-EnsureNative')) {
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

foreach ($runner in @('Invoke-Native', 'Invoke-EnsureNative')) {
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
        if ($runner -eq 'Invoke-Native') {
            Assert-Eq $x.R.Err.Length $script:NativeErrCap 'stderr kept only up to its cap'
        }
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

foreach ($stopper in @('Stop-NativeChild', 'Stop-EnsureChild')) {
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

Row 'not reaped: a real Invoke-Native overflow with a descendant holding the pipe stops the installer with exit 3, leaves the guard and the tree unchanged' {
    $c = New-Case
    $h1 = Install-Version $c '0.1.0'
    [void](Setup-Online $c '0.2.0')
    $gp = Member $c.Dir 'ovfsetup.pid'
    $code = '$psi = New-Object System.Diagnostics.ProcessStartInfo; $psi.FileName = ''HOSTEXE''; $psi.Arguments = ''-NoProfile -NonInteractive -Command Start-Sleep -Seconds 40''; $psi.UseShellExecute = $false; $g = [System.Diagnostics.Process]::Start($psi); Set-Content -LiteralPath ''GPIDFILE'' -Value $g.Id; [Console]::Out.Write((''x'' * 5000))'
    $script:Fx['OvfCode'] = $code.Replace('HOSTEXE', (Get-HostExe)).Replace('GPIDFILE', $gp)
    function Invoke-GatewaySetup([string]$GatewayExe) {
        $script:Fx.SetupCalls += $GatewayExe
        return (Invoke-Native (Get-HostExe) @('-NoProfile', '-NonInteractive', '-Command', $script:Fx['OvfCode']) 30 1000)
    }
    $script:Fx.Hooks['before-setup'] = { $script:Fx['AtSetup'] = (Get-Snapshot $script:tc.Root) }
    try {
        $code = Run-Install $c @{ Action = 'Update'; Version = 'v0.2.0' }
        # Everything below is asserted before the emergency cleanup in the finally block.
        Assert-NotReapedStop $c $code
        Assert-Eq @($script:Fx.SetupCalls).Count 1 'the real runner was used once'
        Assert-True ($null -ne (Get-Process -Id ([int]([IO.File]::ReadAllText($gp).Trim())) -ErrorAction SilentlyContinue)) 'the descendant is indeed still alive'
        $marker = Member $c.Root 'child-not-reaped'
        Assert-True ([IO.File]::Exists($marker)) 'the guard was left in place'
        [IO.File]::Delete($marker)
        Assert-Eq (Get-Snapshot $c.Root) $script:Fx['AtSetup'] 'the tree is exactly as it was when setup started'
        Assert-True (Test-Entry (Member $c.Root 'bin.old')) 'bin.old kept'
        Assert-True (Test-Entry (Member $c.Root 'staging')) 'staging kept'
        Assert-LockFree $c
    } finally {
        if ([IO.File]::Exists($gp)) { Stop-Process -Id ([int]([IO.File]::ReadAllText($gp).Trim())) -Force -ErrorAction SilentlyContinue }
    }
}


function Invoke-ChildInstall($c, [string[]]$ArgList) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = Get-HostExe
    $psi.Arguments = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File ' + (ConvertTo-ArgText $tInstallScript) + ' ' + ((@($ArgList) | ForEach-Object { ConvertTo-ArgText $_ }) -join ' ')
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.EnvironmentVariables['LOCALAPPDATA'] = $c.Dir
    $p = [System.Diagnostics.Process]::Start($psi)
    $o = $p.StandardOutput.ReadToEndAsync()
    $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(120000)) { try { $p.Kill() } catch { }; throw 'the child install.ps1 run timed out' }
    $p.WaitForExit()
    [void]$o.Wait(10000)
    [void]$e.Wait(10000)
    $res = @{ Exit = $p.ExitCode; Out = [string]$o.Result; Err = [string]$e.Result }
    $p.Dispose()
    return $res
}

Row 'script body: run as a file, a usage error exits 2 and an Uninstall of an absent root exits 0 (own LOCALAPPDATA, no root created)' {
    $c = New-Case
    $r = Invoke-ChildInstall $c @('-Action', 'Bogus')
    Assert-Eq $r.Exit 2 ('usage ' + $r.Err)
    Assert-Has $r.Err 'usage' 'closed identifier'
    $r = Invoke-ChildInstall $c @('-Action', 'Uninstall')
    Assert-Eq $r.Exit 0 ('uninstall ' + $r.Err)
    Assert-True (-not (Test-Entry $c.Root)) 'root not created'
}

Row 'script body: an undeclared argument (unknown switch or extra positional) exits 2 before any action and leaves an installed tree unchanged' {
    $c = New-Case
    [void](Install-Version $c '0.1.0')
    Populate-State $c
    $before = Get-Snapshot $c.Root
    # Every row names -Action Uninstall, so a missing check would remove the tree (and never touch the network).
    foreach ($a in @(
        @('-Action', 'Uninstall', '-Bogus'),
        @('-Action', 'Uninstall', '-Bogus', 'CANARY_ARG_7741'),
        @('-Action', 'Uninstall', '-Yes', '-Purge', '-Nope'),
        @('Uninstall', '', '', 'CANARY_ARG_7742'),
        @('-Action', 'Uninstall', '-Version', '', '-ReleaseJson', '', 'CANARY_ARG_7743'))) {
        $r = Invoke-ChildInstall $c $a
        $label = ($a -join ' ')
        Assert-Eq $r.Exit 2 ('exit code for [' + $label + '] ' + $r.Err)
        Assert-Has $r.Err 'usage' 'the fixed usage line'
        Assert-Lacks ($r.Out + $r.Err) 'CANARY_ARG' 'a value is never printed'
        Assert-Lacks ($r.Out + $r.Err) 'Bogus' 'a name is never printed'
        Assert-Eq (Get-Snapshot $c.Root) $before ('installed tree unchanged after [' + $label + ']')
    }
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
