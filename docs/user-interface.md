# Rust Spring 用户接口文档

适用版本：`0.1.0`

本文档列出框架对使用者暴露的全部主要接口：注解、CLI、生成代码、运行时 Rust API、配置、Dashboard Web 界面 / HTTP API，以及跨 crate 库 Bean 的元数据契约。所有示例默认通过 facade crate `spring` 使用：

```toml
[dependencies]
spring = { path = "crates/spring" }
serde = { version = "1", features = ["derive"] }
```

> 注解只是元数据。修改注解后必须运行 `cargo spring generate` 重新生成装配代码；`cargo spring dev` 会自动先生成再运行。

## 目录

1. [接口总览](#1-接口总览)
2. [注解接口](#2-注解接口)
3. [CLI 接口](#3-cli-接口)
4. [代码生成库 API](#4-代码生成库-api)
5. [生成代码契约](#5-生成代码契约)
6. [运行时 Rust API](#6-运行时-rust-api)
7. [配置接口](#7-配置接口)
8. [Web 控制台与 HTTP API](#8-web-控制台与-http-api)
9. [跨 crate 库 Bean 接口](#9-跨-crate-库-bean-接口)
10. [诊断与错误](#10-诊断与错误)
11. [完整示例](#11-完整示例)
12. [版本与稳定性](#12-版本与稳定性)

---

## 1. 接口总览

| 接口 | 入口 | 用途 |
| --- | --- | --- |
| 注解 | `spring::prelude::*` | 声明 Bean、注入、配置、AOP、生命周期 |
| CLI | `cargo spring <command>` | 脚手架、扫描、生成、校验、运行 |
| 生成代码 | `src/generated/mod.rs` | `definitions()`、类型化访问器、代理 |
| 运行时 Rust API | `SpringApplication` / `Container` / `Config` | 启动、获取 Bean、配置、事件、关闭 |
| 配置 | `application.toml` / 环境变量 / `Config` | 分层配置与注入 |
| Web 控制台 | `http://host:port/` | 查看 Bean、依赖、事件、配置、切面 |
| Dashboard HTTP API | `/api/*` | 程序化读取状态、实例化/刷新、停机 |
| 库元数据 | `beans.json` + `generated::definitions()` | 跨 crate Bean 发现与注入 |

---

## 2. 注解接口

### 2.1 类型级注解

| 注解 | 说明 |
| --- | --- |
| `#[component]` | 普通组件 Bean |
| `#[service]` | 服务组件 Bean |
| `#[repository]` | 仓储组件 Bean |
| `#[controller]` | 控制器角色；路由注解（`#[get]` 等）的唯一合法宿主 |
| `#[configuration]` | 配置类/普通组件，常与 `#[config_properties]` 连用 |
| `#[aspect]` | 切面 Bean，扫描通知方法 |
| `#[config_properties(prefix = "app")]` | 用 serde 绑定 `app` 子树；也可单独作为配置 Bean |

通用参数：

```rust
#[service(
    name = "greetingService",   // 默认是结构体名首字母小写
    scope = "singleton",        // singleton | prototype
    lazy,                       // 等价于 lazy = true
    primary
)]
```

也可以拆开写：

```rust
#[service]
#[scope("prototype")]
#[lazy]
#[primary]
pub struct JobWorker { /* ... */ }
```

`#[order(N)]` 只影响切面/通知顺序（数字小的在外层执行），普通 Bean 上使用会收到警告。

`#[config_properties]` 示例：

```rust
#[configuration]
#[config_properties(prefix = "app")]
#[derive(Debug, serde::Deserialize)]
pub struct AppSettings {
    pub name: String,
    pub workers: u16,
}
```

`AppSettings` 会作为 configuration Bean 注册，配置值来自 `[app]` 表；字段不需要 `#[inject]` / `#[value]`。

### 2.2 字段注解

`#[inject]` / `#[value]` 是 `SpringBean` derive 的辅助属性，不需要单独导入。字段必须是 `pub` 或 `pub(crate)`。

```rust
#[service]
pub struct GreetingServiceImpl {
    #[inject]
    pub(crate) repository: Arc<dyn GreetingRepository>,

    #[inject(bean = "specialRepository")]
    pub(crate) special: Arc<dyn GreetingRepository>,

    #[value("greeting.prefix", default = "Hello")]
    pub(crate) prefix: String,

    #[value("feature.label")]
    pub(crate) label: Option<String>,
}
```

| 写法 | 行为 |
| --- | --- |
| `#[inject]` | 按字段类型查找 Bean；trait object 按实现该 trait 的 Bean 解析 |
| `#[inject(bean = "x")]` | 指定候选 Bean 名 |
| `#[value("key")]` | 必需配置；缺失时报错 |
| `#[value("key", default = 8080)]` | 缺失时使用默认值 |
| `Option<T>` | 配合 `#[value]` 表示可选配置；配合 `#[inject]` 表示可选依赖 |
| `Option<Arc<T>>` | 可选 Bean 依赖；没有候选时生成 `None` |

注入字段类型支持：

```rust
Arc<ConcreteType>
Arc<dyn Trait>
Option<Arc<ConcreteType>>
Option<Arc<dyn Trait>>
```

### 2.3 构造器与生命周期

```rust
#[service]
pub struct GreetingAnnouncer {
    repository: Arc<dyn GreetingRepository>,
}

impl GreetingAnnouncer {
    #[autowired]
    pub(crate) fn new(repository: Arc<dyn GreetingRepository>) -> Self {
        Self { repository }
    }

    #[post_construct]
    pub(crate) fn warm_up(&mut self) {
        // 构造完成、发布到容器之前调用
    }
}
```

| 注解 | 约束 |
| --- | --- |
| `#[autowired]` | 方法不能有 `self` 或泛型；**支持 `async fn`**（生成代码用 `async_rt::block_on` 桥接）；方法需 `pub`/`pub(crate)`；参数目前只支持 Bean 依赖，不支持配置值 |
| `#[post_construct]` | `&self` 或 `&mut self`，无其他参数；可返回 `()`，或返回带 `Display` 错误的 `Result`；支持 `async fn` |
| `#[pre_destroy]` | 目前不执行；扫描时给出警告。需要清理逻辑时请实现 `Drop`；签名支持 `async fn`（与 `#[post_construct]` 同规则） |
| `#[bean(name/scope/lazy/primary/server)]` | `#[configuration]` 类上的工厂方法，导出子 Bean（默认 Bean 名 = 方法名驼峰）；**支持 `async fn`**；`server` 标志为返回类型挂 `spring::Server` hook，要求单例且类型真的实现 `Server`（返回类型建议写全路径） |

同一 Bean 只能有一个 `#[autowired]` 和一个 `#[post_construct]`。

### 2.4 AOP 注解

AOP 只对实现了**应用本地 trait** 的 Bean 生成代理。被通知的方法必须返回 `spring::SpringResult<T>`，以便错误向上传播。

```rust
pub trait GreetingService: Send + Sync {
    fn greet(&self, name: &str) -> SpringResult<String>;
}

#[aspect(order = 10)]
pub struct LoggingAspect {
    #[inject]
    pub(crate) audit: Arc<AuditLog>,
}

impl LoggingAspect {
    #[before("GreetingService.greet", order = 5)]
    pub(crate) fn before_greet(&self, jp: &JoinPoint) {
        self.audit.record(&format!("before {}", jp.signature()));
    }

    #[around("GreetingService.greet")]
    pub(crate) fn around_greet(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        let start = std::time::Instant::now();
        let result = pjp.proceed()?;
        self.audit.record(&format!("took {:?}", start.elapsed()));
        Ok(result)
    }
}
```

通知方法签名：

| 注解 | 方法签名 |
| --- | --- |
| `#[before("...")]` | `fn(&self, &JoinPoint)` |
| `#[after_returning("...")]` | `fn(&self, &JoinPoint)`，目标成功时调用 |
| `#[after_throwing("...")]` | `fn(&self, &JoinPoint, &SpringError)` |
| `#[after("...")]` | `fn(&self, &JoinPoint)`，目标执行后调用 |
| `#[around("...")]` | `fn(&self, &ProceedingJoinPoint<'_>) -> SpringResult<Box<dyn Any + Send + Sync>>` |

所有通知方法要求 `pub`/`pub(crate)`、同步、无泛型、接收 `&self`。`ProceedingJoinPoint::proceed()` 只能调用一次。

pointcut 语法：

```text
*                                  所有方法
GreetingService.greet              接口 + 方法
greetingService.*                  Bean 名 + 任意方法
GreetingServiceImpl.greet          实现类型 + 方法
execution(* GreetingService.*(..)) Spring/AspectJ 风格
```

多个 pointcut 可用 `||` 连接。AOP 代理 Bean 必须以 `Arc<dyn Trait>` 注入，不能按具体实现类型注入。应用侧切面不能织入库 Bean；库 Bean 的代理应由库自己生成。

### 2.5 路由注解（Web MVC）

路由注解只能写在 `#[controller]` Bean 的固有 impl 方法上，声明 HTTP 端点：

```rust
use spring::prelude::*;
use spring_web::prelude::*;

#[controller]
pub struct UserController {
    #[inject]
    pub(crate) repo: Arc<dyn UserRepo>,
}

impl UserController {
    #[get("/users/{id}")]
    pub fn get_user(&self, request: Request) -> SpringResult<Response> {
        let id: i64 = request.path_param("id")?.parse().map_err(|_| SpringError::Other {
            message: "invalid id".into(),
        })?;
        Response::json(200, &self.repo.find(id)?)
    }

    #[post("/users", middleware = "loggingFilter")]
    pub fn create_user(&self, request: Request) -> SpringResult<Response> {
        let user: User = request.json()?;
        Response::json(201, &user)
    }
}
```

| 注解 | 说明 |
| --- | --- |
| `#[get]` / `#[post]` / `#[put]` / `#[delete]` / `#[patch]` / `#[head]` / `#[options]` | 第一个参数是路径模板；可选 `middleware = "beanA,beanB"` 按名引用实现了 `spring_web::Middleware` 的 Bean，第一个名字在最外层 |

约束与语义：

- handler 签名固定为 `fn(&self, Request) -> SpringResult<Response>`，需 `pub`/`pub(crate)`、同步、无泛型；路径模板必须以 `/` 开头，参数写作 `{name}`（ASCII 标识符）。
- 同一方法只能挂一个路由注解；跨 controller 的 `verb + path` 重复在生成期报 `E0432`。
- `cargo spring generate` 会把全部路由聚合为一个合成 Bean `webRoutes`（类型 `spring_web::RouteTable`），依赖对应的 controller Bean 与中间件 Bean；装配报告（`--report`）的 `## Routes` 一节列出完整路由表。
- controller 方法参与 AOP：handler 取的是代理后实例，pointcut 命中路由方法时通知照常执行（这也是 handler 返回 `SpringResult` 的原因）。
- 路由只在应用本 crate 扫描；库 crate 导出的 controller 路由暂不合并。
- 服务端接线：`spring-web` 抽象层不绑任何 HTTP 引擎；`spring-web-axum` 提供实现 `spring::Server` 的 `AxumWebServer`，在 `#[configuration]` 类里用 `#[bean(server)]` 工厂接上路由表并读 `spring.http.server.addr` 配置：

```rust
#[configuration]
pub(crate) struct WebConfig {
    #[value("spring.http.server.addr", default = ":9090")]
    pub(crate) addr: String,
}

impl WebConfig {
    // 未配置或显式为 true 时启用；false 裁掉 httpServer Bean，端口不开。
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
        let server = spring_web_axum::AxumWebServer::new(routes, &self.addr)?;
        Ok(Arc::new(server))
    }
}
```

生命周期：Bean 创建时绑定端口（占用即快速失败）→ 全部 Server 就绪（Ready 屏障）后放流量 → 关闭时优先排空在途请求（对齐 `AppContext` 取消与 `Server::stop`）。路由执行共享框架异步 runtime：`async fn` handler 原生跑在事件循环上（生成 `RouteDef::*_async` 注册），同步 handler 运行在阻塞线程池，不会拖垮引擎事件循环；handler 返回 `Err` 时适配层统一转成 500 JSON（`{"error": ...}`），需要精确状态码时直接返回 `Response::error(4xx, ...)`。完整可运行示例见 `examples/web-demo`（含 `#[get("/async/users/{id}")]` 异步路由）。

---

## 3. CLI 接口

安装：

```bash
cargo install --path crates/cargo-spring
```

也可以直接运行构建出的二进制：

```bash
./target/debug/cargo-spring generate --manifest-path examples/hello-spring/Cargo.toml
```

### 3.1 命令一览

```bash
cargo spring init <name> [--framework-path <path>]

cargo spring generate [--manifest-path <Cargo.toml>] [--src <dir>] [--output <file>]
                      [--module <name>] [--metadata-output <file>]
                      [--no-auto-import] [--import <alias>=<metadata.json>]

cargo spring check    [--manifest-path <Cargo.toml>] [--src <dir>]
                      [--no-auto-import] [--import <alias>=<metadata.json>]

cargo spring dev      [--manifest-path <Cargo.toml>] [--src <dir>] [--module <name>]
                      [--no-auto-import] [--import <alias>=<metadata.json>]
                      [-- <cargo run args>]
```

### 3.2 `init`

```bash
cargo spring init demo
cd demo
cargo spring dev
```

在仓库内开发框架时指定 facade 路径：

```bash
cargo spring init demo --framework-path /path/to/ioc-rust/crates/spring
```

`init` 会创建：

```text
Cargo.toml
application.toml
src/main.rs
src/beans.rs
src/generated/mod.rs
src/generated/beans.json
```

### 3.3 `generate`

```bash
cd examples/hello-spring
cargo spring generate
```

默认行为：

- 扫描 `src`
- 生成 `src/generated/mod.rs`
- 生成 `src/generated/beans.json`
- 自动导入直接依赖中带有 Spring 元数据的库 Bean
- 成功后调用 `rustfmt`（如果可用）

常用选项：

```bash
# 只从 src 扫描，输出到自定义文件
cargo spring generate --src src --output src/generated/mod.rs

# 关闭依赖自动导入
cargo spring generate --no-auto-import

# 显式导入库元数据；路径相对于项目根目录
cargo spring generate --import greeting_lib=../greeting-lib/src/generated/beans.json

# 生成模块名不是 generated 时
cargo spring generate --module spring_beans

# 修改库侧元数据输出位置
cargo spring generate --metadata-output src/generated/beans.json
```

### 3.4 `check`

```bash
cargo spring check --manifest-path examples/hello-spring/Cargo.toml
```

只做扫描、依赖解析和校验，不写文件，适合 CI：

```bash
cargo spring check || exit 1
```

### 3.5 `dev`

```bash
cd examples/hello-spring
cargo spring dev
```

等价于先生成，再执行 `cargo run`：

```bash
# cargo run --release
cargo spring dev -- --release

# cargo run -- --config custom.toml
cargo spring dev -- -- --config custom.toml
```

`--` 后的参数会传给它启动的 `cargo run`；第二个 `--` 之后才是应用自己的参数。

### 3.6 退出码与项目根目录

- 成功：`0`
- 生成诊断中存在 error：`1`
- 参数错误、无法读写文件、`cargo metadata` 失败等：`1`
- `--manifest-path` 未提供时，从当前目录向上查找最近的 `Cargo.toml`。

---

## 4. 代码生成库 API

如果需要在构建脚本、IDE 插件或自定义工具中调用生成器，可以直接使用 `spring-codegen`：

```toml
[build-dependencies]
spring-codegen = { path = "crates/spring-codegen" }
```

```rust
use spring_codegen::{generate, GeneratorOptions, ImportSpec};

let mut options = GeneratorOptions::new("/path/to/project");
options.src_dir = "src".into();
options.output = "src/generated/mod.rs".into();
options.module_name = "generated".into();
options.package_name = Some("my-app".to_string());
options.imports = vec![ImportSpec {
    crate_alias: "my_lib".to_string(),
    metadata_path: "/path/to/lib/src/generated/beans.json".into(),
}];

let outcome = generate(&options);

for diagnostic in &outcome.diagnostics {
    eprintln!("{}", diagnostic.render());
}

if !outcome.has_errors() {
    if let Some(code) = outcome.code {
        std::fs::write("src/generated/mod.rs", code).unwrap();
    }
    if let Some(metadata) = outcome.metadata {
        std::fs::write("src/generated/beans.json", metadata).unwrap();
    }
}
```

| 类型 | 说明 |
| --- | --- |
| `GeneratorOptions::new(root)` | 默认 `src` / `src/generated/mod.rs` / `generated` |
| `GeneratorOptions.imports` | 显式导入的库元数据 |
| `ImportSpec { crate_alias, metadata_path }` | 库 extern 别名 + 元数据文件 |
| `generate(&options)` | 返回 `GenerationOutcome` |
| `GenerationOutcome.code` | 生成模块源码（成功时） |
| `GenerationOutcome.metadata` | `beans.json` 内容（成功时） |
| `GenerationOutcome.beans/aspects/imported` | 摘要 |
| `GenerationOutcome.diagnostics` | 带文件/行号的诊断 |
| `GenerationOutcome.has_errors/errors/warnings` | 诊断辅助方法 |

大多数项目直接使用 `cargo spring generate` 即可，不需要这一层 API。

---

## 5. 生成代码契约

生成文件默认是 `src/generated/mod.rs`，需要在应用/库中挂载：

```rust
mod generated;          // 应用
// pub mod generated;   // 库需要公开给下游应用
```

生成模块公开以下内容：

### 5.1 `definitions()`

```rust
pub fn definitions() -> Vec<spring::BeanDefinition>
```

- 返回当前 crate 的所有 Bean 定义；
- 如果存在导入的库，会先合并库的 `definitions()`；
- 传给 `SpringApplication::definitions`。

### 5.2 类型化访问器

对每个本地 Bean 生成一个访问器：

```rust
// bean 名 greetingService
pub fn get_greeting_service(
    ctx: &spring::Container,
) -> spring::SpringResult<std::sync::Arc<GreetingServiceImplProxy>>
```

命名规则：`get_` + Bean 名的 snake_case。

- 未代理 Bean 返回具体类型；
- 代理 Bean 返回生成的代理类型；
- 要调用 trait 方法，需要把 trait 引入作用域。

```rust
use crate::beans::GreetingService;

let service = generated::get_greeting_service(ctx)?;
let value = service.greet("Hello")?;
```

### 5.3 代理类型

代理类型由生成器定义，例如：

```rust
pub struct GreetingServiceImplProxy {
    target: Arc<GreetingServiceImpl>,
    chain: AdviceChain,
}
```

代理类型可以出现在跨 crate 元数据中，库侧生成模块必须公开。

### 5.4 生成文件不可手改

```bash
cargo spring generate
```

生成器只会在校验通过时覆盖文件。修改注解后必须重新生成。

---

## 6. 运行时 Rust API

### 6.1 `SpringApplication`

```rust
use spring::prelude::*;

fn main() -> SpringResult<()> {
    SpringApplication::builder()
        .config_file("application.toml")
        .profile("dev")
        .definitions(generated::definitions())
        .dashboard_from_config()
        .run(|ctx| {
            let service = generated::get_greeting_service(ctx)?;
            println!("{}", service.greet("Hello")?);
            Ok(())
        })
}
```

| 方法 | 说明 |
| --- | --- |
| `new()` / `builder()` | 创建 builder，两者等价 |
| `config_file(path)` | 加载配置；文件不存在时报错 |
| `optional_config_file(path)` | 文件不存在时使用空配置 |
| `profile(name)` | 加载 `application-{profile}.toml` |
| `definitions(Vec<BeanDefinition>)` | 注册生成或手写的 Bean 定义 |
| `dashboard(port)` | 显式启用 Dashboard |
| `dashboard_from_config()` | 从 `spring.dashboard.*` 读取 |
| `disable_dashboard()` | 禁用 Dashboard |
| `creation_timeout(Duration)` | 单例并发创建等待超时，默认 30 秒 |
| `build()` | 只构建 `Arc<Container>`，不启动 Dashboard、不 refresh |
| `start()` | 构建、启动 Dashboard、refresh 预实例化，返回句柄 |
| `run(f)` | 启动、执行回调、Dashboard 启用时等待停机 |

`run` 的行为：

- Dashboard 启用：回调执行完后阻塞，等待 Ctrl-C 或 `POST /api/shutdown`；
- Dashboard 禁用：回调执行完后返回；
- 回调返回错误时立即关闭。

### 6.2 `StartedApplication`

```rust
let mut app = SpringApplication::builder()
    .config_file("application.toml")
    .definitions(generated::definitions())
    .dashboard(8090)
    .start()?;

let ctx = app.context();
println!("dashboard: {:?}", app.dashboard_url());

// 自定义逻辑...

app.shutdown();
```

| 方法 | 说明 |
| --- | --- |
| `context()` | 获取 `&Arc<Container>` |
| `dashboard_url()` | Dashboard URL（未启用时为 `None`） |
| `wait_for_shutdown()` | 阻塞直到请求停机 |
| `wait_for_shutdown_timeout(Duration)` | 带超时的等待，返回是否已停机 |
| `shutdown()` | 请求停机、停止 Dashboard、关闭容器 |

### 6.3 `Container`

```rust
let ctx: &Container = ...;

let any_bean = ctx.get("greetingService")?;
let service = ctx.require::<GreetingServiceImplProxy>("greetingService")?;
```

| 方法 | 说明 |
| --- | --- |
| `new(Config, Vec<BeanDefinition>)` | 构造容器，验证名称、依赖和工厂 |
| `with_creation_timeout(Duration)` | 设置并发单例创建等待超时 |
| `config()` | `&Config` |
| `events()` | `&EventBus` |
| `definitions()` | 所有 `Arc<BeanDefinition>` |
| `definition(name)` | 单个定义，缺失时返回错误 |
| `contains_definition(name)` | 是否定义 |
| `is_empty()` | 是否无 Bean |
| `refresh()` | 预实例化所有非 lazy singleton |
| `get(name)` | 获取/创建 Bean，返回类型擦除实例 |
| `require::<T>(name)` | 获取并 downcast 为 `Arc<T>` |
| `get_by_type::<T>()` | 按生效类型查找唯一/primary Bean |
| `get_optional_by_type::<T>()` | 按类型查找可选 Bean |
| `refresh_bean(name)` | 丢弃并重建 singleton（其他持有者保留旧实例） |
| `instantiate(name)` | 立即实例化 lazy/prototype |
| `request_shutdown()` / `is_shutdown_requested()` | 请求/查询停机 |
| `wait_for_shutdown()` / `wait_for_shutdown_timeout()` | 等待停机 |
| `close()` | 发出关闭事件（不执行 `pre_destroy`） |
| `started_at_ms()` / `uptime_ms()` | 启动时间戳/运行时长 |

#### 事件总线

`ctx.events()` 返回 `&EventBus`：

| 方法 | 说明 |
| --- | --- |
| `tail(limit)` | 最近 N 条事件（旧到新） |
| `since(id, limit)` | id 之后的事件 |
| `last_id()` | 当前最新事件 id |
| `emit(kind, bean, message)` | 追加自定义事件 |
| `emit_timed(kind, bean, message, duration_ms)` | 追加带耗时事件 |

```rust
ctx.events().emit(
    "custom",
    Some("greetingService".to_string()),
    "manual diagnostic event",
);
```

`BeanEvent` 包含 `id`、`at`（epoch ms）、`kind`、`bean`、`message`、`duration_ms`、`thread`。

注意：

- 代理 Bean 的 `type_id` 是代理类型，不是实现类型；`get_by_type::<具体实现>()` 不适用于代理 Bean。
- `refresh_bean` 只更新容器缓存；已经持有旧 `Arc` 的代码不会自动替换。
- `Container` 可放入 `Arc` 跨线程共享；Bean 需要满足 `Send + Sync`。

### 6.4 `Config`

```rust
use spring::prelude::*;

let config = Config::load("application.toml", Some("dev"))?
    .with_env("SPRING_");

let port: u16 = config.get_or("server.port", 8080)?;
let name: Option<String> = config.get_optional("server.name")?;
let timeout: u64 = config.get("server.timeout")?;
```

| 方法 | 说明 |
| --- | --- |
| `empty()` | 空配置 |
| `from_toml_str(&str)` | 从 TOML 字符串加载 |
| `load_file(path)` | 加载 TOML 文件 |
| `load(base, profile)` | 基础文件 + profile 文件 |
| `load_optional(base, profile)` | 文件不存在时返回空配置 |
| `merge_file(path)` | 合并另一个 TOML 文件 |
| `merge_json(Value)` | 合并 JSON 值 |
| `set(key, Value)` | 写入一个值 |
| `with_env(prefix)` | 按环境变量覆盖，`__` 转为 `.` |
| `get::<T>(key)` | 必需读取 |
| `get_optional::<T>(key)` | 可选读取 |
| `get_or::<T>(key, default)` | 缺失时返回 Rust 默认值 |
| `get_or_json::<T>(key, json)` | 缺失时按 JSON 字面量解析默认值 |
| `bind::<T>(prefix)` | 用 serde 绑定整棵子树 |
| `lookup(key)` | 返回 `Option<&serde_json::Value>` |
| `raw()` | 完整 JSON 树 |
| `sources()` | 配置来源 |
| `redacted()` | 敏感字段脱敏后的树 |
| `path_for_profile(base, profile)` | 计算 profile 文件路径 |

配置键支持点号和数组下标：

```rust
config.get::<String>("server.hosts.[0]")?;
```

### 6.5 `BeanDefinition` 手动定义

绝大多数情况由 CLI 生成。需要手写 Bean 时：

```rust
use spring::prelude::*;

#[derive(Debug)]
struct Clock {
    started_at: u64,
}

fn clock_definition() -> BeanDefinition {
    BeanDefinition::builder("clock")
        .type_name("Clock")
        .role(BeanRole::Component)
        .scope(Scope::Singleton)
        .type_id(std::any::TypeId::of::<Clock>())
        .factory(|_ctx| {
            Ok(Arc::new(Clock {
                started_at: 0,
            }))
        })
        .build()
}
```

| Builder 方法 | 说明 |
| --- | --- |
| `builder(name)` | Bean 名 |
| `type_name` / `effective_type_name` | 展示类型 / 代理后的生效类型 |
| `role(BeanRole)` | component/service/repository/controller/configuration/aspect |
| `scope(Scope)` | singleton/prototype |
| `lazy(bool)` / `primary(bool)` | 懒加载 / 首选候选 |
| `dependencies([...])` | 依赖 Bean 名 |
| `config_keys([...])` | 配置键（用于 Dashboard） |
| `aspects([...])` / `advices(...)` | 切面元数据 |
| `source(file, line)` | 来源诊断 |
| `order(i32)` | 定义顺序 |
| `type_id(TypeId)` | 按类型查找 |
| `factory(Fn(&Container) -> SpringResult<BeanInstance>)` | 生成实例 |
| `build()` | 构建定义 |

手写工厂最终需要返回：

```rust
type BeanInstance = Arc<dyn std::any::Any + Send + Sync>;
```

### 6.6 AOP 底层接口

通常只需注解；以下接口用于自定义通知或诊断。

```rust
use spring::aop::*;

let jp = JoinPoint::new(
    "greetingService",
    "GreetingServiceImpl",
    Some("GreetingService"),
    "greet",
    vec!["\"Hello\"".to_string()],
);

println!("{}", jp.signature());
println!("{}", jp.args_preview());
```

| 接口 | 说明 |
| --- | --- |
| `JoinPoint` | bean、bean_type、interface、method、args；`signature()`、`args_preview()` |
| `AdviceKind` | before/after_returning/after_throwing/after/around |
| `Advice` | `name/kind/pointcut/order/matches/invoke` |
| `AdviceChain::new(Vec<Arc<dyn Advice>>)` | 按 order 排序，过滤 pointcut 后执行 |
| `ProceedingJoinPoint` | `proceed()`、`join_point()`；proceed 只能调用一次 |
| `pointcut_matches(pattern, &JoinPoint)` | 切点匹配 |
| `normalize_pointcut(raw)` | 归一化 `execution(...)` |
| `glob_match(pattern, text)` | `*`/`?` 通配 |
| `downcast(value, context)` | 安全转换 `Box<dyn Any>` |

自定义通知：

```rust
use spring::aop::*;
use spring::SpringResult;

struct AuditAdvice;

impl Advice for AuditAdvice {
    fn name(&self) -> &str { "audit" }
    fn kind(&self) -> AdviceKind { AdviceKind::Around }
    fn pointcut(&self) -> &str { "GreetingService.greet" }
    fn order(&self) -> i32 { 0 }

    fn invoke(
        &self,
        join_point: &JoinPoint,
        next: &ProceedFn<'_>,
    ) -> SpringResult<BoxedValue> {
        let value = next()?;
        println!("after {}", join_point.signature());
        Ok(value)
    }
}
```

### 6.7 Dashboard Rust API

```rust
use spring::dashboard::DashboardOptions;
use std::sync::Arc;

let container = SpringApplication::builder()
    .config_file("application.toml")
    .definitions(generated::definitions())
    .disable_dashboard()
    .build()?;

let handle = container.start_dashboard(DashboardOptions {
    host: "127.0.0.1".to_string(),
    port: 8090,
})?;

println!("dashboard: {}", handle.url());
// ...
handle.stop();
```

| 类型 | 说明 |
| --- | --- |
| `DashboardOptions { host, port }` | 默认 `127.0.0.1:8090` |
| `DashboardHandle::url()` | 实际监听 URL |
| `DashboardHandle::stop(self)` | 停止服务并 join 线程 |

---

## 7. 配置接口

### 7.1 文件与环境变量

`application.toml`：

```toml
[spring.application]
name = "hello-spring"

[spring.dashboard]
enabled = true
port = 8090
host = "127.0.0.1"

[greeting]
prefix = "dear"
name = "Rustacean"

[app]
name = "Hello Spring"
```

加载顺序（后者覆盖前者）：

1. `application.toml`
2. `application-{profile}.toml`
3. `SPRING_*` 环境变量

环境变量映射：

```bash
SPRING_GREETING__PREFIX=Hi
SPRING_SPRING__DASHBOARD__PORT=9090
```

`__` 表示层级分隔；普通 `_` 保留在键名中。

### 7.2 注解注入

```rust
#[service]
pub struct GreetingServiceImpl {
    #[value("greeting.prefix", default = "dear")]
    pub(crate) prefix: String,

    #[value("greeting.name")]
    pub(crate) name: Option<String>,
}
```

`#[config_properties]`：

```rust
#[configuration]
#[config_properties(prefix = "app")]
#[derive(Debug, serde::Deserialize)]
pub struct AppSettings {
    pub name: String,
}
```

### 7.3 Dashboard 配置

| 键 | 默认 | 说明 |
| --- | --- | --- |
| `spring.dashboard.enabled` | `false` | 是否自动启动 |
| `spring.dashboard.port` | `8090` | 端口 |
| `spring.dashboard.host` | `127.0.0.1` | 绑定地址 |
| `spring.application.name` | `spring-rust-app` | 显示名称 |

也可以用代码显式启用：

```rust
SpringApplication::builder()
    .dashboard(8090)
    // ...
```

环境变量示例：

```bash
SPRING_SPRING__DASHBOARD__ENABLED=true \
SPRING_SPRING__DASHBOARD__PORT=9090 \
cargo run
```

### 7.4 脱敏

`Config::redacted()` 和 Dashboard `/api/config` 会屏蔽键名包含以下关键词的值：

```text
password, secret, token, credential, private_key, apikey, api_key
```

---

## 8. Web 控制台与 HTTP API

### 8.1 打开控制台

启用后访问：

```text
http://127.0.0.1:8090/
```

![Dashboard 总览](dashboard-overview.png)

控制台包含六个视图：

| 视图 | 功能 |
| --- | --- |
| Overview | 启动状态、Bean/实例计数、最近事件 |
| Bean | 定义、状态、创建耗时、依赖、配置键、通知、时间线 |
| Dependency graph | 依赖分层图，点击节点跳转 |
| Events | 定义、创建、失败、刷新、配置等事件流 |
| Configuration | 合并配置树与搜索 |
| Aspects | 切面方法、pointcut、顺序、活跃状态 |

操作：

- 搜索 Bean 名称/类型/依赖
- 按状态、角色筛选
- 自动刷新（2 秒）
- 明暗主题切换
- Instantiate lazy/prototype
- Refresh singleton

![Bean 依赖图](dashboard-graph.png)

### 8.2 HTTP API

所有 API 都是 JSON；错误响应：

```json
{ "ok": false, "error": "no bean named `missing` is defined" }
```

POST 动作必须带：

```http
X-Spring-Dashboard: 1
```

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/overview` | 汇总状态 |
| GET | `/api/beans` | 所有 Bean |
| GET | `/api/beans/{name}` | 单个 Bean |
| POST | `/api/beans/{name}/instantiate` | 实例化 lazy/prototype |
| POST | `/api/beans/{name}/refresh` | 重建 singleton |
| GET | `/api/events?since=&limit=&bean=` | 事件流 |
| GET | `/api/config` | 脱敏配置 |
| GET | `/api/aspects` | 切面通知 |
| GET | `/api/graph` | 依赖图 |
| GET | `/api/health` | 健康检查 |
| POST | `/api/shutdown` | 请求停机 |

示例：

```bash
# 概览
curl -s http://127.0.0.1:8090/api/overview

# Bean 列表
curl -s http://127.0.0.1:8090/api/beans

# 单 Bean
curl -s http://127.0.0.1:8090/api/beans/greetingService

# 创建 prototype / lazy singleton
curl -s -X POST \
  -H 'X-Spring-Dashboard: 1' \
  http://127.0.0.1:8090/api/beans/requestId/instantiate

# 刷新 singleton
curl -s -X POST \
  -H 'X-Spring-Dashboard: 1' \
  http://127.0.0.1:8090/api/beans/greetingService/refresh

# 增量事件
curl -s 'http://127.0.0.1:8090/api/events?since=0&limit=100'

# 停机
curl -s -X POST \
  -H 'X-Spring-Dashboard: 1' \
  http://127.0.0.1:8090/api/shutdown
```

`/api/overview` 响应示例：

```json
{
  "app": "hello-spring",
  "version": "0.1.0",
  "started_at": 1796381928082,
  "uptime_ms": 12000,
  "bean_count": 7,
  "singleton_count": 6,
  "prototype_count": 1,
  "created": 6,
  "creating": 0,
  "failed": 0,
  "pending": 0,
  "resolutions": 14,
  "config_sources": ["application.toml", "environment:SPRING_*"],
  "aspect_count": 1
}
```

`/api/beans/{name}` 的关键字段：

```json
{
  "name": "greetingService",
  "type_name": "GreetingServiceImpl",
  "effective_type_name": "GreetingServiceImplProxy",
  "role": "service",
  "scope": "singleton",
  "status": "created",
  "proxied": true,
  "dependencies": ["loggingAspect", "inMemoryGreetingRepository"],
  "dependents": [],
  "config_keys": ["greeting.prefix"],
  "aspects": ["loggingAspect"],
  "created_at": 1796381928091,
  "creation_ms": 0.12,
  "resolutions": 2,
  "error": null
}
```

状态值：`defined`、`creating`、`created`、`failed`、`prototype`。

### 8.3 安全边界

- 默认绑定 `127.0.0.1`，无认证；不要暴露到公网。
- POST 动作要求自定义请求头，避免普通跨站表单触发。
- 页面启用 CSP，不加载外部脚本。
- 配置接口自动脱敏，但 Bean 错误消息和事件仍可能包含业务信息。

---

## 9. 跨 crate 库 Bean 接口

### 9.1 库侧

1. 公开 Bean 类型、trait 及模块链：

   ```rust
   // src/lib.rs
   pub mod generated;
   pub mod repository;
   ```

2. 声明元数据路径：

   ```toml
   [package.metadata.spring]
   metadata = "src/generated/beans.json"
   ```

3. 运行生成：

   ```bash
   cargo spring generate
   ```

   产物：

   ```text
   src/generated/mod.rs
   src/generated/beans.json
   ```

4. 提交/发布两个文件。

元数据 schema 1 的关键字段：

```json
{
  "schema": 1,
  "generator": "cargo-spring",
  "definitions_path": "generated::definitions",
  "beans": [
    {
      "name": "inMemoryGreetingRepository",
      "struct_name": "InMemoryGreetingRepository",
      "type_path": "repository::InMemoryGreetingRepository",
      "effective_path": "repository::InMemoryGreetingRepository",
      "public": true,
      "proxied": false,
      "primary": false,
      "dependencies": [],
      "config_keys": ["greeting.name"],
      "traits": [
        {
          "name": "GreetingRepository",
          "path": "repository::GreetingRepository",
          "proxy_supported": true
        }
      ]
    }
  ]
}
```

路径都是相对于库 crate root 的模块路径，应用侧会加上 extern crate 别名。

### 9.2 应用侧

```toml
[dependencies]
greeting-lib = { path = "../greeting-lib" }
```

```rust
use greeting_lib::GreetingRepository;
use spring::prelude::*;

#[service]
pub struct GreetingServiceImpl {
    #[inject]
    pub(crate) repository: Arc<dyn GreetingRepository>,
}
```

应用执行：

```bash
cargo spring generate
```

自动发现直接依赖的元数据，并生成：

```rust
definitions.extend(::greeting_lib::generated::definitions());
```

跨 crate 注入支持：

- 按 trait 注入库 Bean
- 按具体类型注入未代理的库 Bean
- 库 Bean 为 AOP 代理时，只能按 trait 注入

### 9.3 自动发现范围

- path / workspace 依赖：读取依赖 `Cargo.toml` 的 `package.metadata.spring.metadata`；
- registry 依赖：在 `$CARGO_HOME/registry/src` 中查找已下载且带元数据的版本；
- optional、target-specific、dev/build 依赖不自动导入；
- 多版本 registry 源码存在时跳过并提示，使用 `--import` 显式选择。

### 9.4 边界

- 只有库中 `pub` 的 Bean 可被应用注入；非公开 Bean 仍会随库定义注册，供库内部使用。
- 应用侧切面不能织入库 Bean；由库自己生成代理。
- 传递依赖的重复导入可能造成重复 Bean 名；生成期会检查直接导入之间的冲突。
- 库升级后要重新生成 `beans.json` 与应用侧代码。

---

## 10. 诊断与错误

### 10.1 生成期诊断

CLI 诊断格式：

```text
src/beans.rs:12:16: error[E0221]: bean `greetingService` requires a bean implementing trait `GreetingRepository`, but none is defined or exported
```

常见诊断：

| 代码 | 含义 |
| --- | --- |
| `E0017` | 注入字段不是 `pub`/`pub(crate)` |
| `E0021` | 多个 `#[autowired]` 构造器 |
| `E0200` | 切面匹配了不可代理的 trait |
| `E0201` | 被通知方法没有返回 `SpringResult<T>` |
| `E0206` / `E0207` | 通知返回值不符合要求 |
| `E0213` | 字段没有 `#[inject]` / `#[value]` 且没有构造器 |
| `E0220` | `#[inject(bean = "...")]` 未知 Bean |
| `E0221` | 没有 Bean 实现所需 trait |
| `E0222` | 没有所需具体类型 Bean |
| `E0224` | 自注入 |
| `E0227` | 按具体类型注入代理 Bean |
| `E0228` | 多个候选且没有 primary |
| `E0230` | 循环依赖 |
| `E0302` | 无法读取库元数据 |
| `E0310` | 库元数据中的 Bean 非法 |
| `E0311` | 本地与导入库 Bean 名冲突 |
| `E0430` | 路由注解出现在非 `#[controller]` Bean 的方法上 |
| `E0431` | 路径模板非法（不以 `/` 开头、参数名非法、占位符未闭合/嵌套） |
| `E0432` | 跨 controller 的 `verb + path` 重复 |
| `E0433` | handler 签名非法（可见性、`&self` + 单个 `Request`、返回 `SpringResult<Response>`、无泛型；`async fn` 允许） |
| `E0434` | 路由引用的中间件 Bean 不存在或未实现 `spring_web::Middleware` |
| `E0435` | 同一方法挂了两个路由注解 |
| `W0004` | trait 不能用于 AOP 代理 |
| `W0005` | `#[pre_destroy]` 暂不执行 |
| `W0200` | pointcut 没有匹配任何本地 trait 方法 |

### 10.2 运行期错误

`SpringResult<T> = Result<T, SpringError>`。

常用 `SpringError`：

| 变体 | 场景 |
| --- | --- |
| `MissingBean { name }` | 名称不存在 |
| `NoBeanOfType { type_name }` | 按类型找不到 |
| `AmbiguousBean { type_name, candidates }` | 多个同类型候选 |
| `CircularDependency { path }` | 循环依赖 |
| `BeanCreation { name, message }` | 工厂执行失败 |
| `BeanState { name, message }` | 状态不允许（如刷新 prototype） |
| `TypeMismatch { name, expected }` | downcast 失败 |
| `MissingConfig { key }` / `Config { key, message }` | 配置缺失/类型错误 |
| `Aop { message }` | AOP 结果类型不匹配或 proceed 重复 |
| `Shutdown` | 已请求停机后继续 get |
| `Dashboard { message }` | Dashboard 绑定/线程失败 |
| `Io` / `ConfigParse` | 文件/解析失败 |

---

## 11. 完整示例

### 11.1 应用

```rust
mod beans;
mod generated;

use beans::GreetingService;
use spring::prelude::*;

fn main() -> SpringResult<()> {
    SpringApplication::builder()
        .config_file("application.toml")
        .definitions(generated::definitions())
        .dashboard_from_config()
        .run(|ctx| {
            let service = generated::get_greeting_service(ctx)?;
            println!("{}", service.greet("Hello")?);

            let settings = generated::get_app_settings(ctx)?;
            println!("app: {} v{}", settings.name, settings.version);

            Ok(())
        })
}
```

### 11.2 库

```rust
// src/lib.rs
pub mod generated;
pub mod repository;
pub use repository::GreetingRepository;
```

```rust
// src/repository.rs
use spring::prelude::*;

pub trait GreetingRepository: Send + Sync {
    fn find_name(&self) -> String;
}

#[repository]
pub struct InMemoryGreetingRepository {
    #[value("greeting.name", default = "Rustacean")]
    pub(crate) name: String,
}

impl GreetingRepository for InMemoryGreetingRepository {
    fn find_name(&self) -> String {
        self.name.clone()
    }
}
```

```toml
[package.metadata.spring]
metadata = "src/generated/beans.json"
```

### 11.3 测试/嵌入模式

```rust
use crate::beans::GreetingService;

#[test]
fn context_starts_without_dashboard() -> spring::SpringResult<()> {
    let ctx = SpringApplication::builder()
        .optional_config_file("application.toml")
        .definitions(generated::definitions())
        .disable_dashboard()
        .build()?;
    ctx.refresh()?;

    let service = generated::get_greeting_service(ctx.as_ref())?;
    assert!(service.greet("test")?.contains("Rustacean"));
    Ok(())
}
```

---

## 12. 版本与稳定性

- 框架版本：`0.1.0`
- 库元数据 schema：`1`
- 生成代码属于构建产物，不是稳定手写 API；请通过 CLI 重新生成。
- Dashboard HTTP API 主要面向本地开发工具，字段可能随小版本扩展；调用方应容忍新增字段。
- `cargo spring` 的退出码与诊断代码会尽量保持稳定。
- 在 1.0 之前，Rust 公共 API 仍可能调整；跨 crate 元数据会通过 `schema` 字段演进。
