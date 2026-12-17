use std::process::ExitCode;
use std::time::Instant;

const PROGRAM: &str = "shopfront-bench";

#[tokio::main]
async fn main() -> ExitCode {
    let api_url = match shopfront::required_env("API_URL") {
        Ok(url) => url,
        Err(error) => return shopfront::fail(PROGRAM, error),
    };
    let requests: u32 = match std::env::args().nth(1).map(|count| count.parse()) {
        None => 200,
        Some(Ok(count)) if count > 0 => count,
        Some(_) => return shopfront::fail(PROGRAM, "usage: shopfront-bench [REQUESTS]"),
    };
    let mut timings = Vec::with_capacity(requests as usize);
    for _ in 0..requests {
        let started = Instant::now();
        match shopfront::http_request(&api_url, "GET", "/items", None).await {
            Ok(response) if response.status == 200 => {}
            Ok(response) => {
                return shopfront::fail(
                    PROGRAM,
                    format!("GET /items answered {}: {}", response.status, response.body),
                );
            }
            Err(error) => return shopfront::fail(PROGRAM, format!("GET /items failed: {error}")),
        }
        timings.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    timings.sort_by(f64::total_cmp);
    let median = timings[timings.len() / 2];
    let p95 = timings[(timings.len() * 95 / 100).min(timings.len() - 1)];
    println!("{{\"requests\":{requests},\"median_ms\":{median:.3},\"p95_ms\":{p95:.3}}}");
    ExitCode::SUCCESS
}
