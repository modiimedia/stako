mod builds;
mod commands;
mod lifecycle;
mod logs;
mod run;
mod support;

#[test]
fn listener_harness() {
    support::run_listener_harness();
}

pub const SIMPLE: &str = r#"version: 1
name: demo
env:
  GREETING: "hello world"
  WEB_URL: "{{ web.url }}"
services:
  web:
    run: ["sh", "-c", "echo web up on $PORT; exec sleep 300"]
    port: 8000
    url: "http://127.0.0.1:{{ self.port }}"
    env: { PORT: "{{ self.port }}" }
    health: { log: "web up" }
  worker:
    run: ["sh", "-c", "echo worker ready; exec sleep 300"]
    after: [web]
    health: { log: "worker ready" }
profiles:
  web-only: [web]
"#;
