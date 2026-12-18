# 커밋 전 개인정보 점검. 인덱스(커밋될 내용)에서 이 PC의 사용자 SID·계정 경로·호스트 이름과, 실제 형식의
# 도메인 SID·개인 웹메일 주소를 찾는다. 비교할 값은 실행할 때 이 PC에서 읽고 저장소에 두지 않으며, 찾은 값은
# 출력하지 않고 종류·파일·개수만 출력한다. 하나라도 있으면 종료 코드 1이다(.git/hooks/pre-commit이 부른다).
# 시험용 합성 SID(S-1-5-21-1-2-3-1001처럼 짧은 하위 권한, 1111111111-2222222222처럼 한 숫자만 반복한 하위 권한)는
# 걸리지 않는다. 계정 경로는 끝 구분자 없이 단어 경계로 찾는다(뒤에 구분자·따옴표·공백·줄 끝이 와도 잡고, 더 긴
# 이름의 앞부분은 잡지 않는다). 비교 이름은 로그인 이름과 USERPROFILE의 마지막 폴더 이름이다.
# shortcut: -I는 UTF-16·NUL 포함 파일을 건너뛴다. 그런 텍스트 파일을 추적하게 되면 인코딩을 바꿔 검사한다.
# m2-followups R6: one shared scan function runs every git grep and fails closed (only git exit 0 or 1 with an empty
# standard error counts; anything else prints "scan-failed <kind> <scope> exit=<n>" and ends with exit 1 after the other
# scans ran). The kind os-build compares this PC's build and revision (read from the registry at run time, stored
# nowhere) against the index and the tracked working tree as two separate scopes; every other kind scans the index only.
# Output is kind, scope, file and count, never a value. -SelfTest uses synthetic values in a temporary repository.
#Requires -Version 7
param([switch]$SelfTest)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$LF = [string][char]10

# Runs one git command and returns @{ Exit; Lines } or @{ Failed = <exit or -1> }. Git's own text never leaves this
# function. A null GitDir leaves repository discovery to git (used only to find the repository).
function Invoke-Git($Ctx, [string[]]$GitArgs, [string]$GitDir) {
    try {
        $psi = [Diagnostics.ProcessStartInfo]::new($Ctx.Git)
        $psi.WorkingDirectory = $Ctx.WorkTree
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
        $psi.StandardErrorEncoding = [Text.UTF8Encoding]::new($false)
        if ($GitDir) {
            $psi.Environment['GIT_DIR'] = $GitDir
            $psi.Environment['GIT_WORK_TREE'] = $Ctx.WorkTree
        }
        foreach ($e in $Ctx.Env.GetEnumerator()) { $psi.Environment[$e.Key] = $e.Value }
        foreach ($a in $GitArgs) { $psi.ArgumentList.Add($a) }
        $p = [Diagnostics.Process]::Start($psi)
        $out = $p.StandardOutput.ReadToEndAsync()
        $err = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(120000)) { $p.Kill($true); return @{ Failed = -1 } }
        if (-not ($out.Wait(30000) -and $err.Wait(30000))) { return @{ Failed = -1 } }
        $code = $p.ExitCode
        if ($code -notin 0, 1 -or $err.Result.Length -gt 0) { return @{ Failed = $code } }
        @{ Exit = $code; Lines = @($out.Result -split "\r?\n" | Where-Object { $_ }) }
    } catch {
        @{ Failed = -1 }
    }
}

# The shared scan: one check in one scope. Returns @{ Failed = <exit> } or @{ Hits = <File, Match objects> }.
function Invoke-Scan($Ctx, $Check, [string]$Scope) {
    $flags = @('-I', '-i', '-o', $Check.Mode)
    if ($Scope -eq 'index') { $flags = @('--cached') + $flags }
    if ($Check.ContainsKey('Word')) { $flags += '-w' }
    $r = Invoke-Git $Ctx (@('grep') + $flags + @('-e', $Check.Value)) $Ctx.GitDir[$Scope]
    if ($r.ContainsKey('Failed')) { return @{ Failed = $r.Failed } }
    $hits = foreach ($line in $r.Lines) {
        $at = $line.IndexOf(':')
        if ($at -lt 1) { return @{ Failed = $r.Exit } }
        [pscustomobject]@{ File = $line.Substring(0, $at); Match = $line.Substring($at + 1) }
    }
    @{ Hits = @($hits) }
}

