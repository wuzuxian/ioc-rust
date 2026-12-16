//! Web demo beans: a controller with route annotations, its backing
//! repository, async variants of both, and the HTTP server wiring.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use spring::prelude::*;
use spring_web::prelude::*;
use spring_web_axum::AxumWebServer;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: Option<String>,
}

pub trait UserRepo: Send + Sync {
    fn find(&self, id: i64) -> SpringResult<User>;
    fn all(&self) -> SpringResult<Vec<User>>;
    fn create(&self, user: User) -> SpringResult<User>;
    fn search(&self, keyword: &str) -> SpringResult<Vec<User>>;
}

#[repository]
pub struct InMemoryUserRepo {
    #[value("web-demo.next-id", default = 100)]
    pub(crate) next_id: i64,
}

impl UserRepo for InMemoryUserRepo {
    fn find(&self, id: i64) -> SpringResult<User> {
        // Demo data set: ids resolve up to 999; below 1 is a validation
        // error, above 999 is a (demonstrative) miss.
        if id <= 0 {
            return Err(SpringError::Other {
                message: format!("invalid user id {id}"),
            });
        }
        if id >= 1000 {
            return Err(SpringError::Other {
                message: format!("user {id} not found"),
            });
        }
        Ok(User {
            id,
            name: format!("user-{id}"),
            email: Some(format!("user-{id}@example.com")),
        })
    }

    fn all(&self) -> SpringResult<Vec<User>> {
        Ok((1..=3).map(|id| self.find(id).expect("in range")).collect())
    }

    fn create(&self, user: User) -> SpringResult<User> {
        Ok(User {
            id: self.next_id,
            ..user
        })
    }

    fn search(&self, keyword: &str) -> SpringResult<Vec<User>> {
        Ok(self
            .all()?
            .into_iter()
            .filter(|user| user.name.contains(keyword))
            .collect())
    }
}

/// Async counterpart of [`UserRepo`]: handlers `.await` it on the event loop.
#[async_trait]
pub trait AsyncUserRepo: Send + Sync {
    async fn find_delayed(&self, id: i64, delay: Duration) -> SpringResult<User>;
}

#[repository]
pub struct SlowAsyncUserRepo;

#[async_trait]
impl AsyncUserRepo for SlowAsyncUserRepo {
    async fn find_delayed(&self, id: i64, delay: Duration) -> SpringResult<User> {
        // Simulated remote IO: this runs on the shared async runtime.
        tokio::time::sleep(delay).await;
        Ok(User {
            id,
            name: format!("async-user-{id}"),
            email: Some(format!("user-{id}@example.com")),
        })
    }
}

/// Async AOP: wraps `AsyncUserRepo.find_delayed` on the async advice chain.
/// The proxy transparently replaces the injected `Arc<dyn AsyncUserRepo>`,
/// so the controller needs no changes; the advice itself awaits
/// `proceed_async()` around the simulated remote call.
#[aspect(order = 5)]
pub struct AsyncTimingAspect;

impl AsyncTimingAspect {
    #[around("AsyncUserRepo.find_delayed")]
    pub(crate) async fn around(
        &self,
        pjp: &AsyncProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        let started = std::time::Instant::now();
        let result = pjp.proceed_async().await?;
        println!(
            "[async-aop] AsyncUserRepo.find_delayed took {:?}",
            started.elapsed()
        );
        Ok(result)
    }
}

#[controller]
pub struct UserController {
    #[inject]
    pub(crate) repo: Arc<dyn UserRepo>,
    #[inject]
    pub(crate) async_repo: Arc<dyn AsyncUserRepo>,
    #[inject]
    pub(crate) remote: Arc<RemoteClient>,
}

impl UserController {
    #[get("/users/{id}")]
    pub fn get_user(&self, request: Request) -> SpringResult<Response> {
        let raw_id = request.path_param("id")?.to_string();
        let id: i64 = raw_id.parse().map_err(|_| SpringError::Other {
            message: format!("invalid user id `{raw_id}`"),
        })?;
        let user = self.repo.find(id)?;
        Response::json(200, &user)
    }

