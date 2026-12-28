//! Give each program its name, version and icon, and the app the right to ask for
//! administrator rights.
use std::{env, fs, path::PathBuf, process::Command};

/// `MANIFEST` is added for programs with a window. `level` is what Windows asks for.
fn manifest(level: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="{level}" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
      processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
  </windowsSettings></application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
  </application></compatibility>
</assembly>
"#
    )
}
fn resource(name: &str, what: &str, level: Option<&str>) -> String {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let slashes = |path: PathBuf| path.display().to_string().replace('\\', "/");
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let numbers = format!("{},0", version.replace('.', ","));
    let icon = slashes(env::current_dir().unwrap().join("../assets/app.ico"));
    let mut text = format!("1 ICON \"{icon}\"\n");
    if let Some(level) = level {
        let file = out.join(format!("{name}.manifest"));
        fs::write(&file, manifest(level)).unwrap();
        text += &format!("1 24 \"{}\"\n", slashes(file));
    }
    text += &format!(
        "1 VERSIONINFO\nFILEVERSION {numbers}\nPRODUCTVERSION {numbers}\nFILEOS 0x40004\n\
         FILETYPE 1\nBEGIN\nBLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"040904b0\"\nBEGIN\n\
         VALUE \"FileDescription\", \"{what}\"\nVALUE \"FileVersion\", \"{version}\"\n\
         VALUE \"InternalName\", \"{name}\"\nVALUE \"OriginalFilename\", \"{name}.exe\"\n\
         VALUE \"ProductName\", \"Fingerprint Sign-in for Boot Camp\"\n\
         VALUE \"ProductVersion\", \"{version}\"\nEND\nEND\nBLOCK \"VarFileInfo\"\nBEGIN\n\
         VALUE \"Translation\", 0x409, 1200\nEND\nEND\n"
    );
    let source = out.join(format!("{name}.rc"));
    let object = out.join(format!("{name}.res.o"));
    fs::write(&source, text).unwrap();
    let done = Command::new(env::var_os("WINDRES").unwrap_or("windres".into()))
        .arg("-i")
        .arg(&source)
        .args(["-O", "coff", "-o"])
        .arg(&object)
        .status()
        .expect("LLVM-MinGW needed. Build with tools\\Build.cmd.");
    assert!(done.success(), "windres failed for {name}");
    slashes(object)
}
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../assets/app.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    let app = "Fingerprint Sign-in for Boot Camp";
    for (name, what, level) in [
        ("FingerprintSignIn", app, Some("requireAdministrator")),
        ("T1LoginService", "Fingerprint Sign-in service", None),
        ("t1login", "Fingerprint Sign-in command line", None),
    ] {
        let object = resource(name, what, level);
        println!("cargo:rustc-link-arg-bin={name}={object}");
    }
    let demo = resource("demo", app, Some("asInvoker"));
    println!("cargo:rustc-link-arg-examples={demo}");
}
