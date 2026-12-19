//! Logging: every line to the debugger (which a kernel debugger sees as well) and, with
//! `--console`, to the console; errors and what the service and agent do with sessions and
//! adapters to the System event log too, under the service's name, where they can be read
//! without a debugger.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};

use windows_sys::Win32::System::{
    Console::{AttachConsole, ATTACH_PARENT_PROCESS},
    Diagnostics::Debug::OutputDebugStringW,
    EventLog::{RegisterEventSourceW, ReportEventW, EVENTLOG_ERROR_TYPE, EVENTLOG_INFORMATION_TYPE},
};

static CONSOLE: AtomicBool = AtomicBool::new(false);

/// The event source, as a handle (usize, which statics can hold); 0 when there is none.
static EVENT_SOURCE: OnceLock<usize> = OnceLock::new();

/// The event the message file of the INF's event source (EventCreate.exe) formats as its first
/// insertion string, as it does every id from 1 to 1000.
const EVENT_ID: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    /// An info worth keeping in the event log.
    Event,
    Error,
}

/// For a run from a command prompt: the program is a windows-subsystem one, so that the agent
/// the service starts opens no console window.
pub fn attach_console() {
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    CONSOLE.store(true, Ordering::Relaxed);
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn report_event(level: Level, message: &str) {
    let source = *EVENT_SOURCE.get_or_init(|| {
        let name = wide(crate::SERVICE_NAME);
        unsafe { RegisterEventSourceW(std::ptr::null(), name.as_ptr()) as usize }
    });
    if source == 0 {
        return;
    }

    let kind = if level == Level::Error { EVENTLOG_ERROR_TYPE } else { EVENTLOG_INFORMATION_TYPE };
    let text = wide(message);
    let strings = [text.as_ptr()];
    unsafe {
        ReportEventW(source as _, kind, 0, EVENT_ID, std::ptr::null_mut(), 1, 0, strings.as_ptr(), std::ptr::null());
    }
}

pub fn write(level: Level, args: std::fmt::Arguments) {
    let name = match level {
        Level::Info | Level::Event => "info",
        Level::Error => "error",
    };
    let message = format!("{args}");
    let line = format!("virtio_wddm_agent[{}]: {}: {}\n", std::process::id(), name, message);

    let wide_line = wide(&line);
    unsafe { OutputDebugStringW(wide_line.as_ptr()) };
    if CONSOLE.load(Ordering::Relaxed) {
        eprint!("{line}");
    }
    if level != Level::Info {
        report_event(level, &format!("[{}] {}", std::process::id(), message));
    }
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => { $crate::log::write($crate::log::Level::Info, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! log_event {
    ($($arg:tt)*) => { $crate::log::write($crate::log::Level::Event, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => { $crate::log::write($crate::log::Level::Error, format_args!($($arg)*)) };
}
