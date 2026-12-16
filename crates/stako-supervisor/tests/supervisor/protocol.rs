use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::thread;

use stako_supervisor::{Client, ClientError, ErrorKind, Response, decode_message};

use crate::support::Fixture;

#[test]
fn a_request_with_another_protocol_version_is_refused() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: proto
services:
  api:
    run: [sleep, "1000"]
"#,
    );
    stack.ready();
    let mut stream = UnixStream::connect(stack.paths.socket_path(&stack.id).unwrap()).unwrap();
    stream
        .write_all(b"{\"version\":999,\"type\":\"status\"}\n")
        .unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    let Response::Error(reply) = decode_message::<Response>(&line).unwrap() else {
        panic!("unexpected reply {line}");
    };
    assert_eq!(reply.kind, ErrorKind::VersionMismatch);
    assert!(
        reply
            .message
            .contains("restart the stack with the current stako")
    );
    assert!(stack.client().status().is_ok());
}

#[test]
fn a_supervisor_with_another_protocol_version_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("old.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        stream
            .write_all(b"{\"version\":999,\"type\":\"status\",\"anything\":true}\n")
            .unwrap();
    });
    let error = Client::connect_path(&socket).unwrap().status().unwrap_err();
    server.join().unwrap();
    assert!(matches!(
        error,
        ClientError::VersionMismatch {
            supervisor: 999,
            client: 1
        }
    ));
    let message = error.to_string();
    assert!(
        message.contains("restart the stack with the current stako"),
        "{message}"
    );
}
