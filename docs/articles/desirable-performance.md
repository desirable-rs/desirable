# 没有宏、没有提取器：desirable 怎么跑进 Rust Web 框架性能第一梯队

> 不靠宏展开、不靠提取器泛型，desirable 7.0 的请求热路径在本地对比里与 warp 相差约 5%，与裸 Hyper 相差约 10% 的指令数，同时快过 axum、actix-web、poem 和 rocket。这不是一句口号，而是一套可以本地复现的基准和一组具体的工程取舍。

“轻量框架性能好”是很容易说的话。但性能优化如果没有可复现的测量，最后往往会变成猜测。这篇文章拆开来看两件事：

1. 我们怎么测，测到了什么；
2. 为了得到这个结果，framework 的请求路径上到底省掉了什么。

---

## 先看结果

仓库 README 顶部的对比表来自 `benchmarks/framework-compare/` 中提交的原始结果（Apple M1 Pro，2026-12-23）。三个路由都返回固定响应，所有服务使用相同的响应状态、Content-Type 和 body，并在采样前逐项校验：

| 实现 | 每请求退休指令数 | `/` RPS (k) | `/users/42` RPS (k) | `/json` RPS (k) |
|---|---:|---:|---:|---:|
| Hyper baseline | 64.5k | 53.2 | 54.6 | 55.4 |
| warp | 67.4k | 56.2 | 55.9 | 57.4 |
| **desirable** | **70.8k** | **57.3** | **55.1** | **52.5** |
| actix-web | 71.0k | 52.7 | 54.2 | 53.1 |
| axum | 72.0k | 56.4 | 56.0 | 54.0 |
| poem | 73.9k | 53.7 | 54.4 | 57.2 |
| rocket | 115.7k | 51.7 | 51.5 | 53.4 |

指令数越低越好，RPS 越高越好。在同一轮测试里，desirable 的 p99 延迟中位数是 **1.23 ms**，距离最快的框架只差 0.03 ms。

把话说准确一点：

- desirable 的指令数比 warp 高约 5%，比裸 Hyper 高约 10%。
- 它比 axum、actix-web、poem、rocket 用的指令更少。
- **这是框架热路径的微基准，不是应用级性能保证。** 真实服务的瓶颈通常在数据库、序列化、模板渲染或外部 IO 上。

同一次测试里 desirable 的 `/json` RPS 是 52.5k，比自身 `/` 的 57.3k 低——这说明共享主机上的短时 RPS 有明显噪声，不能只看单个数字。指令数是更稳定的指标，也是表格里的主指标。

---

## 怎么测，才能让人相信

`benchmarks/framework-compare/` 是一个独立 workspace，不进入发布包，也不给框架增加任何依赖。它固定了所有框架的精确版本：

```toml
actix-web = "=4.24.2"
axum = "=0.8.9"
poem = "=3.1.12"
rocket = { version = "=0.5.4", features = ["json"] }
warp = { version = "=0.4.4", features = ["server"] }
hyper = { version = "=1.13.1", features = ["full"] }
```

每个服务只实现 `/`、`/users/42`、`/json` 三个 GET 路由，返回完全一致的响应。脚本会先验证所有框架的响应字节、状态码和 Content-Type 一致，再开始采样。

运行方式：

```sh
cd benchmarks/framework-compare
cargo build --release --bins
python3 run_benchmarks.py --verify-only
python3 run_benchmarks.py \
  --rounds 3 \
  --duration 5s \
  --warmup 2s \
  --connections 50 \
  --threads 4 \
  --output results/latest.json
python3 render_table.py --check
```

具体环境：8 核 Apple M1 Pro、Rust 1.100、`opt-level=3` + thin LTO、4 个 server worker、4 个 `oha` 线程、50 个 keep-alive 连接，共 3 轮，每轮随机化框架顺序。服务端和压测端共享一台机器，所以绝对 RPS 受主机限制，适合在同一轮内对比。指令数通过 `/usr/bin/time -l` 在固定负载下采样，对后台负载不敏感，因此更适合跨轮比较。

CI 里做了什么？验证响应等价性、检查 README 表格与结果文件一致，**但不把抖动明显的 wall-clock RPS 阈值放进共享 runner**。完整测量留给本地或专用硬件。

---

## 热路径上都省掉了什么

性能不是某一个“神奇优化”带来的，而是请求路径上许多小决定叠加的结果。按一次请求流经的顺序拆开看：

### 1. 路由匹配：静态优先命中，动态少分配

desirable 把动态路径编译成按 HTTP 方法分开的段式 trie，同时在前面放了一张**静态路径精确匹配索引**。大多数健康检查、首页和静态资源请求在静态表里一次命中，不需要走 trie。

对于动态路由：

- 跟踪所有可能匹配的分支，但**只对最终胜出的路由收集参数**。
- 常见的一到两个捕获区间直接内联存储，避免为临时数组分配堆内存。
- `Request::params()` 返回借用视图；嵌套路由在合并时把捕获的字符串**移动**进请求，内层参数优先。
- 路由和挂载的参数名用 `Arc<str>` 共享；`Params` 使用预留两个槽位的紧凑排序向量。
- 嵌套路由在比较候选前缀时不收集段，只有胜出的挂载点才物化捕获。

