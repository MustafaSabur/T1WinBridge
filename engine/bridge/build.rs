use std::{env, fs, path::PathBuf};
fn main() {
    let source = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../t1bridge/crates/t1-bridge/src");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed={}", source.display());
    let mut list = String::new();
    for line in fs::read_to_string(source.join("lib.rs")).unwrap().lines() {
        let Some(name) = line
            .strip_prefix("pub mod ")
            .and_then(|v| v.strip_suffix(';'))
        else {
            continue;
        };
        assert!(name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        let mut path = source.join(format!("{name}.rs"));
        if name == "live_operation" {
            let code = fs::read_to_string(&path).unwrap();
            let marker = "    fn new(transport: SessionBiometricTransport<'a, S, I>, readiness: R) -> Self {";
            assert_eq!(
                code.matches(marker).count(),
                1,
                "review changed adapter API"
            );
            path = out.join("live_operation.rs");
            fs::write(
                &path,
                code.replace(marker, &marker.replacen("fn new", "pub fn new", 1)),
            )
            .unwrap();
        }
        list.push_str(&format!("#[path = {path:?}] pub mod {name};\n"));
    }
    fs::write(out.join("modules.rs"), list).unwrap();
}
