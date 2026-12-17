use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use spring_core::dashboard::DashboardOptions;
use spring_core::{BeanDefinition, Config, Container};

fn request(url: &str, method: &str, path: &str) -> (u16, String) {
    let mut last_error = None;
    for attempt in 0..5 {
        match request_once(url, method, path) {
            Ok(result) => return result,
            Err(error) => {
                last_error = Some(error);
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
    panic!("dashboard request failed: {last_error:?}");
}

fn request_once(url: &str, method: &str, path: &str) -> std::io::Result<(u16, String)> {
    let address = url.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nX-Spring-Dashboard: 1\r\nContent-Length: 0\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    let body = response
        .split("\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .to_string();
    Ok((status, body))
}

#[test]
fn dashboard_serves_beans_and_supports_actions() {
    let config = Config::from_toml_str(
        r#"
        [demo]
        secret = "hunter2"
        visible = "ok"
        "#,
    )
    .unwrap();
    let definition = BeanDefinition::builder("greeter")
        .type_name("Greeter")
        .factory(|_| Ok(Arc::new("hello".to_string())))
        .build();
    let container = Arc::new(Container::new(config, vec![definition]).unwrap());
    let dashboard = container
        .start_dashboard(DashboardOptions {
            host: "127.0.0.1".to_string(),
            port: 0,
        })
        .unwrap();
    let url = dashboard.url().to_string();

    let (status, body) = request(&url, "GET", "/api/overview");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"bean_count\":1"), "{body}");

    let (status, body) = request(&url, "GET", "/api/beans");
    assert_eq!(status, 200);
    assert!(body.contains("\"status\":\"defined\""), "{body}");
    assert!(
        body.contains("\"effective_type_name\":\"Greeter\""),
        "{body}"
    );

    let (status, body) = request(&url, "POST", "/api/beans/greeter/instantiate");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"ok\":true"), "{body}");

    let (status, body) = request(&url, "GET", "/api/beans");
    assert_eq!(status, 200);
    assert!(body.contains("\"status\":\"created\""), "{body}");

    let (status, body) = request(&url, "POST", "/api/beans/greeter/refresh");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"ok\":true"), "{body}");

    let (status, _) = request(&url, "GET", "/api/beans/missing");
    assert_eq!(status, 404);

    let (status, body) = request(&url, "GET", "/api/config");
    assert_eq!(status, 200);
    assert!(body.contains("\"secret\":\"********\""), "{body}");
    assert!(body.contains("\"visible\":\"ok\""), "{body}");

    let (status, body) = request(&url, "POST", "/api/shutdown");
    assert_eq!(status, 200, "{body}");
    assert!(container.is_shutdown_requested());

    dashboard.stop();
}

#[test]
fn dashboard_serves_wiring_decisions_and_bean_summaries() {
    let definition = BeanDefinition::builder("greeter")
        .type_name("Greeter")
        .wiring(vec![spring_core::WiringInfo {
            owner: "greeter".to_string(),
            site: "field `repository`".to_string(),
            requested: "trait `GreetingRepository`".to_string(),
            candidates: vec!["inMemory".to_string(), "redis".to_string()],
            selected: vec!["inMemory".to_string()],
            reason: "primary candidate".to_string(),
        }])
        .factory(|_| Ok(Arc::new("hello".to_string())))
        .build();
    let container = Arc::new(Container::new(Config::empty(), vec![definition]).unwrap());
    let dashboard = container
        .start_dashboard(DashboardOptions {
            host: "127.0.0.1".to_string(),
            port: 0,
        })
        .unwrap();
    let url = dashboard.url().to_string();

    let (status, body) = request(&url, "GET", "/api/wiring");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"count\":1"), "{body}");
    assert!(body.contains("\"owner\":\"greeter\""), "{body}");
    assert!(
        body.contains("\"candidates\":[\"inMemory\",\"redis\"]"),
        "{body}"
    );
    assert!(body.contains("\"selected\":[\"inMemory\"]"), "{body}");
    assert!(body.contains("\"reason\":\"primary candidate\""), "{body}");

    let (status, body) = request(&url, "GET", "/api/beans");
    assert_eq!(status, 200);
    assert!(body.contains("\"site\":\"field `repository`\""), "{body}");

    dashboard.stop();
}

#[test]
fn dashboard_root_serves_single_page_app() {
    let definition = BeanDefinition::builder("thing")
        .factory(|_| Ok(Arc::new(1u8)))
        .build();
    let container = Arc::new(Container::new(Config::empty(), vec![definition]).unwrap());
    let dashboard = container
        .start_dashboard(DashboardOptions {
            host: "127.0.0.1".to_string(),
            port: 0,
        })
        .unwrap();

    let (status, body) = request(dashboard.url(), "GET", "/");
    assert_eq!(status, 200);
    assert!(
        body.contains("Spring Rust Console"),
        "{}",
        &body[..body.len().min(200)]
    );
    dashboard.stop();
}
#[test]
fn dashboard_aspects_carry_the_async_marker() {
    let definition = BeanDefinition::builder("timingAspect")
        .role(spring_core::BeanRole::Aspect)
        .advices(vec![
            spring_core::AdviceInfo {
                kind: "around".to_string(),
                method: "around".to_string(),
                pointcut: "AsyncRepo.load".to_string(),
                order: 5,
                is_async: true,
            },
            spring_core::AdviceInfo {
                kind: "before".to_string(),
                method: "before".to_string(),
                pointcut: "SyncRepo.load".to_string(),
                order: 3,
                is_async: false,
            },
        ])
        .factory(|_| Ok(Arc::new(1u8)))
        .build();
    let container = Arc::new(Container::new(Config::empty(), vec![definition]).unwrap());
    let dashboard = container
        .start_dashboard(DashboardOptions {
            host: "127.0.0.1".to_string(),
            port: 0,
        })
        .unwrap();
    let url = dashboard.url().to_string();

    let (status, body) = request(&url, "GET", "/api/aspects");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"is_async\":true"), "{body}");
    assert!(body.contains("\"is_async\":false"), "{body}");

    dashboard.stop();
}

#[test]
fn post_without_dashboard_header_is_rejected() {
    let definition = BeanDefinition::builder("thing")
        .factory(|_| Ok(Arc::new(1u8)))
        .build();
    let container = Arc::new(Container::new(Config::empty(), vec![definition]).unwrap());
    let dashboard = container
        .start_dashboard(DashboardOptions {
            host: "127.0.0.1".to_string(),
            port: 0,
        })
        .unwrap();
    let address = dashboard.url().strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "POST /api/beans/thing/refresh HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    dashboard.stop();
}
