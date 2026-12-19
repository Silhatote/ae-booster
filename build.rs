//! Puts the icon, the version info and a manifest inside the Windows executable, and embeds the
//! pictures.
//!
//! The manifest asks for no elevation: everything the booster reads (the game folder, the list
//! of processes and the TCP table) is open to a normal user, and so is the folder it is installed
//! in. If that one isn't, just a second copy of the program asks for it.

/// The pictures embedded in the executable when present (otherwise the app paints a plain
/// gradient and uses no window icon). Generates `$OUT_DIR/art.rs`.
fn art() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("art.rs");
    let mut code = String::new();
    for (name, file) in [
        ("PAIR", "assets/pair.webp"),
        ("PAIR_STILL", "assets/pair_still.png"),
        ("SEA", "assets/sea.webp"),
        ("HERO", "assets/hero.webp"),
        ("STILL", "assets/still.png"),
        ("WAVE", "assets/wave.webp"),
        ("FOAM", "assets/foam.webp"),
        ("ICON", "assets/icon-256.png"),
    ] {
        println!("cargo:rerun-if-changed={file}");
        let path = std::path::Path::new(file);
        if path.exists() {
            let abs = path.canonicalize().unwrap();
            let abs = abs.to_string_lossy().replace('\\', "/").replace("//?/", "");
            code += &format!("pub const {name}: &[u8] = include_bytes!(\"{abs}\");\n");
        } else {
            code += &format!("pub const {name}: &[u8] = &[];\n");
        }
    }
    std::fs::write(out, code).unwrap();
}

fn main() {
    art();
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Windows' libraries come from Windows' folder only. The installer is opened from the
    // downloads, where another file could have one of their names.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        if std::path::Path::new("assets/icon.ico").exists() {
            res.set_icon("assets/icon.ico");
        }
        res.set("ProductName", "AE Booster")
            .set("FileDescription", "AE Booster")
            .set("CompanyName", "Oz Vessalius (@Silhatote)")
            .set(
                "LegalCopyright",
                "© 2026 Oz Vessalius (@Silhatote). MIT license.",
            )
            .set_manifest(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 and 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#,
            );
        if let Err(e) = res.compile() {
            println!("cargo:warning=no icon or manifest in the executable: {e}");
        }
    }
}
