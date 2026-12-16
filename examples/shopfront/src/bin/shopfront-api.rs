use std::net::{Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_postgres::Client;

const PROGRAM: &str = "shopfront-api";

struct Db {
    url: String,
    client: Mutex<Option<Arc<Client>>>,
}

impl Db {
    async fn client(&self) -> Result<Arc<Client>, tokio_postgres::Error> {
        let mut slot = self.client.lock().await;
        if let Some(client) = slot.as_ref().filter(|client| !client.is_closed()) {
            return Ok(Arc::clone(client));
        }
        let client = Arc::new(shopfront::connect_postgres(&self.url).await?);
        *slot = Some(Arc::clone(&client));
        Ok(client)
    }
}

#[derive(Deserialize)]
struct NewItem {
    name: String,
}

#[derive(Serialize)]
struct Item {
    id: i64,
    name: String,
}

struct DbError(tokio_postgres::Error);

impl From<tokio_postgres::Error> for DbError {
    fn from(error: tokio_postgres::Error) -> Self {
        DbError(error)
    }
}

impl IntoResponse for DbError {
    fn into_response(self) -> Response {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("database error: {}\n", shopfront::describe(&self.0)),
        )
            .into_response()
    }
}

async fn healthz(State(db): State<Arc<Db>>) -> Result<&'static str, DbError> {
    db.client().await?.simple_query("SELECT 1").await?;
    Ok("ok\n")
}

async fn list_items(State(db): State<Arc<Db>>) -> Result<Json<Vec<Item>>, DbError> {
    let rows = db
        .client()
        .await?
        .query("SELECT id, name FROM items ORDER BY id", &[])
        .await?;
    let items = rows
        .iter()
        .map(|row| Item {
            id: row.get(0),
            name: row.get(1),
        })
        .collect();
    Ok(Json(items))
}

async fn create_item(
    State(db): State<Arc<Db>>,
    Json(new_item): Json<NewItem>,
) -> Result<(StatusCode, Json<Item>), DbError> {
    let row = db
        .client()
        .await?
        .query_one(
            "INSERT INTO items (name) VALUES ($1) RETURNING id, name",
            &[&new_item.name],
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(Item {
            id: row.get(0),
            name: row.get(1),
        }),
    ))
}

#[tokio::main]
async fn main() -> ExitCode {
    let config = match shopfront::load_config() {
        Ok(config) => config,
        Err(error) => return shopfront::fail(PROGRAM, error),
    };
    let port = match shopfront::required_env("PORT") {
        Ok(port) => port,
        Err(error) => return shopfront::fail(PROGRAM, error),
    };
    let Ok(port) = port.parse::<u16>() else {
        return shopfront::fail(PROGRAM, format!("PORT must be a port number, got {port:?}"));
    };

    let db = Arc::new(Db {
        url: config.database_url,
        client: Mutex::new(None),
    });
    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/items", get(list_items).post(create_item))
        .with_state(db);

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(error) => return shopfront::fail(PROGRAM, format!("cannot listen on {addr}: {error}")),
    };
    println!("listening on http://{addr}");

    match axum::serve(listener, app)
        .with_graceful_shutdown(shopfront::shutdown_signal())
        .await
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => shopfront::fail(PROGRAM, error),
    }
}
