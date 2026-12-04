# Rust Spring

一个用 Rust 实现的 Spring 风格应用框架：**IoC 容器、AOP、配置注入管理、CLI 代码生成，以及实时 Bean 控制台**。

注解只承载元数据，不参与运行时反射。`cargo spring generate` 扫描源码、校验依赖图并生成显式的 Rust 装配代码；运行时只执行生成的工厂函数，所以启动路径可读、可调试，也能在编译期发现大部分装配错误。

![Dashboard 总览](docs/dashboard-overview.png)

> 示例项目运行在 `http://127.0.0.1:8090`，左侧是 Bean 定义列表，右侧是创建状态、生命周期事件、依赖图、配置和切面视图。

---

## 特性

- **IoC**
  - `singleton` / `prototype` 作用域，`lazy`、`primary` 语义
  - 字段注入、构造器注入、按类型/按 Bean 名限定注入
  - `Option<Arc<T>>` 可选依赖
  - 线程安全的单例创建、并发等待、循环依赖静态与运行时检测
  - `#[post_construct]` 生命周期回调
- **AOP**
  - `before` / `after_returning` / `after_throwing` / `after` / `around`
  - 通知排序、Spring 风格 pointcut（`execution(* GreetingService.*(..))` 也可用）
  - 基于 trait 的静态代理，生成代码中可以直接看到代理类型和通知链
- **配置**
  - TOML 文件、profile 覆盖、环境变量覆盖
  - `#[value("key", default = ...)]` 字段注入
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

---

## 快速开始

要求 Rust 1.85+。

### 运行仓库内示例

```bash
cargo install --path crates/cargo-spring

cd examples/hello-spring
cargo spring generate       # 生成 src/generated/mod.rs
cargo run                   # 启动应用和 Dashboard
```

打开 <http://127.0.0.1:8090>。

也可以直接：

```bash
cd examples/hello-spring
cargo spring dev            # generate + cargo run
```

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

`examples/hello-spring` 同时演示了字段注入、构造器注入、配置注入、原型作用域、生命周期和 AOP：

```rust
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

pub trait GreetingService: Send + Sync {
    fn greet(&self, greeting: &str) -> SpringResult<String>;
}

#[service(name = "greetingService")]
pub struct GreetingServiceImpl {
    #[inject]
    pub(crate) repository: Arc<dyn GreetingRepository>,
    #[value("greeting.prefix", default = "Hello")]
    pub(crate) prefix: String,
}

impl GreetingService for GreetingServiceImpl {
    fn greet(&self, greeting: &str) -> SpringResult<String> {
        Ok(format!("{greeting}, {}", self.repository.find_name()))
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

`generated::definitions()` 返回显式的 `Vec<BeanDefinition>`，`generated::get_<bean>()` 是类型化访问器。生成文件位于 `src/generated/mod.rs`，由 CLI 维护，不应手改。

---

## 注解语义

### 类型级

| 注解 | 作用 |
| --- | --- |
| `#[component]` / `#[service]` / `#[repository]` / `#[controller]` | 声明组件 Bean；目前只是角色元数据，`controller` 不附带 MVC 路由 |
| `#[configuration]` | 配置类/普通组件；常与 `#[config_properties]` 连用 |
| `#[config_properties(prefix = "app")]` | 用 serde 将 `app` 子树绑定到整个结构体；可单独作为 Bean 声明 |
| `#[aspect]` | 声明切面 Bean，扫描类中的通知方法 |
| `#[scope("prototype")]` 或 `#[service(scope = "prototype")]` | 作用域，默认 singleton |
| `#[lazy]` | 延迟初始化 singleton |
| `#[primary]` | 同类型多个候选时的首选 Bean |
| `#[order(5)]` | 切面/通知顺序；数字小的在外层执行 |

`#[service(name = "greetingService", scope = "prototype", lazy, primary)]` 也支持在同一行声明。

### 字段 / 构造器 / 生命周期

