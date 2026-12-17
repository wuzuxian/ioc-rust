# Rust Spring 改进计划

> 对比基线：
> - 参考文档：[`docs/spring-go/docs/2.guides/02-ioc-container.md`](spring-go/docs/2.guides/02-ioc-container.md)、[`docs/spring-go/docs/2.guides/03-app-start-stop.md`](spring-go/docs/2.guides/03-app-start-stop.md)
> - 当前实现：commit `1ef7945`（`spring-core` / `spring-codegen` / `spring-macros` / `cargo-spring`）
> - 编写日期：2026-12-16

本文档给出 Go-Spring 的 IoC 容器与应用启停语义，与本项目当前 Rust 实现的逐项对比，以及按优先级排列的改进计划。每一项都包含问题描述、设计草案、涉及文件、验收标准与规模估算。

## 实施进度

| 里程碑 | 状态 | 说明 |
|---|---|---|
| **M1**（P0-1 ~ P0-5） | ✅ 已完成 | 销毁生命周期与逆序销毁、可注入 `AppContext`、`Server` + Ready 屏障、`Runner`、启停主流程重排 |
| **M2**（P1-1、P1-3、P1-5） | ✅ 已完成 | 集合注入、构造器参数配置注入、程序化配置与测试覆盖 |
| **M3**（P1-4） | ✅ 已完成 | `#[bean]` 工厂方法 |
| **M4**（P2-1） | ✅ 已完成 | 条件装配 |
| **M5**（P2-3、P2-4、P3-1） | ✅ 已完成 | 配置体系、Banner、装配决策报告（日志于 M7、YAML 与 profiles.active 于 M8 收编） |
| **M6**（异步 tokio 适配） | ✅ 已完成 | 共享 async runtime、async Bean 工厂/钩子、`AsyncRunner`/`AsyncServer`、异步 Web handler、`AppContext` 异步等待 |
| **M7**（P4-1 ~ P4-7，收编 P1-2 / P2-4） | ✅ 已完成 | AsyncMiddleware、lifecycle trait object 导出、drain 超时预算、`ErrorEncoder`、流式响应、请求上下文、async 测试工具、`Lazy<T>`、tracing 日志（见 §4 P4 与下方 M7 落地结果） |
| **M8**（P5-1 ~ P5-3，关闭 P3-2） | ✅ 已完成 | 结构化事件字段 + `/api/wiring`、YAML 配置（feature 门控）、`spring.profiles.active` 自动驱动（见下方 M8 落地结果）。P2 / P3 章节全部关闭 |
| **M9**（P6 异步 AOP） | ✅ 已完成 | 异步通知链（`AsyncAdviceChain` / `AsyncProceedingJoinPoint`）、`#[async_trait]` trait 代理、异步性配对静态校验（`E0034`）、签名 `use` 导入限定（见下方 M9 落地结果） |
| **M10**（P7 工程与生态收尾） | ✅ 已完成 | 分支地图收敛（master 唯一主干）、Dashboard wiring 视图、`AdviceInfo.is_async`、代理编译级集成测试（修复非 `Copy` 参数代理编译缺陷）、跨 crate AOP 设计文档（§4 P7-5，已评审通过方案 A）、`serde_yaml_ng` 迁移、`W0202` use 冲突警告；CI 按计划暂缓（见下方 M10 落地结果） |
| **M11**（P7-5 跨 crate AOP，三个切片全做） | ✅ 已完成 | schema 2 元数据、应用侧包装代理（静态双层链）、typed factory / destroy 直通导出、条件透传、E0312 / E0313 边界诊断、跨 crate 编译级 fixture、hello-spring + greeting-lib 端到端示例（见下方 M11 落地结果） |
| **M12**（P8 生态延伸） | ✅ 已完成 | gRPC starter（`crates/spring-grpc`，tonic 0.14，独立 `AsyncServer` Bean）与 WebSocket（`spring-web` 中立会话抽象 + `#[ws]` codegen + `spring-web-axum` `ws` feature 适配）；示例 `examples/grpc-demo` 与 web-demo `/ws/chat`（见下方 M12 落地结果） |

M12 的落地结果（供后续对照）：

- **P8-1 gRPC starter**（新 crate `crates/spring-grpc`，tonic 0.14 / prost 0.14）：`GrpcServer::builder(addr).add_service(..).drain_timeout(..).build()` 实现 `AsyncServer`；同步 `TcpListener::bind` 在构造期完成（端口冲突快速失败），`run` 走 `ready.trigger_and_wait_async()` 屏障后在 tonic 自己的传输上 `serve_with_incoming_shutdown`，关停 = `ctx.cancelled_async()` 或 `stop()` 触发 drain，预算到期 drop serve future（照搬 axum 适配器 select 模式）。`GrpcServerProperties::bind` 读 `spring.grpc.server.{addr,enabled,drain-timeout-ms}`。**依赖隔离**：tonic 仅进 `spring-grpc`，`cargo tree` 核对 web-demo / hello-spring 默认树零 tonic；`spring-web` 抽象层零新增依赖。crate 内自带 `proto/greeter.proto` + `build.rs`（tonic-prost-build），应用侧 proto 管线不进框架（方案 A，cargo-spring 零改动）。
- **P8-2 WebSocket**：`spring-web` 新增中立会话协议（`WsMessage` / `WsSession` / `WsHandler` / `ws_handler_fn`，零新增依赖）与 `RouteKind::{Http,Ws}`、`RouteDef::ws`、`WsOptions`（子协议、`max_write_buffer_size`）及握手入口 `execute_handshake[_async]`（101 sentinel 复用既有中间件链，`Execution` 分派语义不变）。**codegen**：`#[ws]` 注解（pass-through）+ 签名校验（必须 `async fn`、`&self` + `Box<dyn WsSession>` + `Request`、返回 `SpringResult<()>`，复用 E0430/E0431/E0433 族文案）、E0432 查重按线上 verb（WS→GET，同路径 WS 与 GET 直接报重）、`webRoutes` 注册 `RouteDef::ws` + `ws_handler_fn`（controller 走 effective/代理类型，**WS handler 参与 AOP**）、`## Routes` 报告新增 `WS` 行。**适配**：`spring-web-axum` 增加默认关闭的 `ws` feature（`cargo tree` 核对默认树零 tungstenite）；启用后升级握手 + `AxumWsSession` 映射、握手中间件短路拒绝（非 101 → 不升级）、子协议协商（路由声明 + 中间件响应头两条通道）；未启用而表含 WS 路由 → 启动期指引错误（含 cargo 片段），不静默跳过；同路径 WS+GET / 双 WS 路由在 router 构建期拒绝。
- **顺带补齐的缺口**：内置 `appContext` Bean 此前 README 声称可注入但 codegen 不识别（E0222）——resolver 增加内置回退，`Arc<AppContext>` 注入生成 `ctx.require::<::spring::AppContext>("appContext")?` 并记录 wiring 决策（`builtin context bean`）；WS 关停语义（handler 观察 `AppContext` 取消）依赖这条链路。`spring` prelude 导出 `ws` 注解。工作区 `axum` 改为 `default-features = false`（`spring-grpc` 需命名 tonic 的 `IntoResponse` bound），`spring-web-axum` 显式列出既有默认 feature 集，构建行为不变。
- **握手到会话的上下文桥（自我审查修复）**：设计承诺 WS handler 的 `Request` 快照「extensions 可用」，但初版实现把快照克隆给握手链、handler 用链前副本，中间件安装的 extension（认证身份等）全部丢失——web-demo 的 `/ws/chat` 恰好没用认证中间件，测试未暴露。现 `execute_handshake[_async]` 返回 `(Response, Option<Request>)`：101 sentinel 捕获到达链尾的请求（每握手一个 slot，不跨连接共享），适配器用这份请求驱动 handler，短路路径返回 `None`。web-demo 的 `ChatProtocolMiddleware` 据此从 `?as=` 安装 `ChatPeer`，handler 读昵称并用于广播前缀，真实冒烟验证 `alice`/`bob` 昵称与房间人数。
- **P8-1 切片 3：配置面**（`GrpcOptions` + `spring.grpc.server.*`）：`timeout-ms`（每请求超时 → tonic `Server::timeout`，超时即 `DEADLINE_EXCEEDED`）、`keepalive-interval-ms` / `keepalive-timeout-ms`（HTTP/2 keepalive）、`max-concurrent-streams`；`health`（`grpc.health.v1.Health`，crate `health` feature）与 `reflection`（服务器反射，`reflection` feature），两者默认关；未开 feature 而请求时 `build` 报带 cargo 片段的指引错误（空服务的检查仍优先）。health 在 Ready 屏障打开时对整体与每个注册服务报 SERVING，drain 开始时改 NOT_SERVING；reflection 用 `with_service_name` 列出已注册服务，并可由 `GrpcOptions::reflection_descriptors`（应用 `build.rs` 用 `.file_descriptor_set_path(...)` 产出的编码 `FileDescriptorSet`）描述应用自身 proto。builder 改为延迟注册（`DeferredService` trait object）：传输调参只存在于 tonic `Server`，而 `add_service` 会转成 `Router`，因此注册全部推迟到 `build`，在配置好的 `Server` 上按序装配。`GrpcServerProperties` 扩展完整键集并提供 `options()`。
- **测试**：`spring-grpc`（4 单元 + 6 集成：unary、server-streaming、Ready 屏障、drain 预算切断挂起流、bind 冲突快速失败、空服务拒绝、`builder().runtime(handle)` 统一 runtime 适配器场景；`--features health,reflection` 下另有 4 项 surface 测试：health SERVING、reflection 发现 greeter、请求超时切断慢调用、正向构建；默认构建 3 项门控守卫：health/reflection 指引错误与空服务优先级）；`spring-web`（4 新：会话驱动、`RouteKind::Ws` + 101 sentinel、握手扩展转发、握手中间件短路无 tail）；codegen（10 新：WS 注册/报告、E0430/E0431/E0432 三例、sync 与签名错误 E0433 两例、内置 AppContext）；`spring-web-axum`（默认构建 1 项指引错误 + `ws` 构建 7 项集成：echo 文本/二进制、握手拒绝、断开传播、请求快照 params+headers、握手扩展到会话、子协议协商、开连接 drain 收口）；`grpc-demo` 端到端（容器构造 Bean → unary + streaming 往返 → 优雅关停；surface 冒烟：health + 用自身 descriptor 解析 `greeter.Greeter`）。
- **P8-2 注解参数补齐（自我审查修复）**：初版 `#[ws]` 只接受 `middleware = "..."`，而 `RouteDef` 提供的 `subprotocols` / `max_write_buffer_size` 只能靠手写路由表设置——**走 codegen 的推荐路径反而用不了这些选项**。现 `parse_route_attr` 支持 `subprotocols = "p1,p2"` 与 `max_write_buffer_size = <bytes>`（`RouteSpec` 携带，注册处渲染 `.with_subprotocols(..)` / `.with_max_write_buffer_size(..)`）；HTTP 路由上写这两个参数报 `E0431`（不静默忽略），未知参数同样 `E0431`。
- **WS 发送缓冲下界守卫**：真实冒烟抓到 axum 的 `max_write_buffer_size` 必须大于其内部 write buffer（默认 128 KiB），否则升级时**panic**（错误配置在首连接才炸）。适配器改为在 router 构建期（启动时）校验并报清晰错误（`AXUM_MIN_WS_WRITE_BUFFER` 常量），web-demo 的示例值改为 256 KiB。
- **`WsClose`：结构化的关闭帧**：`WsMessage::Close` 从 `Option<u16>` 升级为 `WsClose { code, reason }`（`WsClose::code(..)` / `with_reason(..)` / `empty()`），`WsSession::close(close)` 同步调整；适配器双向映射 reason（RFC 6455 的 123 字节上限按字符边界截断，而非让整个关闭失败），web-demo 的关停关闭改为 `1001 "server shutting down"`。
- **并发测试抖动修复（既有问题）**：`lifecycle` 两处「先 `sleep(20ms)` 再取消」改为立即取消——condvar 检查在锁内、watch 通道保留最新值，取消先于/后于等待都成立，不再留基于 sleep 的时间窗；重负载下连跑 10 遍 `spring-core --lib` 稳定。
- **测试**：codegen 新增 3 项（WS 参数产物、HTTP 路由误用 E0431、未知参数 E0431）；`spring-web-axum` ws 集成增至 10 项（过小缓冲下界拒绝、双向 close reason 往返）。
- 验证：`cargo test --workspace`（默认构建 251 项 + feature 门控测试，连跑三遍全绿）、`cargo fmt --all`、`cargo clippy --workspace --all-targets` 零警告；`cargo tree` 核对 `spring-grpc` 默认树零 tonic-health/tonic-reflection、web-demo/hello-spring 零 tonic；示例重新生成（web-demo 因新增 chat Bean/WS 路由有预期 diff，hello-spring 零 diff）。

M11 的落地结果（供后续对照）：

