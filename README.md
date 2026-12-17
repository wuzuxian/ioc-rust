# Rust Spring

一个用 Rust 实现的 Spring 风格应用框架：**IoC 容器、AOP、配置注入管理、CLI 代码生成，以及实时 Bean 控制台**。

注解只承载元数据，不参与运行时反射。`cargo spring generate` 扫描源码、校验依赖图并生成显式的 Rust 装配代码；运行时只执行生成的工厂函数，所以启动路径可读、可调试，也能在编译期发现大部分装配错误。

![Dashboard 总览](docs/dashboard-overview.png)

> 示例项目运行在 `http://127.0.0.1:8090`，左侧是 Bean 定义列表，右侧是创建状态、生命周期事件、依赖图、配置和切面视图。

完整的 API/CLI/Dashboard/元数据接口说明见 [用户接口文档](docs/user-interface.md)。

---

## 特性

- **IoC**
  - `singleton` / `prototype` 作用域，`lazy`、`primary` 语义
  - 字段注入、构造器注入、按类型/按 Bean 名限定注入
  - `Option<Arc<T>>` 可选依赖
  - 集合注入：`Vec<Arc<T>>` / `HashMap<String, Arc<T>>`，支持 `auth,*,c?` 排序与过滤
  - `#[bean]` 工厂方法：配置类导出第三方类型或子 Bean，自动生成定义与访问器；支持返回 lifecycle trait object（`Arc<dyn AsyncServer>` 等，自动包适配器）
  - `spring::Lazy<T>` 延迟注入：两段式装配（refresh 末尾统一填槽），环上全为 lazy 边时合法打破构造循环
  - 条件装配：`#[conditional(...)]` 支持配置项、Bean 存在性、profile 及 `any` / `all` / `not` 组合
  - 构造器参数可绑定配置：`#[autowired(value(host = "redis.host", default = "localhost"))]`
  - 线程安全的单例创建、并发等待、循环依赖静态与运行时检测
  - `#[post_construct]` 初始化回调与 `#[pre_destroy]` 销毁回调（按创建逆序执行）
- **应用启停**
  - 显式阶段：加载配置 → 创建 Bean → 执行 `Runner` → 并行启动 `Server`（Ready 屏障）
  - 可注入的根上下文 `Arc<AppContext>`，关闭时取消并唤醒等待者
  - 优雅关闭：取消上下文 → 停止 Server → 逐 Server drain 预算（`drain_timeout()`，超时放弃并记事件）→ 等待线程退出 → 逆序销毁 Bean
- **可选日志（tracing feature）**
  - `logging_from_env()`：容器初始化之前安装 `RUST_LOG` 驱动的 subscriber
  - EventBus 事件全部镜像到 `tracing`（失败类事件 warn/error）
  - `run()` 阻塞到退出信号，`run_async()` / `start()` 交还控制权
- **AOP**
  - `before` / `after_returning` / `after_throwing` / `after` / `around`
  - 通知排序、Spring 风格 pointcut（`execution(* GreetingService.*(..))` 也可用）
  - 基于 trait 的静态代理，生成代码中可以直接看到代理类型和通知链
- **配置**
  - TOML 文件、profile 覆盖、环境变量覆盖
  - `#[value("key", default = ...)]` 字段注入
  - `SpringApplication::property()` 最低优先级默认值、`definitions_override()` 按名替换 Bean
  - TOML / JSON / properties、`./conf/app.*` 约定、多 profile、`spring.config.import`、`-Dkey=value`
  - Banner 与 `--report` 装配报告
  - `TestContext` 门面：内存配置 + Mock 覆盖，不启动 Runner/Server
  - `#[config_properties(prefix = "app")]` + serde 整结构绑定
  - Dashboard 配置树自动脱敏
- **CLI / 代码生成**
  - `cargo spring init` 脚手架
  - `cargo spring generate` 扫描并生成
  - `cargo spring check` 只校验不写文件
  - `cargo spring dev` 生成后直接运行
- **Web 控制台**
  - Bean 定义、实际/生效类型、作用域、状态、创建耗时、解析次数
  - 依赖图、生命周期事件流、配置树、切面列表
  - 手动实例化 lazy/prototype Bean，刷新 singleton
  - 2 秒自动刷新、搜索、状态/角色筛选、明暗主题
- **跨 crate 库 Bean**
  - 库自己运行代码生成，导出 `beans.json` 元数据与公开的 `definitions()` / 访问器
  - 应用通过 `cargo metadata` 自动发现 path/workspace/registry 依赖中的元数据
  - 应用 Bean 可以按 trait 或具体类型注入库导出的 Bean，运行时会自动合并库定义
- **Web MVC（与底层无关）**
  - `spring-web` 定义与 HTTP 引擎无关的 `Request` / `Response` / `Handler` / `AsyncHandler` / `Middleware` / `RouteTable` 抽象
  - 路由注解：`#[get("/users/{id}")]` / `#[post]` / `#[put]` / `#[delete]` / `#[patch]` / `#[head]` / `#[options]`，生成期校验路径语法、签名与跨 controller 重复（E0430–E0435）；handler 支持 `async fn`
  - `cargo spring generate` 把全部路由聚合成 `webRoutes` Bean（`spring_web::RouteTable`），装配报告列出路由表
  - `spring-web-axum` starter：`AxumWebServer` 实现 `Server` 生命周期，构造期绑端口快速失败，异步 handler 原生跑在事件循环、同步 handler 走 `spawn_blocking`，优雅关闭对齐 AppContext 取消
  - 路径参数 `{name}`、查询参数、JSON body 的中性 API；中间件按名引用 Bean（`middleware = "loggingFilter"`）
- **异步（tokio）**
  - 框架内置共享 multi-thread runtime，`#[tokio::main]` 应用可用 `.runtime(Handle::current())` 统一到自己的 runtime
  - `#[bean] async fn` / `#[autowired] async` / `#[post_construct]` / `#[pre_destroy]` 支持 async，生成代码用 `async_rt::block_on` 桥接同步容器
  - `AsyncRunner` / `AsyncServer` trait（`async-trait`）：复用同步的 Runner 顺序与 Server 并行/就绪屏障/关停机制
  - `AppContext::cancelled_async()` / `wait_timeout_async()`、`ReadySignal::wait_async()`：异步代码可 `.await` 关停与就绪信号
  - `#[tokio::main]` 入口用 `started.wait_for_shutdown_async().await` 等待退出

---

## 快速开始

要求 Rust 1.85+。

### 运行仓库内示例

```bash
cargo install --path crates/cargo-spring

# 示例的 Repository Bean 来自 greeting-lib，先生成库侧元数据
(cd examples/greeting-lib && cargo spring generate)

cd examples/hello-spring
cargo spring generate       # 自动发现并导入 greeting-lib 的 Bean 元数据
cargo run                   # 启动应用和 Dashboard
```

打开 <http://127.0.0.1:8090>。

