//! The service: keeps one agent running in the console session.
//!
//! The agent runs as LocalSystem, as the service does, so that it can set the mode at the logon
//! and lock screens too, but with every privilege but SeChangeNotifyPrivilege removed: it needs
//! none to set the display configuration. It is in a job of its own, which kills it when the
//! service goes, however that happens.

use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    process::ExitCode,
    ptr::{null, null_mut},
    sync::OnceLock,
    time::{Duration, Instant},
};

use windows_sys::{
    core::PWSTR,
    Win32::{
        Foundation::*,
        Security::*,
        System::{
            JobObjects::*,
            LibraryLoader::GetModuleFileNameW,
            RemoteDesktop::WTSGetActiveConsoleSessionId,
            Services::*,
            Threading::*,
        },
    },
};

use crate::{log_error, log_event, SERVICE_NAME};

/// No console session, while one is being connected.
const NO_SESSION: u32 = 0xFFFF_FFFF;

/// How long the service waits before it starts an agent which exited again, at first and at most.
const RESTART_DELAY: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));

/// An agent which ran this long before it exited is started again after the shortest delay.
const STABLE_RUN: Duration = Duration::from_secs(60);

struct Service {
    status: SERVICE_STATUS_HANDLE,
    stop: HANDLE,
    session_changed: HANDLE,
}

// Handles, which any thread may use
unsafe impl Send for Service {}
unsafe impl Sync for Service {}

static SERVICE: OnceLock<Service> = OnceLock::new();

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn run_dispatcher() -> ExitCode {
    let name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_ptr() as PWSTR, lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: null_mut(), lpServiceProc: None },
    ];

    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        let error = unsafe { GetLastError() };
        crate::log::attach_console();
        log_error!("not started as a service (error {}): --console runs the agent in this session", error);
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn report(state: SERVICE_STATUS_CURRENT_STATE) {
    let Some(service) = SERVICE.get() else {
        return;
    };

    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
        } else {
            0
        },
        dwWin32ExitCode: NO_ERROR,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_STOP_PENDING { 10_000 } else { 0 },
    };
    unsafe { SetServiceStatus(service.status, &status) };
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name = wide(SERVICE_NAME);
    let status = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control_handler), null()) };
    if status.is_null() {
        log_error!("failed to register the service control handler: {}", unsafe { GetLastError() });
        return;
    }

    let stop = unsafe { CreateEventW(null(), TRUE, FALSE, null()) };
    let session_changed = unsafe { CreateEventW(null(), FALSE, FALSE, null()) };
    let _ = SERVICE.set(Service { status, stop, session_changed });
    if stop.is_null() || session_changed.is_null() {
        log_error!("failed to create the service's events: {}", unsafe { GetLastError() });
        report(SERVICE_STOPPED);
        return;
    }

    report(SERVICE_RUNNING);
    log_event!("service running");
    supervise(stop, session_changed);
    log_event!("service stopped");
    report(SERVICE_STOPPED);
}

unsafe extern "system" fn control_handler(control: u32, _event_type: u32, _data: *mut c_void, _context: *mut c_void) -> u32 {
    let Some(service) = SERVICE.get() else {
        return ERROR_CALL_NOT_IMPLEMENTED;
    };

    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING);
            unsafe { SetEvent(service.stop) };
            NO_ERROR
        },
        SERVICE_CONTROL_SESSIONCHANGE => {
            unsafe { SetEvent(service.session_changed) };
            NO_ERROR
        },
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

/// An agent and its job: a job's processes are all in the session of the first, so each agent
/// has its own, and closing it kills the agent.
struct Agent {
    process: OwnedHandle,
    _job: OwnedHandle,
    session: u32,
    started: Instant,
}

impl Agent {
    fn terminate(self) {
        unsafe {
            TerminateProcess(self.process.0, 0);
            WaitForSingleObject(self.process.0, 5_000);
        }
    }
}

