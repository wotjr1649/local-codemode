# Tests for the -Compare form of crates/codemode-cli/tests/fixtures/residue-snapshot.ps1 (change reliability-0.3.1, spec S4
# and S9). Plain assertions, one printed line per row, a nonzero exit when any row fails:
#   pwsh -NoProfile -File scripts/residue-snapshot.tests.ps1
# Every snapshot is synthetic and written under the ignored .local\residue-tests\<random>. Nothing reads this PC's state.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$tRepo = [IO.Path]::GetFullPath([IO.Path]::Combine($PSScriptRoot, '..'))
$tScript = [IO.Path]::Combine($tRepo, 'crates', 'codemode-cli', 'tests', 'fixtures', 'residue-snapshot.ps1')
$tBase = [IO.Path]::Combine($tRepo, '.local', 'residue-tests', [Guid]::NewGuid().ToString('N').Substring(0, 8))
[void][IO.Directory]::CreateDirectory($tBase)
$tPwsh = [IO.Path]::Combine($PSHOME, 'pwsh.exe')

# Synthetic AppContainer SIDs: one of an app registered before the run, one that nothing registered.
$known = 'S-1-15-2-1-1'
$unknown = 'S-1-15-2-2-2'

function New-Snapshot {
    return [ordered]@{
        at = '2026-01-01T00:00:00Z'
        mappings = @([ordered]@{ sid = $known; moniker = 'app.known' })
        storage = @('app.known')
        packages = @('pkg.one')
        families = @()
        acno = @('S-1-15-2-3-3')
        acno_last_status = '0x8000001A'
        acl = @([ordered]@{ path = '.'; sddl = 'D:(A;;FA;;;SY)' })
        runs = @()
        procs = @()
        read_errors = 0
    }
}

$script:tRows = 0
$script:tFailed = 0

# Compares the two snapshots, each the base one after its edit, and checks the exit code and the output lines named.
function Row([string]$Label, [int]$Exit, [scriptblock]$EditBefore, [scriptblock]$EditAfter, [string[]]$Lines) {
    $script:tRows++
    $files = foreach ($edit in @($EditBefore, $EditAfter)) {
        $snapshot = New-Snapshot
        [void](& $edit $snapshot)
        $file = [IO.Path]::Combine($tBase, ('{0}-{1}.json' -f $script:tRows, [Guid]::NewGuid().ToString('N').Substring(0, 6)))
        $snapshot | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $file -Encoding utf8NoBOM
        $file
    }
    Check $Label $Exit $files $Lines
}

function Check([string]$Label, [int]$Exit, [string[]]$Files, [string[]]$Lines) {
    $out = @(& $tPwsh -NoProfile -NonInteractive -File $tScript -Compare @Files 2>&1 | ForEach-Object { [string]$_ })
    $code = $LASTEXITCODE
    $text = $out -join "`n"
    $why = @()
    if ($code -ne $Exit) { $why += "exit $code, expected $Exit" }
    foreach ($line in $Lines) { if ($out -cnotcontains $line) { $why += "no line '$line'" } }
    # Neither a SID nor a path may be printed, whatever the outcome.
    if ($text -match 'S-1-' -or $text.Contains($tBase)) { $why += 'a SID or a path was printed' }
    if ($why.Count -eq 0) {
        Write-Host ('ok   ' + $Label)
    } else {
        $script:tFailed++
        Write-Host ('FAIL ' + $Label + ' :: ' + ($why -join '; '))
    }
}

$same = { }
$groups = 'mappings', 'storage', 'packages', 'acno', 'acl', 'runs', 'procs'
$quiet = @($groups | ForEach-Object { if ($_ -in 'mappings', 'storage', 'packages', 'acno') { "$_ added=0 removed=0 other_app=0" } else { "$_ added=0 removed=0" } })