也可以直接：

```bash
cd examples/hello-spring
cargo spring dev            # generate + cargo run
```

> 库的生成产物已提交时，应用侧可以单独运行 `cargo spring generate`。如果修改了库的注解，先重新生成库。

结束应用：`Ctrl-C`，或调用 Dashboard 的 shutdown 接口（见后文 API 表）。

### 新建项目

```bash
cargo spring init demo
cd demo
cargo spring dev
```

`init` 会优先使用与 CLI 同仓库的 `crates/spring`；如果框架已发布，也可以显式指定路径：

```bash
cargo spring init demo --framework-path /path/to/ioc-rust/crates/spring
```

---

## 示例项目

示例由五个 crate 组成：

- `examples/greeting-lib`：导出 `GreetingRepository` Bean 的库
- `examples/hello-spring`：应用，注入库中的 Repository，并演示构造器注入、配置、原型作用域、生命周期和 AOP
- `examples/web-demo`：Web MVC 示例——`#[controller]` + 路由注解 + `spring-web-axum` starter，`cargo spring dev --manifest-path examples/web-demo/Cargo.toml` 后访问 `http://localhost:9090/users/1`；另含 `/ws/chat` 广播聊天室（WebSocket）
- `examples/grpc-demo`：gRPC 示例——proto-first（应用自带 `proto/` + `build.rs`）+ `#[bean(server)]` 装配 `spring-grpc`，演示 unary 与 server-streaming RPC

库侧：

```rust
// examples/greeting-lib/src/repository.rs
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
# examples/greeting-lib/Cargo.toml
[package.metadata.spring]
metadata = "src/generated/beans.json"
```

应用侧可以直接注入库导出的 trait：

```rust
use greeting_lib::GreetingRepository;
use spring::prelude::*;

pub trait GreetingService: Send + Sync {
    fn greet(&self, greeting: &str) -> SpringResult<String>;
}

#[service(name = "greetingService")]
pub struct GreetingServiceImpl {
    #[inject]
    pub(crate) repository: Arc<dyn GreetingRepository>,
    #[value("greeting.prefix", default = "dear")]
    pub(crate) prefix: String,
}

impl GreetingService for GreetingServiceImpl {
    fn greet(&self, greeting: &str) -> SpringResult<String> {
        Ok(format!("{greeting}, {}, {}", self.repository.find_name(), self.prefix))
    }
}

#[aspect(order = 10)]
pub struct LoggingAspect {
    #[inject]
    pub(crate) audit: Arc<AuditLog>,
}

impl LoggingAspect {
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

生成后的调用方式：

```rust
fn main() -> SpringResult<()> {
    SpringApplication::builder()
        .config_file("application.toml")
        .definitions(generated::definitions())
        .dashboard_from_config()
        .run(|ctx| {
            let service = generated::get_greeting_service(ctx)?;
            println!("{}", service.greet("Hello")?);
            Ok(())
        })
}
```

`generated::definitions()` 返回显式的 `Vec<BeanDefinition>`；如果应用导入了带元数据的依赖，它会先合并库的 `definitions()`。`generated::get_<bean>()` 是应用本地 Bean 的类型化访问器，库 Bean 使用库导出的访问器或 `Container`。生成文件位于 `src/generated/mod.rs`，由 CLI 维护，不应手改。

---

## 跨 crate 库 Bean

这条链路采用“库自己生成并导出元数据”的方式，避免应用扫描依赖源码，也避开 Rust 的私有字段限制。

### 库侧约定

1. **公开 API**：希望被应用注入的结构体、trait，以及它们所在的模块链必须是 `pub`。库内部可以继续使用 `pub(crate)` Bean，它们会被注册，但不会作为应用注入候选。
2. **挂载生成模块**：

   ```rust
   // src/lib.rs
   pub mod generated;   // CLI 生成 src/generated/mod.rs
   pub mod repository;
   ```

   生成模块内含 `pub fn definitions()`、公开代理类型和访问器。
3. **声明元数据路径**：

   ```toml
   [package.metadata.spring]
   metadata = "src/generated/beans.json"
   ```

   没有这个标记时，应用侧会尝试约定路径 `src/generated/beans.json`。
4. **生成并发布**：

   ```bash
   cargo spring generate
   ```

   生成 `src/generated/mod.rs` 与 `src/generated/beans.json`，两者都应提交或随 crate 发布。
5. 重新生成库后，应用侧需要再执行一次 `cargo spring generate`，让依赖注入代码与元数据同步。

### 应用侧自动发现

应用执行 `cargo spring generate` 时会：

1. 运行 `cargo metadata --no-deps`，读取当前包的直接依赖；
2. 对 path / workspace 依赖读取其 `Cargo.toml` 中的元数据路径；
3. 对 registry 依赖在 `$CARGO_HOME/registry/src` 中查找已下载且带有 `beans.json` 的版本；
4. 解析元数据（schema 2 携带 trait 方法签名、逐 Bean 定义构建器、typed factory 与条件描述），把导出的 Bean 加入统一的依赖解析候选集；
5. 在应用生成的 `definitions()` 中合并库定义——未命中跨 crate 通知的库走 `::lib_alias::generated::definitions()` 全量导入；被应用 aspect 通知命中的库切换为逐 Bean 引入，命中的 Bean 换成应用生成的同名替换定义；
6. 为应用 Bean 生成跨 crate 注入代码，例如：

   ```rust
   let repo: Arc<dyn ::greeting_lib::repository::GreetingRepository> = {
       let bean: Arc<::greeting_lib::repository::InMemoryGreetingRepository> =
           ctx.require("inMemoryGreetingRepository")?;
       bean
   };
   ```

可用的 CLI 控制项：

```bash
cargo spring generate --no-auto-import
cargo spring generate --import greeting_lib=../greeting-lib/src/generated/beans.json
cargo spring generate --module generated
cargo spring generate --metadata-output src/generated/beans.json
```

- `--import` 的路径相对于项目根目录，别名必须是合法 Rust 标识符。
- `--module` 要与实际挂载生成文件的模块名一致；默认 `generated`。
- `--metadata-output` 修改库侧元数据路径时，记得同步更新 `package.metadata.spring.metadata`。

### 跨 crate AOP（应用通知织入库 Bean）

应用的 aspect 可以织入库导出的 Bean。实现是纯静态的双层链：库为每个 public 且可代理的 Bean 额外导出 typed factory（`__spring_typed_factory_N`，含 `#[pre_destroy]` 的还导出 destroy 直通）；应用生成器对被通知命中的导入 Bean 生成**同名替换定义**——factory 先调库 typed factory 构造原始 Bean（可能是库自己的代理，也可能是普通实例），再包一层应用侧的 `XxxAppProxy` 包装代理。链序确定：**应用通知（外层）→ proceed → 库通知（内层）→ 目标**。

