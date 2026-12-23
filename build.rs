
// Copy the runtime artifacts next to the built exe so a built tree is
// deployable as-is.
//
// These are third-party binaries (see driver/PAWNIO-MODULES-LICENSE.txt and
// refs/vendor/OlsIoctl.h) and are intentionally NOT tracked in git. They are
// shipped inside the repo's `driver/` dir when present; if a fresh clone has
// none, `tools/fetch-driver-assets.ps1` downloads them. A missing file is a
// warning here, not a hard error: PawnIO-only users need no .sys, and a
// missing module is reported loudly at runtime with the reason.
fn deploy_runtime_assets() {
    // The app.rc directives in `main()` restrict reruns to the manifest
    // inputs, which meant freshly fetched driver assets were never noticed.
    // Watch the asset dir so a re-fetch (or a newly deployed module) lands
    // next to the exe on the next build.
    println!("cargo:rerun-if-changed=driver");
    let Some(out_dir) = std::env::var_os("OUT_DIR") else {
        return;
    };
    // target/<profile>/build/<pkg>-<hash>/out  ->  target/<profile>
    let out = std::path::PathBuf::from(out_dir);
    let Some(profile_dir) = out.ancestors().nth(3) else {
        return;
    };
    let files = ["WinRing0x64.sys", "LpcIO.bin", "IntelMSR.bin", "AMDFamily17.bin"];
    let mut missing = Vec::new();
    for f in files {
        let src = std::path::Path::new("driver").join(f);
        if !src.exists() {
            missing.push(f);
            continue;
        }
        if let Err(e) = std::fs::copy(&src, profile_dir.join(f)) {
            println!("cargo:warning=could not copy {f} to {}: {e}", profile_dir.display());
        }
    }
    if !missing.is_empty() {
        println!(
            "cargo:warning=driver assets missing: {}. Run tools/fetch-driver-assets.ps1 \
             (PawnIO modules are required; WinRing0x64.sys only for the WinRing0 backend).",
            missing.join(", ")
        );
    }
}
fn main() {
    // NOTE on the ".rsrc merge failure: multiple non-default manifests" linker
    // warning this build produces: gcc unconditionally appends its own
    // `default-manifest.o` (an asInvoker manifest) to the link line, so ld finds
    // two RT_MANIFEST resources in .rsrc. It keeps OURS — verified by reading the
    // RT_MANIFEST resource back out of the built exe and seeing requireAdministrator
    // — so the warning is noise, not a broken build. No ld flag drops a named input
    // object, and that object is appended after every `-l`, so it cannot be
    // avoided from here either.
    //
    // `update_manifest.ps1` is therefore still required after every build: it
    // re-embeds the manifest through the Win32 UpdateResource API, which also
    // keeps the exe correct if a toolchain ever changes which manifest wins.
    // Do not "fix" the warning by deleting the resource below.
    //
    // On GNU toolchain we use windres + ar to embed the requireAdministrator
    // manifest (app.rc -> app.manifest) as a PE resource.
    //
    // The resource goes into a static archive that main.rs links only when it
    // is NOT compiling the `cargo test` harness (`#[cfg(not(test))]`). A plain
    // `cargo:rustc-link-arg` (or `-bins`) would also put the manifest into the
    // test harness, and a binary that requests administrator rights cannot be
    // started from a normal shell at all (os error 740).
    let rc = std::path::Path::new("src/app.rc");
    if rc.exists() {
        println!("cargo:rerun-if-changed=src/app.rc");
        println!("cargo:rerun-if-changed=src/app.manifest");
        let out_dir = std::env::var("OUT_DIR").unwrap_or_else(|_| "target".into());
        let out_dir = std::path::PathBuf::from(out_dir);
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            // The duplicate-manifest problem described above is a MinGW
            // property: MSVC embeds exactly the one resource rc.exe compiles,
            // so `update_manifest.ps1` has nothing to repair on this path.
            embed_manifest_msvc(&out_dir);
        } else {
            embed_manifest_gnu(&out_dir);
        }
        // Same archive, same name on purpose: `main.rs` links it as
        // `app_resource` only outside `cargo test`, on either toolchain.
        println!("cargo:rustc-link-search=native={}", out_dir.display());
    }
    deploy_runtime_assets();
}

/// Compile `app.rc` into an object and archive it as the static library
/// `main.rs` links in. The archive — rather than a plain link argument — is
/// what keeps the manifest out of the `cargo test` harness: a binary that
/// requests administrator rights cannot be started from a normal shell at
/// all (os error 740), while an archive is only pulled into the one binary
/// that names it.
///
/// GNU: `windres` ships with mingw64 gcc, `ar` with binutils.
fn embed_manifest_gnu(out_dir: &std::path::Path) {
    let obj = out_dir.join("app_resource.o");
    let status = std::process::Command::new("windres")
        .args(["--input", "src/app.rc", "--output", &obj.to_string_lossy()])
        .status();
    if let Ok(s) = status {
        if s.success() {
            let lib = out_dir.join("libapp_resource.a");
            let packed = std::process::Command::new("ar")
                .args(["crs", &lib.to_string_lossy(), &obj.to_string_lossy()])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if packed {
                return;
            }
            // The exe would silently lose its elevation requirement — fail
            // instead of shipping a build that cannot reach the kernel driver.
            panic!("ar not found: windres produced {} but it could not be archived", obj.display());
        }
    }
    panic!("windres not found: the GNU toolchain needs mingw64 (windres + ar) to embed the requireAdministrator manifest");
}