Row 'equal snapshots' 0 $same $same $quiet
Row 'the entry of an app registered before the run' 0 $same { param($s) $s.acno += $known } @('acno added=0 removed=0 other_app=1')
Row 'its SID in another case' 0 $same { param($s) $s.acno += $known.ToLowerInvariant() } @('acno added=0 removed=0 other_app=1')
Row 'an entry that nothing registered' 1 $same { param($s) $s.acno += $unknown } @('acno added=1 removed=0 other_app=0')
# A SID registered during the run is in the after snapshot only, so it is no one's.
Row 'an entry registered during the run' 1 $same {
    param($s)
    $s.acno += $unknown
    $s.mappings += [ordered]@{ sid = $unknown; moniker = 'app.new' }
} @('acno added=1 removed=0 other_app=0', 'mappings added=1 removed=0 other_app=0')
# Conformance section 3: a removed named-object entry is Windows deferred cleanup.
Row 'a removed named-object entry' 0 $same { param($s) $s.acno = @() } @('acno added=0 removed=1 other_app=0')
Row 'a new run directory' 1 $same { param($s) $s.runs = @('run-1') } @('runs added=1 removed=0')
Row 'a removed run directory' 1 { param($s) $s.runs = @('run-1') } $same @('runs added=0 removed=1')
Row 'a new mapping' 1 $same { param($s) $s.mappings += [ordered]@{ sid = $unknown; moniker = 'app.new' } } @('mappings added=1 removed=0 other_app=0')
Row 'a new storage key' 1 $same { param($s) $s.storage += 'app.new' } @('storage added=1 removed=0 other_app=0')
Row 'a new package directory' 1 $same { param($s) $s.packages += 'pkg.two' } @('packages added=1 removed=0 other_app=0')
Row 'a changed access list' 1 $same { param($s) $s.acl[0].sddl = 'D:(A;;FA;;;WD)' } @('acl added=1 removed=1')
Row 'a new process' 1 $same { param($s) $s.procs = @([ordered]@{ name = 'codemode'; pid = 4 }) } @('procs added=1 removed=0')

# Installed apps (conformance section 3): the snapshot lists each family name with the SID derived from it. The SIDs here
# are synthetic; $app stands for the derived one.
$app = 'S-1-15-2-7-7'
$family = 'Contoso.App_0123456789abc'
$listed = { param($s) $s.families = @([ordered]@{ name = $family; sid = $app }) }
function Add-App($s, [string]$Sid = $app, [string]$Moniker = $family) {
    $s.mappings += [ordered]@{ sid = $Sid; moniker = $Moniker }
    $s.storage += $Moniker
    $s.packages += $Moniker
}
$installedApp = { param($s) & $listed $s; Add-App $s }
$otherApp = @('mappings added=0 removed=0 other_app=1', 'storage added=0 removed=0 other_app=1', 'packages added=0 removed=0 other_app=1')
$appAdded = @('mappings added=1 removed=0 other_app=0', 'storage added=1 removed=0 other_app=0', 'packages added=1 removed=0 other_app=0')
$appRemoved = @('mappings added=0 removed=1 other_app=0', 'storage added=0 removed=1 other_app=0', 'packages added=0 removed=1 other_app=0')

Row 'an app installed during the run' 0 $same $installedApp $otherApp
Row 'an app removed during the run' 0 $installedApp $same $otherApp
Row 'its names in another case' 0 $same {
    param($s)
    & $listed $s
    Add-App $s $app.ToLowerInvariant() $family.ToUpperInvariant()
} $otherApp
Row 'an installed app without a mapping' 0 $same { param($s) & $listed $s; $s.packages += $family } @('packages added=0 removed=0 other_app=1')
Row 'the named object of an app installed during the run' 0 $same { param($s) & $installedApp $s; $s.acno += $app } @('acno added=0 removed=0 other_app=1')
Row 'a named object by the derived SID alone' 0 $same { param($s) & $listed $s; $s.acno += $app } @('acno added=0 removed=0 other_app=1')
Row 'a changed family list alone' 0 $same $listed $quiet

