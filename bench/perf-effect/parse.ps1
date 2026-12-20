#Requires -Version 7
<#
Parses one recorded run of docs/changes/perf-effect-proof (spec S6, S7, S3 post-run audit) into one JSON row.

  parse.ps1 -HostName claude -Transcript <session .jsonl> [-Run <run dir>] -Arm <arm> -Task <id> -Scale <n>
  parse.ps1 -HostName codex  -Run <run dir>                               -Arm <arm> -Task <id> -Scale <n>
  parse.ps1 -SelfTest        (checks the fixtures under fixtures/)
#>
param(
    [ValidateSet('claude', 'codex')][string]$HostName,
    [string]$Transcript, [string]$Run,
    [ValidateSet('O', 'Native', 'G', 'H')][string]$Arm,
    [string]$Task, [int]$Scale = 8,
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

# S3: the tool names an arm may call, with server ids limited to the run's scale.
function Allowed([string]$name) {
    $m = [regex]::Match($name, '^mcp__(?:codemode__)?s([0-9]+)__')
    if ($m.Success -and [int]$m.Groups[1].Value -gt $Scale) { return $false }
    switch ($Arm) {
        'O' { $name -match '^mcp__s[0-9]+__' }
        'Native' { $name -match '^mcp__s[0-9]+__' -or $name -eq 'REPL' }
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
    if ($Arm -eq 'G' -and -not ($calls | Where-Object { $_.name -eq 'mcp__codemode__run_code' -and $_.end -and -not $_.isError })) { return $false }
    $codeOk = [bool]($calls | Where-Object { $_.code -and $_.end -and -not $_.isError })
    foreach ($need in $def.trace) {
        if (-not (Direct-Ok $need $calls) -and -not ($codeOk -and $answerOk)) { return $false }
    }
    $true
}

function Parse-Claude([string]$path) {
    $entries = Get-Content $path | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json }
    $usage = [ordered]@{}; $calls = [System.Collections.Generic.List[object]]::new(); $byId = @{}
    $answer = ''; $first = $null; $last = $null; $model = $null
    foreach ($e in $entries) {
        if ($e.type -notin 'user', 'assistant') { continue }
        $ts = [datetime]$e.timestamp
        if ($e.type -eq 'user' -and -not $first) { $first = $ts }
        if ($e.type -eq 'assistant') {
            $last = $ts
            if ($e.message.model) { $model = $e.message.model }
            # S7: one model message can span several entries with the same ID; its usage counts once, from the last entry.
            if ($e.message.id -and $e.message.usage) { $usage[$e.message.id] = $e.message.usage }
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
    [ordered]@{
        tokens = [ordered]@{ input = & $sum 'input_tokens'; output = & $sum 'output_tokens'; cacheRead = & $sum 'cache_read_input_tokens'; cacheCreation = & $sum 'cache_creation_input_tokens' }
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
    [ordered]@{ tokens = $tokens; requests = $null; items = $itemIds.Count; codeItems = $codeItems; calls = $calls; answer = $answer; model = $null; extra = $extra; wallSeconds = $null }
}

function Resources([string]$dir, $calls) {
    $csv = if ($dir) { Join-Path $dir 'memory.csv' }
    if (-not $csv -or -not (Test-Path $csv)) { return @{ memory = 'not available' } }
    $rows = @(Import-Csv $csv)
    $firstCall = @($calls | Sort-Object start | Select-Object -First 1)
    # One entry per process (PID and creation time); startup is creation to the run's first tool call.
    $memory = @(foreach ($g in $rows | Group-Object pid, startTime) {
            $one = $g.Group[0]
            [ordered]@{
                pid = [int]$one.pid; name = $one.name; startTime = $one.startTime
                maxWorkingSet = ($g.Group | ForEach-Object { [long]$_.workingSet } | Measure-Object -Maximum).Maximum
                maxPeakWorkingSet = ($g.Group | ForEach-Object { [long]$_.peakWorkingSet } | Measure-Object -Maximum).Maximum
                startupSeconds = $(if ($one.name -in 'codemode-gateway', 'codemode-synth-server' -and $one.startTime -and $firstCall) { ($firstCall[0].start - [datetime]$one.startTime).TotalSeconds } else { 'not available' })
            }
        })
    @{ memory = $memory }
}

function Row {
    $def = $spec.tasks | Where-Object id -eq $Task
    $p = if ($HostName -eq 'claude') { Parse-Claude $Transcript } else { Parse-Codex $Run }
    $meta = if ($Run -and (Test-Path (Join-Path $Run 'run.json'))) { Get-Content -Raw (Join-Path $Run 'run.json') | ConvertFrom-Json }
    if ($meta -and $HostName -eq 'codex') { $p.wallSeconds = ([datetime]$meta.end - [datetime]$meta.start).TotalSeconds }
    $deviations = @(@($p.calls | Where-Object { -not (Allowed $_.name) } | ForEach-Object { "tool $($_.name)" }) + @($p.extra | Where-Object { $_ }))
    # Without run metadata the exit is unknown and the run cannot succeed.
    $exitOk = if ($meta) { $meta.exit -eq 0 -and -not $meta.stopped } else { 'unknown' }
    $answerOk = (Normalize $p.answer) -eq (Normalize $def.answer)
    $traceOk = Trace-Ok $def $p.calls $answerOk
    $counts = [ordered]@{}; foreach ($c in $p.calls) { $counts[$c.name] = 1 + [int]$counts[$c.name] }
    $res = Resources $Run $p.calls
    [ordered]@{
        host = $HostName; arm = $Arm; task = $Task; scale = $Scale; model = $(if ($p.model) { $p.model } else { 'not recorded by the Host' })
        success = ($exitOk -eq $true) -and $answerOk -and $traceOk -and $deviations.Count -eq 0
        exitOk = $exitOk; answerOk = $answerOk; traceOk = $traceOk; deviations = $deviations
        tokens = $p.tokens; requests = $(if ($null -ne $p.requests) { $p.requests } else { 'not available' }); items = $(if ($null -ne $p.items) { $p.items } else { 'not available' })
        toolCalls = $counts
        toolLatencyMs = @($p.calls | Where-Object end | ForEach-Object { [math]::Round(($_.end - $_.start).TotalMilliseconds) })
        codeItems = $p.codeItems; wallSeconds = $p.wallSeconds; processes = $res.memory
    }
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
    )
    $failed = 0
    foreach ($c in $checks) {
        $script:HostName = $c.host; $script:Transcript = $c.transcript; $script:Run = $c.run; $script:Arm = $c.arm; $script:Task = $c.task; $script:Scale = $(if ($c.scale) { $c.scale } else { 8 })
        $r = Row
        $label = "$($c.host) $($c.task) $(Split-Path -Leaf ($c.transcript ?? $c.run))"
        if (& $c.expect $r) { "ok   $label" } else { $failed++; "FAIL $label : $($r | ConvertTo-Json -Depth 5 -Compress)" }
    }
    exit $failed
}

Row | ConvertTo-Json -Depth 6
