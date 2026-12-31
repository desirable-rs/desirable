# desirable 7.0 发布：把“容易写错”的地方，从 API 里拿掉

> 一个不靠宏、不靠提取器泛型的 Rust Web 框架，用一次克制的破坏性升级，换来更诚实的默认行为。

2026-12-25，**desirable 7.0.0** 发布。

如果你之前用过 desirable，最直接的感受可能是：它一直很小——纯函数就是 handler，没有宏，没有 `tower` 依赖，也没有一长串提取器泛型。但“小”不等于“随便”。6.x 系列里我们补上了会话、限流、WebSocket 生命周期、SSE 重放、可复现的性能与稳定性验证；到了 7.0，我们回头处理了另一类问题：**那些让错误写法比正确写法更顺手的 API 形状**。

先把升级结论放在前面：

- **必须改代码，但范围很窄。** 主要是响应状态码、`scope`、`Request` 访问器、`SessionHandle` 和少数错误类型。
- **运行行为基本不变。** 路由优先级、`Router::with` 的作用域、Cookie 格式、BodyLimit 与中间件顺序、服务器默认值都与 6.x 一致。
- **最小 Rust 版本仍是 1.88，edition 2024，默认 feature 仍为零，没有新增默认依赖。**

完整映射见 [7.0 迁移指南](../migration-7.md)。

---

## 为什么要有 7.0

在 6.x 里，应用反馈集中指向同一个问题：**框架有些接口“能跑”，但会诱导你写出有问题的代码。**

最典型的是 `Response::json(value)`。它看起来像“返回 JSON”，于是很多人这样写：

```rust
// 6.x：看起来没问题，实际上返回 HTTP 200
Response::json(serde_json::json!({ "code": 404, "message": "not found" }))
```

响应体里写着 404，HTTP 状态码却是 200。监控、网关、前端拦截器全都被骗过。6.8 只能在 debug 构建里打印警告，7.0 直接把状态码变成必填参数——让正确写法成为最自然的写法。

类似的问题还有几处。下面逐一说明。

---

## 1. 响应状态显式化

7.0 的响应构造器不再隐藏状态码：

```rust
use desirable::http::StatusCode;
use desirable::{Response, Result};

async fn created() -> Result {
    Ok(Response::json(
        StatusCode::CREATED,
        serde_json::json!({ "id": 7 }),
    ))
}

async fn ok(payload: serde_json::Value) -> Response {
    Response::json_ok(payload) // 明确的 200 OK 快捷方式
}

async fn unauthorized() -> Result {
    Ok(Response::text(
        StatusCode::UNAUTHORIZED,
        "authentication required".to_string(),
    ))
}

async fn login() -> Result {
    Response::redirect(StatusCode::FOUND, "/login")
}
```

变化一览：

- 新增 `Response::json(status, payload)`、`Response::json_ok(payload)`、`Response::text(status, body)`、`Response::status_text(status, &'static str)`、`Response::redirect(StatusCode, url)`。
- 删除 `Response::json_with_status`、`Response::with_status(u16, ..)`、`ResponseBuilder::status_u16`、`(u16, String)` / `(u16, &'static str)` 响应元组，以及 debug 构建里的“JSON 错误信封提醒”。
- `ResponseBuilder::json` 现在和 `text` / `body` 一样返回 `Result<Response>`，header 校验失败会得到错误，而不是在末端调用时 panic。

一句话：**状态码是 HTTP 响应的一部分，不应该藏在 payload 或类型推断里。**

## 2. 中间件作用域只有两种写法

6.x 的 `Router::route_layer` 按注册顺序生效，而 `Router::with` 是路由器全局。两种语义混用很容易写出“这个中间件到底管不管后面的路由”的疑问。

7.0 删除 `route_layer`，只保留两种清晰的作用域：

```rust
use desirable::{Request, Router};

let mut app = Router::new();
app.get("/", |_| async { "home" });

// 路由器全局：对所有路由、404/405 都生效，与注册顺序无关
app.with(desirable::RequestId);

// 显式作用域：只包裹闭包内注册的内容
app.scope(desirable::Timeout::new(std::time::Duration::from_secs(10)), |api| {
    api.get("/api/users", |_| async { "users" });
    api.post("/api/orders", |_| async { "created" });
});

// 闭包外注册的路由不受上面的 scope 影响
app.get("/health", |_| async { "ok" });
```

