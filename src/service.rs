use crate::scheduler::*;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status,
    Update { patch: Patch },
    Cancel { id: u64 },
    Submit { spec: Spec },
    Tick { pid: Option<i32> },
    Done,
    Shutdown,
}

pub type Wire = BufReader<UnixStream>;

fn home() -> Result<PathBuf> {
    let dir = if let Some(v) = env::var_os("DSPATCH_HOME") {
        PathBuf::from(v)
    } else {
        PathBuf::from(env::var_os("HOME").context("Missing HOME")?).join(".dspatch")
    };
    ensure!(dir.is_absolute(), "DSPATCH_HOME must be absolute");
    if !dir.exists() {
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "{} must be a private directory (chmod 700)",
        dir.display()
    );
    Ok(dir)
}

fn wire(stream: UnixStream) -> Result<Wire> {
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok(BufReader::new(stream))
}

fn read<T: serde::de::DeserializeOwned>(s: &mut Wire) -> Result<T> {
    use std::io::Read;
    let mut line = Vec::new();
    s.take(2_000_000).read_until(b'\n', &mut line)?;
    ensure!(
        line.last() == Some(&b'\n'),
        "Scheduler connection closed or frame too large"
    );
    Ok(serde_json::from_slice(&line)?)
}

fn write(s: &mut Wire, value: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    s.get_mut().write_all(&line)?;
    Ok(())
}

pub fn connect(start: bool) -> Result<Wire> {
    let path = home()?.join("service.sock");
    match UnixStream::connect(&path) {
        Ok(s) => return wire(s),
        Err(e)
            if start
                && matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) => {}
        Err(e) => return Err(e).context("Cannot connect to dspatch"),
    }
    let mut cmd = Command::new(env::current_exe()?);
    cmd.env_clear()
        .env("DSPATCH_HOME", home()?)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir("/");
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    for _ in 0..100 {
        thread::sleep(Duration::from_millis(20));
        if let Ok(s) = UnixStream::connect(&path) {
            return wire(s);
        }
    }
    bail!("Scheduler did not start. Run 'dspatch serve' for details")
}

pub fn request(s: &mut Wire, req: Request) -> Result<Value> {
    write(s, &req)?;
    let v: Value = read(s)?;
    if let Some(message) = v["error"].as_str() {
        bail!("{message}");
    }
    Ok(v)
}

fn pressure() -> &'static str {
    let mut n = 0i32;
    let mut size = size_of_val(&n);
    unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut n as *mut i32).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        );
    }
    match n {
        1 => "normal",
        2 => "warning",
        4 => "critical",
        _ => "unknown",
    }
}

fn snapshot(q: &Scheduler, now: Instant) -> Value {
    let jobs: Vec<_> = q.jobs.iter().map(|j| json!({
        "id":j.id, "name":j.spec.name, "project":j.spec.project, "bench":j.spec.bench,
        "priority":j.spec.priority, "grant":j.grant, "reason":j.reason,
        "state": if j.stop.is_some() {"stopping"} else if j.started.is_some() {"running"} else {"waiting"},
        "elapsed":now.duration_since(j.started.unwrap_or(j.queued)).as_secs(),
        "waited":j.started.unwrap_or(now).duration_since(j.queued).as_secs(),
    })).collect();
    json!({"machine":q.machine,"policy":q.policy,"pressure":q.pressure,"jobs":jobs,
        "version":env!("CARGO_PKG_VERSION")})
}

type Shared = Arc<Mutex<Scheduler>>;

// A lease lives exactly as long as its private stream. Keep capacity reserved
// through cleanup even when the submitting CLI is killed without a chance to exit.
struct Lease {
    id: u64,
    queue: Shared,
    pid: Option<i32>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            crate::runner::cleanup(pid);
        }
        let mut q = self.queue.lock().unwrap();
        let now = Instant::now();
        q.remove(self.id, now);
        q.schedule(now);
    }
}

