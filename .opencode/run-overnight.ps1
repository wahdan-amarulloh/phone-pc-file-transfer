param(
  [string]$Prompt = "Run the orchestrator loop: work every ready-for-agent ticket to done. Do not ask me questions. When nothing is left, print a summary and list every ready-for-human issue.",
  [int]$MaxRuns = 100,
  [int]$Hours = 10,
  [int]$StallLimit = 3
)

$ErrorActionPreference = "Continue"
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $repoRoot

try {
  Add-Type -Name Sleep -Namespace Win32 -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint esFlags);' -ErrorAction SilentlyContinue
  [Win32.Sleep]::SetThreadExecutionState(0x80000002)
} catch {}

$logDir = Join-Path $repoRoot ".scratch\overnight"
New-Item -ItemType Directory -Force -Path $logDir | Out-Null

function Get-OpenIssues([string]$Label) {
  $json = (gh issue list --state open --label $Label --json number,title,assignees 2>$null | Out-String).Trim()
  if (-not $json -or $json -eq "[]") { return }
  $json | ConvertFrom-Json
}

function Get-FrontierSnapshot {
  $issues = @(Get-OpenIssues "ready-for-agent")
  $numbers = @($issues | Where-Object { -not $_.assignees -or $_.assignees.Count -eq 0 } | ForEach-Object { $_.number })
  return (($numbers | Sort-Object) -join ",")
}

$stopAt = (Get-Date).AddHours($Hours)
$first = $true
$runs = 0
$stalls = 0

while ((Get-Date) -lt $stopAt -and $runs -lt $MaxRuns) {
  $snap = Get-FrontierSnapshot
  if (-not $snap) {
    Write-Host "[$(Get-Date -Format 'HH:mm:ss')] no unassigned ready-for-agent tickets. Done."
    break
  }

  $runs++
  $log = Join-Path $logDir ("run-" + (Get-Date -Format "yyyyMMdd-HHmmss") + ".log")
  Write-Host "[$(Get-Date -Format 'HH:mm:ss')] run #$runs frontier=[$snap] -> $log"

  if ($first) {
    & opencode run --agent orchestrator --auto --model omniroute/pecut $Prompt 2>&1 | Tee-Object -FilePath $log
  } else {
    & opencode run --agent orchestrator --auto --model omniroute/pecut --continue $Prompt 2>&1 | Tee-Object -FilePath $log
  }
  $code = $LASTEXITCODE
  $first = $false

  $snap2 = Get-FrontierSnapshot
  Write-Host "[$(Get-Date -Format 'HH:mm:ss')] exit=$code frontier=[$snap2]"

  if (-not $snap2) {
    Write-Host "[$(Get-Date -Format 'HH:mm:ss')] all tickets resolved. Done."
    break
  }

  if ($snap2 -eq $snap) {
    $stalls++
    Write-Host "[$(Get-Date -Format 'HH:mm:ss')] no progress ($stalls/$StallLimit)"
    if ($stalls -ge $StallLimit) {
      Write-Host "[$(Get-Date -Format 'HH:mm:ss')] stalled $StallLimit runs. Stopping."
      break
    }
    $Prompt = "Continue the orchestrator loop. The frontier is unchanged: tickets [$snap2] are still open and unassigned. Pick one, claim it, and work it to done. Do not ask me questions."
  } else {
    $stalls = 0
    $Prompt = "Continue the orchestrator loop from where you stopped. Work every ready-for-agent ticket to done. Do not ask me questions. When nothing is left, print a summary and list every ready-for-human issue."
  }

  Start-Sleep -Seconds 30
}

$final = Get-FrontierSnapshot
Write-Host ""
Write-Host "=== Overnight summary ==="
Write-Host "Runs:      $runs"
Write-Host "Remaining: $(if ($final) { "[$final]" } else { 'none' })"

if ($final) {
  Write-Host "Still open (ready-for-agent, unassigned):"
  $open = Get-OpenIssues "ready-for-agent"
  foreach ($i in $open) {
    if (-not $i.assignees -or $i.assignees.Count -eq 0) { Write-Host ("  - #" + $i.number + " " + $i.title) }
  }
}

Write-Host "ready-for-human:"
$human = Get-OpenIssues "ready-for-human"
foreach ($i in $human) { Write-Host ("  - #" + $i.number + " " + $i.title) }

Write-Host "Logs in $logDir"

try { [Win32.Sleep]::SetThreadExecutionState(0x80000000) } catch {}
