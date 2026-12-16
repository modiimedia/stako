use std::collections::BTreeSet;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::broadcast::error::RecvError;

use crate::protocol::{
    ErrorKind, ErrorReply, PROTOCOL_VERSION, ProtocolError, Request, Response, decode_message,
    encode_message,
};
use crate::supervisor::{Shared, StartFailure};

async fn reply(writer: &mut OwnedWriteHalf, response: &Response) -> bool {
    let Ok(line) = encode_message(response) else {
        return false;
    };
    writer.write_all(line.as_bytes()).await.is_ok() && writer.flush().await.is_ok()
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
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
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
            Request::Restart { services } => match shared.restart(&services).await {
                Ok(services) => Response::Done { services },
                Err(error) => failure(error),
            },
            Request::Stop { services } => match shared.unknown_service(&services) {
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
                follow(&shared, services, lines, writer).await;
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
    mut lines: Lines<BufReader<OwnedReadHalf>>,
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
        tokio::select! {
            received = receiver.recv() => match received {
                Ok(line) => {
                    if wanted.contains(&line.service) && !reply(&mut writer, &Response::Log(line)).await {
                        return;
                    }
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            },
            read = lines.next_line() => match read {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return,
            },
            _ = shutdown.changed() => return,
        }
    }
}
