//! T1 background service. It runs as LocalSystem and reads the built-in Touch
//! ID sensor when the Windows sign-in screen or an administrator asks for it.
//! A recognized finger releases the stored Windows password once, and only to
//! the sign-in screen. Ordinary programs cannot ask it for anything.
pub mod account;
pub mod app;
pub mod bar;
pub mod check;
pub mod copies;
pub mod diagnose;
pub mod enroll;
pub mod guard;
pub mod host;
pub mod manage;
mod old;
pub mod owner;
pub mod passwords;
pub mod people;
pub mod pipe;
pub mod policy;
pub mod scm;
pub mod setup;
pub mod signin;
pub mod sys;
pub mod tile;
#[cfg(test)]
mod tile_test;
pub mod verdict;
pub mod window;
pub mod wire;

pub const SERVICE: &str = "T1WinBridge";
pub const PIPE: &str = r"\\.\pipe\T1WinBridge.Control";
pub const SIGN_IN_PIPE: &str = r"\\.\pipe\T1WinBridge.SignIn";
