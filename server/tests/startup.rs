use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Stdio},
};

/// Stops the server even if the test fails.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn server(data_dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_npm-shield"));
    command
        .env_remove("NPM_SHIELD_USERNAME")
        .env_remove("NPM_SHIELD_PASSWORD")
        .env("NPM_SHIELD_DATA_DIR", data_dir);
    command
}

#[test]
fn exits_with_an_error_naming_the_missing_variable() {
    let dir = tempfile::tempdir().unwrap();
    for (given, missing) in [
        ("NPM_SHIELD_USERNAME", "NPM_SHIELD_PASSWORD"),
        ("NPM_SHIELD_PASSWORD", "NPM_SHIELD_USERNAME"),
    ] {
        let output = server(dir.path()).env(given, "x").output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains(missing) && !stderr.contains(given),
            "{stderr}"
        );
    }
}

#[test]
fn starts_and_answers_requests() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = server(dir.path());
    command
        .env("NPM_SHIELD_USERNAME", "u")
        .env("NPM_SHIELD_PASSWORD", "p")
        .env("NPM_SHIELD_LISTEN", "127.0.0.1:0")
        .stdout(Stdio::piped());
    let mut running = Running(command.spawn().unwrap());

    let mut line = String::new();
    let stdout = running.0.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let (_, address) = line.trim_end().split_once("http://").expect(&line);
    let mut stream = TcpStream::connect(address.trim_end_matches('/')).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.contains("location: /-/ui/"), "{response}");
}
