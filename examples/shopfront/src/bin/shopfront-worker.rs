use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

const PROGRAM: &str = "shopfront-worker";

fn say(line: std::fmt::Arguments<'_>) -> bool {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .is_ok()
}

#[tokio::main]
async fn main() -> ExitCode {
    let config = match shopfront::load_config() {
        Ok(config) => config,
        Err(error) => return shopfront::fail(PROGRAM, error),
    };
    let stack = std::env::var("STAKO_STACK").unwrap_or_else(|_| "unknown".to_owned());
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
    let mut redis = match config.redis.get_multiplexed_async_connection().await {
        Ok(redis) => redis,
        Err(error) => {
            return shopfront::fail(
                PROGRAM,
                format!("cannot reach Redis: {}", shopfront::describe(&error)),
            );
        }
    };
    redis.set_response_timeout(Duration::from_secs(5));
    if let Err(error) = redis::cmd("PING").query_async::<String>(&mut redis).await {
        return shopfront::fail(
            PROGRAM,
            format!("Redis PING failed: {}", shopfront::describe(&error)),
        );
    }

    if !say(format_args!("worker ready")) {
        return ExitCode::FAILURE;
    }

    let shutdown = shopfront::shutdown_signal();
    tokio::pin!(shutdown);
    let mut brpop = redis::cmd("BRPOP");
    brpop.arg(shopfront::JOBS_KEY).arg(1);
    loop {
        let next = brpop.query_async::<Option<(String, i64)>>(&mut redis);
        let job = tokio::select! {
            _ = &mut shutdown => return ExitCode::SUCCESS,
            job = next => job,
        };
        let id = match job {
            Ok(Some((_, id))) => id,
            Ok(None) => continue,
            Err(error) => {
                return shopfront::fail(
                    PROGRAM,
                    format!("Redis BRPOP failed: {}", shopfront::describe(&error)),
                );
            }
        };
        if let Err(error) = client
            .execute(
                "UPDATE items SET processed_by = $1 WHERE id = $2",
                &[&stack, &id],
            )
            .await
        {
            return shopfront::fail(
                PROGRAM,
                format!("cannot mark item {id}: {}", shopfront::describe(&error)),
            );
        }
        if !say(format_args!("processed item {id}")) {
            return ExitCode::FAILURE;
        }
    }
}
