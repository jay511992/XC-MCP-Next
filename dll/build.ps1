param(
    [string]$IdeRoot = $(if ($env:XC_IDE_ROOT) { $env:XC_IDE_ROOT } else { 'I:\xcide' }),
    [string]$OutputDirectory = '',
    [switch]$CompileOnly,
    [ValidateSet('Cpp', 'Rust')]
    [string]$Backend = $(if ($env:XC_MCP_BACKEND) { $env:XC_MCP_BACKEND } else { 'Cpp' })
)
$ErrorActionPreference = 'Stop'
if ($Backend -notin 'Cpp', 'Rust') { throw 'XC_MCP_BACKEND must be cpp or rust.' }
$Backend = if ($Backend -eq 'Rust') { 'Rust' } else { 'Cpp' }
Import-Module (Join-Path $PSHOME 'Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1')
$repo = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path -LiteralPath $IdeRoot -PathType Container)) { throw "IDE root directory not found: $IdeRoot" }
$IdeRoot = (Resolve-Path -LiteralPath $IdeRoot).ProviderPath
if ($Backend -eq 'Rust' -and $CompileOnly) { throw '-CompileOnly applies to the C++ backend; Rust builds a complete release DLL.' }
if (-not $OutputDirectory) {
    $outputName = if ($Backend -eq 'Rust') { 'rust-dll' } else { 'native-dll' }
    $OutputDirectory = Join-Path $repo "out\$outputName"
}
$OutputDirectory = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory).TrimEnd('\', '/')
if ($OutputDirectory -eq [IO.Path]::GetPathRoot($OutputDirectory).TrimEnd('\', '/')) { throw 'OutputDirectory must be a dedicated folder, not a drive or share root.' }
$cppOutput = [IO.Path]::GetFullPath((Join-Path $repo 'out\native-dll')).TrimEnd('\', '/')
$rustOutput = [IO.Path]::GetFullPath((Join-Path $repo 'out\rust-dll')).TrimEnd('\', '/')
if (($Backend -eq 'Rust' -and $OutputDirectory -eq $cppOutput) -or
    ($Backend -eq 'Cpp' -and $OutputDirectory -eq $rustOutput)) {
    throw "The $Backend backend cannot use another backend's standard output directory: $OutputDirectory"
}
$buildDirectory = $OutputDirectory + '.build'
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
New-Item -ItemType Directory -Path $buildDirectory -Force | Out-Null
if ($Backend -eq 'Cpp') {
    $vc = Join-Path $IdeRoot 'data\VC\VC2022\14.41.34120'
    $sdk = Join-Path $IdeRoot 'data\VC\Windows Kits\10'
    $arguments = @('/nologo','/std:c++17','/EHa','/utf-8','/W3','/MT','/O2','/X','/DXCMCP_WORKSPACE_NATIVE','/DNOMINMAX')
    if ($CompileOnly) { $arguments += '/c' } else { $arguments += '/LD' }
    $arguments += @(('/I' + (Join-Path $repo 'src')), ('/I' + (Join-Path $vc 'include')))
    foreach ($part in @('ucrt','um','shared')) { $arguments += '/I' + (Join-Path $sdk "Include\10.0.19041.0\$part") }
    $sources = @('plugin.cpp','plug_abi.cpp','json.cpp','instance.cpp','http.cpp','mcp.cpp','mcp_log.cpp','dialogs.cpp','tools.cpp')
    $sources += @(Get-ChildItem -LiteralPath (Join-Path $repo 'src') -Filter 'workspace*.cpp' | ForEach-Object Name)
    foreach ($source in $sources) { $arguments += Join-Path $repo "src\$source" }
    if (-not $CompileOnly) {
        $arguments += @('/link','/DLL',('/OUT:' + (Join-Path $OutputDirectory 'plug_xcmcp.dll')),('/IMPLIB:' + (Join-Path $buildDirectory 'plug_xcmcp.lib')),('/LIBPATH:' + (Join-Path $vc 'lib\x64')))
        foreach ($part in @('ucrt','um')) { $arguments += '/LIBPATH:' + (Join-Path $sdk "Lib\10.0.19041.0\$part\x64") }
        $arguments += @( (Join-Path $repo 'lib\XCGUI.lib'), 'kernel32.lib','user32.lib','ws2_32.lib','bcrypt.lib','xmllite.lib','shlwapi.lib','ole32.lib','gdi32.lib','windowscodecs.lib','winhttp.lib','advapi32.lib')
    }
    Push-Location -LiteralPath $buildDirectory
    try {
        & (Join-Path $vc 'bin\Hostx64\x64\cl.exe') @arguments
        if ($LASTEXITCODE -ne 0) { throw "Native C++ build failed: $LASTEXITCODE" }
    } finally { Pop-Location }
} else {
    $cargoTargetDirectory = Join-Path $buildDirectory 'cargo'
    & cargo +1.75.0 build --manifest-path (Join-Path $repo 'rust\Cargo.toml') -p xcmcp-plugin --release --locked --offline --target x86_64-pc-windows-msvc --target-dir $cargoTargetDirectory
    if ($LASTEXITCODE -ne 0) { throw "Rust release build failed: $LASTEXITCODE" }
    $rustDll = Join-Path $cargoTargetDirectory 'x86_64-pc-windows-msvc\release\plug_xcmcp.dll'
    if (-not (Test-Path -LiteralPath $rustDll -PathType Leaf)) { throw "Rust release DLL was not produced: $rustDll" }
    Copy-Item -LiteralPath $rustDll -Destination (Join-Path $OutputDirectory 'plug_xcmcp.dll') -Force
}

if (-not $CompileOnly) {
    $plugin = Join-Path $OutputDirectory 'plug_xcmcp.dll'
    $auditPath = Join-Path $buildDirectory 'plug_xcmcp.native-audit.json'
    & (Join-Path $PSScriptRoot 'verify-native.ps1') -Dll $plugin -IdeRoot $IdeRoot -Backend $Backend -ReportPath $auditPath
    $audit = Get-Content -LiteralPath $auditPath -Raw | ConvertFrom-Json
    $backendName = if ($Backend -eq 'Rust') { 'native Rust' } else { 'native C++' }
    $report = [ordered]@{
        dll = (Resolve-Path -LiteralPath $plugin).ProviderPath
        size = (Get-Item -LiteralPath $plugin).Length
        sha256 = $audit.sha256
        workspace_tools = 62
        native_tools = 30
        backend = $backendName
        build_backend = $Backend
        target = 'x86_64-pc-windows-msvc'
        rust_toolchain = if ($Backend -eq 'Rust') { '1.75.0' } else { $null }
        exports = $audit.exports
        runtime_payload = $false
    }
    $buildReportPath = Join-Path $buildDirectory 'plug_xcmcp.build.json'
    $report | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $buildReportPath -Encoding utf8
    $report | ConvertTo-Json -Depth 4
}