- **schema 2 元数据**（`metadata.rs`）：顶层 `"schema": 2` + `definition_builders`（逐 Bean 定义构建器路径，与 `beans[]` 按下标对齐）；可代理 public trait 的条目携带 `methods`（`name` / `params` / `result` 完整返回类型 / `result_inner` SpringResult 内型 / `spring_result` / `is_async`，参数类型经 `crate::` 归一）；public 可代理 Bean 新增 `typed_factory`、带 `#[pre_destroy]` 者再带 `destroy_fn`、条件注解序列化为 `condition` 描述树。`imports.rs` 接受 schema 1/2（E0304 文案更新），`ImportedBean` 补齐 role/scope/lazy/dependencies/config_keys/source/condition/definition_builder/typed_factory/destroy_fn/has_signatures 与 advised 状态，schema 2 强制逐 Bean builder（缺失报 E0310）。
- **跨 crate 匹配**（`resolve.rs`）：`plan_aop` 增加导入 Bean 遍历——pointcut 匹配复用 `pointcut::matches`（bean/struct/trait/方法维度），配对校验复用 E0201/E0202/E0034；schema 1 库走名字粒度预判（bean/struct/trait 名 + 方法后缀）报 **E0312**；命中多可代理 trait 报 **E0313**（均按 (advice, bean) 去重）；W0200 改为本地与导入均未命中才告警；命中后 aspect Bean 名并入导入 Bean 依赖。`build_targets` 把被通知导入 Bean 的注入候选改指应用 `XxxAppProxy`（`proxied` 语义自动获得 E0226/E0227 trait-only 注入校验）；`validate_accessor_names` 纳入应用侧访问器与 `XxxAppProxy` 命名冲突。
- **生成**（`emit.rs`）：库侧 `__spring_definition_N` pub 化；public 可代理 Bean 导出 `pub fn __spring_typed_factory_N`（与私有 factory 同体）与 `pub fn __spring_typed_destroy_N`（downcast 后调用销毁，async 走 `block_on` 桥接）。应用侧生成 `XxxAppProxy { inner: Arc<dyn Trait>, inner_any, chain, async_chain }`——trait impl 由元数据重建签名（合成参数名，`#[::spring::async_trait]` 规则同本地），被通知方法复用双链模板（目标调用经 `self.inner` trait 派发 → 外层应用通知 → 内层库通知 → 目标），直通方法 UFCS 转发；替换 factory 经 typed factory 构造 + `Arc::downcast`（`effective_path` 还原）+ 协变 `Arc<dyn Trait>`；替换定义按库元数据重建 scope/lazy/primary/role/config_keys/condition（`render_condition` 复用）/依赖（库依赖 ∪ aspect）与 destroy 转发（`destroy_fn(&proxy.inner_any)`）；`definitions()` 仅对命中库切换逐 Bean 组装，未命中库保持 extend（生成代码零 diff）；为被通知导入 Bean 生成应用侧 `get_<bean>` 访问器。
- **测试**：generate.rs 新增 10 项（wrap proxy 与逐 Bean 组装、未命中零 diff、E0312 与 schema 1 不命中不受影响、仅导入命中无 W0200、异步配对 + E0034、E0201、E0313、条件重建、E0227、destroy 转发），schema 断言更新为 2；compile_proxy.rs 新增跨 crate fixture（双 crate 临时 workspace：库含库本地 aspect + `#[pre_destroy]`，应用同步 before/around 织入，先库后应用生成后 `cargo check --offline`）。
- **示例**：`greeting-lib` 新增 `find_message`（SpringResult，可被织入）与条件导出的 `InMemoryFarewellRepository`；`hello-spring` 新增 `CrossCrateAspect`（before 计数 + around 大写改写 + 条件 Bean 通知）与 `CrossCrateCheck` runner 断言，实际运行验证：外层应用通知改写返回值（`WELCOME, M11! …`）、before 命中、条件库 Bean 被织入应答、容器日志显示 `registered … as InMemoryFarewellRepositoryAppProxy` 与逆序销毁；web-demo 重新生成（schema 2 增量字段）。
- 验证：`cargo test --workspace`、`cargo fmt`、`cargo clippy --workspace --all-targets` 全绿；三个示例重新生成并编译通过。

M10 的落地结果（供后续对照）：

- **P7-1 分支收敛**：master 快进合并 m9（含 M1–M9 全部成果），`cargo test --workspace` 通过后删除全部已合并的本地与远程里程碑分支（m1–m9）；此后里程碑从 master 拉分支。
- **P7-2 Dashboard wiring 视图**：控制台新增 "Wiring decisions" 标签（全局决策表 + 过滤框）与 Bean 详情页 "Injection decisions" 面板（owner / site / requested / selected / candidates / reason 六列，selected 与候选中的选中项高亮并可点击跳转），数据全部来自既有 `/api/wiring` 与 `/api/beans` 的 `wiring` 摘要，无新增后端端点；无 wiring 的 Bean 与空决策分别显示空态。已在真实示例上浏览器验证（与 `--report` 同源）。
- **P7-3 `AdviceInfo.is_async`**：`AdviceInfo` 增加 `is_async: bool`，`emit.rs` 从 `AdviceMethod.is_async` 填充，`/api/aspects` 显式输出；控制台 Aspects 标签与 Bean 详情的 advice 行均带 async 徽标；web-demo 的异步通知生成 `is_async: true`、hello-spring 同步通知 `is_async: false`。
- **P7-4 编译级集成测试**：新增 `crates/cargo-spring/tests/compile_proxy.rs`——固定 fixture（同步 around、异步 around + `std::time::Duration` 外部类型、`#[bean]`、`Lazy<T>`、集合注入）经 `cargo spring generate` 后 `cargo check --offline`（共享 workspace target，增量秒级）；E0034 拒绝 fixture 断言 `cargo spring check` 诊断且不落盘。**上线即抓到真缺陷**：带非 `Copy` 按值参数（如 `String`）的被通知方法，双链 `__spring_next` 非 `move` 闭包按值捕获后降级为 `FnOnce`，生成代码无法编译——修复为延迟调用中对按值参数改传 `param.clone()`（`deferred_call_args`，引用参数原样），并新增 codegen 文本断言锁定发射形状。
- **P7-5 跨 crate AOP**：设计文档写入 §4 P7-5（方案 A"应用侧包装代理 + 静态双层链"对比运行时注册表方案 B；schema 2 携带方法签名 / 逐 Bean definition_builders / typed_factory；E0240 / E0241 边界；三步切片）。同日评审通过：**采用方案 A**，并明确使用定位——跨库 AOP 属能力补齐、尽量少用（见 §4 P7-5 顶部评审结论）；实施排期待后续里程碑。
- **P7-6 `serde_yaml` 依赖健康**：迁移到 `serde_yaml_ng 0.10`（上游 `serde_yaml 0.9` 已归档，分叉 API 兼容），触点仅 `yaml_to_json` 一处；`--features yaml` 全量测试通过、分层覆盖行为不变，默认构建经 `cargo tree` 核对仍零 YAML 依赖；README 配置章节已标注现状。
- **P7-7 `W0202`**：scanner 记录同名 `use` 从两条路径导入的冲突（首个导入生效），resolve 末尾输出 `W0202`（含两条路径与覆盖建议）；codegen 测试覆盖冲突触发、同路径不告警、显式全路径不受影响三例；README 与 SKILL 诊断表已登记。
- 验证：示例重新生成（除 `is_async`、参数 clone 与 schema 无关的预期 diff 外零意外）、`cargo test --workspace`、`cargo fmt`、`cargo clippy --workspace --all-targets` 全绿。

M9 的落地结果（供后续对照）：

- **运行时**（`aop.rs`）：新增 `AsyncProceedFn`（`dyn Fn() -> BoxFuture<…> + Send + Sync`）、`trait AsyncAdvice`、`AsyncAdviceChain`（invoke 按 `matches()` 预过滤成 `VecDeque`，递归层把剩余通知 clone 交给 `next` 闭包，返回的 future 不借用调用帧）、`AsyncProceedingJoinPoint::proceed_async()`（`AtomicBool` 一次性守卫）；复用 `AdviceKind` / `JoinPoint` / pointcut 匹配 / `downcast`。`spring-core` 重新导出 `pub use async_trait::async_trait`，prelude 增加 `AsyncAdvice` / `AsyncAdviceChain` / `AsyncProceedFn` / `AsyncProceedingJoinPoint`。
- **检测与校验**：`unsupported_trait_method` 不再 blanket 拒绝 async；trait 级检查要求 async 方法所在 trait 标注 `#[async_trait]`（缺失 → unsupported，走原 `W0004` / `E0200` 路径；`?Send` 仍拒绝）。`E0030` 语义收窄为"必须 `&self` 且非泛型"，`async fn` 通知放行并记录 `is_async`。`plan_aop` 对 (advice, 目标方法) 配对校验异步性一致性，不一致报 **`E0034`**（同步/异步通道不桥接，避免 worker park）。E0204 首参校验：异步 around 要求 `AsyncProceedingJoinPoint`。
- **生成**：代理结构体增加 `async_chain: AsyncAdviceChain`（空链零成本），factory 按 `is_async` 把通知 adapter 分别装配进两条链；含 async 方法的 trait 的 `impl Trait for Proxy` 挂 `#[::spring::async_trait]`；被通知的 async 方法以**非 `move` async 块借用参数**构造 `__spring_next`（保持闭包 `Fn`，`Box::pin` 后 `as BoxedValue` 强转），`async_chain.invoke(...).await` 后 downcast；未通知的 async 方法直通 `.await`。通知 adapter 二选一实现 `Advice` / `AsyncAdvice`。
- **签名限定修复**（既有缺口，本次暴露）：scanner 新增 `collect_use_imports`——把每个文件的 `use` 声明展开为 `名字 → 绝对路径`（glob / `self` / `super` 跳过，先到先得），`rewrite_known_types` 以 framework > 本地类型 > `use` 导入的优先级合并，生成的 trait 方法签名不再依赖生成模块的（缺失的）导入——web-demo 的 `find_delayed(&self, id: i64, delay: Duration)` 因此可代理。副作用：跨 crate 注入的限定路径可能改写为应用 `use` 的重导出拼写（等价可解析）。
- **测试与验证**：codegen 新增 4 项（E0034 两个方向、无 `#[async_trait]` 仍走 `E0200`、async around 全链路产物断言），旧 `E0030` 测试翻转为 E0034；aop.rs 单元 +4（异步链排序/透传/proceed 一次性）。web-demo 新增 `AsyncTimingAspect`（`#[around("AsyncUserRepo.find_delayed")]`）端到端验证：`/async/users/5` 响应正常、aspect 计时日志生效。运行时语义由 aop 单元测试 + 示例端到端覆盖（与同步 AOP 的验证方式一致——生成的代理无法在 spring-core 测试内手工构造）。

M8 的落地结果（供后续对照）：

- **P5-1 结构化事件字段与 `/api/wiring`**：`BeanDefinition` 增加 `wiring: Vec<WiringInfo>`（与 `WiringDecision` 同形），`emit.rs` 从 resolve 决策表直接产出到定义 builder；`beans.json` 的 Bean 条目带 `wiring`（无注入点时省略）。`BeanEvent` 增加 `owner` / `candidates` / `selected` 可选字段（`skip_serializing_if` 保持旧载荷形状），`created` 事件（单例与 prototype）从定义的 wiring 填充（多注入点取并集）；tracing 桥接透传三个字段。Dashboard 新增 `GET /api/wiring`（全部决策）与 `/api/beans` 每条目的 `wiring` 摘要。
- **P5-2 YAML 配置**：workspace 增加 `serde_yaml = "0.9"`；`spring-core` 增加 `yaml` feature（默认关，`spring = { features = ["yaml"] }` 透传）。启用后 `merge_file` / `load_dir` / Convention 回退识别 `.yaml` / `.yml`；未启用时遇到 YAML 报带指引的错误而非静默跳过；默认构建零新依赖（`cargo tree` 核对）。
- **P5-3 `spring.profiles.active` 自动驱动**：`load_config` 改两遍加载——第一遍读基础层（`property()` 默认 + 文件 + import），取出 `spring.profiles.active`（逗号分隔，也接受列表），与 builder profiles 合并（builder 优先、缺失追加）；第二遍按合并集加载 profile 文件与覆盖。合并集写回 `spring.profiles.active`（位于文件层之上、env 层之下），使 `#[conditional(profile = ...)]` 对两种来源都生效；`SPRING_SPRING__PROFILES__ACTIVE` 仍可覆盖条件求值，但不回溯 profile 文件加载（文档边界）。
- 测试：`config_layers.rs` 新增 5 项（声明 profile 驱动文件与条件 Bean、import 中声明、builder 优先、builder profile 驱动条件）、`config.rs` 新增 3 项（YAML 分层覆盖、`.yml` 识别、未启用指引错误）、`generate.rs` 新增 1 项（定义与 beans.json 携带 wiring）、`dashboard.rs` 新增 1 项（`/api/wiring` + beans 摘要）、`lifecycle.rs` 新增 1 项（`created` 事件带 `selected`）、`event.rs` 单元 2 项（载荷形状与并集）。示例重新生成零 diff（除 wiring 元数据外），`cargo clippy --workspace --all-targets` 无警告。

M6 的落地结果（供后续对照）：

- `spring-core` 新增 `async_rt` 模块：内置共享 multi-thread runtime（`spring::async_rt::block_on` / `runtime_handle` / `configure_runtime`），`SpringApplication::builder().runtime(handle)` 可统一到 `#[tokio::main]` 应用的 runtime。
- 生成器放开 `#[bean]` / `#[autowired]` / 路由 handler / `#[post_construct]` / `#[pre_destroy]` 的 async 限制（E0410/E0024/E0433 只再拒绝泛型），async 调用在生成代码里用 `async_rt::block_on` 桥接；`LifecycleKind` 区分同步/异步 Runner/Server 并包 `AsyncRunnerAdapter` / `AsyncServerAdapter`。
- `spring-web` 新增 `AsyncHandler` + `RouteHandler::{Sync,Async}` + `RouteDef::*_async` 构造器与 `execute_async()`；`spring-web-axum` 删除自建 runtime，async 路由原生 await、同步路由走 `spawn_blocking`，关停 future 用 `ctx.cancelled_async()`。
- `AppContext::cancelled_async()` / `wait_timeout_async()`（watch 通道镜像 Condvar）、`ReadySignal::trigger_and_wait_async()`、`StartedApplication::wait_for_shutdown_async()`。
- AOP 维持同步（`E0030` / `W0004` 不变）；`AsyncMiddleware`（异步中间件链）与 async Server/Runner Bean 的 `#[bean(server)]` 导出留作后续。
- 测试：`crates/spring-core/tests/async_runtime.rs`（5 项，含完整启停链路）+ `crates/spring-codegen/tests/generate.rs` 新增 8 项 async 产物/诊断测试；示例 `examples/web-demo` 增加 `/async/users/{id}` 异步路由、`#[bean] async fn` 与 `AsyncRunner`。

M5 的落地结果（供后续对照）：

- 配置：`Config::load_dir` / `apply_imports` / `with_cli_args` / `merge_config`；`read_config_file` 按扩展名分派 TOML、JSON、properties；`properties_to_json` 支持 `=`/`:`、引号与注释。
- 应用层：`config_dir()`、`profiles()`、`banner()`；`load_config` 按 Property < 文件 < Profile < import < 环境变量 < `-D` 的次序叠加。
- 装配报告：`resolve` 记录 `WiringDecision`（owner、注入点、期望类型、候选、选中、原因），`cargo spring generate --report <file>` 输出 Markdown，示例产物见 `examples/hello-spring/docs/wiring-report.md`。
- 未做：YAML 格式、`tracing` 日志接入、`spring.profiles.active` 自动驱动 profile（现在 profile 由 `profiles()` 传入，`on_profile` 读配置键）。**后续归属**：tracing 已于 M7 收编；YAML 与 profiles.active 已于 M8 收编（见 §4 P5）。
- 测试：`crates/spring-core/tests/config_layers.rs`（8 项）+ `crates/spring-codegen/tests/generate.rs` 新增 2 项报告测试。

