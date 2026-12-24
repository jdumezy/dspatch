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

fn signal_group(pid: i32, sig: i32) -> bool {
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

// The child waits on a private fd until the broker knows its process group.
// If either side dies before registration, EOF prevents the command starting.
pub fn gate(fd: i32, argv: Vec<OsString>) -> Result<i32> {
    ensure!(fd >= 3, "Missing launch descriptor");
    let mut pipe = unsafe { UnixStream::from_raw_fd(fd) };
    let mut byte = [0];
    pipe.read_exact(&mut byte)?;
    ensure!(byte == [1], "Invalid grant");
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

// Wake immediately on exit, otherwise only for the next lease heartbeat.
fn exit_event(pid: i32) -> Option<OwnedFd> {
    unsafe {
        let fd = libc::kqueue();
        if fd == -1 {
            return None;
        }
        let queue = OwnedFd::from_raw_fd(fd);
        let change = libc::kevent {
            ident: pid as usize,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        (libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) == 0)
            .then_some(queue)
    }
}

fn wait_event(queue: Option<&OwnedFd>) {
    if let Some(fd) = queue {
        let timeout = libc::timespec {
            tv_sec: 0,
            tv_nsec: 150_000_000,
        };
        let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
        unsafe {
            libc::kevent(
                fd.as_raw_fd(),
                std::ptr::null(),
                0,
                event.as_mut_ptr(),
                1,
                &timeout,
            );
        }
    } else {
        thread::sleep(Duration::from_millis(100));
    }
}

fn prepare(
    cmd: &mut Command,
    argv: &[OsString],
    g: Grant,
    id: u64,
    bench: bool,
    explicit_cpu: bool,
) {
    cmd.env("DSPATCH_JOB_ID", id.to_string())
        .env("DSPATCH_MODE", if bench { "bench" } else { "run" })
        .env("DSPATCH_CPU", g.cpu.to_string())
        .env("DSPATCH_MEMORY_GIB", g.memory.to_string())
        .env("DSPATCH_GPU", if g.gpu { "1" } else { "0" });
    if g.quiet {
        cmd.args(["/usr/sbin/taskpolicy", "-c", "utility"]);
    }
    let tool = Path::new(&argv[0])
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    if !g.boost || explicit_cpu {
        let n = g.cpu.to_string();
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
        if matches!(tool.as_ref(), "ninja" | "make" | "gmake" | "xcodebuild")
            && !argv.iter().skip(1).any(|s| {
                s.to_string_lossy().starts_with("-j") || s.to_string_lossy().starts_with("--jobs")
            })
        {
            cmd.arg(&argv[0])
                .arg(if tool == "xcodebuild" { "-jobs" } else { "-j" })
                .arg(&n)
                .args(&argv[1..]);
            return;
        }
    }
    cmd.args(argv);
}

pub fn run(spec: Spec, argv: Vec<OsString>) -> Result<i32> {
    if env::var_os("DSPATCH_JOB_ID").is_some() {
        ensure!(
            !spec.bench || env::var("DSPATCH_MODE").as_deref() == Ok("bench"),
            "Cannot upgrade a running shared lease. Use dspatch bench on the outer command"
        );
        ensure!(
            spec.cpu.is_none_or(
                |n| Some(n) <= env::var("DSPATCH_CPU").ok().and_then(|s| s.parse().ok())
            ) && spec.memory.is_none_or(|n| Some(n)
                <= env::var("DSPATCH_MEMORY_GIB")
                    .ok()
                    .and_then(|s| s.parse().ok()))
                && (!spec.gpu || env::var("DSPATCH_GPU").as_deref() == Ok("1")),
            "Nested job exceeds its parent reservation"
        );
        return Err(Command::new(&argv[0]).args(&argv[1..]).exec().into());
    }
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
    let (mut control, gate) = UnixStream::pair()?;
    let fd = gate.as_raw_fd();
    let mut cmd = Command::new(env::current_exe()?);
    cmd.process_group(0)
        .arg("__exec")
        .arg(fd.to_string())
        .arg("--");
    prepare(&mut cmd, &argv, g, id, bench, explicit_cpu);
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
    let event = exit_event(pid);
    let result = (|| -> Result<i32> {
        let mut reply = service::request(&mut s, Request::Tick { pid: Some(pid) })?;
        let mut started = false;
        loop {
            let sig = SIGNAL.load(Ordering::Relaxed);
            if sig != 0 {
                signal_group(pid, sig);
                return Ok(128 + sig);
            }
            if let Some(code) = reply["stop"].as_i64() {
                eprintln!(
                    "dspatch: job {id} {}",
                    if code == 124 {
                        "timed out"
                    } else {
                        "cancelled"
                    }
                );
                return Ok(code as i32);
            }
            if !started {
                control.write_all(&[1])?;
                started = true;
            }
            wait_event(event.as_ref());
            if let Some(status) = child.try_wait()? {
                return Ok(status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
            }

            reply = service::request(&mut s, Request::Tick { pid: None })?;
        }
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
    let _ = service::request(&mut s, Request::Done);
    result
}
