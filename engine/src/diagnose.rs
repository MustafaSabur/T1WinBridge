//! A snapshot of the checks before a driver change. Never claim the T1, switch
//! USB modes, open sensor endpoints or try to put anything back.
use crate::{
    binding,
    descriptor::Configuration,
    device_key::{Key, Selection},
    home::{self, Home},
    hub::Map,
    pnp::{self, BOOT_DRIVERS, Bridge, Child, T1Model},
    trial,
    winusb::FUNCTIONS,
};

fn check(home: Option<Home>, matches: impl FnOnce(Home) -> bool) -> &'static str {
    match home {
        None => "expected mode unknown",
        Some(h) if matches(h) => "OK",
        Some(_) => "MISMATCH",
    }
}

fn interfaces(lines: &mut Vec<String>, home: Option<Home>, children: &[Child]) {
    let result = check(home, |h| trial::children_ok(h, children));
    lines.push(format!("Interface check: {result}"));
    let expected = match home {
        Some(Home::BootCamp) => BOOT_DRIVERS.map(|(n, driver)| format!("MI_{n:02X} {driver}")),
        Some(Home::Full) => FUNCTIONS.map(|f| format!("MI_{:02X}", f as u8)),
        None => return list_children(lines, children),
    };
    let rule = if home == Some(Home::BootCamp) {
        "only, problem 0 or disabled camera (MI_00 problem 22)"
    } else {
        "required"
    };
    lines.push(format!("  Expected ({rule}): {}", expected.join(", ")));
    list_children(lines, children);
}

fn list_children(lines: &mut Vec<String>, children: &[Child]) {
    if children.is_empty() {
        lines.push("  No interfaces found".into());
    }
    for child in children {
        // Device instance paths and arbitrary third-party service names stay private.
        let driver = ["usbvideo", "hidusb", "WinUSB", "UsbNcm", "unbound"]
            .into_iter()
            .find(|name| child.service.eq_ignore_ascii_case(name))
            .unwrap_or("other");
        lines.push(format!(
            "  MI_{:02X} {driver}, problem {}",
            child.number, child.error
        ));
    }
}

// Include only interface numbers, USB classes and endpoints for an unfamiliar
// configuration. Never include string descriptors or network addresses.
fn layout(config: &Configuration) -> String {
    let mut line = format!("  Config {} (index {}):", config.value, config.index);
    for ((number, alt), function) in config.alts.iter().take(16) {
        let [class, sub, protocol] = function.kind;
        line += &format!(" {number:02X}.{alt}={class:02X}/{sub:02X}/{protocol:02X}");
        for (address, kind) in &function.endpoints {
            line += &format!(",{address:02X}:{kind}");
        }
    }
    if config.alts.len() > 16 {
        line += " ...";
    }
    line
}

fn snapshot(lines: &mut Vec<String>, home: Option<Home>, t1: &Bridge) {
    // Unlike the actual driver check, keep going after a mismatch.
    let mut details = Vec::new();
    let map = Map::inspect(t1, |active, configs| {
        details.push(format!("  Active configuration: {active}"));
        details.extend(configs.iter().map(layout));
    });
    match map {
        Ok(map) => lines.push(format!(
            "USB configuration: {} ({})",
            map.active,
            check(home, |h| h.mode() == map.active)
        )),
        Err(reason) => {
            lines.push(format!("USB layout check failed: {reason}"));
            lines.extend(details);
        }
    }
    match t1.children() {
        Ok(children) => interfaces(lines, home, &children),
        Err(_) => lines.push("Interface check: unavailable".into()),
    }
    match Key::hardware(t1.node, false).and_then(|key| key.selection()) {
        Ok(selection) => {
            let name = match selection {
                Selection::Default => "Windows default",
                Selection::Ours => "full mode",
                Selection::Foreign => "other setting",
            };
            lines.push(format!(
                "USB registry setting: {name} ({})",
                check(home, |h| h.fits(selection))
            ));
        }
        Err(_) => lines.push("USB registry setting: unavailable".into()),
    }
    let pending = match pnp::restart_pending(t1.node) {
        Ok(true) => "yes",
        Ok(false) => "no",
        Err(_) => "unknown",
    };
    lines.push(format!("T1 restart pending: {pending}"));
}