| 注解 | 说明 |
| --- | --- |
| `#[inject]` | 按字段类型注入；类型为 trait object 时按“实现了该 trait 的 Bean”解析 |
| `#[inject(bean = "foo")]` | 显式指定候选 Bean |
| `#[value("key")]` | 注入配置；缺失时报错 |
| `#[value("key", default = 8080)]` | 缺失时使用默认值，支持字符串/数字/布尔及普通 Rust 表达式 |
| `#[autowired]` | 标注构造器；参数按类型注入。构造器参数目前只支持 Bean 依赖，不支持配置值 |
| `#[post_construct]` | 构造完成、发布到容器前调用；支持 `()` 或返回可 `Display` 错误的 `Result` |

字段注入要求字段至少有 `pub(crate)` 可见性，因为生成代码位于同 crate 的 `src/generated` 模块中。构造器注入没有这个限制。

### AOP

| 注解 | 方法签名 |
| --- | --- |
| `#[before("Pointcut")]` | `fn(&self, &JoinPoint)` |
| `#[after_returning("Pointcut")]` | `fn(&self, &JoinPoint)`，仅在目标成功时调用 |
| `#[after_throwing("Pointcut")]` | `fn(&self, &JoinPoint, &SpringError)` |
| `#[after("Pointcut")]` | `fn(&self, &JoinPoint)`，无论成功失败都调用 |
| `#[around("Pointcut")]` | `fn(&self, &ProceedingJoinPoint<'_>) -> SpringResult<Box<dyn Any + Send + Sync>>` |

通知方法必须是 `pub` 或 `pub(crate)`，接收 `&self`，同步且无泛型。`#[around]` 中 `pjp.proceed()` 只能调用一次。

pointcut 支持：

```text
*                                  # 所有方法
GreetingService.greet              # 接口 + 方法
greetingService.*                  # Bean 名 + 任意方法
GreetingServiceImpl.greet          # 实现类型 + 方法
execution(* GreetingService.*(..)) # Spring/AspectJ 风格
```

多个 pointcut 可以用 `||` 连接。AOP 只对实现了**本地 trait** 的 Bean 生效；被通知的方法必须返回 `spring::SpringResult<T>`，以便通知错误可以向上传播。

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
   └──────────────────────────────► 生成 src/generated/mod.rs
                                       （工厂函数、代理、通知适配器、访问器）
```

CLI 会检查：

- 重复 Bean 名、私有注入字段、未知依赖、歧义候选、自注入
- 循环依赖（生成期直接报错）
- AOP 方法是否返回 `SpringResult<T>`、trait 是否可代理、通知签名是否匹配
- 未匹配任何本地 trait 方法的 pointcut（警告）
- 用到的配置项会记录到 Bean 元数据，Dashboard 可直接查看

生成文件包含：

```rust
fn __spring_factory_1(ctx: &Container) -> SpringResult<Arc<dyn Any + Send + Sync>> { ... }
fn __spring_definition_1() -> BeanDefinition { ... }
pub struct GreetingServiceImplProxy { target: ..., chain: AdviceChain }
pub fn definitions() -> Vec<BeanDefinition> { ... }
pub fn get_greeting_service(ctx: &Container) -> SpringResult<Arc<GreetingServiceImplProxy>> { ... }
```

CLI 只会在校验通过时覆盖生成文件；写入后会调用 `rustfmt`（若可用）。

> 注解改动后需要重新执行 `cargo spring generate`；使用 `cargo spring dev` 会自动先执行生成。

---

## CLI

```bash
cargo spring init <name> [--framework-path <path>]
cargo spring generate [--manifest-path <Cargo.toml>] [--src <dir>] [--output <file>]
cargo spring check    [--manifest-path <Cargo.toml>] [--src <dir>]
cargo spring dev      [--manifest-path <Cargo.toml>] [--src <dir>] [-- <cargo run args>]
```

- `generate` 默认扫描 `src`，输出 `src/generated/mod.rs`。
- `check` 不写文件，适合 CI。
- `generate` / `check` 在存在 error 诊断时返回非零退出码。
- 生成文件默认位于被扫描目录内，但会被排除在后续扫描之外，不会重复生成。

不使用 cargo 子命令时也可以直接运行编译出的二进制：

```bash
./target/debug/cargo-spring generate --manifest-path examples/hello-spring/Cargo.toml
```

---

## 配置

默认读取 `application.toml`，支持 profile 与环境变量：

```toml
[spring.application]
name = "hello-spring"

