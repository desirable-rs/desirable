# 从 Demo 到生产：用 desirable 7.0 上线一个真实 Rust 服务的实践清单

> 框架不应该替你做业务决策，但它应该替你兜住协议、边界和生命周期。desirable 7.0 把这件事总结成了一份可以直接照着做的上线清单。

很多 Rust Web 框架的示例到 `GET /hello` 就结束了。可真实服务上线前，你还要回答一堆问题：请求体多大算超限？Redis 挂了会话怎么办？滚动发布时长连接怎么断？多副本的限流怎么做？5xx 响应会不会泄漏内部错误？日志能不能把一次请求串起来？

desirable 从 1.x 到 7.0 的大部分迭代，都是在补这些问题的默认答案。下面按一个服务从搭建到上线的顺序，把这些能力串成一条实践路径。仓库里的 [auth-stack 示例](https://github.com/desirable-rs/desirable/tree/main/examples/auth-stack) 是一个可运行的完整参考：PostgreSQL + Redis + 会话、RBAC、JWT、CSRF、限流、优雅关闭和指标都有。

---

## 1. 只启用你需要的 feature

默认构建不包含任何“额外能力”，只有 24 个直接运行时依赖。需要什么再加：

```toml
[dependencies]
desirable = { version = "7", features = ["compression", "websocket", "tls", "multipart", "redis"] }
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
```

可选 feature 与能力对应关系：

| feature | 能力 |
| --- | --- |
| `compression` | gzip 响应压缩（缓冲与流式） |
| `websocket` | WebSocket HTTP/1.1 升级与 HTTP/2 extended CONNECT |
| `tls` | rustls TLS，ALPN 协商 h2 / http/1.1 |
| `multipart` | `multipart/form-data` 流式解析 |
| `redis` | Redis 共享限流存储 |
| `mime-guess` | `ServeDir` 补充 MIME 类型推断 |

按环境使用 feature，锁定依赖，发布时用 `cargo build --locked --release` 构建一个不可变产物。

---

## 2. 让响应和错误有明确语义

7.0 的响应构造器要求显式状态码，不再有“JSON 体里写着 404、HTTP 却返回 200”的捷径。同时，默认错误渲染器只暴露安全文案：

- `Error::with_status(4xx, message)`：显式业务文案原样返回；
- 框架解析错误：简短描述（`bad request`、`request body too large`）；
- 所有 5xx：统一 `internal server error`，完整信息进服务端日志。

如果前端需要统一 JSON 错误信封，用 `error_handler` 接管：

```rust
use desirable::{Error, Response, Router};

#[derive(Debug, thiserror::Error)]
enum AppError {
    #[error(transparent)]
    Framework(#[from] Error),
    #[error("email already taken")]
    Conflict,
}

impl From<AppError> for Error {
    fn from(err: AppError) -> Self {
        match err {
            AppError::Framework(err) => err,
            AppError::Conflict => Error::with_status(
                desirable::http::StatusCode::CONFLICT,
                "email already taken",
            ),
        }
    }
}

fn error_envelope(err: Error) -> Response {
    Response::json(
        err.status(),
        serde_json::json!({
            "code": err.status().as_u16(),
            "message": err.public_message(),
            "data": null,
        }),
    )
}

let mut api = Router::new();
api.error_handler(error_envelope);
```

注意两点：

1. `public_message()` 的约定是“可以安全给客户端看”。4xx 显式消息原样保留，5xx 一律变成通用文案；不要把内部错误文本塞进 `with_status(4xx, ...)`。
2. 中间件拒绝（`BodyLimit` 413、`Timeout` 408、`Csrf` 403、`RateLimit` 429/503、`ConcurrencyLimit` 503）也会走当前生效的错误渲染器，并保留 `Retry-After`、`Cache-Control`、`Set-Cookie` 这些状态相关响应头。没有自定义渲染器时保持固定纯文本响应。

404 / 405 也可以返回 JSON，保证 API 的错误格式一致。

---

## 3. 用类型化 state 和嵌套路由组织应用

desirable 的 state 按类型解析，不需要 `Arc<AppState>` 包办一切，也不需要给 handler 添加泛型：

- `with_state` 可以注册多个不同类型；同类型后注册的替换前者。
- `Router::merge` 把子路由器的 state 类型一起带过来（父路由器同类型优先）。
- `Router::nest(prefix, child)` 让子应用拥有独立的 state、错误渲染器、404/405 fallback 和中间件；父级 state 仍然可见，同类型时子级优先。
- `Router::scope(middleware, |r| { ... })` 把中间件作用域限制在闭包内；`Router::with` 则始终是路由器全局，包括 fallback。

```rust
use desirable::{Request, Router};

let mut app = Router::new();
app.set_state(PgPool::new());

// 挂载两个独立 SPA：各自拥有 index.html，互不干扰
app.nest("/app-a", spa_router("dist/app-a"));
app.nest("/app-b", spa_router("dist/app-b"));

// 子 API 拥有独立错误渲染器和租户参数捕获
app.nest("/tenants/:id", tenant_api());

// 只包裹这一组路由的鉴权中间件
app.scope(AuthMiddleware, |api| {
    api.get("/api/users", list_users);
    api.post("/api/orders", create_order);
});

app.get("/healthz", desirable::Health::live());
```

handler 里按需取用：

```rust
async fn list_users(req: Request) -> desirable::Result {
    let pool = req.require_state::<PgPool>()?; // 缺失时返回通用 500
    let page = req.query_or_default::<Pagination>()?;
    let _ = (pool, page);
    Ok(desirable::Response::json_ok(serde_json::json!({ "items": [] })))
}
```

对于多个独立 SPA、后台管理站和公开 API 共存的场景，`nest` 比手工拼接前缀更安全：子路由器的 fallback 只在挂载前缀内生效，父级 fallback 处理其余路径。

---

## 4. 把边界和过载保护放在路由外层

默认配置下，请求体上限是 2 MiB，超过返回 413。可以在不同层级调整：

```rust
use std::time::Duration;
use desirable::{BodyLimit, ConcurrencyLimit, Router, Timeout};

let mut app = Router::new();
app.with(BodyLimit::new(1024 * 1024));           // 示例：1 MiB
app.with(Timeout::new(Duration::from_secs(30))); // 示例：30 秒
app.with(ConcurrencyLimit::new(32).except("/healthz"));

// 上传路径单独放宽，不必拆分路由表
app.body_limit_for("/uploads/*", 500 * 1024 * 1024);
app.timeout_for("/uploads/*", Duration::from_secs(300));
```

几个容易忽略的规则：

- 多个 `BodyLimit` / `Timeout` 叠加时取最小上限 / 最短超时，外层 `with` 不会被内层 `scope` 绕过。
- `ConcurrencyLimit` 满时立即返回 503 + `Retry-After`，不进入后续 handler。把 `ConcurrencyLimit` 放在 `RateLimit` 之前，可以避免过载拒绝也消耗配额。
- `ConcurrencyLimit` 的槽位覆盖 handler 执行到响应创建为止；流式响应体、WebSocket 连接和后台任务如果也占用稀缺资源，需要单独的容量规划。
- 上传落盘用 `req.save_body_to(path)`：先写临时文件再原子提交，失败、超限或取消都不会破坏已有文件。multipart 用 `req.multipart()?` 逐字段流式读取；超限会在读取字段时映射为 413。
- `Server` 层还有 `max_connections`、`http1_header_read_timeout`、`http1_keep_alive`、`http2_keep_alive`、`http2_max_concurrent_streams` 等连接级旋钮。

---

## 5. 会话与浏览器安全：默认值要 fail-closed

### 签名 Cookie 会话

最简单的启用方式：

```rust
use desirable::{Request, Router, SessionConfig, SessionConfigError, SessionLayer, SessionManager};

fn build_session_manager(signing_key: &[u8]) -> Result<SessionManager, SessionConfigError> {
    let config = SessionConfig::try_new(signing_key)?
        .cookie_name("__Host-session")
        .secure(true)
        .http_only(true)
        .max_age_secs(8 * 3600);

    SessionManager::try_new(config)
}

let manager = build_session_manager(&signing_key).expect("session config validated at startup");

let mut app = Router::new();
app.with(SessionLayer::new(manager));

app.post("/login", |req: Request| async move {
    req.session().insert("user_id", 42)?;
    req.session().regenerate_id(); // 防会话固定
    Ok::<_, desirable::Error>(desirable::Response::status_text(
        desirable::http::StatusCode::OK,
        "logged in",
    ))
});
```

配置建议：

- 用 `SessionConfig::try_new` / `SessionManager::try_new` 处理来自环境的配置，启动时校验失败直接退出，不要依赖 panic。
- 生产环境设 `secure(true)`；`__Host-` / `__Secure-` 前缀有强制约束，非法组合会在构造时失败。
- 会话生命周期同时受绝对上限和滚动策略控制：`sliding_expiration_secs` 按窗口续期，`idle_timeout_secs` 按无活动时间失效。
- 登录成功调用 `regenerate_id()`，登出调用 `destroy()`。

### 服务端会话要 fail-closed

把 `SessionStore` 换成 Redis 等远端存储后，中间件不会在存储故障时“放行”或偷偷创建匿名会话：

- load 失败：不执行 handler，返回通用 503；
- save / refresh 失败：丢弃受保护的输出，不发成功 Cookie；
- 撤销失败：不发送“已登出”的假成功响应；
- `destroy()` 真正删除服务端条目，被窃取的 Cookie 立即失效。

`docs/redis-stores.md` 给出了原子 `refresh` 和 TTL 处理要点；`MemorySessionStore` 支持 `with_sweep_interval` 在 Tokio 运行时内清理过期条目，但进程内存储不适合多副本。

### CSRF、CORS 与安全头

```rust
use desirable::{Cors, Csrf, Router, SecurityHeaders};

let mut app = Router::new();
app.with(SecurityHeaders::new()
    .nosniff()
    .frame_options_deny()
    .referrer_policy("strict-origin-when-cross-origin")
    .hsts(31_536_000) // 仅 HTTPS 部署
    .content_security_policy("default-src 'self'"));
app.with(Cors::new()
    .allow_origins(["https://app.example.org"])
    .allow_credentials(true)
    .allow_headers("Content-Type, X-App-CSRF"));
app.with(Csrf::new()
    .secure(true)
    .header_name("X-App-CSRF")
    .exempt_path("/webhooks/payment"));
```

- CORS 负责浏览器跨源读取响应，CSRF 负责状态变更请求的来源校验，两者不能互相替代。
- 同源浏览器应用可以用 `Csrf::new().verify_origin("https://app.example.org")`，直接校验 `Origin` / `Sec-Fetch-Site`。
- 豁免路径只匹配当前路由器可见的精确路径（忽略查询串）；被豁免的 webhook 必须独立鉴权。

---

## 6. 多副本：共享限流与可信代理

进程内 `MemoryRateLimitStore` 只在单进程内有效。多副本部署时启用 `redis` feature，用原子 Lua 脚本 + Redis `TIME` 做共享令牌桶：

```rust
use desirable::{RateLimit, Router, StoreErrorPolicy};

let mut app = Router::new();
app.with(
    RateLimit::new(100, 10.0)
        .with_redis(redis_connection) // redis::aio::ConnectionManager
        .except("/healthz")
        .except("/readyz")
        .on_store_error(StoreErrorPolicy::MemoryFallback),
);
```

- `on_store_error` 的默认值是 `Reject`（503），保证限流语义严格；如果业务更看重可用性，可显式选择 `Allow` 或 `MemoryFallback`。
- `except` / `skip_paths` 免除健康检查和第三方回调；`for_path` / `Router::rate_limit_for` 给特定路径单独配额，并按 pattern 命名空间隔离桶。
- 身份验证完成后再用 `key_by` 按租户限流，避免把未验证的客户端输入当配额键。
- 429 响应带 `Retry-After`、`X-RateLimit-Limit`、`X-RateLimit-Remaining: 0`、`X-RateLimit-Reset`。

反向代理后面部署时，**必须显式声明可信代理网段**：

```rust
use desirable::Server;

Server::try_bind("0.0.0.0:3000")?
    .trusted_proxies(["10.0.0.0/8", "172.17.0.1"])
    .run(app)
    .await?;
```

默认不信任任何 `X-Forwarded-For`。只有直连对端属于 `trusted_proxies` 时，`req.client_ip()` 才采用最右侧的非可信地址，`req.scheme()` / `req.host()` 才读取转发头——这同时也是限流的默认 key 来源。反向代理场景通常还应该让边缘终止 TLS，避免应用直接暴露。

---

## 7. 长连接：SSE 和 WebSocket 也要有生命周期

### SSE

```rust
use desirable::{Request, Router, Sse};

let mut app = Router::new();
app.get("/events", |req: Request| async move {
    let (sse, response) = Sse::new(&req, 16);
    tokio::spawn(async move {
        for i in 0.. {
            if !sse.send_data(format!("tick {i}")).await {
                break; // 客户端断开或服务关闭
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                _ = sse.cancelled() => break,
            }
        }
    });
    Ok::<_, desirable::Error>(response)
});
```

- `send_data` / `heartbeat` 在客户端断开或关闭开始时返回 `false`，生产者循环直接退出。
- 单连接空闲心跳用 `Sse::new_with_heartbeat`。
- 需要断线续传时用 `SseReplay` 共享主题，支持 `Last-Event-ID`、保留窗口和落后客户端断开；跨进程恢复需要持久化存储。
- 每个 SSE 生产者都应该观察 `Request::shutdown()` 或 `sse.cancelled()`，否则优雅关闭只能等超时。

### WebSocket

```rust
use std::time::Duration;
use desirable::websocket::Message;
use desirable::{Router, WebSocketConn, WebSocketMetrics};
use desirable::websocket::WebSocketOptions;

let ws_metrics = WebSocketMetrics::new();
let mut app = Router::new();
app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
        .heartbeat_interval(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(45))
        .send_timeout(Duration::from_secs(10))
        .outbound_queue_capacity(64)
        .subprotocols(["chat.v2", "chat.v1"])
        .metrics(ws_metrics.clone()),
    |mut conn: WebSocketConn| async move {
        while let Some(Ok(Message::Text(text))) = conn.recv().await {
            if conn.send_text(text.to_string()).await.is_err() {
                break;
            }
        }
    },
);
```

生产建议：

- 心跳和空闲超时短于边缘代理的空闲超时；`send_timeout` 短于边缘写超时，避免慢客户端长期占用写任务。
- 每个连接有界发送队列（默认 64 条）；广播场景用 `try_send` / `try_send_text`，队列满时只丢弃该慢连接的消息，不阻塞其他接收者。
- 升级前在 HTTP 中间件里完成鉴权，用 `WebSocketOptions::capture_extension::<CurrentUser>()` 把身份快照带进连接回调，在回调里用 `conn.context().extension::<CurrentUser>()` 读取；同时可以读取路由参数、挂载相对路径、query 和嵌套路由器 state。
- 滚动发布时默认发送 `1001 Going Away`；如果业务需要自己落库后再关闭，用 `close_on_shutdown(false)`。
- `WebSocketMetrics` 在 HTTP 响应结束后继续记录活跃连接、消息数、关闭原因、发送超时和满队列次数。

---

## 8. 优雅关闭与探针

不要把 liveness 和 readiness 做成同一件事：

- `Health::live()`：进程活着就返回 200，不检查数据库和 Redis；
- `Health::ready()`：只感知服务器是否还在接收流量，关闭流程一开始就返回 503。
- 需要同时检查依赖时，写一个自定义 readiness handler：读取 `req.is_ready()`，再对自己的后端做带超时的探测。

```rust
use std::time::Duration;
use desirable::{Health, Request, Response, Router, Server, http::StatusCode};

let mut app = Router::new();
app.get("/healthz", Health::live());
app.get("/readyz", |req: Request| async move {
    // `is_ready()` 已经涵盖关闭通知窗口；下面再检查关键依赖。
    let dependencies_ok = check_postgres().await && check_redis().await;
    if req.is_ready() && dependencies_ok {
        Ok::<_, desirable::Error>(Response::status_text(StatusCode::OK, "ok"))
    } else {
        Ok(Response::status_text(
            StatusCode::SERVICE_UNAVAILABLE,
            "not ready",
        ))
    }
});

Server::try_bind("0.0.0.0:3000")?
    .drain_notice(Duration::from_secs(5))   // 先让探针看到 503，再停止接新连接
    .drain_timeout(Duration::from_secs(15)) // 在途请求和 tracked 任务的排空上限
    .max_connections(10_000)
    .http1_header_read_timeout(Duration::from_secs(10))
    .body_limit(64 * 1024)
    .run(app)
    .await
```

（`check_postgres` / `check_redis` 是应用自己的带超时探测函数，示例中省略实现。）

关闭流程：Ctrl+C / SIGTERM / `Server::shutdown_token()` 触发 → `Request::is_ready()` 立即变 false → `drain_notice` 期间仍监听，让负载均衡器探测到 503 并把实例摘掉 → 监听器关闭，现有连接与 tracked 任务共享 `drain_timeout` 排空。

配套能力：

- `Request::shutdown()` 给 handler 一个取消令牌，长轮询用 `select!` 监听它；`Request::spawn_tracked` 启动的后台任务会计入优雅关闭。排空开始后新的 `spawn_tracked` 返回 `SpawnError::Draining`（通过 `?` 变成 503）。
- `Server::on_connection_error` 观察连接错误分类：客户端主动断开在 debug 级别，真实协议/响应错误在 warn 级别；排空期间的断连不会记成 error。
- 支持 Unix 域套接字（`Server::bind_unix`）和预绑定监听器（`run_tcp_listener`），适合 systemd socket activation 或多监听器共享关闭信号。

---

## 9. 可观测性：日志、指标、追踪各归位

没有安装 `tracing` subscriber 时，框架不会为每个请求创建 span 或测量耗时——性能不白付。一旦应用安装了 subscriber，每个请求 span 自带 `http.method`、`http.path`、`http.request_id`，完成后补上 `http.status` 和 `http.duration_ms`。

```rust
use desirable::{Logger, Metrics, RequestId, Router, TraceContext};

let metrics = Metrics::new().with_route_metrics();
let mut app = Router::new();
app.with(metrics.clone())
    .with(RequestId)
    .with(TraceContext)
    .with(Logger::structured().with_request_id());

app.get("/metrics", move |_| {
    let metrics = metrics.clone();
    async move { desirable::Response::builder().text(metrics.render_prometheus()) }
});
```

- `Metrics::with_route_metrics()` 按注册路由模板聚合，最多 1024 个标签加 `<overflow>`；`/metrics` 需要鉴权时，用独立的 `Router` 挂载并通过 `scope` 或单独的 `Server` 监听暴露，不要依赖 `with` 的注册顺序来“顺便保护”它。
- `Logger::structured()` 在错误渲染和中间件改写之后记录最终状态，事件目标是 `desirable::access`：`method`、`route`、`status`、`duration_us`、`outcome`。被取消的请求记为 `outcome="cancelled"` 且没有 status。
- `Logger::structured().on_response(|event| ...)` 可以在不安装 tracing subscriber 的情况下拿到每个访问事件（最终状态、路由模板、耗时），适合接入自定义指标。
- `TraceContext` 接受合法的 version-00 `traceparent`，记录 `trace_id` 并回显；它只负责关联，不替应用做跨进程传播。
- 访问事件默认不包含原始 URL、错误文本和任意 header，避免把查询参数里的 token 或 session 写进日志。需要排障细节时看服务端诊断日志，而不是访问日志。

---

## 10. 测试：内存客户端和真实套接字都要有

两类测试工具都在 `desirable::test`，不引入额外依赖：

```rust
use desirable::Router;
use desirable::test::TestClient;

let mut app = Router::new();
app.get("/hello", |_| async { "hi" });
let client = TestClient::new(app); // 无端口、无套接字、无需 await
assert_eq!(client.get("/hello").await.text(), "hi");
```

- `TestClient`：进程内 HTTP/1.1 管道，启动零成本，适合绝大多数 handler / 中间件单测；支持 `body_limit`、`trusted_proxies`、`with_peer(ip)`、cookie jar、multipart / form 构造。
- `TestServer`：真实监听端口，走完整连接生命周期，适合优雅关闭、连接限制、HTTP/2、TLS、SSE 断连和 WebSocket 测试；`spawn_with(app, |s| s.body_limit(...))` 在绑定前配置服务器。
- `request_with(method, path, headers, body)` 发送自定义头（认证、Cookie、Origin 等）；cookie jar 会自动存储并重放 `Set-Cookie`。
- WebSocket 测试用 `TestServer::websocket` / `websocket_h2`，以及 `TestWebSocket` 的 `protocol()` 等访问器。

如果服务有上传、WebSocket 或流式响应，务必至少加一个 `TestServer` 级别的测试，验证连接复用和关闭行为。

---

## 上线前检查清单

- [ ] 只启用了需要的 feature，依赖锁定，产出一个 release 构建。
- [ ] 错误响应不泄漏 5xx 内部细节；自定义渲染器使用 `public_message()`。
- [ ] 请求体上限、超时、并发和连接数均有显式配置；上传路径单独放宽。
- [ ] 会话签名密钥来自环境，长度 ≥ 32 字节且独立；生产开启 `secure(true)`；登录轮换 ID，登出销毁。
- [ ] 多副本使用共享 `SessionStore` 与 `RateLimitStore`，并明确后端故障策略。
- [ ] `trusted_proxies` 只包含真实代理网段，未直接信任公网 `X-Forwarded-For`。
- [ ] 长连接有心跳、空闲/发送超时、有界队列，并能在 `drain_timeout` 内结束。
- [ ] liveness 不查依赖，readiness 查关键依赖；`drain_notice` 长于负载均衡探测周期。
- [ ] `/metrics` 有访问控制；访问日志不落 token、Cookie 或查询串。
- [ ] 有覆盖认证、上传、WebSocket 和优雅关闭的集成测试。

---

## 参考

- 仓库与示例：[desirable-rs/desirable](https://github.com/desirable-rs/desirable)
- 部署指南：[docs/deployment.md](https://github.com/desirable-rs/desirable/blob/main/docs/deployment.md)
- Redis 存储指南：[docs/redis-stores.md](https://github.com/desirable-rs/desirable/blob/main/docs/redis-stores.md)
- 组合指南：[docs/composition.md](https://github.com/desirable-rs/desirable/blob/main/docs/composition.md)
- 威胁模型：[docs/threat-model.md](https://github.com/desirable-rs/desirable/blob/main/docs/threat-model.md)
- API 文档：[docs.rs/desirable](https://docs.rs/desirable)
