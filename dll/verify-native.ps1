param([Parameter(Mandatory)][string]$Dll,
    [string]$IdeRoot = $(if ($env:XC_IDE_ROOT) { $env:XC_IDE_ROOT } else { 'I:\xcide' }),
    [string]$ReportPath = '')
$ErrorActionPreference = 'Stop'
$Dll = (Resolve-Path -LiteralPath $Dll).Path
if (-not $ReportPath) {
    $ReportPath = Join-Path ((Split-Path -Parent $Dll) + '.build') 'plug_xcmcp.native-audit.json'
}
$ReportPath = [IO.Path]::GetFullPath($ReportPath)
$bytes = [IO.File]::ReadAllBytes($Dll)
$pe = [BitConverter]::ToInt32($bytes, 60)
if ([BitConverter]::ToUInt32($bytes,$pe) -ne 0x4550 -or [BitConverter]::ToUInt16($bytes,$pe+4) -ne 0x8664) { throw 'Expected AMD64 PE DLL.' }
$ascii = [Text.Encoding]::ASCII.GetString($bytes)
$unicode = [Text.Encoding]::Unicode.GetString($bytes)
foreach ($marker in @('python.exe','pythonw.exe','python3.dll','Py_Initialize','dll_worker.py','workspace_cli_mcp.py','python314.zip')) {
    if ($ascii.Contains($marker) -or $unicode.Contains($marker)) { throw "Unexpected interpreter marker: $marker" }
}
$dumpbin = Join-Path $IdeRoot 'data\VC\VC2022\14.41.34120\bin\Hostx64\x64\dumpbin.exe'
$imports = & $dumpbin /imports $Dll
if ($LASTEXITCODE -ne 0) { throw 'PE import inspection failed.' }
$dependencies = @($imports | ForEach-Object { if ($_ -match '^\s+([A-Za-z0-9_.-]+\.dll)\s*$') { $Matches[1] } } | Sort-Object -Unique)
if ($dependencies -match '(?i)python|pypy') { throw 'Unexpected interpreter dependency.' }
$optional = $pe + 24
if ([BitConverter]::ToUInt16($bytes, $optional) -ne 0x20b) { throw 'Expected PE32+ optional header.' }
$resourceRva = [BitConverter]::ToUInt32($bytes, $optional + 128)
$resourceTypes = @()
if ($resourceRva) {
    $sectionCount = [BitConverter]::ToUInt16($bytes, $pe + 6)
    $sectionTable = $optional + [BitConverter]::ToUInt16($bytes, $pe + 20)
    $resourceOffset = -1
    for ($index = 0; $index -lt $sectionCount; $index++) {
        $section = $sectionTable + $index * 40
        $start = [BitConverter]::ToUInt32($bytes, $section + 12)
        $size = [BitConverter]::ToUInt32($bytes, $section + 16)
        if ($resourceRva -ge $start -and $resourceRva -lt ($start + $size)) {
            $resourceOffset = [BitConverter]::ToUInt32($bytes, $section + 20) + $resourceRva - $start
        }
    }
    if ($resourceOffset -lt 0) { throw 'Invalid resource directory.' }
    $entries = [BitConverter]::ToUInt16($bytes, $resourceOffset + 12) + [BitConverter]::ToUInt16($bytes, $resourceOffset + 14)
    for ($index = 0; $index -lt $entries; $index++) {
        $type = [BitConverter]::ToUInt32($bytes, $resourceOffset + 16 + $index * 8)
        if ($type -notin 16,24) { throw "Unexpected embedded resource type $type (only VERSION/MANIFEST allowed)." }
        $resourceTypes += $type
    }
}
$audit = [ordered]@{status='passed'; backend='native C++'; sha256=(Get-FileHash -LiteralPath $Dll).Hash.ToLowerInvariant(); bytes=$bytes.Length; imports=$dependencies; resource_types=$resourceTypes; interpreter_markers=$false; embedded_runtime_resource=$false}
New-Item -ItemType Directory -Path (Split-Path -Parent $ReportPath) -Force | Out-Null
$audit | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $ReportPath -Encoding utf8
$audit | ConvertTo-Json -Depth 4