// Never arm the disconnect watchdog for an unrelated process group.
fn owns_group(stream: &Wire, pid: i32) -> bool {
    use std::os::fd::AsRawFd;
    if pid <= 1 {
        return false;
    }
    let mut peer = 0i32;
    let mut len = size_of_val(&peer) as libc::socklen_t;
    unsafe {
        if libc::getsockopt(
            stream.get_ref().as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut peer as *mut i32).cast(),
            &mut len,
        ) != 0
        {
            return false;
        }
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        if libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) != size
        {
            return false;
        }
        let info = info.assume_init();
        info.pbi_ppid == peer as u32 && info.pbi_pgid == pid as u32
    }
}

fn handle(stream: &mut Wire, shared: Shared) -> Result<()> {
    let req: Request = read(stream)?;
    let mut q = shared.lock().unwrap();
    let now = Instant::now();
    if let Request::Submit { spec } = req {
        let id = q.add(spec, now)?;
        drop(q);
        let mut lease = Lease {
            id,
            pid: None,
            queue: shared,
        };
        loop {
            let response = {
                let mut q = lease.queue.lock().unwrap();
                q.schedule(Instant::now());
                let job = q.jobs.iter().find(|j| j.id == id).unwrap();
                json!({"id":id, "stop":job.stop, "reason":job.reason,
                    "grant":job.started.map(|_| job.grant)})
            };
            write(stream, &response)?;
            match read(stream)? {
                Request::Tick { pid } => {
                    if let Some(pid) = pid {
                        ensure!(
                            !response["grant"].is_null()
                                && lease.pid.is_none()
                                && owns_group(stream, pid),
                            "Invalid process group"
                        );
                        lease.pid = Some(pid);
                    }
                }
                Request::Done => {
                    lease.pid = None;
                    drop(lease);
                    return write(stream, &json!({"ok":true}));
                }
                _ => bail!("Expected lease heartbeat"),
            }
        }
    }
    match req {
        Request::Update { patch } => {
            let policy = q.policy.update(patch, q.machine)?;
            let dir = home()?;
            let tmp = dir.join("policy.tmp");
            fs::write(&tmp, serde_json::to_vec_pretty(&policy)?)?;
            fs::rename(tmp, dir.join("policy.json"))?;
            q.policy = policy;
        }
        Request::Cancel { id } => {
            let j = q
                .jobs
                .iter_mut()
                .find(|j| j.id == id)
                .context("No such job")?;
            j.stop.get_or_insert(125);
        }
        Request::Shutdown => {
            ensure!(q.jobs.is_empty(), "Jobs still active or queued");
            write(stream, &json!({"ok":true}))?;
            let _ = fs::remove_file(home()?.join("service.sock"));
            std::process::exit(0);
        }
        Request::Status => (),
        _ => bail!("Invalid request"),
    }
    q.schedule(now);
    let response = snapshot(&q, now);
    drop(q);
    write(stream, &response)
}

pub fn serve() -> Result<()> {
    let dir = home()?;
    let lock = fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("service.lock"))?;
    if let Err(e) = lock.try_lock() {
        if matches!(e, std::fs::TryLockError::WouldBlock) {
            return Ok(());
        }
        return Err(e.into());
    }
    let machine = Machine::detect();
    let policy = match fs::read(dir.join("policy.json")) {
        Ok(bytes) => serde_json::from_slice::<Policy>(&bytes)?.update(Patch::default(), machine)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Policy::new(machine),
        Err(e) => return Err(e.into()),
    };
    let path = dir.join("service.sock");
    if path.exists() {
        use std::os::unix::fs::FileTypeExt;
        ensure!(
            path.symlink_metadata()?.file_type().is_socket(),
            "Unexpected file at service.sock"
        );
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(path)?;
    let mut q = Scheduler::new(machine, policy);
    q.pressure = pressure();
    let shared = Arc::new(Mutex::new(q));
    let watcher = shared.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            let p = pressure();
            let mut q = watcher.lock().unwrap();
            q.pressure = p;
            q.schedule(Instant::now());
        }
    });
    for conn in listener.incoming() {
        let Ok(conn) = conn else {
            continue;
        };
        let queue = shared.clone();
        thread::spawn(move || {
            if let Ok(mut s) = wire(conn)
                && let Err(e) = handle(&mut s, queue)
            {
                let _ = write(&mut s, &json!({"error":e.to_string()}));
            }
        });
    }
    Ok(())
}
