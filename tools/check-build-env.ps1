# Check that this machine can build fan-tune, before `cargo build` fails
# somewhere in the middle of a dependency graph.
#
# Run:  powershell -ExecutionPolicy Bypass -File tools/check-build-env.ps1
#
# fan-tune embeds a requireAdministrator manifest into the exe (build.rs ->
# GNU: windres + ar; MSVC: rc.exe + cvtres + lib), so EITHER toolchain works.
# A default Windows rustup install is MSVC, which has no windres — checking
# only for GNU wrongly failed that default setup.

$ErrorActionPreference = 'Continue'
$problems = 0

Write-Host "== rust toolchain =="
$rustup = Get-Command rustup -ErrorAction SilentlyContinue
if (-not $rustup) {
    Write-Host "  [FAIL] rustup not found. Install from https://rustup.rs"
    $problems++
} else {
    $tc = (& rustup toolchain list) -join "`n"
    Write-Host ($tc -split "`n" | ForEach-Object { "  $_" })
    $default = (& rustup default)
    $hasGnu = $tc -match 'windows-gnu'
    $hasMsvc = $tc -match 'windows-msvc'
    if (-not ($hasGnu -or $hasMsvc)) {
        Write-Host "  [FAIL] neither *-pc-windows-msvc nor *-pc-windows-gnu toolchain found."
        Write-Host "         fix:  rustup toolchain install stable-x86_64-pc-windows-msvc"
        $problems++
    } else {
        Write-Host "  [ok]   active toolchain: $((& rustup show active-toolchain) -join ' ')"
    }
}

# Check the active rustc target host; that decides which branch build.rs takes.
$hostTriple = (& rustc -vV | Select-String '^host:' | ForEach-Object { ($_ -split ':\s*')[1] })
if (-not $hostTriple) { $hostTriple = '' }
Write-Host "  host   : $hostTriple"
$isMsvc = $hostTriple -match 'windows-msvc'
$isGnu  = $hostTriple -match 'windows-gnu'

if ($isMsvc) {
    Write-Host "== MSVC toolchain (rc.exe, cvtres.exe, lib.exe) =="
    $pf86 = ${env:ProgramFiles(x86)}
    $sdkBin = if ($pf86) { Join-Path $pf86 'Windows Kits\10\bin' } else { $null }
    $rc = $null
    if ($sdkBin -and (Test-Path $sdkBin)) {
        $kits = Get-ChildItem $sdkBin -Directory | Sort-Object { ($_.Name -split '\.' | ForEach-Object { [uint64]$_ } ) -join '.' } -Descending
        foreach ($kit in $kits) {
            foreach ($h in 'x64', 'arm64', 'x86', 'Hostx64', 'HostARM64', 'Hostx86') {
                $cand = Join-Path (Join-Path $kit.FullName $h) 'rc.exe'
                if (Test-Path $cand) { $rc = $cand; break }
            }
            if ($rc) { break }
        }
    }
    if ($rc) { Write-Host "  [ok]   rc.exe -> $rc" }
    else {
        Write-Host "  [FAIL] rc.exe not found (Windows 10/11 SDK)."
        Write-Host "         fix: install the Windows SDK via Visual Studio Build Tools"
        $problems++
    }

    $foundTools = $false
    if ($pf86) {
        $vswhere = Join-Path $pf86 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (Test-Path $vswhere) {
            $vsRoot = (& $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath)
            if ($vsRoot) {
                $msvcRoot = Join-Path $vsRoot 'VC\Tools\MSVC'
                if (Test-Path $msvcRoot) {
                    $versions = Get-ChildItem $msvcRoot -Directory | Sort-Object Name -Descending
                    foreach ($v in $versions) {
                        foreach ($h in 'Hostx64', 'Hostx86', 'HostARM64') {
                            $dir = Join-Path (Join-Path (Join-Path $v.FullName 'bin') $h) 'x64'
                            if ((Test-Path (Join-Path $dir 'cvtres.exe')) -and (Test-Path (Join-Path $dir 'lib.exe'))) {
                                Write-Host "  [ok]   cvtres.exe / lib.exe -> $dir"
                                $foundTools = $true
                                break
                            }
                        }
                        if ($foundTools) { break }
                    }
                }
            }
        }
    }
    if (-not $foundTools) {
        Write-Host "  [FAIL] cvtres.exe / lib.exe not found (MSVC build tools)."
        Write-Host "         fix: install the 'Desktop development with C++' workload"
        $problems++
    }
} elseif ($isGnu) {
    Write-Host "== mingw64 (windres + ar) =="
    foreach ($tool in 'windres', 'ar') {
        $c = Get-Command $tool -ErrorAction SilentlyContinue
        if ($c) {
            Write-Host "  [ok]   $tool -> $($c.Source)"
        } else {
            Write-Host "  [FAIL] $tool not on PATH (mingw64)."
            Write-Host "         e.g. choco install mingw  /  scoop install mingw  /  MSYS2 + "
            Write-Host "         add <mingw64>\bin to PATH"
            $problems++
        }
    }
} else {
    Write-Host "  [FAIL] rustc host is not a Windows toolchain ($hostTriple)."
    $problems++
}

Write-Host "== runtime assets =="
$assets = @(
    @{ Path = 'driver/LpcIO.bin';       Sha = '3dcf8b2bc80ff642d97c4608511a818642b5bf315ff53df3df393d043e71d101'; Required = $true }
    @{ Path = 'driver/IntelMSR.bin';    Sha = 'f3ab69f0a2686813de2f47efcda6271e176c4ee50fab5f107254f7d6a4e77361'; Required = $true }
    @{ Path = 'driver/AMDFamily17.bin'; Sha = 'cd59598344b54a23178ccf9223239f60a3111bd86ff2c7bea2c9d1cef89e095b'; Required = $false }
)
foreach ($a in $assets) {
    if (Test-Path $a.Path) {
        $got = (Get-FileHash $a.Path -Algorithm SHA256).Hash
        if ($got -ieq $a.Sha) {
            Write-Host "  [ok]   $($a.Path) (hash matches)"
        } else {
            Write-Host "  [FAIL] $($a.Path) hash mismatch: expected $($a.Sha), got $got"
            Write-Host "         fix: tools/fetch-driver-assets.ps1"
            $problems++
        }
    } else {
        Write-Host "  $(if ($a.Required) { '[FAIL]' } else { '[warn]' }) $($a.Path) missing -> tools/fetch-driver-assets.ps1"
        if ($a.Required) { $problems++ }
    }
}
if (Test-Path 'driver/WinRing0x64.sys') { Write-Host "  [ok]   driver/WinRing0x64.sys" }
else {
    Write-Host "  [info] driver/WinRing0x64.sys absent (optional)"
    Write-Host "         only the WinRing0 fallback backend needs it; PawnIO does not"
}

Write-Host ""
if ($problems -gt 0) {
    Write-Host "$problems problem(s) — cargo build will likely fail. See the fixes above."
    exit 1
}
Write-Host "Environment looks able to build fan-tune."
