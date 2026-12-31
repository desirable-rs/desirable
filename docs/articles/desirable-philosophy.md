# axum 已经很好，为什么我们还在写 desirable？

> 不是要再造一个“更强”的框架，而是给 Rust Web 开发保留另一种取舍：概念更少、默认更诚实、生产能力内置，同时不牺牲性能。

每次介绍 desirable，几乎都会遇到同一个问题：

> axum 已经那么好了，为什么还要再写一个 Rust Web 框架？

这个问题值得正面回答。**desirable 不是为了取代 axum，也不是说 axum 的设计有问题。** axum 建立在 tower 生态上，扩展性和社区都远超一个个人项目。desirable 想回答的是另一个问题：

> 如果一个服务只需要常见的 HTTP API、静态文件、会话、SSE、WebSocket 和基础防护，有没有一种**概念更少、依赖更小、默认行为更可靠**的写法？

这就像 Express / Gin / Flask 在各自语言里的位置：它们不是“能力最少”的框架，而是“在常见场景里，概念最少还不牺牲正确性”的框架。

---

## 两种不同的取舍

| | axum | actix-web | desirable |
| --- | --- | --- | --- |
| handler | 实现 `Handler` trait 的函数 + 提取器 | 实现 `Responder` 的 async fn | 普通函数或闭包 |
| 中间件 | `tower::Layer` / `Service` | `wrap_fn` / `Transform` | 实现 `Middleware` trait 的普通类型 |
| 状态注入 | `State<T>` 提取器，类型参数进入 handler | `web::Data<T>` | 按类型解析：`req.state::<T>()` / `require_state::<T>()` |
| 路由组合 | `nest` / `merge` / `route_layer` | `scope` / `service` | `nest` / `merge` / `scope`，`with` 为路由器全局 |
| 浏览器会话 | 生态 crate | 生态 crate | 内置签名 Cookie + 服务端存储，fail-closed |
| 限流 / 并发保护 | 生态 crate | 生态 crate | 内置内存与 Redis 共享存储 |
| 测试 | `tower::ServiceExt::oneshot` 等 | `test::init_service` | `TestClient`（无套接字）+ `TestServer`（真实套接字） |
| 扩展方式 | tower 层、提取器、宏 | 提取器、宏、service | 内置中间件 + 自己实现 `Middleware` + 可选 feature |

表格只是帮助理解差异，不是能力排行榜。**tower 生态的丰富程度是 axum 的优势**：需要 OpenTelemetry、复杂超时策略、第三方限流器、GraphQL 或各种协议层时，axum 几乎总能找到现成的层组合。

desirable 的看法是：大多数业务服务不需要在请求路径上搭积木，它们需要的是少量边界清楚、开箱正确、行为可预测的内置能力。

---

## desirable 坚持的五件事

### 1. Handler 就是普通函数

不定义宏，不写提取器泛型，也不需要 handler 返回特定的包装类型：

```rust
use desirable::{Request, Response, Result, Router};

async fn get_user(req: Request) -> Result {
    let id: i32 = req.param("id")?;
    Ok(Response::json_ok(serde_json::json!({
        "id": id,
        "name": "Alice",
    })))
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = Router::new();
    app.get("/users/:id", get_user);
    desirable::new("127.0.0.1:3000").run(app).await
}
```

测试里要替换依赖时，你不需要引入泛型状态或重写 handler 签名：`Router` 本身的注册、组合、中间件和状态就是 API。

### 2. 只有少数几个概念

用 desirable 写应用，主要只需要理解：

- `Router`：注册路由、挂载子应用、设置 fallback/405、添加中间件；
- `Middleware`：一个 `async fn handle(&self, req, next)`；
- `Request` / `Response`：普通 HTTP 请求与响应，加上便利访问器；
- `Request::state::<T>()`：按类型取用启动时注入的共享状态。

没有 `Service`、`Layer`、`Oneshot`、`Extractor` 这些需要先建立心智模型的类型。框架内部当然有这些概念，但应用层不需要看到。

