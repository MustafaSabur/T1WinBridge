#![windows_subsystem = "windows"]
use t1winbridge::{bar, scm};

fn main() -> std::process::ExitCode {
    if std::env::args().nth(1).as_deref() == Some(bar::WORD) {
        return bar::run().into();
    }
    // Started by hand, it does nothing at all.
    if scm::dispatch() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
