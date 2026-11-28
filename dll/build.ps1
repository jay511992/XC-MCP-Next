param(
    [string]$IdeRoot = $(if ($env:XC_IDE_ROOT) { $env:XC_IDE_ROOT } else { 'I:\xcide' }),
    [string]$OutputDirectory = '',
    [switch]$CompileOnly
)
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSHOME 'Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1')
$repo = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path -LiteralPath $IdeRoot -PathType Container)) { throw "IDE root directory not found: $IdeRoot" }
$IdeRoot = (Resolve-Path -LiteralPath $IdeRoot).ProviderPath
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $repo 'out\native-dll' }
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory).TrimEnd('\', '/')
if ($OutputDirectory -eq [IO.Path]::GetPathRoot($OutputDirectory).TrimEnd('\', '/')) { throw 'OutputDirectory must be a dedicated folder, not a drive or share root.' }
$buildDirectory = $OutputDirectory + '.build'
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
New-Item -ItemType Directory -Path $buildDirectory -Force | Out-Null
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
    if ($LASTEXITCODE -ne 0) { throw "Native build failed: $LASTEXITCODE" }
} finally { Pop-Location }
if (-not $CompileOnly) {
    $plugin = Join-Path $OutputDirectory 'plug_xcmcp.dll'
    $report = [ordered]@{dll=$plugin; size=(Get-Item -LiteralPath $plugin).Length; sha256=(Get-FileHash -LiteralPath $plugin -Algorithm SHA256).Hash.ToLowerInvariant(); workspace_tools=62; native_tools=30; backend='native C++'; runtime_payload=$false}
    $report | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $buildDirectory 'plug_xcmcp.build.json') -Encoding utf8
    $report | ConvertTo-Json
}
