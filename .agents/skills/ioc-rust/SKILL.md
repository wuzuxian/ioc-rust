---
name: ioc-rust
description: 在本仓库（Rust Spring：编译期代码生成的 IoC/AOP/配置框架）里新增 Bean、注入依赖、配置生命周期与条件装配、排查装配错误或修改代码生成器时使用。触发词：ioc-rust、Rust Spring、cargo spring、Bean 注册、依赖注入、代码生成、generated/mod.rs、wiring report。
---

# Rust Spring（ioc-rust）

一个用 Rust 实现、**编译期代码生成**的 Spring 风格框架：注解只是惰性元数据，`cargo spring generate` 扫描源码、静态校验依赖图并生成显式的装配代码（`src/generated/mod.rs`），运行时只执行生成的工厂函数，没有反射。

## 先记住三条规则

1. **改完注解必须重新生成**：`cargo spring generate --manifest-path <crate>/Cargo.toml`（或 `cargo spring dev`）。不重新生成，运行的是旧装配。
2. **改完框架代码要重建正确的产物**：改 `spring-core` 后如果只 `cargo build -p cargo-spring`，示例二进制 `target/debug/hello-spring` 仍是旧的——会得到「改动没生效」的假象。跑示例前先 `cargo build -p hello-spring`。
3. **生成文件不要手改**：`src/generated/mod.rs` 与 `beans.json` 由 CLI 维护并提交进仓库；修改注解后两者都要重新生成。

常用命令：

```bash
cargo test --workspace                                   # 全部测试
cargo check -p hello-spring                              # 编译示例（验证生成代码可编译）
cargo spring check --manifest-path examples/hello-spring/Cargo.toml   # 只校验不写文件
cargo spring generate --manifest-path examples/hello-spring/Cargo.toml --report out/wiring.md
cargo fmt --all && cargo clippy --workspace --all-targets
```

## 写一个 Bean

```rust
use spring::prelude::*;

#[service]                        // component / service / repository / controller / configuration / aspect
pub struct GreetingServiceImpl {
    #[inject]                     // Arc<T>、Option<Arc<T>>、Vec<Arc<T>>、HashMap<String, Arc<T>>
    pub(crate) repo: Arc<dyn Repo>,
    #[inject(beans = "a,*,c?")]   // 集合排序：显式顺序、* 为其余 Bean（按名排序）、name? 可缺失
    pub(crate) filters: Vec<Arc<dyn Filter>>,
    #[value("greeting.prefix", default = "dear")]
    pub(crate) prefix: String,
}
```

- 字段注入要求字段 `pub` 或 `pub(crate)`（生成代码在 `src/generated` 模块里）。
- `#[inject(bean = "name")]` 按 Bean 名限定；不写则按类型匹配，多候选时用 `#[primary]`。
- `#[service(scope = "prototype", lazy, primary)]` 可写在同一行。
- 注入 AOP 代理过的 Bean 时只能用 `Arc<dyn Trait>`，不能用具体类型。

### 构造器注入

```rust
impl S {
    #[autowired]
    pub(crate) fn new(repo: Arc<Repo>) -> Self { ... }

    // Rust 不允许属性宏出现在函数参数上，所以配置绑定写在构造器注解里：
    #[autowired(value(attempts = "retry.attempts", default = 3))]
    pub(crate) fn with_config(attempts: u32) -> Self { ... }
}
```

### `#[bean]` 工厂方法（导出第三方类型/子 Bean）

```rust
#[configuration]
pub struct InfraConfig { #[value("db.pool", default = 4)] pub(crate) pool: u32 }

impl InfraConfig {
    #[bean(primary)]            // 默认 Bean 名 = 方法名转驼峰（connection_pool -> connectionPool）
    pub(crate) fn connection_pool(&self) -> Arc<Pool> { ... }

    #[bean(name = "auditSink")]
    pub(crate) fn audit_sink(&self) -> SpringResult<Arc<AuditSink>> { ... }
}
```

- 必须挂在 `#[configuration]` 类上，方法 `&self`、非泛型、返回 `Arc<T>` 或 `SpringResult<Arc<T>>`；**支持 `async fn`**（生成代码用 `async_rt::block_on` 桥接，refresh 期间等待）。
- 父配置类自动成为子 Bean 的依赖；配置类本身不能被 AOP 代理（`E0414`）。
- 返回类型若写短名且不是本 crate 内的类型，会提示 `W0201`——请写全路径（如 `reqwest::Client`）。

