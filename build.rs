// Embeds the icon, version info and application manifest into rtm.exe,
// statically links the VC++ runtime (keeping Windows' inbox Universal CRT dynamic),
// and restricts static DLL imports to System32 via /DEPENDENTLOADFLAG:0x800.
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    configure_windows_runtime();

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set("ProductName", "Rust Task Manager");
    res.set("FileDescription", "Rust Task Manager");
    res.set("InternalName", "rtm.exe");
    res.set("OriginalFilename", "rtm.exe");
    // Complete version information: security tools and the Windows "Details" tab show these,
    // and a program that says nothing about itself looks like it has something to hide.
    res.set("CompanyName", "Rust Task Manager contributors");
    res.set(
        "LegalCopyright",
        "Copyright (c) Rust Task Manager contributors. MIT License.",
    );
    res.set(
        "Comments",
        "Open-source replacement for Windows Task Manager. Source: see the project page.",
    );
    // asInvoker: start without a UAC prompt; the app offers "Restart as administrator".
    let version = format!(
        "{}.{}.{}.0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    );
    let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <assemblyIdentity type="win32" name="RustTaskManager" version="@VERSION@" processorArchitecture="*"/>
  <description>Rust Task Manager</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 and Windows 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <!-- Windows 8.1 -->
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <!-- Windows 8 -->
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
    </application>
  </compatibility>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
                        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </asmv3:windowsSettings>
  </asmv3:application>
</assembly>"#
        .replace("@VERSION@", &version);
    res.set_manifest(&manifest);
    if let Err(e) = res.compile() {
        // Don't fail the build if no resource compiler is installed; the app still works,
        // it just has no embedded icon/manifest.
        println!("cargo:warning=could not embed Windows resources: {e}");
    }
}

/// Statically links the VC++ runtime (`libcmt.lib` + `libvcruntime.lib`) while keeping Windows'
/// inbox Universal CRT (`ucrt.lib`) dynamic, so `rtm.exe` starts on fresh Windows / LTSC / Server
/// / Sandbox installs without requiring the Visual C++ Redistributable (`VCRUNTIME140.dll`).
///
/// Adapted from `static_vcruntime` / Argus `build-support/windows-runtime.rs`.
fn configure_windows_runtime() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    override_msvcrt_lib();
    for lib in [
        "libvcruntimed.lib",
        "vcruntime.lib",
        "vcruntimed.lib",
        "libcmtd.lib",
        "msvcrt.lib",
        "msvcrtd.lib",
        "libucrt.lib",
        "libucrtd.lib",
    ] {
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:{lib}");
    }
    for lib in ["libcmt.lib", "libvcruntime.lib", "ucrt.lib"] {
        println!("cargo:rustc-link-arg=/DEFAULTLIB:{lib}");
    }
    // LOAD_LIBRARY_SEARCH_SYSTEM32 for statically imported system DLLs (dxgi.dll, dwmapi.dll,
    // pdh.dll, version.dll, winhttp.dll, dbghelp.dll, opengl32.dll, etc.). Prevents a stray or
    // mismatched DLL in Downloads or the portable directory from breaking startup or hijacking
    // an elevated launch.
    println!("cargo:rustc-link-arg=/DEPENDENTLOADFLAG:0x800");
}

/// Rust's MSVC toolchain always passes `msvcrt.lib`; an empty COFF object in `OUT_DIR` satisfies
/// the linker so `libcmt.lib` + `libvcruntime.lib` + `ucrt.lib` take over cleanly.
fn override_msvcrt_lib() {
    let machine: &[u8] = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => &[0x64, 0x86],
        Ok("aarch64") => &[0x64, 0xAA],
        Ok("x86") => &[0x4C, 0x01],
        _ => return,
    };
    let empty_object: &[u8] = &[
        1, 0, 94, 3, 96, 98, 60, 0, 0, 0, 1, 0, 0, 0, 0, 0, 132, 1, 46, 100, 114, 101, 99, 116,
        118, 101, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 60, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 10, 16, 0, 46, 100, 114, 101, 99, 116, 118, 101, 0, 0, 0, 0, 1, 0, 0, 0, 3, 0, 4, 0,
        0, 0,
    ];
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR is set for build scripts");
    let lib = Path::new(&out_dir).join("msvcrt.lib");
    std::fs::write(&lib, [machine, empty_object].concat()).expect("write msvcrt.lib");
    println!("cargo:rustc-link-search=native={out_dir}");
}