```rust
// 应用侧：织入库导出的 GreetingRepository.find_message
#[aspect(order = 20)]
pub struct CrossCrateAspect;

impl CrossCrateAspect {
    #[before("GreetingRepository.find_message", order = 5)]
    pub(crate) fn before(&self, join_point: &JoinPoint) { /* ... */ }

    #[around("GreetingRepository.find_message")]
    pub(crate) fn around_message(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}
```

完整示例见 `examples/hello-spring`（`CrossCrateAspect` 织入 `greeting-lib` 的两个 Bean）。

边界：

- 需要库元数据为 schema 2（重新生成即可）；命中 schema 1 库报 `E0312`。
- 库 Bean 必须恰好导出一个可代理 trait，多 trait 报 `E0313`；`#[conditional]` 条件会随 schema 2 导出并在替换定义里原样重建。
- 被通知的导入 Bean 只能按 `Arc<dyn Trait>` 注入（与本地 AOP 一致，具体类型注入报 `E0227`）。
- 被通知的导入 Bean 的库侧 typed accessor 不再匹配新存储类型，应用侧会生成自己的 `get_<bean>` 访问器（返回 `Arc<dyn Trait>`）。
- 生成顺序：**先库后应用**；只改了库注解时两側都要重新生成。
- 使用定位（评审结论）：**能力补齐，尽量少用**——优先库自带 aspect（库声明自己的通知）＞ 应用本地 trait 的 AOP ＞ 跨库 AOP。只有"无法改造库、又需要在应用侧统一追加日志/计量"的场景才考虑；每用一个都应在代码注释或文档中写明理由。

### 边界

- 只有库中 `pub` 的 Bean 才能被应用注入；未公开 Bean 仍会随库定义注册，供库内部使用。
- 应用侧的 AOP 切面可以织入库 Bean（见下方「跨 crate AOP」）；未被通知命中的库 Bean 仍由库自己的代理/原样实例供注入。
- 目前自动发现针对**直接依赖**。如果库自身还导入了其他库，库的 `definitions()` 会包含其导入定义；此时应用不要再把同一个传递依赖作为直接导入，否则运行时会报重复 Bean 名。库名冲突也会在生成期以 `E0311` 报出。
- 库元数据当前为 schema 2（携带 trait 方法签名与 typed factory）。应用通知命中 schema 1 库 Bean 时报 `E0312`——升级框架后请重新生成库产物；未命中的 schema 1 库继续可用。
- registry 自动发现要求源码已下载到 cargo registry，且发布包中包含 `beans.json`；否则用 `--import` 显式指定。
- optional / target-specific 依赖不会自动导入。

---

## 注解语义

### 类型级

| 注解 | 作用 |
| --- | --- |
| `#[component]` / `#[service]` / `#[repository]` / `#[controller]` | 声明组件 Bean；`controller` 是路由注解的唯一宿主角色 |
| `#[get("/users/{id}")]` 等（`post` / `put` / `delete` / `patch` / `head` / `options`） | controller 方法上的路由声明；生成期校验路径与签名，聚合进 `webRoutes` Bean；可选 `middleware = "a,b"` 按名引用中间件 Bean；handler 可为 `async fn`（生成 `RouteDef::*_async` 注册） |
| `#[configuration]` | 配置类；可用 `#[bean]` 方法导出子 Bean，常与 `#[config_properties]` 连用 |
| `#[config_properties(prefix = "app")]` | 用 serde 将 `app` 子树绑定到整个结构体；可单独作为 Bean 声明 |
| `#[aspect]` | 声明切面 Bean，扫描类中的通知方法 |
| `#[scope("prototype")]` 或 `#[service(scope = "prototype")]` | 作用域，默认 singleton |
| `#[conditional(property = "k")]` / `(property = "k", value = "v")` | 配置项存在或等于指定值时注册 |
| `#[conditional(profile = "dev,local")]` | 激活的 profile 命中其一才注册 |
| `#[conditional(bean = "x")]` / `missing_bean` / `single_bean` | 按 Bean 名或类型名判断存在性 |
| `#[conditional(any(...))]` / `all(...)` / `not(...)` | 条件组合；多个 `#[conditional]` 之间是 AND |
| `#[lazy]` | 延迟初始化 singleton |
| `#[primary]` | 同类型多个候选时的首选 Bean |
| `#[order(5)]` | 切面/通知顺序；数字小的在外层执行 |

`#[service(name = "greetingService", scope = "prototype", lazy, primary)]` 也支持在同一行声明。

### 字段 / 构造器 / 生命周期

| 注解 | 说明 |
| --- | --- |
| `#[inject]` | 按字段类型注入；类型为 trait object 时按“实现了该 trait 的 Bean”解析 |
| `#[inject(bean = "foo")]` | 显式指定候选 Bean |
| `#[inject(beans = "a,*,c?")]` | 集合注入的排序与过滤：`*` 为其余 Bean（按名排序），`name?` 允许缺失 |
| `#[value("key")]` | 注入配置；缺失时报错 |
| `#[value("key", default = 8080)]` | 缺失时使用默认值，支持字符串/数字/布尔及普通 Rust 表达式 |
| `#[autowired]` | 标注构造器；参数按类型注入（含集合类型） |
| `#[bean]` / `#[bean(name = "x", lazy, primary, scope = "...")]` | 标在配置类的实例方法上，方法返回值注册为子 Bean；方法参数按类型注入；支持 `async fn`（生成代码用 `async_rt::block_on` 桥接）。默认 Bean 名是方法名的驼峰形式（`connection_pool` → `connectionPool`） |
| `#[autowired(value(p = "key", default = ...))]` | 把配置值绑定到构造器的具名参数。Rust 不允许属性宏出现在函数参数上，因此绑定写在构造器注解里；构造器支持 `async fn` |
| `#[post_construct]` | 构造完成、发布到容器前调用；支持 `()` 或返回可 `Display` 错误的 `Result`；支持 `async fn`（`#[pre_destroy]` 同样支持） |

字段注入要求字段至少有 `pub(crate)` 可见性，因为生成代码位于同 crate 的 `src/generated` 模块中。构造器注入没有这个限制。

### AOP

| 注解 | 方法签名 |
| --- | --- |
| `#[before("Pointcut")]` | `fn(&self, &JoinPoint)` |
| `#[after_returning("Pointcut")]` | `fn(&self, &JoinPoint)`，仅在目标成功时调用 |
| `#[after_throwing("Pointcut")]` | `fn(&self, &JoinPoint, &SpringError)` |
| `#[after("Pointcut")]` | `fn(&self, &JoinPoint)`，无论成功失败都调用 |
| `#[around("Pointcut")]` | `fn(&self, &ProceedingJoinPoint<'_>) -> SpringResult<Box<dyn Any + Send + Sync>>` |

通知方法必须是 `pub` 或 `pub(crate)`，接收 `&self`，无泛型；可以是同步 `fn`，也可以是 `async fn`（异步通知）。`#[around]` 中 `pjp.proceed()` 只能调用一次。