## 异步（tokio）

- 框架内置共享 multi-thread runtime（`spring::async_rt`）；`SpringApplication::builder().runtime(handle)` 让 `#[tokio::main]` 应用统一到自己的 runtime（异步 Bean/Runner/Server/handler 全部共用，避免跨 runtime IO）。
- 可写 async 的位置：`#[bean] async fn`、`#[autowired] async fn`、`#[post_construct]`/`#[pre_destroy] async fn`（同步容器用 `async_rt::block_on` 桥接）、`AsyncRunner`/`AsyncServer`（`#[async_trait]`）、路由 `async fn` handler（axum 事件循环原生执行）。
- 异步等待 API：`ctx.cancelled_async().await` / `ctx.wait_timeout_async(d)` / `ready.trigger_and_wait_async().await` / `started.wait_for_shutdown_async().await`。
- 适配器：`AsyncRunnerAdapter`/`AsyncServerAdapter`（生成代码自动包裹），复用同步的 Runner 顺序与 Server 并行/就绪屏障/关停机制。
- `#[tokio::main]` 入口模板：`SpringApplication::builder()....run_async()?` → 业务 → `wait_for_shutdown_async().await` → `shutdown()`。`block_on` 在 async 上下文内用 `block_in_place` park worker，要求 multi-thread flavor（`#[tokio::main]` 默认即是）。
- 同步中间件 + async handler 的路由会被适配器放进 `spawn_blocking` 桥接；纯 async 路由原生 await。

## 生命周期与启停

- `#[post_construct]`：构造完成、发布前调用；可返回 `()` 或 `Result`；支持 `async fn`。
- `#[pre_destroy]`：容器关闭时**按创建逆序**调用；只能 `&self`，失败只记事件不阻塞退出；支持 `async fn`。
- 一次性初始化：`impl Runner for X { fn run(&self, ctx: &AppContext) -> SpringResult<()> }`，按定义顺序执行，失败终止启动；异步版本 `impl AsyncRunner for X`（`#[async_trait]`）。
- 长期服务：`impl Server for X { fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()>; fn stop(&self) -> SpringResult<()> }`，并行启动，必须 `ready.trigger_and_wait()` 触发就绪屏障；所有 Server Ready 后启动才算完成。异步版本 `impl AsyncServer for X`，就绪屏障用 `ready.trigger_and_wait_async().await`；两者生成时都包成适配器，走同一套并行/关停机制。
- 可注入 `Arc<AppContext>`（内置 Bean 名 `appContext`）：`ctx.cancelled()` / `ctx.wait_timeout(d)` / `ctx.is_cancelled()`；异步侧 `ctx.cancelled_async().await` / `ctx.wait_timeout_async(d)`；关闭第一步就 cancel。
- 启动顺序：配置 → 容器（含条件裁剪）→ refresh → Runner（同步顺序，async 用适配器执行）→ Server（并行 + Ready）→ `run()` 阻塞到信号（或 `start()`/`run_async()` 交还控制权；`#[tokio::main]` 里用 `wait_for_shutdown_async().await`）。
- 关闭顺序：cancel 上下文 → 停 Server → 等线程 → 逆序销毁 → `closed`。

## WebSocket 与 gRPC

```rust
#[controller]
pub struct ChatController;

impl ChatController {
    #[ws("/ws/chat", middleware = "handshakeGuard")]      // 只允许 async fn
    pub async fn chat(&self, mut session: Box<dyn WsSession>, request: Request) -> SpringResult<()> {
        while let Some(frame) = session.recv().await {
            match frame? {
                WsMessage::Text(text) => session.send(WsMessage::Text(text)).await?,
                _ => break,
            }
        }
        Ok(())
    }
}
```