### 3. 默认值应该“诚实”

desirable 在几个容易出事的默认值上选择了更保守的做法：

- 请求体默认上限 2 MiB，超出返回 413；
- 5xx 响应体默认只返回 `internal server error`，完整错误进日志；
- 默认错误渲染器只输出 `public_message()`，避免内部细节泄漏到客户端；
- 会话后端故障时 fail-closed，返回 503，不假装成功或退化成匿名会话；
- 未显式配置 `trusted_proxies` 时忽略 `X-Forwarded-For`，不轻信公网伪造头；
- 7.0 起响应状态码必须显式传入，不允许“JSON 体写 404、状态码却 200”。

这些选择不一定适合所有应用，但默认值应该让**最普通的写法就是安全的写法**。需要不同策略时，再显式覆盖。

### 4. 生产所需能力内置，但不是默认负担

默认构建为零 feature，只有 24 个直接运行时依赖。需要什么能力再开：

- `compression`：gzip 响应压缩，覆盖缓冲和流式响应；
- `websocket`：HTTP/1.1 升级和 HTTP/2 extended CONNECT，心跳、空闲超时、发送超时、子协议、有界发送队列和指标；
- `tls`：rustls + ALPN；
- `multipart`：流式表单解析，超限映射 413；
- `redis`：Redis 共享限流存储；
- `mime-guess`：扩展 MIME 表。

会话不依赖 feature，始终可用。此外，`RateLimit`、`ConcurrencyLimit`、`BodyLimit`、`Timeout`、`Cors`、`Csrf`、`SecurityHeaders`、`Metrics`、`Logger`、`TraceContext`、`ServeDir` / `ServeFile`、`Sse` / `SseReplay`、`Health` 都属于框架自带能力，不需要从多个 crate 拼装。

### 5. 性能靠工程，不靠减少功能

README 顶部有一张可复现的跨框架对比表。在 Apple M1 Pro 的本地基准里，desirable 的每请求退休指令数处于第一梯队：比 warp 高约 5%，比裸 Hyper 高约 10%，低于 axum、actix-web、poem 和 rocket。实现手段很朴素：

- 静态路由精确匹配索引 + 动态段式 trie；
- 只为胜出路由收集参数，一到两个捕获内联，`Params` 预留两个槽位；
- 启动期只读表使用固定状态哈希；
- 关闭信号、就绪状态、代理信息和任务状态合并成一个请求扩展；
- 没有安装 tracing subscriber 时不创建请求 span、不测量耗时；
- 分配预算测试、真实套接字 soak 和路由 fuzz 都提交在仓库里。

在基准之外，desirable 保持完整的 HTTP/1.1、HTTP/2、SSE、WebSocket、TLS、Unix 套接字和优雅关闭能力。性能不是通过裁剪协议行为换来的。

---

## “够用就好”不等于“少做事”

早期介绍 desirable 的文章里，“够用就好”这句话被反复引用。但“够用”是目标范围，不是实现质量。

从 1.x 到 7.0，desirable 做的事情其实很具体：

- 修路径穿越、404/405 状态码错误、5xx 信息泄漏；
- 补上 HEAD 回退、目录索引、条件请求、字节范围、预压缩静态文件；
- 实现连接排空、跟踪后台任务、drain notice、连接错误分类；
- 修会话固定、CSRF、跨源策略，补齐服务端会话与 Redis 适配；
- 增加 WebSocket 生命周期控制、有界队列和指标；
- 把性能优化落到可复现的基准和分配预算上；
- 7.0 再回头把误导性的 API 和重复兼容层删掉。

所以 desirable 不是“功能少所以简单”，而是**收窄概念数量，但对协议正确性、资源边界和生产行为负责**。

---

## 什么时候适合选 desirable？

比较适合：