    #[get("/users")]
    pub fn list_users(&self, request: Request) -> SpringResult<Response> {
        let users = match request.query_param("keyword") {
            Some(keyword) if !keyword.is_empty() => self.repo.search(&keyword)?,
            _ => self.repo.all()?,
        };
        Response::json(200, &users)
    }

    #[post("/users")]
    pub fn create_user(&self, request: Request) -> SpringResult<Response> {
        let mut user: User = request.json()?;
        if user.name.trim().is_empty() {
            return Ok(Response::error(422, "`name` must not be blank"));
        }
        user.id = 0;
        let created = self.repo.create(user)?;
        Response::json(201, &created)
    }

    #[delete("/users/{id}")]
    pub fn delete_user(&self, request: Request) -> SpringResult<Response> {
        let id: i64 = request
            .path_param("id")?
            .parse()
            .map_err(|_| SpringError::Other {
                message: "user id must be numeric".to_string(),
            })?;
        let user = self.repo.find(id)?;
        Response::json(200, &serde_json::json!({ "deleted": user.id }))
    }

    /// Async handler: awaited natively on the axum event loop, together with
    /// the async middleware wrapping it (no `spawn_blocking` bridging).
    #[get("/async/users/{id}", middleware = "asyncTimingMiddleware")]
    pub async fn get_user_async(&self, request: Request) -> SpringResult<Response> {
        let raw_id = request.path_param("id")?.to_string();
        let id: i64 = raw_id.parse().map_err(|_| SpringError::Other {
            message: format!("invalid user id `{raw_id}`"),
        })?;
        let user = self
            .async_repo
            .find_delayed(id, Duration::from_millis(20))
            .await?;
        Response::json(
            200,
            &serde_json::json!({ "user": user, "served_by": self.remote.endpoint }),
        )
    }

    /// Reads the `CurrentUser` extension the auth middleware installed.
    #[get("/me", middleware = "authMiddleware")]
    pub fn me(&self, request: Request) -> SpringResult<Response> {
        let Some(user) = request.extension::<CurrentUser>() else {
            return Ok(Response::error(401, "not authenticated"));
        };
        Response::json(200, &serde_json::json!({ "user": *user }))
    }

