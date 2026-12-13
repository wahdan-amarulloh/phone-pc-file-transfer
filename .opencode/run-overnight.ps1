param(
  [string]$Prompt = "Run the orchestrator loop: work every ready-for-agent ticket to done. Do not ask me questions. When nothing is left, print a summary and list every ready-for-human issue.",
  [int]$MaxRuns = 100,
  [int]$Hours = 10,
  [int]$StallLimit = 3
)

$ErrorActionPreference = "Continue"
try {
  [Console]::OutputEncoding = [Text.Encoding]::UTF8
  $OutputEncoding = [Text.Encoding]::UTF8
} catch {}

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $repoRoot

try {
  Add-Type -Name Sleep -Namespace Win32 -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint esFlags);' -ErrorAction SilentlyContinue
  [Win32.Sleep]::SetThreadExecutionState(0x80000002)
} catch {}

$logDir = Join-Path $repoRoot ".scratch\overnight"
New-Item -ItemType Directory -Force -Path $logDir | Out-Null

$sessionStamp = Get-Date -Format "yyyyMMdd-HHmmss"
$runnerLog = Join-Path $logDir "runner-$sessionStamp.log"

function Write-RunnerLog([string]$Message) {
  $line = "[$(Get-Date -Format 'HH:mm:ss')] $Message"
  Write-Host $line
  Add-Content -LiteralPath $runnerLog -Value $line -Encoding UTF8
}

function Get-OpenIssues([string]$Label) {
  $json = (gh issue list --state open --label $Label --limit 200 --json number,title,assignees,blockedBy 2>$null | Out-String).Trim()
  if (-not $json -or $json -eq "[]") { return @() }
  $parsed = ConvertFrom-Json -InputObject $json
  return @($parsed)
}

function Test-OpenBlocker($Issue) {
  if (-not $Issue.blockedBy -or -not $Issue.blockedBy.nodes) { return $false }
  return (@($Issue.blockedBy.nodes | Where-Object { $_.state -eq "OPEN" }).Count -gt 0)
}

function Get-FrontierSnapshot {
  $issues = @(Get-OpenIssues "ready-for-agent")
  $active = @($issues | Where-Object {
    $assignedToMe = $me -and (@($_.assignees | Where-Object { $_.login -eq $me }).Count -gt 0)
    $unassigned = (@($_.assignees).Count -eq 0)
    if ($assignedToMe) { return $true }
    if ($unassigned -and -not (Test-OpenBlocker $_)) { return $true }
    return $false
  })
  return ((@($active | ForEach-Object { $_.number }) | Sort-Object) -join ",")
}

function Invoke-Orchestrator([string]$RunPrompt, [bool]$UseContinue, [string]$LogPath) {
  $opencodeArgs = @("run", "--agent", "orchestrator", "--auto", "--model", "pecut/glm-5.3-flash")
  if ($UseContinue) { $opencodeArgs += "--continue" }
  $opencodeArgs += $RunPrompt
  $ansi = [regex]'\x1b\[[0-?]*[ -/]*[@-~]'
  $lines = @(& opencode @opencodeArgs 2>&1 | ForEach-Object {
    $clean = $ansi.Replace([string]$_, '')
    Write-Host $clean
    $clean
  })
  $code = $LASTEXITCODE
  if ($lines.Count -eq 0) { Set-Content -LiteralPath $LogPath -Value '' -Encoding UTF8 }
  else { $lines | Set-Content -LiteralPath $LogPath -Encoding UTF8 }
  return $code
}

$me = (gh api user --jq .login 2>$null | Out-String).Trim()
if (-not $me) { Write-RunnerLog "warning: could not resolve gh user; assigned tickets will not be treated as in-progress" }

$stopAt = (Get-Date).AddHours($Hours)
$first = $true
$runs = 0
$stalls = 0
$backoffs = @(60, 120, 240)

Write-RunnerLog "overnight runner starting. log: $runnerLog"

