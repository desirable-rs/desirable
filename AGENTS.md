# desirable 开发与发布规范

适用于整个仓库。按用户本次要求确定操作范围，默认只做必要的改动和验证。项目兼容性以 [升级指南](docs/upgrading.md) 为准，发版顺序遵循 [ROADMAP](ROADMAP.md#release-process)，CI 命令以 [rust.yml](.github/workflows/rust.yml) 为准。

## 操作范围

| 用户指令 | 默认执行范围 |
| --- | --- |
| 开发、修复、优化 | 修改代码和相关测试、文档，验证后保留工作区改动 |
| 提交 | 仅将本次变更提交到本地当前分支，报告短 SHA 和工作区状态 |
| 推送 | 核对目标分支和全部待推送提交，只推送指定分支，保留未提交改动 |
| 准备发版 | 确定候选版本，更新版本和文档，执行本地检查，列出剩余步骤 |
| 发版、发布新版本 | 按下文完整流程执行，包括版本提交、推送、标签、GitHub Release 和 crates.io 发布 |

组合指令按指定范围执行。用户限定了版本、分支、平台或仅演练时，遵守该限制。已明确授权的步骤无需重复确认。目标不明、存在无关的待发布提交或版本冲突时，先说明具体差异，只暂停受影响的操作。

## 日常开发

1. 开始前运行 `git status --short --branch`、`git diff`、`git diff --cached`，区分已有工作与本次任务。先阅读相关实现、测试和公开文档。
2. 修复缺陷时优先用失败测试复现，再验证修复。里程碑功能先在 [设计目录](docs/superpowers/specs/) 记录行为、失败路径、兼容性和验收用例。保持改动聚焦，避免夹带重构、依赖升级或全仓格式化。
3. 纯逻辑用模块内 `#[cfg(test)]`，异步测试用 `#[tokio::test]`。跨模块行为放入 `tests/`。可用 `TestClient` 快速验证，涉及 HTTP 协议、流式传输或连接生命周期时用 `TestServer` 走真实套接字。
4. 修改公开行为时同步检查 README、示例、rustdoc 和升级说明。性能改动记录可复现的输入、命令、前后数据和指标范围。沿用 `benches/` 和 `tests/performance_budgets.rs` 中适用的基准与预算。
5. 交付时概括变更、实际通过的检查、未运行或失败的检查及原因。区分本地验证与远端 CI，不能把未执行的步骤报告为通过。

### Rust 约定

- Rust 2024，MSRV 由 [Cargo.toml](Cargo.toml) 的 `rust-version` 指定，当前为 1.88。按 [rustfmt.toml](rustfmt.toml) 使用 2 空格缩进。导入分组顺序为标准库、外部 crate、项目模块。项目内用 `crate::`，父模块用 `super::`。
- 类型和枚举变体用 `PascalCase`，函数、模块和变量用 `snake_case`，常量用 `SCREAMING_SNAKE_CASE`。内部实现保持私有，公开模块和重导出集中在 `src/lib.rs`。公开 API 写 `///` 文档，说明错误和用法，适当使用 `#[must_use]`。
- 端点使用 `crate::Result`，成功类型默认为 `Response`。其他返回值用 `crate::Result<T>`，通用内部错误可用 `AnyResult<T>`。沿用 `thiserror`、`missing_param`、`invalid_param`、`error_msg` 和 `HyperRequest` / `HyperResponse`。客户端错误文案遵守 `Error::public_message()` 的可见性规则。
- 保持普通函数和闭包处理器。异步中间件沿用 `async-trait` 和 `Arc<dyn Middleware>`。避免阻塞执行器、跨 `.await` 持有同步锁或无界缓冲。热路径优先借用，保留背压、取消和优雅关闭语义。
- 默认构建保持轻量。可选能力用 Cargo feature 隔离，新增默认依赖遵循 [依赖策略](ROADMAP.md#dependency-policy-3x-and-beyond)。变更安全边界时检查 [威胁模型](docs/threat-model.md)。疑似漏洞按 [SECURITY.md](SECURITY.md) 私下报告，避免公开敏感细节或提交凭据。

## 验证

从仓库根目录运行。按改动选择检查，命令中的测试名和 feature 替换为实际目标。任何检查失败都要查看原因，修复后重跑该项，不能只看最后一条命令的退出码。

| 改动 | 检查 |
| --- | --- |
| 仅 Markdown | 检查链接、示例命令和 `git diff --check`。README 与 `src/lib.rs` 引用的指南含 Rust 示例时，运行相应的 `cargo test --doc` |
| Rust 代码 | 先运行 `cargo test test_name -- --nocapture` 或 `cargo test --test request_helpers` 等相关测试，再执行下方常规检查 |
| 可选功能 | 单独启用受影响的 feature，例如 `cargo test --no-default-features --features compression`，再验证全功能组合 |
| 路由匹配 | 额外运行 `cargo test --manifest-path tests/route_oracle/Cargo.toml --target-dir target/route-oracle` |
| 示例 | 执行下方 examples 工作区检查。手动启动示例用 `(cd examples && cargo run -p example-hello -- dev)` |

常规 Rust 检查。需要格式化时运行 `cargo fmt` 并复核差异。

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo test --all-features
git diff --check
```

示例是独立工作区。

```sh
(cd examples && cargo check --workspace --all-targets &&
  cargo test --workspace --all-targets &&
  cargo clippy --workspace --all-targets -- -D warnings)
```

## Git 规范

- 日常任务沿用当前分支。新建分支时从约定的基线切出，使用 `类型/简短英文描述`，例如 `fix/split-cookie-fields`。默认稳定发布分支为 `main`。尊重远端保护规则，要求 PR 时通过 PR 合并。
- 一次提交解决一个独立问题，包含对应的测试和文档。用 `git add -- <路径>` 或 `git add -p` 精确暂存。提交前检查 `git diff --cached --check` 和 `git diff --cached`，保留用户已有的暂存与未暂存内容。提交后核对 `git show --stat -1` 和 `git status --short --branch`。
- 提交标题使用英文祈使句，格式为 `type(scope): summary`，可省略 scope。常用类型有 `feat`、`fix`、`perf`、`refactor`、`test`、`docs`、`build`、`ci`、`chore`。破坏性变更使用 `!`，正文用 `BREAKING CHANGE:` 说明影响和迁移方式。发版提交在标题末尾附 `(X.Y.Z)`。
- 推送前核对远端和上游分支，用 `git fetch` 刷新远端引用，再用 `git log --oneline '@{upstream}..HEAD'` 检查待推送内容。无上游时先明确远端与目标分支。发生分叉时保留双方历史，禁止用强推覆盖远端。未经授权不改写已有提交、不丢弃本地改动。已发布标签保持不可变。
- PR 写明目的、用户可见变化、兼容性、验证结果及风险。推送后按实际 SHA 查看 CI，报告链接和状态。

示例提交标题

```text
fix(session): read cookies across repeated fields
perf(compression): bound gzip work per poll
docs: document the release workflow
feat!(router): remove the deprecated routing API (X.Y.Z)
```

## 稳定版发布清单

### 1. 确定范围和版本

- 核对目标仓库和分支，执行 `git fetch origin --tags`。在创建新标签前记录上一个可达的稳定标签，检查从该标签到候选提交的全部变更，包括尚未提交的本次改动。
- 对照 GitHub Releases 和 crates.io 核实上次发布状态。确认目标版本尚未占用，核对 GitHub 和 crates.io 发布权限，禁止输出令牌。未指定版本时按本次变更中影响最大的兼容性级别递增。
- **Patch** 用于兼容修复或文档更正。**Minor** 用于向后兼容的新能力。**Major** 用于移除或不兼容地修改公开 API 或行为。任何行为变化，包括修复，都在变更日志开头写升级提示。提高 MSRV 时同步更新 CI、README 和发布说明。

```sh
baseline=$(git describe --tags --abbrev=0 --match 'v[0-9]*' --exclude '*-*' HEAD) &&
  git log --oneline "$baseline"..HEAD &&
  git diff --stat "$baseline"..HEAD
```

确认 `baseline` 是上个稳定版本。若选中了预发布标签、正在恢复一次发布或历史不完整，先核对正确基线。

### 2. 准备版本提交

- 更新根 `Cargo.toml` 的版本、[CHANGELOG.md](CHANGELOG.md) 的版本日期和 `v旧版...v新版` 比较链接、[ROADMAP.md](ROADMAP.md) 的更新日期与发布记录。说明覆盖上个标签以来的全部用户可见变化。
- 核对 README 安装示例、[升级指南](docs/upgrading.md)、示例和支持版本。大版本增加 `docs/migration-N.md`，同步 `Cargo.toml` 的 `include` 和 `src/lib.rs` 的文档测试入口。
- 根库的 `Cargo.lock` 按 `.gitignore` 保持未跟踪。用 Cargo 同步下列四个受 Git 跟踪的锁文件，核对每份锁文件中 `desirable` 的版本与根包一致，避免无关升级。

```sh
(
  for dir in examples benchmarks/framework-compare tools fuzz; do
    cargo update --workspace --manifest-path "$dir/Cargo.toml" || exit 1
  done
)
```

### 3. 验证并锁定发布提交

运行常规 Rust 检查、示例工作区检查、受影响的单独 feature 和对应专项测试，再执行以下检查。MSRV 命令使用当前声明版本。只有计划内的大版本破坏性变更才在最后一条命令追加 `--release-type major`。

```sh
cargo build --verbose
cargo build --all-features --verbose
cargo +1.88 check --all-features --all-targets
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo deny --all-features check advisories
cargo semver-checks --all-features --baseline-rev "${baseline:?请先确认上个稳定版本标签}"
```

仅准备发版时到此为止，列出待提交文件和后续发布步骤。完整发版时，每个版本只创建一个专属发版提交，保留之前的开发提交。需要 PR 时，以合并后实际进入发布分支的提交为准。

用 `git rev-parse HEAD` 记录完整 SHA，确认 `git status --porcelain` 为空，检查 `cargo package --list` 的打包内容并运行 `cargo publish --dry-run --registry crates-io`。检查失败时先修复并重新验证，禁止用 `--allow-dirty` 或 `--no-verify` 绕过。

### 4. 按顺序发布并核验

1. 在已验证的 SHA 上创建 `vX.Y.Z` 标签。推送发布分支和该标签，逐个指定引用，避免推送其他标签。核对远端标签解析出的提交与发布 SHA 一致，确认该 SHA 的 [Rust CI](.github/workflows/rust.yml) 通过。
2. 从同一标签创建 GitHub Release，正文取对应版本的变更日志和升级提示。使用 GitHub CLI 时加 `--verify-tag` 防止自动创建错误标签。最新稳定版标记为 `Latest`。
3. 再次确认工作区干净，`HEAD`、标签与已验证 SHA 相同。从根目录执行 `cargo publish --registry crates-io`。检查 crates.io 上的包名和实际版本。
4. 回报版本、SHA、标签、CI、GitHub Release 和 crates.io 链接。任一环节失败时记录已完成步骤，核对远端状态后从未完成处恢复。已公开的版本保持不可变，后续修复另发新版本。撤回版本或删除远端引用需要单独授权。