M4 的落地结果（供后续对照）：

- 运行时新增 `spring_core::condition`：`Condition` trait、`ConditionContext`（可读配置与"已保留的定义"）、`PropertyCondition` / `BeanCondition` / `ProfileCondition` / 组合条件 / `FnCondition`。
- 容器在 `Container::new` 中完成解析阶段：校验 → 条件裁剪 → 建索引；被裁掉的 Bean 不实例化，`skipped()` 暴露名称与失败条件，Dashboard `/api/beans` 新增 `skipped`。
- 注入被裁掉的 Bean 报 `ConditionNotMet`（含条件描述），而不是笼统的 MissingBean。
- 注解：`#[conditional(property = "k")]`、`(property = "k", value = "v")`、`profile = "dev,local"`、`bean` / `missing_bean` / `single_bean`、`any(...)` / `all(...)` / `not(...)`；多个 `#[conditional]` 之间是 AND。`#[bean]` 方法上的 `#[conditional]` 作用于产出的 Bean。
- 条件按定义顺序求值：`bean` / `missing_bean` 只能看到排在前面的 Bean（与 Go-Spring 一致），已在文档中明确。
- 新诊断码：`E0420`（`#[conditional]` 语法错误）。
- 测试：`crates/spring-core/tests/conditions.rs`（6 项）+ 4 项条件单元测试 + `crates/spring-codegen/tests/generate.rs` 新增 4 项；示例新增 dev/prod profile 条件 Bean。

M3 的落地结果（供后续对照）：

- `#[bean]` 方法在扫描阶段展开为独立 Bean 定义：默认名为方法名的驼峰形式，支持 `name` / `scope` / `lazy` / `primary`；父配置类自动进入子 Bean 的依赖。
- 返回值必须是 `Arc<T>` 或 `SpringResult<Arc<T>>`；方法参数复用现有注入解析（含集合与可空）。
- 第三方类型若不在本 crate 内定义，需写全路径；只写短名会给出 `W0201` 提示。
- 新诊断码：`E0410`（`#[bean]` 签名/可见性错误）、`E0411`（返回值不是 `Arc<T>` / `SpringResult<Arc<T>>`）、`E0412`（注解参数错误）、`E0413`（不在 `#[configuration]` 上）、`E0414`（配置类被 AOP 代理）；`E0033` 重复 Bean 名现在带上具体名称。
- 测试：`crates/spring-codegen/tests/generate.rs` 新增 6 项；示例新增 `InfraConfig` 导出 `ConnectionPool` 与 `AuditSink`。

M2 的落地结果（供后续对照）：

- 集合注入：`Vec<Arc<T>>` / `HashMap<String, Arc<T>>`，`#[inject(beans = "...")]` 支持显式顺序、`*` 通配（展开为未显式列出的候选，按名排序）与 `name?`；无 tag 时按 Bean 名升序。
- 构造器配置绑定：`#[autowired(value(param = "key", default = ...))]`，默认值支持字符串/数字/布尔字面量。
- 配置与测试：`SpringApplication::property()`（最低优先级）、`definitions_override()`（按名替换）、`spring_core::testing::TestContext`。
- 新诊断码：`E0250`（集合条目未知/类型不符）、`E0251`（`*` 重复、条目重复或为空）、`E0252`（集合上用 `bean =`）、`E0405`（`#[autowired]` 绑定到不存在的参数）。
- 测试：`crates/spring-core/tests/testing.rs`（6 项）+ `crates/spring-codegen/tests/generate.rs` 新增 6 项。

M1 的落地结果（供后续对照）：

- 新增 `crates/spring-core/src/lifecycle.rs`：`AppContext`、`Runner`、`Server`、`ReadySignal`、`builtin_definitions()`。
- `Container` 记录创建顺序并在 `close()` 时逆序销毁；`destroy_singletons()` 幂等。
- `SpringApplication::start()` 改为显式阶段机；新增 `run_async()`、`shutdown_timeout()`。
- 代码生成新增 `__spring_destroy_*`、`__spring_runner_*`、`__spring_server_*` 钩子；AOP 代理 Bean 通过 `__spring_pre_destroy` 透传。
- 新诊断码：`E0401`（`#[pre_destroy]` 签名）、`E0402`（Runner Bean 非法）、`E0403`（Server Bean 非法）。
- 测试：`crates/spring-core/tests/lifecycle.rs`（11 项）+ `crates/spring-codegen/tests/generate.rs` 新增 6 项。

---

## 1. 对比基线：两种容器模型

Go-Spring 是**启动期反射容器**：Bean 在 `init()` 里注册进全局表，`gs.Run()` 时反射解析依赖、按条件裁剪、从 root bean 递归创建实例。

本项目是**编译期代码生成容器**：注解只是惰性元数据（`spring-macros` 不产生任何逻辑），`cargo spring generate` 扫描源码、静态解析依赖图、生成显式工厂函数（`crates/spring-core/src/bean.rs:65` 的 `BeanDefinition.factory`），运行时只执行生成代码。

这个差异决定了三类能力的不同处理方式：

| 类别 | 处理方式 |
|---|---|
| **换形态对标** | 集合注入可在生成期展开成 `vec![...]` 字面量；装配决策可在编译期产出报告，无需重放现场日志；接口实现关系由编译器证明，不需要 `As[T]` 显式导出 |
| **真缺（与模型无关）** | 生命周期销毁、Runner/Server 启停阶段、Ready 屏障、条件装配、配置体系分层 |
| **方向相反，不应跟进** | 运行期反射 `getBean`、自动包扫描、按需 root 创建（见第 5 节） |

---

## 2. 当前实现快照

| 能力 | 状态 | 位置 |
|---|---|---|
| 字段注入 / 构造器注入 | ✅ | `crates/spring-codegen/src/resolve.rs:612` |
| 按名限定 / 可空注入 | ✅ `#[inject(bean="x")]`、`Option<Arc<T>>` | `resolve.rs:789` |
| 单例并发创建、失败缓存、循环检测 | ✅ | `crates/spring-core/src/container.rs:240` |
| `prototype` / `lazy` / `primary` | ✅ | `bean.rs:11`、`container.rs:200` |
| `#[post_construct]` | ✅（工厂内内联调用） | `crates/spring-codegen/src/emit.rs:366` |
| `#[pre_destroy]` | ❌ 仅告警不执行 | `crates/spring-codegen/src/ast.rs:1091`（W0005） |
| `#[bean]` 工厂方法 | ❌ 直接报错 | `ast.rs:483`（E0005）、`ast.rs:1111`（E0034） |
| 配置注入（字段） | ✅ TOML + profile + 环境变量 | `crates/spring-core/src/config.rs:113` |
| AOP（五种通知 + pointcut + 静态代理） | ✅ | `crates/spring-codegen/src/pointcut.rs`、`crates/spring-codegen/src/emit.rs:162` |
| Dashboard（六视图 + HTTP API） | ✅ | `crates/spring-core/src/dashboard.rs` |
| 跨 crate 库 Bean（`beans.json`） | ✅ | `crates/spring-codegen/src/imports.rs` |
| Web MVC（路由注解 + `spring_web` 抽象 + axum starter） | ✅ | `crates/spring-web`、`crates/spring-web-axum`、`spring-codegen/src/ast.rs` 的 `attach_route_method`、`resolve.rs` 的 `synthesize_route_table`、`ast.rs` 的 `#[bean(server)]` |
| 销毁生命周期 / Runner / Server | ❌ | — |
| 条件装配 | ❌ | — |

---

## 3. 差距清单

### A. 生命周期与启停（doc 03 的核心承诺）

| # | 能力 | Go-Spring | 当前实现 | 优先级 |
|---|---|---|---|---|
| A1 | 销毁回调 | `Destroy` / `DestroyMethod` | ~~完全没有~~ → **已实现**：`#[pre_destroy]` 生成销毁钩子，`Container::close()` 逆序执行 | P0 ✅ |
| A2 | 销毁顺序 | 依赖逆序拓扑（被依赖者先建后毁） | ~~无~~ → **已实现**：按创建顺序逆序销毁，销毁失败只记事件不阻塞 | P0 ✅ |
| A3 | 根 Context / 取消信号 | 可注入 `ContextProvider`，关闭时取消，业务靠 `ctx.Done()` 退出 | ~~拿不到~~ → **已实现**：`AppContext` 作为内置 `appContext` Bean 注入，关闭时先 cancel | P0 ✅ |
| A4 | Runner | `Run(ctx) error`，顺序执行，失败终止启动 | **已实现**：`impl spring::Runner`，按定义顺序执行，失败回收已建 Bean | P0 ✅ |
| A5 | Server + Ready 屏障 | `Run(ctx, sig)` + `Stop()`，并行启动，全 Ready 才放行 | ~~无~~ → **已实现**：`impl spring::Server` + `ReadySignal` 屏障；Dashboard 改为 Server，绑定与就绪都在 `refresh()` 之后 | P0 ✅ |
| A6 | 优雅关闭链 | cancel ctx → 停 Server → 等退出 → 销毁 Bean → flush | **已实现**：cancel → 停 Server → 等线程 → 逆序销毁 → `closed` | P0 ✅ |
| A7 | 阻塞启动语义 | `Run()` 阻塞到信号；`RunAsync()` 返回 stop | ~~仅在 dashboard 开启时阻塞~~ → **已实现**：`run()` 无条件阻塞到信号，`run_async()` 交还控制权 | P0 ✅ |
| A8 | 低优先级程序化配置 | `app.Property("k","v")` | **已实现**：`SpringApplication::property()`（`set_if_missing`，低于文件与环境变量）+ `TestContext` | P1 ✅ |
| A9 | Banner / 日志先于容器 | Banner、日志在容器前初始化 | **Banner 已实现**（`SpringApplication::banner`，`start()` 最先打印）；日志仍只有 EventBus，`tracing` 接入留作后续 | P2（Banner ✅） |

### B. 注入表达力（doc 02 的核心）

| # | 能力 | Go-Spring | 当前实现 | 优先级 |
|---|---|---|---|---|
| B1 | 单值 / 按名 / 可空 | 类型、名称、`?` | ✅ 已对齐 | — |
| B2 | 集合注入 `[]T` | 名称字典序、`*` 通配、显式顺序、条目级 `name?` | **已实现**：`Vec<Arc<T>>` + `#[inject(beans = "auth,*,c?")]`，生成期展开为显式 `vec![...]`（`resolve.rs` 的 `resolve_collection`） | P1 ✅ |
| B3 | Map 注入 `map[string]T` | 支持 | **已实现**：`HashMap<String, Arc<T>>`，生成 `HashMap::from([...])` | P1 ✅ |
| B4 | 延迟注入打破循环 | `gs.Lazy[T]`，装配末尾统一填充 | ❌ 循环依赖是生成期硬错误 E0230（`resolve.rs:1256`），无法表达"有限支持" | P1 |
| B5 | 构造器参数注入配置 | `TagArg("${redis.host:=localhost}")` | **已实现**：`#[autowired(value(host = "redis.host", default = "localhost"))]`。Rust 不允许属性宏出现在函数参数上，故绑定写在构造器注解上 | P1 ✅ |
| B6 | 按配置动态选 Bean 名 | `${storage.provider}` | ❌ | P2 |
| B7 | 实例 / 函数指针注册 | `Provide(new(X))`、`Provide(reflect.ValueOf(f))` | ❌ 只能由 codegen 声明结构体 | P2 |

### C. 注册与装配手段

| # | 能力 | Go-Spring | 当前实现 | 优先级 |
|---|---|---|---|---|
| C1 | `@Bean` 工厂方法 | Configuration 类导出子 Bean，方法参数参与注入，支持 `error` 返回 | **已实现**：`#[bean]` 实例方法，返回 `Arc<T>` / `SpringResult<Arc<T>>`，支持 `name`/`scope`/`lazy`/`primary`；父类自动成为依赖 | P1 ✅ |
| C2 | 条件装配 | `OnProperty` / `OnBean` / `OnMissingBean` / `OnSingleBean` / `OnFunc` / `And` / `Or` / `Not` / `OnOnce` / `OnProfiles` | **已实现**：`#[conditional(...)]` + `Condition` trait，容器构建期按定义顺序裁剪；未实现 `expr:` 表达式与 `OnOnce` | P2 ✅ |
| C3 | Module / Group | 条件化批量注册、按配置字典生成 N 个实例 | ❌ | P2（先评估，见 P2-2） |
| C4 | 测试期补充 / 覆盖 Bean | `app.Provide()` 容器级注册，与全局注册隔离 | **已实现**：`definitions_override()` 按名替换，`TestContext` 封装内存配置 + Mock，不启动 Runner/Server | P1 ✅ |
| C5 | `DependsOn` 显式顺序 | 支持 | ❌ 只有隐式注入顺序 | P2 |
| C6 | Root Bean / 按需创建 | 从 root 递归创建 | 差异：`refresh()` 全量 eager 创建所有非 lazy 单例（`container.rs:152`）。属可接受取舍，建议文档化而非改模型 | — |
| C7 | 冲突检测 | 同名同类型不覆盖，启动失败 | ✅ 已有（`container.rs:41`） | — |

### D. 配置体系（doc 03 的启动配置章节）

| # | 能力 | Go-Spring | 当前实现 | 优先级 |
|---|---|---|---|---|
| D1 | 优先级链 | CLI > 环境变量 > Profile > 基础文件 > Property | **已实现**：Property < 基础文件 < Profile < import < 环境变量 < `-D`；多 profile 按声明顺序覆盖 | P2 ✅ |
| D2 | 文件格式 | properties / yaml / toml / json | **已实现** TOML / JSON / properties；YAML 因需要新依赖暂未支持 | P2 ✅（YAML 除外） |
| D3 | 多 profile | 逗号分隔，后加载覆盖先加载 | **已实现**：`profiles(["dev","local"])`，按顺序合并 | P2 ✅ |
| D4 | 配置目录约定 | `./conf/app.*`，`spring.app.config.dir` 可改 | **已实现**：默认 `./conf/app.*`，回退 `./application.*`；`config_dir()` / `spring.app.config.dir` 可改 | P2 ✅ |
| D5 | 配置导入 | `spring.config.import`（仅一层） | 有 `merge_file`，无导入指令解析 | P2 |
| D6 | 动态配置 | `Dync[T]` + `gs.RefreshProperties(ctx)` | ❌ | P3 |

