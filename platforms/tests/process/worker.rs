use hunin_platforms::process::spawn_worker;
use std::{
    fs,
    io::{self, Read, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[path = "../../../tests/support/python.rs"]
mod python;

#[cfg(unix)]
fn inheritable(pipe: &io::PipeWriter) {
    use std::os::fd::AsRawFd;
    // safety: this test owns the open descriptor.
    assert_eq!(
        unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFD, 0) },
        0
    );
}

#[cfg(windows)]
fn inheritable(pipe: &io::PipeWriter) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    // safety: only change inheritance of this test's own handle.
    let flag = HANDLE_FLAG_INHERIT;
    assert_ne!(
        unsafe { SetHandleInformation(pipe.as_raw_handle(), flag, flag) },
        0
    );
}

#[test]
fn client_pipe_closes_while_detached_worker_is_still_alive() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("worker with spaces.py");
    fs::write(
        &script,
        r#"import os, sys
from pathlib import Path
root = Path(__file__).parent
assert sys.stdin.readline() == "start\n"
if os.name == "posix":
    assert os.getpgrp() == os.getpid()
(root / "ready").touch()
if sys.stdin.readline() == "finish\n":
    (root / "done").touch()
"#,
    )
    .unwrap();
    let (mut read, write) = io::pipe().unwrap();
    inheritable(&write);
    let (_, mut admission) = spawn_worker(&python::executable(), "-I", Some(&script)).unwrap();
    drop(write);
    let wait = |file| {
        let end = Instant::now() + Duration::from_secs(10);
        while !dir.path().join(file).exists() {
            assert!(Instant::now() < end, "worker never signalled {file}");
            thread::sleep(Duration::from_millis(10));
        }
    };
    writeln!(admission, "start").unwrap();
    wait("ready");
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || tx.send(read.read(&mut [0])).unwrap());
    let eof = rx.recv_timeout(Duration::from_secs(2));
    writeln!(admission, "finish").unwrap();
    drop(admission);
    wait("done");
    reader.join().unwrap();
    assert_eq!(eof.expect("client pipe survived in the worker").unwrap(), 0);
}