    /// Server-sent events: chunks are written as they are produced, no
    /// buffering. The producer stops early when the client disconnects
    /// (`tx.send` fails once the receiver is gone).
    #[get("/stream/ticks")]
    pub async fn stream_ticks(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        let (tx, rx) = tokio::sync::mpsc::channel::<SpringResult<Vec<u8>>>(8);
        tokio::spawn(async move {
            for tick in 0..5u32 {
                let payload = format!("data: tick {tick}\n\n");
                if tx.send(Ok(payload.into_bytes())).await.is_err() {
                    // Client went away — stop producing.
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
        Ok(
            Response::stream(200, Box::pin(stream) as spring_web::BodyStream)
                .with_header("content-type", "text/event-stream"),
        )
    }
}

/// Request-scoped identity installed by `AuthMiddleware` and read by the
/// handler — no route signature changes needed.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CurrentUser {
    pub name: String,
    pub role: String,
}

/// Sync route middleware: checks the `x-api-key` header and publishes the
/// authenticated user as a request extension before the handler runs.
#[service]
pub struct AuthMiddleware;

impl Middleware for AuthMiddleware {
    fn process(
        &self,
        request: Request,
        next: &dyn Fn(Request) -> SpringResult<Response>,
    ) -> SpringResult<Response> {
        let api_key = match request.header("x-api-key") {
            Some(api_key) => api_key.to_string(),
            None => return Ok(Response::error(401, "missing `x-api-key` header")),
        };
        let mut request = request;
        request.set_extension(CurrentUser {
            name: format!("key-{api_key}"),
            role: if api_key == "admin-key" {
                "admin"
            } else {
                "reader"
            }
            .to_string(),
        });
        next(request)
    }
}

/// Maps domain errors onto HTTP statuses, injected into the web server as
/// `Option<Arc<dyn ErrorEncoder>>`. Without an encoder every handler failure
/// stays a 500 JSON body.
#[service]
pub struct DemoErrorEncoder;

impl ErrorEncoder for DemoErrorEncoder {
    fn encode(&self, error: &SpringError) -> Response {
        match error {
            // A missing/disabled bean means the resource does not exist in
            // this deployment.
            SpringError::MissingBean { .. }
            | SpringError::NoBeanOfType { .. }
            | SpringError::ConditionNotMet { .. } => Response::error(404, error.to_string()),
            // Request-shape problems carry the `invalid` marker.
            SpringError::Other { message } if message.starts_with("invalid") => {
                Response::error(422, error.to_string())
            }
            // Domain misses say `not found`.
            SpringError::Other { message } if message.contains("not found") => {
                Response::error(404, error.to_string())
            }
            _ => default_error_response(error),
        }
    }
}

/// Client stub built by an async `#[bean]` factory: the container awaits the
/// connection setup during refresh.
pub struct RemoteClient {
    pub(crate) endpoint: String,
}

/// Async route middleware: runs natively on the event loop next to the async
/// handler it wraps, timing the downstream chain into a response header.
#[service]
pub struct AsyncTimingMiddleware;

#[async_trait]
impl AsyncMiddleware for AsyncTimingMiddleware {
    async fn process(&self, request: Request, next: AsyncNext) -> SpringResult<Response> {
        let started = std::time::Instant::now();
        let mut response = next(request).await?;
        response.set_header("x-elapsed-ms", started.elapsed().as_millis().to_string());
        Ok(response)
    }
}

#[configuration]
pub(crate) struct WebConfig {
    #[value("spring.http.server.addr", default = ":9090")]
    pub(crate) addr: String,
    #[value("spring.http.server.drain-timeout-ms", default = 500)]
    pub(crate) drain_timeout_ms: u64,
}

impl WebConfig {
    /// Enabled unless `spring.http.server.enabled = false`: the property may
    /// be absent (default on) or explicitly `true`.
    #[bean(server)]
    #[conditional(any(
        not(property = "spring.http.server.enabled"),
        property = "spring.http.server.enabled",
        value = "true"
    ))]
    pub(crate) fn http_server(
        &self,
        routes: Arc<RouteTable>,
        // Optional by type: absent when no `ErrorEncoder` bean exists, so a
        // plain app keeps the default 500 JSON error encoding.
        error_encoder: Option<Arc<dyn ErrorEncoder>>,
    ) -> SpringResult<Arc<spring_web_axum::AxumWebServer>> {
        let server = AxumWebServer::new(routes, &self.addr)?
            .with_error_encoder(error_encoder)
            .with_drain_timeout(Duration::from_millis(self.drain_timeout_ms));
        Ok(Arc::new(server))
    }
}

#[configuration]
pub(crate) struct AsyncConfig;

impl AsyncConfig {
    /// Async bean factory: the generated factory bridges the future with
    /// `async_rt::block_on`, so refresh awaits the "connection".
    #[bean]
    pub(crate) async fn remote_client(&self) -> SpringResult<Arc<RemoteClient>> {
        tokio::time::sleep(Duration::from_millis(10)).await;
        Ok(Arc::new(RemoteClient {
            endpoint: "https://demo.internal".to_string(),
        }))
    }
}

/// Async one-shot start-up task: executed by the runner phase through
/// `AsyncRunnerAdapter`.
#[service]
pub struct WarmupTasks;

#[async_trait]
impl AsyncRunner for WarmupTasks {
    async fn run(&self, _ctx: &AppContext) -> SpringResult<()> {
        tokio::time::sleep(Duration::from_millis(10)).await;
        Ok(())
    }
}