> 文档笔误提醒：doc 03 小节标题写 `spring.config.import`，正文示例却写 `spring.app.imports`。实现时统一用 `spring.config.import`。

### E. 可观测性与诊断

| # | 能力 | Go-Spring | 当前实现 | 优先级 |
|---|---|---|---|---|
| E1 | 装配决策记录 | `_app_bean_wire` 标签记录每个注入点的候选集与选中者 | **已实现（编译期）**：`cargo spring generate --report` 输出每个注入点的候选、选中与原因，无需重放现场 | P3 ✅ |
| E2 | 结构化事件字段 | `owner` / `type` / `tag` / `candidates` / `bean` | 事件为 `kind` + 单条字符串（`event.rs:8`） | P3 |
| E3 | 启动失败定位 | `wire beans failed` + `error` + `path` | 有 `CircularDependency.path`；普通注入失败无完整依赖链 | P3 |

---

## 4. 分阶段改进计划

规模估算：S ≈ 1–2 人日，M ≈ 3–5 人日，L ≈ 5–10 人日。

### P0：把启停与生命周期做对

这一组的定位不是"补功能"，而是**修掉当前实现与 doc 03 承诺不符的缺陷**（A5、A7 尤其明显）。

#### P0-1 销毁生命周期与逆序销毁（M） ✅

**问题**：`#[pre_destroy]` 只告警（`ast.rs:1091`），`Container::close()` 只发事件（`container.rs:469`）。任何持有连接池、后台线程的 Bean 都无法优雅释放。

**设计**

- `BeanDefinition` 增加 `destroy: Option<DestroyHook>`：

  ```rust
  pub type DestroyHook = Arc<dyn Fn(&BeanInstance) -> SpringResult<()> + Send + Sync>;
  ```

- codegen 为每个含 `#[pre_destroy]` 的 Bean 生成适配函数，支持 `()` 与 `Result<(), E: Display>` 两种签名；`Result` 形式失败时写事件但不阻塞退出（对齐 doc 03）。
- 容器记录**创建成功顺序**，`close()` 时逆序调用。
- 生成期新增诊断：`#[pre_destroy]` 签名不符、与 `#[post_construct]` 同名冲突、方法可见性不足。

**涉及文件**：`crates/spring-core/src/bean.rs`（builder + hook）、`crates/spring-core/src/container.rs`（创建顺序记录 + `close()`）、`crates/spring-codegen/src/ast.rs:984`（`attach_lifecycle_methods`）、`crates/spring-codegen/src/emit.rs`（`render_factory` 旁新增 `render_destroy`）。

**验收**：示例中新增一个持有资源的 Bean，Ctrl-C 后日志可见"依赖者先销毁、被依赖者后销毁"的完整顺序；销毁失败只产生事件，进程正常退出。

#### P0-2 可注入的根 Context（S） ✅

**问题**：业务代码无法感知关闭信号（A3）。

**设计**：把 `ShutdownState` 升级为公开的 `spring::AppContext`：

```rust
impl AppContext {
    pub fn is_cancelled(&self) -> bool;
    pub fn cancelled(&self) -> bool;      // 阻塞
    pub fn wait_timeout(&self, d: Duration) -> bool;
}
```

`spring-core` 提供内置 Bean 定义（`builtin_definitions()`），由 `SpringApplication` 自动合并，业务可 `#[inject] ctx: Arc<AppContext>`。关闭流程第一步即 cancel。

**涉及文件**：`crates/spring-core/src/container.rs:641`（`ShutdownState`）、`crates/spring-core/src/app.rs`。

**验收**：业务 Bean 通过 `ctx.cancelled()` 退出后台循环；shutdown 时该调用在 100ms 内返回。

#### P0-3 Server 抽象与 Ready 屏障（M） ✅

**问题**：无 `Server` 概念；Dashboard 在 Bean 就绪前开放端口（`app.rs:111-118`）。

**设计**

```rust
pub trait Server: Send + Sync {
    /// 必须阻塞，直到 ctx 取消或服务退出。
    fn run(&self, ctx: Arc<AppContext>, ready: ReadySignal) -> SpringResult<()>;
    fn stop(&self) -> SpringResult<()>;
}
```

- `ReadySignal::trigger_and_wait()` 语义照 doc 03：先完成监听绑定，再触发 Ready，然后等待所有 Server 就绪后统一放行。
- 所有 Server 在独立线程并行启动；任意 Server 返回错误或 panic，触发优雅关闭。
- **Dashboard 改为第一个 Server 实现**，启动时机移到 `refresh()` 之后。

**涉及文件**：`crates/spring-core/src/app.rs`、`crates/spring-core/src/dashboard.rs:57`（`start_dashboard`）、新增 `crates/spring-core/src/server.rs`。

**验收**：Bean 创建失败时，通过外部断言确认 Dashboard 端口始终未开放（现有行为是"先开后退"，需修掉）。

#### P0-4 Runner（S） ✅

**设计**

```rust
pub trait Runner: Send + Sync {
    fn run(&self, ctx: &AppContext) -> SpringResult<()>;
}
```

refresh 之后、Server 之前顺序执行；任意 Runner 返回错误即终止启动，并回收已启动的资源。

**验收**：两个 Runner 的顺序与定义顺序一致；第一个失败时第二个不执行，进程返回非零退出码。

#### P0-5 启动 / 关闭主流程重排（M） ✅

**问题**：`start()` 的阶段顺序不符合 doc 03；`run()` 的阻塞语义依赖 dashboard 是否开启（A7）。

**设计**

新的 `start()` 阶段机：

```
load_config → build_container（内含 resolve：条件裁剪，见 P2-1）
  → refresh → run_runners → start_servers（并行 + Ready 屏障）
```

> 条件裁剪最终落在 `Container::new` 内部（校验 → 裁剪 → 建索引），而不是 `start()` 的独立阶段：这样 `Container::new` / `TestContext` 的调用方也自动获得相同语义。

新的关闭顺序：

```
request_shutdown → cancel root ctx → 所有 Server::stop()
  → join Server 线程 → 逆序 destroy → closed 事件
```

- `run()` 无条件阻塞等待信号（`run_async()` 作为显式命名对齐 doc 03）。
- 默认不设全局强制关闭超时（对齐 doc 03 的取舍），提供 `shutdown_timeout(Option<Duration>)` 可选覆盖。

**涉及文件**：`crates/spring-core/src/app.rs:104-144`、`crates/spring-core/src/container.rs:447-472`。

**验收**：关闭 dashboard 时 `run()` 仍阻塞至信号；日志可见 `cancel → server stop → destroy 逆序` 的完整时间线。

---

### P1：补齐 doc 02 的装配表达力

#### P1-1 集合注入（M） ✅

**设计**

```rust
#[inject] pub(crate) plugins: Vec<Arc<dyn Plugin>>,
#[inject(beans = "auth,*,c?")] pub(crate) chain: Vec<Arc<dyn Filter>>,
#[inject] pub(crate) handlers: HashMap<String, Arc<dyn Handler>>,
```

- 默认按 Bean 名升序（生成期用 `BTreeMap` 保证确定性）。
- `*` 通配剩余 Bean；`name?` 表示该条目可缺失；`*` 之前/之后的显式项按声明顺序排列（语义照 doc 02）。
- 生成期展开成字面量，编译期即可报"名字写错 / 候选不存在 / 通配符重复"：

  ```rust
  let plugins: Vec<Arc<dyn Plugin>> = vec![ctx.require("a")?, ctx.require("b")?];
  ```

**涉及文件**：`crates/spring-codegen/src/resolve.rs:1143`（`option_inner`/`arc_inner` 旁新增 `DependencyType::Collection`、`Map`）、`emit.rs:446`（`render_construction`）。

**验收**：新增 codegen 测试覆盖排序、通配、可空条目、名字错误四类场景；示例中按 `Vec<Arc<dyn Filter>>` 构建过滤器链。

#### P1-2 `spring::Lazy<T>` 延迟注入（M）— 已收编进 M7（见 §4 P4 既有项收编）

**问题**：当前循环依赖一律生成期报错（`resolve.rs:1256`，E0230），无法表达 doc 02 的"有限支持"。

**设计**

```rust
pub struct Lazy<T>(Arc<OnceLock<Arc<T>>>);
impl<T> Lazy<T> { pub fn get(&self) -> Option<&Arc<T>>; }
```

- 容器分两趟：第一趟创建全部 Bean（`Lazy` 字段填空槽），第二趟统一填充槽位（对齐 doc 02 的"装配末尾填充"）。
- 依赖图校验放宽：环上存在至少一条 `Lazy` 边时不报 E0230，否则仍报错。
- 文档需明确：`Lazy::get()` 在 `post_construct` 阶段仍为空。

**涉及文件**：新增 `crates/spring-core/src/lazy.rs`、`container.rs`（`pending_slots`）、`resolve.rs:1300`（`find_cycles` 增加边类型判断）、`emit.rs`。

**验收**：A↔B 双向 `Lazy` 示例可正常启动；纯构造循环仍报 E0230。

#### P1-3 构造器参数注入配置（S） ✅

**设计**

```rust
#[autowired(value(host = "redis.host", default = "localhost"), value(port = "redis.port", default = 6379))]
pub(crate) fn new(host: String, port: u16, repo: Arc<Repo>) -> Self { ... }
```

**与原计划的偏差**：计划里写的是在参数上标 `#[value(...)]`，但 Rust 不允许属性宏出现在函数参数上（实测报 `expected non-macro attribute`）。因此改为在 `#[autowired(...)]` 上按参数名绑定，语义不变。

生成期按绑定把参数分类为"Bean 依赖"或"配置值"；既无绑定又不是 `Arc<T>` / `Option<Arc<T>>` / `Vec<Arc<T>>` / `HashMap<String, Arc<T>>` 的参数给出可操作报错（`E0211`）。

**验收**：`RedisClient` 示例通过；错误提示能指出具体参数名与缺失注解。

#### P1-4 `#[bean]` 工厂方法（L，业务价值最高） ✅

**问题**：`#[bean]` 宏已存在（`crates/spring-macros/src/lib.rs:88`），但 codegen 主动拒绝（`ast.rs:483` E0005、`ast.rs:1111` E0034）。第三方类型（`reqwest::Client`、`sqlx::PgPool`）只能包一层组件，无法直接导出。

**设计**

```rust
#[configuration]
pub struct DatabaseConfig {
    #[value("db.max-open-conns", default = 10)] max_open: u32,
}

impl DatabaseConfig {
    #[bean(primary)]
    pub(crate) fn data_source(&self, cfg: Arc<DatabaseConfig> /* 其他 Bean */) -> SpringResult<Arc<DataSource>> { ... }
}
```

- `#[bean]` 方法生成独立子 Bean 定义，父 Bean 自动成为其依赖。
- 默认 Bean 名为方法名 decapitalize；支持 `name` / `primary` / `lazy` / `scope` 参数。
- 返回类型须为 `Arc<T>` 或 `SpringResult<Arc<T>>`；参数按注入规则解析。
- 移除 E0005 / E0034，替换为对签名不符的具体诊断（沿用 E0034 编号）。

**涉及文件**：`crates/spring-codegen/src/ast.rs:984`（`attach_lifecycle_methods` 扩展为 `attach_impl_items`）、`resolve.rs`（子 Bean 生成）、`emit.rs:268`（`render_definition`）、`crates/spring-macros/src/lib.rs`（`#[bean]` 参数透传）。

**验收**：示例中通过 `#[bean]` 导出 `reqwest::Client` 并注入；未知依赖、非法返回类型、非方法形式使用均有明确诊断。

#### P1-5 程序化配置与测试覆盖（S） ✅

**设计**

```rust
SpringApplication::builder()
    .property("server.port", "8080")       // 最低优先级层
    .definitions_override(vec![mock_repo]) // 按名替换，测试 Mock 用
```

另提供 `spring::test::TestContext` 门面，封装"内存配置 + 覆盖定义 + 不启动 Server"的测试场景。

**涉及文件**：`crates/spring-core/src/app.rs`、`crates/spring-core/src/config.rs:107`（`set`）。

**验收**：单测用 Mock Repository 覆盖全局 Bean，容器内其余 Bean 不受影响。

---

### P2：条件装配与配置体系

#### P2-1 条件装配（L，doc 02 最大的功能缺口） ✅

**设计**：注解形式，生成期翻译为条件闭包，启动期求值（配置值只在运行期可用，无法编译期化）。

```rust
#[service]
#[conditional(property = "enable.redis")]
pub struct RedisService { ... }

#[conditional(property = "env", value = "prod")]
#[conditional(any(profile = "dev", profile = "test"))]
#[conditional(bean = "dyn UserRepository")]
#[conditional(predicate = "crate::cond::feature_enabled")]
```

- 求值时机照 doc 02 的解析阶段：**合并 → 条件裁剪 → 冲突检测**，插入 `Container::new`。
- `BeanDefinition` 增加 `condition: Option<ConditionHook>`，`ConditionContext` 提供 `config()` 与"当前已保留定义索引"（供 `OnBean` 类条件使用）。
- 被裁掉的 Bean 若被注入，启动期报"conditional bean not active"，并附候选与条件原因。
- 表达式条件（doc 02 的 `expr:`）**不做** expr-lang 等价物，用函数条件替代，避免引入小型表达式解释器。

**涉及文件**：`crates/spring-core/src/bean.rs`、`container.rs:30`（`Container::new` 增加 resolve 阶段）、`crates/spring-codegen/src/ast.rs`（新注解解析）、`emit.rs`。

**验收**：`enable.redis=false` 时该模块 Bean 不注册且不实例化；`profile` 条件生效；Dashboard 显示被剔除原因。

#### P2-2 Module / Group：先评估，暂不实现独立抽象

编译期模型下，`#[bean]`（P1-4）+ 条件装配（P2-1）已覆盖 Module 的绝大多数场景；Group（配置字典 → N 个实例）可在 `#[bean]` 方法内手写循环。等 P1-4 / P2-1 落地后依真实需求再评估，避免过早抽象。

#### P2-3 配置体系补全（M） ✅