- 需要 `spring-web-axum = { features = ["ws"] }`；默认构建零新增依赖，未开却含 WS 路由会启动期报指引错误。
- 中间件只包握手（短路即拒绝升级）；子协议用注解 `subprotocols = "p1,p2"`（或 `RouteDef::ws(..).with_subprotocols(..)`），亦可在握手中间件的 101 响应上写 `sec-websocket-protocol`；`max_write_buffer_size` 必须 > 128 KiB（axum 内部缓冲），否则启动期报错。
- 长连接关停：handler 注入 `Arc<AppContext>`（内置 `appContext`），`select!` `ctx.cancelled_async()`；适配器 drain 预算兜底。
- gRPC：`GrpcServer::builder(addr)?.add_service(Svc::from_arc(bean)).options(GrpcOptions{..}).drain_timeout(d).build()?`，在 `#[configuration]` 的 `#[bean(server)]` 里返回 `Arc<dyn AsyncServer>`；proto 由应用 `build.rs`（tonic-prost-build）编译；配置键 `spring.grpc.server.{addr,enabled,drain-timeout-ms,timeout-ms,keepalive-interval-ms,keepalive-timeout-ms,max-concurrent-streams,health,reflection}`。`health`/`reflection` 需 crate feature（默认关），未开却请求 → `build()` 报指引错误；reflection 描述应用自身 proto 需在 `build.rs` 加 `.file_descriptor_set_path(...)` 并传 `GrpcOptions::reflection_descriptors`。tonic 服务 trait 不参与 AOP。

## 条件装配

```rust
#[conditional(property = "enable.cache")]                 // 配置项存在
#[conditional(property = "mode", value = "redis")]        // 等于某值
#[conditional(profile = "dev,local")]
#[conditional(bean = "Cache")] / missing_bean / single_bean
#[conditional(any(...))] / #[conditional(all(...))] / #[conditional(not(...))]
```

- 多个 `#[conditional]` 之间是 AND；条件在容器构建期**按定义顺序**求值，`bean`/`missing_bean` 只能看到排在前面的 Bean。
- 被裁掉的 Bean 不实例化；注入它会得到 `ConditionNotMet`（含条件描述），而不是 `MissingBean`。
- `#[bean]` 方法上的 `#[conditional]` 作用于产出的子 Bean。

## 配置

优先级（低 → 高）：`property()` < 基础文件 < Profile 文件 < `spring.config.import` < `SPRING_*` 环境变量 < `-Dkey=value`。

- 默认读 `./conf/app.*`，不存在时回退 `./application.*`；支持 `.toml` / `.json` / `.properties`，`.yaml` / `.yml` 需开启 `spring` 的 `yaml` feature（默认关，未开启时报指引错误而非静默跳过）。
- `SpringApplication::builder().config_dir(dir).profiles(["dev", "local"]).property("k", "v").banner("...")`。
- profile 也可由配置声明驱动：基础文件或 import 文件里的 `spring.profiles.active`（逗号分隔）与 builder profiles 合并（builder 优先、缺失追加），共同驱动 `app-{profile}.*` 加载与 `#[conditional(profile = ...)]`；env 层的 `SPRING_SPRING__PROFILES__ACTIVE` 只影响条件求值，不回溯加载 profile 文件。
- 环境变量：`SPRING_` 前缀 + 大写，`__` 表示层级分隔。**配置键本身以 `spring.` 开头时是双前缀**：`spring.dashboard.port` → `SPRING_SPRING__DASHBOARD__PORT`。
- `spring.app.config.dir` 改写配置目录；`spring.config.import` 一层导入。
- 读取：`ctx.config().get::<T>("k")` / `get_optional` / `get_or` / `bind::<T>("prefix")`。

## AOP

- `#[aspect(order = N)]` + `#[before|after_returning|after_throwing|after|around("Pointcut")]`。
- 只对实现了**本地 trait** 的 Bean 生效（库导出 Bean 可由应用侧 aspect 跨 crate 织入，见「已知限制」与 README「跨 crate AOP」）；被通知的方法必须返回 `SpringResult<T>`；方法不能泛型、`&mut self` 或返回借用值。
- 通知可以是同步 `fn`，也可以是 `async fn`：同步方法走同步通知链，异步方法走异步通知链；两者的异步性必须一致（生成期校验 `E0034`）。异步 `#[around]` 收 `&AsyncProceedingJoinPoint<'_>`，用 `pjp.proceed_async().await`。
- 被代理的 trait 若含 `async fn`，必须标注 `#[async_trait]`（原生 RPITIT 不是 dyn-safe；`?Send` 不支持）。代理 impl 自动挂 `#[::spring::async_trait]`。
- pointcut：`*`、`GreetingService.greet`、`beanName.*`、`Impl.greet`、`execution(* GreetingService.*(..))`，可用 `||` 连接。
- 代理类型在生成文件里可见（`XxxProxy`），必须按 trait 注入。

