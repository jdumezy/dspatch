use crate::{
    scheduler::*,
    service::{self, Request},
};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::OsString,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::Command,
    sync::atomic::{AtomicI32, Ordering},
    thread,
    time::{Duration, Instant},
};

static SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn interrupted(signal: i32) {
    SIGNAL.store(signal, Ordering::Relaxed);
}

pub fn signal_group(pid: i32, sig: i32) -> bool {
    pid > 1 && unsafe { libc::kill(-pid, sig) == 0 }
}

pub fn cleanup(pid: i32) {
    if !signal_group(pid, libc::SIGTERM) {
        return;
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if !signal_group(pid, 0) {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    signal_group(pid, libc::SIGKILL);
}

struct Foreground(i32);
impl Foreground {
    fn handoff(pid: i32) -> Self {
        unsafe {
            let previous = libc::tcgetpgrp(0);
            if previous > 0 && previous == libc::getpgrp() && libc::tcsetpgrp(0, pid) == 0 {
                return Self(previous);
            }
        }
        Self(-1)
    }
}
impl Drop for Foreground {
    fn drop(&mut self) {
        if self.0 > 0 {
            unsafe {
                libc::tcsetpgrp(0, self.0);
            }
        }
    }
}

// Execution starts after process group registration.
pub fn gate(fd: i32, argv: Vec<OsString>) -> Result<i32> {
    ensure!(fd >= 3, "Missing launch descriptor");
    let mut pipe = unsafe { UnixStream::from_raw_fd(fd) };
    let mut byte = [0];
    pipe.set_read_timeout(Some(REGISTRATION))?;
    pipe.read_exact(&mut byte)?;
    ensure!(byte == [1], "Invalid grant");
    let id = env::var("DSPATCH_JOB_ID")?.parse()?;
    service::request(&mut service::connect(false)?, Request::Launch { id })?;
    pipe.write_all(&[1])?;
    drop(pipe);
    unsafe {
        libc::signal(libc::SIGTTOU, libc::SIG_DFL);
    }
    let error = Command::new(&argv[0]).args(&argv[1..]).exec();
    eprintln!("dspatch: {}: {error}", argv[0].to_string_lossy());
    Ok(if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

// Wait for process exit, broker loss or the local deadline.
fn supervise(
    child: &mut std::process::Child,
    socket: i32,
    deadline: Instant,
) -> Result<Option<i32>> {
    let queue = unsafe { libc::kqueue() };
    ensure!(queue >= 0, "Cannot monitor child");
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    let event = |ident, filter, fflags| libc::kevent {
        ident,
        filter,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let changes = [
        event(child.id() as usize, libc::EVFILT_PROC, libc::NOTE_EXIT),
        event(socket as usize, libc::EVFILT_READ, 0),
    ];
    let mut count = 2;
    loop {
        let signal = SIGNAL.load(Ordering::Relaxed);
        if signal != 0 {
            signal_group(child.id() as i32, signal);
            return Ok(Some(128 + signal));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        if let Some(status) = child.try_wait()? {
            return Ok(Some(
                status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)),
            ));
        }
        let left = (deadline - now).min(Duration::from_secs(1));
        let timeout = libc::timespec {
            tv_sec: left.as_secs() as _,
            tv_nsec: left.subsec_nanos() as _,
        };
        let mut result = std::mem::MaybeUninit::<libc::kevent>::uninit();
        let n = unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                changes.as_ptr(),
                count,
                result.as_mut_ptr(),
                1,
                &timeout,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        count = 0;
        if n > 0 {
            let event = unsafe { result.assume_init() };
            ensure!(event.filter != libc::EVFILT_READ, "Scheduler disconnected");
            if event.flags & libc::EV_ERROR != 0 {
                ensure!(event.data == libc::ESRCH as isize, "Cannot monitor process");
            }
        }
    }
}

fn prepare(
    mut argv: Vec<OsString>,
    g: Grant,
    id: u64,
    bench: bool,
    explicit_cpu: bool,
    gate: Option<i32>,
) -> Result<Command> {
    let tool = Path::new(&argv[0])
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let limited = !g.boost || explicit_cpu;
    let n = g.cpu.to_string();
    if limited
        && matches!(tool.as_ref(), "ninja" | "make" | "gmake" | "xcodebuild")
        && !argv.iter().skip(1).any(|s| {
            s.to_string_lossy().starts_with("-j") || s.to_string_lossy().starts_with("--jobs")
        })
    {
        let option = if tool == "xcodebuild" { "-jobs" } else { "-j" };
        argv.splice(1..1, [OsString::from(option), OsString::from(&n)]);
    }
    if g.quiet && gate.is_some() {
        argv.splice(
            ..0,
            ["/usr/sbin/taskpolicy", "-c", "utility"].map(OsString::from),
        );
    }
    let mut cmd = if let Some(fd) = gate {
        let mut cmd = Command::new(env::current_exe()?);
        cmd.process_group(0)
            .arg("__exec")
            .arg(fd.to_string())
            .arg("--")
            .args(argv);
        cmd
    } else {
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]);
        cmd
    };
    cmd.env("DSPATCH_JOB_ID", id.to_string())
        .env("DSPATCH_MODE", if bench { "bench" } else { "run" })
        .env("DSPATCH_CPU", g.cpu.to_string())
        .env("DSPATCH_MEMORY_GIB", g.memory.to_string())
        .env("DSPATCH_GPU", if g.gpu { "1" } else { "0" });
    if limited {
        for key in [
            "CARGO_BUILD_JOBS",
            "CMAKE_BUILD_PARALLEL_LEVEL",
            "RAYON_NUM_THREADS",
            "RUST_TEST_THREADS",
            "OMP_NUM_THREADS",
            "OPENBLAS_NUM_THREADS",
            "MKL_NUM_THREADS",
            "VECLIB_MAXIMUM_THREADS",
            "GOMAXPROCS",
            "NUMEXPR_NUM_THREADS",
            "UV_CONCURRENT_BUILDS",
        ] {
            cmd.env(key, &n);
        }
    }
    Ok(cmd)
}

pub fn run(spec: Spec, argv: Vec<OsString>) -> Result<i32> {
    unsafe {
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
            libc::signal(sig, interrupted as *const () as libc::sighandler_t);
        }
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
    }
    let bench = spec.bench;
    let explicit_cpu = spec.cpu.is_some();
    let mut s = service::connect(true)?;
    let mut r = service::request(&mut s, Request::Submit { spec })?;
    let id = r["id"].as_u64().context("Missing job id")?;
    if r["inherited"] == true {
        let grant = serde_json::from_value(r["grant"].clone())?;
        let mut cmd = prepare(
            argv,
            grant,
            id,
            r["bench"] == true,
            r["limit"] == true,
            None,
        )?;
        unsafe {
            libc::signal(libc::SIGTTOU, libc::SIG_DFL);
        }
        return Err(cmd.exec().into());
    }
    let mut reported = false;
    let g: Grant = loop {
        if let Some(code) = r["stop"].as_i64() {
            eprintln!("dspatch: job {id} left the queue ({code})");
            return Ok(code as i32);
        }
        let sig = SIGNAL.load(Ordering::Relaxed);
        if sig != 0 {
            return Ok(128 + sig);
        }
        if !r["grant"].is_null() {
            break serde_json::from_value(r["grant"].clone())?;
        }
        if !reported {
            eprintln!(
                "dspatch: queued #{id} ({})",
                r["reason"].as_str().unwrap_or("waiting")
            );
            reported = true;
        }
        thread::sleep(Duration::from_millis(150));
        r = service::request(&mut s, Request::Tick { pid: None })?;
    };
    let _reservation = service::hold_group()?;
    let (mut control, gate) = UnixStream::pair()?;
    let fd = gate.as_raw_fd();
    let mut cmd = prepare(argv, g, id, bench, explicit_cpu, Some(fd))?;
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    drop(gate);
    let pid = child.id() as i32;
    let terminal = Foreground::handoff(pid);
    let mut registered = false;
    let result = (|| -> Result<Option<i32>> {
        let reply = service::request(&mut s, Request::Tick { pid: Some(pid) })?;
        if let Some(code) = reply["stop"].as_i64() {
            return Ok(Some(code as i32));
        }
        ensure!(
            reply["ok"] == true,
            "Incompatible scheduler. Restart dspatch"
        );
        registered = true;
        control.set_read_timeout(Some(REGISTRATION))?;
        control.write_all(&[1])?;
        control.read_exact(&mut [0])?;
        let deadline = Instant::now() + Duration::from_secs(g.timeout);
        supervise(&mut child, s.get_ref().as_raw_fd(), deadline)
    })();
    drop(control);
    drop(terminal);
    if child.try_wait().ok().flatten().is_none() {
        signal_group(pid, libc::SIGTERM);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) && child.try_wait().ok().flatten().is_none()
        {
            thread::sleep(Duration::from_millis(25));
        }
        if child.try_wait().ok().flatten().is_none() {
            signal_group(pid, libc::SIGKILL);
        }
        let _ = child.wait();
    }
    cleanup(pid);
    let stop = if registered {
        service::finish(&mut s)
    } else {
        None
    };
    // Cleanup can outlast the deadline after the leader has exited.
    match (result, stop) {
        (_, Some(125)) => Ok(125),
        (Ok(Some(code)), _) => Ok(code),
        (Ok(None), _) | (_, Some(124)) => {
            eprintln!("dspatch: job {id} timed out");
            Ok(124)
        }
        (Err(_), Some(code)) => Ok(code),
        (Err(e), None) => Err(e).context("Supervisor failed"),
    }
}