- **中小型 API 服务、微服务**：路由、JSON、错误、会话、限流一件不少，概念又不多；
- **前后端一体的 SPA 部署**：`ServeDir` + `fallback("index.html")`，多个 SPA 用 `nest` 各自隔离，不用拆服务；
- **需要 SSE 或 WebSocket 的实时功能**：重放会话、心跳、空闲/发送超时、有界队列和优雅关闭都是内置的；
- **小团队或个人维护的项目**：依赖面小，升级时看一张迁移表就能完成；
- **对默认安全边界敏感的服务**：请求体限制、5xx 脱敏、fail-closed 会话、可信代理默认关闭；
- **不想理解 tower / 提取器泛型的开发者**：只要有 Rust 和 async 基础，几乎立刻能写业务。

可能不适合：

- **需要大量 tower 生态层**：OpenTelemetry 全家桶、复杂路由重写、第三方限流、熔断、各种协议扩展；
- **需要 gRPC / GraphQL / 宏生成 OpenAPI**：这些不是 desirable 的目标；
- **已有大型 axum / actix-web 代码库且团队熟悉**：迁移成本通常大于收益；
- **需要非常细粒度的框架内部扩展点**：desirable 更偏向“应用组合”，而不是“框架插件平台”。

如果需求正好落在前一类，desirable 会让你少写很多胶水；如果落在后一类，选择成熟的生态通常更合适。

---

## 一个完整的 7.0 小服务

下面这段代码覆盖路由、状态、错误、中间件和测试——没有宏，没有提取器泛型：

```rust
use std::time::Duration;

use desirable::http::StatusCode;
use desirable::{BodyLimit, Error, Request, Response, Result, Router, Timeout};

struct Db;

async fn list_users(req: Request) -> Result {
    let _db = req.require_state::<Db>()?;
    Ok(Response::json_ok(serde_json::json!({
        "items": [{ "id": 1, "name": "Alice" }],
    })))
}

async fn create_user(mut req: Request) -> Result {
    #[derive(serde::Deserialize)]
    struct NewUser {
        name: String,
    }

    let input: NewUser = req.json().await?;
    if input.name.trim().is_empty() {
        return Err(Error::with_status(
            StatusCode::BAD_REQUEST,
            "name is required",
        ));
    }

    Ok(Response::json(
        StatusCode::CREATED,
        serde_json::json!({ "id": 2, "name": input.name }),
    ))
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = Router::new().with_state(Db);
    app.with(BodyLimit::new(256 * 1024));
    app.with(Timeout::new(Duration::from_secs(10)));
    app.get("/users", list_users);
    app.post("/users", create_user);

    desirable::new("127.0.0.1:3000").run(app).await
}
```

测试同样不需要网络依赖：

```rust
use desirable::http::StatusCode;
use desirable::test::TestClient;

#[tokio::test]
async fn creates_user() {
    let mut app = desirable::Router::new().with_state(Db);
    app.post("/users", create_user);

    let client = TestClient::new(app);
    let res = client
        .request_with(
            "POST",
            "/users",
            &[("content-type", "application/json")],
            Some(r#"{"name":"Bob"}"#.into()),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
}
```

（`Db` 和两个 handler 放在测试可见的同一作用域即可；`TestClient` 直接走与真实服务器相同的分发路径，只是不经过套接字。）

---

## 最后

axum 让 Rust Web 开发有了一个强大的默认答案；desirable 想保留另一种可能：**不靠宏和生态堆叠，也能写出安全、完整、够快的生产服务。**

它不试图赢过所有框架，只希望在“想要更少概念、又不想牺牲正确性和性能”的场景里，成为一个值得先试一下的选择。

```toml
[dependencies]
desirable = "7"
```

- GitHub：[desirable-rs/desirable](https://github.com/desirable-rs/desirable)
- 文档：[docs.rs/desirable](https://docs.rs/desirable)
- 7.0 迁移指南：[docs/migration-7.md](https://github.com/desirable-rs/desirable/blob/main/docs/migration-7.md)
- 组合与嵌套：[docs/composition.md](https://github.com/desirable-rs/desirable/blob/main/docs/composition.md)
- 性能对比：[benchmarks/framework-compare](https://github.com/desirable-rs/desirable/tree/main/benchmarks/framework-compare)