pointcut 支持：

```text
*                                  # 所有方法
GreetingService.greet              # 接口 + 方法
greetingService.*                  # Bean 名 + 任意方法
GreetingServiceImpl.greet          # 实现类型 + 方法
execution(* GreetingService.*(..)) # Spring/AspectJ 风格
```

多个 pointcut 可以用 `||` 连接。AOP 只对实现了**本地 trait** 的 Bean 生效；被通知的方法必须返回 `spring::SpringResult<T>`，以便通知错误可以向上传播。库导出 Bean 的跨 crate 织入已支持（见「跨 crate 库 Bean」章节的跨 crate AOP 小节），但定位是**能力补齐，尽量少用**——优先库自带 aspect 或本地 AOP。

```rust
#[around("GreetingService.*")]
pub(crate) fn around(
    &self,
    pjp: &ProceedingJoinPoint<'_>,
) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
    let result = pjp.proceed()?;
    Ok(result)
}
```

**异步 AOP**：`#[async_trait]` trait 的 `async fn` 方法可以被通知——同步方法走同步通知链，异步方法走异步通知链。通知与目标方法的异步性必须一致（代码生成期静态校验，不一致报 `E0034`），异步 `#[around]` 收到 `&AsyncProceedingJoinPoint<'_>` 并 `pjp.proceed_async().await`：

```rust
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
        println!("took {:?}", started.elapsed());
        Ok(result)
    }
}
```

约束：异步 trait 必须标注 `#[async_trait]`（原生 `async fn` trait 不是 dyn-safe，无法作为 `Arc<dyn Trait>` 注入）；`#[async_trait(?Send)]` 不支持。

---

## 为什么注解是“元数据”

Java 的注解由运行时反射读取；Rust 没有反射，且 **Rust 不允许在结构体字段上使用自定义属性宏**。因此本项目采用两层设计：

1. 类型级注解（`#[service]` 等）是 pass-through 属性宏。展开时只做一件事：为 Bean 结构体补上 `#[derive(SpringBean)]`。
2. `SpringBean` derive 不生成任何逻辑，只注册字段辅助属性 `#[inject]` / `#[value]`，让它们成为合法的惰性元数据。
3. `cargo spring generate` 读取原始源码中的注解，完成依赖解析与代码生成。

所以：

- 编译器不会因为注解自动产生 DI 行为；
- 控制台看到的 Bean 定义与实际运行代码来自同一份生成文件；
- 出错可以定位到具体的注解行，而不是宏展开后的位置。

由于类型级注解宏会生成 `#[derive(::spring::SpringBean)]`，请通过 facade crate `spring` 使用框架（示例与脚手架默认如此）。如果直接依赖 `spring-core` + `spring-macros`，需要自行写 `#[derive(spring_macros::SpringBean)]`。

---

## 代码生成流水线

```text
src/**/*.rs
   │  syn 解析
   ▼
注解模型 ──► 类型重写 ──► AOP 切点匹配 ──► 依赖解析 ──► 循环检测
   │                                                     │
   ├─ 读取依赖 beans.json ──► 合并库 Bean 候选集 ────────┤
   │                                                     ▼
   └──────────────────────────────► 生成 src/generated/mod.rs
                                       （工厂函数、代理、通知适配器、访问器）
                                    + 生成 src/generated/beans.json
```

CLI 会检查：

- 重复 Bean 名、私有注入字段、未知依赖、歧义候选、自注入
- 循环依赖（生成期直接报错；环上每条边都是 `Lazy<T>` 时放行，运行期填充）
- AOP 方法是否返回 `SpringResult<T>`、trait 是否可代理、通知签名是否匹配
- 未匹配任何本地 trait 方法的 pointcut（警告）
- 用到的配置项会记录到 Bean 元数据，Dashboard 可直接查看
- 导入库的 Bean 名是否与本 crate 冲突（`E0311`）

生成文件包含：

```rust
fn __spring_factory_1(ctx: &Container) -> SpringResult<Arc<dyn Any + Send + Sync>> { ... }
fn __spring_definition_1() -> BeanDefinition { ... }
pub struct GreetingServiceImplProxy { target: ..., chain: AdviceChain }
pub fn definitions() -> Vec<BeanDefinition> {
    definitions.extend(::greeting_lib::generated::definitions());
    // 本 crate 的定义...
}
pub fn get_greeting_service(ctx: &Container) -> SpringResult<Arc<GreetingServiceImplProxy>> { ... }
```

同时生成 `beans.json`，供依赖此 crate 的应用导入。CLI 只会在校验通过时覆盖生成文件；写入后会调用 `rustfmt`（若可用）。

> 注解改动后需要重新执行 `cargo spring generate`；使用 `cargo spring dev` 会自动先执行生成。

---

## CLI

```bash
cargo spring init <name> [--framework-path <path>]
cargo spring generate [--manifest-path <Cargo.toml>] [--src <dir>] [--output <file>]
                      [--module <name>] [--metadata-output <file>] [--report <file>]
                      [--no-auto-import] [--import <alias>=<metadata.json>]
cargo spring check    [--manifest-path <Cargo.toml>] [--src <dir>]
                      [--no-auto-import] [--import <alias>=<metadata.json>]
cargo spring dev      [--manifest-path <Cargo.toml>] [--src <dir>] [--module <name>]
                      [--no-auto-import] [--import <alias>=<metadata.json>]
                      [-- <cargo run args>]
```

- `generate` 默认扫描 `src`，输出 `src/generated/mod.rs`，并在旁边写 `beans.json`。
- `--report` 额外写一份 Markdown 装配报告：每个 Bean 的条件、依赖、配置键，以及每个注入点的候选集、最终选择和选择原因（唯一候选 / `primary` / 显式命名）。
- `check` 不写文件，适合 CI。
- `generate` / `check` 在存在 error 诊断时返回非零退出码。
- 生成文件默认位于被扫描目录内，但会被排除在后续扫描之外，不会重复生成。
- 默认自动导入直接依赖中的库 Bean 元数据；`--no-auto-import` 关闭，`--import` 可显式指定。
- `--module` 必须与生成文件实际挂载的模块名一致（默认 `generated`）。

不使用 cargo 子命令时也可以直接运行编译出的二进制：

```bash
./target/debug/cargo-spring generate --manifest-path examples/hello-spring/Cargo.toml
```

---

## 配置