pub fn report() -> Vec<String> {
    let mut lines = vec![if trial::elevated() {
        "Administrator: yes".into()
    } else {
        "Administrator: no (run as administrator for a more complete report)".into()
    }];
    match pnp::require_model() {
        Ok(T1Model::Tested) => lines.push("Model: MacBookPro13,3".into()),
        Ok(T1Model::Experimental(model)) => lines.push(format!("Model: {model} (experimental)")),
        Err(_) => {
            lines.push("Model: unsupported or unavailable. T1 checks skipped.".into());
            return lines;
        }
    }
    let home = home::read();
    lines.push(match home {
        Some(mode) => format!(
            "Expected idle mode: {mode:?} (configuration {})",
            mode.mode()
        ),
        None => "Expected idle mode: unreadable or unknown".into(),
    });
    lines.push(match binding::links() {
        Ok(links) => format!(
            "Recorded driver links: {} T1WinBridge, {} incomplete, {} other WinUSB",
            links.ours, links.marks, links.foreign
        ),
        Err(_) => "Recorded driver links: unavailable".into(),
    });
    match Bridge::find() {
        Err(_) => lines.push("T1 composite or parent USB hub missing or unhealthy".into()),
        Ok(original) => match trial::current(&original) {
            Err(_) => lines.push("T1 USB path changed or became unavailable".into()),
            Ok(t1) => {
                lines.push("T1 composite and USB path: OK".into());
                snapshot(&mut lines, home, &t1);
            }
        },
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child(number: u8, service: &str, error: u32) -> Child {
        Child {
            number,
            service: service.into(),
            error,
            id: "private instance".into(),
        }
    }

    #[test]
    fn unfamiliar_layout_shows_usb_types_but_omits_string_indices() {
        let config = Configuration::parse(
            0,
            &[
                9, 2, 25, 0, 1, 1, 123, 128, 50, 9, 4, 3, 0, 1, 3, 0, 1, 124, 7, 5, 0x85, 3, 8, 0,
                1,
            ],
        )
        .unwrap();
        assert_eq!(layout(&config), "  Config 1 (index 0): 03.0=03/00/01,85:3");
    }

    #[test]
    fn boot_camp_allows_a_disabled_camera_but_still_checks_its_driver() {
        let mut children = [
            child(0, "usbvideo", 0),
            child(2, "HidUsb", 0),
            child(3, "hidusb", 0),
        ];
        let mut lines = Vec::new();
        interfaces(&mut lines, Some(Home::BootCamp), &children);
        assert_eq!(lines[0], "Interface check: OK");
        assert!(lines.join("\n").contains("MI_02 hidusb, problem 0"));
        children[0] = child(0, "UsbVideo", 22);
        lines.clear();
        interfaces(&mut lines, Some(Home::BootCamp), &children);
        assert_eq!(lines[0], "Interface check: OK");
        assert!(lines[1].contains("disabled camera"));
        assert!(lines[2].contains("MI_00 usbvideo, problem 22"));
        children[0] = child(0, "private driver", 28);
        lines.clear();
        interfaces(&mut lines, Some(Home::BootCamp), &children);
        assert_eq!(lines[0], "Interface check: MISMATCH");
        assert!(lines.join("\n").contains("MI_00 other, problem 28"));
        assert!(!lines.join("\n").contains("private"));
    }

    #[test]
    fn full_mode_checks_presence_and_unknown_mode_never_passes() {
        let children = FUNCTIONS.map(|f| child(f as u8, "WinUSB", 0));
        let mut lines = Vec::new();
        interfaces(&mut lines, Some(Home::Full), &children);
        assert_eq!(lines[0], "Interface check: OK");
        lines.clear();
        interfaces(&mut lines, Some(Home::Full), &children[..2]);
        assert_eq!(lines[0], "Interface check: MISMATCH");
        assert!(lines[1].contains("MI_07"));
        assert_eq!(check(None, |_| true), "expected mode unknown");
        assert_eq!(
            check(Some(Home::BootCamp), |h| h.fits(Selection::Foreign)),
            "MISMATCH"
        );
    }
}
