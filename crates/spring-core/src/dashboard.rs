use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, StatusCode};

use crate::bean::{AdviceInfo, BeanDefinition, WiringInfo};
use crate::container::RuntimeState;
use crate::event::BeanEvent;
use crate::lifecycle::{AppContext, ReadySignal, Server};
use crate::{Container, SpringError, SpringResult};

#[derive(Clone, Debug)]
pub struct DashboardOptions {
    pub host: String,
    pub port: u16,
}

impl Default for DashboardOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8090,
        }
    }
}

/// The dashboard as a regular [`Server`]: it binds its listener when
/// constructed, reports ready once it can serve, and stops when the root
/// context is cancelled or [`Server::stop`] is called.
pub struct DashboardServer {
    container: Arc<Container>,
    http: Mutex<Option<tiny_http::Server>>,
    url: String,
    shutdown: Arc<AtomicBool>,
}

impl DashboardServer {
    pub fn new(container: Arc<Container>, options: DashboardOptions) -> SpringResult<Self> {
        let server =
            tiny_http::Server::http((options.host.as_str(), options.port)).map_err(|error| {
                SpringError::Dashboard {
                    message: format!(
                        "cannot bind dashboard to {}:{}: {error}",
                        options.host, options.port
                    ),
                }
            })?;

        let socket = server.server_addr().to_ip();
        let display_host = match socket {
            Some(address) if !address.ip().is_unspecified() => address.ip().to_string(),
            _ => "127.0.0.1".to_string(),
        };
        let display_port = socket.map(|address| address.port()).unwrap_or(options.port);
        let url = format!("http://{display_host}:{display_port}");

        Ok(Self {
            container,
            http: Mutex::new(Some(server)),
            url,
            shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

impl Server for DashboardServer {
    fn name(&self) -> &str {
        "dashboard"
    }

    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        self.container.events().emit(
            "dashboard",
            None,
            format!("dashboard listening on {}", self.url),
        );
        println!("[spring] dashboard listening on {}", self.url);

        // The listener is already bound, so it is safe to report ready.
        ready.trigger_and_wait();

        let server = {
            let mut slot = self
                .http
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.take().ok_or_else(|| SpringError::Dashboard {
                message: "dashboard server was already started".to_string(),
            })?
        };

        while !self.shutdown.load(Ordering::SeqCst) && !ctx.is_cancelled() {
            match server.recv_timeout(Duration::from_millis(200)) {
                Ok(Some(request)) => handle_request(&self.container, request),
                Ok(None) => {}
                Err(error) => {
                    return Err(SpringError::Dashboard {
                        message: format!("dashboard server stopped: {error}"),
                    });
                }
            }
        }
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        self.request_shutdown();
        Ok(())
    }
}

pub struct DashboardHandle {
    url: String,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl DashboardHandle {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for DashboardHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Container {
    /// Starts the dashboard as a standalone server. Application code normally
    /// goes through `SpringApplication`, which starts it in the server phase.
    pub fn start_dashboard(
        self: &Arc<Self>,
        options: DashboardOptions,
    ) -> SpringResult<DashboardHandle> {
        let server = Arc::new(DashboardServer::new(self.clone(), options)?);
        let url = server.url().to_string();
        let stop = server.shutdown.clone();
        let ctx = self.context().clone();
        let signal = ReadySignal::new(1);
        let thread_server = server.clone();

        let join = thread::Builder::new()
            .name("spring-dashboard".to_string())
            .spawn(move || {
                if let Err(error) = thread_server.run(ctx, signal) {
                    thread_server.container.events().emit(
                        "dashboard_error",
                        None,
                        error.to_string(),
                    );
                }
            })
            .map_err(|error| SpringError::Dashboard {
                message: format!("cannot spawn dashboard thread: {error}"),
            })?;

        Ok(DashboardHandle {
            url,
            stop,
            join: Some(join),
        })
    }
}

fn handle_request(container: &Arc<Container>, request: Request) {
    let method = request.method().clone();
    let url = request.url().to_string();
    let (raw_path, raw_query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let path = percent_decode(raw_path, false);
    let query = parse_query(raw_query);
    let has_dashboard_header = request
        .headers()
        .iter()
        .any(|header| header.field.equiv("X-Spring-Dashboard") && header.value.as_str() == "1");

    let mut shutdown_after_response = false;
    let response = if method == Method::Post && !has_dashboard_header {
        api_error(
            403,
            "missing X-Spring-Dashboard header; actions must come from the dashboard UI",
        )
    } else {
        route(
            container,
            &method,
            &path,
            &query,
            &mut shutdown_after_response,
        )
    };
    let _ = request.respond(response);
    if shutdown_after_response {
        container.request_shutdown();
    }
}

fn route(
    container: &Arc<Container>,
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    shutdown_after_response: &mut bool,
) -> Response<std::io::Cursor<Vec<u8>>> {
    if path == "/" || path == "/index.html" {
        if method != &Method::Get && method != &Method::Head {
            return empty_response(405);
        }
        return html_response(DASHBOARD_HTML);
    }

    if path == "/api/health" {
        return json_value(200, &json!({"status": "UP"}));
    }

    if path == "/api/overview" {
        return json_value(200, &overview(container));
    }

    if path == "/api/beans" {
        return json_value(200, &beans(container));
    }

    if path == "/api/wiring" {
        return json_value(200, &wiring(container));
    }

    if let Some(rest) = path.strip_prefix("/api/beans/") {
        let mut segments = rest.split('/');
        let name = percent_decode(segments.next().unwrap_or_default(), false);
        let action = segments.next().unwrap_or_default();
        if name.is_empty() {
            return api_error(404, "bean name is required");
        }
        if action.is_empty() {
            return match bean_view(container, &name) {
                Some(view) => json_value(200, &view),
                None => api_error(404, &format!("no bean named `{name}`")),
            };
        }
        if method != &Method::Post {
            return api_error(405, "use POST for dashboard actions");
        }
        match action {
            "instantiate" => match container.instantiate(&name) {
                Ok(_) => match bean_view(container, &name) {
                    Some(view) => json_value(200, &json!({"ok": true, "bean": view})),
                    None => api_error(404, &format!("no bean named `{name}`")),
                },
                Err(error) => spring_error_response(error),
            },
            "refresh" => match container.refresh_bean(&name) {
                Ok(_) => match bean_view(container, &name) {
                    Some(view) => json_value(200, &json!({"ok": true, "bean": view})),
                    None => api_error(404, &format!("no bean named `{name}`")),
                },
                Err(error) => spring_error_response(error),
            },
            _ => api_error(404, &format!("unknown action `{action}`")),
        }
    } else if path == "/api/events" {
        let since = query
            .get("since")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        let limit = query
            .get("limit")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(300)
            .clamp(1, 1_000);
        let bean_filter = query.get("bean").cloned();
        let events = if since == 0 {
            container.events().tail(limit)
        } else {
            container.events().since(since, limit)
        };
        let events: Vec<BeanEvent> = match bean_filter {
            Some(name) => events
                .into_iter()
                .filter(|event| event.bean.as_deref() == Some(name.as_str()))
                .collect(),
            None => events,
        };
        json_value(
            200,
            &json!({
                "last_id": container.events().last_id(),
                "events": events,
            }),
        )
    } else if path == "/api/config" {
        json_value(
            200,
            &json!({
                "sources": container.config().sources(),
                "values": container.config().redacted(),
                "redacted": true,
            }),
        )
    } else if path == "/api/aspects" {
        json_value(200, &aspects(container))
    } else if path == "/api/graph" {
        json_value(200, &graph(container))
    } else if path == "/api/shutdown" {
        if method != &Method::Post {
            return api_error(405, "use POST to shut down the application");
        }
        *shutdown_after_response = true;
        json_value(200, &json!({"ok": true, "message": "shutdown requested"}))
    } else {
        api_error(404, "not found")
    }
}

#[derive(Serialize)]
pub struct Overview {
    pub app: String,
    pub version: String,
    pub started_at: u64,
    pub uptime_ms: u64,
    pub bean_count: usize,
    pub singleton_count: usize,
    pub prototype_count: usize,
    pub created: usize,
    pub creating: usize,
    pub failed: usize,
    pub pending: usize,
    pub resolutions: u64,
    pub config_sources: Vec<String>,
    pub aspect_count: usize,
}

#[derive(Serialize, Clone)]
pub struct BeanView {
    pub name: String,
    pub type_name: String,
    pub effective_type_name: String,
    pub role: String,
    pub scope: String,
    pub lazy: bool,
    pub primary: bool,
    pub status: String,
    pub created_at: Option<u64>,
    pub creation_ms: Option<f64>,
    pub resolutions: u64,
    pub error: Option<String>,
    pub dependencies: Vec<String>,
    pub dependents: Vec<String>,
    pub config_keys: Vec<String>,
    pub aspects: Vec<String>,
    pub advices: Vec<AdviceInfo>,
    pub wiring: Vec<WiringInfo>,
    pub source: String,
    pub proxied: bool,
    pub prototype_created: u64,
    pub prototype_failed: u64,
}

#[derive(Serialize)]
struct GraphNode {
    id: String,
    label: String,
    type_name: String,
    status: String,
    role: String,
    scope: String,
}

#[derive(Serialize)]
struct GraphEdge {
    from: String,
    to: String,
}

fn collect_views(container: &Container) -> Vec<BeanView> {
    let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
    for definition in container.definitions() {
        for dependency in &definition.dependencies {
            dependents
                .entry(dependency.clone())
                .or_default()
                .push(definition.name.clone());
        }
    }

    container
        .definitions()
        .iter()
        .map(|definition| view_for(container, definition, &dependents))
        .collect()
}

fn view_for(
    container: &Container,
    definition: &Arc<BeanDefinition>,
    dependents: &HashMap<String, Vec<String>>,
) -> BeanView {
    let state = container.runtime_state(definition);
    let mut view = BeanView {
        name: definition.name.clone(),
        type_name: definition.type_name.clone(),
        effective_type_name: definition.effective_type_name.clone(),
        role: definition.role.as_str().to_string(),
        scope: definition.scope.to_string(),
        lazy: definition.lazy,
        primary: definition.primary,
        status: "defined".to_string(),
        created_at: None,
        creation_ms: None,
        resolutions: 0,
        error: None,
        dependencies: definition.dependencies.clone(),
        dependents: dependents
            .get(&definition.name)
            .cloned()
            .unwrap_or_default(),
        config_keys: definition.config_keys.clone(),
        aspects: definition.aspects.clone(),
        advices: definition.advices.clone(),
        wiring: definition.wiring.clone(),
        source: definition.source.clone(),
        proxied: definition.is_proxied(),
        prototype_created: 0,
        prototype_failed: 0,
    };

    match state {
        RuntimeState::NotCreated => {}
        RuntimeState::Creating => {
            view.status = "creating".to_string();
        }
        RuntimeState::Created {
            created_at,
            duration_ms,
        } => {
            view.status = "created".to_string();
            view.created_at = Some(created_at);
            view.creation_ms = Some(duration_ms);
            view.resolutions = container.resolution_count(&definition.name);
        }
        RuntimeState::Failed(message) => {
            view.status = "failed".to_string();
            view.error = Some(message);
        }
        RuntimeState::Prototype {
            created,
            failed,
            last_created_at,
            last_duration_ms,
            last_error,
        } => {
            view.status = "prototype".to_string();
            view.created_at = last_created_at;
            view.creation_ms = last_duration_ms;
            view.error = last_error;
            view.prototype_created = created;
            view.prototype_failed = failed;
        }
    }

    view
}

fn bean_view(container: &Container, name: &str) -> Option<BeanView> {
    let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
    for definition in container.definitions() {
        for dependency in &definition.dependencies {
            dependents
                .entry(dependency.clone())
                .or_default()
                .push(definition.name.clone());
        }
    }
    let definition = container
        .definitions()
        .iter()
        .find(|definition| definition.name == name)?;
    Some(view_for(container, definition, &dependents))
}

fn beans(container: &Container) -> Value {
    let skipped: Vec<Value> = container
        .skipped()
        .iter()
        .map(|skipped| {
            json!({
                "name": skipped.name,
                "type_name": skipped.type_name,
                "condition": skipped.condition,
                "source": skipped.source,
            })
        })
        .collect();
    json!({ "beans": collect_views(container), "skipped": skipped })
}

fn overview(container: &Container) -> Overview {
    let views = collect_views(container);
    let app = container
        .config()
        .get_optional::<String>("spring.application.name")
        .ok()
        .flatten()
        .unwrap_or_else(|| "spring-rust-app".to_string());

    Overview {
        app,
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at: container.started_at_ms(),
        uptime_ms: container.uptime_ms(),
        bean_count: views.len(),
        singleton_count: views
            .iter()
            .filter(|view| view.scope == "singleton")
            .count(),
        prototype_count: views
            .iter()
            .filter(|view| view.scope == "prototype")
            .count(),
        created: views.iter().filter(|view| view.status == "created").count(),
        creating: views
            .iter()
            .filter(|view| view.status == "creating")
            .count(),
        failed: views.iter().filter(|view| view.status == "failed").count(),
        pending: views.iter().filter(|view| view.status == "defined").count(),
        resolutions: views.iter().map(|view| view.resolutions).sum(),
        config_sources: container.config().sources(),
        aspect_count: views.iter().filter(|view| view.role == "aspect").count(),
    }
}

fn aspects(container: &Container) -> Value {
    let mut list = Vec::new();
    for (bean, advice) in container.advice_for_inspection() {
        let definition = container.definition(&bean).ok();
        let active = definition
            .as_ref()
            .map(|definition| {
                matches!(
                    container.runtime_state(definition),
                    RuntimeState::Created { .. }
                )
            })
            .unwrap_or(false);
        list.push(json!({
            "bean": bean,
            "type_name": definition.as_ref().map(|definition| definition.type_name.clone()).unwrap_or_default(),
            "kind": advice.kind,
            "method": advice.method,
            "pointcut": advice.pointcut,
            "order": advice.order,
            "is_async": advice.is_async,
            "active": active,
        }));
    }
    json!({ "aspects": list })
}

/// Every resolved injection decision across all definitions, oldest
/// definition first — the runtime mirror of the generated wiring report.
fn wiring(container: &Container) -> Value {
    let entries: Vec<&WiringInfo> = container
        .definitions()
        .iter()
        .flat_map(|definition| definition.wiring.iter())
        .collect();
    json!({
        "decisions": entries,
        "count": entries.len(),
    })
}

fn graph(container: &Container) -> Value {
    let views = collect_views(container);
    let nodes: Vec<GraphNode> = views
        .iter()
        .map(|view| GraphNode {
            id: view.name.clone(),
            label: view.name.clone(),
            type_name: view.effective_type_name.clone(),
            status: view.status.clone(),
            role: view.role.clone(),
            scope: view.scope.clone(),
        })
        .collect();
    let edges: Vec<GraphEdge> = views
        .iter()
        .flat_map(|view| {
            view.dependencies.iter().map(|dependency| GraphEdge {
                from: dependency.clone(),
                to: view.name.clone(),
            })
        })
        .collect();
    json!({ "nodes": nodes, "edges": edges })
}

fn html_response(html: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut response = Response::from_string(html.to_string()).with_status_code(StatusCode(200));
    for header in security_headers("text/html; charset=utf-8") {
        response.add_header(header);
    }
    response
}

fn json_value<T: Serialize>(status: u16, value: &T) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_vec(value)
        .unwrap_or_else(|_| b"{\"error\":\"serialization failure\"}".to_vec());
    let mut response = Response::from_data(body).with_status_code(StatusCode(status));
    for header in security_headers("application/json; charset=utf-8") {
        response.add_header(header);
    }
    response
}

fn api_error(status: u16, message: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    json_value(status, &json!({"ok": false, "error": message}))
}

fn spring_error_response(error: SpringError) -> Response<std::io::Cursor<Vec<u8>>> {
    let status = match error {
        SpringError::MissingBean { .. } => 404,
        SpringError::TypeMismatch { .. }
        | SpringError::BeanState { .. }
        | SpringError::InvalidDefinition { .. } => 400,
        _ => 500,
    };
    api_error(status, &error.to_string())
}

fn empty_response(status: u16) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut response = Response::from_data(Vec::new()).with_status_code(StatusCode(status));
    for header in security_headers("text/plain; charset=utf-8") {
        response.add_header(header);
    }
    response
}

fn security_headers(content_type: &str) -> Vec<Header> {
    [
        ("Content-Type", content_type),
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        (
            "Content-Security-Policy",
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'",
        ),
        ("X-Frame-Options", "DENY"),
    ]
    .into_iter()
    .filter_map(|(name, value)| Header::from_bytes(name.as_bytes(), value.as_bytes()).ok())
    .collect()
}

fn parse_query(raw: &str) -> HashMap<String, String> {
    let mut query = HashMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        query.insert(percent_decode(key, true), percent_decode(value, true));
    }
    query
}

fn percent_decode(input: &str, plus_as_space: bool) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let high = hex_value(bytes[index + 1]);
                let low = hex_value(bytes[index + 2]);
                match (high, low) {
                    (Some(high), Some(low)) => {
                        output.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        output.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            b'+' if plus_as_space => {
                output.push(b' ');
                index += 1;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

const DASHBOARD_HTML: &str = include_str!("dashboard/index.html");