fn supervise(stop: HANDLE, session_changed: HANDLE) {
    let mut agent: Option<Agent> = None;
    let mut delay = RESTART_DELAY.0;
    let mut start_at = Instant::now();

    loop {
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        // NO_SESSION comes between two sessions: the agent waits to see which
        if let Some(running) = agent.take_if(|a| console != NO_SESSION && a.session != console) {
            log_event!("console session {} -> {}: stopping the agent", running.session, console);
            running.terminate();
            delay = RESTART_DELAY.0;
            start_at = Instant::now();
        }

        if agent.is_none() && console != NO_SESSION && Instant::now() >= start_at {
            match spawn(console) {
                Ok(started) => {
                    log_event!("agent {} started in session {}", unsafe { GetProcessId(started.process.0) }, console);
                    agent = Some(started);
                },
                Err(e) => {
                    log_error!("failed to start the agent in session {}: {}", console, e);
                    start_at = Instant::now() + delay;
                    delay = (delay * 2).min(RESTART_DELAY.1);
                },
            }
        }

        let mut handles = vec![stop, session_changed];
        if let Some(agent) = &agent {
            handles.push(agent.process.0);
        }
        let timeout = if agent.is_none() && console != NO_SESSION {
            start_at.saturating_duration_since(Instant::now()).as_millis().max(1) as u32
        } else {
            INFINITE
        };

        match unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), FALSE, timeout) } {
            WAIT_OBJECT_0 => break,
            r if r == WAIT_OBJECT_0 + 2 => {
                let exited = agent.take().unwrap();
                let mut code = 0u32;
                unsafe { GetExitCodeProcess(exited.process.0, &mut code) };
                log_error!("the agent exited ({:#x})", code);
                if exited.started.elapsed() >= STABLE_RUN {
                    delay = RESTART_DELAY.0;
                }
                start_at = Instant::now() + delay;
                delay = (delay * 2).min(RESTART_DELAY.1);
            },
            WAIT_FAILED => {
                log_error!("failed to wait: {}", unsafe { GetLastError() });
                break;
            },
            _ => {},
        }
    }

    if let Some(agent) = agent {
        agent.terminate();
    }
}

fn new_job() -> Result<HANDLE, u32> {
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(GetLastError());
        }

        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        if SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits as *const _ as *const c_void, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) == 0 {
            let error = GetLastError();
            CloseHandle(job);
            return Err(error);
        }

        Ok(job)
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn last_error<T>() -> Result<T, u32> {
    Err(unsafe { GetLastError() })
}

/// The service's own token without its privileges, in `session`.
fn agent_token(session: u32) -> Result<OwnedHandle, u32> {
    unsafe {
        let mut own = OwnedHandle(null_mut());
        // The restricted token's handle has the access of this one: SetTokenInformation needs
        // TOKEN_ADJUST_SESSIONID, CreateProcessAsUserW the rest
        let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID;
        if OpenProcessToken(GetCurrentProcess(), access, &mut own.0) == 0 {
            return last_error();
        }

        let mut restricted = OwnedHandle(null_mut());
        if CreateRestrictedToken(own.0, DISABLE_MAX_PRIVILEGE, 0, null(), 0, null(), 0, null(), &mut restricted.0) == 0 {
            return last_error();
        }

        if SetTokenInformation(restricted.0, TokenSessionId, &session as *const u32 as *const c_void, size_of::<u32>() as u32) == 0 {
            return last_error();
        }

        Ok(restricted)
    }
}

fn spawn(session: u32) -> Result<Agent, u32> {
    let token = agent_token(session)?;
    let job = OwnedHandle(new_job()?);

    let mut path = vec![0u16; 32_768];
    let len = unsafe { GetModuleFileNameW(null_mut(), path.as_mut_ptr(), path.len() as u32) } as usize;
    if len == 0 || len >= path.len() {
        return last_error();
    }
    path.truncate(len);
    let exe = String::from_utf16_lossy(&path);

    let application = wide(&exe);
    let mut command_line = wide(&format!("\"{exe}\" --session"));
    let mut desktop = wide("winsta0\\default");

    unsafe {
        let mut startup: STARTUPINFOW = zeroed();
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop.as_mut_ptr();

        let mut info: PROCESS_INFORMATION = zeroed();
        if CreateProcessAsUserW(token.0, application.as_ptr(), command_line.as_mut_ptr(), null(), null(), FALSE,
                                CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, null(), null(),
                                &startup, &mut info) == 0 {
            return last_error();
        }

        let thread = OwnedHandle(info.hThread);
        if AssignProcessToJobObject(job.0, info.hProcess) == 0 {
            let error = GetLastError();
            TerminateProcess(info.hProcess, 0);
            CloseHandle(info.hProcess);
            return Err(error);
        }
        ResumeThread(thread.0);

        Ok(Agent { process: OwnedHandle(info.hProcess), _job: job, session, started: Instant::now() })
    }
}
