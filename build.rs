//! Stamps the git commit into the build, for the version shown in Settings
//! and About (package version plus commit). Without git (a source archive) there's none.
//!
//! On Windows it also puts the icon and the version into the .exe, for
//! File Explorer, the taskbar and the file's Properties.

use std::process::Command;

fn main() {
    let commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=PLAKKARD_COMMIT={commit}");
    // A new commit or a branch switch changes these.
    for path in [".git/HEAD", ".git/refs/heads", ".git/packed-refs"] {
        println!("cargo:rerun-if-changed={path}");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

#[cfg(windows)]
fn windows_resources() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico")
        .set("ProductName", "Plakkard")
        .set("FileDescription", "Plakkard")
        .set("CompanyName", "Plakkard")
        // ASCII only: rc.exe reads the generated script in the ANSI code page.
        .set(
            "LegalCopyright",
            "Open-source licenses: Help > About Plakkard",
        )
        .set("OriginalFilename", "plakkard.exe")
        .set("InternalName", "plakkard");
    if let Err(e) = res.compile() {
        // Without the Windows SDK's resource compiler the app still builds;
        // it only lacks its icon in File Explorer.
        println!("cargo:warning=couldn't add the icon and version to the .exe: {e}");
    }
}

/// Cross-compiling for Windows from elsewhere: no resource compiler, so the
/// .exe goes without its icon (the window still has one, see `app::icon`).
#[cfg(not(windows))]
fn windows_resources() {}