## 排错速查

| 现象 / 诊断 | 含义与处理 |
| --- | --- |
| `E0014` / `E0015` | `#[inject]` / `#[value]` 注解写法错误 |
| `E0211` / `E0212` | 注入点类型不合法，见「注入类型」说明 |
| `E0220` | 按名注入找不到 Bean（或库未导出该 Bean） |
| `E0221` / `E0222` | 找不到实现该 trait / 该类型的 Bean |
| `E0228` | 多个候选无法抉择：加 `#[primary]` 或 `#[inject(bean = "x")]` |
| `E0034` | 通知与被通知方法的异步性不一致（同步/异步通知链不桥接；把通知改成 `async fn` 或目标改同步） |
| `E0312` | 应用通知命中 schema 1 库 Bean（库元数据无 trait 方法签名）；重新生成库产物即可 |
| `E0313` | 应用通知命中导出多个可代理 trait 的库 Bean（暂不支持） |
| `E0230` | 生成期检测到循环依赖（构造期真环；`Lazy<T>` 边可解全 lazy 环） |
| `E0250` / `E0251` / `E0252` | 集合注入的条目/通配符/限定符错误 |
| `W0202` | 同一名字从两条路径 `use` 导入；生成签名用首个扫描到的导入，显式写全路径可覆盖 |
| `E0401` | `#[pre_destroy]` 签名/可见性错误（必须 `&self`） |
| `E0402` / `E0403` | Runner/Server Bean 被代理或非单例 |
| `E0405` | `#[autowired(value(...))]` 绑定到不存在的参数 |
| `E0410`–`E0414` | `#[bean]` 方法签名/返回值/父类不是 `#[configuration]`/父类被代理 |
| `E0420` | `#[conditional]` 语法错误 |
| `E0433`（`#[ws]`） | WS handler 不是 `async fn`，或签名不是 `&self` + `Box<dyn WsSession>` + `Request` → `SpringResult<()>` |
| `E0432`（WS 与 GET 同路径） | WS 路由线上占 GET（Upgrade），与 `#[get]` 或另一 `#[ws]` 同路径即冲突 |
| 启动期 `route table contains WebSocket route` | `spring-web-axum` 未开 `ws` feature 却含 WS 路由；按错误里的 cargo 片段启用 |
| `E0222`（`AppContext`） | 内置 `appContext` Bean 可直接 `#[inject] Arc<AppContext>`（生成 `ctx.require::<::spring::AppContext>`） |
| 启动期 `ConditionNotMet` | 注入的 Bean 被条件裁掉了；看错误里的条件描述，或 `container.skipped()` / Dashboard `/api/beans` 的 `skipped` |
| 启动期 `CircularDependency` | 运行时循环（生成期一般已拦住） |
| 端口先开 / 未就绪 | Dashboard 现在是 Server，在 `refresh()` 之后才绑定；若仍遇到检查自定义 Server 是否在 listen 后才 `trigger_and_wait()` |

## 装配报告（不用重放启动日志）

```bash
cargo spring generate --manifest-path examples/hello-spring/Cargo.toml --report examples/hello-spring/docs/wiring-report.md
```

报告列出每个 Bean 的条件、依赖、配置键，以及每个注入点的候选集、选中项和原因（`only candidate` / `primary candidate` / `explicit bean name` / `explicit order tag` / `bean-name order`）。示例产物见 `examples/hello-spring/docs/wiring-report.md`。

## 代码地图