- 优先级补到 5 层：CLI `-Dkey=value`（`-Ddebug` 视为 `true`）> 环境变量 > Profile 文件 > 基础文件 > `Property()`。
- `profiles: Vec<String>`，按声明顺序 merge。
- 支持从 `spring.profiles.active` 读取激活 profile，不再只能 builder 硬传。
- 格式：先做 JSON / properties（零新依赖），YAML 用 feature 门控（`serde_yaml`）。
- 配置目录发现：`./conf/app.*` + `spring.app.config.dir`，保留 `application.toml` 兼容。
- `spring.config.import` 支持一层导入（复用 `Config::merge_file`）。

**涉及文件**：`crates/spring-core/src/config.rs`（整体）、`app.rs:146`（`load_config`）、`crates/spring-core/Cargo.toml`。

**验收**：单一测试覆盖 5 层优先级；多 profile 顺序覆盖；`spring.config.import` 一层生效、嵌套导入被忽略。

#### P2-4 Banner 与日志（S）— Banner ✅，日志（tracing）已收编进 M7（见 §4 P4 既有项收编）

- `SpringApplication::banner(str)`，`spring.banner.enabled=false` 关闭。
- 日志：可选 `tracing` feature，在容器初始化**之前**初始化；EventBus 事件同时桥接到 `tracing`（doc 03 要求日志先于容器，因为容器启动过程本身要打日志）。

**验收**：`RUST_LOG=info` 生效；未启用 feature 时行为与当前一致、零额外依赖。

---

### P3：可观测性与长尾

#### P3-1 编译期装配报告（M，优于 Go-Spring 的运行期日志） ✅

`cargo spring generate --report src/generated/wiring.md` 输出：每个 Bean 的候选集、选中者、选择原因（唯一候选 / `primary` / 显式名 / 唯一 trait 实现）、被条件剔除的原因、依赖边、用到的配置键。

优势是**不需要重放现场**——装配决策在构建期就固化了。Dashboard 增加 `/api/wiring` 读取同一份数据（源自 `beans.json`）。

**涉及文件**：`crates/spring-codegen/src/resolve.rs`（记录决策）、新增 `report.rs`、`crates/cargo-spring/src/main.rs`（CLI 参数）。

**验收**：报告可读且覆盖全部 Bean；测试断言格式稳定。

#### P3-2 结构化事件字段（S）— ✅ 已于 M8 完成（见 §4 P5 与 M8 落地结果）

`BeanEvent` 增加 `owner` / `candidates` / `selected` 等可选字段，Dashboard 支持"为什么选中这个 Bean"筛选。

#### P3-3 动态配置 `Dync[T]`（L，建议最后评估）

Rust 的借用模型与多线程一致性问题使其成本远高于 Go。先确认真实需求再决定是否实现。

---

### P4：异步收尾与 Web 生产化（M7）

M6 完成了 tokio 适配的主干（共享 runtime、async Bean/钩子、`AsyncRunner`/`AsyncServer`、异步 handler）。M7 处理 M6 明确留作后续的缺口，并把 Web 层推向生产可用。

#### P4-1 AsyncMiddleware 与异步中间件链（M）

- 现状：sync middleware 包 async handler 时，适配器把整条路由放进 `spawn_blocking` 并用 `async_rt::block_on` 桥接 async tail（`RouteDef::execute` 的混合路径）——语义正确但多一次线程切换。
- 方案：新增 `#[async_trait] trait AsyncMiddleware { async fn process(&self, request, next: AsyncNext) -> SpringResult<Response> }`；`RouteDef` 的中间件条目升级为 `enum MiddlewareLayer { Sync(..), Async(..) }`；`execute_async` 组合异步链原生 await，混合链语义：sync 层包裹 async 下游时桥接、async 层原生 await。路由注解 `middleware = "a,b"` 按 Bean 实现的 trait 自动分派到对应层；`E0434` 扩展为两个 trait 均可满足。
- 涉及文件：`crates/spring-web/src/middleware.rs`、`route.rs`、`crates/spring-codegen/src/resolve.rs`（中间件 Bean 解析与产物）、`crates/spring-web-axum/src/server.rs`（分派简化）。
- 验收：async handler + async middleware 全链路无 `spawn_blocking`（可用耗时基准对比桥接路径）；codegen 测试断言混合链产物；同步中间件既有行为不变。

#### P4-2 `#[bean]` 支持 lifecycle trait object 返回（S）

- 现状：`#[bean]` 禁止 trait object 返回（E0411），async Server/Runner 只能以 stereotype 结构体声明，第三方 server bean（如 gRPC）无法经 `#[bean(server)]` 导出。
- 方案：E0411 增加白名单——返回类型路径为 `Arc<dyn Server>` / `Arc<dyn AsyncServer>` / `Arc<dyn Runner>` / `Arc<dyn AsyncRunner>`（含 `spring::` 前缀）时放行；生成器按返回类型直接产出 caster（trait object 已在 `Arc<dyn ...>` 形态存储，downcast 后按需包适配器）。
- 涉及文件：`crates/spring-codegen/src/ast.rs`（E0411 校验与类型记录）、`emit.rs`（caster 分派）。
- 验收：codegen 测试覆盖 `#[bean] async fn grpc() -> SpringResult<Arc<dyn AsyncServer>>` 产出适配器 caster；普通 trait object 返回仍报 E0411。

#### P4-3 优雅关停阶段化与 drain 超时预算（M）

- 现状：`shutdown_timeout()` 只约束等待 server 线程结束；axum graceful drain 无上限，单个 server 卡死会拖住全部关停流程。
- 方案：`Server` / `AsyncServer` 增加默认方法 `fn drain_timeout(&self) -> Option<Duration> { None }`（或 builder 级 `drain_timeout(Duration)` 兜底）；`StartedApplication::shutdown` 重排为显式阶段：cancel → 逐个 `stop()` → drain 等待（每 server 独立超时，超时记 `shutdown_timeout` 事件并放弃该线程）→ join → 逆序销毁。async server 内部用 `ctx.wait_timeout_async(drain)` 感知预算。
- 涉及文件：`crates/spring-core/src/lifecycle.rs`、`app.rs`、`crates/spring-web-axum/src/server.rs`。
- 验收：集成测试注入一个不退出的 server，验证超时后其余 server 正常就绪关停、销毁流程按序完成、事件流有超时记录。

#### P4-4 错误 → HTTP 统一映射（S）

- 现状：handler 返回 `Err` 一律转 500 JSON（`{"error": ...}`）。
- 方案：`spring-web` 增加 `trait ErrorEncoder { fn encode(&self, error: &SpringError) -> Response }`；适配器构造时从容器解析 `Option<Arc<dyn ErrorEncoder>>`（按类型唯一候选），缺省保持 500 JSON 行为。这是 Spring `@ExceptionHandler` 的编译期对应物。
- 验收：web-demo 注入自定义 encoder 演示 `NotFound` → 404、校验错误 → 422；缺省行为不变（回归现有测试）。

#### P4-5 流式响应（M）

- 现状：`Response.body: Vec<u8>` 全量缓冲，SSE / 大文件传输不适用。
- 方案：`spring-web` 定义中性流抽象（如 `Response::stream(Pin<Box<dyn Stream<Item = Result<Bytes, ...>> + Send>>)` 或独立 `StreamingResponse`）；`RouteDef` 允许 async handler 返回流式变体；axum 适配器直通 `Body::from_stream`。仅 async 路由支持，同步 handler 维持缓冲模型。
- 验收：web-demo 增加 SSE 示例路由；测试验证分块顺序、客户端断开与关停时的流中断。

#### P4-6 请求上下文传递（M）

- 现状：middleware 与 handler 之间只能靠 header / path param 传 request id、身份等信息。
- 方案：`Request` 增加 `extensions` 存储（`HashMap<TypeId, Box<dyn Any + Send + Sync>>` + typed `set_extension` / `extension::<T>()`）；适配器与 middleware 在进入 handler 前填充；handler 读取，无需改路由签名校验。
- 验收：web-demo 中 auth middleware 注入 `CurrentUser` extension，handler 读取并进响应；既有 handler 签名与生成代码不变。

#### P4-7 测试与工具补齐（S）

- `TestContext::builder()` 支持注册 async runner/server（内部走适配器），`#[tokio::test]` 可直接验证异步 Bean 行为，无需手工构造 `BeanDefinition`；
- README「异步支持」章节补 `#[tokio::test]` + `TestContext` 模板。

**既有项收编**：P1-2 `Lazy<T>`（实现采用 `std::sync::OnceLock`：填充同步完成于 refresh 末尾，跨 `.await` 读取无需额外原语）与 P2-4 的 tracing 日志部分已随 M7 一并实施。YAML 配置与 `spring.profiles.active` 自动驱动仍留待后续里程碑。

**建议实施顺序**：P4-2 → P4-1 → P4-3（M6 收尾）→ P4-4 → P4-6 → P4-5（Web 生产化）→ P4-7 → P1-2 / P2-4。

**验收汇总**：async 链路全速化（无桥接开销）；故障注入下关停按时完成；错误映射与请求上下文有 demo + 测试；全程回归 `cargo test --workspace` 与 web-demo curl 场景；现有示例重新生成零 diff。

**M7 落地结果**：

- `spring-web` 新增 `AsyncMiddleware` / `AsyncNext`，`RouteDef` 中间件升级为 `MiddlewareLayer { Sync, Async }`；async handler + 全异步链在事件循环原生 await，混合链回退阻塞池。codegen 按中间件 Bean 实现的 trait 自动分派 `.with_middleware` / `.with_async_middleware`。
- `#[bean]` 支持 lifecycle trait object 返回（`Arc<dyn Server>` / `AsyncServer` / `Runner` / `AsyncRunner` 白名单，其余仍 `E0411`）。实例以 sized 包装 `Arc<Arc<dyn T>>` 存储（`Any` downcast 要求 `Sized`），caster 解包并按需包适配器；注入表达式与访问器同形。
- 优雅关停阶段化：`Server`/`AsyncServer::drain_timeout()` + builder 级 `drain_timeout()` 兜底；shutdown 重排为 cancel → 逐个 stop → 每 Server 独立 drain 等待（超时记 `shutdown_timeout` 事件并放弃该线程）→ join → 逆序销毁。axum 适配器在预算到期后强制断开，`HttpServerProperties` 增加 `spring.http.server.drain-timeout-ms`。
- `spring_web::ErrorEncoder`：以 `Option<Arc<dyn ErrorEncoder>>` 注入 server starter；缺省保持 500 JSON。
- `Request` 扩展存储（`set_extension` / `extension::<T>()` / `with_extension` / `remove_extension`），中间件 → handler 请求级数据传递不改签名；Clone 共享扩展值。
- 流式响应：`Response::stream(status, BodyStream)`（`Stream<Item = SpringResult<Vec<u8>>>`），仅 async 路由；axum 直通 `Body::from_stream`。集成测试覆盖分块顺序、客户端断开与 drain 预算内的关停中断。
- `TestContext::builder()` 支持 `runner` / `async_runner` / `server` / `async_server`（内部走适配器），`TestContext::run_runners()` 执行 runner 阶段；`#[tokio::test(flavor = "multi_thread")]` 模板入 README。
- `spring::Lazy<T>`（新增 `lazy.rs`）：注入点 `Lazy<dyn Trait>` / `Lazy<Struct>`，生成代码以 `ctx.defer_fill` 登记填充步骤，refresh 末尾统一执行；lazy 边不进创建图（`Bean.lazy_dependencies`），全 lazy 环不再报 `E0230`；prototype 上的 lazy 注入报 `E0215`。hello-spring 新增 A↔B 双向 lazy 示例并在 runner 阶段校验装配。
- `tracing` feature（`spring-core` 可选依赖，`spring` 透传）：`logging_from_env()` 在容器初始化前安装 `RUST_LOG` subscriber；EventBus 事件镜像到 tracing（`*_failed` → error、`shutdown_timeout` → warn，其余 info）。未启用时零额外依赖、行为不变。

---

### P5：配置与可观测性收尾（M8）— ✅ 已完成

P2（配置体系）与 P3（可观测性）章节的三个遗留小项一次收尾。全部为 S 级，互相独立；完成后 P2 / P3 章节关闭，计划主干只剩 §5 的"不跟进"与异步 AOP（留作 M9 候选，动手前先出设计文档）。落地结果见「实施进度」的 M8 块。

#### P5-1 P3-2 结构化事件字段与 `/api/wiring`（S）

- 现状：`BeanEvent` 只有 `kind` / `bean` / `message` 等通用字段；装配决策固化在构建期产物 `beans.json` 里，运行期 Dashboard 无法回答"为什么选中这个 Bean"。M7 已把 `WiringDecision` 结构化（`owner` / `site` / `requested` / `candidates` / `selected` / `reason`），但只进了报告，没进运行时。
- 方案：
  - `BeanDefinition` 增加 `wiring: Vec<WiringInfo>` 元数据（`WiringInfo` 与 `WiringDecision` 同形），`emit.rs` 从 resolve 的决策表直接产出到定义 builder（对齐现有 `AdviceInfo` 的进法）；库 Bean 经 `beans.json` 导出时带上自己的 wiring。
  - `BeanEvent` 增加 `owner: Option<String>`、`candidates: Vec<String>`、`selected: Vec<String>` 可选字段（serde `skip_serializing_if` 保持旧载荷形状）；`bean_created` 事件从定义的 wiring 填充，tracing 桥接透传。
  - Dashboard 新增 `GET /api/wiring` 返回全部决策；`/api/beans` 每条目附 wiring 摘要。
- 涉及文件：`crates/spring-core/src/bean.rs`（`WiringInfo` + builder）、`event.rs`（字段）、`dashboard.rs`（端点）、`crates/spring-codegen/src/{emit,resolve,metadata}.rs`（产出与导出）。
- 验收：codegen 测试断言定义携带 wiring 元数据；dashboard 集成测试 `curl /api/wiring` 看到候选集与原因；事件流断言 `bean_created` 带 `selected`。

#### P5-2 YAML 配置支持（S）

- 现状：`Config::merge_file` / `load_dir` 只认 `.toml` / `.json` / `.properties`；`application.yaml` 与 `conf/app.yaml` 被忽略。D2 目标（yaml）是配置体系最后一块。
- 方案：workspace 增加 `serde_yaml = "0.9"`；`spring-core` 增加 `yaml` feature（默认关，透传 `spring = { features = ["yaml", "tracing"] }`）。启用后 `merge_file` 识别 `.yaml` / `.yml`，`load_dir` 的格式探测列表动态加入 YAML；未启用时遇到 YAML 文件报带指引的错误（"YAML support requires the `spring` `yaml` feature"），而不是静默跳过。示例默认不启用，README「配置」章节补说明。
- 涉及文件：`Cargo.toml`（workspace 依赖）、`crates/spring-core/{Cargo.toml,src/config.rs}`、`crates/spring/Cargo.toml`（透传 feature）、`app.rs`（Convention 回退列表）。
- 验收：feature 开启后 `conf/app.yaml` + `app-dev.yaml` 分层覆盖测试通过；未开启时错误信息含指引；默认构建零新依赖（`cargo metadata` 核对）。

