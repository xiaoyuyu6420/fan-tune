# Verify that a built fan-tune.exe still asks for administrator rights.
#
# build.rs embeds src/app.manifest (requireAdministrator) as the exe's
# RT_MANIFEST resource. That resource is the only reason the process can open
# the ring-0 driver, and two things can silently drop it: the MinGW linker
# appends its own asInvoker manifest (update_manifest.ps1 writes ours back),
# and a toolchain change can alter which manifest wins. An exe without it
# starts fine and then fails at the first hardware access — the worst kind of
# bug to ship. Run this after every build, local or CI.
#
# Usage:  powershell -File tools\verify-manifest.ps1 [-Exe path\to\fan-tune.exe]
# Exit:   0 = requireAdministrator present, 1 = missing/unreadable.
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\fan-tune.exe')
)

$src = @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class ManifestReader {
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern IntPtr LoadLibraryExW(string path, IntPtr reserved, uint flags);
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern IntPtr FindResourceW(IntPtr module, IntPtr name, IntPtr type);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern IntPtr LoadResource(IntPtr module, IntPtr resource);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern IntPtr LockResource(IntPtr data);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern uint SizeofResource(IntPtr module, IntPtr resource);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool FreeLibrary(IntPtr module);
    const uint LOAD_LIBRARY_AS_DATAFILE = 0x00000002;
    const uint LOAD_LIBRARY_AS_IMAGE_RESOURCE = 0x00000020;

    // Returns the RT_MANIFEST text of every manifest resource found (an exe
    // can carry more than one; that is exactly the failure being looked for).
    public static string[] Read(string path) {
        IntPtr h = LoadLibraryExW(path, IntPtr.Zero, LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE);
        if (h == IntPtr.Zero) throw new Exception("LoadLibraryEx failed: " + Marshal.GetLastWin32Error());
        try {
            var found = new System.Collections.Generic.List<string>();
            // resource ids 1..16 is far beyond what a manifest-bearing exe carries
            for (int id = 1; id <= 16; id++) {
                IntPtr res = FindResourceW(h, (IntPtr)id, (IntPtr)24 /* RT_MANIFEST */);
                if (res == IntPtr.Zero) continue;
                uint size = SizeofResource(h, res);
                IntPtr ptr = LockResource(LoadResource(h, res));
                if (ptr == IntPtr.Zero || size == 0) continue;
                byte[] bytes = new byte[size];
                Marshal.Copy(ptr, bytes, 0, (int)size);
                // skip a UTF-8 BOM if present
                int start = (size >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF) ? 3 : 0;
                found.Add(Encoding.UTF8.GetString(bytes, start, (int)size - start));
            }
            return found.ToArray();
        } finally { FreeLibrary(h); }
    }
}
"@
Add-Type -TypeDefinition $src

$resolved = (Resolve-Path $Exe -ErrorAction SilentlyContinue)
if (-not $resolved) {
    Write-Error "not found: $Exe"
    exit 1
}
$path = $resolved.Path
try {
    $manifests = [ManifestReader]::Read($path)
} catch {
    Write-Error "cannot read resources from $path : $($_.Exception.Message)"
    exit 1
}

if ($manifests.Count -eq 0) {
    Write-Error "$path has NO manifest resource - it would start unelevated and fail at the first hardware access"
    exit 1
}
# A single RT_MANIFEST resource may carry multiple <assembly> documents; a
# second *resource* (e.g. the MinGW linker's default-manifest.o) used to be
# tolerated as long as any one of them said requireAdministrator. That is
# exactly the "multiple manifests" failure this check exists to catch: fail
# unless every manifest resource asks for requireAdministrator and none asks
# for asInvoker.
$ok = $true
for ($i = 0; $i -lt $manifests.Count; $i++) {
    $elevated = $manifests[$i] -match 'requireAdministrator'
    $asInvoker = $manifests[$i] -match 'asInvoker'
    if ($asInvoker -or -not $elevated) { $ok = $false }
    Write-Host ("manifest #{0}: {1} ({2} chars)" -f ($i + 1), $(if ($elevated -and -not $asInvoker) { 'requireAdministrator' } elseif ($asInvoker) { 'asInvoker' } else { 'no requestedExecutionLevel' }), $manifests[$i].Length)
}
if (-not $ok) {
    Write-Error "$path has $(if ($manifests.Count -gt 1) { 'conflicting manifest resources' } else { 'a manifest without requireAdministrator' }) - run update_manifest.ps1 and rebuild"
    exit 1
}
Write-Host "[+] $path requests requireAdministrator (all $($manifests.Count) manifest resource(s))"
exit 0
