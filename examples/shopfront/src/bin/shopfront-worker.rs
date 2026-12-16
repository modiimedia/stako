use std::io::Write;
use std::process::ExitCode;

const PROGRAM: &str = "shopfront-worker";

#[tokio::main]
async fn main() -> ExitCode {
    let config = match shopfront::load_config() {
        Ok(config) => config,
        Err(error) => return shopfront::fail(PROGRAM, error),
    };
    let client = match shopfront::connect_postgres(&config.database_url).await {
        Ok(client) => client,
        Err(error) => {
            return shopfront::fail(
                PROGRAM,
                format!("cannot reach Postgres: {}", shopfront::describe(&error)),
            );
        }
    };
    if let Err(error) = client.simple_query("SELECT 1").await {
        return shopfront::fail(
            PROGRAM,
            format!("Postgres query failed: {}", shopfront::describe(&error)),
        );
    }
    if let Err(error) = shopfront::redis_ping(&config.redis_addr).await {
        return shopfront::fail(
            PROGRAM,
            format!("cannot reach Redis at {}: {error}", config.redis_addr),
        );
    }

    let mut stdout = std::io::stdout().lock();
    if writeln!(stdout, "worker ready")
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    drop(stdout);

    shopfront::shutdown_signal().await;
    ExitCode::SUCCESS
}