#### P5-3 `spring.profiles.active` 自动驱动（S）

- 现状：激活 profile 只能由 builder `profiles()` / `profile()` 硬传；配置文件里写 `spring.profiles.active = "dev"` 不生效，`on_profile` 条件与 profile 文件名都不响应。与 Spring 语义（配置声明 profile）不一致。
- 方案：`SpringApplication::load_config` 改两遍加载——第一遍读基础层（`property()` 默认、基础文件、`spring.config.import`），取出 `spring.profiles.active`（逗号分隔）；与 builder 传入的 profiles 合并（builder 优先，仅追加缺失项），第二遍按合并后的 profile 集加载 `app-{profile}.*` 与 profile 层覆盖，最后 env / CLI 层不变。`SPRING_SPRING__PROFILES__ACTIVE` 环境变量因 env 层在最后而天然生效于条件求值，但不回溯 profile 文件加载（文档说明这一边界：配置层声明的 profile 才会驱动 profile 文件）。
- 涉及文件：`crates/spring-core/src/app.rs`（`load_config` 重排）、`config.rs`（如需 `take_raw` 读取原始键）。
- 验收：`conf/app.toml` 写 `spring.profiles.active = "dev"` 时 `app-dev.toml` 被加载且 `#[conditional(profile = "dev")]` Bean 注册（集成测试）；builder `profiles()` 仍优先；`dev`/`prod` 现有行为不变（回归 hello-spring 双 profile 场景）。

**建议实施顺序**：P5-2 → P5-3（同一子系统 `load_config`/`config.rs`，连续做省一次上下文切换）→ P5-1（独立，碰 codegen 与 Dashboard）。

**验收汇总**：三项各自带 feature/集成测试；全程回归 `cargo test --workspace`、示例重新生成零 diff、`cargo clippy --workspace --all-targets` 无警告；P2 / P3 章节在计划表中全部关闭。

**M9 候选（不进本期）**：~~异步 AOP~~ 已排期为 M9 并完成（见 §4 P6）。生态延伸项与工程收尾项已归入 §4 P7（M10）备查；CI 建设明确暂缓。

---

### P6：异步 AOP（M9，设计文档）

M7 落地后主干剩余的最大能力缺口：AOP 仅支持同步 trait 方法与同步通知（async 通知 `E0030`、含 async 方法的 trait `W0004`）。本节是实施前的设计文档，按既定流程"先出设计文档再排期"。

#### 现状与约束

- 同步代理：生成的 `XxxProxy { target: Arc<Struct>, chain: AdviceChain }`；被通知方法把目标调用包进 `__spring_next` 闭包（返回 `SpringResult<BoxedValue>`，`BoxedValue = Box<dyn Any + Send + Sync>`），`AdviceChain::invoke` 按 order 排序后围绕它执行匹配的通知；`#[around]` 收到 `ProceedingJoinPoint::proceed()`（一次性守卫）。被通知方法必须返回 `SpringResult<T>`（E0201/E0202），错误可穿透通知链。
- 通知实现：每个通知方法生成一个 adapter 结构（`Arc<Aspect>` + pointcut + order），按 kind 调用 aspect 方法；pointcut 匹配在 resolve 期静态完成（`plan_aop` 记录 `advised_methods`），运行期 `matches()` 再过滤一次。
- 异步 trait 的事实标准是 `#[async_trait]`（编译期脱糖为 `fn -> Pin<Box<dyn Future + Send>>`，dyn-safe）。原生 RPITIT `async fn` trait 不是 dyn-safe，`Arc<dyn Trait>` 注入点在生成代码里根本无法编译——代理器必须区分两者。

#### 设计

**运行时（`spring-core/src/aop.rs`）**：与同步侧完全对称的一套异步类型，复用 `AdviceKind` / `JoinPoint` / `pointcut_matches` / `downcast`：

- `AsyncProceedFn<'a> = dyn Fn() -> BoxFuture<'a, SpringResult<BoxedValue>> + 'a`（`BoxFuture` 复用 `async_rt`）。
- `trait AsyncAdvice`：元数据方法与 `Advice` 相同；`invoke(&self, jp, next) -> BoxFuture<'_, SpringResult<BoxedValue>>`。
- `AsyncAdviceChain::invoke<'a>(&'a self, jp, target) -> BoxFuture<'a, SpringResult<BoxedValue>>`：先按 `matches()` 预过滤成 `Vec<Arc<dyn AsyncAdvice>>`，每层递归把剩余通知 `VecDeque` clone（Arc 克隆，链深即次数，通知数量级极小）交给 `next` 闭包持有——返回的 future 不借用 `invoke` 的栈帧。
- `AsyncProceedingJoinPoint`：`proceed_async()` 一次性守卫用 `AtomicBool`（`&self` 跨 await）。

**通知/方法的异步性配对（静态、精确）**：`plan_aop` 已静态知道每个 (advice, 目标方法) 匹配对，因此按目标方法的执行通道划分：同步方法走同步链、异步方法走异步链；同步性不匹配的配对直接报 `E0034`（如"sync advice `x` matches async method `y.z`"），不做 `block_on` 桥接——避免在 tokio worker 上 park、current-thread runtime 上 panic 的footgun。写一份异步通知就应该有对应的同步/异步变体（Spring 生态同样按目标拆分）。

**trait 可代理性（`ast.rs`）**：`unsupported_trait_method` 删除 blanket 的"method is async"拒绝；trait 级检查接管——含 `async fn` 的 trait 必须带 `#[async_trait]`（否则 unsupported："is async but the trait is not marked `#[async_trait]`"，覆盖原生 RPITIT 场景），`#[async_trait(?Send)]` 仍不支持（生成代码要求 Send future）。`TraitMethod` 记录 `is_async`。通知侧 `E0030` 改为：允许 `async fn` 通知，`AdviceMethod` / `AdvicePlan` 记录 `is_async`；E0204 的首参校验按异步性要求 `AsyncProceedingJoinPoint`（around）或 `JoinPoint`（其余，异步通知的 before/after 也是同步签名收 `&JoinPoint`）。

**代理生成（`emit.rs`）**：

- Proxy 结构体加 `async_chain: ::spring::aop::AsyncAdviceChain` 字段（无异步通知时为空链，零成本）；factory 分别装配 `Vec<Arc<dyn Advice>>` 与 `Vec<Arc<dyn AsyncAdvice>>`。
- 含 async 方法的 trait 的 `impl Trait for Proxy` 挂 `#[::spring::async_trait]`（`spring-core` 重新导出 `pub use async_trait::async_trait`；同步方法在 `#[async_trait]` impl 里原样保留，与该宏行为一致）。
- 被通知的 async 方法：`__spring_next` 闭包返回 `BoxFuture<'_, SpringResult<BoxedValue>>`（`Box::pin(async move { <Struct as Trait>::method(self.target.as_ref(), …).await; Ok(Box::new(value)) })`），`self.async_chain.invoke(&jp, &next).await` 后 downcast `SpringResult<T>`——全部借用都活在未来被 await 的方法体内，所有权闭合。
- 未被通知的 async 方法：`#[async_trait]` 下的直通 `…method(…).await`。
- 通知 adapter 按 `is_async` 二选一：异步通知实现 `AsyncAdvice`，invoke 体把同步的五种 kind 语义 `async move` 化（Around 收 `AsyncProceedingJoinPoint`），仍返回 `SpringResult<BoxedValue>`。

**涉及文件**：`crates/spring-core/src/aop.rs`（异步链 + `pub use async_trait::async_trait`）、`crates/spring-codegen/src/{ast,resolve,emit}.rs`、`crates/spring-core/src/lib.rs`（导出）。

**验收**：codegen 测试覆盖——async `#[around]` 通知 + `#[async_trait]` trait 生成 `#[::spring::async_trait]` 代理与 `AsyncAdviceChain` 装配、E0034 配对错误、无 `#[async_trait]` 的 async trait 仍报 W0004/E0200 路径、`E0030` 旧测试翻转为允许；运行时测试 `crates/spring-core/tests/async_runtime.rs` 增加 async 通知链端到端（`#[tokio::test]` 内 build+refresh+调用代理验证 around 改写返回值与 before 计数）；web-demo 为 `AsyncUserRepo.find_delayed` 加异步计时 aspect 并在 `/async/users/{id}` 上验证响应头；全程 `cargo test --workspace`、clippy 零警告、示例重新生成零 diff。

---

### P7：工程与生态收尾（M10，✅ 已完成）

M1–M9 主干计划全部关闭后的收尾阶段。条目互相独立，多为 S/M 级；**CI 暂不建设**（明确排除项）。除 P7-5（M10 产出设计文档，见下）外均已随 M10 落地；生态延伸项（P7-8）仍按需单独立项。落地结果见「实施进度」的 M10 块。

#### P7-1 分支地图收敛（S，chore）

- 现状：master 停在早期（`1ef7945 spring-rust user interface`），九个里程碑的成果分散在 m1–m9 分支上；远程同样只有零散分支。
- 方案：按里程碑顺序把 m9（含 m6/m8 历史）合并或快进到 master，删除已合并的本地与远程分支，README 不需要改动（分支地图只在 git 侧）。合并后以 master 为唯一主干，后续里程碑从 master 拉分支。
- 验收：master 包含 M1–M9 全部成果并通过 `cargo test --workspace`；`git branch --merged` 后清理无遗留。

#### P7-2 Dashboard wiring 视图（M）

- 现状：M8 已提供 `GET /api/wiring`（全部决策）与 `/api/beans` 每条目的 `wiring` 摘要，但控制台 HTML（`dashboard/index.html`）没有对应视图，运行期回答"为什么选中这个 Bean"只能靠 curl。
- 方案：控制台新增"装配决策"面板：左侧 Bean 列表选中后展示该 Bean 的注入点表格（owner / site / requested / candidates / selected / reason），另有全局决策列表视图；数据全部来自现有 API，不新增后端端点。`crates/spring-core/tests/dashboard.rs` 已覆盖 API，前端为纯静态 HTML/JS。
- 涉及文件：`crates/spring-core/src/dashboard/index.html`。
- 验收：控制台可见每个 Bean 的候选集与选择原因，与 `--report` 产物一致；`/api/wiring` 未启用 wiring 的 Bean 显示空态。

#### P7-3 `AdviceInfo` 标注 async（S）

- 现状：`AdviceInfo { kind, method, pointcut, order }` 不含异步性，Dashboard 切面视图与 beans.json 无法区分同步/异步通知（M9 之后两者语义不同：走不同的通知链）。
- 方案：`AdviceInfo` 增加 `is_async: bool`（serde 默认字段，保持旧消费者兼容）；`emit.rs` 的 advice_metadata 处从 `advice.is_async` 填充。随字段变更全部示例重新生成。
- 涉及文件：`crates/spring-core/src/bean.rs`、`crates/spring-codegen/src/emit.rs`、`dashboard.rs`（aspects 视图）。
- 验收：codegen 测试断言 `AdviceInfo { is_async: true }` 出现在异步通知的定义里；Dashboard `/api/aspects` 显示 async 标记；示例重新生成零意外 diff。

#### P7-4 代理产物的编译级集成测试（M）

- 现状：codegen 测试只断言生成代码的 token 文本；AOP 代理（同步与异步）能否编译、行为是否正确，目前靠手工跑 hello-spring / web-demo 冒烟。生成的代理无法在 `spring-core` 测试内手工构造（工厂与代理类型都是生成物），存在回归盲区。
- 方案：新增集成测试（如 `crates/spring-codegen/tests/compile_proxy.rs` 或独立 fixture crate）：用 `project()` 写入一组覆盖面固定的源码（同步 around、异步 around、E0034 拒绝、`#[bean]`、`Lazy<T>`、集合注入），运行 `cargo spring generate` 后对该 fixture 执行 `cargo check`（fixture 复用 workspace 的 `spring` path 依赖），断言编译成功；错误类 fixture 断言 `cargo spring check` 的诊断码。作为普通 `#[test]` 运行（依赖本机 toolchain，与现有 `cargo spring` CLI 测试同一前提）。
- 验收：CI/本地一条命令覆盖"生成 → 可编译"；异步代理签名限定（`Duration` 类外部类型）有回归用例；测试耗时控制在可接受范围（单 fixture、`cargo check` 增量）。

#### P7-5 AOP 跨 crate 代理（L，✅ 已随 M11 完成）

- 现状：AOP 只匹配**本地 trait**；应用 aspect 无法织入库导出的 Bean（库必须自己生成代理），README 已声明该取舍。随着 greeting-lib 这类库场景增多，"应用侧统一追加日志/计量"成为真实需求。本节是 M10 产出的设计文档，**2026-12-17 评审通过：采用方案 A**；实施排期待后续里程碑。

> **使用定位（评审结论，随实现落地进 README）**：跨 crate AOP 是**能力补齐，不是推荐用法，尽量少用**。优先级：库自带 aspect（库声明自己的通知）＞ 应用本地 trait 的 AOP ＞ 跨库 AOP。只有"无法改造库、又需要在应用侧统一追加日志/计量"的场景才考虑跨库 AOP；它引入双层代理、schema 版本耦合与跨 crate 生成顺序约束，每用一个都应在代码注释或文档中写明理由。

##### 现状与约束

- `plan_aop` 只遍历本地 `model.traits`（`resolve.rs`）；imported trait 只有 `{name, path, proxy_supported}` 三个字段（`imports.rs`），没有方法签名——E0034 / E0201 / E0202 / E0204 的配对校验与签名限定（`rewrite_known_types`）对库 trait 全部无从执行。
- 库导出的被代理 Bean：`effective_path = "{module}::XxxProxy"`，代理在**库 crate 生成**并已织入库本地通知；应用的通知完全命中不了它。
- 应用 `definitions()` 以 `definitions.extend(lib::generated::definitions())` **全量平铺**导入（`emit.rs`）；容器按 Bean 名唯一（`validate_unique_beans`），所以"追加一个同名的应用侧定义"行不通，必须逐 Bean 引入、选择性替换。
- 运行时通知链内联在代理 factory 里（adapter 经 `ctx.require` 拉取 aspect Bean）；跨 crate 后 aspect Bean（应用侧）与代理 factory（库侧）分属两个 crate，库生成期看不到应用 aspect。
- 条件、scope、primary、依赖、config_keys 都在 `BeanDefinition` 上；beans.json 目前不携带条件元数据。

