param(
    [string]$Dll = '',
    [Parameter(Mandatory)][string]$FunctionalReport,
    [string]$BuildReport = '',
    [ValidateSet('Cpp', 'Rust')]
    [string]$Backend = $(if ($env:XC_MCP_BACKEND) { $env:XC_MCP_BACKEND } else { 'Cpp' })
)
$ErrorActionPreference = 'Stop'
if ($Backend -notin 'Cpp', 'Rust') { throw 'XC_MCP_BACKEND must be cpp or rust.' }
$Backend = if ($Backend -eq 'Rust') { 'Rust' } else { 'Cpp' }
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Dll) {
    $outputName = if ($Backend -eq 'Rust') { 'rust-dll' } else { 'native-dll' }
    $Dll = Join-Path $repo "out\$outputName\plug_xcmcp.dll"
}
$Dll = (Resolve-Path -LiteralPath $Dll).Path
$FunctionalReport = (Resolve-Path -LiteralPath $FunctionalReport).Path
$hash = (Get-FileHash -LiteralPath $Dll -Algorithm SHA256).Hash.ToLowerInvariant()
$report = Get-Content -LiteralPath $FunctionalReport -Raw | ConvertFrom-Json
$missingTools = @($report.missing_tools)
$passedTools = @($report.passed_tools | Sort-Object -Unique)
$evidence = Split-Path -Parent $FunctionalReport
$catalogPath = Join-Path $evidence 'catalog.json'
$callsPath = Join-Path $evidence 'calls'
if ($report.status -ne 'passed' -or
    $report.sha256 -ne $hash -or
    $report.tools_discovered -ne 92 -or
    $report.tools_passed -ne 92 -or
    $missingTools.Count -ne 0 -or
    ($report.errors -and $report.errors -ne 0) -or
    ($report.failures -and $report.failures -ne 0) -or
    ($report.skipped -and $report.skipped -ne 0) -or
    $passedTools.Count -ne 92 -or
    -not (Test-Path -LiteralPath $catalogPath -PathType Leaf) -or
    -not (Test-Path -LiteralPath $callsPath -PathType Container)) {
    throw 'A passing report with real 92/92 tool coverage for this exact DLL is required.'
}
$catalog = @(Get-Content -LiteralPath $catalogPath -Raw | ConvertFrom-Json)
$catalogNames = @($catalog | ForEach-Object { $_.name } | Sort-Object -Unique)
if ($catalogNames.Count -ne 92 -or
    ($passedTools -join "`n") -cne ($catalogNames -join "`n")) {
    throw 'The functional report must enumerate and pass the same 92 unique catalog tools.'
}
$calledTools = @(
    Get-ChildItem -LiteralPath $callsPath -Filter '*.json' -File -Recurse |
        ForEach-Object { Get-Content -LiteralPath $_.FullName -Raw | ConvertFrom-Json } |
        Where-Object { $_.success -eq $true -and $_.dry_run -ne $true } |
        ForEach-Object { $_.tool } |
        Sort-Object -Unique
)
if ($calledTools.Count -ne 92 -or ($calledTools -join "`n") -cne ($catalogNames -join "`n")) {
    throw 'The functional evidence must contain a successful non-dry-run call for every catalog tool.'
}
if ($report.backend -and $report.backend -ne $(if ($Backend -eq 'Rust') { 'native Rust' } else { 'native C++' })) {
    throw 'The functional report backend does not match the selected build backend.'
}
if (-not $BuildReport) {
    $BuildReport = Join-Path ((Split-Path -Parent $Dll) + '.build') 'plug_xcmcp.build.json'
    if (-not (Test-Path -LiteralPath $BuildReport)) { $BuildReport = [IO.Path]::ChangeExtension($Dll, '.build.json') }
}
$BuildReport = (Resolve-Path -LiteralPath $BuildReport).Path
$build = Get-Content -LiteralPath $BuildReport -Raw | ConvertFrom-Json
$expectedBackend = if ($Backend -eq 'Rust') { 'native Rust' } else { 'native C++' }
if ($build.sha256 -ne $hash -or
    $build.backend -ne $expectedBackend -or
    ($build.build_backend -and $build.build_backend -ne $Backend) -or
    $build.workspace_tools -ne 62 -or
    $build.native_tools -ne 30) {
    throw "The build report must match this exact $expectedBackend DLL and its 92-tool catalog."
}
$releaseName = if ($Backend -eq 'Rust') { 'rust-single-dll' } else { 'single-dll' }
$archiveName = if ($Backend -eq 'Rust') { 'xc-mcp-next-single-dll-rust-win-x64.zip' } else { 'xc-mcp-next-single-dll-win-x64.zip' }
$release = Join-Path $repo "out\$releaseName"
New-Item -ItemType Directory -Path $release -Force | Out-Null
& "$PSScriptRoot\verify-native.ps1" -Dll $Dll -Backend $Backend -ReportPath "$release\plug_xcmcp.native-audit.json"
Copy-Item -LiteralPath $Dll -Destination "$release\plug_xcmcp.dll" -Force
Copy-Item -LiteralPath $BuildReport -Destination "$release\plug_xcmcp.build.json" -Force
Copy-Item -LiteralPath "$repo\doc\SINGLE_DLL.md" -Destination "$release\安装说明.md" -Force
Copy-Item -LiteralPath "$PSScriptRoot\mcp-http.example.json" -Destination "$release\mcp-http.example.json" -Force
$zipPath = Join-Path $repo "out\$archiveName"
$archive = [IO.Compression.ZipFile]::Open($zipPath + '.tmp', [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($name in @('plug_xcmcp.dll','plug_xcmcp.build.json','plug_xcmcp.native-audit.json','安装说明.md','mcp-http.example.json')) {
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, "$release\$name", $name) | Out-Null
    }
    Get-ChildItem -LiteralPath $evidence -Recurse -File | Where-Object { $_.Extension -in '.json','.png','.md' } | ForEach-Object {
        $relative = [IO.Path]::GetRelativePath($evidence, $_.FullName).Replace('\','/')
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $_.FullName, "verification/$relative") | Out-Null
    }
} finally { $archive.Dispose() }
Move-Item -LiteralPath ($zipPath + '.tmp') -Destination $zipPath -Force
Get-Item -LiteralPath $zipPath | Select-Object FullName, Length
