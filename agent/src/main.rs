//! The display agent of the VirtIO GPU driver.
//!
//! The host asks the driver for a desktop size with a display event (QEMU when its window is
//! resized). Only a program in the console session can set the desktop's mode, so this one runs
//! there, and sets the mode each time the host asks for a new size:
//!
//! - started by the service control manager, it is the service: it runs itself in the console
//!   session as LocalSystem, from the logon screen on, and again in the new console session when
//!   it changes;
//! - with `--session`, it is that agent (session.rs);
//! - with `--console`, it is the same agent in the caller's session, logging to the console.

#![windows_subsystem = "windows"]

#[path = "../../gpu-wddm/src/display_uapi.rs"]
#[allow(dead_code)]
mod display_uapi;
mod log;
mod service;
mod session;
mod state;

use std::process::ExitCode;

/// The service's name, as the driver's INF installs it.
pub const SERVICE_NAME: &str = "VirtioGpuAgent";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => service::run_dispatcher(),
        Some("--session") => session::run(),
        Some("--console") => {
            log::attach_console();
            session::run()
        },
        Some(_) => {
            log::attach_console();
            log_error!("usage: virtio_wddm_agent [--session | --console]");
            ExitCode::FAILURE
        },
    }
}
