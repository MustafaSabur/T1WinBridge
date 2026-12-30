//! Support report for the CLI. Never copy a log line, registry string or service
//! error into the output. The installed service may be older than this command.
use crate::{guard::Guard, owner, scm, sys, wire::Command};

fn code(text: &str) -> Option<u32> {
    let digits = text.strip_prefix("0x")?.strip_suffix('.')?;
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

fn describe(status: u32) -> String {
    let reason = match status {
        0x4000_0004 => Some("could not find a healthy T1 and USB hub"),
        0x4000_0005 => Some("T1 failed the idle checks before any USB change"),
        _ => t1_windows::trial::idle_reason(status),
    };
    match reason {
        Some(words) => format!("0x{status:08X} ({})", words.trim_end_matches('.')),
        None => format!("0x{status:08X}"),
    }
}

// owner::keep writes date, time, operation, code and an optional trace.
fn last_change(record: &str) -> Option<String> {
    let mut fields = record.split_ascii_whitespace().skip(2);
    let operation = match fields.next()? {
        "link" => "link",
        "unlink" => "unlink",
        _ => return None,
    };
    let status = code(fields.next()?)?;
    Some(format!("{operation} {}", describe(status)))
}

fn last_result(log: &str) -> Option<u32> {
    log.lines()
        .rev()
        .find_map(|line| code(line.rsplit_once(" Code ")?.1))
}

pub fn report() -> String {
    let mut lines = vec![
        format!(
            "T1WinBridge {} diagnostics (read-only)",
            env!("CARGO_PKG_VERSION")
        ),
        format!(
            "Windows build: {}",
            sys::windows_build().as_deref().unwrap_or("unknown")
        ),
    ];
    lines.extend(t1_windows::diagnose::report());
    lines.push(format!(
        "Last driver change attempt: {}",
        sys::last_linking()
            .as_deref()
            .and_then(last_change)
            .as_deref()
            .unwrap_or("none recorded or unavailable")
    ));
    if scm::running().is_some() {
        lines.push("Service: running".into());
        let blocked = match sys::guard() {
            None => "unknown",
            saved if Guard::restore(saved).blocked() => "yes",
            _ => "no",
        };
        lines.push(format!("Sensor blocked until shutdown: {blocked}"));
        let result = match owner::ask(Command::Results) {
            Ok(log) => last_result(&log).map_or_else(|| "none recorded".into(), describe),
            Err(_) => "unavailable".into(),
        };
        lines.push(format!("Last sensor result: {result}"));
    } else {
        lines.push("Service: stopped, missing or unavailable".into());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_operation_and_numeric_code_leave_the_record() {
        assert_eq!(
            last_change("2026-12-27 21:40:00.001 link 0x40000005. private trace").unwrap(),
            "link 0x40000005 (T1 failed the idle checks before any USB change)"
        );
        assert_eq!(
            last_change("date time unlink 0x00000000.").unwrap(),
            "unlink 0x00000000"
        );
        let link = last_change("date time link 0x40060005. private driver name").unwrap();
        assert!(link.starts_with("link 0x40060005") && link.contains("MI_00"));
        assert!(!link.contains("private"));
        assert_eq!(describe(0x40ff_0005), "0x40FF0005");
        assert_eq!(describe(0x5206_0005), "0x52060005");
        assert!(last_change("date time secret 0x40000005.").is_none());
        for malformed in [
            "0x4000005.",
            "0x40000005.secret",
            "0x+1234567.",
            "0xusername.",
        ] {
            assert!(last_change(&format!("date time link {malformed}")).is_none());
        }
    }

    #[test]
    fn the_last_finished_sensor_job_is_distinct_from_timing_and_sign_in_lines() {
        let log = "first Code 0x12345678.\r\nsecond Code 0x50ABCDEF.\r\nTime in milliseconds: 9.\r\nWindows refused (0x12345678).";
        assert_eq!(last_result(log), Some(0x50ab_cdef));
        assert_eq!(last_result("no results yet"), None);
    }
}