默认优先读取 `./conf/app.*`，目录不存在时回退到 `./application.*`；支持 `.toml`、`.json`、`.properties` 三种格式，`.yaml` / `.yml` 需要启用 `spring` 的 `yaml` feature（见下）：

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
```

加载顺序（后者覆盖前者）：

1. `SpringApplication::property()` 设置的默认值
2. 基础配置 `app.{toml,json,properties}`（或 `config_file()` 指定的文件）
3. Profile 配置 `app-{profile}.*`，多个 profile 按声明顺序覆盖
4. `spring.config.import` 引入的文件（一层，与声明它的文件同优先级）
5. `SPRING_*` 环境变量
6. `-Dkey=value` 命令行参数（`-Ddebug` 等价于 `true`）

激活 profile 有两个来源，合并后一起生效（builder 传入的在前，配置声明的追加在后）：

- builder 的 `profile()` / `profiles()`；
- 配置层声明的 `spring.profiles.active`（逗号分隔，写在基础文件或 `spring.config.import` 引入的文件里）。

两者都会驱动 `app-{profile}.*` profile 文件加载与 `#[conditional(profile = "...")]` 条件。边界：`SPRING_SPRING__PROFILES__ACTIVE` 环境变量在最后的应用层生效，可以覆盖条件求值，但**不会**回头加载 profile 文件——只有配置层声明的 profile 才驱动 profile 文件。

**YAML 配置**（feature 门控）：在 `spring` 上启用 `yaml` feature 后，`app.yaml` / `app.yml` 及其 profile 变体会被识别并参与上面的分层覆盖：

```toml
spring = { features = ["yaml", "tracing"] }
```