##### 方案对比

**方案 A（✅ 评审通过，采用）：应用侧包装代理（静态双层链）**。库照旧生成"库代理"（含库本地通知）；库为每个 proxied+public Bean 额外生成 pub 的 typed factory（返回 `SpringResult<Arc<dyn 首个可代理 trait>>`）；应用生成器对被应用通知命中的 imported Bean 生成**同名替换定义**：factory 先调库 typed factory 拿到库代理（inner），再包一层应用生成的包装代理 `XxxAppProxy { inner, chain, async_chain }`（trait impl 按 schema 2 的方法签名元数据生成）。链序明确：应用通知（外层）→ proceed → 库通知（内层）→ 目标。
- 优点：不引入任何运行时 API，仍是"运行时只执行生成的工厂函数"；链顺序确定；库代理类型不必跨 crate 可见（typed factory 以 trait object 返回，生成代码内构造 trait object 不受 E0411 约束——那只校验 `#[bean]` 用户方法）。
- 缺点：多一层 Arc 跳转；包装代理的 trait impl 在每个应用 crate 重复生成（来源同一份元数据，语义一致）。

**方案 B（否决）：运行时通知注册表**。库 factory 生成 `ctx.matched_advices(...)`，应用通知在容器构建期注册进全局表。否决理由：把"哪些通知织入哪个方法"从生成期挪到运行期（动态 AOP 匹配），违背"没有运行时动态发现"的项目原则；aspect Bean 的创建顺序依赖无法静态声明；Dashboard 与 wiring 报告失去装配决策的静态来源。

##### 设计

**schema 2（`metadata.rs` / `imports.rs`）**：

- 顶层 `"schema": 2`；bean 的 trait 条目新增 `methods`：`[{ "name", "params": ["std::time::Duration", …], "result": "String", "is_async": false }]`——参数是库侧 rewrite 后的**绝对路径类型字符串**（`&self` 不含在内），`result` 是 `SpringResult<T>` 的 `T`；`proxy_supported: false` 的 trait 省略 methods。
- 顶层新增 `definition_builders`：逐 Bean 的 pub 定义函数路径列表（`["generated::__spring_definition_0", …]`）——应用侧才能"逐个引入、替换其一"；`definitions_path` 保留供 schema 1 兼容。
- proxied+public Bean 新增 `typed_factory`：库生成的 pub fn，内部构造库代理并按首个可代理 trait 以 `SpringResult<Arc<dyn Trait>>` 返回。
- 兼容策略：`imports.rs` 同时接受 1 与 2；schema 1（methods 缺失）→ 该库 Bean 不参与跨 crate AOP（注入行为不变），应用 advice 命中其 trait 时报 **`E0240`**（"library `x` metadata predates trait signatures (schema 1); regenerate it with cargo-spring to advise imported beans"）。
- 条件：第一切片不支持——带 `#[conditional]` 的库 Bean 被应用通知命中 → **`E0241`**（"conditional imported beans cannot be advised yet"）；内置条件的 JSON 重建留作后续切片。

**应用侧匹配（`resolve.rs` `plan_aop`）**：

- 为 imported trait 构建**影子方法表**（不进 `model.traits`——本地 trait 永远优先，避免同名劫持）：trait 名 → 方法签名（含 is_async、`SpringResult` 内型）。pointcut 匹配维度不变：Bean 名、struct 名、trait 名、方法名（crate alias 不参与，与注入名空间一致）。
- 配对校验复用现有错误码：E0034（异步性）、E0201 / E0202（返回值）、E0204（通知签名）、E0200（proxy_supported=false）；新增 E0240（schema 1 无签名）、E0241（条件 Bean）。
- 命中结果写入跨 crate 分表（`advised_methods` 的 imported 分册）与 `WiringDecision` / `AdviceInfo`（owner 为库 Bean 名，Dashboard wiring 视图与 beans.json 自然覆盖）。

**生成（`emit.rs` / `metadata.rs`）**：

- 库侧：对 proxied+public Bean 生成 `pub fn __spring_typed_factory_N(ctx) -> SpringResult<Arc<dyn Trait>>`（复用现有 factory 体，尾部 `Ok(proxy as Arc<dyn Trait>)`）；schema 写 2。
- 应用侧 `definitions()` 组装从"全量 extend"改为"逐 Bean push"：schema 2 库逐 `definition_builders` 引入；被通知的 Bean 跳过库版本，push 应用生成的替换定义 `__spring_imported_definition_<alias>_<bean>`：`dependencies` = 库定义依赖 ∪ 匹配的 aspect Bean 名（保证 aspect 先建），scope / lazy / primary / type_name / config_keys 取自 beans.json，`effective_type_name` = 应用包装代理名。
- 替换 factory：`let inner = ::<alias>::generated::__spring_typed_factory_N(ctx)?;` + 应用通知 adapter（与本地代理同一套 sync/async 双链模板，含 `deferred_call_args` 的 clone 语义）+ `AppProxy { inner, chain, async_chain }`；trait impl 方法体为 `self.inner.method(...)` 直通（async 走 `.await`，`#[::spring::async_trait]` 规则与本地一致）。
- 注入点：被通知 imported Bean 对 `Arc<dyn Trait>` 注入不变（effective 换成应用包装代理）；按具体类型注入（`Arc<lib::LibImpl>`）→ 生成期报错并说明（与本地 AOP "代理后只能按 trait 注入"一致，复用 E0211 语义）。
- 签名限定：影子方法表在库侧已绝对化，应用侧包装代理直接 `syn::parse_str` 元数据字符串还原类型，不经应用 use 导入表。

##### 分期

1. **切片 1（最小验收）**：同步通知 + 单 trait、无条件、proxied 库 Bean；schema 2 全量落地；单 workspace fixture（compile_proxy.rs 同款）"生成 → 可编译 → 运行行为与本地 AOP 一致"。
2. **切片 2**：异步通知（`#[async_trait]` 库 trait + async 应用通知，复用 is_async 与双链）；E0240 / E0241 与多 trait Bean 的边界诊断。
3. **切片 3（可选）**：条件透传（内置条件 JSON 重建）；`greeting-lib` 示例改造与 README AOP 章节更新（含「尽量少用跨库 AOP」的使用指引）。

**涉及文件**：`crates/spring-codegen/src/{metadata,imports,resolve,emit}.rs`、`crates/spring-codegen/src/diagnostic.rs`（E0240 / E0241）、示例与测试（compile_proxy 增加跨 crate fixture）；CLI 无接口变化（库先 generate 的顺序约束文档化）。

**验收（切片 1）**：单 workspace 内"应用通知 + 库 Bean"可生成、可编译、运行行为与本地 AOP 一致（around 改写、before 计数、错误穿透）；旧 schema 1 库 + 应用通知 → E0240；不命中跨 crate 通知时，生成代码与 beans.json 除 schema 版本号外零 diff；codegen 与 compile_proxy 双层测试覆盖。

##### 实施落地修正（M11 规划评审，2026-12-17）

实施前核对代码时发现四处与上文设计的偏差，已按以下口径修正（随 M11 落地）：

1. **诊断码改用 E0312 / E0313**：上文预留的 E0240 / E0241 实际已被占用（`resolve.rs` `validate_accessor_names` 的 accessor 名冲突与代理类型名冲突）。新码落 E03xx imports 语义域：**E0312** = 应用通知命中 schema 1 库 Bean（库元数据早于 trait 方法签名，提示重新生成库）；**E0313** = 应用通知命中多可代理 trait 的库 Bean（暂不支持，待后续切片透传全部 trait）。条件透传随切片 3 落地后，上文「条件库 Bean 拒绝（原 E0241）」不再需要——条件元数据随 schema 2 导出并在替换定义里重建。
2. **typed factory 生成范围改为「所有 public + 可代理」**：上文写 "proxied+public"，但按评审定位，跨库 AOP 的主场景恰是「库没有任何 aspect、应用侧统一追加日志/计量」——只给被库通知过（`proxied=true`）的 Bean 生成会使主场景不可用。凡 public 且 `proxy_supported=true` 的库 Bean 均生成 typed factory；`inner` 为未代理实例或库代理，应用通知均可用。
3. **typed factory 返回 `SpringResult<Arc<dyn Any + Send + Sync>>`**（上文写 `Arc<dyn Trait>`）：`#[pre_destroy]` 钩子以 erased 形态（`BeanInstance = Arc<dyn Any + Send + Sync>`）传递才能跨 crate 调用库侧销毁直通；应用侧按 beans.json 的 `effective_path` downcast 还原具体类型再协变为 `Arc<dyn Trait>`，与容器既有存储约定完全一致。配套新增 **`destroy_fn`**：带 `#[pre_destroy]` 的可代理 public Bean 额外导出 `pub fn __spring_destroy_N(&Arc<dyn Any + Send + Sync>)`（库内 downcast 后调用销毁，可访问 `pub(crate)` 方法），替换定义的 destroy 闭包经包装代理的 `inner_any` 字段转发。
4. **逐 Bean 组装仅在命中时启用**：只有被应用通知命中的库才从 `definitions.extend(lib::definitions())` 切换为按 `definition_builders` 逐 Bean push（命中者替换为应用侧定义）；未命中的库保持 extend——「不命中时生成代码零 diff」的验收因此成立（beans.json 为 schema 版本与增量字段差异；库侧生成物 pub 化与 typed factory 属预期 diff）。

#### P7-6 `serde_yaml` 依赖健康（S）

- 现状：P5-2 选用的 `serde_yaml 0.9` 上游已归档（maintenance mode），功能完整、短期无风险，但长期应避免滞留。
- 方案：README「配置」章节标注现状；评估迁移到维护中的 `serde-yaml-ng`（API 兼容分叉）或 `serde_yml`。由于 YAML 是 feature 门控（`spring = { features = ["yaml"] }`）且只在 `yaml_to_json` 一个函数触达，替换成本被隔离在一处 + Cargo.toml。
- 涉及文件：`Cargo.toml`、`crates/spring-core/Cargo.toml`、`crates/spring-core/src/config.rs`、`README.md`。
- 验收：替换后 `--features yaml` 全量测试通过，分层覆盖测试行为不变；不替换则 README 有明确标注。

#### P7-7 `use` 导入限定的冲突警告（S）

- 现状：M9 的签名限定按"framework > 本地类型 > use 导入"优先级合并，`use` 导入跨文件同名时先到先得、glob / `super::` 不展开。冲突时生成的路径可能取自另一文件的同名导入（当前手工场景未触达，属潜在边界）。
- 方案：`collect_use_imports` 遇到同名不同路径时记录冲突，resolve 末尾输出 `W0202`（"name `X` imported from two paths; generated signatures use the first, qualify the type explicitly to override"），不做静默歧义。
- 涉及文件：`crates/spring-codegen/src/ast.rs`、`resolve.rs`。
- 验收：codegen 测试——两文件同名导入触发 W0202；显式全路径写法不受影响。

#### P7-8 生态延伸项（按需立项，不排期）

维持原计划定位，列出备忘，每个动手前先出独立设计：**gRPC starter 与 WebSocket 已于 M12 落地（见 §4 P8 与「实施进度」M12）**；其余备忘：Dashboard SSE 事件流（`/api/events` 流式化）、每请求 scope（prototype 请求级缓存）、`/metrics` 端点（对接 Prometheus 文本格式）。另有两项**需求拉动**的评估注记：同步 advice 桥接 async 方法的 `block_in_place` 方案（见 P6 的 E0034 取舍，仅在真实需求出现时评估）；`AsyncMiddleware` 之外的异步 Server/Runner Bean `#[bean(server)]` 导出（M6 起挂账）。

---

### P8：生态延伸设计——gRPC starter 与 WebSocket（M12，已落地）

P7-8 备忘中需求最明确的两项，按「动手前先出独立设计」的流程成文。两项互相独立，可分开评审与实施；本节为设计文档，评审通过后再排期。

**共同遵循的现状与约定**

- starter 接线模板已定型：`#[configuration]` + `#[bean(server)]` 工厂（返回 `Arc<具体 Server>` 或 `Arc<dyn AsyncServer>`，后者自动包 `AsyncServerAdapter`）；配置键 `spring.<组件>.*`；`enabled=false` 用 `#[conditional]` 裁 Bean（web-demo 的 `http_server` 即模板）；生命周期 = bean 创建期 bind（端口冲突快速失败）→ Ready 屏障后放流量 → 关停 cancel → stop → drain 预算 → 销毁。
- `Server`/`AsyncServer`（`run(ctx, ready)` + `stop()` + `drain_timeout()`）、`ReadySignal` 屏障与 drain 预算机制均传输无关，直接复用；axum 适配器的「bind 先行 → trigger_and_wait → select 取消 → 预算到期 drop serve future」模式可照搬。
- 现状缺口：`Request.body` 全量缓冲（16MiB 上限）、无请求流语义；`HttpMethod` 无 Upgrade；workspace 无 tonic/prost/WS 依赖（axum 0.8.9 未开 `ws` feature）；codegen 只认识 7 个 HTTP 路由注解。

#### P8-1 gRPC starter（新 crate `crates/spring-grpc`，tonic 栈）

**定位与选型**：gRPC 走 tonic（事实标准：prost 代码生成、四种流式语义、hyper 传输）。**不经过 `spring-web` 的 HTTP 抽象**——Request 缓冲模型与 gRPC 流式天然冲突，tonic 拥有自己的传输，作为独立 Server Bean 与 HTTP 并行（spring-go 参考亦把 gRPC 定位为「`Server` 的另一种承载物」，无 proto 管线约定可循）。依赖隔离照搬 spring-web-axum 模式：新 crate `spring-grpc` 依赖 tonic/prost，不接入的应用零新增依赖（`cargo tree` 核对，与 YAML feature 同一隔离纪律）。

**proto 工作流（方案 A，推荐：proto-first，cargo-spring 不触碰 proto 管线）**：应用自带 `proto/*.proto` 与 `build.rs`（tonic-build 生成 `pb` 模块），服务实现是普通 Bean，经 `#[bean(server)]` 工厂装配：

