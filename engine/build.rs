//! Build the upstream, pinned, MIT-licensed T1Bridge SEP protocol for Windows.
//! Remove only Linux transport, locking and filesystem entry points from
//! temporary build copies. The original source tree is never edited.
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn cut(text: &mut String, start: &str, end: &str, replacement: &str) {
    assert_eq!(
        text.matches(start).count(),
        1,
        "source marker changed: {start}"
    );
    let from = text.find(start).unwrap();
    let to = from + text[from..].find(end).expect("upstream end marker changed");
    text.replace_range(from..to, replacement);
}
fn adapt(name: &str, mut src: String) -> String {
    match name {
        "sep_session" => {
            cut(
                &mut src,
                "static enum sep_urb_status urb_exchange(",
                "static int valid_transport_ops(",
                "",
            );
            cut(
                &mut src,
                "int sep_session_init(struct sep_session",
                "static int begin_deadline(",
                "",
            );
        }
        "sep_operation" => {
            cut(
                &mut src,
                "#include <errno.h>",
                "static _Thread_local",
                "#include <stdbool.h>\n#include <stdio.h>\n#include <string.h>\n",
            );
            cut(
                &mut src,
                "static int linux_monotonic_ms(",
                "static bool valid_ops(",
                "/* No fallback from the Windows operation callbacks. */\nstatic const struct sep_operation_ops linux_ops = {0};\n",
            );
            // No usbfs URB is ever allocated by the Windows transport.
            src = src.replace(
                "sep_urb_transport_abandon_after_close(&operation->transport);",
                "/* Windows I/O is drained by the session destroy callback. */",
            );
        }
        "sep_keybag" => {
            src = src.replace("#include <unistd.h>", "");
            // Return a fixed stage number on failure. Never print or forward a
            // diagnostic string, a response, a secret, or other device data.
            for name in ["context", "relay"] {
                let pattern = format!("if ({name}->report_failures)");
                assert!(src.contains(&pattern));
                src = src.replace(&pattern, &format!(
                    "if (result != SEP_OPERATION_OK) t1_keybag_stage = {name}->failure_stage;\n\t{pattern}"
                ));
            }
            src.insert_str(0, "_Thread_local const char *t1_keybag_stage;\n");
            cut(
                &mut src,
                "static int open_fixed_directory(",
                "static uint64_t load_u64_le(",
                "/* Linux fixed paths are deliberately unavailable here. */\nstatic const struct sep_keybag_store_ops fixed_store_ops = {0};\n",
            );
        }
        "test_sep_operation" => {
            // The one Linux flock integration test requires Linux file descriptors.
            cut(
                &mut src,
                "static void test_kernel_shared_lock_excludes_exclusive_owner(",
                "static void test_create_if_absent_rejects_existing_before_usb(",
                "",
            );
            src = src
                .replace("test_kernel_shared_lock_excludes_exclusive_owner();", "")
                .replace("#include <unistd.h>", "");
        }
        _ => (),
    }
    // The Rust host owns diagnostics. Keep vendor output out of an
    // elevated session and avoid passing FILE* between different C runtimes.
    if matches!(name, "sep_session" | "sep_operation" | "sep_keybag") {
        src=src.replace("#include <stdio.h>", "#include <stdio.h>\n#undef fprintf\nstatic inline void t1_notice(const char *format, ...) {(void)format;}\n#define fprintf(stream, ...) t1_notice(__VA_ARGS__)");
    }
    src
}
fn checked(cmd: &mut Command) {
    let exit = cmd
        .status()
        .expect("LLVM-MinGW needed. Set CC and AR as described in README.");
    assert!(exit.success(), "native build/test failed: {exit}");
}
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let upstream = Path::new("t1bridge/sep-probe");
    let clang = env::var_os("CC").unwrap_or("clang".into());
    let ar = env::var_os("AR").unwrap_or("llvm-ar".into());
    println!("cargo:rerun-if-changed=native");
    println!("cargo:rerun-if-changed={}", upstream.display());
    for key in ["CC", "AR", "T1_NATIVE_TESTS"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    assert_eq!(env::var("TARGET").unwrap(), "x86_64-pc-windows-gnu");
    let flags = |c: &mut Command| {
        c.args([
            "--target=x86_64-w64-windows-gnu",
            "-std=c17",
            "-O2",
            "-fno-emulated-tls",
            "-ffunction-sections",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-Inative",
            "-I",
        ])
        .arg(upstream);
    };
    let lib = out.join("libt1sep.a");
    let mut objects = Vec::new();
    let names = [
        "sep_crypto",
        "sep_relay",
        "sep_acm",
        "sep_keystore",
        "sep_session",
        "sep_operation",
        "sep_keybag",
        "win_session",
    ];
    for name in names {
        let local = out.join(format!("{name}.c"));
        let src = if name.starts_with("win_") {
            Path::new("native")
        } else {
            upstream
        }
        .join(format!("{name}.c"));
        fs::write(&local, adapt(name, fs::read_to_string(src).unwrap())).unwrap();
        let obj = out.join(format!("{name}.o"));
        let mut cc = Command::new(&clang);
        flags(&mut cc);
        checked(cc.arg("-c").arg(&local).arg("-o").arg(&obj));
        objects.push(obj);
    }
    checked(Command::new(ar).arg("rcs").arg(&lib).args(objects));
    if env::var("T1_NATIVE_TESTS").as_deref() == Ok("1") {
        for name in [
            "sep_crypto",
            "sep_relay",
            "sep_acm",
            "sep_keystore",
            "sep_session",
            "sep_operation",
        ] {
            let test = format!("test_{name}");
            let srcfile = upstream.join(format!("{test}.c"));
            let c = out.join(format!("{test}.c"));
            fs::write(&c, adapt(&test, fs::read_to_string(srcfile).unwrap())).unwrap();
            let exe = out.join(format!("{test}.exe"));
            let mut cc = Command::new(&clang);
            flags(&mut cc);
            checked(cc.arg(c).arg(&lib).arg("-lbcrypt").arg("-o").arg(&exe));
            checked(&mut Command::new(exe));
            println!("cargo:warning=Native test suite {test} passed");
        }
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=t1sep");
    println!("cargo:rustc-link-lib=bcrypt");
}
