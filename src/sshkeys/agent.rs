//! The SSH agents whose keys can be shared: finding each one's socket, and
//! starting Proton Pass's if it isn't running.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{gate, make_runtime_dir, runtime_dir};
use crate::managers;

/// Longest an agent may take to list its keys: it can be waiting for an
/// unlock.
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest Proton Pass's agent may take to start.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How long it may say it has no keys before that's believed.
const KEYS_TIMEOUT: Duration = Duration::from_secs(4);

/// The Proton Pass agent PlainRDP started, which ends with the app.
static STARTED: Mutex<Option<Child>> = Mutex::new(None);

/// Runs a program that ends when its standard input does, and so when PlainRDP
/// does, however that ends.
const WITH_THE_APP: &str = r#"exec 3<&0
"$@" </dev/null 3<&- &
p=$!
(cat <&3 >/dev/null; kill $p 2>/dev/null) &
exec 3<&-
wait $p"#;

/// The sockets of this computer's agents that hold keys: Proton Pass's
/// (started if need be), 1Password's and the system's. At least one. It can wait
/// for an unlock: not on the main thread.
pub fn find() -> Result<Vec<PathBuf>, String> {
    let home = std::env::home_dir().unwrap_or_default();
    let proton = [home.join(".ssh/proton-pass-agent.sock"), own_socket()];
    let mut others = vec![
        home.join("Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock"),
        home.join(".1password/agent.sock"),
    ];
    others.extend(
        std::env::var_os("SSH_AUTH_SOCK")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from),
    );

    // At the same time: one may be waiting for an unlock.
    let ask = |paths: &[PathBuf]| -> Vec<(PathBuf, JoinHandle<_>)> {
        let ask = |p: &PathBuf| {
            let path = p.clone();
            (p.clone(), std::thread::spawn(move || count_keys(&path)))
        };
        paths.iter().map(ask).collect()
    };
    let (proton, others) = (ask(&proton), ask(&others));
    let mut found: Vec<PathBuf> = Vec::new();
    let mut problem = None;
    let mut proton_runs = false;
    for (path, count) in proton {
        // One of these is enough: they'd have the same keys.
        if let Ok(Ok(count)) = count.join()
            && !std::mem::replace(&mut proton_runs, true)
            && count > 0
        {
            found.push(path);
        }
    }
    if !proton_runs && managers::pass_cli().is_ok() {
        match start_proton() {
            Ok(Some(path)) => found.push(path),
            Ok(None) => {}
            Err(e) => problem = Some(e),
        }
    }
    for (path, count) in others {
        if let Ok(Ok(1..)) = count.join() {
            found.push(path);
        }
    }
    if !found.is_empty() {
        if let Some(e) = problem {
            eprintln!("plainrdp: {e}");
        }
        return Ok(found);
    }
    Err(problem.unwrap_or_else(|| {
        "No SSH keys were found on this computer. PlainRDP uses those in Proton Pass, 1Password (with Settings › Developer › \
         Use the SSH Agent on, and unlocked) and this computer's SSH agent (add one with ssh-add)."
            .into()
    }))
}

fn own_socket() -> PathBuf {
    runtime_dir().join("proton-pass-agent.sock")
}

/// How many keys the agent at a socket has.
fn count_keys(path: &Path) -> std::io::Result<usize> {
    gate::list(path, LIST_TIMEOUT).map(|k| k.len())
}

/// Runs Proton Pass's agent on a socket of PlainRDP's own. None if it has
/// no keys.
fn start_proton() -> Result<Option<PathBuf>, String> {
    make_runtime_dir()?;
    // One at a time, which later sessions then find running.
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    let socket = own_socket();
    let ended = |child: &mut Option<Child>| child.as_mut().is_none_or(|c| !matches!(c.try_wait(), Ok(None)));
    let log = runtime_dir().join("proton-pass-agent.log");
    if ended(&mut started) {
        let failed = |e: std::io::Error| format!("Couldn't start Proton Pass's SSH agent: {e}");
        let _ = std::fs::remove_file(&socket);
        let output = std::fs::File::create(&log).map_err(failed)?;
        let errors = output.try_clone().map_err(failed)?;
        let child = Command::new("/bin/sh")
            .args(["-c", WITH_THE_APP, "sh"])
            .arg(managers::pass_cli()?)
            .args(["ssh-agent", "start", "--socket-path"])
            .arg(&socket)
            // Its other end closes with PlainRDP.
            .stdin(Stdio::piped())
            .stdout(output)
            .stderr(errors)
            .spawn()
            .map_err(failed)?;
        *started = Some(child);
    }
    let since = Instant::now();
    let mut answered = None;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        // It may answer before it has read its keys.
        match count_keys(&socket) {
            Ok(0) if answered.get_or_insert_with(Instant::now).elapsed() > KEYS_TIMEOUT => return Ok(None),
            Ok(1..) => return Ok(Some(socket)),
            _ => {}
        }
        if ended(&mut started) {
            *started = None;
            let said = std::fs::read_to_string(&log).unwrap_or_default();
            eprintln!("plainrdp: Proton Pass's SSH agent: {}", said.trim());
            let last = said.lines().rev().map(str::trim).find(|l| !l.is_empty());
            let last = last.unwrap_or("it ended without saying why");
            return Err(
                managers::signed_out(&said).unwrap_or_else(|| format!("Proton Pass's SSH agent didn't start: {last}"))
            );
        }
        if since.elapsed() > START_TIMEOUT {
            return Err("Proton Pass's SSH agent didn't start in time.".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    fn agent_answering(answer: &'static [u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("plainrdp-agent-{}", super::super::random_name()));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut asked = [0; 5];
            s.read_exact(&mut asked).unwrap();
            assert_eq!(asked, [0, 0, 0, 1, 11]);
            s.write_all(answer).unwrap();
        });
        path
    }

    #[test]
    fn counts_an_agents_keys() {
        for (answer, count) in [
            (&[0, 0, 0, 5, 12, 0, 0, 0, 0][..], Some(0)),
            (
                &[0, 0, 0, 15, 12, 0, 0, 0, 1, 0, 0, 0, 1, 7, 0, 0, 0, 1, b'k'][..],
                Some(1),
            ),
            // Refused, too long, and cut short.
            (&[0, 0, 0, 1, 5][..], None),
            (&[255, 255, 255, 255, 12, 0, 0, 0, 1][..], None),
            (&[0, 0, 0, 5, 12][..], None),
        ] {
            let path = agent_answering(answer);
            assert_eq!(count_keys(&path).ok(), count, "{answer:?}");
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn what_it_starts_ends_with_it() {
        let run = |script: &str| {
            Command::new("/bin/sh")
                .args(["-c", WITH_THE_APP, "sh", "/bin/sh", "-c", script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        };
        // By itself, and with its exit code.
        let mut child = run("exit 3");
        // Waiting would close it.
        let open = child.stdin.take();
        assert_eq!(child.wait().unwrap().code(), Some(3));
        drop(open);
        // When its standard input closes.
        let mut child = run("echo $$; exec sleep 60");
        let mut pid = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.as_mut().unwrap()), &mut pid).unwrap();
        let pid: i32 = pid.trim().parse().unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "it's still running");
    }
}
