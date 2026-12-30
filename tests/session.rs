//! Runs a session's process as the app does, without a server.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn start(args: &str) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_plainrdp"))
        .arg("--session")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, r#"{{"t":"Start","args":[{args}]}}"#).unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (child, stdin, stdout)
}

fn wait(child: &mut Child, limit: Duration) -> ExitStatus {
    let since = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if since.elapsed() > limit {
            child.kill().unwrap();
            panic!("it's still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn says_why_it_ended() {
    // Nothing listens on port 1.
    let (mut child, _stdin, stdout) = start(
        r#""/v:127.0.0.1:1","/size:1280x800","/scale-desktop:200","+dynamic-resolution","-clipboard","/sound","/gfx","/network:auto""#,
    );
    let lines: Vec<String> = stdout.lines().map(Result::unwrap).collect();
    assert_eq!(
        lines,
        [r#"{"t":"Ended","error":"ERRCONNECT_CONNECT_FAILED","info":""}"#],
        "and nothing else"
    );
    assert!(wait(&mut child, Duration::from_secs(5)).success());
}

#[test]
fn refuses_bad_arguments() {
    let (mut child, _stdin, stdout) = start(r#""/no-such-option""#);
    let lines: Vec<String> = stdout.lines().map(Result::unwrap).collect();
    assert_eq!(lines, [r#"{"t":"BadArgs"}"#]);
    assert!(!wait(&mut child, Duration::from_secs(5)).success());
}

#[test]
fn ends_with_the_app() {
    // A computer that takes the connection and then says nothing.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let (mut child, stdin, _stdout) = start(&format!(r#""/v:127.0.0.1:{port}""#));
    let _connection = silent.accept().unwrap();
    drop(stdin);
    wait(&mut child, Duration::from_secs(8));
}
