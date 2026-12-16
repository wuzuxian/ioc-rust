//! Web demo beans: a controller with route annotations, its backing
//! repository, and the HTTP server wiring.

use std::sync::Arc;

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

#[controller]
pub struct UserController {
    #[inject]
    pub(crate) repo: Arc<dyn UserRepo>,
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