| 内容 | 位置 |
| --- | --- |
| 运行时容器、生命周期、条件、配置、AOP、Dashboard | `crates/spring-core/src/{container,lifecycle,condition,config,aop,dashboard,app,bean}.rs` |
| 共享 tokio runtime（`block_on`/`runtime_handle`） | `crates/spring-core/src/async_rt.rs` |
| 注解（纯元数据，pass-through） | `crates/spring-macros/src/lib.rs` |
| 扫描 / 解析 / 生成 | `crates/spring-codegen/src/{ast,resolve,emit,report,metadata,imports,pointcut}.rs` |
| WebSocket 中立会话协议 / 路由 | `crates/spring-web/src/ws.rs`、`route.rs`（`RouteKind`、`RouteDef::ws`、握手 sentinel） |
| WebSocket axum 适配（`ws` feature） | `crates/spring-web-axum/src/ws.rs`、`server.rs::serve_ws_route` |
| gRPC starter | `crates/spring-grpc/src/{server,props}.rs`（`GrpcServer` + `GrpcOptions` + `GrpcServerProperties`） |
| CLI | `crates/cargo-spring/src/main.rs` |
| 门面（用户只依赖它） | `crates/spring/src/lib.rs` |
| 示例 | `examples/hello-spring`（应用）、`examples/greeting-lib`（导出 Bean 的库）、`examples/web-demo`（HTTP + `/ws/chat`）、`examples/grpc-demo`（proto-first gRPC） |
| 文档 | `README.md`、`docs/improvement-plan.md`、`docs/user-interface.md`、参考文档 `docs/spring-go/` |

## 测试怎么写

- 代码生成测试：`crates/spring-codegen/tests/generate.rs`，用 `project(源码)` + `outcome(&dir)` 断言 `outcome.code`（常先 `compact()` 去空白）与 `outcome.diagnostics` 的 `code`。
- 运行时测试：`crates/spring-core/tests/*.rs`（`lifecycle.rs`、`conditions.rs`、`config_layers.rs`、`testing.rs`、`dashboard.rs`），用 `BeanDefinition::builder(...).factory(...)` 直接构造定义，或 `TestContext::builder()` 做隔离测试。
- 改完生成器后要跑 `cargo spring generate` 重新生成示例产物，否则 `cargo check -p hello-spring` 验证的是旧代码。

## 已知限制

- 循环依赖：构造期真环生成期报 `E0230`；`Lazy<T>` 注入边不进创建图，全 lazy 环由 refresh 末尾的填充步骤解开。
- AOP 对本地 trait 生效，同步与 `#[async_trait]` 异步方法都支持（通知与方法异步性需一致，`E0034`）；`#[bean]` 产出的 Bean 不参与代理。跨 crate（库导出 Bean）织入已实现（schema 2 + 应用侧 `XxxAppProxy` 包装代理，链序：应用通知 → 库通知 → 目标；`E0312` schema 1 库、`E0313` 多 trait 库为边界诊断）——定位能力补齐，尽量少用，优先库自带 aspect 或本地 AOP；被通知的导入 Bean 只能按 trait 注入，其库侧 typed accessor 由应用侧同名访问器接管。
- 异步：所有 async 逻辑跑在同一个共享 runtime 上；`#[bean]` 方法返回 trait object 仍不允许（`E0411`），async Server/Runner 需以 stereotype 结构体实现；`AsyncMiddleware`（异步中间件链）暂缺，同步中间件包 async handler 时走 `spawn_blocking` 桥。
- WebSocket：`#[ws]` 只允许 `#[controller]` 的 `async fn`，签名 `(&self, Box<dyn WsSession>, Request) -> SpringResult<()>`；需要 `spring-web-axum` 的 `ws` feature（默认关）。中间件只作用于握手，不拦截逐帧；`WsMessage::Close` 带 `WsClose { code, reason }` 双向映射（reason 按 123 字节截断）；独立 WS 端口暂缺。WS handler 参与 AOP（走 controller 有效类型）。
- gRPC：tonic 服务 trait 是生成物，不参与 AOP；proto 管线留在应用（`build.rs`）。`GrpcServer` 与 HTTP 服务器并行、各自端口；多服务用重复 `add_service`。
- 条件没有 `expr:` 表达式引擎，用 `#[conditional]` 内置条件或 `FnCondition`。
- YAML 配置需 `spring` 的 `yaml` feature（默认关）；日志可接 `tracing`（`tracing` feature 门控，EventBus 事件镜像并透传 wiring 字段）；装配决策已进运行时（`/api/wiring`、`BeanEvent.owner/candidates/selected`）。