未启用时遇到 YAML 文件会报带指引的错误（提示开启 `yaml` feature），而不是静默跳过；默认构建不引入任何 YAML 依赖。启用时使用的解析器是 [`serde_yaml_ng`](https://crates.io/crates/serde_yaml_ng)（上游 `serde_yaml 0.9` 已归档，本项目迁移到其 API 兼容的维护分叉，触点只有 `yaml_to_json` 一处）。

`spring.app.config.dir` 可以改写配置目录；它本身需要由环境变量、命令行或 `config_dir()` 提供：

```rust
SpringApplication::builder()
    .config_dir("./conf")          // 或 .config_file("./conf/app.toml")
    .profiles(["dev", "local"])    // 后者覆盖前者
    .property("server.host", "0.0.0.0")  // 最低优先级
    .banner("my-app v1.0")
```

环境变量映射规则：`SPRING_` 前缀 + 大写、`__` 表示层级分隔。例如：

```bash
SPRING_GREETING__PREFIX=Hi cargo run
SPRING_SPRING__DASHBOARD__PORT=18090 cargo run   # spring.dashboard.port
```

配置读取 API：

```rust
let port: u16 = ctx.config().get("server.port")?;
let port: u16 = ctx.config().get_or("server.port", 8080)?;
let value: Option<String> = ctx.config().get_optional("feature.label")?;
let settings: AppSettings = ctx.config().bind("app")?;
```

Dashboard 的 `/api/config` 会屏蔽包含 `password`、`secret`、`token`、`credential`、`api_key` 等关键词的键。

---

## 异步支持（tokio）

框架在保留同步 API 的基础上原生适配 tokio。默认所有异步逻辑跑在框架内置的共享 multi-thread runtime 上；`#[tokio::main]` 应用可以把整棵应用统一到自己的 runtime：

```rust
#[tokio::main]
async fn main() -> SpringResult<()> {
    let mut app = SpringApplication::builder()
        .config_file("application.toml")
        .runtime(tokio::runtime::Handle::current()) // 统一 runtime（可选）
        .definitions(generated::definitions())
        .run_async()?;

    // ... 启动期逻辑 ...

    app.wait_for_shutdown_async().await; // 不阻塞 executor 的等待
    app.shutdown();
    Ok(())
}
```

### 可以写 async 的地方

| 位置 | 写法 | 执行位置 |
| --- | --- | --- |
| `#[bean]` 工厂方法 | `async fn remote_client(&self) -> SpringResult<Arc<T>>` | 启动期 `async_rt::block_on` 桥接 |
| `#[autowired]` 构造器 | `async fn new(...) -> Self` | 同上 |
| `#[post_construct]` / `#[pre_destroy]` | `async fn` | 同上 |
| `AsyncRunner`（`#[async_trait]`） | `async fn run(&self, ctx: &AppContext)` | 共享 runtime，按定义顺序执行 |
| `AsyncServer`（`#[async_trait]`） | `async fn run(&self, ctx: AppContext, ready: ReadySignal)` | 共享 runtime，就绪屏障用 `ready.trigger_and_wait_async().await` |
| 路由 handler | `#[get("/x")] async fn` | axum 事件循环原生执行 |
| 关停等待 | `ctx.cancelled_async().await` / `app.wait_for_shutdown_async().await` | 事件驱动，无轮询 |

异步 Bean 工厂、Runner、Server 与 async handler 共享同一个 runtime（内置的或 `.runtime(handle)` 指定的），因此跨 Bean 传递的 tokio IO 资源（连接池等）不会跨 runtime 使用。

### 异步中间件与流式响应

- `AsyncMiddleware`（`#[async_trait]`）：`async fn process(&self, request: Request, next: AsyncNext) -> SpringResult<Response>`。路由注解 `middleware = "a,b"` 按 Bean 实现的 trait（`Middleware` = 同步层，`AsyncMiddleware` = 异步层）自动分派；async handler + 全异步中间件链在事件循环上原生 await，零 `spawn_blocking`。混合链回退到阻塞池执行。
- 流式响应：`Response::stream(status, stream)`（`BodyStream = Pin<Box<dyn Stream<Item = SpringResult<Vec<u8>>> + Send>>`）仅 async 路由支持，适配器直通 `Body::from_stream`（SSE/大文件不缓冲）。客户端断开时生产者随 `send` 失败自然停止。
- 错误映射：实现 `spring_web::ErrorEncoder` 并以 `Option<Arc<dyn ErrorEncoder>>` 注入 server starter，`encode(&SpringError) -> Response` 决定 handler 失败的状态码与载荷；缺省仍为 500 JSON。
- 请求上下文：中间件用 `request.set_extension(T)` 安装请求级数据，handler 用 `request.extension::<T>()` 读取，路由签名不变。

### WebSocket（`#[ws]` + `spring-web-axum` 的 `ws` feature）

WebSocket 与 HTTP **同端口共存**：握手就是 HTTP，复用既有 `webRoutes` Bean 与 axum starter。抽象层（`spring-web`）是传输无关的会话协议，零新增依赖：

```rust,ignore
#[controller]
pub struct ChatController { /* #[inject] 照常 */ }

impl ChatController {
    // 只允许 #[controller]、只允许 async fn、
    // 签名 (&self, Box<dyn WsSession>, Request) -> SpringResult<()>
    #[ws("/ws/chat", middleware = "chatProtocolMiddleware")]
    pub async fn chat(&self, mut session: Box<dyn WsSession>, request: Request) -> SpringResult<()> {
        while let Some(message) = session.recv().await {
            match message? {
                WsMessage::Text(text) => { session.send(WsMessage::Text(text)).await?; }
                WsMessage::Close(_) | _ => break,
            }
        }
        Ok(())
    }
}
```

- 适配器开关：`spring-web-axum = { features = ["ws"] }`（默认关，默认构建零新增依赖）。未启用而路由表含 WS 路由 → 启动期报带 cargo 片段的指引错误，不静默跳过。
- 语义：handler 返回即会话结束；`session.recv()` 返回 `None` = 对端已关闭。`WsMessage` 为 `Text` / `Binary` / `Ping` / `Pong` / `Close(WsClose)`；`WsClose` 同时携带 `code` 与 `reason`（`WsClose::code(1001)` / `WsClose::with_reason(1001, "shutting down")`），适配器双向映射，超长 reason 按 RFC 6455 的 123 字节截断。
- **中间件只作用于握手**：`Request -> Response` 语义成立（短路即拒绝升级），升级后的逐帧拦截不在此协议内。
- 子协议与缓冲：注解直接声明 `#[ws("/ws/chat", subprotocols = "chat.v1", max_write_buffer_size = 262144)]`（或手写路由表用 `RouteDef::ws(..).with_subprotocols(..)`）；握手中间件也可在 `101` 响应上写 `sec-websocket-protocol` 作为第二条通道。`max_write_buffer_size` 必须大于 axum 内部 write buffer（128 KiB），否则适配器在启动期报错（不会等到首个连接才 panic）。
- 关停是两层契约：长连接 handler 自行注入 `Arc<AppContext>` 并 `select!` `ctx.cancelled_async()`；适配器 drain 预算到期强制关连接兜底。`Arc<AppContext>` 可直接 `#[inject]`（内置 `appContext` Bean）。
- codegen 诊断：非 controller（E0430）、路径非法（E0431）、与 GET/另一 WS 路由同路径（E0432）、非 `async fn` 或签名不符（E0433）。WS handler 走 controller 的有效（代理）类型，**参与 AOP**。

### gRPC（`spring-grpc`）

gRPC 走 tonic，作为**独立 `AsyncServer` Bean** 与 HTTP 服务器并行（不经 `spring-web` 的缓冲 Request 模型）。proto 管线留在应用：自带 `proto/*.proto` + `build.rs`，服务实现是普通 Bean：

```toml
# 应用 Cargo.toml
[dependencies]
spring-grpc = { path = "../../crates/spring-grpc" }
tonic.workspace = true; prost.workspace = true   # 版本与 tonic 配对
[build-dependencies]
tonic-prost-build.workspace = true
```

```rust,ignore
#[configuration]
pub(crate) struct GrpcConfig {
    #[value("spring.grpc.server.addr", default = ":50051")]
    pub(crate) addr: String,
}

impl GrpcConfig {
    #[bean(server)]
    pub(crate) fn grpc_server(&self, greeter: Arc<GreeterImpl>) -> SpringResult<Arc<dyn AsyncServer>> {
        Ok(Arc::new(
            GrpcServer::builder(&self.addr)?
                .add_service(pb::greeter_server::GreeterServer::from_arc(greeter))
                .drain_timeout(Duration::from_millis(500))
                .build()?,
        ))
    }
}
```

- 生命周期与 HTTP starter 相同：构造期同步 bind（端口冲突快速失败）→ Ready 屏障后才放流量 → 关停 cancel → drain 预算到期放弃 serve future。
- 配置键：`spring.grpc.server.{addr, enabled, drain-timeout-ms}` 与传输调参 `timeout-ms`（每请求超时）、`keepalive-interval-ms` / `keepalive-timeout-ms`、`max-concurrent-streams`，见 `GrpcServerProperties`；`enabled=false` 用 `#[conditional]` 裁 Bean。
- 可选接口面（分别需 `spring-grpc` 的 `health` / `reflection` feature，默认关）：
  - `health = true`：挂 `grpc.health.v1.Health`，Ready 屏障打开时对整体与每个注册服务报 SERVING，drain 开始时改 NOT_SERVING。
  - `reflection = true`：挂服务器反射（grpcurl 可免 proto 探查）；`GrpcOptions::reflection_descriptors` 接收 `build.rs` 里 `.file_descriptor_set_path(...)` 产出的编码 `FileDescriptorSet`，用以描述应用自身的 proto。
  - 请求了某个接口面却未开对应 feature，`build()` 报带 cargo 片段的指引错误，而非静默丢弃。
- 边界：tonic 服务 trait 是生成物（非本地 trait），**不参与 AOP**；流式 RPC 由 tonic 在自身传输内完成，框架只负责启停。依赖隔离：不接入的应用零 tonic 依赖（`cargo tree` 核对），health/reflection 亦只在启用 feature 时进树。

### 用 `#[tokio::test]` 验证异步 Bean

`TestContext::builder()` 支持注册 async runner/server（内部走与启动期相同的适配器），无需手工构造 `BeanDefinition`：

```rust,ignore
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warmup_runs() -> SpringResult<()> {
    struct Warmup { done: Arc<AtomicBool> }

    #[async_trait]
    impl AsyncRunner for Warmup {
        async fn run(&self, _ctx: &AppContext) -> SpringResult<()> {
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.done.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    let done = Arc::new(AtomicBool::new(false));
    let ctx = TestContext::builder()
        .config_toml("")?
        .async_runner("warmup", Arc::new(Warmup { done: done.clone() }))
        .build()?;
    ctx.refresh()?;
    ctx.run_runners()?;
    assert!(done.load(Ordering::SeqCst));
    ctx.close();
    Ok(())
}
```

`run_runners()` 需要 multi-thread flavor（适配器以 `block_on` 桥接，会 park 当前 worker）；`#[tokio::main]` 默认满足。`async_server`/`server`/`runner` 同样可用于注册定义后交给 `SpringApplication` 启动。

### 语义边界

- **单一 runtime 原则**：`async_rt::block_on` 在 async 上下文内（如 `#[tokio::main]` 里调用 `start()`）通过 `block_in_place` park 当前 worker，要求 multi-thread flavor（`#[tokio::main]` 默认即是）；current_thread flavor 应用请把 `start()` 放进 `spawn_blocking` 或使用 `run()`。
- **同步中间件 + async handler** 的路由：sync 中间件的 `next` 需要同步拿到响应，整条路由回退到阻塞池执行并桥接 async 层（语义正确，多一次线程切换）。async handler + 纯 async 中间件链（或无 middleware）在事件循环上原生 await。
- **AOP 仍为同步**：通知方法不支持 `async`（`E0030`），含 async 方法的 trait 无法被代理（`W0004`），代理 Bean 也不参与生命周期 trait。

---

## 延迟注入（Lazy<T>）

构造循环无法用普通注入表达（生成期 `E0230`）。把环上每一条边改成 `spring::Lazy<T>`（`T` 是被指类型，如 `dyn Repo` 或 `Peer`）即可合法成环：生成的工厂先给容器登记一个"填充步骤"，等 refresh 创建完全部 Bean 后统一解析并填槽。

```rust,ignore
pub trait RoundTable: Send + Sync { fn name_of(&self) -> &'static str; }

#[service]
pub struct LazyKnight {
    #[inject(bean = "lazySquire")]
    pub(crate) peer: spring::Lazy<dyn RoundTable>,   // 注意：直接写被指类型，不是 Arc<...>
}

impl RoundTable for LazyKnight {
    fn name_of(&self) -> &'static str { "knight" }
}

#[service]
pub struct LazySquire {
    #[inject(bean = "lazyKnight")]
    pub(crate) peer: spring::Lazy<dyn RoundTable>,
}
```

- `peer.get() -> Option<&Arc<dyn RoundTable>>`：装配完成后恒为 `Some`；`#[post_construct]` 阶段仍为 `None`（填充在所有 Bean 创建完之后）。
- Runner/Server/请求处理阶段访问槽位一定已填充；`expect_get(owner)` 在未填充时报 `BeanState` 错。
- lazy 边不进入创建顺序图（`dependencies`），Dashboard 装配报告仍记录目标 Bean。
- 仅单例 Bean 支持（prototype 报 `E0215`）；不支持 `Option`/集合的 lazy 组合。
- 填充用 `OnceLock`，同步完成、永不阻塞，async 代码可跨 `.await` 读取。

## 可选日志（tracing）

依赖 `spring = { features = ["tracing"] }`（透传 `spring-core/tracing`），未启用时零额外依赖、行为不变：

```rust,ignore
let mut app = SpringApplication::builder()
    .logging_from_env()          // 在 banner/配置/容器之前安装 subscriber
    ...
```

- `RUST_LOG=info`（默认 `info`）驱动过滤；应用自装的 subscriber 优先，`try_init` 不会覆盖。
- EventBus 的每个事件（注册、创建、runner、server、关停）同时镜像到 `tracing`，字段带 `kind` / `bean` / `duration_ms`；`*_failed` 记 warn/error，`shutdown_timeout` 记 warn。

## Web 控制台

![依赖图](docs/dashboard-graph.png)

六个视图：

- **Overview**：启动状态、Bean/实例计数、解析次数、最近生命周期事件
- **Bean**：单个 Bean 的定义、生效类型、状态、创建耗时、来源、依赖/被依赖、配置键、通知、时间线；支持实例化与刷新
- **Dependency graph**：依赖分层图，点击节点跳转到 Bean 详情
- **Events**：定义、创建、失败、刷新、配置、Dashboard 等事件流，可筛选
- **Configuration**：合并后的配置树与搜索，敏感字段脱敏
- **Aspects**：切面方法、pointcut、顺序、活跃状态

![Bean 详情](docs/dashboard-bean.png)

### Dashboard API

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/overview` | 汇总状态 |
| GET | `/api/beans` | 所有 Bean 定义与运行状态 |
| GET | `/api/beans/{name}` | 单个 Bean |
| POST | `/api/beans/{name}/instantiate` | 实例化 lazy/prototype Bean |
| POST | `/api/beans/{name}/refresh` | 丢弃并重建 singleton |
| GET | `/api/events?since=&limit=&bean=` | 生命周期事件 |
| GET | `/api/config` | 脱敏后的配置树 |
| GET | `/api/aspects` | 切面通知列表 |
| GET | `/api/graph` | 依赖图节点与边 |
| POST | `/api/shutdown` | 请求优雅停机 |

所有 POST 动作必须携带 `X-Spring-Dashboard: 1` 请求头。控制台默认只绑定 `127.0.0.1`，没有登录体系；不要把 Dashboard 直接暴露到公网。CSP 禁止外部脚本资源。

手动停机：

```bash
curl -X POST -H 'X-Spring-Dashboard: 1' http://127.0.0.1:8090/api/shutdown
```

---

## 与 Java Spring 的对应关系

| Java Spring | 本项目 |
| --- | --- |
| `@Component` / `@Service` / `@Repository` | `#[component]` / `#[service]` / `#[repository]` |
| `@Configuration` | `#[configuration]` |
| `@Bean` 方法 | `#[bean]` 实例方法（返回 `Arc<T>` 或 `SpringResult<Arc<T>>`） |
| `@Conditional` / `@Profile` | `#[conditional(...)]` |
| `@Autowired` 字段 | `#[inject]` |
| `@Autowired` 构造器 | `#[autowired]` |
| `@Qualifier("x")` | `#[inject(bean = "x")]` |
| `List<T>` / `Map<String,T>` 注入 | `Vec<Arc<T>>` / `HashMap<String, Arc<T>>` + `#[inject(beans = "...")]` |
| `TagArg("${key:=default}")` 构造器配置 | `#[autowired(value(param = "key", default = ...))]` |
| `@Value("${x:default}")` | `#[value("x", default = ...)]` |
| `@ConfigurationProperties` | `#[config_properties(prefix = "x")]` + `serde::Deserialize` |
| `@Scope("prototype")` | `#[scope("prototype")]` |
| `@Lazy` / `@Primary` | `#[lazy]` / `#[primary]` |
| `@PostConstruct` | `#[post_construct]` |
| `@PreDestroy` | `#[pre_destroy]` |
| `ContextProvider` | 内置 `appContext` Bean，注入 `Arc<AppContext>` |
| `Runner` | `impl spring::Runner`，按定义顺序执行，失败终止启动 |
| `Server` + Ready 信号 | `impl spring::Server`，并行启动并等待 `ReadySignal` |
| `@Aspect` + `@Around` / `@Before` | `#[aspect]` + `#[around]` / `#[before]` |
| `ApplicationContext.getBean()` | `Container::get` / `require` / 生成的类型化访问器 |
| Spring Boot Actuator | 内置 Dashboard |
| Spring CLI / devtools | `cargo spring` |
| `@ComponentScan` / 依赖扫描 | `cargo metadata` 自动发现库导出的 Bean 元数据 |

---

## 设计约束与限制

Rust 与 JVM 的运行时模型不同，以下限制是刻意保留的编译期边界：

1. **AOP 基于 trait**
   - 应用侧的 AOP 只为应用本地 trait 生成代理；库 Bean 的代理由库自己生成，应用只消费库导出的 trait 代理。
   - 跨 crate（库导出 Bean）的通知织入已实现（应用侧包装代理 + 库 typed factory 的静态双层链，见 `docs/improvement-plan.md` §4 P7-5）。定位是**能力补齐、尽量少用**——优先库自带 aspect 或本地 AOP，只有"无法改造库、又需要在应用侧统一追加日志/计量"时才考虑跨库 AOP；每用一个都应在代码注释中写明理由。
   - 被通知的方法必须返回 `spring::SpringResult<T>`；非 `Result` 方法无法传播通知错误。
   - 通知参数以 `Debug` 文本记录到 `JoinPoint`；参数类型需要实现 `Debug`。
   - 不支持 `async fn`、泛型方法、`&mut self`、返回借用值的方法。
   - 代理 Bean 必须以 `Arc<dyn Trait>` 注入，不能按具体实现类型注入。
2. **线程安全**
   - 所有 Bean 最终要放入 `Arc<dyn Any + Send + Sync>`，因此字段和 trait 通常需要 `Send + Sync`。跨线程引用共享的单例会由容器并发保护。
3. **可见性**
   - 字段注入要求字段 `pub`/`pub(crate)`；构造器注入更灵活。
4. **静态代码生成**
   - 修改注解后必须重新生成；没有运行时动态发现。
   - 目前只支持单 crate root（存在 `src/main.rs` 时优先，否则 `src/lib.rs`），`src/bin`、`tests`、`examples` 不会扫描。
5. **未覆盖的 Spring 能力**
   - BeanPostProcessor、循环依赖代理、async AOP 通知均不在当前范围；异步能力见「异步支持（tokio）」一节。
   - 条件在容器构建期按定义顺序求值：条件里的 `bean` / `missing_bean` 只能看到排在前面的 Bean。被裁掉的 Bean 若被注入，启动期报 `ConditionNotMet`。
   - 条件只提供存在性/等值/组合判断，没有 Go-Spring 的 `expr:` 表达式引擎与 `OnOnce` 缓存。
   - `#[bean]` 产出的 Bean 只按具体类型或 Bean 名注入，不参与 AOP 代理，也不能声明为 trait 对象。
   - 配置类自身不能被 AOP 代理（生成期 `E0414`）；`#[bean]` 返回的第三方类型建议写全路径，否则生成期给 `W0201` 提示。
   - 代理方法签名中的类型名由导入表限定（framework > 本地类型 > `use` 导入，首个导入生效）；同一名字从两条不同路径导入时生成期报 `W0202`，显式写全路径可覆盖。
   - `Runner` / `Server` Bean 必须是单例且不能被 AOP 代理（生成期分别报 `E0402` / `E0403`）。
   - 路由注解只能出现在 `#[controller]` 的固有 impl 方法上（生成期 `E0430`）；路由只在本 crate 扫描，库 crate 导出的 controller 路由暂不合并。
   - 应用同时定义自己的 `RouteTable` Bean 且存在路由注解时，两个 `RouteTable` 候选会按 `E0228` 处理。

这些限制在 `cargo spring check` / `generate` 阶段会尽量以带文件行号的诊断报出。

---

## 项目结构

```text
crates/
  spring-core/     运行时：容器、生命周期（Runner/Server/AppContext）、配置、AOP、事件、Dashboard HTTP 服务
  spring-macros/   仅元数据注解：pass-through 属性宏 + SpringBean derive helper
  spring-codegen/  扫描器、依赖解析、AOP 织入规划、Rust 代码生成
  spring-web/      与底层无关的 MVC 抽象：Request/Response/Handler/Middleware/RouteTable，WebSocket 中立会话协议
  spring-web-axum/ Axum 适配 starter：把 RouteTable 变成 Server 生命周期内的 HTTP 服务（`ws` feature 启用 WebSocket 升级）
  spring-grpc/     gRPC starter：tonic 服务跑在 Spring Server 生命周期内（`GrpcServer`）
  cargo-spring/    CLI：init / generate / check / dev
  spring/          facade：一个依赖同时获得运行时、注解与 prelude
examples/
  greeting-lib/    导出 Repository Bean 与 beans.json 元数据的库
  hello-spring/    应用示例（跨 crate 注入 + 构造器注入 + 配置 + AOP + Dashboard）
  web-demo/        Web MVC 示例（controller 路由注解 + axum starter + `/ws/chat` WebSocket）
  grpc-demo/       gRPC 示例（proto-first + `#[bean(server)]` + `#[tokio::main]` 统一 runtime）
docs/              Dashboard 截图与改进计划
```

运行时核心：

- `Container` 使用 `Mutex` + `Condvar` 实现单例懒加载、并发等待、失败缓存和循环路径检测。
- 每个 Bean 定义保存生成的工厂，类型擦除后通过 `Arc<dyn Any + Send + Sync>` 发布。
- 事件总线是固定容量环形缓冲，Dashboard 增量拉取。
- 代理由代码生成器按 trait 方法逐个生成，通知链在运行时按 `order` 排序并过滤 pointcut。

---

## 测试与验证

```bash
cargo test --workspace
cargo check -p hello-spring
cargo spring check --manifest-path examples/hello-spring/Cargo.toml
```

当前测试覆盖：

- 配置读取、profile 覆盖、环境变量、serde 绑定、脱敏
- 单例并发创建、prototype、lazy、失败缓存、`primary`、循环依赖
- 生命周期：销毁逆序、销毁失败不阻塞、关闭幂等、Runner 顺序与失败回收、Server 并行启动与 Ready 屏障、根上下文取消与注入、`run()` 阻塞语义
- 注入：集合排序（显式顺序、`*` 通配、`name?`、缺省按名排序）、Map 收集、集合限定符与未知条目的诊断、构造器参数配置绑定
- 工厂方法：`#[bean]` 生成定义与访问器、父 Beans 依赖、`SpringResult` 返回值、命名冲突、非配置类/非 `Arc` 返回值/无 `&self`/被代理父类的诊断
- 条件装配：配置项存在/等值、profile、Bean 存在性、`any`/`all`/`not`、多注解 AND、按定义顺序求值、跳过 Bean 的注入报错、跳过列表与事件、注解语法错误诊断
- 配置分层：`-D` 参数、properties/JSON 格式、配置目录与多 profile 顺序、`spring.config.import`、属性层低于文件
- 装配报告：Bean 清单与注入决策（唯一候选 / `primary` 的选择原因）
- 配置：`property()` 最低优先级、环境变量覆盖、`definitions_override()` 按名替换、`TestContext` 构建
- AOP pointcut、通知链顺序、`ProceedingJoinPoint::proceed` 单次约束
- Dashboard HTTP API：Bean 状态、实例化、刷新、404、配置脱敏、CSRF 头、SPA 页面
- 代码生成：IoC/AOP/配置装配、缺失依赖、循环、非 `SpringResult` 通知、私有字段、嵌套模块、生成文件排除、未匹配 pointcut
- 跨 crate：库元数据导出、应用导入、跨 crate 注入生成、库定义合并、Bean 名冲突、非公开 Bean 不可注入

---

## 后续方向

- 日志接入（可选 `tracing` feature）与 YAML 配置格式
- Dashboard 多实例聚合、调用耗时指标、鉴权
- 更完整的 AspectJ pointcut / advice 参数绑定
- 增量生成、文件监听、构建脚本集成
- 异步 Bean 与响应式方法支持
- 路由元数据进 `beans.json`：跨 crate 库 controller 的路由合并
- 更多 HTTP 引擎适配（如基于 `tiny_http` 的参考实现）

---

## License

MIT OR Apache-2.0