[spring.dashboard]
enabled = true
port = 8090
host = "127.0.0.1"

[greeting]
prefix = "Hello"
name = "Rustacean"
```

加载顺序（后者覆盖前者）：

1. `application.toml`
2. `application-{profile}.toml`（`SpringApplication::profile("dev")`）
3. `SPRING_*` 环境变量

环境变量映射规则：`SPRING_` 前缀 + 大写、`__` 表示层级分隔。例如：

```bash
SPRING_GREETING__PREFIX=Hi cargo run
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
| `@Bean` 方法 | 暂不支持；用带构造器的组件包装第三方类型 |
| `@Autowired` 字段 | `#[inject]` |
| `@Autowired` 构造器 | `#[autowired]` |
| `@Qualifier("x")` | `#[inject(bean = "x")]` |
| `@Value("${x:default}")` | `#[value("x", default = ...)]` |
| `@ConfigurationProperties` | `#[config_properties(prefix = "x")]` + `serde::Deserialize` |
| `@Scope("prototype")` | `#[scope("prototype")]` |
| `@Lazy` / `@Primary` | `#[lazy]` / `#[primary]` |
| `@PostConstruct` | `#[post_construct]` |
| `@PreDestroy` | 暂不支持（扫描时会提示；可用 `Drop`） |
| `@Aspect` + `@Around` / `@Before` | `#[aspect]` + `#[around]` / `#[before]` |
| `ApplicationContext.getBean()` | `Container::get` / `require` / 生成的类型化访问器 |
| Spring Boot Actuator | 内置 Dashboard |
| Spring CLI / devtools | `cargo spring` |

---

## 设计约束与限制

Rust 与 JVM 的运行时模型不同，以下限制是刻意保留的编译期边界：

1. **AOP 基于 trait**
   - 只有实现了本地 trait 的 Bean 才会生成代理。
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
   - `@Bean` 工厂方法、`@PreDestroy`、BeanPostProcessor、条件装配、循环依赖代理、异步方法、Web MVC 均不在当前范围。
   - `#[controller]` 目前只是角色标记，不生成路由。

这些限制在 `cargo spring check` / `generate` 阶段会尽量以带文件行号的诊断报出。

---

## 项目结构

```text
crates/
  spring-core/     运行时：容器、配置、AOP 运行时、事件、Dashboard HTTP 服务
  spring-macros/   仅元数据注解：pass-through 属性宏 + SpringBean derive helper
  spring-codegen/  扫描器、依赖解析、AOP 织入规划、Rust 代码生成
  cargo-spring/    CLI：init / generate / check / dev
  spring/          facade：一个依赖同时获得运行时、注解与 prelude
examples/
  hello-spring/    完整示例（IoC + 构造器注入 + 配置 + AOP + Dashboard）
docs/              Dashboard 截图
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
- AOP pointcut、通知链顺序、`ProceedingJoinPoint::proceed` 单次约束
- Dashboard HTTP API：Bean 状态、实例化、刷新、404、配置脱敏、CSRF 头、SPA 页面
- 代码生成：IoC/AOP/配置装配、缺失依赖、循环、非 `SpringResult` 通知、私有字段、嵌套模块、生成文件排除、未匹配 pointcut

---

## 后续方向

- `#[bean]` 工厂方法（第三方类型）与 `#[pre_destroy]`
- 配置值构造器参数、条件装配与 profile 条件
- 更完整的 AspectJ pointcut / advice 参数绑定
- 增量生成、文件监听、构建脚本集成
- Dashboard 多实例聚合、调用耗时指标、鉴权
- 异步 Bean 与响应式方法支持

---

## License

MIT OR Apache-2.0