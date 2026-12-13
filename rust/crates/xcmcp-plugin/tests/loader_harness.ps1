param(
    [string]$WorkspaceRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
)

$ErrorActionPreference = 'Stop'
$manifestRoot = Join-Path $WorkspaceRoot 'rust'
$targetDirectory = Join-Path $env:TEMP ("xcmcp-loader-harness-" + $PID)
$dllPath = Join-Path $targetDirectory 'release\plug_xcmcp.dll'
$oldRustFlags = $env:RUSTFLAGS
$oldLocation = Get-Location

try {
    $loaderCfg = '--cfg xcmcp_loader_harness'
    $rustFlagParts = @()
    if ($oldRustFlags) {
        $rustFlagParts += $oldRustFlags
    }
    $rustFlagParts += $loaderCfg
    $env:RUSTFLAGS = $rustFlagParts -join ' '
    Set-Location $manifestRoot
    cargo build --package xcmcp-plugin --release --offline --target-dir $targetDirectory
    if ($LASTEXITCODE -ne 0) {
        throw "Loader-harness DLL build failed with exit code $LASTEXITCODE."
    }

    if (-not (Test-Path -LiteralPath $dllPath)) {
        throw "Loader-harness DLL was not produced at $dllPath."
    }

    Add-Type -Path (Join-Path $PSScriptRoot 'loader_harness.cs')
    [XcmcpLoaderHarness]::Run($dllPath)
}
finally {
    Set-Location $oldLocation
    $env:RUSTFLAGS = $oldRustFlags
}