/// The same archive through the MSVC toolchain: `rc.exe` (Windows SDK)
/// compiles the script to a `.res`, `cvtres` turns that into a COFF object
/// and `lib` archives it. Visual Studio and a default `rustup` both install
/// the MSVC toolchain, so a build that only works on GNU is a build most
/// contributors cannot make.
fn embed_manifest_msvc(out_dir: &std::path::Path) {
    use std::ffi::OsString;
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let (sdk_host, tools_host, machine, tool_arch) = match arch.as_str() {
        "aarch64" => ("arm64", "HostARM64", "ARM64", "arm64"),
        "x86" => ("x64", "HostX64", "X86", "x86"),
        _ => ("x64", "HostX64", "X64", "x64"),
    };
    let rc = windows_sdk_rc(sdk_host).unwrap_or_else(|| {
        panic!("rc.exe not found: building with the MSVC toolchain needs a Windows SDK (the Windows 10/11 SDK component of Visual Studio Build Tools) to embed the requireAdministrator manifest")
    });
    let tools = msvc_tools_dir(tools_host, tool_arch).unwrap_or_else(|| {
        panic!("cvtres.exe / lib.exe not found: building with the MSVC toolchain needs the MSVC build tools (the Desktop development with C++ workload, or its VC Tools component)")
    });
    let res = out_dir.join("app_resource.res");
    let obj = out_dir.join("app_resource.obj");
    // MSVC link.exe looks for `app_resource.lib` (no `lib` prefix), unlike
    // the GNU `libapp_resource.a` above.
    let lib = out_dir.join("app_resource.lib");
    let run = |tool: std::path::PathBuf, args: &[OsString]| {
        match std::process::Command::new(&tool).args(args).output() {
            Ok(o) if o.status.success() => {}
            // The tools print in the console code page; lossy is enough to
            // read a failure.
            Ok(o) => panic!(
                "{} failed ({}): {}{}",
                tool.display(),
                o.status,
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
            Err(e) => panic!("cannot run {}: {e}", tool.display()),
        }
    };
    let arg = |s: &str| OsString::from(s);
    run(
        rc,
        &[
            arg("/nologo"),
            arg("/l"),
            arg("0x0409"),
            arg("/fo"),
            res.as_os_str().to_owned(),
            arg("src/app.rc"),
        ],
    );
    run(
        tools.join("cvtres.exe"),
        &[
            arg(&format!("/MACHINE:{machine}")),
            arg("/NOLOGO"),
            arg(&format!("/OUT:{}", obj.display())),
            res.as_os_str().to_owned(),
        ],
    );
    run(
        tools.join("lib.exe"),
        &[arg("/NOLOGO"), arg(&format!("/OUT:{}", lib.display())), obj.as_os_str().to_owned()],
    );
}

/// Numeric ordering for directory names like `10.0.26100.0` and `14.44.35207`.
fn version_key(name: Option<&std::ffi::OsStr>) -> Vec<u64> {
    name.and_then(|n| n.to_str())
        .unwrap_or("")
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

/// Sub-directories of `dir`, newest version first.
fn versioned_dirs(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<std::path::PathBuf> =
        entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    found.sort_by_key(|p| std::cmp::Reverse(version_key(p.file_name())));
    found
}

/// `rc.exe` of the newest Windows SDK: the native-host copy first, the x86
/// one as a fallback (it runs under WOW64 everywhere).
fn windows_sdk_rc(sdk_host: &str) -> Option<std::path::PathBuf> {
    let pf86 = std::env::var_os("ProgramFiles(x86)")?;
    let bin = std::path::PathBuf::from(pf86).join("Windows Kits").join("10").join("bin");
    let mut hosts = vec![sdk_host];
    if sdk_host != "x86" {
        hosts.push("x86");
    }
    versioned_dirs(&bin).into_iter().find_map(|kit| {
        hosts.iter().find_map(|h| {
            let rc = kit.join(h).join("rc.exe");
            rc.exists().then_some(rc)
        })
    })
}

/// `cvtres.exe` and `lib.exe`, found the way `rustc` finds `link.exe`:
/// `vswhere` names the installation, the newest `VC\Tools\MSVC` under it
/// carries the tools.
fn msvc_tools_dir(tools_host: &str, tool_arch: &str) -> Option<std::path::PathBuf> {
    use std::ffi::OsString;
    let pf86: OsString = std::env::var_os("ProgramFiles(x86)")?;
    let vswhere = std::path::PathBuf::from(pf86)
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    if !vswhere.exists() {
        return None;
    }
    let out = std::process::Command::new(&vswhere)
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .ok()?;
    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if root.is_empty() {
        return None;
    }
    let tools = std::path::PathBuf::from(root).join("VC").join("Tools").join("MSVC");
    let newest = versioned_dirs(&tools).into_iter().next()?;
    for host in [tools_host, "Hostx86"] {
        let dir = newest.join("bin").join(host).join(tool_arch);
        if dir.join("cvtres.exe").exists() && dir.join("lib.exe").exists() {
            return Some(dir);
        }
    }
    None

}