`Router::with` 仍然是路由器全局的；`nest` 挂载的子应用仍然拥有独立的状态、错误渲染器和 fallback；`merge` 仍然把子路由带中间件一起摊平。规则没变，只是少了第三种含糊的选择。

## 3. `Request` 表面更干净

JSON 解析改名为 `Request::json()`，与 `bytes()` / `form()` / `form_pairs()` 保持同一套命名：

```rust
#[derive(serde::Deserialize)]
struct Login {
    username: String,
    password: String,
}

async fn login(mut req: desirable::Request) -> desirable::Result {
    let body: Login = req.json().await?; // 原来的 body::<T>() / body_json()
    Ok(format!("hi {}", body.username).into())
}
```

`Request` 的字段改为私有，统一用访问器：

- `req.inner()` → `req.hyper()` / `req.hyper_mut()`
- `req.params` → `req.params()`
- `req.remote_addr` → `req.remote_addr()`
- `req.into_parts()` 一次取走底层请求、参数和地址

每个请求体仍然只能消费一次，`json` / `bytes` / `form` / `form_pairs` 四选一。

## 4. `SessionHandle` 不再要求你自己加锁

6.x 里改一个 session 要写：

```rust
req.session().lock().unwrap().insert("user_id", 42)?;
```

7.0 直接调用方法，内部负责毒锁恢复：

```rust
async fn login(req: desirable::Request) -> desirable::Result {
    req.session().insert("user_id", 42)?;
    let user_id: Option<i32> = req.session().get("user_id")?;
    let _ = user_id;
    Ok(desirable::Response::status_text(
        desirable::http::StatusCode::OK,
        "logged in",
    ))
}

async fn logout(req: desirable::Request) -> desirable::Result {
    req.session().destroy();
    Ok(desirable::Response::status_text(
        desirable::http::StatusCode::NO_CONTENT,
        "",
    ))
}
```

同时：

- 删除 `get_str` / `remove_str` / `data` / `data_mut`，统一用 `get::<T>` / `remove::<T>` / `with`。
- `SessionConfig::try_new` / `SessionManager::try_new` 返回结构化错误 `SessionConfigError`，不再返回 `&'static str` 或 panic；配置来自环境变量时应该用 `try_new`。
- **Cookie 格式、签名、过期与滚动策略保持不变**，已有 6.x 的 session cookie 升级后继续有效。

## 5. 可选依赖的错误不再泄漏到公开 API

启用 `multipart` 或 `websocket` feature 时，公开签名里曾经直接出现 `multer`、`tungstenite` 的错误和类型。7.0 全部收进框架自己的类型：

- `MultipartField` 是框架包装类型；`chunk` / `bytes` / `text` 返回 `desirable::Result`。body 超限映射为 `Error::BodyTooLarge`（413），其余解析错误映射为 `Error::Multipart(MultipartError)`（400）。
- `field.content_type()` 返回 `Option<&str>`，不再暴露 `mime::Mime`。
- WebSocket 的发送/接收/关闭返回 `desirable::WebSocketError`，可用 `is_closed` / `is_timeout` / `is_capacity` 判断；`Message`、`CloseFrame`、`CloseCode` 仍从 `desirable::websocket` 导出。

好处很实际：升级可选依赖时，应用代码面对的是稳定的框架错误类型，而不是第三方 crate 的版本差异。

## 6. 默认错误渲染更安全

默认渲染器现在统一使用 `Error::public_message()`：

- `Error::with_status(4xx, message)`：显式 4xx 文案原样返回，应用可控。
- 框架解析错误：返回简短安全描述（`bad request`、`request body too large` 等）。
- 所有 5xx：响应体一律 `internal server error`，真实错误只进服务端日志。

自定义 JSON 错误信封也建议直接读 `public_message()`：

```rust
use desirable::{Response, Router};

let api = Router::new().error_handler(|err| {
    Response::json(
        err.status(),
        serde_json::json!({
            "code": err.status().as_u16(),
            "message": err.public_message(),
            "data": null,
        }),
    )
});
```

另外，`set_error_handler` 现在是可替换的，并新增 `clear_error_handler()` 恢复默认策略；测试里不再需要“安装一次就永远生效”。

