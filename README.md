# wechat-claw-sdk-rs

> 一个纯 Rust 编写的微信 Claw 网关 SDK，让任意宿主进程用**最少的胶水代码**连上 Claw、完成扫码登录、长轮询收消息、回复文本 / 图片 / 视频 / 文件。

<p align="left">
  <img src="https://img.shields.io/badge/rust-2024_edition-dea584?logo=rust" alt="Rust Edition" />
  <img src="https://img.shields.io/badge/license-MIT-blue" alt="License" />
  <img src="https://img.shields.io/badge/status-alpha-orange" alt="Status" />
  <img src="https://img.shields.io/badge/runtime-tokio-000?logo=tokio" alt="Runtime" />
</p>

本 crate 直接对齐上游 TypeScript 实现 [`Tencent/openclaw-weixin`](https://github.com/Tencent/openclaw-weixin) 的行为契约，给 Rust 宿主提供**同语义、同边界**的双层 API：底层裸协议 + 顶层工效化封装，按需挑选。

---

## 为什么选这个 crate

- **两套 API，不绑死**：需要极细粒度控制时用 `WeixinGateway`，要省事时用 `WeixinClawClient`。
- **零隐式状态**：不偷偷落盘、不默认接管凭证.
- **正确的长轮询语义**：客户端超时 = 空响应；`errcode=-14` 会触发会话暂停而不是盲目重试；扫码登录能处理 `scaned_but_redirect` 并切换轮询地址。
- **入站媒体一等公民**：图片 / 视频 / 文件 / 语音统一规范化为 `InboundMessage.media`，并可配置 `Memory` / `TempFile` / `Directory` / `Deferred` 多种落地策略，甚至注入自定义 handler。
- **final-only 消息语义**：高层 API 默认屏蔽 `GENERATING` 中间态快照，避免收到半成品消息。
- **CDN 双阶段上传**：发媒体时自动走 `get_upload_url` → CDN PUT → `send_message` 的两段式流程。

## 功能一览

| 能力 | 高层 `WeixinClawClient` | 低层 `WeixinGateway` |
| --- | --- | --- |
| 扫码登录（含 `scaned_but_redirect`） | `login_qr` / `wait_for_login` | `fetch_qr_code` / `poll_qr_status` |
| 账号凭证绑定 | `attach_account` / `attach_login_result` | 手动传参 |
| 长轮询收消息 | `poll_once` / `poll_messages` | `get_updates` |
| 文本发送 | `send_text` | `send_message` |
| 媒体发送（图片 / 视频 / 文件） | `send_media`（自动 CDN 上传） | `get_upload_url` + `send_message` |
| typing 状态 | `send_typing`（无票据自动降级 no-op） | `get_config` + `send_typing` |
| 入站媒体规范化 / 自动下载 | 内建 | — |
| `context_token` 自动回传 | 注入 `ContextTokenStore` 后自动 | 手动 |
| `get_updates_buf` 自动续传 | 注入 `PollCursorStore` 后自动 | 手动 |

---

## 安装

目前尚未发布到 crates.io，通过本地路径或 git 依赖引入：

```toml
[dependencies]
wechat-claw-sdk-rs = { path = "../wechat-claw-sdk-rs" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

MSRV：Rust 2024 edition（Rust **1.85+**）。

## 最小示例

扫码登录、拿到凭证即可。后续「怎么长轮询 / 怎么回发文本 / 怎么发媒体」都有可直接跑的示例，详见 [示例](#示例)。

```rust
use wechat_claw_sdk_rs::WeixinClawClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = WeixinClawClient::builder().build()?;

    let login = client.login_qr(None).await?;
    println!("请扫码: {}", login.qrcode_url);

    let session = client
        .wait_for_login(&login.session_key, Default::default())
        .await?;

    println!("account_id = {}", session.account_id);
    println!("token      = {:?}", session.token);
    Ok(())
}
```

## 示例

`examples/` 下的三个程序覆盖了日常接入里 95% 的场景：

| 示例 | 跑法 | 展示内容 |
| --- | --- | --- |
| [`qr_login`](examples/qr_login.rs) | `cargo run --example qr_login` | 扫码登录，打印凭证 |
| [`echo_bot`](examples/echo_bot.rs) | `cargo run --example echo_bot -- --help` | 长轮询 + 回声文本 + 会话暂停 / 错误处理 |
| [`send_media`](examples/send_media.rs) | `cargo run --example send_media -- --help` | 收到消息后回发本地文件（CDN 两段式上传） |

推荐用环境变量驱动：

```bash
export WEIXIN_BOT_TOKEN="<从 login_qr 拿到的 token>"
export WEIXIN_ACCOUNT_ID="bot-1"          # 可选
```

---

## 状态存储

SDK 把状态拆成三个独立 trait，宿主**按需组合**，也可以一次性实现整合 trait `StateStore`：

| Trait | 职责 |
| --- | --- |
| `CredentialStore` | 保存 / 读取 `account_id → (base_url, token, user_id)` |
| `PollCursorStore` | 持久化 `get_updates_buf`，实现断点续传 |
| `ContextTokenStore` | 缓存最近一次入站消息的 `context_token`，发送时自动回传 |

内建实现：

- `MemoryStateStore`：进程内 HashMap，测试 / demo 用。
- `FsStateStore`：落盘到目录，通过 `.state_dir(...)` 或环境变量 `WEIXIN_CLAW_STATE_DIR` 启用，会在指定根目录下创建 `weixin-claw-sdk/` 子目录。

> 老版本里对 `~/.openclaw` 的隐式回退已被**彻底删除**。没有显式配置就不会有任何状态被持久化。

## 入站媒体

`InboundMessage` 对每条入站消息暴露三层视图：

- `body`：文本正文或语音转写（纯媒体消息可能为空）。
- `media: Vec<InboundMedia>`：规范化后的媒体数组，覆盖主消息与引用消息。
- `raw`：原始 `WeixinMessage`，便于做底层兼容。

每条 `InboundMedia` 的关键字段：

| 字段 | 取值 |
| --- | --- |
| `kind` | `Image` / `Video` / `File` / `Voice` |
| `source` | `Primary`（主消息）/ `Quoted`（引用消息） |
| `role` | `Primary` / `Additional` / `Quoted` |
| `payload` | `Memory` / `TempFile` / `Stored` / `Deferred` |

落地策略通过 builder 切换（`InboundMediaPolicy` 四选一），或注入 `InboundMediaHandler` 完全接管下载结果——典型场景是直接把二进制塞进对象存储、去重表、消息队列。默认是 `Memory`。

## 低层协议 API

不需要任何封装时改用 `WeixinGateway`，原语与协议一一对应：

- `get_updates`、`send_message`、`get_upload_url`
- `get_config`、`send_typing`
- `fetch_qr_code`、`poll_qr_status`

低层会原样透传 `ret` / `errcode` 以及 `GENERATING` 流式中间态，适合做自定义流式渲染或自研状态机。

## 设计约定

- `getUpdates` 客户端超时视为**正常空响应**，不是错误。
- `errcode = -14` 触发会话暂停（`SessionPauseRegistry`），而不是普通重试。
- 扫码登录自动处理 `scaned_but_redirect` 并切到新的轮询地址。
- 高层 `poll_once` / `poll_messages` **只交付稳定消息**（`is_completed = true`）。
- 高层 `send_text` / `send_media` **只提供最终态发送**。
- `send_typing` 若服务端没给出 `typing_ticket`，安全降级为 no-op。
- 只有显式注入 `ContextTokenStore` / `PollCursorStore` 时，SDK 才会自动回传 `context_token` / 推进 `get_updates_buf`。
- `attach_*()` 表示「把账号**绑定到当前 client**」，不暗示 SDK 接管宿主生命周期。

---

## 项目结构

```
src/
├── lib.rs          # 公共 re-export 入口
├── client.rs       # 高层 WeixinClawClient
├── auth/           # 扫码登录
├── protocol/       # 低层 WeixinGateway + 协议类型
├── poller.rs       # 长轮询循环 & 会话暂停
├── inbound.rs      # 入站消息 + 媒体规范化
├── media/          # CDN 上传 / AES 加解密
├── state/          # 存储 trait + Memory/Fs 实现
└── error.rs

examples/           # qr_login / echo_bot / send_media
tests/              # client_flow / inbound_media / media_upload / protocol_api / state_fs
```

## 测试

`cargo test` 即可，所有测试走 `wiremock`，不依赖外网。覆盖协议契约、客户端流程、入站媒体策略、CDN 上传、文件状态存储。

## 项目状态

**Alpha**：API 形状仍可能调整，但核心语义（final-only、显式状态、双层 API）已稳定。尚未发布到 crates.io。行为以 `openclaw-weixin` 为契约来源，两侧保持同步。

欢迎通过 Issue / PR 讨论 API 取舍与接入场景。

## 许可

[MIT](LICENSE)
