use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::timeout;

use crate::protocol::{
    ErrorKind, ErrorReply, PROTOCOL_VERSION, ProtocolError, Request, Response, decode_message,
    encode_message,
};
use crate::supervisor::{Shared, StartFailure};

pub const MAX_REQUEST_LINE: usize = 1024 * 1024;
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Line {
    Text(String),
    NotUtf8,
    TooLong,
    End,
}

pub(crate) async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> io::Result<Line> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if line.is_empty() {
                return Ok(Line::End);
            }
            break;
        }
        match available.iter().position(|byte| *byte == b'\n') {
            Some(end) => {
                if line.len() + end > limit {
                    return Ok(Line::TooLong);
                }
                line.extend_from_slice(&available[..end]);
                reader.consume(end + 1);
                break;
            }
            None => {
                let taken = available.len();
                if line.len() + taken > limit {
                    return Ok(Line::TooLong);
                }
                line.extend_from_slice(available);
                reader.consume(taken);
            }
        }
    }
    Ok(match String::from_utf8(line) {
        Ok(text) => Line::Text(text),
        Err(_) => Line::NotUtf8,
    })
}

async fn reply(writer: &mut OwnedWriteHalf, response: &Response) -> bool {
    let Ok(line) = encode_message(response) else {
        return false;
    };
    let write = async {
        writer.write_all(line.as_bytes()).await?;
        writer.flush().await
    };
    matches!(timeout(REPLY_TIMEOUT, write).await, Ok(Ok(())))
}

fn error(kind: ErrorKind, service: Option<String>, message: String) -> Response {
    Response::Error(ErrorReply {
        kind,
        message,
        service,
    })
}

fn failure(failure: StartFailure) -> Response {
    error(failure.kind, failure.service, failure.message)
}

pub(crate) async fn serve_connection(shared: Arc<Shared>, stream: UnixStream) {
    let (read, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read);
    loop {
        let line = match read_line(&mut reader, MAX_REQUEST_LINE).await {
            Ok(Line::Text(line)) => line,
            Ok(Line::End) | Err(_) => return,
            Ok(Line::NotUtf8) => {
                let message = "the request is not valid UTF-8".to_owned();
                if !reply(&mut writer, &error(ErrorKind::BadRequest, None, message)).await {
                    return;
                }
                continue;
            }
            Ok(Line::TooLong) => {
                let message = format!("the request is longer than {MAX_REQUEST_LINE} bytes");
                reply(&mut writer, &error(ErrorKind::BadRequest, None, message)).await;
                return;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let request = match decode_message::<Request>(&line) {
            Ok(request) => request,
            Err(ProtocolError::VersionMismatch { theirs, .. }) => {
                let message = format!(
                    "this stack's supervisor speaks protocol version {PROTOCOL_VERSION}, but the request used version {theirs}; restart the stack with the current stako"
                );
                reply(
                    &mut writer,
                    &error(ErrorKind::VersionMismatch, None, message),
                )
                .await;
                return;
            }
            Err(ProtocolError::Malformed(message)) => {
                if !reply(&mut writer, &error(ErrorKind::BadRequest, None, message)).await {
                    return;
                }
                continue;
            }
        };
        let response = match request {
            Request::Status => Response::Status(shared.status()),
            Request::Start { services } => match shared.start(&services).await {
                Ok(services) => Response::Done { services },
                Err(error) => failure(error),
            },
            Request::Restart { services, updates } => {
                match shared.restart(&services, updates).await {
                    Ok(services) => Response::Done { services },
                    Err(error) => failure(error),
                }
            }
            Request::Stop { services } => match shared.refuse(&services) {
                Some(error) => failure(error),
                None => Response::Done {
                    services: shared.stop(&services).await,
                },
            },
            Request::FollowLogs { services } => {
                if let Some(error) = shared.unknown_service(&services) {
                    if !reply(&mut writer, &failure(error)).await {
                        return;
                    }
                    continue;
                }
                follow(&shared, services, reader, writer).await;
                return;
            }
            Request::Shutdown => {
                shared.shutdown().await;
                reply(
                    &mut writer,
                    &Response::Done {
                        services: shared.status().services,
                    },
                )
                .await;
                return;
            }
        };
        if !reply(&mut writer, &response).await {
            return;
        }
    }
}

async fn follow(
    shared: &Shared,
    services: Vec<String>,
    mut reader: BufReader<OwnedReadHalf>,
    mut writer: OwnedWriteHalf,
) {
    let mut receiver = shared.subscribe_logs();
    let mut shutdown = shared.subscribe_shutdown();
    if *shutdown.borrow_and_update() {
        return;
    }
    let wanted: BTreeSet<String> = if services.is_empty() {
        shared.service_names().into_iter().collect()
    } else {
        services.into_iter().collect()
    };
    if !reply(
        &mut writer,
        &Response::Following {
            services: wanted.iter().cloned().collect(),
        },
    )
    .await
    {
        return;
    }
    loop {
        let line = tokio::select! {
            biased;
            _ = shutdown.changed() => return,
            read = read_line(&mut reader, MAX_REQUEST_LINE) => match read {
                Ok(Line::Text(_)) | Ok(Line::NotUtf8) => continue,
                Ok(Line::End) | Ok(Line::TooLong) | Err(_) => return,
            },
            received = receiver.recv() => match received {
                Ok(line) if wanted.contains(&line.service) => line,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            },
        };
        let response = Response::Log(line);
        tokio::select! {
            biased;
            _ = shutdown.changed() => return,
            sent = reply(&mut writer, &response) => {
                if !sent {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn lines(input: &[u8], limit: usize) -> Vec<Line> {
        let mut reader = BufReader::with_capacity(4, input);
        let mut lines = Vec::new();
        loop {
            let line = read_line(&mut reader, limit).await.unwrap();
            let done = matches!(line, Line::End | Line::TooLong);
            lines.push(line);
            if done {
                return lines;
            }
        }
    }

    #[tokio::test]
    async fn request_lines_are_bounded_and_checked() {
        assert_eq!(
            lines(b"status\n\xff\nlast", 16).await,
            [
                Line::Text("status".to_owned()),
                Line::NotUtf8,
                Line::Text("last".to_owned()),
                Line::End
            ]
        );
        assert_eq!(
            lines(b"0123456789abcdefg\nnext\n", 16).await,
            [Line::TooLong]
        );
        assert_eq!(
            lines(b"0123456789abcdef\n", 16).await,
            [Line::Text("0123456789abcdef".to_owned()), Line::End]
        );
    }
}
