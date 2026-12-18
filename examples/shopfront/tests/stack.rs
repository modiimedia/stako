use std::time::Duration;

const NEEDS_STACK: &str =
    "needs a stack: stako run --profile test -- cargo test -p shopfront --test stack -- --ignored";

async fn count(client: &tokio_postgres::Client) -> i64 {
    client
        .query_one("SELECT count(*) FROM items", &[])
        .await
        .unwrap()
        .get(0)
}

fn config() -> shopfront::Config {
    shopfront::load_config().unwrap_or_else(|error| panic!("{error}. This test {NEEDS_STACK}"))
}

#[tokio::test]
#[ignore = "needs a stack: stako run --profile test -- cargo test -p shopfront --test stack -- --ignored"]
async fn a_fresh_stack_has_its_own_empty_database() {
    let config = config();
    let client = shopfront::connect_postgres(&config.database_url)
        .await
        .unwrap();
    assert_eq!(count(&client).await, 0, "another stack's rows are visible");
    for n in 0..50 {
        client
            .execute(
                "INSERT INTO items (name) VALUES ($1)",
                &[&format!("row {n}")],
            )
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        count(&client).await,
        50,
        "another stack wrote to this database"
    );
}

#[tokio::test]
#[ignore = "needs a stack: stako run --profile test -- cargo test -p shopfront --test stack -- --ignored"]
async fn a_fresh_stack_has_its_own_empty_redis() {
    let config = config();
    let mut redis = config
        .redis
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let size = redis::cmd("DBSIZE")
        .query_async::<i64>(&mut redis)
        .await
        .unwrap();
    assert_eq!(size, 0, "another stack's keys are visible");
    redis::cmd("SET")
        .arg("shopfront:test")
        .arg(std::process::id())
        .query_async::<()>(&mut redis)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let size = redis::cmd("DBSIZE")
        .query_async::<i64>(&mut redis)
        .await
        .unwrap();
    assert_eq!(size, 1, "another stack wrote to this Redis");
}
