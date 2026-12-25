#Requires -Version 7
<#
Codex batch of docs/changes/perf-effect-proof (spec S11). run.ps1 -Mode Prepare makes the disposable root and
run.ps1 -Mode Order the run order (a Codex root of its own, a seed of its own); run.ps1 -Mode Contain wraps every run;
parse.ps1 -Summary computes S9 over the rows written here.

  Catalog: -Root -CodexHome <signed-in home> -Model <id> -Effort <level> -TreeConfirmed
                        new batch after 'tether --list' showed no run of this root left: saves the account's model list and the arm
                        catalogs, core doctor. BLOCKED when the list differs from an earlier batch's in the root.
                        -Bundled takes the built-in list without a sign-in; no run accepts it.
  Check:   -Root        the pre-run check of the three arms, with no model call
  Run:     -Root -OrderFile <order.json> -Position <n> -Out <new run dir>
                        one position. Started under tether, give each run a tether of its own with --timeout 1200 or
                        more: the run's 900 s, the runner's 120 s guard and the 60 s by which an inner tether ends first.
  Parse:   -Out <run dir>   writes row.json again from the run's records
  SelfTest:             arguments, catalog edit, offered sets, fixtures and verdicts; starts no Codex
parse.ps1 -Summary does not sum the code-mode host group or the refused attempts: the report of the pilot and of the
main measurement adds them from the row.json files.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)][ValidateSet('Catalog', 'Check', 'Run', 'Parse', 'SelfTest')][string]$Mode,
    [string]$Root, [string]$CodexHome, [string]$Model, [string]$Effort, [string]$OrderFile, [string]$Out, [int]$Position,
    [string]$Codex = (Join-Path $HOME '.codex\packages\standalone\releases\0.180.0-x86_64-pc-windows-msvc\bin\codex.exe'),
    [switch]$Bundled, [switch]$TreeConfirmed
)
$ErrorActionPreference = 'Stop'
# Codex writes UTF-8; in the console's code page its model list does not parse.
[Console]::OutputEncoding = $OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$here = $PSScriptRoot
if ($Root) { $Root = [System.IO.Path]::GetFullPath($Root) }
if ($Out) { $Out = [System.IO.Path]::GetFullPath($Out) }
if ($CodexHome) { $CodexHome = [System.IO.Path]::GetFullPath($CodexHome) }
$Codex = [System.IO.Path]::GetFullPath($Codex)
$taskFile = Join-Path $here 'tasks.json'
$spec = Get-Content -Raw $taskFile | ConvertFrom-Json
$version = 'codex-cli 0.180.0'
$images = 'codemode-gateway.exe', 'codemode.exe', 'codemode-worker.exe'
$deadline = 900
$maxRequests = 40
$Scale = $spec.pilot.scale
$arms = 'O', 'G', 'Native'
$resourceTools = 'list_mcp_resources', 'list_mcp_resource_templates', 'read_mcp_resource'

# run.ps1 and parse.ps1 serve the Claude Code batch and stay unchanged, so their functions are read from them.
function Source-Of([string]$file, [string[]]$names) {
    $ast = [System.Management.Automation.Language.Parser]::ParseFile((Join-Path $here $file), [ref]$null, [ref]$null)
    foreach ($name in $names) {
        $found = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $false)
        if (-not $found) { throw "$file has no function $name" }
        $found.Extent.Text
    }
}
foreach ($text in @(Source-Of 'run.ps1' 'Fail', 'Test-Under', 'Servers', 'Synth-Path', 'Gateway-Path', 'Code-Mode', 'Via-Gateway', 'Now', 'Save', 'Load', 'Hash',
            'Core-Doctor', 'Use-Accounting', 'Assert-Prepared', 'Arm-Files', 'Quote', 'Job-Name', 'Start-JobSampler', 'Stop-Sampler', 'Stop-Batch', 'New-RunDir') +
        @(Source-Of 'parse.ps1' 'Normalize', 'Is-Code', 'New-Call', 'Text-Of', 'Direct-Ok', 'Trace-Ok', 'Sum-Of', 'Max-Of', 'Name-EmptyKeys')) { . ([scriptblock]::Create($text)) }

# gateway §6: Codex's code-mode host is a group of its own.
function Group-Of([int]$processId, [string]$image, [int]$wrapperPid) {
    if ($processId -eq $wrapperPid -or $image -eq 'tether.exe') { 'harness' }
    elseif ($image -eq 'codex-code-mode-host.exe') { 'codehost' }
    elseif ($image -eq 'codemode-synth-server.exe') { 'synth' }
    elseif ($image -in $images) { 'product' }
    else { 'host' }
}
$resources = "$(Source-Of 'parse.ps1' 'Resources')".Replace("'host', 'synth', 'product', 'harness'", "'host', 'codehost', 'synth', 'product', 'harness'").
    Replace('@($groups.host, $groups.synth, $groups.product)', '@($groups.host, $groups.codehost, $groups.synth, $groups.product)')
if ([regex]::Matches($resources, 'codehost').Count -ne 2) { throw 'parse.ps1 no longer lists its groups as expected' }
. ([scriptblock]::Create($resources))

$real = (Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'local-codemode'), (Join-Path ([Environment]::GetFolderPath('UserProfile')) '.local-codemode')
foreach ($dir in $Root, $Out) { if ($dir -and (Test-Under $dir $real)) { Fail 'BLOCKED: a root or output under the real install or state' } }
$ownerCodex = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.codex'
if ($CodexHome -and (Test-Under $CodexHome @($ownerCodex))) { Fail "BLOCKED: -CodexHome is the owner's Codex home" }
if ("$Root$Codex".Contains("'")) { Fail 'a path with a quote cannot be passed as a TOML literal' }

# The four keys that fix an arm's tools; every other value of the account's list stays.
function Arm-Catalog([string]$json, [string]$toolMode) {
    $node = [System.Text.Json.Nodes.JsonNode]::Parse($json)
    foreach ($entry in $node['models']) {
        $entry['tool_mode'] = [System.Text.Json.Nodes.JsonValue]::Create($toolMode)
        $entry['apply_patch_tool_type'] = $null
        $entry['experimental_supported_tools'] = [System.Text.Json.Nodes.JsonArray]::new()
        $entry['multi_agent_version'] = $null
    }
    $node.ToJsonString()
}
function Tool-Mode([string]$arm) { if ($arm -eq 'Native') { 'code_mode_only' } else { 'direct' } }

# The arguments before 'exec' or 'debug'. They hold nothing of a run, so every run of an arm in a batch has equal ones.
function Arm-Arguments([string]$catalog) {
    foreach ($feature in 'shell_tool', 'unified_exec', 'view_image', 'image_generation', 'apps', 'plugins', 'browser_use', 'multi_agent', 'goals', 'sleep_tool', 'tool_suggest', 'memories') { '--disable'; $feature }
    foreach ($kv in "approval_policy='never'", "web_search='disabled'", 'tools.experimental_request_user_input.enabled=false', 'project_doc_max_bytes=0',
        'skills.include_instructions=false', 'skills.bundled.enabled=false', 'check_for_update_on_startup=false', "model_catalog_json='$catalog'") { '-c'; $kv }
    if ($Arm -eq 'Native') { '-c'; 'features.code_mode_host={enabled=true,disable_in_process_fallback=true}' }
    $registered = if (Via-Gateway) { @{ codemode = @{ command = (Gateway-Path); args = @('serve', '--host', 'codex') } } } else { (Arm-Files).mcp.mcpServers }
    foreach ($server in $registered.Keys | Sort-Object) {
        $of = "mcp_servers.$server"
        foreach ($kv in "$of.command='$($registered[$server].command)'", "$of.args=[$(($registered[$server].args | ForEach-Object { "'$_'" }) -join ',')]",
            "$of.required=true", "$of.default_tools_approval_mode='approve'", "$of.tool_timeout_sec=3720") { '-c'; $kv }
        # next-measurement S6: G loads run_code from the first request, as the plugin entry does (short-tool-text S2).
        if (Via-Gateway) { '-c'; "$of.omit_tools_from=['deferred']" }
    }
}

