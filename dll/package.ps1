param(
    [string]$Dll = "$PSScriptRoot\..\out\native-dll\plug_xcmcp.dll",
    [Parameter(Mandatory)][string]$FunctionalReport,
    [string]$BuildReport = ''
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$Dll = (Resolve-Path -LiteralPath $Dll).Path
$FunctionalReport = (Resolve-Path -LiteralPath $FunctionalReport).Path
$hash = (Get-FileHash -LiteralPath $Dll -Algorithm SHA256).Hash.ToLowerInvariant()
$report = Get-Content -LiteralPath $FunctionalReport -Raw | ConvertFrom-Json
if ($report.status -ne 'passed' -or $report.sha256 -ne $hash -or $report.tools_passed -ne 92) { throw 'A passing 92-tool report for this exact DLL is required.' }
if (-not $BuildReport) {
    $BuildReport = Join-Path ((Split-Path -Parent $Dll) + '.build') 'plug_xcmcp.build.json'
    if (-not (Test-Path -LiteralPath $BuildReport)) { $BuildReport = [IO.Path]::ChangeExtension($Dll, '.build.json') }
}
$BuildReport = (Resolve-Path -LiteralPath $BuildReport).Path
$build = Get-Content -LiteralPath $BuildReport -Raw | ConvertFrom-Json
if ($build.sha256 -ne $hash) { throw 'The build report must match this exact DLL.' }
$release = Join-Path $repo 'out\single-dll'
New-Item -ItemType Directory -Path $release -Force | Out-Null
& "$PSScriptRoot\verify-native.ps1" -Dll $Dll -ReportPath "$release\plug_xcmcp.native-audit.json"
Copy-Item -LiteralPath $Dll -Destination "$release\plug_xcmcp.dll" -Force
Copy-Item -LiteralPath $BuildReport -Destination "$release\plug_xcmcp.build.json" -Force
Copy-Item -LiteralPath "$repo\doc\SINGLE_DLL.md" -Destination "$release\安装说明.md" -Force
Copy-Item -LiteralPath "$PSScriptRoot\mcp-http.example.json" -Destination "$release\mcp-http.example.json" -Force
$zipPath = Join-Path $repo 'out\xc-mcp-next-single-dll-win-x64.zip'
$archive = [IO.Compression.ZipFile]::Open($zipPath + '.tmp', [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($name in @('plug_xcmcp.dll','plug_xcmcp.build.json','plug_xcmcp.native-audit.json','安装说明.md','mcp-http.example.json')) {
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, "$release\$name", $name) | Out-Null
    }
    $evidence = Split-Path -Parent $FunctionalReport
    Get-ChildItem -LiteralPath $evidence -Recurse -File | Where-Object { $_.Extension -in '.json','.png','.md' } | ForEach-Object {
        $relative = [IO.Path]::GetRelativePath($evidence, $_.FullName).Replace('\','/')
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $_.FullName, "verification/$relative") | Out-Null
    }
} finally { $archive.Dispose() }
Move-Item -LiteralPath ($zipPath + '.tmp') -Destination $zipPath -Force
Get-Item -LiteralPath $zipPath | Select-Object FullName, Length
