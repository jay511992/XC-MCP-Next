param([string]$IdeRoot = 'I:\xcide')
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..\..')).ProviderPath
$out = Join-Path $PSScriptRoot 'target'
New-Item -ItemType Directory -Path $out -Force | Out-Null
$vc = Join-Path $IdeRoot 'data\VC\VC2022\14.41.34120'
$sdk = Join-Path $IdeRoot 'data\VC\Windows Kits\10'
$cl = Join-Path $vc 'bin\Hostx64\x64\cl.exe'
$dumpbin = Join-Path $vc 'bin\Hostx64\x64\dumpbin.exe'
$manifest = Join-Path $PSScriptRoot 'Cargo.toml'
$target = 'x86_64-pc-windows-msvc'
$libraryPaths = @((Join-Path $vc 'lib\x64'))
foreach ($part in @('ucrt', 'um')) {
    $libraryPaths += Join-Path $sdk "Lib\10.0.19041.0\$part\x64"
}

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program exited $LASTEXITCODE" }
}

$previousRustflags = $env:RUSTFLAGS
$previousPath = $env:PATH
$previousLib = $env:LIB
$previousInclude = $env:INCLUDE
try {
    # Put the IDE-bundled x64 MSVC and SDK first; link.exe resolves via PATH.
    $env:PATH = (Join-Path $vc 'bin\Hostx64\x64') + ';' + $previousPath
    $env:LIB = ($libraryPaths -join ';') + ';' + $previousLib
    $env:INCLUDE = (@((Join-Path $repo 'src'), (Join-Path $vc 'include')) +
        @('ucrt', 'um', 'shared' | ForEach-Object { Join-Path $sdk "Include\10.0.19041.0\$_" })) -join ';'
    $env:RUSTFLAGS = '-C linker=link.exe'
    Invoke-Checked cargo @('build', '--offline', '--manifest-path', $manifest,
        '--target', $target, '--target-dir', (Join-Path $out 'dynamic'))
    $dynamicDll = Join-Path $out "dynamic\$target\debug\xc_abi_probe.dll"
    Invoke-Checked $dumpbin @('/exports', $dynamicDll)
    Invoke-Checked $dumpbin @('/dependents', $dynamicDll)

    $hostExe = Join-Path $out 'abi_host.exe'
    $hostArgs = @('/nologo', '/std:c++17', '/utf-8', '/EHsc', '/MT',
        (Join-Path $PSScriptRoot 'host.cpp'), ('/Fo' + (Join-Path $out 'host.obj')),
        ('/Fe' + $hostExe), '/link', 'kernel32.lib')
    Invoke-Checked $cl $hostArgs
    Invoke-Checked $hostExe @($dynamicDll)

    $env:RUSTFLAGS += ' -C target-feature=+crt-static'
    Invoke-Checked cargo @('build', '--offline', '--manifest-path', $manifest,
        '--target', $target, '--target-dir', (Join-Path $out 'static-xcgui'), '--features', 'xcgui-link')
    $staticDll = Join-Path $out "static-xcgui\$target\debug\xc_abi_probe.dll"
    Invoke-Checked $dumpbin @('/dependents', $staticDll)
    Invoke-Checked $hostExe @($staticDll, (Resolve-Path -LiteralPath $IdeRoot).ProviderPath)

    $collision = Join-Path $out 'collision.obj'
    Invoke-Checked $cl @('/nologo', '/c', '/MT', (Join-Path $PSScriptRoot 'collision.cpp'), ('/Fo' + $collision))
    $negative = & cargo rustc --offline --manifest-path $manifest --target $target `
        --target-dir (Join-Path $out 'collision') --lib -- -C "link-arg=$collision" 2>&1
    $negativeExit = $LASTEXITCODE
    $negative | Set-Content -LiteralPath (Join-Path $out 'collision-output.txt') -Encoding utf8
    $negative | ForEach-Object { $_.ToString() }
    if ($negativeExit -eq 0 -or ($negative -join "`n") -notmatch 'LNK2005') {
        throw 'The negative link probe did not produce the expected duplicate-symbol failure.'
    }
    'PASS: dynamic CRT, static CRT + real XCGUI import, C++ roundtrip, expected LNK2005.'
} finally {
    $env:RUSTFLAGS = $previousRustflags
    $env:PATH = $previousPath
    $env:LIB = $previousLib
    $env:INCLUDE = $previousInclude
}