Row 'an unknown moniker added' 1 $listed { param($s) & $listed $s; Add-App $s $unknown 'app.new' } $appAdded
Row 'an unknown moniker removed' 1 { param($s) & $listed $s; Add-App $s $unknown 'app.new' } $listed $appRemoved
Row 'a mapping without a moniker' 1 $listed { param($s) & $listed $s; $s.mappings += [ordered]@{ sid = $unknown; moniker = $null } } @('mappings added=1 removed=0 other_app=0')
Row 'an entry of our own beside an app' 1 $same {
    param($s)
    & $installedApp $s
    Add-App $s $unknown 'run.moniker'
    $s.acno += $app
    $s.acno += $unknown
} @('mappings added=1 removed=0 other_app=1', 'storage added=1 removed=0 other_app=1', 'packages added=1 removed=0 other_app=1', 'acno added=1 removed=0 other_app=1')
Row 'an installed name with another SID, added' 1 $listed { param($s) & $listed $s; Add-App $s $unknown } $appAdded
Row 'an installed name with another SID, removed' 1 { param($s) & $listed $s; Add-App $s $unknown } $listed $appRemoved
$foreign = { param($s) & $listed $s; $s.mappings += [ordered]@{ sid = $unknown; moniker = $family } }
Row 'a storage key whose standing mapping has another SID' 1 $foreign { param($s) & $foreign $s; $s.storage += $family } @('storage added=1 removed=0 other_app=0')
Row 'a package directory whose standing mapping has another SID' 1 { param($s) & $foreign $s; $s.packages += $family } $foreign @('packages added=0 removed=1 other_app=0')
Row 'one of two mappings of the name has another SID' 1 $same {
    param($s)
    & $installedApp $s
    $s.mappings += [ordered]@{ sid = $unknown; moniker = $family }
} @('mappings added=1 removed=0 other_app=1', 'storage added=1 removed=0 other_app=0', 'packages added=1 removed=0 other_app=0')
# A linguistic comparison would call these two names equal (U+200B is ignorable in it).
$lookalike = $family.Insert(3, [string][char]0x200B)
Row 'a name that differs from a family by an ignorable character' 1 $listed { param($s) & $listed $s; $s.packages += $lookalike } @('packages added=1 removed=0 other_app=0')
# Added entries are judged against the after snapshot, removed ones against the before snapshot.
Row 'added, the family listed only before' 1 $listed { param($s) Add-App $s } $appAdded
Row 'removed, the family listed only after' 1 { param($s) Add-App $s } $listed $appRemoved
Row 'a named object, the family listed only before' 1 $listed { param($s) $s.acno += $app } @('acno added=1 removed=0 other_app=0')
# The rule is for mappings, storage, packages and named objects only.
Row 'a run directory named as an installed family' 1 $listed { param($s) & $listed $s; $s.runs = @($family) } @('runs added=1 removed=0')

$failedRead = { param($s) $s.read_errors = 1 }
Row 'a read error in both' 2 $failedRead $failedRead @()
$cut = { param($s) $s.acno_last_status = '0xC0000022' }
Row 'a listing cut short in both' 2 $cut $cut @()
foreach ($field in (New-Snapshot).Keys) {
    $drop = [scriptblock]::Create("param(`$s) `$s.Remove('$field')")
    Row "no $field in the after snapshot" 2 $same $drop @()
    Row "no $field in the before snapshot" 2 $drop $same @()
}
Row 'a group that is no list' 2 $same { param($s) $s.acno = $null } @()
Row 'a family list that is no list' 2 $same { param($s) $s.families = $null } @()

$good = [IO.Path]::Combine($tBase, 'good.json')
New-Snapshot | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $good -Encoding utf8NoBOM
$broken = [IO.Path]::Combine($tBase, 'broken.json')
Set-Content -LiteralPath $broken -Value '{' -Encoding utf8NoBOM
$script:tRows += 3
Check 'a file that is not there' 2 @($good, [IO.Path]::Combine($tBase, 'none.json')) @()
Check 'a file that is not JSON' 2 @($good, $broken) @()
Check 'one file only' 2 @($good) @()

if ($script:tFailed -eq 0) {
    Remove-Item -LiteralPath $tBase -Recurse -Force
    $parent = [IO.Path]::GetDirectoryName($tBase)
    if (@([IO.Directory]::GetFileSystemEntries($parent)).Count -eq 0) { [IO.Directory]::Delete($parent, $false) }
} else {
    Write-Host ('kept for inspection: ' + $tBase)
}
Write-Host ('rows: ' + $script:tRows + ' failed: ' + $script:tFailed)
if ($script:tFailed -gt 0) { exit 1 }
exit 0