# ERE for this PC's pair: the dotted pair, or the "build" and "revision" members on one line (either order). Both
# numbers are whole digit runs. Build and revision are digit strings, so they are safe inside the pattern.
function Get-OsBuildPattern([string]$B, [string]$R) {
    $sep = '[[:space:]]*:[[:space:]]*'
    $bm = '"build"' + $sep + $B
    $rm = '"revision"' + $sep + $R
    '(^|[^0-9])' + $B + '\.' + $R + '([^0-9]|$)|' + $bm + '[^0-9].*' + $rm + '([^0-9]|$)|' + $rm + '[^0-9].*' + $bm + '([^0-9]|$)'
}

# True when a file name holds any comparison value (so the name itself must not be printed). Same values as the checks.
function Test-NameSensitive([string]$Name, $Checks, $Facts) {
    foreach ($c in $Checks) {
        if (-not $c.Value) { continue }
        if ($c.Kind -eq 'os-build') {
            foreach ($d in $Facts.OsBuild.Build, $Facts.OsBuild.Revision) { if ($Name -match ('(?<![0-9])' + $d + '(?![0-9])')) { return $true } }
        } elseif ($c.Mode -eq '-F') {
            if ($Name.IndexOf($c.Value, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
        } elseif ($Name -match $c.Value) { return $true }
    }
    $false
}

# Deletes a temporary tree and confirms it is gone; $false when it still exists.
function Remove-TempTree([string]$Path) {
    for ($i = 0; $i -lt 3; $i++) {
        try { Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction Stop } catch { Start-Sleep -Milliseconds 300 }
        if (-not (Test-Path -LiteralPath $Path)) { return $true }
    }
    $false
}

# Facts: Sid, Names, Computer and OsBuild (@{ Build; Revision } or $null when unreadable).
function Get-PrivacyReport($Ctx, $Facts) {
    $lines = [Collections.Generic.List[string]]::new()
    $found = 0
    $broken = 0
    $ids = @{}
    $paths = foreach ($n in @($Facts.Names | Sort-Object -Unique)) {
        foreach ($p in "Users\$n", "Users/$n", "Users\\$n") {
            @{ Kind = 'account-path'; Mode = '-F'; Value = $p; Word = $true }
        }
    }
    $checks = @(
        @{ Kind = 'user-sid'; Mode = '-F'; Value = $Facts.Sid }
    ) + @($paths) + @(
        @{ Kind = 'host-name'; Mode = '-F'; Value = $Facts.Computer; Word = $true }
        @{ Kind = 'domain-sid'; Mode = '-E'; Value = 'S-1-5-21-[0-9]{6,}-[0-9]{6,}-[0-9]{6,}' }
        @{ Kind = 'webmail'; Mode = '-E'; Value = '[A-Za-z0-9._%+-]+@(gmail|naver|daum|hanmail|kakao|outlook|hotmail|live|yahoo|icloud|proton)\.[A-Za-z.]+' }
    )
    if ($Facts.OsBuild) {
        $checks += @{ Kind = 'os-build'; Mode = '-E'; Value = (Get-OsBuildPattern $Facts.OsBuild.Build $Facts.OsBuild.Revision); Scopes = @('index', 'tree') }
    } else {
        $lines.Add('privacy-check: os-build-unreadable')
        $broken++
    }
    foreach ($c in $checks) {
        if (-not $c.Value) { continue }
        $scopes = if ($c.ContainsKey('Scopes')) { $c.Scopes } else { @('index') }
        foreach ($scope in $scopes) {
            $s = Invoke-Scan $Ctx $c $scope
            if ($s.ContainsKey('Failed')) {
                $lines.Add("privacy-check: scan-failed $($c.Kind) $scope exit=$($s.Failed)")
                $broken++
                continue
            }
            $hits = $s.Hits
            if ($c.Kind -eq 'domain-sid') {
                $hits = @($hits | Where-Object { $_.Match.Split('-')[4..6] -notmatch '^(\d)\1+$' })
            }
            foreach ($g in @($hits | Group-Object File)) {
                $shown = $g.Name
                # A name git returns quoted (escaped bytes) is never decoded or echoed.
                if ($shown.StartsWith('"') -or (Test-NameSensitive $shown $checks $Facts)) {
                    if (-not $ids.ContainsKey($shown)) { $ids[$shown] = "[withheld-file-$($ids.Count + 1)]" }
                    $shown = $ids[$shown]
                }
                $lines.Add("privacy-check: $($c.Kind) $scope $shown x$($g.Count)")
                $found++
            }
        }
    }
    $body = $lines.ToArray()
    if ($found) { $lines.Add('privacy-check: personal data found in the index or tracked files; remove it or move it to .local/ or artifacts/.') }
    if ($broken) { $lines.Add('privacy-check: the scan is incomplete; fix the failure above and run it again.') }
    @{ Body = $body; Lines = $lines.ToArray(); Code = [int]([bool]($found + $broken)) }
}

# This PC's build number and revision, or $null when either is unreadable or not a plain number.
function Get-OsBuild {
    try {
        $k = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction Stop
        $b = [string]$k.CurrentBuildNumber
        $r = [string]$k.UBR
        if ($b -match '^[0-9]+$' -and $r -match '^[0-9]+$') { return @{ Build = $b; Revision = $r } }
    } catch { }
    $null
}

function Invoke-SelfTest {
    $script:SelfFail = 0
    function Assert-That([string]$Name, $Cond) {
        if ($Cond) { Write-Host "  PASS $Name" } else { Write-Host "  FAIL $Name"; $script:SelfFail++ }
    }
    # Synthetic values only: a build outside any Windows release, a five-digit and a four-digit revision.
    $build = '77777'
    $rev5 = '54321'
    $rev4 = '4321'
    $facts = { param($r) @{ Sid = 'S-1-5-21-1-2-3-1001'; Names = @('synthuser'); Computer = 'SYNTHHOST'; OsBuild = if ($r) { @{ Build = $build; Revision = $r } } else { $null } } }
    $root = Join-Path ([IO.Path]::GetTempPath()) ('privacy-selftest-' + [guid]::NewGuid().ToString('N'))
    [void](New-Item -ItemType Directory -Path $root)
    $utf8 = [Text.UTF8Encoding]::new($false)
    $ctxOf = { param($repo) @{ Git = 'git'; WorkTree = $repo; GitDir = @{ index = (Join-Path $repo '.git'); tree = (Join-Path $repo '.git') }; Env = @{} } }
    # Makes a repository: Staged files are added, then Work files overwrite the working copy, Loose files stay untracked.
    $repoOf = {
        param($Staged, $Work, $Loose)
        $repo = Join-Path $root ([guid]::NewGuid().ToString('N'))
        [void](New-Item -ItemType Directory -Path $repo)
        git -C $repo init -q *> $null
        foreach ($f in $Staged.Keys) { [IO.File]::WriteAllText((Join-Path $repo $f), $Staged[$f] + $LF, $utf8) }
        git -C $repo add -A *> $null
        foreach ($f in $Work.Keys) { [IO.File]::WriteAllText((Join-Path $repo $f), $Work[$f] + $LF, $utf8) }
        foreach ($f in $Loose.Keys) { [IO.File]::WriteAllText((Join-Path $repo $f), $Loose[$f] + $LF, $utf8) }
        $repo
    }
    # One case: the report body must be exactly the expected lines in order, with the expected code, and the whole
    # output must hold none of the injected numbers, git text or paths.
    $case = {
        param($Name, $Repo, $Facts, $Expect, $Code, $Ctx)
        if (-not $Ctx) { $Ctx = & $ctxOf $Repo }
        $r = Get-PrivacyReport $Ctx $Facts
        $text = $r.Lines -join $LF
        $clean = $text -notmatch '77777|54321|4321|fatal|error|warning|trace|index file|\.git' -and $text -notmatch '[A-Za-z]:[\\/]' -and -not $text.Contains($root)
        Assert-That $Name (($r.Body -join '|') -ceq ($Expect -join '|') -and $r.Code -eq $Code -and $clean)
    }
    $dotted = "a public release number $build.$rev5 in a note"
    $member = '{"build": ' + $build + ', "revision": ' + $rev5 + ', "arch": "x64"}'
    try {
        # 1. Pairs: dotted in the index, JSON members in the tree only, a four-digit revision.
        $repo = & $repoOf @{ 'notes.txt' = $dotted } @{ 'notes.txt' = 'clean' } @{}
        & $case 'dotted pair staged: rejected in the index scope only' $repo (& $facts $rev5) @('privacy-check: os-build index notes.txt x1') 1
        $repo = & $repoOf @{ 'data.json' = '{}' } @{ 'data.json' = $member } @{}
        & $case 'JSON-member pair only in the tracked working copy: rejected in the tree scope only' $repo (& $facts $rev5) @('privacy-check: os-build tree data.json x1') 1
        $repo = & $repoOf @{ 'data.json' = '{"revision": ' + $rev5 + ', "note": 1, "build": ' + $build + '}' } @{} @{}
        & $case 'JSON members in the other order are rejected in both scopes' $repo (& $facts $rev5) @('privacy-check: os-build index data.json x1', 'privacy-check: os-build tree data.json x1') 1
        $repo = & $repoOf @{ 'notes.txt' = "see $build.$rev4" } @{} @{}
        & $case 'four-digit revision pair is rejected too' $repo (& $facts $rev4) @('privacy-check: os-build index notes.txt x1', 'privacy-check: os-build tree notes.txt x1') 1

        # 2. Collisions and boundaries; there is no allowlist.
        $repo = & $repoOf @{ 'notes.txt' = "minimum release $build.$rev5 (KB note)" } @{} @{}
        & $case 'a quoted public release number equal to the pair is rejected' $repo (& $facts $rev5) @('privacy-check: os-build index notes.txt x1', 'privacy-check: os-build tree notes.txt x1') 1
        $repo = & $repoOf @{ 'notes.txt' = "release 10.0.$build.$rev5" } @{} @{}
        & $case 'a longer dotted version holding the pair is rejected' $repo (& $facts $rev5) @('privacy-check: os-build index notes.txt x1', 'privacy-check: os-build tree notes.txt x1') 1
        $other = @(
            "$build.54322", "77778.$rev5", "1$build.$rev5", "$build.$($rev5)0", "$build and $rev5", $build, $rev5,
            ('{"build": ' + $build + ', "revision": 54322}'), ('{"build": 77778, "revision": ' + $rev5 + '}'),
            ('{"build": ' + $build + '0, "revision": ' + $rev5 + '}'), ('{"build": ' + $build + ', "revision": ' + $rev5 + '0}')
        )
        for ($i = 0; $i -lt $other.Count; $i++) {
            $repo = & $repoOf @{ 'notes.txt' = $other[$i] } @{} @{}
            & $case "no match: other pair, boundary or single number (case $i)" $repo (& $facts $rev5) @() 0
        }
        $repo = & $repoOf @{ 'notes.txt' = 'clean' } @{} @{ 'loose.txt' = $dotted }
        & $case 'an untracked file is not scanned' $repo (& $facts $rev5) @() 0
        $repo = & $repoOf @{ 'notes.txt' = 'clean' } @{} @{}
        & $case 'a clean repository exits 0' $repo (& $facts $rev5) @() 0
        $repo = & $repoOf @{ 'notes.txt' = 'S-1-5-21-1-2-3-1001' } @{ 'notes.txt' = 'clean' } @{}
        $r = Get-PrivacyReport (& $ctxOf $repo) (& $facts $rev5)
        Assert-That 'another kind: an index hit is reported with its scope and file' ($r.Body -ceq 'privacy-check: user-sid index notes.txt x1' -and $r.Code -eq 1)
        $repo = & $repoOf @{ 'notes.txt' = 'clean' } @{ 'notes.txt' = 'S-1-5-21-1-2-3-1001' } @{}
        $r = Get-PrivacyReport (& $ctxOf $repo) (& $facts $rev5)
        Assert-That 'another kind: a working-tree-only value is not scanned (index only)' ($r.Lines.Count -eq 0 -and $r.Code -eq 0)

        # 3. Failure paths.
        $repo = & $repoOf @{ 'notes.txt' = 'clean' } @{} @{}
        & $case 'an unreadable registry value is os-build-unreadable, exit 1' $repo (& $facts $null) @('privacy-check: os-build-unreadable') 1
        $repo = & $repoOf @{ 'notes.txt' = $dotted } @{} @{}
        $ctx = & $ctxOf $repo
        $ctx.GitDir = @{ index = (Join-Path $repo '.git'); tree = (Join-Path $root 'no-repository') }
        & $case 'tree scan failure: the index scope still reports its own hit' $repo (& $facts $rev5) @('privacy-check: os-build index notes.txt x1', 'privacy-check: scan-failed os-build tree exit=128') 1 $ctx
        $repo = & $repoOf @{ 'notes.txt' = 'clean' } @{ 'notes.txt' = $dotted } @{}
        $ctx = & $ctxOf $repo
        $ctx.GitDir = @{ index = (Join-Path $root 'no-repository'); tree = (Join-Path $repo '.git') }
        $r = Get-PrivacyReport $ctx (& $facts $rev5)
        Assert-That 'index scan failure of every kind: the tree scope still reports its own hit' (@($r.Body | Where-Object { $_ -cmatch '^privacy-check: scan-failed (user-sid|account-path|host-name|domain-sid|webmail|os-build) index exit=128$' }).Count -eq 8 -and $r.Body -ccontains 'privacy-check: os-build tree notes.txt x1' -and $r.Code -eq 1)
        $repo = & $repoOf @{ 'notes.txt' = $dotted } @{} @{}
        [IO.File]::WriteAllBytes((Join-Path $repo '.git/index'), [byte[]](1..64))
        $r = Get-PrivacyReport (& $ctxOf $repo) (& $facts $rev5)
        Assert-That 'a corrupt index file fails the index scan closed, with no git text' (@($r.Body -cmatch '^privacy-check: scan-failed os-build index exit=\d+$').Count -eq 1 -and $r.Code -eq 1 -and ($r.Lines -join $LF) -notmatch 'corrupt|fatal|\.git')
        $repo = & $repoOf @{ 'notes.txt' = 'clean' } @{} @{}
        $ctx = & $ctxOf $repo
        $ctx.Env = @{ GIT_TRACE = '1' }
        $r = Get-PrivacyReport $ctx (& $facts $rev5)
        Assert-That 'text on git standard error is a scan failure and never reaches the output' ($r.Code -eq 1 -and @($r.Body | Where-Object { $_ -cmatch '^privacy-check: scan-failed ' }).Count -ge 1 -and ($r.Lines -join $LF) -notmatch 'trace|git\.c|grep')
        $ctx = & $ctxOf $repo
        $ctx.Git = Join-Path $root 'no-such-git.exe'
        $r = Get-PrivacyReport $ctx (& $facts $rev5)
        Assert-That 'a git that cannot start is a scan failure' ($r.Code -eq 1 -and $r.Body -ccontains 'privacy-check: scan-failed os-build tree exit=-1' -and ($r.Lines -join $LF) -notmatch '[A-Za-z]:[\\/]')

        # 4. File names that hold a comparison value are never printed (review F1): a fixed identifier stands in.
        $sensitive = "n$build.$rev5.txt"
        $repo = & $repoOf @{ $sensitive = $dotted; 'SYNTHHOST-notes.txt' = 'S-1-5-21-1-2-3-1001'; 'plain.txt' = $dotted } @{} @{}
        $r = Get-PrivacyReport (& $ctxOf $repo) (& $facts $rev5)
        $text = $r.Lines -join $LF
        Assert-That 'a file name holding a comparison value is replaced by a fixed identifier' ($text -notmatch '77777|54321|SYNTHHOST|S-1-5-21' -and $r.Code -eq 1 -and $r.Body -ccontains 'privacy-check: os-build index plain.txt x1' -and @($r.Body | Where-Object { $_ -cmatch '^privacy-check: (os-build|user-sid|host-name) (index|tree) \[withheld-file-\d+\] x1$' }).Count -ge 3)

        # 4b. A name git returns quoted (non-ASCII under core.quotePath) is withheld, never decoded or echoed (re-review RR1).
        $acc = 'synth' + [char]0xE9
        $accFacts = & $facts $rev5
        $accFacts.Names = @($acc)
        $quotedEnv = @{ GIT_CONFIG_COUNT = '1'; GIT_CONFIG_KEY_0 = 'core.quotePath'; GIT_CONFIG_VALUE_0 = 'true' }
        $repo = & $repoOf @{ ($acc + '-notes.txt') = ('Users\' + $acc) } @{} @{}
        $ctx = & $ctxOf $repo
        $ctx.Env = $quotedEnv
        $r = Get-PrivacyReport $ctx $accFacts
        $text = $r.Lines -join $LF
        Assert-That 'a quoted non-ASCII file name is withheld with no literal or encoded form' ($r.Code -eq 1 -and $r.Body -ccontains 'privacy-check: account-path index [withheld-file-1] x1' -and $text -notmatch ('synth|' + [char]0xE9 + '|\\[0-7]{3}|303|251|"'))

        # 5. The real entry point in a child process: forced git failures print fixed vocabulary only (review F2).
        $pwsh = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
        $child = {
            param($Dir, $Env)
            $psi = [Diagnostics.ProcessStartInfo]::new($pwsh)
            foreach ($a in '-NoProfile', '-File', $PSCommandPath) { $psi.ArgumentList.Add($a) }
            $psi.WorkingDirectory = $Dir
            $psi.UseShellExecute = $false
            $psi.RedirectStandardOutput = $true
            $psi.RedirectStandardError = $true
            $psi.Environment['GIT_CEILING_DIRECTORIES'] = $root
            foreach ($e in $Env.GetEnumerator()) { $psi.Environment[$e.Key] = $e.Value }
            $p = [Diagnostics.Process]::Start($psi)
            $o = $p.StandardOutput.ReadToEndAsync()
            $e = $p.StandardError.ReadToEndAsync()
            [void]$p.WaitForExit(120000)
            [void]([Threading.Tasks.Task]::WaitAll(@($o, $e), 30000))
            @{ Code = $p.ExitCode; Out = $o.Result; Err = $e.Result }
        }
        $quiet = { param($c) ($c.Out + $c.Err) -notmatch 'fatal|trace|git\.c|not a git|\.git|[A-Za-z]:[\\/]' -and -not ($c.Out + $c.Err).Contains($root) }
        $plain = Join-Path $root 'not-a-repository'
        [void](New-Item -ItemType Directory -Path $plain)
        $c = & $child $plain @{}
        Assert-That 'entry point outside a repository: fixed message, exit 1, nothing else' ($c.Code -eq 1 -and $c.Out.Trim() -ceq 'privacy-check: scan-failed repository exit=128' -and $c.Err -eq '' -and (& $quiet $c))
        $repo = & $repoOf @{ 'notes.txt' = 'clean' } @{} @{}
        $c = & $child $repo @{ GIT_TRACE = '1' }
        Assert-That 'entry point with git trace output: scan failure, exit 1, no git text' ($c.Code -eq 1 -and $c.Out -match 'privacy-check: scan-failed ' -and $c.Err -eq '' -and (& $quiet $c))
        $c = & $child $repo @{ PATH = $plain }
        Assert-That 'entry point with no git: fixed message, exit 1, nothing else' ($c.Code -eq 1 -and $c.Out.Trim() -ceq 'privacy-check: scan-failed repository exit=-1' -and $c.Err -eq '' -and (& $quiet $c))
        $c = & $child $repo @{}
        Assert-That 'entry point on a clean repository: exit 0, empty stdout and stderr' ($c.Code -eq 0 -and $c.Out -eq '' -and $c.Err -eq '')

        # 6. A cleanup that cannot finish is reported, not hidden (review F5).
        $locked = Join-Path $root 'locked'
        [void](New-Item -ItemType Directory -Path $locked)
        $hold = [IO.File]::Open((Join-Path $locked 'held.txt'), 'Create', 'ReadWrite', 'None')
        try { $stuck = Remove-TempTree $locked } finally { $hold.Dispose() }
        Assert-That 'cleanup: a tree that cannot be deleted is reported as not removed' (-not $stuck)
        Assert-That 'cleanup: once released the tree is removed and confirmed absent' ((Remove-TempTree $locked) -and -not (Test-Path -LiteralPath $locked))
    } finally {
        $full = [IO.Path]::GetFullPath($root)
        $guarded = $full.StartsWith([IO.Path]::GetFullPath([IO.Path]::GetTempPath()), [StringComparison]::OrdinalIgnoreCase) -and (Split-Path $full -Leaf).StartsWith('privacy-selftest-')
        Assert-That 'cleanup: the temporary directory is removed and confirmed absent' ($guarded -and (Remove-TempTree $full))
    }
    Write-Host $(if ($script:SelfFail) { "selftest: FAIL ($($script:SelfFail) checks)" } else { 'selftest: PASS' })
    [int]($script:SelfFail -ne 0)
}

if ($SelfTest) { exit (Invoke-SelfTest) }
# Repository discovery goes through the same captured path; any failure prints fixed vocabulary only.
try {
    $boot = @{ Git = 'git'; WorkTree = (Get-Location).Path; Env = @{} }
    $found = foreach ($a in '--show-toplevel', '--absolute-git-dir') {
        $b = Invoke-Git $boot @('rev-parse', $a) $null
        if ($b.ContainsKey('Failed') -or $b.Lines.Count -ne 1) {
            $code = if ($b.ContainsKey('Failed')) { $b.Failed } else { $b.Exit }
            Write-Output "privacy-check: scan-failed repository exit=$code"
            exit 1
        }
        $b.Lines[0]
    }
    $top = $found[0]
    $gitDir = $found[1]
    Set-Location -LiteralPath $top
} catch {
    Write-Output 'privacy-check: scan-failed repository exit=-1'
    exit 1
}
$id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
$names = @($id.Name.Split('\')[-1])
if ($env:USERPROFILE) { $leaf = Split-Path $env:USERPROFILE -Leaf; if ($leaf) { $names += $leaf } }
$facts = @{ Sid = $id.User.Value; Names = $names; Computer = $env:COMPUTERNAME; OsBuild = (Get-OsBuild) }
$ctx = @{ Git = 'git'; WorkTree = $top; GitDir = @{ index = $gitDir; tree = $gitDir }; Env = @{} }
$report = Get-PrivacyReport $ctx $facts
$report.Lines | Write-Output
exit $report.Code
