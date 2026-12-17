<#
.SYNOPSIS
  Print or verify bounded agent context for one repository area.
.DESCRIPTION
  Reads docs/agent-context.json and emits paths and verification commands only.
  This keeps task routing cheap; it never embeds the referenced documents.
.RELATED
  AGENTS.md, BACKLOG.md, docs/agent-context.json, ARCHITECTURE.md
.AGENT NOTES
  Use -All to inspect keys, -Json for compact machine output, and -Verify <area> to run
  committed verification commands.
#>
param(
  [string]$Area,
  [switch]$All,
  [switch]$Json,
  [string]$Verify
)

$ErrorActionPreference = "Stop"
$Repo = Split-Path $PSScriptRoot -Parent
$IndexPath = Join-Path $Repo "docs\agent-context.json"
$index = Get-Content -LiteralPath $IndexPath -Raw -Encoding UTF8 | ConvertFrom-Json

function Get-SortedStrings([object[]]$Values) {
  $items = New-Object System.Collections.Generic.List[string]
  foreach ($value in @($Values)) {
    if ($null -ne $value) { $items.Add([string]$value) }
  }
  $items.Sort([StringComparer]::Ordinal)
  return @($items)
}

function Get-AreaNames {
  return @(Get-SortedStrings $index.areas.psobject.Properties.Name)
}

function Get-AreaEntry([string]$Name) {
  $entry = $index.areas.$Name
  if (-not $entry) {
    throw "Unknown area '$Name'. Available: $((Get-AreaNames) -join ', ')"
  }
  return $entry
}

function Convert-AreaEntry([string]$Name, [object]$Entry) {
  return [ordered]@{
    area = $Name
    entryPoints = @(Get-SortedStrings $Entry.entryPoints)
    canonicalDocs = @(Get-SortedStrings $Entry.canonicalDocs)
    nearestTests = @(Get-SortedStrings $Entry.tests)
    generated = @(Get-SortedStrings $Entry.generated)
    verify = @(Get-SortedStrings $Entry.verify)
  }
}

if ($Verify -and ($Area -or $All)) {
  throw "Use -Verify <area> by itself."
}

if ($All) {
  $names = @(Get-AreaNames)
  if ($Json) {
    ConvertTo-Json -InputObject $names -Compress
  } else {
    $names
  }
  exit 0
}

if ($Verify) {
  $entry = Get-AreaEntry $Verify
  $commands = @(Get-SortedStrings $entry.verify)
  if ($commands.Count -eq 0) {
    throw "Area '$Verify' has no verification commands."
  }

  Push-Location $Repo
  try {
    foreach ($command in $commands) {
      Write-Host "==> [$Verify] $command" -ForegroundColor Cyan
      & powershell -NoProfile -Command $command
      if ($LASTEXITCODE -ne 0) {
        throw "Verification failed for '$Verify' with exit code $LASTEXITCODE`: $command"
      }
    }
  } finally {
    Pop-Location
  }
  Write-Host "Verification OK: $Verify" -ForegroundColor Green
  exit 0
}

if (-not $Area) {
  throw "Pass -Area <name>, -Verify <name>, or -All. Available: $((Get-AreaNames) -join ', ')"
}

$entry = Get-AreaEntry $Area
$output = Convert-AreaEntry $Area $entry
if ($Json) {
  ConvertTo-Json -InputObject $output -Depth 4 -Compress
} else {
  ConvertTo-Json -InputObject $output -Depth 4
}