```rust
#[service(name = "greeterService")]
pub struct GreeterImpl { /* #[inject] / #[value] 照常 */ }

#[tonic::async_trait]
impl pb::greeter_server::Greeter for GreeterImpl {
    async fn say_hello(&self, req: tonic::Request<pb::HelloRequest>) -> Result<pb::HelloReply, tonic::Status> { /* ... */ }
}

#[configuration]
pub(crate) struct GrpcConfig {
    #[value("spring.grpc.server.addr", default = ":50051")]
    pub(crate) addr: String,
    #[value("spring.grpc.server.drain-timeout-ms", default = 500)]
    pub(crate) drain_timeout_ms: u64,
}

impl GrpcConfig {
    #[bean(server)]
    #[conditional(any(
        not(property = "spring.grpc.server.enabled"),
        property = "spring.grpc.server.enabled", value = "true"
    ))]
    pub(crate) fn grpc_server(&self, greeter: Arc<GreeterImpl>) -> SpringResult<Arc<dyn AsyncServer>> {
        Ok(Arc::new(GrpcServer::builder(&self.addr)
            .add_service(pb::greeter_server::GreeterServer::new(greeter))
            .drain_timeout(Duration::from_millis(self.drain_timeout_ms))
            .build()?))
    }
}
```

边界：tonic 服务 trait 是生成物（非本地 trait），**不参与 AOP**；需要通知时在业务 trait 层包一层；流式 RPC（unary / server / client / bidi）由 tonic 在自身传输内完成，框架无感知。

**`GrpcServer`（`spring-grpc`）语义**：`impl AsyncServer`。`run` 在共享 runtime（`async_rt`）上执行 `tonic::transport::Server::builder()...serve_with_shutdown(...)`；同步 `TcpListener::bind` 先行（快速失败）→ bind 成功后 `ready.trigger_and_wait_async()`；关停 = `ctx.cancelled_async()` 或 `stop()` 触发 shutdown 信号，`drain_timeout()` 预算到期放弃 future（照搬 axum 适配器的 select 模式）。配置键：`spring.grpc.server.addr / enabled / drain-timeout-ms`；后续切片加 `timeout-ms`、reflection（tonic-reflection）、health（tonic-health）、keep-alive。

**方案 B（否决，留作后续评估）**：codegen 深度集成——`#[grpc_service]` 注解扫描服务 impl，自动生成 `#[bean(server)]` 工厂与 `## gRPC` 报告章节。否决理由：M12 先落纯库切片（cargo-spring 零改动）；注解糖的样板收益需先用方案 A 量出来再评估（与 P2-2「先评估后抽象」同一纪律）。

**分期**：1） `spring-grpc` crate（GrpcServer + properties；crate 内自带测试 proto 与 build.rs，集成测试起 `:0` 服务、tonic client 调通 unary 与 server-streaming、关停事件序列完整）；2） 可选注解糖（codegen 生成工厂，报告/wiring 覆盖）；3） reflection / health / keep-alive 配置面；另立 `examples/grpc-demo` 示例（与 web-demo 分离，避免给所有 web-demo 构建者引入 tonic）。

**涉及文件**：新增 `crates/spring-grpc`、workspace `Cargo.toml`（tonic/prost workspace 依赖）、`examples/grpc-demo`（切片 1 之外）；codegen 不动。

**验收（切片 1）**：`cargo tree` 默认依赖树零 tonic；集成测试覆盖 unary + server-streaming + Ready 屏障 + drain 关停；`builder().runtime(handle)` 的 `#[tokio::main]` 统一 runtime 场景通过。

#### P8-2 WebSocket（`spring-web` 中立会话抽象 + axum `ws` 适配）

**定位与选型**：WS 与 HTTP **同端口共存**——握手就是 HTTP，复用现有 `webRoutes` Bean 与 axum starter，不另立 starter/端口（独立端口留作后续可选切片）。抽象层加**中立会话协议**，适配层做 upgrade；方案 B「直接透传 axum 原生类型」否决（破坏传输无关原则——该原则是 M7 全部 Web 投入的前提）。

**抽象（`spring-web`，零新增依赖）**：

```rust
pub enum WsMessage { Text(String), Binary(Vec<u8>), Ping(Vec<u8>), Pong(Vec<u8>), Close(Option<u16>) }

#[async_trait]
pub trait WsSession: Send {
    /// `None` = 对端已关闭。
    async fn recv(&mut self) -> Option<SpringResult<WsMessage>>;
    async fn send(&mut self, message: WsMessage) -> SpringResult<()>;
    async fn close(&mut self, code: Option<u16>) -> SpringResult<()>;
}

#[async_trait]
pub trait WsHandler: Send + Sync {
    /// 会话建立后调用,返回即会话结束。`request` 是升级请求的快照
    /// (headers / path / params / extensions 可用,body 为空)。
    async fn handle(&self, session: Box<dyn WsSession>, request: Request) -> SpringResult<()>;
}
```

- `RouteDef` 增加 `RouteKind { Http, Ws }`（线上仍是 GET + Upgrade 头）与构造器 `RouteDef::ws(path, Arc<dyn WsHandler>)`；E0432 查重的 verb 记作 `WS`，同路径 WS 与 GET 直接报重。
- **注解与 codegen**：`#[ws("/path", middleware = "...")]` 只允许 `#[controller]` Bean（否则复用 E0430）、只允许 `async fn`、签名 `(&self, Box<dyn WsSession>, Request) -> SpringResult<()>`（sync 或签名不符按 E0433 同族给新文案；路径校验复用 E0431）。`synthesize_route_table` 注册 `RouteDef::ws`，controller 以 effective（代理）类型注入——**WS handler 参与 AOP**（与路由 handler 同语义）；`## Routes` 报告新增 WS 行。
- **关停语义**：长连接两层退出——handler 自行注入 `Arc<AppContext>` 监听取消（`select!`）；适配器 drain 预算到期强制 drop serve future 兜底（既有机制天然覆盖）。
- **中间件语义**：sync/async 中间件只作用于**握手阶段**（Request→Response 语义成立，短路即拒绝升级）；升级后的逐帧拦截不做，会话内自行处理——文档明确。
- **子协议**：handler 通过返回 header `sec-websocket-protocol` 声明（适配器转给 `WebSocketUpgrade::protocols`）；后续切片细化。

**适配（`spring-web-axum`，feature 门控）**：crate 增加 `ws` feature（默认关，`spring-web-axum = { features = ["ws"] }`，照搬 YAML 门控纪律）；启用后 axum 开 `ws` feature，`serve_route` 识别 `RouteKind::Ws` → `WebSocketUpgrade` 提取 → `on_upgrade` 内包 `AxumWsSession: WsSession` → 调用 handler；未启用而路由表含 WS 路由 → 启动期报指引错误（而非静默跳过）。

**分期**：1） `spring-web` 抽象 + `#[ws]` 注解 + codegen 测试；2） axum 适配 + 集成测试（dev 依赖 tokio-tungstenite 作客户端：echo 收发、中间件短路拒绝升级、对端断开传播、关停预算内收口）；3） web-demo `/ws/chat` 演示 + 子协议 / max-frame 配置面。

**涉及文件**：`crates/spring-web/src/{route.rs,ws.rs(新)}`、`crates/spring-codegen/src/{ast,resolve,emit,report}.rs`、`crates/spring-web-axum/src/{server.rs,ws.rs(新)}` 与其 `Cargo.toml`、web-demo。

**验收（切片 1+2）**：codegen 断言 `#[ws]` 产物与签名诊断；axum 集成测试覆盖握手 / echo / 拒绝 / 断开 / 关停收口；`spring-web` 零新增依赖，默认构建（未开 `ws` feature）行为与现状完全一致；web-demo 手工冒烟。

---

## 5. 明确不跟进的部分

| 项 | 理由 |
|---|---|
| 运行期反射 `getBean` 模型 | 方向相反。Go-Spring 刻意禁止；本项目保留 `Container::get` 仅用于 Dashboard、测试与跨 crate 访问器，应在文档中说明定位 |
| `As[T]` 显式接口导出 | Rust 编译期能证明 `impl Trait for T`，自动扫描 + 编译期校验比显式导出更强，无需照搬 |
| 自动包扫描 | 编译期模型下 `cargo spring generate` 即显式扫描，不存在"`import _` 触达"问题 |
| Root Bean / 按需创建 | 当前"全量 eager + `#[lazy]` 退出"是更简单的取舍，建议文档说明而非改模型 |
| BeanPostProcessor | 超出范围 |
| 全局强制关闭超时 | doc 03 自己承认的设计取舍：默认不设，仅提供可选超时 |
| expr-lang 表达式引擎 | 引入表达式解释器成本过高，用函数条件替代 |

---

## 6. 执行顺序与里程碑

| 里程碑 | 内容 | 产出 |
|---|---|---|
| M1 | P0-1 ~ P0-5 全部 | 启停与生命周期闭环；修掉端口先开放（A5）、`run()` 不阻塞（A7）两处缺陷 |
| M2 | P1-1、P1-3、P1-5 | 低成本高收益的注入与测试能力 |
| M3 | P1-4 `#[bean]` | 打通第三方类型接入 |
| M4 | P2-1 条件装配 | 多环境 / 按需启用的基础（完成后 P2-2 可能不再需要） |
| M5 | P2-3、P2-4、P3-1 | 配置体系与诊断体验 |
| M6 | 异步 tokio 适配（见实施进度 M6 落地结果） | 共享 async runtime、async Bean/钩子、`AsyncRunner`/`AsyncServer`、异步 handler、`AppContext` 异步等待 |
| M7 | P4-1 ~ P4-7（收编 P1-2、P2-4 日志） | ✅ 异步收尾与 Web 生产化：AsyncMiddleware、lifecycle trait object 导出、drain 超时预算、`ErrorEncoder`、流式响应、请求上下文、async 测试工具、`Lazy<T>`、tracing 日志 |
| M8 | P5-1 ~ P5-3（关闭 P3-2） | ✅ 配置与可观测性收尾：结构化事件字段与 `/api/wiring`、YAML 配置（feature 门控）、`spring.profiles.active` 自动驱动；完成后 P2/P3 全部关闭 |
| M9 | P6 异步 AOP | ✅ 异步通知链与 `#[async_trait]` trait 代理（见 §4 P6 设计文档与 M9 落地结果） |
| M10 | P7 工程与生态收尾 | ✅ 分支收敛、wiring 视图、`AdviceInfo.is_async`、编译级集成测试（修复非 `Copy` 参数代理缺陷）、跨 crate AOP 设计文档（§4 P7-5，已评审通过方案 A）、`serde_yaml_ng` 迁移、`W0202`；CI 暂缓（见 §4 P7 与「实施进度」M10 落地结果） |
| M11 | P7-5 跨 crate AOP（三个切片） | ✅ schema 2 元数据、应用侧包装代理（静态双层链）、typed factory / destroy 直通、条件透传、E0312 / E0313 边界诊断、跨 crate 编译级 fixture、hello-spring 端到端示例（见「实施进度」M11 落地结果） |
| M12 | P8 生态延伸 | ✅ 已完成：gRPC starter（`spring-grpc` / tonic）与 WebSocket（中立会话抽象 + axum `ws` 适配），见 §4 P8 与「实施进度」M12 落地结果 |

**关键耦合点**：P2-1 的条件裁剪必须插在 `refresh` 之前，而 P0-3 的 Ready 屏障要求 refresh 之后才开放端口。因此建议 P0 阶段就把 `start()` 重排成显式阶段机，后续 P2-1 只是向 `resolve` 阶段插入一步，不必再改主流程。

**风险**

| 风险 | 缓解 |
|---|---|
| P0-3 引入 Server 线程模型后，`StartedApplication` 的 `Drop` 语义变化，可能影响现有调用方 | `Drop` 中走完整优雅关闭，并加超时兜底；示例与测试同步更新 |
| P1-2 的惰性槽位与 AOP 代理叠加时，代理 Bean 的槽位填充时机需额外验证 | 增加"被代理 Bean + Lazy 字段"的专项测试 |
| P1-4 生成子 Bean 后，跨 crate 元数据（`beans.json`）schema 需升版 | 升 metadata schema 版本，库侧需重新生成（README 已有此约定） |
| P2-1 使"未知依赖"从编译期错误退化为启动期错误 | 保留编译期检查；仅当目标 Bean 带条件时降级为启动期校验，并在报告中标注 |

---

## 7. 附录：关键代码位置

| 主题 | 位置 |
|---|---|
| Bean 定义与工厂 | `crates/spring-core/src/bean.rs:65` |
| 容器创建 / 循环检测 / 关闭 | `crates/spring-core/src/container.rs:240`、`:469` |
| 应用 builder 与启动 | `crates/spring-core/src/app.rs:104` |
| 配置加载与分层 | `crates/spring-core/src/config.rs:59`、`:113` |
| 事件总线 | `crates/spring-core/src/event.rs:8` |
| Dashboard HTTP | `crates/spring-core/src/dashboard.rs:57` |
| 注解扫描 | `crates/spring-codegen/src/ast.rs:249`（`scan`） |
| 依赖解析与循环检测 | `crates/spring-codegen/src/resolve.rs:466`、`:1256` |
| 代码生成 | `crates/spring-codegen/src/emit.rs:10`（`render`）、`:366`（`render_factory`） |
| 元数据导出 | `crates/spring-codegen/src/metadata.rs` |
| CLI | `crates/cargo-spring/src/main.rs` |

**诊断码约定**（按现有占用情况整理）

| 区段 | 归属 | 现有范围 |
|---|---|---|
| `E00xx` | `ast.rs` 扫描与注解校验 | E0001–E0034 |
| `E02xx` | `resolve.rs` 依赖解析 / 装配 / 循环 / 访问器 | E0200–E0207、E0210–E0214、E0220–E0229、E0230、E0240–E0241 |
| `E03xx` | `imports.rs` 跨 crate 元数据导入，及 E0311 库名冲突、E0312/E0313 跨 crate AOP 边界 | E0300–E0313 |
| `W00xx` / `W02xx` | 告警，分别归属 `ast.rs` / `resolve.rs` | W0000–W0006、W0200–W0211 |

新增建议：生命周期与启停用 **`E04xx`**（`E0401` 销毁签名错误、`E0402` runner 签名错误、`E0403` server 签名错误）；启动期条件不满足用 **`E05xx`**。被替换的旧码（如 E0005、E0034）复用原编号，避免用户按码搜索时失效。
