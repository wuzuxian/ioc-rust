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
        // Demo data set: only a handful of ids resolve.
        if id <= 0 {
            return Err(SpringError::Other {
                message: format!("invalid user id {id}"),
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
            message: format!("`{raw_id}` is not a numeric user id"),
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

    /// Async handler: awaited natively on the axum event loop.
    #[get("/async/users/{id}")]
    pub async fn get_user_async(&self, request: Request) -> SpringResult<Response> {
        let raw_id = request.path_param("id")?.to_string();
        let id: i64 = raw_id.parse().map_err(|_| SpringError::Other {
            message: format!("`{raw_id}` is not a numeric user id"),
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
}

/// Client stub built by an async `#[bean]` factory: the container awaits the
/// connection setup during refresh.
pub struct RemoteClient {
    pub(crate) endpoint: String,
}

#[configuration]
pub(crate) struct WebConfig {
    #[value("spring.http.server.addr", default = ":9090")]
    pub(crate) addr: String,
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
    ) -> SpringResult<Arc<spring_web_axum::AxumWebServer>> {
        let server = AxumWebServer::new(routes, &self.addr)?;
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