while ((Get-Date) -lt $stopAt -and $runs -lt $MaxRuns) {
  $snap = Get-FrontierSnapshot
  if (-not $snap) {
    Write-RunnerLog "no ready or in-progress tickets. Done."
    break
  }

  $headBefore = (& git rev-parse HEAD 2>$null | Out-String).Trim()
  $runs++
  $attempt = 0
  $maxAttempts = 1 + $backoffs.Count
  $code = 0

  while ($true) {
    $attempt++
    $useContinue = -not $first
    $log = Join-Path $logDir ("run-" + (Get-Date -Format "yyyyMMdd-HHmmss") + ".log")
    $mode = if ($useContinue) { "continue" } else { "fresh" }
    Write-RunnerLog "run #$runs attempt $attempt/$maxAttempts frontier=[$snap] ($mode) -> $(Split-Path -Leaf $log)"

    $code = Invoke-Orchestrator $Prompt $useContinue $log
    $first = $false

    if ($code -eq 0) { break }

    $requestId = ""
    $hit = Get-Content -LiteralPath $log -Encoding UTF8 -ErrorAction SilentlyContinue |
      Select-String -Pattern 'Request ID:\s*\S+' | Select-Object -First 1
    if ($hit) { $requestId = " " + $hit.Matches[0].Value }
    Write-RunnerLog "attempt $attempt failed exit=$code$requestId"

    if ($attempt -ge $maxAttempts) { break }
    $wait = $backoffs[$attempt - 1]
    Write-RunnerLog "retrying in ${wait}s after exit=$code"
    Start-Sleep -Seconds $wait
  }

  $headAfter = (& git rev-parse HEAD 2>$null | Out-String).Trim()
  $snap2 = Get-FrontierSnapshot
  $shortHead = $headAfter
  if ($shortHead.Length -gt 7) { $shortHead = $shortHead.Substring(0, 7) }
  Write-RunnerLog "exit=$code frontier=[$snap2] head=$shortHead"

  if (-not $snap2) {
    Write-RunnerLog "all tickets resolved. Done."
    break
  }

  $progressed = ($snap2 -ne $snap) -or ($headAfter -ne $headBefore)
  if (-not $progressed) {
    $stalls++
    Write-RunnerLog "no progress ($stalls/$StallLimit)"
    if ($stalls -ge $StallLimit) {
      Write-RunnerLog "stalled $StallLimit runs. Stopping."
      break
    }
    $Prompt = "Continue the orchestrator loop. The frontier is unchanged: tickets [$snap2] are still open. Pick one, claim it, and work it to done. Do not ask me questions."
  } else {
    $stalls = 0
    $Prompt = "Continue the orchestrator loop from where you stopped. Work every ready-for-agent ticket to done. Do not ask me questions. When nothing is left, print a summary and list every ready-for-human issue."
  }

  Start-Sleep -Seconds 30
}

$final = Get-FrontierSnapshot
Write-RunnerLog "=== Overnight summary ==="
Write-RunnerLog "Runs:      $runs"
Write-RunnerLog "Remaining: $(if ($final) { "[$final]" } else { 'none' })"

if ($final) {
  Write-RunnerLog "Open ready-for-agent issues:"
  $open = @(Get-OpenIssues "ready-for-agent")
  foreach ($i in $open) {
    $tag = if (@($i.assignees).Count -gt 0) { "(in progress)" } elseif (Test-OpenBlocker $i) { "(blocked)" } else { "(ready)" }
    Write-RunnerLog ("  - #" + $i.number + " " + $i.title + " " + $tag)
  }
}

Write-RunnerLog "ready-for-human:"
$human = @(Get-OpenIssues "ready-for-human")
foreach ($i in $human) { Write-RunnerLog ("  - #" + $i.number + " " + $i.title) }

Write-RunnerLog "logs in $logDir"

try { [Win32.Sleep]::SetThreadExecutionState(0x80000000) } catch {}
