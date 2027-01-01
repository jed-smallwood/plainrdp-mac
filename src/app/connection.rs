//! The app's end of a session's process.

use std::cell::RefCell;
use std::fs::File;
use std::io::{BufRead, BufReader, Error, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dispatch2::DispatchQueue;

use crate::ipc::{Display, FromSession, ToSession};

/// How long a session's process may take to end.
const PATIENCE: Duration = Duration::from_secs(6);

pub struct Connection {
    child: Arc<Mutex<Child>>,
    pub pid: u32,
    stdin: RefCell<Option<ChildStdin>>,
    /// A change to the picture was passed on, and hasn't been drawn yet.
    pub dirty: Arc<AtomicBool>,
}

impl Connection {
    /// Starts a session. `on_message` runs on the main thread, with None at
    /// the end if the process didn't say why it ended.
    pub fn start(
        args: Vec<String>,
        displays: Vec<Display>,
        log: &Path,
        on_message: impl Fn(Option<FromSession>) + Clone + Send + 'static,
    ) -> Result<Self, Error> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--session")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(create_private(log)?)
            .spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let this = Self {
            pid: child.id(),
            stdin: RefCell::new(child.stdin.take()),
            child: Arc::new(Mutex::new(child)),
            dirty: Arc::default(),
        };
        this.send(&ToSession::Start { args, displays });

        let (child, dirty) = (this.child.clone(), this.dirty.clone());
        std::thread::spawn(move || {
            let mut over = false;
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let msg = match serde_json::from_str(&line) {
                    Ok(msg) => msg,
                    Err(e) => {
                        eprintln!("plainrdp: bad message from a session: {e}");
                        continue;
                    }
                };
                // One waiting to be drawn is enough.
                if matches!(msg, FromSession::Dirty) && dirty.swap(true, Ordering::AcqRel) {
                    continue;
                }
                over |= matches!(msg, FromSession::Ended { .. } | FromSession::BadArgs);
                let on_message = on_message.clone();
                DispatchQueue::main().exec_async(move || on_message(Some(msg)));
            }
            if !over {
                DispatchQueue::main().exec_async(move || on_message(None));
            }
            reap(&child);
        });
        Ok(this)
    }

    pub fn send(&self, msg: &ToSession) {
        let mut stdin = self.stdin.borrow_mut();
        if let Some(pipe) = stdin.as_mut() {
            let mut line = serde_json::to_string(msg).unwrap();
            line.push('\n');
            if pipe.write_all(line.as_bytes()).is_err() {
                *stdin = None;
            }
        }
    }
}

impl Drop for Connection {
    /// Closing its stdin ends the session.
    fn drop(&mut self) {
        self.send(&ToSession::Disconnect);
        self.stdin.take();
        let child = self.child.clone();
        std::thread::spawn(move || reap(&child));
    }
}

/// Waits for the process to end, and kills it if it doesn't.
fn reap(child: &Mutex<Child>) {
    const STEP: Duration = Duration::from_millis(100);
    let mut waited = Duration::ZERO;
    while matches!(child.lock().unwrap().try_wait(), Ok(None)) {
        if waited >= PATIENCE {
            let mut child = child.lock().unwrap();
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        std::thread::sleep(STEP);
        waited += STEP;
    }
}

/// Where a session's log goes: the place Console looks in.
pub fn log_path(name: &str) -> PathBuf {
    let safe = |c: char| {
        if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
            c
        } else {
            '_'
        }
    };
    let name: String = name.trim_start_matches('.').chars().map(safe).take(80).collect();
    let home = std::env::home_dir().unwrap_or_else(std::env::temp_dir);
    home.join("Library/Logs/PlainRDP").join(format!("{name}.log"))
}

/// Creates, or empties, a file that only the user can read.
fn create_private(path: &Path) -> Result<File, Error> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}