这些优化没有改变路由优先级和重载规则。`tests/route_contract.rs`、`tests/route_oracle/` 和随机化差分测试一直在对比新旧匹配器的行为。

### 2. 查找表：固定状态哈希，不为请求数据买单

路由表、字面量分支和按类型索引的 state 表都在启动阶段构建完成后**只读**，不会接受不可信输入插入。desirable 使用 `foldhash::fast::FixedState`，而不是默认的随机化 SipHash——在启动时构建、请求时查询的场景里，这能省下可观的 CPU 指令。

需要提醒的是：这并不意味着应用可以随意把不可信数据塞进哈希表；框架自己的表有明确的插入边界，应用侧 HashMap 仍应按场景选择哈希器。

### 3. 每请求状态：一个扩展代替一堆克隆

早期版本会在每个请求上克隆和丢弃多个 `CancellationToken`、读写锁和其他生命周期对象。6.5 起，关闭信号、就绪状态、可信代理和任务作用域合并为**一个内部请求扩展**；监听器的生命周期令牌通过一个共享 `Arc` 传递，只有 handler 显式调用 `Request::shutdown()` 时才克隆 token。

公开的 `ClientIp` 和 `BodyLimitValue` 扩展保持兼容，应用代码不需要感知这次合并。

### 4. 可观测性按需付费

没有安装 `tracing` subscriber 时，框架会跳过请求 span 的创建、Future instrumentation 和耗时测量——日志和追踪能力仍在，但不在热路径上收“空税”。一旦注册了 subscriber 或 scoped dispatcher，原有的 span 字段和 panic 记录全部恢复。

同样，`panic = "abort"` 的 release 配置下 panic 会直接终止进程，无法被捕获，因此框架跳过每轮 poll 的 `catch_unwind` 包装；`panic = "unwind"` 构建仍然保留 panic 隔离行为。

### 5. 分配纪律有测试守着

除了 wall-clock 基准，仓库里有 `cargo bench --bench allocations` 和 `tests/performance_budgets.rs`。测试用线程局部分配计数给路由、探测、捕获和通配符匹配设定机器无关的分配预算，防止某次重构悄悄多加一次 `Vec` 或 `String`。

已经落地的例子：单参数捕获的分配次数从 3 降到 2，双参数从 6 降到 3；动态路径下的 `TestClient` 请求少了一次分配、约 466 字节的请求内存。

---

## 稳定性同样是性能的一部分

一个框架如果只快，但在慢客户端、超大请求体或优雅关闭时泄漏内存和文件描述符，那不叫生产可用。desirable 的验证体系包括：

- **真实套接字 soak**：`tools/soak/` 覆盖 HTTP/1.1、HTTP/2、SSE 断连、超大请求体、WebSocket 频繁建连/断开和慢消费者。PR 跑短时版本；定时 workflow 跑 20 分钟版本，并检查在途任务和 WebSocket 归零、文件描述符回落、RSS 有界。
- **Fuzz**：`fuzz/` 包含路由匹配器和路由器注册两个目标，定时运行并上传失败样本。
- **路由基准**：`cargo bench --bench routing` 测量静态/动态命中、重叠路由、fallback、404、405 和嵌套分发；`routing_load` 在 1/8/32 个持久连接上跑混合流量。
- **中间件开销**：`cargo bench --bench middleware_overhead` 单独观察中间件栈成本。

这些工具与发布 crate 隔离，不增加用户依赖。

---

## 复现你自己的数字

框架自带的基准只能回答“框架本身开销多大”。到了你的业务里，更值得跑的是：

```sh
cargo bench --bench routing
cargo bench --bench allocations
cargo bench --bench routing_load
cargo test --test performance_budgets
```

如果你要做跨框架对比，直接进入 `benchmarks/framework-compare` 修改三个示例路由，增加你关心的路径形态（带查询参数、JSON 序列化、模板渲染），再按自己的机器跑。注意：

1. 服务端和压测端尽量分开，或者至少固定 CPU 亲和性；
2. 先校验响应等价，再谈速度；
3. 用多轮中位数，而不是单轮最高值；
4. 区分“框架开销”和“业务开销”，别把数据库延迟算到框架头上。

---

## 最后

desirable 的性能并不来自“什么都不做”。它来自：

- 用数据结构解决路由匹配和参数收集的常见路径；
- 让哈希、分配和可观测性按实际启用的能力付费；
- 用提交在仓库里的基准、分配预算、soak 和 fuzz 把优化结果固定下来；
- 把“这是微基准，不是应用级保证”写进文档，避免过度承诺。

没有宏，没有提取器泛型，也没有为了性能牺牲 API 的可读性。一个普通函数，就是一条最快的路径。

- 基准套件：[benchmarks/framework-compare](https://github.com/desirable-rs/desirable/tree/main/benchmarks/framework-compare)
- 原始结果：[2026-12-23-apple-m1-pro.json](https://github.com/desirable-rs/desirable/blob/main/benchmarks/framework-compare/results/2026-12-23-apple-m1-pro.json)
- 项目主页：[desirable-rs/desirable](https://github.com/desirable-rs/desirable)
- 文档：[docs.rs/desirable](https://docs.rs/desirable)
