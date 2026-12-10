[CmdletBinding()]
param(
    [string]$Repository = $env:GITHUB_REPOSITORY,
    [string]$ReleaseTag = 'latest',
    [string]$HomePath,
    [string]$TranscriptPath
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$scratch = Join-Path $root '.scratch'
$runId = [guid]::NewGuid().ToString('N')
if (-not $HomePath) { $HomePath = Join-Path $scratch "e2e-home-$runId" }
if (-not $TranscriptPath) { $TranscriptPath = Join-Path $scratch "e2e-$runId.txt" }
if ($Repository -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') {
    throw 'Set GITHUB_REPOSITORY or pass -Repository owner/repo.'
}
if ($ReleaseTag -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$') { throw 'Invalid release tag.' }
if ($env:E2E_PROVIDER -notmatch '^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$' -or -not $env:E2E_KEY) {
    throw 'E2E_PROVIDER and E2E_KEY must be set.'
}
$null = New-Item -ItemType Directory -Path $scratch -Force
if (Test-Path -LiteralPath $HomePath) { throw 'HomePath must be a fresh, nonexistent directory.' }
$null = New-Item -ItemType Directory -Path $HomePath -Force
$HomePath = (Resolve-Path -LiteralPath $HomePath).Path
$null = New-Item -ItemType Directory -Path (Split-Path -Parent $TranscriptPath) -Force
$oldHome = $env:TEFF_HOME
$oldPath = $env:PATH
$oldInstallDir = $env:CARGO_DIST_FORCE_INSTALL_DIR
$env:TEFF_HOME = $HomePath
$binDir = Join-Path $HomePath 'bin'
$onWindows = $env:OS -eq 'Windows_NT'
$binaryName = if ($onWindows) { 'teff.exe' } else { 'teff' }
$binary = Join-Path $binDir $binaryName
$env:PATH = $binDir + [IO.Path]::PathSeparator + $env:PATH
$env:CARGO_DIST_FORCE_INSTALL_DIR = $binDir
$projectPushed = $false

function Invoke-Teff {
    param([string[]]$TeffArguments)
    Write-Host ('> teff ' + ($TeffArguments -join ' '))
    $savedPreference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = @('' | & $binary @TeffArguments 2>&1)
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $savedPreference
    }
    $output | ForEach-Object { Write-Host $_ }
    if ($code -ne 0) { throw "teff exited $code" }
    return ($output -join "`n")
}

Start-Transcript -Path $TranscriptPath | Out-Null
try {
    $asset = if ($onWindows) { 'teff-installer.ps1' } else { 'teff-installer.sh' }
    $download = if ($ReleaseTag -eq 'latest') { 'latest/download' } else { "download/$ReleaseTag" }
    $installer = Join-Path $scratch "$runId-$asset"
    Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/$Repository/releases/$download/$asset" -OutFile $installer
    if (-not (Select-String -LiteralPath $installer -SimpleMatch 'CARGO_DIST_FORCE_INSTALL_DIR' -Quiet)) {
        throw 'Installer does not support installing into the isolated home.'
    }
    if ($onWindows) {
        & powershell -NoProfile -ExecutionPolicy Bypass -File $installer
    } else {
        & sh $installer
    }
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $binary)) { throw 'Release installation failed.' }
    $taskJson = & python -c "import json,pathlib,sys,tomllib; tasks=[tomllib.loads(p.read_text(encoding='utf-8')) for p in pathlib.Path(sys.argv[1]).glob('*.toml')]; task=next(t for t in tasks if t['project']=='hello'); print(json.dumps(task))" (Join-Path $root 'benchmarks/live/tasks')
    if ($LASTEXITCODE -ne 0) { throw 'Could not read the hello task (Python 3.11+ is required).' }
    $task = $taskJson | ConvertFrom-Json
    if (-not $task.prompt -or -not $task.check) { throw 'The hello task must define prompt and check.' }
    $project = Join-Path ([IO.Path]::GetTempPath()) "teff-e2e-project-$runId"
    Copy-Item -LiteralPath (Join-Path $root 'benchmarks/live/projects/hello') -Destination $project -Recurse
    Push-Location $project
    $projectPushed = $true
    $setupArgs = @('setup')
    Invoke-Teff $setupArgs | Out-Null
    Invoke-Teff @('config', "providers.$($env:E2E_PROVIDER).key_env", 'E2E_KEY') | Out-Null
    Invoke-Teff @('provider', 'add', $env:E2E_PROVIDER) | Out-Null
    $setupOutput = Invoke-Teff $setupArgs
    $model = $env:E2E_MODEL
    if (-not $model -and $setupOutput -match 'teff config workflow\.roles\.default ([^\s`]+)') {
        $model = $Matches[1]
    }
    if (-not $model) { throw 'No default model was offered; set E2E_MODEL to provider/model.' }
    Invoke-Teff @('config', 'workflow.roles.default', $model) | Out-Null
    Invoke-Teff @('doctor') | Out-Null
    Invoke-Teff @('run', $task.prompt) | Out-Null
    Write-Host ('> check: ' + $task.check)
    if ($onWindows) {
        & powershell -NoProfile -Command $task.check
    } else {
        & sh -c $task.check
    }
    if ($LASTEXITCODE -ne 0) { throw 'The hello task check failed.' }
} finally {
    if ($projectPushed) { Pop-Location }
    Stop-Transcript | Out-Null
    $env:TEFF_HOME = $oldHome
    $env:PATH = $oldPath
    $env:CARGO_DIST_FORCE_INSTALL_DIR = $oldInstallDir
}
