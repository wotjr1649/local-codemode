#Requires -Version 7
<#
Parses one recorded run of docs/changes/perf-effect-proof (spec S6, S7, S3 post-run audit) into one JSON row.

  parse.ps1 -HostName claude -Transcript <session .jsonl> [-Run <run dir>] -Arm <arm> -Task <id> -Scale <n>
  parse.ps1 -HostName codex  -Run <run dir>                               -Arm <arm> -Task <id> -Scale <n>
  parse.ps1 -Summary <dir of run dirs> [-Order <order.json>]
                             (every row.json below the directory: with a main order the verdicts of the main rows by
                             next-measurement S1, without it the cells of the pilot rows)
  parse.ps1 -SelfTest        (checks the fixtures under fixtures/)
#>
param(
    [ValidateSet('claude', 'codex')][string]$HostName,
    [string]$Transcript, [string]$Run,
    [ValidateSet('O', 'Native', 'G', 'H')][string]$Arm,
    [string]$Task, [int]$Scale = 8,
    [string]$Summary, [string]$Order,
    [switch]$SelfTest
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$spec = Get-Content -Raw (Join-Path $here 'tasks.json') | ConvertFrom-Json

function Normalize([string]$s) {
    $v = "$s".Trim().Trim([char]96, '"', "'", '.', ' ').ToLowerInvariant()
    if ($v -match '^[0-9][0-9, ]*$') { $v = $v -replace '[, ]', '' }
    $v
}

# A record can hold an empty key in what the model's code returned, which ConvertFrom-Json refuses; the key gets a name.
# No string matches: a quote inside one is escaped, so two bare quotes after a brace or comma are a whole string.
function Name-EmptyKeys([string]$json) { $json -replace '(?<=[{,]\s*)""(?=\s*:)', '"(empty)"' }

# S3: the tool names an arm may call, with server ids limited to the run's scale.
function Allowed([string]$name) {
    $m = [regex]::Match($name, '^mcp__(?:codemode__)?s([0-9]+)__')
    if ($m.Success -and [int]$m.Groups[1].Value -gt $Scale) { return $false }
    # S3: ToolSearch only loads definitions, in every arm; Poll only returns the results of Native's code, and its
    # helpers searchTools and describeTool only read definitions.
    if ($name -eq 'ToolSearch') { return $true }
    switch ($Arm) {
        'O' { $name -match '^mcp__s[0-9]+__' }
        'Native' { $name -match '^mcp__s[0-9]+__' -or $name -in 'REPL', 'Poll', 'searchTools', 'describeTool' }
        'G' { $name -match '^mcp__codemode__(search_tools|get_tool_definition|run_code)$' }
        'H' { $name -match '^mcp__codemode__' -or $name -eq 'REPL' }
    }
}
function Is-Code([string]$name) { $name -in 'REPL', 'mcp__codemode__run_code' }

function New-Call($id, [string]$name, $arguments, $start) {
    $m = [regex]::Match($name, '^mcp__(?:codemode__)?(s[0-9]+)__(.+)$')
    [pscustomobject]@{
        id = $id; name = $name; server = $(if ($m.Success) { $m.Groups[1].Value }); tool = $(if ($m.Success) { $m.Groups[2].Value })
        arguments = $arguments; result = ''; isError = $false; start = $start; end = $null; code = (Is-Code $name)
    }
}

function Text-Of($content) {
    if ($content -is [string]) { return $content }
    (@($content) | Where-Object { $_.type -eq 'text' } | ForEach-Object { $_.text }) -join "\n"
}

# S6: a needed call is shown by a direct call that passes its check, or, inside code, by the right answer.
function Direct-Ok($need, $calls) {
    $server = $need.server.Replace('{N}', "$Scale")
    $matching = @($calls | Where-Object { $_.server -eq $server -and $_.tool -eq $need.tool -and $_.end })
    if ($need.pages) {
        # Each page needs a call that asked for it and whose result is that page.
        foreach ($p in $need.pages) {
            $hit = $matching | Where-Object {
                $data = try { $_.result | ConvertFrom-Json } catch { $null }
                -not $_.isError -and ($(if ($null -ne $_.arguments.page) { [int]$_.arguments.page } else { 1 }) -eq [int]$p) -and $data -and [int]$data.page -eq [int]$p -and (-not $need.recordId -or (@($data.records | ForEach-Object { [int]$_.id }) -contains [int]$need.recordId))
            }
            if (-not $hit) { return $false }
        }
        return $true
    }
    foreach ($c in $matching) {
        $ok = $true
        # A call must succeed unless the task asks for its error.
        if ($c.isError -ne [bool]$need.isError) { $ok = $false }
        if ($need.resultContains -and -not $c.result.Contains($need.resultContains)) { $ok = $false }
        if ($need.minResultLength -and $c.result.Length -lt [int]$need.minResultLength) { $ok = $false }
        if ($need.arguments) { foreach ($k in $need.arguments.PSObject.Properties) { if ("$($c.arguments.($k.Name))" -ne "$($k.Value)") { $ok = $false } } }
        if ($need.after -and -not ($calls | Where-Object { $_.tool -eq $need.after -and $_.end -and $_.end -le $c.start })) { $ok = $false }
        if ($ok) { return $true }
    }
    $false
}

function Trace-Ok($def, $calls, [bool]$answerOk) {
    # A task without a needed call (next-measurement S3, N1) asks for no code in G either.
    if ($Arm -eq 'G' -and $def.trace -and -not ($calls | Where-Object { $_.name -eq 'mcp__codemode__run_code' -and $_.end -and -not $_.isError })) { return $false }
    $codeOk = [bool]($calls | Where-Object { $_.code -and $_.end -and -not $_.isError })
    foreach ($need in $def.trace) {
        if (-not (Direct-Ok $need $calls) -and -not ($codeOk -and $answerOk)) { return $false }
    }
    $true
}

function Parse-Claude([string]$path) {
    $entries = Get-Content $path | Where-Object { $_.Trim() } | ForEach-Object { Name-EmptyKeys $_ | ConvertFrom-Json }
    $usage = [ordered]@{}; $calls = [System.Collections.Generic.List[object]]::new(); $byId = @{}
    $answer = ''; $first = $null; $last = $null; $model = $null; $apiError = $false
    $sent = [System.Collections.Generic.List[object]]::new()
    $models = [System.Collections.Generic.HashSet[string]]::new(); $versions = [System.Collections.Generic.HashSet[string]]::new()
    foreach ($e in $entries) {
        # What one model request sent; a virtual entry has none.
        if ($e.type -eq 'api-request') { $sent.Add([pscustomobject]@{ model = $e.params.model; effort = $e.params.output_config.effort }); continue }
        if ($e.type -notin 'user', 'assistant') { continue }
        $ts = [datetime]$e.timestamp
        if ($e.version) { $null = $versions.Add("$($e.version)") }
        if ($e.type -eq 'user' -and -not $first) { $first = $ts }
        if ($e.type -eq 'assistant') {
            # A call made inside code is a virtual entry pair with a synthetic model: audited below, but no model request.
            if (-not $e.isVirtual) {
                $last = $ts
                # Claude Code writes an API or rate-limit error as an entry of its own, with a synthetic model. S8.4 asks
                # whether such an error ended the run, so only the last entry decides.
                $apiError = [bool]$e.isApiErrorMessage
            }
            if (-not $e.isVirtual -and -not $e.isApiErrorMessage) {
                if ($e.message.model) { $model = $e.message.model; $null = $models.Add($model) }
                # S7: one model message can span several entries with the same ID; its usage counts once, from the last entry.
                if ($e.message.id -and $e.message.usage) { $usage[$e.message.id] = $e.message.usage }
            }
            foreach ($c in @($e.message.content)) {
                if ($c.type -eq 'text' -and $c.text) { $answer = $c.text }
                if ($c.type -eq 'tool_use') { $call = New-Call $c.id $c.name $c.input $ts; $calls.Add($call); $byId[$c.id] = $call }
            }
        } else {
            foreach ($c in @($e.message.content)) {
                if ($c.type -eq 'tool_result' -and $byId[$c.tool_use_id]) {
                    $call = $byId[$c.tool_use_id]; $call.end = $ts; $call.isError = [bool]$c.is_error; $call.result = Text-Of $c.content
                }
            }
        }
    }
    $sum = { param($f) [long](($usage.Values | ForEach-Object { [long]$_.$f } | Measure-Object -Sum).Sum) }
    $tokens = [ordered]@{ input = & $sum 'input_tokens'; output = & $sum 'output_tokens'; cacheRead = & $sum 'cache_read_input_tokens'; cacheCreation = & $sum 'cache_creation_input_tokens' }
    $tokens.total = $tokens.input + $tokens.output + $tokens.cacheRead + $tokens.cacheCreation
    [ordered]@{
        tokens = $tokens; apiError = $apiError; models = @($models); versions = @($versions); sent = @($sent)
        requests = $usage.Count; items = $null; calls = $calls; answer = $answer; model = $model; extra = @()
        wallSeconds = $(if ($first -and $last) { ($last - $first).TotalSeconds })
    }
}

function Parse-Codex([string]$dir) {
    $calls = [System.Collections.Generic.List[object]]::new(); $byId = @{}; $extra = [System.Collections.Generic.List[string]]::new()
    $tokens = [ordered]@{ input = 0L; cachedInput = 0L; output = 0L }; $itemIds = [System.Collections.Generic.HashSet[string]]::new(); $answer = ''; $codeItems = 0
    foreach ($raw in Get-Content (Join-Path $dir 'events.jsonl')) {
        $rec = $raw | ConvertFrom-Json
        $ev = try { $rec.line | ConvertFrom-Json } catch { $null }
        if (-not $ev) { continue }
        $ts = [datetime]$rec.t
        if ($ev.type -eq 'turn.completed') {
            $tokens.input += [long]$ev.usage.input_tokens; $tokens.cachedInput += [long]$ev.usage.cached_input_tokens; $tokens.output += [long]$ev.usage.output_tokens
        }
        if ($ev.type -notin 'item.started', 'item.completed') { continue }
        $it = $ev.item
        $null = $itemIds.Add("$($it.id)")
        if ($it.type -in $spec.codexTextItems) { if ($ev.type -eq 'item.completed' -and $it.type -eq 'agent_message') { $answer = $it.text }; continue }
        if ($it.type -eq 'tool_call' -and $Arm -in 'Native', 'H' -and $it.tool -in $spec.codexCodeTools) {
            # Codex records its code-mode exec without input, output or status; the nested MCP calls are their own items.
            if (-not $byId["t$($it.id)"]) { $byId["t$($it.id)"] = $true; $codeItems++ }
            continue
        }
        if ($it.type -notin $spec.codexToolItems) { if (-not $byId["x$($it.id)"]) { $byId["x$($it.id)"] = $true; $extra.Add("item type $($it.type)$(if ($it.tool) { ' ' + $it.tool })") }; continue }
        if (-not $byId[$it.id]) {
            $name = if ($it.server -eq 'codemode') { "mcp__codemode__$($it.tool)" } else { "mcp__$($it.server)__$($it.tool)" }
            $byId[$it.id] = New-Call $it.id $name $it.arguments $ts
            $calls.Add($byId[$it.id])
        }
        if ($ev.type -eq 'item.completed') {
            $c = $byId[$it.id]; $c.end = $ts
            $c.isError = ($it.status -eq 'failed') -or [bool]$it.error -or [bool]$it.result.isError -or [bool]$it.result.is_error
            $c.result = (Text-Of $it.result.content) + "$($it.error.message)"
        }
    }
    # Codex counts cached input inside input.
    $tokens.total = $tokens.input + $tokens.output
    [ordered]@{ tokens = $tokens; requests = $null; items = $itemIds.Count; codeItems = $codeItems; calls = $calls; answer = $answer; model = $null; extra = $extra; wallSeconds = $null }
}

# S7: the four groups. The wrapper is known by its process ID, as the Host may start another pwsh.
function Group-Of([int]$processId, [string]$image, [int]$wrapperPid) {
    if ($processId -eq $wrapperPid -or $image -eq 'tether.exe') { 'harness' }
    elseif ($image -eq 'codemode-synth-server.exe') { 'synth' }
    elseif ($image -in 'codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe') { 'product' }
    else { 'host' }
}

function Sum-Of($rows, [string]$name) { [double](($rows | ForEach-Object { [double]$_.$name } | Measure-Object -Sum).Sum) }
function Max-Of($rows, [string]$name) { [double](($rows | ForEach-Object { [double]$_.$name } | Measure-Object -Maximum).Maximum) }

# CPU time and memory of one run (S7), from three files of the run directory:
#   job.json    wrapperPid, cpuMs (the Job's total at the end), harnessCpuMs, peakCommit (the Job's)
#   prompt.json time, cpuMs and harnessCpuMs when the prompt was sent
#   memory.csv  one row per process and sample, every 100 ms (the columns of run.ps1's Job sampler)
# harnessCpuMs is all of the wrapper's and tether's CPU, as the Job counts it.
function Resources([string]$dir, $calls) {
    $files = if ($dir) { 'job.json', 'prompt.json', 'memory.csv' | ForEach-Object { Join-Path $dir $_ } }
    if (-not $files -or @($files | Where-Object { -not (Test-Path $_) }).Count) { return 'not available' }
    $job = Get-Content -Raw $files[0] | ConvertFrom-Json
    $prompt = Get-Content -Raw $files[1] | ConvertFrom-Json
    $sent = [datetimeoffset]$prompt.time
    $rows = @(Import-Csv $files[2])
    foreach ($row in $rows) {
        $row | Add-Member -NotePropertyName group -NotePropertyValue (Group-Of $row.pid $row.image $job.wrapperPid)
        $row | Add-Member -NotePropertyName before -NotePropertyValue ([datetimeoffset]$row.time -le $sent)
    }
    $firstCall = $calls | Sort-Object start | Select-Object -First 1

    # One entry per process (PID and creation time). Its peaks are the last read ones, as they only rise.
    $processes = @(foreach ($g in $rows | Group-Object pid, created) {
            $one = $g.Group[0]
            $alive = @($g.Group | Where-Object alive -eq '1')
            $server = $one.image -in 'codemode-gateway.exe', 'codemode-synth-server.exe'
            [ordered]@{
                pid = [int]$one.pid; name = $one.image; group = $one.group
                startupCpuMs = (Max-Of @($g.Group | Where-Object before) 'cpuMs'); cpuMs = (Max-Of $g.Group 'cpuMs')
                peakCommit = (Max-Of $alive 'peakCommit'); peakWorkingSet = (Max-Of $alive 'peakWorkingSet')
                startupSeconds = $(if ($server -and $firstCall) { [Math]::Round(($firstCall.start - [datetime]::FromFileTimeUtc([long]$one.created)).TotalSeconds, 3) } else { 'not available' })
            }
        })

    $samples = @($rows | Where-Object alive -eq '1' | Group-Object time | Sort-Object Name)
    $atPrompt = $samples | Where-Object { $_.Group[0].before } | Select-Object -Last 1
    $groups = [ordered]@{}
    foreach ($name in 'host', 'synth', 'product', 'harness') {
        $sums = @(foreach ($sample in $samples) {
                $of = @($sample.Group | Where-Object group -eq $name)
                @{ commit = (Sum-Of $of 'privateBytes'); workingSet = (Sum-Of $of 'workingSet') }
            })
        $idle = @($atPrompt.Group | Where-Object group -eq $name)
        $group = [ordered]@{
            peakCommit = (Max-Of $sums 'commit'); peakWorkingSet = (Max-Of $sums 'workingSet')
            promptCommit = (Sum-Of $idle 'privateBytes'); promptWorkingSet = (Sum-Of $idle 'workingSet')
        }
        # The harness's CPU is left out of every comparison.
        if ($name -ne 'harness') {
            $members = @($processes | Where-Object { $_.group -eq $name })
            $group.startupCpuMs = Sum-Of $members 'startupCpuMs'
            $group.taskCpuMs = (Sum-Of $members 'cpuMs') - $group.startupCpuMs
        }
        $groups[$name] = $group
    }

    $startup = [double]$prompt.cpuMs - $prompt.harnessCpuMs
    $task = ([double]$job.cpuMs - $prompt.cpuMs) - ($job.harnessCpuMs - $prompt.harnessCpuMs)
    $seen = @($groups.host, $groups.synth, $groups.product)
    [ordered]@{
        tree = [ordered]@{ peakCommit = [double]$job.peakCommit; startupCpuMs = $startup; taskCpuMs = $task
            # What no sampled process accounts for.
            shortLivedStartupCpuMs = $startup - (Sum-Of $seen 'startupCpuMs'); shortLivedTaskCpuMs = $task - (Sum-Of $seen 'taskCpuMs') }
        groups = $groups; processes = $processes
    }
}

# S2, S8.4: a run ended by an API error has no result; one on another version or model is invalid.
function Status-Of($parsed, $meta) {
    if ($parsed.apiError) { return 'NOT_RUN' }
    # A Host that records neither (Codex) gives nothing to compare.
    if ($meta.model -and @($parsed.models | Where-Object { $_ -and $_ -ne $meta.model }).Count) { return 'invalid' }
    $version = "$($meta.hostVersion)".Split(' ')[0]
    if ($version -and @($parsed.versions | Where-Object { $_ -and $_ -ne $version }).Count) { return 'invalid' }
    # S2: every request is checked by what it sent; a run without that record for each of them is not accepted.
    if ($meta.effort -and ($parsed.sent.Count -lt [Math]::Max(1, $parsed.requests) -or
            @($parsed.sent | Where-Object { $_.effort -ne $meta.effort -or $_.model -ne $meta.model }).Count)) { return 'invalid' }
    'ok'
}

function Row {
    $def = $spec.tasks | Where-Object id -eq $Task
    $p = if ($HostName -eq 'claude') { Parse-Claude $Transcript } else { Parse-Codex $Run }
    $meta = if ($Run -and (Test-Path (Join-Path $Run 'run.json'))) { Get-Content -Raw (Join-Path $Run 'run.json') | ConvertFrom-Json }
    if ($meta -and $HostName -eq 'codex') { $p.wallSeconds = ([datetime]$meta.end - [datetime]$meta.start).TotalSeconds }
    $deviations = @(@($p.calls | Where-Object { -not (Allowed $_.name) } | ForEach-Object { "tool $($_.name)" }) + @($p.extra | Where-Object { $_ }))
    # Without run metadata the exit is unknown and the run cannot succeed.
    $exitOk = if ($meta) { $meta.exit -eq 0 -and -not $meta.stopped } else { 'unknown' }
    $status = Status-Of $p $meta
    $answerOk = (Normalize $p.answer) -eq (Normalize $def.answer)
    $traceOk = Trace-Ok $def $p.calls $answerOk
    $counts = [ordered]@{}; foreach ($c in $p.calls) { $counts[$c.name] = 1 + [int]$counts[$c.name] }
    [ordered]@{
        host = $HostName; arm = $Arm; task = $Task; scale = $Scale; model = $(if ($p.model) { $p.model } else { 'not recorded by the Host' })
        stage = $meta.stage; position = $meta.position; status = $status
        success = ($status -eq 'ok') -and ($exitOk -eq $true) -and $answerOk -and $traceOk -and $deviations.Count -eq 0
        exitOk = $exitOk; answerOk = $answerOk; traceOk = $traceOk; deviations = $deviations
        tokens = $p.tokens; requests = $(if ($null -ne $p.requests) { $p.requests } else { 'not available' }); items = $(if ($null -ne $p.items) { $p.items } else { 'not available' })
        toolCalls = $counts
        toolLatencyMs = @($p.calls | Where-Object end | ForEach-Object { [math]::Round(($_.end - $_.start).TotalMilliseconds) })
        codeItems = $p.codeItems; wallSeconds = $p.wallSeconds; resources = (Resources $Run $p.calls)
    }
}

# S9's statistics. The Student quantile is computed here: ln Γ by Lanczos' series, the regularized incomplete beta
# function by its continued fraction (Lentz), the quantile by bisection.
function Log-Gamma([double]$x) {
    $c = 76.18009172947146, -86.50532032941677, 24.01409824083091, -1.231739572450155, 0.1208650973866179e-2, -0.5395239384953e-5
    $y = $x
    $t = $x + 5.5
    $t -= ($x + 0.5) * [Math]::Log($t)
    $series = 1.000000000190015
    foreach ($coefficient in $c) { $y += 1; $series += $coefficient / $y }
    -$t + [Math]::Log(2.5066282746310005 * $series / $x)
}

function Beta-Fraction([double]$a, [double]$b, [double]$x) {
    $tiny = 1e-300
    $limit = { param($v) if ([Math]::Abs($v) -lt $tiny) { $tiny } else { $v } }
    $c = 1.0
    $d = 1.0 / (& $limit (1.0 - ($a + $b) * $x / ($a + 1.0)))
    $h = $d
    foreach ($m in 1..300) {
        $even = $m * ($b - $m) * $x / (($a + 2 * $m - 1) * ($a + 2 * $m))
        $odd = -($a + $m) * ($a + $b + $m) * $x / (($a + 2 * $m) * ($a + 2 * $m + 1))
        foreach ($term in $even, $odd) {
            $d = 1.0 / (& $limit (1.0 + $term * $d))
            $c = & $limit (1.0 + $term / $c)
            $h *= $d * $c
        }
        if ([Math]::Abs($d * $c - 1.0) -lt 1e-14) { break }
    }
    $h
}

function Incomplete-Beta([double]$a, [double]$b, [double]$x) {
    if ($x -le 0) { return 0.0 }
    if ($x -ge 1) { return 1.0 }
    $front = [Math]::Exp((Log-Gamma ($a + $b)) - (Log-Gamma $a) - (Log-Gamma $b) + $a * [Math]::Log($x) + $b * [Math]::Log(1.0 - $x))
    if ($x -lt ($a + 1.0) / ($a + $b + 2.0)) { $front * (Beta-Fraction $a $b $x) / $a }
    else { 1.0 - $front * (Beta-Fraction $b $a (1.0 - $x)) / $b }
}

# The value below which a Student variable with $df degrees of freedom lies with probability $p (above one half).
function Student-T([double]$p, [double]$df) {
    $low = 0.0; $high = 1000.0
    while ($high - $low -gt 1e-9) {
        $t = ($low + $high) / 2
        if (1.0 - 0.5 * (Incomplete-Beta ($df / 2) 0.5 ($df / ($df + $t * $t))) -lt $p) { $low = $t } else { $high = $t }
    }
    ($low + $high) / 2
}

# The ratio of two means and what its interval needs: v = s²/(n·m²) per cell and Welch's degrees of freedom.
function Ratio-Of([double[]]$g, [double[]]$x) {
    # Both means are checked before a side is emitted: a `return` inside the assigned loop keeps what it emitted.
    foreach ($values in $g, $x) { if (($values | Measure-Object -Average).Average -le 0) { return $null } }
    $sides = foreach ($values in $g, $x) {
        $mean = ($values | Measure-Object -Average).Average
        $squares = 0.0
        foreach ($value in $values) { $squares += ($value - $mean) * ($value - $mean) }
        @{ mean = $mean; n = $values.Length; v = $squares / ($values.Length - 1) / ($values.Length * $mean * $mean) }
    }
    $sum = $sides[0].v + $sides[1].v
    $df = if ($sum) { $sum * $sum / ($sides[0].v * $sides[0].v / ($sides[0].n - 1) + $sides[1].v * $sides[1].v / ($sides[1].n - 1)) } else { $sides[0].n + $sides[1].n - 2 }
    @{ g = $sides[0].mean; x = $sides[1].mean; ratio = $sides[0].mean / $sides[1].mean; se = [Math]::Sqrt($sum); df = $df }
}

# exp(ln R ± t·√(vG + vX)), two-sided.
function Ratio-Interval($r, [double]$level) {
    $half = (Student-T (1 - (1 - $level) / 2) $r.df) * $r.se
    @(($r.ratio * [Math]::Exp(-$half)), ($r.ratio * [Math]::Exp($half)))
}

# Newcombe's interval of the difference of two proportions, from each one's Wilson interval.
function Newcombe([int]$k1, [int]$n1, [int]$k2, [int]$n2, [double]$z) {
    $p1 = $k1 / $n1; $p2 = $k2 / $n2
    $one, $two = foreach ($cell in @(@($p1, $n1), @($p2, $n2))) {
        $p, $n = $cell
        $centre = ($p + $z * $z / (2 * $n)) / (1 + $z * $z / $n)
        $half = $z * [Math]::Sqrt($p * (1 - $p) / $n + $z * $z / (4 * $n * $n)) / (1 + $z * $z / $n)
        , @(($centre - $half), ($centre + $half))
    }
    $d = $p1 - $p2
    @(($d - [Math]::Sqrt([Math]::Pow($p1 - $one[0], 2) + [Math]::Pow($two[1] - $p2, 2))),
        ($d + [Math]::Sqrt([Math]::Pow($one[1] - $p1, 2) + [Math]::Pow($p2 - $two[0], 2))))
}

# A row's number at a dotted path for every run, or $null when one of them lacks it.
function Values-Of([object[]]$rows, [string]$path) {
    $values = [System.Collections.Generic.List[double]]::new()
    foreach ($row in $rows) {
        $value = $row
        foreach ($name in $path.Split('.')) { $value = $value.$name }
        if ($null -eq $value -or $value -is [string]) { return $null }
        $values.Add($value)
    }
    , $values.ToArray()
}

function Round4([double]$value) { [Math]::Round($value, 4) }

# A ratio with its 95% interval and no verdict.
function Measured([object[]]$g, [object[]]$x, [string]$path) {
    $a = Values-Of $g $path; $b = Values-Of $x $path
    $r = if ($a.Length -gt 1 -and $b.Length -gt 1) { Ratio-Of $a $b }
    if (-not $r) { return [ordered]@{ ratio = 'not available' } }
    $low, $high = Ratio-Interval $r 0.95
    [ordered]@{ first = (Round4 $r.g); second = (Round4 $r.x); ratio = (Round4 $r.ratio); low = (Round4 $low); high = (Round4 $high) }
}

# The rows of the positions that the order puts into its first $blocks blocks.
function Look-Rows([object[]]$rows, $order, [int]$blocks) {
    $inside = @{}
    foreach ($entry in $order.rows) { if ($entry.block -le $blocks) { $inside[[int]$entry.position] = $true } }
    @($rows | Where-Object { $inside[[int]$_.position] })
}

# A token comparison at a bound: below when its upper bound is under it, not below when its lower bound reaches it.
function Bound-Verdict([double]$low, [double]$high, [double]$bound) {
    if ($high -lt $bound) { 'below' } elseif ($low -ge $bound) { 'not below' } else { 'undecided' }
}

# A Host's result at a look from its token verdicts and its two success verdicts.
function Look-Result([string[]]$token, [string[]]$success) {
    if ('not below' -in $token -or 'refuted' -in $success) { 'not passed' }
    elseif (@($token -ne 'below').Count -or @($success -ne 'supported').Count) { 'undecided' }
    else { 'passed' }
}

# One look (next-measurement S1) over the ok rows of its blocks. G and Native run look.n times per task, O $oRuns times
# (the blocks of the first look); a short or overfull cell is judged in no comparison and leaves the Host undecided.
function Judge-Look([object[]]$rows, $look, [int]$oRuns) {
    $tasks = @($spec.main.claim)
    $of = { param($arm, $task) @($rows | Where-Object { $_.arm -eq $arm -and $_.task -eq $task }) }
    $whole = { param($arm, $task) @(& $of $arm $task).Count -eq $(if ($arm -eq 'O') { $oRuns } else { $look.n }) }
    # look.level is one-sided, so the intervals are two-sided at 1 - 2 level: of a ratio by Welch's t, of the success
    # difference by the normal quantile, which a Student variable of 1e6 degrees of freedom gives to 1e-5.
    $two = 1 - 2 * $look.level
    $z = Student-T (1 - $look.level) 1e6
    $comparisons = @(foreach ($against in 'O', 'Native') {
            $tokens = @(foreach ($task in $tasks) {
                    $a = @(& $of 'G' $task); $b = @(& $of $against $task)
                    # Each comparison at the bound of its task's class; the rule before the v0.6.1 pilot (1.00 for every
                    # task) is kept beside it and never replaces it.
                    $class = @($spec.tasks | Where-Object id -eq $task)[0].class
                    $bound = if ($class) { $spec.main.bounds.$class }
                    if ($null -eq $bound) { throw "tasks.json gives claim task $task no class with a bound" }
                    $entry = [ordered]@{ task = $task; class = $class; bound = [double]$bound; verdict = 'undecided'; verdictOldRule = 'undecided' }
                    if ((& $whole 'G' $task) -and (& $whole $against $task)) {
                        $entry.successDifference = Success-Difference $a $b
                        $ga = Values-Of $a 'tokens.total'; $xb = Values-Of $b 'tokens.total'
                        $r = if ($ga -and $xb) { Ratio-Of $ga $xb }
                        if ($r) {
                            $low, $high = Ratio-Interval $r $two
                            $entry.ratio = Round4 $r.ratio; $entry.low = Round4 $low; $entry.high = Round4 $high
                            $entry.verdict = Bound-Verdict $low $high $entry.bound
                            $entry.verdictOldRule = Bound-Verdict $low $high 1.00
                        }
                    }
                    $entry
                })
            $success = [ordered]@{ verdict = 'undecided' }
            if (-not @($tasks | Where-Object { -not ((& $whole 'G' $_) -and (& $whole $against $_)) }).Count) {
                $g = @(foreach ($task in $tasks) { & $of 'G' $task }); $x = @(foreach ($task in $tasks) { & $of $against $task })
                $kg = @($g | Where-Object success).Count; $kx = @($x | Where-Object success).Count
                $low, $high = Newcombe $kg $g.Count $kx $x.Count $z
                $success.difference = Round4 ($kg / $g.Count - $kx / $x.Count); $success.low = Round4 $low; $success.high = Round4 $high
                $success.verdict = if ($low -gt -0.10) { 'supported' } elseif ($high -lt -0.10) { 'refuted' } else { 'undecided' }
            }
            [ordered]@{ against = $against; success = $success; tokens = $tokens }
        })
    $success = @($comparisons | ForEach-Object { $_.success.verdict })
    [ordered]@{ n = $look.n; level = $look.level
        result = (Look-Result @($comparisons | ForEach-Object { $_.tokens.verdict }) $success)
        resultOldRule = (Look-Result @($comparisons | ForEach-Object { $_.tokens.verdictOldRule }) $success)
        comparisons = $comparisons }
}

# A task's success difference, G minus the other arm, with its 95% interval.
function Success-Difference([object[]]$g, [object[]]$x) {
    $kg = @($g | Where-Object success).Count; $kx = @($x | Where-Object success).Count
    $low, $high = Newcombe $kg $g.Count $kx $x.Count 1.959964
    [ordered]@{ difference = (Round4 ($kg / $g.Count - $kx / $x.Count)); low = (Round4 $low); high = (Round4 $high) }
}

# Run rows to the report of one stage. With a main order the main rows are judged at its looks; without one the pilot
# rows give their cells only, so that no verdict comes from the pilot and it is never pooled.
function Summarize([object[]]$rows, $order) {
    $stage = if ($order.stage -eq 'main') { 'main' } else { 'pilot' }
    $all = @($rows | Where-Object stage -eq $stage)
    $ok = @($all | Where-Object status -eq 'ok')
    $of = { param($arm, $task) @($ok | Where-Object { $_.arm -eq $arm -and $_.task -eq $task }) }
    $tasks = if ($stage -eq 'main') { @($spec.main.tasks) } else { @($spec.pilot.tasks) }
    $cells = foreach ($arm in 'O', 'G', 'Native') {
        foreach ($task in $tasks) {
            $runs = @(& $of $arm $task)
            $mean = { param($path) $v = Values-Of $runs $path; if ($v.Length) { Round4 ($v | Measure-Object -Average).Average } else { 'not available' } }
            [ordered]@{ arm = $arm; task = $task; runs = $runs.Count; excluded = @($all | Where-Object { $_.arm -eq $arm -and $_.task -eq $task -and $_.status -ne 'ok' }).Count
                successes = @($runs | Where-Object success).Count; tokens = (& $mean 'tokens.total'); turns = (& $mean 'requests'); wallSeconds = (& $mean 'wallSeconds') }
        }
    }
    # S8.2: the usage of every run of the stage, those without a result included.
    $summary = [ordered]@{ stage = $stage; totalTokens = [long]($all | ForEach-Object { $_.tokens.total } | Measure-Object -Sum).Sum; cells = @($cells) }
    if ($stage -eq 'pilot') { return $summary }

    # Look 2 is read only for a Host that look 1 left undecided, and only when runs of its blocks exist.
    $first, $second = $spec.main.looks
    $ok = @(Look-Rows $ok $order $second.n)
    $final = @(Look-Rows $ok $order $first.n)
    $looks = @(Judge-Look $final $first $first.n)
    if ($looks[0].result -eq 'undecided' -and $ok.Count -gt $final.Count) {
        $final = $ok
        $looks += Judge-Look $final $second $first.n
    }
    $summary.result = $looks[-1].result
    $summary.resultOldRule = $looks[-1].resultOldRule
    $summary.looks = $looks

    # Everything below is reported without a verdict, over the blocks of the last judged look.
    $ok = $final
    $n = $looks[-1].n
    $whole = { param($arm, $task) @(& $of $arm $task).Count -eq $(if ($arm -eq 'O') { $first.n } else { $n }) }
    # next-measurement S3: every run with a 25,000-token base added to each of its requests.
    foreach ($row in $ok) {
        $based = if ($null -ne $row.requests -and $row.requests -isnot [string]) { $row.tokens.total + 25000 * $row.requests }
        $row | Add-Member -Force -NotePropertyName largerBase -NotePropertyValue $based
    }
    $metrics = @('requests', 'wallSeconds', 'resources.tree.startupCpuMs', 'resources.tree.taskCpuMs', 'resources.tree.peakCommit'
        foreach ($group in 'host', 'synth', 'product', 'harness') {
            $names = @('peakCommit', 'peakWorkingSet', 'promptCommit', 'promptWorkingSet') + @(if ($group -ne 'harness') { 'startupCpuMs', 'taskCpuMs' })
            foreach ($name in $names) { "resources.groups.$group.$name" }
        })
    $summary.comparisons = @(foreach ($against in 'O', 'Native') {
            $computed = foreach ($task in $tasks) {
                $entry = [ordered]@{ task = $task }
                if ((& $whole 'G' $task) -and (& $whole $against $task)) {
                    $a = @(& $of 'G' $task); $b = @(& $of $against $task)
                    $entry + (Measured $a $b 'largerBase') + [ordered]@{ successDifference = (Success-Difference $a $b) }
                } else { $entry + [ordered]@{ ratio = 'not available' } }
            }
            $measured = foreach ($task in $tasks) {
                $complete = (& $whole 'G' $task) -and (& $whole $against $task)
                foreach ($metric in $metrics) {
                    $entry = [ordered]@{ task = $task; metric = $metric }
                    $entry + $(if ($complete) { Measured (& $of 'G' $task) (& $of $against $task) $metric } else { [ordered]@{ ratio = 'not available' } })
                }
            }
            [ordered]@{ against = $against; largerBase = @($computed); measured = @($measured) }
        })
    # Host Code Mode's own effect on these tasks, O over Native, no verdict.
    $summary.oToNative = @(foreach ($task in $tasks) {
            $o = @(& $of 'O' $task); $native = @(& $of 'Native' $task)
            if (-not ((& $whole 'O' $task) -and (& $whole 'Native' $task))) { [ordered]@{ task = $task; tokens = 'NOT_RUN' }; continue }
            $passed = @($native | Where-Object success).Count
            [ordered]@{ task = $task; tokens = (Measured $o $native 'tokens.total'); turns = (Measured $o $native 'requests')
                success = $(if ($passed) { Round4 ((@($o | Where-Object success).Count / $o.Count) / ($passed / $native.Count)) } else { 'not available' }) }
        })
    $summary
}

if ($SelfTest) {
    $fx = Join-Path $here 'fixtures'
    $checks = @(
        @{ host = 'claude'; transcript = "$fx\claude-o-t1.jsonl"; run = "$fx\claude-ok"; arm = 'O'; task = 'T1'; expect = { param($r) $r.success -and $r.requests -eq 2 -and $r.tokens.input -eq 30 -and $r.tokens.output -eq 12 -and $r.tokens.cacheRead -eq 100 } }
        @{ host = 'claude'; transcript = "$fx\claude-o-deviation.jsonl"; run = "$fx\claude-ok"; arm = 'O'; task = 'T1'; expect = { param($r) -not $r.success -and $r.deviations -contains 'tool Read' } }
        @{ host = 'claude'; transcript = "$fx\claude-g-comment.jsonl"; run = "$fx\claude-ok"; arm = 'G'; task = 'T3'; expect = { param($r) -not $r.success -and -not $r.traceOk } }
        @{ host = 'claude'; transcript = "$fx\claude-native-t3.jsonl"; run = "$fx\claude-ok"; arm = 'Native'; task = 'T3'; expect = { param($r) $r.success } }
        @{ host = 'claude'; transcript = "$fx\claude-o-t5-noerror.jsonl"; run = "$fx\claude-ok"; arm = 'O'; task = 'T5'; expect = { param($r) -not $r.traceOk } }
        @{ host = 'codex'; run = "$fx\codex-o-t3"; arm = 'O'; task = 'T3'; expect = { param($r) $r.success -and $r.tokens.input -eq 500 -and $r.items -eq 5 -and $r.requests -eq 'not available' -and $r.wallSeconds -eq 7 } }
        @{ host = 'codex'; run = "$fx\codex-o-t3-pages"; arm = 'O'; task = 'T3'; expect = { param($r) -not $r.traceOk } }
        @{ host = 'codex'; run = "$fx\codex-o-shell"; arm = 'O'; task = 'T3'; expect = { param($r) -not $r.success -and $r.deviations -contains 'item type command_execution' } }
        @{ host = 'codex'; run = "$fx\codex-native-t3"; arm = 'Native'; task = 'T3'; expect = { param($r) $r.success -and $r.codeItems -eq 1 } }
        @{ host = 'claude'; transcript = "$fx\claude-o-t1.jsonl"; arm = 'O'; task = 'T1'; expect = { param($r) -not $r.success -and $r.exitOk -eq 'unknown' } }
        @{ host = 'codex'; run = "$fx\codex-o-timeout"; arm = 'O'; task = 'T3'; expect = { param($r) -not $r.success -and -not $r.exitOk } }
        @{ host = 'codex'; run = "$fx\codex-o-t3"; arm = 'O'; task = 'T3'; scale = 1; expect = { param($r) $r.success } }
        @{ host = 'claude'; transcript = "$fx\claude-o-toolsearch.jsonl"; run = "$fx\claude-main"; arm = 'O'; task = 'T1'; expect = { param($r) $r.success -and $r.status -eq 'ok' -and $r.stage -eq 'main' -and $r.tokens.total -eq 11 -and $r.toolCalls.ToolSearch -eq 1 } }
        # The virtual entries of code are audited calls, but no request, no turn and no other model.
        @{ host = 'claude'; transcript = "$fx\claude-native-poll.jsonl"; run = "$fx\claude-main"; arm = 'Native'; task = 'T1'; expect = { param($r)
                $r.success -and $r.status -eq 'ok' -and $r.deviations.Count -eq 0 -and $r.requests -eq 3 -and $r.tokens.total -eq 11 -and $r.model -eq 'model-x' -and
                $r.toolCalls.searchTools -eq 1 -and $r.toolCalls.describeTool -eq 1 -and $r.toolCalls.mcp__s1__dataset -eq 1 } }
        @{ host = 'claude'; transcript = "$fx\claude-native-poll.jsonl"; run = "$fx\claude-main"; arm = 'O'; task = 'T1'; expect = { param($r)
                'tool Poll' -in $r.deviations -and 'tool searchTools' -in $r.deviations -and 'tool describeTool' -in $r.deviations } }
        @{ host = 'claude'; transcript = "$fx\claude-o-toolsearch.jsonl"; run = "$fx\claude-other-model"; arm = 'O'; task = 'T1'; expect = { param($r) -not $r.success -and $r.status -eq 'invalid' } }
        @{ host = 'claude'; transcript = "$fx\claude-o-toolsearch.jsonl"; run = "$fx\claude-other-version"; arm = 'O'; task = 'T1'; expect = { param($r) -not $r.success -and $r.status -eq 'invalid' } }
        @{ host = 'claude'; transcript = "$fx\claude-o-toolsearch.jsonl"; run = "$fx\claude-other-effort"; arm = 'O'; task = 'T1'; expect = { param($r) -not $r.success -and $r.status -eq 'invalid' } }
        # No api-request entry, so neither effort nor model is known.
        @{ host = 'claude'; transcript = "$fx\claude-o-t1.jsonl"; run = "$fx\claude-main"; arm = 'O'; task = 'T1'; expect = { param($r) -not $r.success -and $r.status -eq 'invalid' } }
        @{ host = 'claude'; transcript = "$fx\claude-o-apierror.jsonl"; run = "$fx\claude-main"; arm = 'O'; task = 'T1'; expect = { param($r) -not $r.success -and $r.status -eq 'NOT_RUN' -and $r.requests -eq 1 -and $r.model -eq 'model-x' } }
        @{ host = 'claude'; transcript = "$fx\claude-o-t7.jsonl"; run = "$fx\claude-ok"; arm = 'O'; task = 'T7'; expect = { param($r) $r.success -and $r.toolLatencyMs.Count -eq 16 } }
        @{ host = 'claude'; transcript = "$fx\claude-o-t7-missing.jsonl"; run = "$fx\claude-ok"; arm = 'O'; task = 'T7'; expect = { param($r) -not $r.traceOk -and -not $r.success -and $r.answerOk } }
        # Four groups, a process that ends between samples, and the harness CPU left out.
        @{ host = 'claude'; transcript = "$fx\claude-o-t1.jsonl"; run = "$fx\claude-resources"; arm = 'O'; task = 'T1'; expect = { param($r)
                $tree = $r.resources.tree; $g = $r.resources.groups
                $gateway = $r.resources.processes | Where-Object { $_.name -eq 'codemode-gateway.exe' }
                "$($tree.startupCpuMs) $($tree.taskCpuMs) $($tree.shortLivedStartupCpuMs) $($tree.shortLivedTaskCpuMs) $($tree.peakCommit)" -eq '560 1340 90 5 5000' -and
                "$($g.host.startupCpuMs) $($g.host.taskCpuMs) $($g.host.peakCommit) $($g.host.peakWorkingSet) $($g.host.promptCommit)" -eq '400 825 1230 920 1000' -and
                "$($g.synth.taskCpuMs) $($g.synth.peakCommit) $($g.product.startupCpuMs) $($g.product.taskCpuMs) $($g.product.peakCommit) $($g.product.promptWorkingSet)" -eq '60 55 50 450 290 60' -and
                "$($g.harness.peakCommit) $($g.harness.Contains('taskCpuMs'))" -eq '12 False' -and
                "$($gateway.startupSeconds) $($gateway.peakCommit) $($gateway.peakWorkingSet) $($gateway.cpuMs)" -eq '0.8 95 75 200' }
        }
    )
    $failed = 0
    foreach ($c in $checks) {
        $script:HostName = $c.host; $script:Transcript = $c.transcript; $script:Run = $c.run; $script:Arm = $c.arm; $script:Task = $c.task; $script:Scale = $(if ($c.scale) { $c.scale } else { 8 })
        $r = Row
        $label = "$($c.host) $($c.task) $(Split-Path -Leaf ($c.transcript ?? $c.run))"
        if (& $c.expect $r) { "ok   $label" } else { $failed++; "FAIL $label : $($r | ConvertTo-Json -Depth 5 -Compress)" }
    }

    # S9 on rows with known outcomes.
    function Check([string]$what, $got, $want) { if ("$got" -eq "$want") { "ok   $what" } else { $script:failed++; "FAIL $($what): got '$got', want '$want'" } }
    foreach ($case in @(@(0.975, 10, 2.2281), @(0.975, 38, 2.0244), @(0.996875, 38, 2.8951))) {
        Check "t($($case[0]), $($case[1]))" (Round4 (Student-T $case[0] $case[1])) $case[2]
    }
    Check 'Newcombe 60/60 against 60/60' ((Newcombe 60 60 60 60 1.959964 | ForEach-Object { Round4 $_ }) -join ' ') '-0.0602 0.0602'
    Check 'Newcombe 58/60 against 60/60' ((Newcombe 58 60 60 60 1.959964 | ForEach-Object { Round4 $_ }) -join ' ') '-0.1136 0.0315'
    # Newcombe 1998, table II: 56/70 against 48/80.
    Check 'Newcombe 56/70 against 48/80' ((Newcombe 56 70 48 80 1.959964 | ForEach-Object { Round4 $_ }) -join ' ') '0.0524 0.3339'

    Check 'groups by image' (('claude.exe', 'codemode-synth-server.exe', 'codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe', 'tether.exe' | ForEach-Object { Group-Of 9 $_ 1 }) -join ' ') 'host synth product product product harness'
    Check 'the wrapper by its process ID' "$(Group-Of 1 'pwsh.exe' 1) $(Group-Of 2 'pwsh.exe' 1)" 'harness host'

    # next-measurement S2 and S3: the direct calls that show a held-out task, and N1, which needs none.
    $script:Arm = 'O'
    $done = { param($tool, $arguments, $result, [bool]$isError)
        $call = New-Call 'c' "mcp__s8__$tool" ([pscustomobject]$arguments) ([datetime]'2026-01-01'); $call.end = $call.start; $call.result = $result; $call.isError = $isError; $call }
    $trace = { param($id, [object[]]$calls, $answer = $true) Trace-Ok ($spec.tasks | Where-Object id -eq $id) $calls $answer }
    $puts = @(foreach ($p in @(@('slug', 11, $false), @('hare', 15, $false), @('mink', 10, $false), @('puma', 62, $true))) { & $done 'put' @{ key = $p[0]; value = $p[1] } '' $p[2] })
    Check 'held-out traces' "$(& $trace H1 @(& $done 'inventory' @{ item = 'NB-5685' } '{"count":235}' $false)) $(& $trace H2 @(& $done 'step' @{ n = 5 } '{"code":5602,"n":5}' $false)) $(& $trace H3 $puts) $(& $trace H4 @(& $done 'memo' @{} 'Lena will still chair the session. Parking passes are at the front desk.' $false))" 'True True True True'
    Check 'memo prefix without the H4 answer' "$(& $trace H4 @(& $done 'memo' @{} 'Planning memo, week 14. The quarterly review moves from Thursday to Friday because the main room is being repainted.' $false))" 'False'
    Check 'a refused put that was not tried, a step in another order' "$(& $trace H3 $puts[0, 1, 2]) $(& $trace H2 @(& $done 'step' @{ n = 5 } '{"code":3216,"n":5}' $false) $false)" 'False False'
    $script:Arm = 'G'
    Check 'G without run_code: N1 needs none, T1 does' "$(& $trace N1 @()) $(& $trace T1 @())" 'True False'

    $keyed = New-TemporaryFile
    try {
        Set-Content $keyed '{"type":"user","timestamp":"2026-01-01T00:00:00Z","mcpMeta":{"structuredContent":{"":1}},"message":{"content":[]}}'
        Check 'a record with an empty key' (Parse-Claude $keyed).requests 0
        # Only an empty key is named: not an empty value, an empty string in an array or a quote inside a string.
        $text = '{"":",\"","a":[1,""],"b":{"x":1, "": ""}}'
        Check 'the empty keys of a record' (Name-EmptyKeys $text) '{"(empty)":",\"","a":[1,""],"b":{"x":1, "(empty)": ""}}'
    } finally { Remove-Item $keyed }

    $script:HostName = 'claude'; $script:Transcript = "$fx\claude-o-t1.jsonl"; $script:Run = "$fx\claude-main"; $script:Arm = 'O'; $script:Task = 'T1'
    Check 'the position of run.json in the row' (Row).position 7

    # next-measurement S1 on rows with known outcomes. The order holds 30 blocks of the claim cells, O in the first 15.
    # O and Native have 1000 tokens, plus 50 in an odd block and minus 50 in an even one, in 4 requests; G has 600 ± 30 in
    # 2 requests where $g gives nothing else. The expected intervals were computed apart from this script (t by numerical
    # integration of its density, Welch's degrees of freedom and Newcombe's formula written out again).
    $plan = [pscustomobject]@{ stage = 'main'; rows = @($position = 0
            foreach ($block in 1..30) {
                foreach ($name in @('G', 'Native') + @(if ($block -le 15) { 'O' })) {
                    foreach ($task in $spec.main.tasks) { [pscustomobject]@{ position = ++$position; block = $block; arm = $name; task = $task } }
                }
            }) }
    $make = { param([scriptblock]$g = { @{} }, [int]$blocks = 15)
        foreach ($entry in $plan.rows) {
            if ($entry.block -gt $blocks) { continue }
            $cell = @{ mean = 1000; spread = 50; success = $true; requests = 4; product = 0 }
            if ($entry.arm -eq 'G') {
                $cell = @{ mean = 600; spread = 30; success = $true; requests = 2; product = 100 }
                $other = & $g $entry.task $entry.block
                foreach ($key in $other.Keys) { $cell[$key] = $other[$key] }
            }
            $cpu = 100 + $entry.block % 2
            [pscustomobject]@{ arm = $entry.arm; task = $entry.task; position = $entry.position; stage = 'main'; status = 'ok'; success = $cell.success
                tokens = [pscustomobject]@{ total = $cell.mean + $(if ($entry.block % 2) { $cell.spread } else { -$cell.spread }) }
                requests = $cell.requests; wallSeconds = 10
                resources = [pscustomobject]@{ tree = [pscustomobject]@{ startupCpuMs = $cpu; taskCpuMs = 2 * $cpu; peakCommit = $cpu }
                    groups = [pscustomobject]@{ product = [pscustomobject]@{ peakCommit = $cell.product } } } }
        }
    }
    $sum = { param([object[]]$rows) Summarize $rows $plan }
    $token = { param($summary, $look, $against, $task) $t = @($summary.looks[$look].comparisons[$against].tokens | Where-Object { $_.task -eq $task })[0]
        "$($t.ratio) $($t.low) $($t.high) $($t.verdict)" }
    $success = { param($summary, $look, $against) $c = $summary.looks[$look].comparisons[$against].success
        "$($c.difference) $($c.low) $($c.high) $($c.verdict)" }
    $outcome = { param($summary) "$($summary.result): $(@($summary.looks | ForEach-Object { "$($_.n) at $($_.level) $($_.result)" }) -join ', ')" }
    Check 'the normal quantiles of the two looks' "$(Round4 (Student-T 0.99 1e6)) $(Round4 (Student-T 0.985 1e6))" '2.3264 2.1701'

    # Blocks 16 to 30 hold rows that would fail: look 1 does not read them.
    $s = & $sum (& $make { param($task, $block) if ($block -gt 15) { @{ mean = 5000 } } else { @{} } } 30)
    Check 'passed at look 1, on its blocks alone' (& $outcome $s) 'passed: 15 at 0.01 passed'
    Check 'passed: token interval' (& $token $s 0 0 'T1') '0.6 0.5728 0.6285 below'
    Check 'passed: success over the claim tasks' (& $success $s 0 0) '0 -0.0567 0.0567 supported'
    Check 'the claim tasks, against O and Native' (@($s.looks[0].comparisons | ForEach-Object { "$($_.against): $($_.tokens.task -join ' ')" }) -join ', ') 'O: T1 T3 T7 H1 H2 H3, Native: T1 T3 T7 H1 H2 H3'
    $s = & $sum (& $make { @{ mean = 1500 } })
    Check 'not passed at look 1' (& $outcome $s) 'not passed: 15 at 0.01 not passed'
    Check 'not passed: token interval' (& $token $s 0 0 'T1') '1.497 1.4434 1.5526 not below'
    $s = & $sum (& $make { param($task, $block) @{ success = $block -le 7 } })
    Check 'not passed by a refuted success' "$(& $outcome $s); $(& $success $s 0 0); $(& $token $s 0 0 'T1')" 'not passed: 15 at 0.01 not passed; -0.5333 -0.6503 -0.3999 refuted; 0.6 0.5728 0.6285 below'

    # T3 of G: 900 ± 300 in blocks 1 to 15, which leaves look 1 undecided, then what each case names.
    $t3 = { param([double]$later) { param($task, $block) if ($task -eq 'T3') { @{ mean = $(if ($block -le 15) { 900 } else { $later }); spread = 300 } } else { @{} } }.GetNewClosure() }
    $s = & $sum (& $make (& $t3 600) 30)
    Check 'passed at look 2' (& $outcome $s) 'passed: 15 at 0.01 undecided, 30 at 0.015 passed'
    Check 'look 1 undecided by an interval' (& $token $s 0 0 'T3') '0.9169 0.7289 1.1536 undecided'
    Check 'look 2 against O and Native' "$(& $token $s 1 0 'T3'); $(& $token $s 1 1 'T3'); $(& $token $s 1 1 'T1')" '0.7475 0.6142 0.9097 below; 0.75 0.6169 0.9119 below; 0.6 0.5827 0.6178 below'
    Check 'look 2 success, G 180 and O 90' (& $success $s 1 0) '0 -0.0255 0.0497 supported'
    $s = & $sum (& $make (& $t3 1800) 30)
    Check 'not passed at look 2' "$(& $outcome $s); $(& $token $s 1 0 'T3'); $(& $token $s 1 1 'T3')" 'not passed: 15 at 0.01 undecided, 30 at 0.015 not passed; 1.3455 1.1389 1.5896 not below; 1.35 1.144 1.5931 not below'
    $s = & $sum (& $make { param($task, $block) if ($task -eq 'T3') { @{ mean = 950; spread = 300 } } else { @{} } } 30)
    Check 'undecided by an interval at look 2' "$(& $outcome $s); $(& $token $s 1 0 'T3'); $(& $token $s 1 1 'T3')" 'undecided: 15 at 0.01 undecided, 30 at 0.015 undecided; 0.9468 0.826 1.0854 undecided; 0.95 0.8299 1.0875 undecided'
    Check 'look 2 not run' (& $outcome (& $sum (& $make (& $t3 600)))) 'undecided: 15 at 0.01 undecided'

    $cut = { param($rows) @($rows | Where-Object { -not ($_.arm -eq 'O' -and $_.task -eq 'T7' -and $_.position -le 54) }) }
    $s = & $sum (& $cut (& $make))
    Check 'undecided by a short cell' "$(& $outcome $s); $(& $token $s 0 0 'T7'); $(& $success $s 0 0); $(& $token $s 0 1 'T7')" 'undecided: 15 at 0.01 undecided;    undecided;    undecided; 0.6 0.5728 0.6285 below'
    Check 'a cell short at the end of the stage' (& $outcome (& $sum (& $cut (& $make { @{} } 30)))) 'undecided: 15 at 0.01 undecided, 30 at 0.015 undecided'

    $others = foreach ($task in 'H4', 'N1', 'T1') { [pscustomobject]@{ arm = 'G'; task = $task; position = 1; stage = $(if ($task -eq 'T1') { 'pilot' } else { 'main' }); status = 'ok'; success = $false; tokens = [pscustomobject]@{ total = 99999 }; requests = 40 } }
    $s = & $sum (@(& $make) + $others)
    Check 'no verdict from pilot rows, H4 or N1' "$(& $outcome $s); $(& $token $s 0 0 'T1'); $(@($s.cells.task | Sort-Object -Unique) -join ' ')" 'passed: 15 at 0.01 passed; 0.6 0.5728 0.6285 below; H1 H2 H3 T1 T3 T7'

    # G fails T7 in blocks 1 to 3: each task's success difference stands beside its ratio.
    $s = & $sum (& $make { param($task, $block) @{ success = -not ($task -eq 'T7' -and $block -le 3) } })
    $beside = { param($task) $t = @($s.looks[0].comparisons[0].tokens | Where-Object { $_.task -eq $task })[0]; "$($t.ratio) $($t.successDifference.difference) $($t.successDifference.low) $($t.successDifference.high)" }
    Check 'success difference beside each ratio' "$(& $beside 'T7'); $(& $beside 'T1')" '0.6 -0.2 -0.4519 0.0415; 0.6 0 -0.2039 0.2039'
    Check 'undecided by the success verdict' "$(& $outcome $s); $(& $success $s 0 0)" 'undecided: 15 at 0.01 undecided; -0.0333 -0.1101 0.0282 undecided'

    # By class: T1 and H1 one-call at 1.05, the other claim tasks several-call at 1.00, and the rule before the pilot
    # (1.00 for every task) beside each verdict and each result. G at 1000 ± 20 against 1000 ± 50 gives 0.998 with
    # 0.9623 to 1.0351, at 1100 ± 20 1.0977 with 1.0587 to 1.1381 (computed apart, as above).
    $old = { param($summary) "$($summary.resultOldRule): $(@($summary.looks | ForEach-Object { "$($_.n) $($_.resultOldRule)" }) -join ', ')" }
    $classed = { param($summary, $against, $task) $t = @($summary.looks[0].comparisons[$against].tokens | Where-Object { $_.task -eq $task })[0]
        "$($t.class) $($t.bound) $($t.verdict) $($t.verdictOldRule)" }
    $s = & $sum (& $make)
    Check 'each claim task at its class bound' "$(& $classed $s 0 'T1'); $(& $classed $s 1 'H1'); $(& $classed $s 0 'T3'); $(& $classed $s 1 'H3')" 'one-call 1.05 below below; one-call 1.05 below below; several-call 1 below below; several-call 1 below below'
    Check 'the rule before the pilot beside a pass' (& $old $s) 'passed: 15 passed'
    $s = & $sum (& $make { param($task, $block) if ($task -eq 'T1') { @{ mean = 1000; spread = 20 } } else { @{} } })
    Check 'a one-call comparison below 1.05 only' "$(& $outcome $s); $(& $old $s); $(& $token $s 0 0 'T1'); $(& $classed $s 1 'T1')" 'passed: 15 at 0.01 passed; undecided: 15 undecided; 0.998 0.9623 1.0351 below; one-call 1.05 below undecided'
    $s = & $sum (& $make { param($task, $block) if ($task -eq 'T3') { @{ mean = 1000; spread = 20 } } else { @{} } })
    Check 'a several-call comparison judged at 1.00' "$(& $outcome $s); $(& $old $s); $(& $token $s 0 0 'T3')" 'undecided: 15 at 0.01 undecided; undecided: 15 undecided; 0.998 0.9623 1.0351 undecided'
    $s = & $sum (& $make { param($task, $block) if ($task -eq 'H1') { @{ mean = 1100; spread = 20 } } else { @{} } })
    Check 'a one-call comparison not below 1.05' "$(& $outcome $s); $(& $old $s); $(& $token $s 0 1 'H1')" 'not passed: 15 at 0.01 not passed; not passed: 15 not passed; 1.0977 1.0587 1.1381 not below'
    # A claim task whose class is missing gets no verdict.
    $classless = $spec.tasks | Where-Object id -eq 'T7'
    $classless.PSObject.Properties.Remove('class')
    $why = try { $null = Summarize @(& $make) $plan; 'judged' } catch { "$_" }
    $classless | Add-Member -NotePropertyName class -NotePropertyValue 'several-call'
    Check 'a claim task without a class' $why 'tasks.json gives claim task T7 no class with a bound'

    # What is reported without a verdict.
    $rows = @(& $make)
    $s = & $sum $rows
    $based = $s.comparisons[0].largerBase[0]
    Check 'the ratio at a larger base context' "$($based.task) $($based.ratio) $($based.low) $($based.high) $($based.successDifference.difference)" 'T1 0.501 0.5008 0.5012 0'
    $of = { param($summary, $metric) @($summary.comparisons[0].measured | Where-Object { $_.task -eq 'T1' -and $_.metric -eq $metric })[0] }
    $cpu = & $of $s 'resources.tree.taskCpuMs'
    Check 'CPU ratio without a verdict' "$($cpu.ratio) $(@($cpu.Keys) -join ',')" '1 task,metric,first,second,ratio,low,high'
    Check 'a metric the source lacks' (& $of $s 'resources.groups.host.peakCommit').ratio 'not available'
    Check 'no product group in the other arm' (& $of $s 'resources.groups.product.peakCommit').ratio 'not available'
    Check 'no verdict in any reported row' @(@($s.comparisons.measured) + @($s.comparisons.largerBase) | Where-Object { $_.Contains('verdict') }).Count 0
    Check 'O to Native' "$($s.oToNative[0].tokens.ratio) $($s.oToNative[0].turns.ratio) $($s.oToNative[0].success)" '1 1 1'
    # One G run of T1 without its requests and its product group.
    $one = $rows | Where-Object { $_.arm -eq 'G' -and $_.task -eq 'T1' } | Select-Object -Last 1
    $one.requests = 'not available'; $one.resources.groups = [pscustomobject]@{}
    $rows | Where-Object { $_.arm -eq 'O' } | ForEach-Object { $_.resources.groups.product.peakCommit = 50 }
    $s = & $sum $rows
    Check 'a metric one run lacks' "$($s.comparisons[0].largerBase[0].ratio), $((& $of $s 'resources.groups.product.peakCommit').ratio), $($s.looks[0].comparisons[0].tokens[0].ratio)" 'not available, not available, 0.6'

    $pilot = @(& $make | ForEach-Object { $_.stage = 'pilot'; $_ })
    $s = Summarize $pilot $null
    Check 'pilot usage, and no verdict' "$($s.totalTokens) $($s.Contains('looks')) $($s.Contains('comparisons'))" "$([long]($pilot | ForEach-Object { $_.tokens.total } | Measure-Object -Sum).Sum) False False"
    exit $failed
}

if ($Summary) {
    $rows = @(Get-ChildItem -Recurse -File -Filter row.json $Summary | ForEach-Object { Get-Content -Raw $_.FullName | ConvertFrom-Json })
    $plan = if ($Order) { Get-Content -Raw $Order | ConvertFrom-Json }
    Summarize $rows $plan | ConvertTo-Json -Depth 8
    exit 0
}
Row | ConvertTo-Json -Depth 6