## 7. 删掉重复别名，统一入口

| 6.x | 7.0 |
| --- | --- |
| `Server::run_graceful(router)` | `Server::run(router)`（本来就优雅关闭） |
| `ServeDir::spa_fallback("index.html")` | `ServeDir::fallback("index.html")` |
| `Sse::with_replay(n)` | `SseReplay::new(n)` |
| `Logger::structured_on_response(hook)` | `Logger::structured().on_response(hook)` |
| `HookedStructuredLogger` | `StructuredLogger` |

常用依赖类型也直接从根导出：`desirable::{Bytes, Cookie, SameSite, AllowedMethods, BodyLimitValue, ClientIp}`。

---

## 7.0 背后：6.x 已经补齐的生产能力

7.0 的“清理”之所以成立，是因为 6.x 已经把生产环境需要的底座铺完：

- **6.0**：会话存储统一成单一 fail-closed 契约，后端故障返回 503，而不是悄悄创建匿名会话或假装登录成功。
- **6.1–6.4**：WebSocket 生命周期配置（心跳、空闲超时、发送超时、子协议协商、鉴权上下文透传、每连接有界发送队列、Prometheus 指标）。
- **6.5**：请求热路径优化，本地指令计数相比 6.4 下降约 11%–12%。
- **6.6**：提交可复现的跨框架基准、真实套接字 soak、路由 fuzz、威胁模型与安全策略。
- **6.7–6.8**：显式 `BodyLimit` / `Timeout` 路径覆盖、中间件拒绝响应接入错误渲染器、`Redis` 共享限流、`Router::scope`、结构化访问日志钩子。

所以 7.0 不是在“加功能”，而是在给已经成熟的能力换一套更不容易用错的接口。

---

## 升级步骤

1. 把 `Cargo.toml` 改为 `desirable = "7"`。
2. 按 [迁移表](../migration-7.md) 替换构造器和别名。
3. 编译并跑测试：

```sh
cargo check --all-targets
cargo test
cargo test --all-features
```

4. 重点检查两类断言：依赖旧 400 解析文案的测试，以及匹配 `multer` / `tungstenite` 错误的代码。
5. 如果有真实服务，跑一次登录、上传、WebSocket 和优雅关闭的冒烟测试。

---

## 一个 7.0 风格的完整例子

```rust
use desirable::http::StatusCode;
use desirable::{Error, Request, Response, Result, Router};

#[derive(Clone)]
struct DbPool;

#[derive(serde::Serialize)]
struct User {
    id: i32,
    name: String,
}

async fn get_user(req: Request) -> Result {
    let _pool = req.require_state::<DbPool>()?;
    let id: i32 = req.param("id")?;
    Ok(Response::json_ok(User {
        id,
        name: "Alice".into(),
    }))
}

async fn create_user(mut req: Request) -> Result {
    #[derive(serde::Deserialize)]
    struct NewUser {
        name: String,
    }

    let input: NewUser = req.json().await?;
    if input.name.is_empty() {
        return Err(Error::with_status(
            StatusCode::BAD_REQUEST,
            "name is required",
        ));
    }

    Ok(Response::json(
        StatusCode::CREATED,
        serde_json::json!({ "id": 7, "name": input.name }),
    ))
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = Router::new().with_state(DbPool);
    app.get("/users/:id", get_user);
    app.post("/users", create_user);

    desirable::new("127.0.0.1:3000").run(app).await
}
```

---

## 最后

desirable 的目标一直没变：**把 Web 框架该做的事做对，把业务逻辑留给普通函数。**

7.0 没有引入宏，没有引入提取器泛型，也没有为了“看起来强大”增加抽象。它只是把那些容易误导人的接口改准确，把重复的兼容层删掉。升级要动一点代码，但之后写下的每一行，都更接近它实际执行的语义。

- GitHub：[desirable-rs/desirable](https://github.com/desirable-rs/desirable)
- 文档：[docs.rs/desirable](https://docs.rs/desirable)
- 迁移指南：[Migrating from 6.x to 7.0](https://github.com/desirable-rs/desirable/blob/main/docs/migration-7.md)
- 更新日志：[CHANGELOG](https://github.com/desirable-rs/desirable/blob/main/CHANGELOG.md)