# Writes the Gateway's settings for G and returns what a later run of the arm must reproduce.
function Arm-Setup($batch) {
    if (Via-Gateway) { Save (Arm-Files).gateway (Join-Path $Root 'settings.json') }
    $catalog = Join-Path $batch.dir "catalog-$(Tool-Mode $Arm).json"
    if ((Hash $catalog) -ne $batch.catalogs.(Tool-Mode $Arm)) { Fail "BLOCKED: the catalog of arm $Arm changed" }
    $arguments = @(Arm-Arguments $catalog)
    $text = (@($arguments) + $batch.model + $batch.effort + $batch.catalogs.(Tool-Mode $Arm) + $(if (Via-Gateway) { Hash (Join-Path $Root 'settings.json') })) -join "`n"
    @{ arguments = $arguments; hash = [Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData([System.Text.Encoding]::UTF8.GetBytes($text))) }
}

function Model-Arguments($batch, [string]$work) { '-s'; 'read-only'; '-C'; $work; '-m'; $batch.model; '-c'; "model_reasoning_effort=$($batch.effort)" }

# What a prompt-input rendering offers: top-level tool names, the names nested in exec, the deferred namespaces, and
# each instruction message and namespace description by hash and size only.
function Offered([string]$json) {
    $tools = @(); $nested = @(); $namespaces = @(); $instructions = @(); $descriptions = @()
    $digest = { param([string]$text) $bytes = [System.Text.Encoding]::UTF8.GetBytes($text)
        [ordered]@{ bytes = $bytes.Length; sha256 = [Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant() } }
    foreach ($item in $json | ConvertFrom-Json -Depth 100) {
        if ($item.type -eq 'additional_tools') {
            foreach ($tool in $item.tools) {
                if ($tool.type -ne 'namespace') { $tools += $(if ($tool.name) { $tool.name } else { $tool.type }); continue }
                foreach ($inner in $tool.tools) {
                    $tools += "$($tool.name).$($inner.name)"
                    if ($inner.name -eq 'exec') { $nested += @([regex]::Matches($inner.description, '(?m)^### `([^`]+)`') | ForEach-Object { $_.Groups[1].Value }) }
                }
            }
            continue
        }
        foreach ($part in @($item.content)) {
            $instructions += [ordered]@{ type = $item.type; role = $item.role } + (& $digest "$($part.text)")
            $list = [regex]::Match("$($part.text)", '(?s)Deferred tool namespaces:\r?\n(.*?)</tools>')
            foreach ($line in @($list.Groups[1].Value -split '\r?\n' | Where-Object { $_.Trim() })) {
                # '- <name>', or for a server with instructions '- <name>: <their first line>'. Any other line is kept
                # whole, so that it differs from every arm's set.
                $entry = [regex]::Match($line, '^- ([A-Za-z0-9_-]+)(?:: (\S.*))?$')
                if (-not $entry.Success) { $namespaces += $line; continue }
                $namespaces += $entry.Groups[1].Value
                if ($entry.Groups[2].Success) { $descriptions += [ordered]@{ namespace = $entry.Groups[1].Value } + (& $digest $entry.Groups[2].Value) }
            }
        }
    }
    [ordered]@{ tools = @($tools | Sort-Object); nested = @($nested | Sort-Object); namespaces = @($namespaces | Sort-Object); instructions = $instructions; descriptions = $descriptions }
}

# S11: the differences between what is offered and the arm's set; none when they are equal.
function Offered-Differences($offered) {
    $want = @{
        # next-measurement S6: in G run_code is the Gateway's only function, in the request itself and in no deferred namespace.
        # tool_search as the model-free check recorded it for v0.6.1 (plan item 8): offered in O, not in G.
        tools = if ($Arm -eq 'Native') { 'functions.exec', 'functions.wait' } else { @($resourceTools | ForEach-Object { "functions.$_" }) + @(if ($Arm -eq 'O') { 'tool_search' }) + @(if (Via-Gateway) { 'mcp__codemode.run_code' }) }
        nested = if ($Arm -eq 'Native') { $resourceTools }
        namespaces = if (-not (Via-Gateway)) { Servers | ForEach-Object { "mcp__$_" } }
    }
    foreach ($kind in 'tools', 'nested', 'namespaces') {
        $got = @($offered.$kind) -join ' '
        $expected = @($want[$kind] | Where-Object { $_ } | Sort-Object) -join ' '
        if ($got -cne $expected) { "$($kind): offered '$got', allowed '$expected'" }
    }
}

# What the rollout records: the usage totals, the turns, model and effort, and the model's calls with their outputs.
function Read-Rollout([string[]]$lines) {
    $calls = [System.Collections.Generic.List[object]]::new(); $outputs = @{}; $contexts = @(); $usage = $null; $turns = 0; $last = $null
    foreach ($line in $lines) {
        # The last line of a rollout that is still written can be cut.
        $record = try { $line | ConvertFrom-Json -Depth 100 } catch { continue }
        $p = $record.payload
        if ($record.type -eq 'turn_context') { $contexts += $p }
        elseif ($record.type -eq 'event_msg' -and $p.type -eq 'token_count' -and $p.info) {
            $usage = $p.info.total_token_usage
            # A repeated count, as for a rate-limit update, is no request.
            if ($usage.total_tokens -ne $last) { $turns++; $last = $usage.total_tokens }
        } elseif ($record.type -eq 'response_item') {
            if ($p.type -like '*_output') { $outputs["$($p.call_id)"] = $p.output }
            elseif ($p.type -like '*_call') { $calls.Add($p) }
        }
    }
    @{ usage = $usage; turns = $turns; contexts = @($contexts); calls = $calls; outputs = $outputs }
}

function Allowed-Mcp([string]$server, [string]$tool) {
    if ($tool -in $resourceTools) { return $true }
    if (Via-Gateway) { $server -eq 'codemode' -and $tool -in 'search_tools', 'get_tool_definition', 'run_code' }
    else { $server -in @(Servers) }
}

# Whether the arm offers a name at the top level. Native offers the servers' tools only inside code.
function Arm-Offers([string]$name) {
    if ($name -cin $resourceTools) { return $true }
    if ($Arm -eq 'Native') { return $name -cin 'exec', 'wait' }
    $m = [regex]::Match($name, '^mcp__(s[0-9]+|codemode)_*(.+)$')
    ($Arm -eq 'O' -and $name -ceq 'tool_search') -or ($m.Success -and (Allowed-Mcp $m.Groups[1].Value $m.Groups[2].Value))
}

# The name as the Host shows it, in its items and its refusals.
function Call-Name($call) { if ("$($call.namespace)" -cin '', 'functions') { "$($call.name)" } else { "$($call.namespace)$($call.name)" } }

# S11's audit of one call of the rollout: nothing when the arm offers it, 'refused' for an attempt the Host refused for
# having no such tool, which reaches nothing, else the deviation.
function Audit-Call($call, $outputs) {
    if ($call.type -eq 'tool_search_call') { if ($Arm -eq 'O') { return } else { return 'tool tool_search' } }
    if ($call.type -notin 'function_call', 'custom_tool_call') { return "rollout $($call.type)" }
    $name = Call-Name $call
    $refusal = if ($call.type -eq 'custom_tool_call') { "unsupported custom tool call: $name" } else { "unsupported call: $name" }
    $output = $outputs["$($call.call_id)"]
    # Exactly the Host's text: a carried-out call that only mentions it is not one.
    if ($output -is [string] -and $output -ceq $refusal) { return 'refused' }
    if (-not (Arm-Offers $name)) { "tool $name" }
}

# One run directory (events.jsonl, rollout.jsonl, run.json and the resource files) to the row parse.ps1 -Summary reads.
function Row-Of([string]$dir) {
    $meta = Load (Join-Path $dir 'run.json')
    $script:Arm = $meta.arm; $script:Task = $meta.task; $script:Scale = $meta.scale
    $def = $spec.tasks | Where-Object id -eq $meta.task
    $calls = [System.Collections.Generic.List[object]]::new(); $byId = @{}; $deviations = [System.Collections.Generic.List[string]]::new()
    $answer = ''; $completed = $null; $failed = $false; $rerouted = $false; $first = $null; $end = $null; $warnings = 0; $attempts = @{}
    foreach ($raw in Get-Content (Join-Path $dir 'events.jsonl')) {
        $record = $raw | ConvertFrom-Json
        $message = try { Name-EmptyKeys $record.line | ConvertFrom-Json -Depth 100 } catch { $null }
        if (-not $message) { continue }
        $ts = [datetime]$record.t
        if ($message.type -eq 'thread.started') { $first = $ts }
        if ($message.type -eq 'turn.completed') { $completed = $message.usage; $end = $ts }
        if ($message.type -eq 'turn.failed') { $failed = $true; $end = $ts }
        if ($message.type -notin 'item.started', 'item.updated', 'item.completed') { continue }
        $item = $message.item
        $done = $message.type -eq 'item.completed'
        if ($item.type -eq 'agent_message') { if ($done) { $answer = $item.text }; continue }
        if ($item.type -eq 'reasoning') { continue }
        if ($item.type -eq 'error') {
            if ("$($item.message)".StartsWith('model rerouted')) { $rerouted = $true }
            # A warning is the Host's notice, not a call.
            elseif ($item.severity -eq 'warning') { $warnings++ }
            else { $deviations.Add('item type error') }
            continue
        }
        if ($item.type -notin 'mcp_tool_call', 'tool_call') { if (-not $byId[$item.id]) { $byId[$item.id] = $true; $deviations.Add("item type $($item.type)") }; continue }
        $call = $byId[$item.id]
        if (-not $call) {
            if ($item.type -eq 'tool_call') {
                $name = "$($item.tool)"
                # An item of a name the arm does not offer must be a refused attempt of the rollout, checked below. An
                # arm's own tool has one when the Host rejected the call before running it, as for bad arguments.
                if (-not (Arm-Offers $name)) { $attempts[$name] = 1 + [int]$attempts[$name] }
            } else {
                $name = if ($item.tool -in $resourceTools) { $item.tool } else { "mcp__$($item.server)__$($item.tool)" }
                if (-not (Allowed-Mcp $item.server $item.tool)) { $deviations.Add("tool $name") }
            }
            $call = New-Call $item.id $name $item.arguments $(if (-not $done) { $ts })
            # Without a result it shows no needed call of the task.
            if ($item.type -eq 'tool_call') { $call.server = $null }
            $byId[$item.id] = $call; $calls.Add($call)
        }
        if ($done) {
            $call.end = $ts
            $call.isError = ($item.status -eq 'failed') -or [bool]$item.error -or [bool]$item.result.isError -or [bool]$item.result.is_error
            $call.result = (Text-Of $item.result.content) + "$($item.error.message)"
        }
    }

    $rollout = Join-Path $dir 'rollout.jsonl'
    $recorded = Read-Rollout @(if (Test-Path $rollout) { Get-Content $rollout })
    $refused = [ordered]@{}
    foreach ($modelCall in $recorded.calls) {
        $verdict = Audit-Call $modelCall $recorded.outputs
        if ($verdict -eq 'refused') { $name = Call-Name $modelCall; $refused[$name] = 1 + [int]$refused[$name] } elseif ($verdict) { $deviations.Add($verdict) }
    }
    foreach ($name in $attempts.Keys) { if ($attempts[$name] -gt [int]$refused[$name]) { $deviations.Add("tool $name without a recorded refusal") } }

    $usage = $recorded.usage
    $tokens = [ordered]@{ input = $usage.input_tokens; cachedInput = $usage.cached_input_tokens; cacheWrite = $usage.cache_write_input_tokens
        output = $usage.output_tokens; reasoning = $usage.reasoning_output_tokens; total = $usage.total_tokens }
    $otherModel = @($recorded.contexts | Where-Object { $_.model -cne $meta.model -or $_.effort -cne $meta.effort }).Count
    $miscounted = $completed -and ([long]$completed.input_tokens + [long]$completed.output_tokens) -ne [long]$usage.total_tokens
    $status = if ($failed) { 'NOT_RUN' } elseif ($rerouted -or $otherModel -or -not $recorded.contexts.Count -or $miscounted) { 'invalid' } else { 'ok' }
    $exitOk = $meta.exit -eq 0 -and -not $meta.stopped
    $answerOk = (Normalize $answer) -eq (Normalize $def.answer)
    $traceOk = Trace-Ok $def $calls $answerOk
    $counts = [ordered]@{}; foreach ($c in $calls) { $counts[$c.name] = 1 + [int]$counts[$c.name] }
    $timed = @($calls | Where-Object { $_.start })
    [ordered]@{
        host = 'codex'; arm = $Arm; task = $Task; scale = $Scale; model = $meta.model; effort = $meta.effort
        stage = $meta.stage; position = $meta.position; status = $status
        success = ($status -eq 'ok') -and $exitOk -and $answerOk -and $traceOk -and $deviations.Count -eq 0
        exitOk = $exitOk; answerOk = $answerOk; traceOk = $traceOk; deviations = @($deviations | Select-Object -Unique)
        refusedAttempts = $refused; warnings = $warnings
        tokens = $tokens; requests = $recorded.turns
        toolCalls = $counts
        toolLatencyMs = @($timed | Where-Object end | ForEach-Object { [math]::Round(($_.end - $_.start).TotalMilliseconds) })
        wallSeconds = $(if ($first -and $end) { ($end - $first).TotalSeconds })
        resources = (Resources $dir $timed)
    }
}

# S11: the run home holds the sign-in and nothing that changes a session. Only names are listed.
function Assert-Home([string]$dir) {
    if (-not (Test-Path -PathType Container $dir)) { Fail 'BLOCKED: no Codex home' }
    $bad = @(Forbidden-Names @(Get-ChildItem -Force -Name $dir))
    if ($bad) { Fail "BLOCKED: the Codex home holds $($bad -join ', ')" }
}
function Forbidden-Names([string[]]$names) { $names | Where-Object { $_ -in 'config.toml', 'AGENTS.md', 'AGENTS.override.md', 'rules', 'hooks', 'hooks.json' } }
function Assert-Version { if (((& $Codex --version) -join ' ') -cne $version) { Fail "BLOCKED: $version is required" } }
# The exit code is the only thing read about the sign-in.
function Assert-Login { & $Codex --no-daemon login status *> $null; if ($LASTEXITCODE -ne 0) { Fail 'BLOCKED: no sign-in in the Codex home' } }
# Codex takes the sign-in of its home, and no key of the environment.
function Use-Home([string]$dir) {
    $env:CODEX_HOME = $dir
    Remove-Item -ErrorAction Ignore Env:OPENAI_API_KEY, Env:OPENAI_BASE_URL, Env:CODEX_API_KEY, Env:CODEX_ACCESS_TOKEN
}

function Get-Batch {
    $null = Assert-Prepared
    if (Test-Path (Join-Path $Root 'batch.stopped')) { Fail 'BLOCKED: the batch is stopped; confirm the tree exit and start a new batch' }
    $batch = if (Test-Path (Join-Path $Root 'batch.json')) { Load (Join-Path $Root 'batch.json') }
    if ($batch.host -ne 'codex') { Fail 'BLOCKED: no Codex batch with a core doctor Ready' }
    $script:Codex = $batch.codex
    Use-Home $batch.codexHome
    Assert-Home $batch.codexHome
    Assert-Version
    $batch
}

# S11: one leftover run directory and relay lock of the last G run are cleared by the next Gateway start.
function Assert-Leftover {
    $runs = Join-Path $Root 'runs'
    $directories = @(Get-ChildItem -Force -Directory -ErrorAction Ignore $runs)
    $locks = @(Get-ChildItem -Force -ErrorAction Ignore $runs -Filter 'cleanup-uncertain*')
    if ($directories.Count -gt 1 -or $locks.Count -gt 1 -or @($locks | Where-Object Name -cnotmatch '^cleanup-uncertain\.relay-[0-9a-f]{32}$').Count) {
        Stop-Batch "leftover: $($directories.Count) run directories, $($locks.Count) locks"
        Fail "BLOCKED: more than one leftover run directory or another lock; batch stopped" 3
    }
}

function Find-Rollout([string]$thread) {
    if ($thread -notmatch '^[0-9a-f-]+$') { return }
    Get-ChildItem -Recurse -File -ErrorAction Ignore (Join-Path $env:CODEX_HOME 'sessions') -Filter "rollout-*-$thread.jsonl" | Select-Object -First 1 -ExpandProperty FullName
}

# The runs of one order must not be split over two model lists, which the account's list can turn into.
function List-Changed($previous, [string]$hash) { $previous.source -eq 'account' -and $previous.baseHash -ne $hash }

# Left in the root once a position of an order has a result.
function Result-Marker([string]$order, [int]$at) { Join-Path $Root "codex\done-$((Hash $order).Substring(0, 16))-$at" }

function Start-Catalog {
    if (-not $Root -or -not $CodexHome -or -not $Model -or -not $Effort) { Fail 'Catalog needs -Root, -CodexHome, -Model and -Effort' }
    if (-not $TreeConfirmed) { Fail "run 'tether --list' first and pass -TreeConfirmed when no run of this root is left" }
    $null = Assert-Prepared
    $batchFile = Join-Path $Root 'batch.json'
    $previous = if (Test-Path $batchFile) { Load $batchFile }
    if ($previous -and $previous.host -ne 'codex') { Fail 'BLOCKED: the root holds a Claude Code batch; prepare a root for Codex' }
    Assert-Home $CodexHome
    Use-Home $CodexHome
    Assert-Version
    if (-not $Bundled) { Assert-Login }
    $id = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ')
    $dir = Join-Path $Root "codex\$id"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $listArguments = @('--no-daemon', 'debug', 'models') + @(if ($Bundled) { '--bundled' })
    $list = (& $Codex @listArguments) -join "`n"
    if ($LASTEXITCODE -ne 0) { Fail 'BLOCKED: codex did not print its model list' }
    Set-Content -Encoding utf8NoBOM -NoNewline -Path (Join-Path $dir 'catalog-base.json') -Value $list
    $baseHash = Hash (Join-Path $dir 'catalog-base.json')
    if (List-Changed $previous $baseHash) { Fail "BLOCKED: the account's model list differs from the earlier batch's; the stage starts again in a new root" }
    $chosen = ($list | ConvertFrom-Json -Depth 100).models | Where-Object slug -ceq $Model
    if (-not $chosen) { Fail "BLOCKED: $Model is not in the account's model list" }
    if ($Effort -cnotin @($chosen.supported_reasoning_levels.effort)) { Fail "BLOCKED: $Model has no effort level $Effort" }
    $catalogs = [ordered]@{}
    foreach ($toolMode in 'direct', 'code_mode_only') {
        $file = Join-Path $dir "catalog-$toolMode.json"
        Set-Content -Encoding utf8NoBOM -NoNewline -Path $file -Value (Arm-Catalog $list $toolMode)
        $catalogs[$toolMode] = Hash $file
    }
    Core-Doctor
    Remove-Item -ErrorAction Ignore (Join-Path $Root 'batch.stopped')
    Save ([ordered]@{ id = $id; host = 'codex'; doctor = 'Ready'; at = (Now); hostVersion = $version; codex = $Codex; codexHome = $CodexHome
            model = $Model; effort = $Effort; namesFunctionsExec = "$($chosen.base_instructions)$($chosen.model_messages | ConvertTo-Json -Depth 20)".Contains('functions.exec')
            source = $(if ($Bundled) { 'bundled' } else { 'account' }); baseHash = $baseHash; catalogs = $catalogs; dir = $dir; checked = @{} }) $batchFile
    "batch $id started: $(if ($Bundled) { 'BUNDLED list, no run accepts it' } else { 'account list' })"
}

function Start-Check {
    $batch = Get-Batch
    $blocked = @()
    foreach ($script:Arm in $arms) {
        $setup = Arm-Setup $batch
        $dir = Join-Path $batch.dir "check-$Arm"
        New-Item -ItemType Directory -Force (Join-Path $dir 'work') | Out-Null
        $argv = @('--timeout', '120', '--', $Codex, '--no-daemon') + $setup.arguments + @(Model-Arguments $batch (Join-Path $dir 'work')) + 'debug', 'prompt-input'
        $rendered = (& tether @argv 2> (Join-Path $dir 'stderr.txt')) -join "`n"
        $exit = $LASTEXITCODE
        $offered = if ($exit -eq 0) { Offered $rendered }
        $differences = @(if ($offered) { Offered-Differences $offered } else { "prompt-input exit $exit" })
        Save ([ordered]@{ arm = $Arm; at = (Now); arguments = $setup.arguments; offered = $offered; differences = $differences
                homeNames = @(Get-ChildItem -Force -Name $batch.codexHome) }) (Join-Path $dir 'check.json')
        $batch.checked | Add-Member -Force -NotePropertyName $Arm -NotePropertyValue $(if (-not $differences) { $setup.hash })
        if ($differences) { $blocked += $Arm; "BLOCKED arm $($Arm): $($differences -join '; ')" } else { "arm $($Arm): offered set as S11" }
    }
    Save $batch (Join-Path $Root 'batch.json')
    if ($blocked) { exit 3 }
}

function Start-Run {
    if (-not $OrderFile -or -not $Position -or -not $Out) { Fail 'Run needs -OrderFile, -Position and -Out' }
    $batch = Get-Batch
    if ($batch.source -ne 'account') { Fail 'BLOCKED: the batch holds the bundled list' }
    Assert-Login
    $plan = Load $OrderFile
    $row = $plan.rows | Where-Object position -eq $Position
    if (-not $row) { Fail "the order has no position $Position" }
    $marker = Result-Marker $OrderFile $Position
    if (Test-Path $marker) { Fail "BLOCKED: position $Position of this order already has a result" }
    foreach ($name in 'hostVersion', 'model', 'effort') { if ($batch.$name -cne $plan.$name) { Fail "BLOCKED: the batch's $name differs from the order's" } }
    if ((Hash $taskFile) -ne $plan.taskFileHash) { Fail 'BLOCKED: the task file changed since the order was written' }
    $script:Arm = $row.arm; $script:Task = $row.task; $script:Scale = $plan.scale
    $def = $spec.tasks | Where-Object id -eq $Task
    Assert-Leftover
    $setup = Arm-Setup $batch
    if ($batch.checked.$Arm -ne $setup.hash) { Fail "BLOCKED: arm $Arm has no pre-run check of these arguments in this batch" }
    $work = New-RunDir
    $argv = @('--timeout', "$deadline", '--', $Codex, '--no-daemon') + $setup.arguments +
        @('exec', '--json', '--ignore-user-config', '--ignore-rules', '--skip-git-repo-check') + @(Model-Arguments $batch $work) + $def.prompt.Replace('{N}', "$Scale")
    $state = Load (Join-Path $Root 'state.json')
    $meta = [ordered]@{ host = 'codex'; hostVersion = $batch.hostVersion; arm = $Arm; task = $Task; scale = $Scale; batch = $batch.id; position = $Position
        stage = $plan.stage; seed = $plan.seed; baseHash = $batch.baseHash; model = $batch.model; effort = $batch.effort; taskFileHash = (Hash $taskFile); executableHashes = $state.hashes
        arguments = $argv; stopped = $false }
    Use-Accounting
    # S3's wrapper form: -File does not pass '--', and -Command needs the exit code handed on.
    $wrapper = "& $(Quote (Join-Path $here 'run.ps1')) -Mode Contain -Out $(Quote $Out) -- tether $(($argv | ForEach-Object { Quote $_ }) -join ' '); exit `$LASTEXITCODE"
    $psi = [System.Diagnostics.ProcessStartInfo]::new('pwsh')
    foreach ($a in '-NoProfile', '-Command', $wrapper) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.UseShellExecute = $false
    $psi.StandardOutputEncoding = $psi.StandardErrorEncoding = [System.Text.UTF8Encoding]::new($false)
    $proc = [System.Diagnostics.Process]::Start($psi)
    # exec would read a piped stdin as more of the prompt.
    $proc.StandardInput.Close()
    $meta.start = Now
    $events = $null; $sampler = $null; $job = $null; $contain = $null; $harness = @(); $thread = $null
    try {
        $stderr = $proc.StandardError.ReadToEndAsync()
        $events = [System.IO.StreamWriter]::new((Join-Path $Out 'events.jsonl'))
        $read = $proc.StandardOutput.ReadLineAsync()
        $clock = [System.Diagnostics.Stopwatch]::StartNew(); $counted = 0
        while ($true) {
            if (-not $contain -and (Test-Path (Join-Path $Out 'contain.json'))) {
                try {
                    $contain = Load (Join-Path $Out 'contain.json')
                    $job = [PerfEffect.Job]::Open((Job-Name $Out))
                    $denied = $false
                    $harness = @(foreach ($processId in $contain.wrapperPid, $contain.commandPid) { [PerfEffect.Job]::OpenQuery($processId, [ref]$denied) })
                    $sampler = Start-JobSampler $job $Out 100
                } catch { if (-not $contain) { Start-Sleep -Milliseconds 20 } }
            }
            if ($read.Wait(100)) {
                $line = $read.Result
                if ($null -eq $line) { break }
                # S11: wall time and tool latency come from these stamps.
                $events.WriteLine((@{ t = (Now); line = $line } | ConvertTo-Json -Compress)); $events.Flush()
                $message = try { $line | ConvertFrom-Json -Depth 100 } catch { $null }
                if ($message.type -eq 'thread.started') { $thread = $message.thread_id }
                if ($message.type -eq 'turn.started' -and $job) {
                    # S7: one accounting snapshot when the prompt is sent.
                    $own = ($harness | ForEach-Object { [PerfEffect.Job]::Times($_)[1] } | Measure-Object -Sum).Sum
                    Save ([ordered]@{ time = (Now); cpuMs = [PerfEffect.Job]::Accounting($job)[0] / 10000.0; harnessCpuMs = $own / 10000.0 }) (Join-Path $Out 'prompt.json')
                }
                $read = $proc.StandardOutput.ReadLineAsync()
            }
            if (-not $meta.stopped -and $clock.ElapsedMilliseconds - $counted -ge 1000) {
                $counted = $clock.ElapsedMilliseconds
                $rollout = if ($thread) { Find-Rollout $thread }
                if ($rollout -and $contain -and (Read-Rollout @(Get-Content $rollout)).turns -ge $maxRequests) {
                    $meta.stopped = $true; $meta.limit = "$maxRequests model requests"
                    tether --stop $contain.commandPid | Out-Null
                }
            }
            # tether ends the tree at the deadline; this only guards the runner against a tether that did not.
            if ($clock.Elapsed.TotalSeconds -gt $deadline + 120) { $meta.stopped = $true; $proc.Kill($true); break }
        }
        $proc.WaitForExit()
        $meta.end = Now
        $meta.exit = $proc.ExitCode
        Set-Content -Encoding utf8NoBOM (Join-Path $Out 'stderr.txt') $stderr.Result
    } catch {
        if (-not $proc.HasExited) { $proc.Kill($true) }
        Stop-Batch "runner error in $Task position $Position"; Fail "runner error: $_; batch stopped" 3
    } finally {
        if ($events) { $events.Close() }
        # A few more ticks, so that the ended processes get their last row.
        if ($sampler) { Start-Sleep -Milliseconds 300; Stop-Sampler $sampler }
    }
    $meta.sampler = if ($sampler) { [ordered]@{ state = "$($sampler.job.State)"; refused = ($sampler.job | Receive-Job -ErrorAction Ignore) } }
    # S7: a metric the source cannot give is not available.
    if ($sampler -and ($meta.sampler.state -ne 'Completed' -or $meta.sampler.refused -ne 0)) { Rename-Item (Join-Path $Out 'memory.csv') 'memory.incomplete.csv' }
    Save $meta (Join-Path $Out 'run.json')
    if ($meta.exit -ne 0 -or $meta.stopped) { Stop-Batch "codex $Arm $Task position $Position exit $($meta.exit) stopped $($meta.stopped)" }
    $rollout = if ($thread) { Find-Rollout $thread }
    if (-not $rollout) { Stop-Batch "no rollout for $Task position $Position"; Fail "no rollout found (exit $($meta.exit)); batch stopped" 3 }
    Copy-Item $rollout (Join-Path $Out 'rollout.jsonl')
    try { $result = Row-Of $Out } catch { Stop-Batch "parse failed for $Task position $Position"; Fail "parse failed: $_; batch stopped" 3 }
    Save $result (Join-Path $Out 'row.json')
    # A NOT_RUN or invalid run is no result and may be repeated.
    if ($result.status -eq 'ok') { Set-Content -Encoding utf8NoBOM -Path $marker -Value $Out }
    if ($result.deviations.Count) { Stop-Batch "deviation in $Task position $Position" }
    if ($result.status -eq 'invalid') { Stop-Batch "invalid $Task position $Position" }
    # next-measurement S1: a run without a result stops the batch; a new batch runs the position again on the owner's word.
    if ($result.status -eq 'NOT_RUN') { Stop-Batch "NOT_RUN $Task position $Position" }
    Assert-Leftover
    if ($meta.exit -ne 0 -or $meta.stopped -or $result.deviations.Count -or $result.status -ne 'ok') {
        Fail "run ended with exit $($meta.exit), stopped=$($meta.stopped), status $($result.status), deviations $($result.deviations -join '; '); batch stopped" 3
    }
    "run done: success=$($result.success), tokens $($result.tokens.total), turns $($result.requests), refused attempts $([int]($result.refusedAttempts.Values | Measure-Object -Sum).Sum)"
}

switch ($Mode) {
    'Catalog' { Start-Catalog }
    'Check' { Start-Check }
    'Run' { Start-Run }
    'Parse' {
        if (-not $Out) { Fail 'Parse needs -Out' }
        $result = Row-Of $Out
        Save $result (Join-Path $Out 'row.json')
        $result | ConvertTo-Json -Depth 8
    }
    'SelfTest' {
        function Check([string]$what, $got, $want) { if ("$got" -cne "$want") { Fail "self-test $($what): got '$got', want '$want'" 1 } }
        $Root = Join-Path $here 'selftest-root'
        $Codex = Join-Path $here 'selftest-root\codex.exe'

        # Arguments per arm.
        $equal = @{}
        foreach ($Arm in $arms) {
            $a = @(Arm-Arguments 'D:\c\catalog.json')
            $values = @(for ($i = 0; $i -lt $a.Count; $i += 2) { if ($a[$i] -ceq '-c') { $a[$i + 1] } })
            $disabled = @(for ($i = 0; $i -lt $a.Count; $i += 2) { if ($a[$i] -ceq '--disable') { $a[$i + 1] } })
            $servers = @($values | ForEach-Object { if ($_ -match '^mcp_servers\.([^.]+)\.command=') { $Matches[1] } })
            $count = if ($Arm -eq 'G') { 1 } else { 8 }
            Check "$Arm arguments come in pairs" "$($a.Count % 2) $(@($a | Where-Object { $_ -ceq '--enable' }).Count)" '0 0'
            Check "$Arm disabled features" "$($disabled.Count) $('code_mode_host' -in $disabled) $('shell_tool' -in $disabled)" '12 False True'
            Check "$Arm servers" ($servers -join ' ') $(if ($Arm -eq 'G') { 'codemode' } else { 's1 s2 s3 s4 s5 s6 s7 s8' })
            foreach ($setting in "required=true", "default_tools_approval_mode='approve'", 'tool_timeout_sec=3720') {
                Check "$Arm servers with $setting" @($values | Where-Object { $_ -clike "mcp_servers.*.$setting" }).Count $count
            }
            Check "$Arm server arguments" (@($values | Where-Object { $_ -clike 'mcp_servers.*.args=*' } | ForEach-Object { $_ -replace '^[^=]+=' }) -join ' ') $(
                if ($Arm -eq 'G') { "['serve','--host','codex']" } else { @((0..6 | ForEach-Object { "['--shift','$_']" }) + "['--shift','7','--held-out']") -join ' ' })
            Check "$Arm omit_tools_from" (@($values | Where-Object { $_ -clike 'mcp_servers.*.omit_tools_from=*' }) -join ' ') $(if ($Arm -eq 'G') { "mcp_servers.codemode.omit_tools_from=['deferred']" })
            Check "$Arm code-mode host" @($values | Where-Object { $_ -ceq 'features.code_mode_host={enabled=true,disable_in_process_fallback=true}' }).Count $([int]($Arm -eq 'Native'))
            foreach ($value in "model_catalog_json='D:\c\catalog.json'", "approval_policy='never'", "web_search='disabled'", 'project_doc_max_bytes=0', 'check_for_update_on_startup=false') {
                Check "$Arm sets $value" ($value -cin $values) $true
            }
            $equal[$Arm] = @($disabled) + @($values | Where-Object { $_ -notmatch '^(mcp_servers\.|features\.)' }) -join ' '
        }
        Check 'the same other arguments in every arm' @($equal.Values | Sort-Object -Unique).Count 1
        Check 'catalog modes' (($arms | ForEach-Object { Tool-Mode $_ }) -join ' ') 'direct direct code_mode_only'

        # The catalog edit changes the four keys and nothing else.
        $base = '{"models":[{"slug":"a","tool_mode":"code_mode_only","apply_patch_tool_type":"freeform","experimental_supported_tools":["clock"],"multi_agent_version":"v2","base_instructions":"x \u00e9 functions.exec","n":{"m":null,"big":9007199254740993,"r":1.50}},{"slug":"b","apply_patch_tool_type":null,"experimental_supported_tools":[],"when":"2026-12-24T00:00:00Z"}],"extra":[]}'
        $four = 'tool_mode', 'apply_patch_tool_type', 'experimental_supported_tools', 'multi_agent_version'
        $without = { param($json) $node = [System.Text.Json.Nodes.JsonNode]::Parse($json); foreach ($entry in $node['models']) { foreach ($key in $four) { $null = $entry.Remove($key) } }; $node.ToJsonString() }
        $edited = Arm-Catalog $base 'direct'
        Check 'only the four keys change' (& $without $edited) (& $without $base)
        foreach ($entry in [System.Text.Json.Nodes.JsonNode]::Parse($edited)['models']) {
            Check 'the four keys' (($four | ForEach-Object { if ($null -eq $entry[$_]) { "$($entry.ContainsKey($_))" } else { $entry[$_].ToJsonString() } }) -join ' ') '"direct" True [] True'
        }

        # The offered set of each arm, accepted and refused.
        $render = { param([string[]]$functions, [string[]]$nested, [string[]]$namespaces, [switch]$search, [string[]]$gateway)
            $exec = ($nested | ForEach-Object { '### `' + $_ + '`' }) -join "`n"
            $tools = @(@{ type = 'namespace'; name = 'functions'; tools = @($functions | ForEach-Object { @{ type = 'function'; name = $_; description = $(if ($_ -eq 'exec') { $exec }) } }) })
            if ($search) { $tools += @{ type = 'tool_search' } }
            if ($gateway) { $tools += @{ type = 'namespace'; name = 'mcp__codemode'; tools = @($gateway | ForEach-Object { @{ type = 'function'; name = $_ } }) } }
            $list = "<tools>`nDeferred tool namespaces:`n$(($namespaces | ForEach-Object { "- $_" }) -join "`n")`n</tools>"
            ConvertTo-Json -Depth 8 @(@{ type = 'additional_tools'; role = 'developer'; tools = $tools }, @{ type = 'message'; role = 'developer'; content = @(@{ type = 'input_text'; text = $list }) })
        }
        $s = @(1..8 | ForEach-Object { "mcp__s$_" })
        $judge = { param($arm, $json) $script:Arm = $arm; @(Offered-Differences (Offered $json)).Count }
        Check 'O as S11' (& $judge 'O' (& $render $resourceTools @() $s -search)) 0
        Check 'G as S11' (& $judge 'G' (& $render $resourceTools @() @() -gateway 'run_code')) 0
        # Also an attempt: only one the Host refused is no deviation.
        Check 'G with tool_search is refused' "$(& $judge 'G' (& $render $resourceTools @() @() -search -gateway 'run_code')) $(Arm-Offers 'tool_search') $(Audit-Call @{ type = 'tool_search_call'; call_id = 's' } @{}) $(Audit-Call @{ type = 'function_call'; name = 'tool_search'; call_id = 's' } @{ s = 'unsupported call: tool_search' })" '1 False tool tool_search refused'
        Check 'G with a deferred codemode namespace' (& $judge 'G' (& $render $resourceTools @() 'mcp__codemode' -gateway 'run_code')) 1
        Check 'G with run_code deferred' (& $judge 'G' (& $render $resourceTools @() 'mcp__codemode')) 2
        Check 'G with another Gateway tool listed' (& $judge 'G' (& $render $resourceTools @() @() -gateway 'run_code', 'search_tools')) 1
        Check 'Native as S11' (& $judge 'Native' (& $render 'exec', 'wait' $resourceTools $s)) 0
        Check 'O with exec' (& $judge 'O' (& $render ($resourceTools + 'exec') @() $s -search)) 1
        Check 'O without tool search' (& $judge 'O' (& $render $resourceTools @() $s)) 1
        Check 'G with a synthetic server' (& $judge 'G' (& $render $resourceTools @() 'mcp__s1' -gateway 'run_code')) 1
        Check 'O with a server missing' (& $judge 'O' (& $render $resourceTools @() $s[0..6] -search)) 1
        Check 'Native with a nested shell' (& $judge 'Native' (& $render 'exec', 'wait' ($resourceTools + 'exec_command') $s)) 1
        $line = 'local-codemode gateway: search_tools finds the tools; run_code calls them.'
        $rest = $s[1..7]
        Check 'O with a description' (& $judge 'O' (& $render $resourceTools @() (@("mcp__s1: $line") + $rest) -search)) 0
        $described = (Offered (& $render $resourceTools @() "mcp__s1: $line" -search)).descriptions
        Check 'the description by hash and size only' "$($described.Count) $($described[0].namespace) $($described[0].bytes) $(@($described[0].Keys) -join ' ')" "1 mcp__s1 $($line.Length) namespace bytes sha256"
        Check 'no description, none recorded' (Offered (& $render $resourceTools @() 'mcp__s1' -search)).descriptions.Count 0
        foreach ($wrong in 'mcp__other', "mcp__other: $line", 'mcp__s12', "mcp__s12: $line", 'mcp__s1:', 'mcp__s1 : text') {
            Check "O with the entry '$wrong'" (& $judge 'O' (& $render $resourceTools @() (@($wrong) + $rest) -search) | ForEach-Object { $_ -gt 0 }) $true
        }
        Check 'a line that is no entry' (& $judge 'O' (& $render $resourceTools @() ($s[0..6] + "mcp__s8`n3 namespaces omitted") -search) | ForEach-Object { $_ -gt 0 }) $true
        Check 'an omission line alone' (& $judge 'O' (& $render $resourceTools @() ($s[0..6] + "mcp__s8: $line`n3 namespaces omitted") -search)) 1
        Check 'the instructions by hash and size only' (@((Offered (& $render 'wait' @() 's')).instructions[0].Keys) -join ' ') 'type role bytes sha256'
        Check 'what a home may not hold' (@(Forbidden-Names 'auth.json', 'sessions', 'config.toml', 'AGENTS.md', 'rules', 'hooks') -join ' ') 'config.toml AGENTS.md rules hooks'

        Check 'another model list than the earlier batch' "$(List-Changed @{ source = 'account'; baseHash = 'a' } 'b') $(List-Changed @{ source = 'account'; baseHash = 'a' } 'a') $(List-Changed @{ source = 'bundled'; baseHash = 'a' } 'b') $(List-Changed $null 'b')" 'True False False False'
        $one = Result-Marker $taskFile 1
        Check 'a result marker per order and position' "$($one -ceq (Result-Marker $taskFile 1)) $($one -ceq (Result-Marker $taskFile 2)) $($one -ceq (Result-Marker (Join-Path $here 'run.ps1') 1))" 'True False False'

        # Fixture runs, and variants of them made here.
        $fx = Join-Path $here 'fixtures'
        $temp = Join-Path ([System.IO.Path]::GetTempPath()) "codex-selftest-$PID"
        $read = { param($run) Row-Of (Join-Path $fx $run) }
        # A copy of a fixture run with its records replaced or extended.
        $variant = { param($run, [scriptblock]$events, [scriptblock]$rollout, [string]$asArm)
            $dir = Join-Path $temp ([guid]::NewGuid()); New-Item -ItemType Directory -Force $dir | Out-Null
            Copy-Item (Join-Path $fx "$run\*") $dir
            if ($asArm) { $meta = Load (Join-Path $dir 'run.json'); $meta.arm = $asArm; Save $meta (Join-Path $dir 'run.json') }
            foreach ($pair in @(@('events.jsonl', $events), @('rollout.jsonl', $rollout))) {
                if ($pair[1]) { $file = Join-Path $dir $pair[0]; $lines = @(& $pair[1] @(Get-Content $file)); Set-Content -Encoding utf8NoBOM $file $lines }
            }
            Row-Of $dir
        }
        $event = { param($value) @{ t = '2026-01-01T00:00:05.500Z'; line = (ConvertTo-Json -Depth 8 -Compress $value) } | ConvertTo-Json -Compress }
        $item = { param($value) & $event @{ type = 'item.completed'; item = $value } }
        $record = { param($type, $payload) ConvertTo-Json -Depth 8 -Compress @{ timestamp = '2026-01-01T00:00:05Z'; type = $type; payload = $payload } }
        $attempt = { param($output)
            & $record 'response_item' @{ type = 'custom_tool_call'; name = 'exec'; call_id = 'x'; input = '1' }
            & $record 'response_item' @{ type = 'custom_tool_call_output'; call_id = 'x'; output = $output } }
        try {
            $o = & $read 'codex-batch-o-t3'
            Check 'the position of run.json in the row' $o.position 3
            Check 'O T3' "$($o.success) $($o.status) $($o.tokens.total) $($o.tokens.cachedInput) $($o.requests) $($o.toolCalls.tool_search) $($o.wallSeconds) $($o.toolLatencyMs.Count)" 'True ok 1000 300 3 1 6 4'
            $native = & $read 'codex-batch-native-t3'
            Check 'Native T3' "$($native.success) $($native.toolCalls.exec) $($native.toolCalls.wait) $($native.toolCalls.mcp__s1__dataset) $($native.deviations.Count)" 'True 1 1 4 0'
            $g = $native.resources.groups
            Check 'the code-mode host is its own group' "$($g.codehost.peakCommit) $($g.codehost.taskCpuMs) $($g.host.peakCommit) $($native.resources.tree.shortLivedTaskCpuMs)" '300 40 1000 40'
            $execItem = { param($lines) $lines; & $item @{ id = 'r'; type = 'tool_call'; tool = 'exec' } }
            $refused = & $variant 'codex-batch-o-t3' $execItem { param($lines) $lines; & $attempt 'unsupported custom tool call: exec' }
            Check 'a refused exec in O is counted and the run goes on' "$($refused.success) $($refused.refusedAttempts.exec) $($refused.toolCalls.exec) $($refused.deviations.Count)" 'True 1 1 0'
            $waited = & $variant 'codex-batch-o-t3' { param($lines) $lines; & $item @{ id = 'r'; type = 'tool_call'; tool = 'wait' } } { param($lines) $lines
                & $record 'response_item' @{ type = 'function_call'; name = 'wait'; call_id = 'y'; arguments = '{}' }
                & $record 'response_item' @{ type = 'function_call_output'; call_id = 'y'; output = 'unsupported call: wait' } }
            Check 'a refused wait in O' "$($waited.success) $($waited.refusedAttempts.wait)" 'True 1'
            $carried = & $variant 'codex-batch-o-t3' $execItem { param($lines) $lines; & $attempt 'Script completed' }
            Check 'an exec carried out in O' "$($carried.success) $($carried.deviations -contains 'tool exec')" 'False True'
            $unseen = & $variant 'codex-batch-o-t3' $execItem
            Check 'an exec item without a refusal' "$($unseen.deviations -contains 'tool exec without a recorded refusal')" 'True'
            $shell = & $variant 'codex-batch-o-t3' { param($lines) $lines; & $item @{ id = 'c'; type = 'command_execution'; command = 'dir' } }
            Check 'a shell item' "$($shell.success) $($shell.deviations -contains 'item type command_execution')" 'False True'
            $other = & $variant 'codex-batch-o-t3' $null { param($lines) $lines; & $record 'response_item' @{ type = 'function_call'; name = 'shell_command'; call_id = 'h'; arguments = '{}' } }
            Check 'a call only the rollout holds' "$($other.deviations -contains 'tool shell_command')" 'True'
            $direct = & $variant 'codex-batch-native-t3' $null { param($lines) $lines; & $record 'response_item' @{ type = 'function_call'; namespace = 'mcp__s1'; name = 'dataset'; call_id = 'd'; arguments = '{}' } }
            Check 'a direct MCP call in Native' "$($direct.deviations -contains 'tool mcp__s1dataset')" 'True'
            $rejected = & $variant 'codex-batch-o-t3' { param($lines) $lines; & $item @{ id = 'b'; type = 'tool_call'; tool = 'mcp__s1dataset' } }
            Check 'a rejected call of an arm tool is no deviation' "$($rejected.success) $($rejected.deviations.Count)" 'True 0'
            # A function call by name, with the Host's output for it or none.
            $tried = { param($run, $namespace, $name, $output)
                & $variant $run { param($lines) $lines; & $item @{ id = 't'; type = 'tool_call'; tool = "$namespace$name" } } { param($lines) $lines
                    & $record 'response_item' @{ type = 'function_call'; namespace = $namespace; name = $name; call_id = 't'; arguments = '{}' }
                    if ($output) { & $record 'response_item' @{ type = 'function_call_output'; call_id = 't'; output = $output } } } }
            foreach ($case in @(@('codex-batch-o-t3', $null, 'exec_command'), @('codex-batch-o-t3', 'collaboration__', 'spawn_agent'),
                    @('codex-batch-o-t3', 'mcp__s1', 'nothing'), @('codex-batch-native-t3', 'mcp__s1', 'nothing'), @('codex-batch-native-t3', $null, 'exec_command'))) {
                $run, $namespace, $name = $case
                $r = & $tried $run $namespace $name "unsupported call: $namespace$name"
                Check "a refused $namespace$name in $run is counted by name" "$($r.success) $($r.refusedAttempts["$namespace$name"]) $($r.deviations.Count)" 'True 1 0'
            }
            foreach ($output in $null, 'done', 'unsupported call: exec_command and more', 'unsupported call: other') {
                $r = & $tried 'codex-batch-o-t3' $null 'exec_command' $output
                Check "exec_command with the output '$output'" "$($r.success) $($r.deviations -contains 'tool exec_command') $($r.refusedAttempts.Count)" 'False True 0'
            }
            $resource = & $variant 'codex-batch-o-t3' { param($lines) $lines; & $item @{ id = 'l'; type = 'mcp_tool_call'; server = 'codex'; tool = 'list_mcp_resources'; status = 'completed' } } {
                param($lines) $lines; & $record 'response_item' @{ type = 'function_call'; name = 'list_mcp_resources'; call_id = 'l'; arguments = '{}' } }
            Check 'a resource tool is counted and allowed' "$($resource.success) $($resource.toolCalls.list_mcp_resources)" 'True 1'
            $warned = & $variant 'codex-batch-o-t3' { param($lines) $lines; & $item @{ id = 'w'; type = 'error'; severity = 'warning'; message = 'deprecated' } }
            Check 'a warning is no call' "$($warned.success) $($warned.warnings)" 'True 1'
            $rerouted = & $variant 'codex-batch-o-t3' { param($lines) $lines; & $item @{ id = 'm'; type = 'error'; message = 'model rerouted: gpt-6.1-sol -> other (X)' } }
            Check 'a reroute' "$($rerouted.status) $($rerouted.success)" 'invalid False'
            # The rollout's count starts again after a compaction; turn.completed keeps what came before.
            $compacted = & $variant 'codex-batch-o-t3' $null { param($lines) $lines; '{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":200}}}}' }
            Check 'a compaction' "$($compacted.status) $($compacted.requests)" 'invalid 4'
            $limited = & $variant 'codex-batch-o-t3' { param($lines) @($lines | Where-Object { $_ -notmatch 'turn\.completed' }); & $event @{ type = 'turn.failed'; error = @{ message = 'rate limit' } } }
            Check 'a rate limit' "$($limited.status) $($limited.success) $($limited.tokens.total)" 'NOT_RUN False 1000'
            $lower = & $variant 'codex-batch-o-t3' $null { param($lines) $lines -replace '"effort":"high"', '"effort":"low"' }
            Check 'another effort' $lower.status 'invalid'
            $short = & $variant 'codex-batch-o-t3' { param($lines) $lines -replace 'input_tokens\\":900', 'input_tokens\":901' }
            Check 'usage that disagrees' $short.status 'invalid'
            # The O fixture's tool_search is not G's.
            $gEvents = { param($lines) @($lines | Where-Object { $_ -notmatch 'mcp_tool_call|tool_search' })
                & $item @{ id = 'g'; type = 'mcp_tool_call'; server = 'codemode'; tool = 'run_code'; status = 'completed' } }
            $gRollout = { param($lines) @($lines | Where-Object { $_ -notmatch 'function_call|tool_search' })
                & $record 'response_item' @{ type = 'function_call'; namespace = 'mcp__codemode'; name = 'run_code'; call_id = 'g'; arguments = '{}' } }
            $gRun = & $variant 'codex-batch-o-t3' $gEvents $gRollout 'G'
            Check 'G T3 through run_code' "$($gRun.success) $($gRun.deviations.Count)" 'True 0'
            # A result of code can hold an empty key: its event still completes the call.
            $keyed = & $variant 'codex-batch-o-t3' { param($lines) @($lines | Where-Object { $_ -notmatch 'mcp_tool_call|tool_search' })
                & $item @{ id = 'g'; type = 'mcp_tool_call'; server = 'codemode'; tool = 'run_code'; status = 'completed'; result = @{ structured_content = @{ '' = 1 } } } } $gRollout 'G'
            Check 'an empty key in a code result' "$($keyed.success) $($keyed.toolCalls.'mcp__codemode__run_code')" 'True 1'
            $asO = & $variant 'codex-batch-o-t3' $gEvents $gRollout
            Check 'run_code outside G' "$($asO.deviations -contains 'tool mcp__codemode__run_code')" 'True'
            Check 'a synthetic server in G' "$((& $variant 'codex-batch-o-t3' $null $null 'G').deviations -contains 'tool mcp__s1__dataset')" 'True'

            # parse.ps1's summary over rows of this shape: 15 blocks of each arm and claim task, which is look 1.
            $rows = Join-Path $temp 'rows'
            $make = { param($template, $arm, $task, $total, $block, $position)
                $row = $template | ConvertTo-Json -Depth 8 | ConvertFrom-Json
                $row.arm = $arm; $row.task = $task; $row.stage = 'main'; $row.position = $position; $row.tokens.total = $total + $(if ($block % 2) { 10 } else { -10 })
                $dir = Join-Path $rows "$arm-$task-$block"; New-Item -ItemType Directory -Force $dir | Out-Null
                Save $row (Join-Path $dir 'row.json') }
            $position = 0
            $entries = @(foreach ($block in 1..15) { foreach ($task in $spec.main.tasks) { foreach ($cell in @(@($o, 'O', 1000), @($native, 'Native', 600), @($o, 'G', 600))) {
                            $position++; & $make $cell[0] $cell[1] $task $cell[2] $block $position; @{ position = $position; block = $block } } } })
            Save @{ stage = 'main'; rows = $entries } (Join-Path $temp 'order.json')
            $summary = & (Join-Path $here 'parse.ps1') -Summary $rows -Order (Join-Path $temp 'order.json') | ConvertFrom-Json -Depth 20
            Check 'verdicts against O and Native' "$($summary.result) ($($summary.resultOldRule) by the rule before the pilot): $(($summary.looks[0].comparisons | ForEach-Object { "$($_.against) $($_.tokens[0].verdict)/$($_.tokens[0].verdictOldRule)/$($_.success.verdict)" }) -join ', ')" 'undecided (undecided by the rule before the pilot): O below/below/supported, Native below/undecided/supported'
        } finally {
            if (Test-Path $temp) { Remove-Item -Recurse -Force $temp }
        }
        'self-test passed'
    }
}
