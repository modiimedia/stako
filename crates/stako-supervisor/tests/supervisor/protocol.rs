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
    let mut rest = Vec::new();
    std::io::Read::read_to_end(&mut stream, &mut rest).unwrap();
    assert!(rest.is_empty(), "the connection should be closed");
    assert!(stack.client().status().is_ok());
}

#[test]
fn bad_requests_get_bad_request_replies() {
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
    let socket = stack.paths.socket_path(&stack.id).unwrap();
    let mut stream = UnixStream::connect(&socket).unwrap();
    stream.write_all(b"\xff\xfe\n").unwrap();
    stream
        .write_all(
            stako_supervisor::encode_message(&stako_supervisor::Request::Status)
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let Response::Error(reply) = decode_message::<Response>(&line).unwrap() else {
        panic!("unexpected reply {line}");
    };
    assert_eq!(reply.kind, ErrorKind::BadRequest);
    line.clear();
    reader.read_line(&mut line).unwrap();
    assert!(matches!(
        decode_message::<Response>(&line).unwrap(),
        Response::Status(_)
    ));

    let mut long = UnixStream::connect(&socket).unwrap();
    let huge = vec![b'x'; stako_supervisor::MAX_REQUEST_LINE + 10];
    let _ = long.write_all(&huge);
    let mut reader = BufReader::new(long);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let Response::Error(reply) = decode_message::<Response>(&line).unwrap() else {
        panic!("unexpected reply {line}");
    };
    assert_eq!(reply.kind, ErrorKind::BadRequest);
    line.clear();
    assert_eq!(reader.read_line(&mut line).unwrap_or(0), 0);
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
            client: stako_supervisor::PROTOCOL_VERSION
        }
    ));
    let message = error.to_string();
    assert!(
        message.contains("restart the stack with the current stako"),
        "{message}"
    );
}
