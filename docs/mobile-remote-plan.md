# 手机端公网远程连接与 CLI 对话操作方案

状态：设计定稿（已按“聚焦 CLI 对话查看与输入”收口），尚未实现。

目标：构建一款极致聚焦的手机客户端——**只做各主机 CLI 会话的实时查看、消息输入与快捷交互**（如 Claude Code / Codex / OpenCode / Shell），不做文件树、代码编辑器或 Git 面板。手机在公网通过**一个 HTTPS/WSS 入口和一次扫码配对**连接这台电脑上的 Narel，再由这台电脑转发到本机以及已保存的 WSL / SSH remote 主机；手机不保存任何 remote 主机地址、SSH 密钥或密码，remote 主机也不开放任何公网端口。

技术选型定案：**桌面内置独立异步网关（`crates/waku-gateway`） + Rust 共享核心（`crates/waku-gateway-protocol` + `crates/waku-mobile-core` / UniFFI） + Android 原生 UI（Kotlin / Jetpack Compose + Termux `terminal-view`）**。

---

## 1. 现状与代码约束

结合仓库代码核对后的现有基础与关键约束：

| 模块 | 位置 | 代码事实与对方案的约束 |
| --- | --- | --- |
| 主机与连接管理 | `crates/waku-client/src/hosts.rs:14-38,77`、`crates/waku-client/src/process.rs:797,986`、`src/app.rs:596` | 桌面进程持有 `HostRegistry`（位于 GPUI 主线程 `Entity<Waku>` 内），为本机和每个 WSL/SSH 主机维护独立的 `DaemonSupervisor`；SSH 密钥、askpass 与 keyring 都在桌面进程内 |
| `DaemonClient` 订阅模型 | `crates/waku-client/src/client.rs:92,212-235,764` | `sessions` 是 `HashMap<(Uuid, Uuid), Sender<SequencedEvent>>` 单订阅者映射；直接复用会覆盖桌面 UI 的终端输出，**必须先改为多播 fan-out** |
| 终端恢复与流推送 | `crates/waku-core/src/terminal_state.rs:64,307-335,1076-1089`、`crates/waku-core/src/server.rs:175-184` | 终端输出走 `send_ephemeral()`，不进入 `Hub.journal`，`Hello.resumeFrom` 对终端无效；恢复必须靠 `AttachTerminal { after }` 与 `TerminalOutput { offset, reset, cols, rows, exited, data }`；实时 `terminalOutput` 事件仅含 `{ data, offset }`，不含 `cols/rows` |
| 终端退订缺失 | `crates/waku-protocol/src/protocol.rs:97-155`、`crates/waku-core/src/server.rs:423-427` | `PROTOCOL_VERSION = 19` 只有 `AttachTerminal`，无 `DetachTerminal`；通过共享 `DaemonClient` 附着远端终端后，远端 daemon 会持续推送直到进程退出或连接重建 |
| 终端元数据边界 | `crates/waku-protocol/src/protocol.rs:269-274`、`src/terminal.rs:3362-3385`、`src/app/notifications.rs:45-60` | daemon 的 `TerminalInfo` 仅含 `{ session_id, runtime_id, cwd, exited }`；`title`、`failed_exit_code`、`needs_attention` 目前仅由桌面已挂载的 `TerminalView` 持有（daemon `ShadowEvents` 内部已有 `title` 但尚未透出） |
| 终端尺寸控制 | `crates/waku-core/src/daemon.rs:335-338`、`crates/waku-core/src/server.rs:143-159` | `mirrors_desktop()` 硬编码拦截 `RemoteDesktop` 且远端同机存在 `Desktop` 时的 `ResizeTerminal` / `SetTerminalColors`（静默忽略并返回 `Ack`）；且手机窄屏直接 `ResizeTerminal` 会把桌面运行中的 TUI 重排挤烂 |
| 终端分屏模型 | `src/app/terminal_persistence.rs:7-34` | daemon 本身没有“分屏”概念，每个窗格本来就是独立 `TerminalInfo`；`SavedPane::Split` / `SavedGroup` 只是桌面 `terminal-layouts.json` 的 UI 布局，手机端可直接拍平为独立对话而不改写桌面布局 |
| `waku-core::server` 传输模型 | `crates/waku-core/src/server.rs:944-951,965-1080` | 阻塞 `accept()` + 每连接一个 OS 线程 + `MAX_CONNECTIONS = 64` + 仅 WS Upgrade，且靠 `peer_addr` 判定 `peer_is_loopback`。**不能直接面向公网，也不能放在本地反代后充当公网网关** |
| 路径与暂存边界 | `crates/waku-protocol/src/protocol.rs:113`、`crates/waku-core/src/daemon.rs:183-212` | 网关完全不转发 `WorkspaceOperation`（零文件/Git 接口暴露）；`OpenTerminal` 仅允许按桌面已注册 `projectId` 解析目录；`StagePastedFile` 单次可写 64 MiB 到 `/tmp` 且无总量配额，需在网关层加配额与只读拦截 |
| 桌面运行时与编译架构 | `Cargo.toml`、`AGENTS.md` | 仓库当前无 `tokio` 依赖（使用 `smol` + `parking_lot` + `crossbeam-channel`），`waku` 主 crate 体积大且渲染线程严禁阻塞 |

---

## 2. 架构决策

### 2.1 为什么网关独立为 `crates/waku-gateway` 且运行在桌面进程内

1. **避免击穿 `peer_is_loopback`**：本机隧道/反代转发到 `127.0.0.1` 后，公网连接的 `peer_addr` 均为回环地址，直接放进 `waku-core::server` 会导致公网被误判为本机桌面，能触发 `Shutdown` 并占满 loopback 配额。
2. **避免公网 Slowloris DoS 与反向 RPC**：`waku-core::server` 是每连接一线程的纯 WS 服务，既抗不住慢速连接，也不承载 `POST /api/pair` 和多主机聚合路由。
3. **不污染远端 daemon**：`waku-daemon` 需交叉编译为 `*-unknown-linux-musl` 部署到各远端主机；网关放桌面侧，`waku-core` 与远端 daemon 零公网代码、兼容现有 `PROTOCOL_VERSION = 19`。
4. **独立 crate 隔离 `tokio` 与主线程**：`crates/waku-gateway` 内部封装独立的 1–2 线程 `tokio` runtime（`axum` + `tokio-tungstenite`），既不把 `tokio` 依赖链污染到 120k 行的 `waku` 主 crate 增量编译，也通过**只读快照桥接**确保绝对不阻塞 GPUI 渲染线程。
5. **最小攻击面**：手机端只需要 CLI 对话与输入，网关**完全不开放 `WorkspaceOperation`（文件树/读写/Git/目录浏览）**，协议体积和权限面大幅收窄。
6. **生命周期一致**：remote 主机连接和凭据归桌面进程所有，网关随桌面启停，并配套提供“网关开启/手机在线时阻止系统休眠”开关。

### 2.2 为什么手机端选 `Rust Core (UniFFI) + Kotlin/Compose + Termux terminal-view`

1. **协议与状态机单一真源（Rust）**：`crates/waku-gateway-protocol` 与 `crates/waku-mobile-core` 用纯 Rust 编写，负责网关 WS 连接、指数退避重连、弱网断线状态机、终端 `offset` 续传与二进制帧解码、会话状态缓存、配对与协议版本协商，通过 **UniFFI** 暴露给 Kotlin（后续也可无缝生成 Swift 绑定支持 iOS）。
2. **终端与中文 IME 生产级可靠**：移动端 CLI 展示与输入最难的是 Android 各类输入法（Gboard、搜狗、微信、三星键盘）的组合输入/退格、选区复制、滚屏、双指缩放与 xterm-256color/TUI 兼容。直接采用历经十年打磨的 **Termux `terminal-view`**，再叠加聊天式原生输入栏（Command Composer），兼顾 TUI 还原度与流畅中文/语音对话输入。
3. **系统原生能力零障碍**：Android Keystore + `BiometricPrompt`、CameraX + ZXing 扫码、`ConnectivityManager.NetworkCallback` 切网检测、相册/拍照发图进 CLI、可选的前台监控服务（Foreground Service）与系统通知，全部原生 Kotlin/Compose 一等公民接入。
4. **许可证兼容**：仓库为 `GPL-3.0-only`，Termux `terminal-view` 与 Compose 均无许可证冲突。
5. **网关更轻、更安全**：无需托管 Web 静态资源，网关只暴露 `POST /api/pair` 和 `GET /ws`，直接拒绝携带浏览器 `Origin` 头的请求，天然消除跨站 WebSocket 劫持（CSWSH）。

```mermaid
flowchart LR
  subgraph Phone["Android 客户端（签名 APK，聚焦 CLI 对话）"]
    UI["Kotlin / Jetpack Compose<br/>对话列表（待处理置顶） / CLI 终端与聊天式输入栏<br/>Termux terminal-view / 发图 / Keystore / 扫码 / 前台通知"]
    Core["waku-mobile-core (Rust + UniFFI)<br/>WS 客户端 / 续传状态机 / 状态缓存<br/>复用 waku-gateway-protocol"]
    UI <--> Core
  end

  Core -->|"HTTPS /api/pair & WSS /ws<br/>(无 Origin 头)"| Edge["公网入口（TLS 终止）<br/>Cloudflare Tunnel / Caddy / Tailscale Funnel"]
  Edge -->|"127.0.0.1 转发"| GW["桌面内置异步网关（crates/waku-gateway）<br/>127.0.0.1:17420 · 独立 tokio runtime<br/>配对 / 令牌 / 限速 / 仅终端会话路由 / 输出合帧"]

  subgraph Desktop["Narel 桌面进程（GPUI 主线程）"]
    Snap["GatewayCatalog 只读快照<br/>(Arc<RwLock<...>>)<br/>主机 / 项目 / 分屏布局 / 焦点 / Attention"]
    WakuUI["Entity<Waku><br/>变更时异步推送快照，零阻塞渲染帧"]
    WakuUI -->|"单向更新"| Snap
  end

  GW -->|"只读快照"| Snap
  GW -->|"HostRegistry + DaemonClient 多播订阅"| Local["本机 daemon<br/>(纯 loopback，零改动)"]
  GW -->|"复用已有 SSH/WSL 隧道"| R1["remote daemon A<br/>(纯 loopback，零改动)"]
  GW -->|"复用已有 SSH/WSL 隧道"| R2["remote daemon B<br/>(纯 loopback，零改动)"]
```

---

## 3. 公网接入方式与传输要求

TLS 终止放在隧道或反向代理层，网关只监听本机回环地址与**固定可配置端口**（默认 `127.0.0.1:17420`，避免每次桌面重启变换端口导致 Cloudflare Tunnel / Caddy 配置失效）：

| 方案 | 公网入口 | 适用场景 | 注意事项 |
| --- | --- | --- | --- |
| Cloudflare Tunnel | `https://narel.example.com` | 无公网 IP、免运维 | 支持 WS 长连接；图片/附件上传走分块 |
| VPS + WireGuard/SSH 反向隧道 + Caddy/Nginx | `https://narel.example.com` | 有自有域名、完全可控 | 开启 WS upgrade，读/空闲超时 > 75s，传递真实 IP 头 |
| Tailscale Funnel | `https://<host>.<tailnet>.ts.net` | 已有 tailnet、最省事 | 仅 443，域名受限于 `ts.net` |
| 路由器端口转发 + DDNS + 本机 Caddy | `https://<ddns>` | 有公网 IPv4 | CGNAT 不可用，暴露家庭 IP，不推荐 |

传输约束：
- **强制 HTTPS/WSS**：Android `network_security_config.xml` 保持 `cleartextTrafficPermitted="false"`，公网只走系统信任 CA 的 TLS（私有 CA 时支持客户端证书锁定）。
- **拒绝浏览器 `Origin`**：原生客户端不带 `Origin` 头，网关收到带 `Origin` 头的 `/api/pair` 或 `/ws` 请求直接返回 403。
- **心跳与超时**：网关对手机 WS 每 20s 发 ping、75s 无入站断线（与 `waku-core::server` 对齐），反代空闲超时需大于 75s。
- **受信任代理头**：仅在桌面 Settings 显式启用“信任本机反向代理头”并指定头名（如 `CF-Connecting-IP` / `X-Forwarded-For`）时才按代理头提取客户端 IP；否则不以 `127.0.0.1` 做按 IP 封禁。

---

## 4. 核心组件与精简协议设计

### 4.1 前置改造：`DaemonClient` 多播订阅（`crates/waku-client/src/client.rs`）

桌面 UI 与网关必须能同时订阅同一个 `(session_id, runtime_id)` 的终端事件：
- 将 `ClientInner.sessions` 从 `HashMap<(Uuid, Uuid), Sender<SequencedEvent>>` 改为 `HashMap<(Uuid, Uuid), Vec<(SubscriptionId, Sender<SequencedEvent>)>>`。
- `subscribe()` 返回带 `Drop` 自动反注册的订阅句柄，`unsubscribe(id)` 只移除自身。
- 每个订阅者使用有界通道或独立转发队列；单个慢订阅者（弱网手机）队列满时仅丢弃该订阅者消息并触发重同步标记，**绝不阻塞 `DaemonClient` 读线程或影响桌面 UI**。
- 网关同时订阅每个主机的 `DaemonSupervisor::subscribe_clients()`；当某个 remote 主机断线重连换了新 `DaemonClient` 时，网关向手机广播 `HostStateChanged` 并重新挂载活跃终端订阅。

### 4.2 桌面与网关的状态桥接（`GatewayCatalog`）

为了严格满足 `AGENTS.md` “渲染帧零阻塞”原则，网关不直接访问 `Entity<Waku>`，而是通过一个线程安全的 `Arc<RwLock<GatewayCatalog>>` 读取以下数据（由桌面在对应状态变更时增量刷新）：
- **主机列表与连接状态**：`Local`、已连接的 `WSL` / `SSH` 主机，以及已保存但当前断开的主机列表（用于手机触发重连）。
- **项目归属表**：`projectId -> (HostKey, canonicalRoot, name)`（仅用于会话分组展示与 `OpenTerminal` 解析工作目录）。
- **扁平化会话索引**：整合 `TerminalLayouts`（分屏顺序、tab 编号如 `Tab 1 · 1/2`）与已挂载 `TerminalView` 的元数据（`title`、`needs_attention`、`failed_exit_code`、当前是否正在桌面可见、当前 `cols x rows`）。
- **控制指令通道**：网关向桌面发送轻量非阻塞指令（如“重连已保存主机”、“清除终端 attention 红点”），桌面异步执行后再刷新 `GatewayCatalog`。

### 4.3 共享协议 crate（`crates/waku-gateway-protocol`）

桌面与各 daemon 之间维持 `waku-protocol`（`PROTOCOL_VERSION = 19` 不变）。网关与手机核心共享极简的 `crates/waku-gateway-protocol`。

#### 版本兼容规则（独立 APK 跨版本必须平滑）
- **版本区间 + 能力协商**：
  - `Client -> Gateway`：`Hello { minProtocolVersion, maxProtocolVersion, token, deviceId, appVersion, capabilities: Vec<String> }`
  - `Gateway -> Client`：`Hello { protocolVersion, appVersion, deviceName, permissionTier, capabilities: Vec<String> }` 或 `Rejected { message, upgradeRequired: bool }`
- **前向/向后兼容**：
  - 新增字段一律带 `#[serde(default)]`；
  - 反序列化忽略未知字段，事件与响应枚举带 `#[serde(other)] Unknown` 兜底；
  - 仅在安全缺陷或破坏性调整时提高网关 `minProtocolVersion`，并返回 `upgradeRequired: true`。

#### 极简消息集合（只含主机、会话列表与 CLI 对话输入输出）
1. **主机与项目索引（仅用于分组与新建会话）**：
   - `ListHosts` → `Hosts { hosts: [{ id, name, kind, state, saved, allowed, projects: [{ id, name }] }] }`
   - `ReconnectHost { hostId }`（仅允许重连桌面已保存且授权给该设备的主机；凭据完全留在桌面）
   - 推送：`HostStateChanged { hostId, state }`
2. **扁平化 CLI 对话列表与通知流**：
   - `ListSessions { hostId?: String }` → `Sessions { sessions: Vec<SessionSummary> }`（返回 **`GatewayCatalog`（桌面分屏顺序、标题、Attention）与各主机实时 `ListTerminals` 的并集**，确保手机经 `OpenTerminal` 新建、尚未在桌面打开的 CLI 会话也立即可见并归属到对应 `projectId`）
   - `SessionSummary`：
     ```rust
     struct SessionSummary {
         host_id: String,
         project_id: Option<Uuid>,
         project_name: Option<String>,
         session_id: Uuid,
         runtime_id: Uuid,
         cwd_display: String,          // 目录名，便于手机识别
         title: Option<String>,        // 未在桌面打开时为 None，手机端回退目录名
         group_label: Option<String>,  // 如 "Tab 1 · 1/2"，保留桌面分屏来源线索
         exited: bool,
         needs_attention: bool,        // 源自桌面 OSC 9/99/777 铃声与通知
         failed_exit_code: Option<i32>,// 源自桌面 OSC 133 非 0 退出码
         last_activity_at: Option<i64>,
         last_output_preview: Option<String>, // 最近一行去 ANSI 摘要
         desktop_viewing: bool,        // 桌面当前是否正在展示该终端
     }
     ```
   - `AckSessionAttention { hostId, sessionId }`（手机点开待处理对话后，通过控制通道同步清除桌面端 `AppNotificationQueue` 红点）
   - 轻量推送：`SessionUpdated { session }`、`SessionRemoved { hostId, sessionId }`、`SessionAttention { hostId, sessionId, kind, summary }`
3. **CLI 对话操作（白名单）**：
   - `OpenTerminal { projectId, cols, rows }`（由网关将 `projectId` 解析为已注册项目根目录、生成 `sessionId`/`runtimeId` 后下发 daemon，并返回创建好的会话标识）
   - `AttachTerminal { hostId, sessionId, runtimeId, after: Option<u64> }` → `TerminalSnapshot { offset, reset, cols, rows, exited, resizeMode, data }`
   - `DetachTerminal { hostId, sessionId }`（手机退出对话页时立即通知网关取消该手机订阅）
   - `WriteTerminal { hostId, sessionId, runtimeId, data }`（对话输入或控制键）
   - `ResizeTerminal { hostId, sessionId, runtimeId, cols, rows, takeover: bool }`
   - `CloseTerminal { hostId, sessionId, runtimeId }`
   - `StageTerminalAttachment { hostId, batchId, fileName, offset, totalBytes, bytes }`（可选发图给 CLI，网关封装 `StagePastedFile` 并施加速率/容量配额）
   - 推送：
     - **终端输出流**：网关对手机端按 **30–50ms 合帧**，通过 **WebSocket Binary Frame** 发送固定二进制头（`version(1B) | kind(1B) | session_id(16B) | runtime_id(16B) | offset(8B) | rawBytes`），直接以 UUIDv4 路由无需维护有状态 `hostIdx` 映射，并省去 33% base64 膨胀与高频 JSON 解析开销；
     - `TerminalResized { hostId, sessionId, cols, rows, controlledBy }`（桌面改变尺寸或切换控制权时实时通知手机）；
     - `TerminalResyncRequired { hostId, sessionId }`（慢客户端队列溢出时触发重同步）；
     - `TerminalExited { hostId, sessionId, runtimeId }`。
4. **显式禁止**：
   - 禁止所有 `WorkspaceOperation`（不开放文件树、文件读写、Git、目录浏览、路径解析）；
   - 禁止 `Shutdown`、`OpenWorkspace`、`SaveProjects`。

### 4.4 终端续传、流控、尺寸策略与弱网安全

1. **断线续传与字节去重（防丢字 / 防重复）**：
   - 网关处理 `AttachTerminal` 时**必须先注册 `DaemonClient` 多播订阅，再转发 `AttachTerminal`**，确保快照与实时流之间不漏字节。
   - `waku-mobile-core` 为当前打开的对话维护 `lastOffset: u64`（语义与桌面 `src/terminal.rs:1126-1143` 一致，表示**该块数据的末尾字节偏移**）：
     - 收到 `TerminalSnapshot`：`reset == false` 直接追加并更新 `lastOffset = snapshot.offset`；`reset == true` 清屏、按返回的 `cols x rows` 调整视图并写入全屏重建快照。
     - 收到实时二进制输出帧（`end = offset`、`start = end - len`）：`end <= lastOffset` 直接丢弃（快照已覆盖）；`start > lastOffset` 判定出现字节缺口，立即重新发起 `AttachTerminal { after: Some(lastOffset) }`；部分重叠则切片 `&bytes[(lastOffset - start)..]` 后推进 `lastOffset = end`。
2. **输出合帧与背压保护**：
   - 网关为每个已连接手机维护有界输出队列（如 2 MiB 或 64 帧），并每 30–50ms 合并同一终端的碎片输出。
   - 若手机网络卡死导致队列满，网关立即丢弃旧帧并发送 `TerminalResyncRequired`，手机收到后发起 `AttachTerminal { after: None }` 直接跳到最新屏幕，绝不堆积数十秒延迟，也不拖慢桌面端。
3. **多端共享 PTY 尺寸策略**：
   - **跟随桌面（默认）**：当 `desktop_viewing == true` 且 `takeover == false` 时，网关忽略手机 `ResizeTerminal`，并通过 `TerminalResized` 把桌面最新 `cols x rows` 同步给手机；手机以横向滚动 / 双指缩放或纯文本阅读模式查看。
   - **适配手机（接管尺寸）**：当 `desktop_viewing == false`（桌面未打开该窗格），或用户在手机端点击“适配手机宽度”发送 `takeover: true` 时，网关下发 `ResizeTerminal`；桌面后续重新聚焦该窗格时自动恢复桌面尺寸。
   - **远端桌面锁定提示**：当目标主机是远端 SSH 主机且远端本机也运行着 Narel 桌面时，远端 daemon 的 `mirrors_desktop()` 会拦截 `ResizeTerminal`；网关在 `controlledBy: RemoteDesktop` 中明确告知手机，界面置灰接管按钮并提示“由远端桌面控制尺寸”。
4. **弱网写入安全**：
   - 对话输入与按键（`WriteTerminal`）**严禁跨断线自动重试或静默入队重放**；发送瞬间若连接不可用，立即提示发送失败并保留输入栏文字供用户确认重发，避免重连后误触发 `Enter` 或 `Ctrl+C`。
5. **桌面分屏拍平与布局隔离**：
   - 网关按 `TerminalLayouts` 中 tab 与分屏树顺序展开为扁平 `SessionSummary`，附上 `groupLabel`（如 `Tab 1 · 1/2`）。
   - 手机切换、关闭或新建终端不修改桌面 `terminal-layouts.json`。
6. **`DetachTerminal` 已知边界（`PROTOCOL_VERSION = 19`）**：
   - 手机发 `DetachTerminal` 会立刻释放网关 → 手机侧的多播订阅与带宽；但在当前 `PROTOCOL_VERSION = 19` 下，如果手机附着了一个桌面未打开的高输出远端终端，远端 daemon → 桌面的 SSH 推流会持续到该终端退出或连接重建。后续升级 `waku-protocol` 时补充 `Command::DetachTerminal` 即可彻底消除。

---

## 5. 公网安全设计（上线前提）

1. **严格配对、独立持久化与每设备令牌**：
   - **配对默认关闭**；用户在桌面 Settings 点击“配对新设备”才开启 5 分钟一次性配对窗口。
   - 桌面首次启用网关时生成持久化 `gatewayId: Uuid`，与固定端口、已配对设备表一起单独存储在 `gateway.json`（Unix `0600` / Windows 仅当前用户 DACL，不混入 `app.json`）。
   - 桌面展示二维码：`narel-pair://v1?url=https%3A%2F%2F...&secret=<128-bit>`（手动输入短码必须单次有效，且**全局累计失败 5 次立即作废并关闭配对窗口**，不依赖按 IP 限速保护短码）。
   - 手机调用 `POST /api/pair` 提交 `{ secret, deviceName }` 换取 `{ gatewayId, deviceId, token, deviceName, protocolVersion }`（256-bit 随机设备令牌，`gatewayId` 供手机区分“同一电脑更换公网域名”与“配对另一台电脑”）；桌面仅持久化 **SHA-256 令牌哈希**、设备名、允许主机列表、权限档位（完整 / 只读）、创建与最后活跃时间，WS 握手 `Hello` 时使用常量时间比对校验令牌哈希。
   - 桌面 Settings 支持**单设备立即吊销**（吊销同时立即断开该设备活跃 WS）。
2. **禁止静态回退令牌**：
   - `app.json` 中的 `DaemonExposureSettings.token` **绝不被公网网关接受**，不设静态管理员后门。
3. **传输与客户端安全存储**：
   - 令牌只放在 WS 首帧 `Hello` 消息体中，不放 URL 查询参数、不写日志、不用 Cookie。
   - 拒绝携带浏览器 `Origin` 头的请求。
   - Android 端使用 **Android Keystore** 加密存储设备令牌与网关地址，可选启用 `BiometricPrompt` 生物识别解锁。
4. **抗 Slowloris 与限速**：
   - 基于独立 `tokio` 异步 I/O，不按连接起 OS 线程；限制未认证并发连接数（32）与总连接数（64），握手 + 首帧 `Hello` 总超时 5 秒。
   - 配对接口有全局频率上限 + 5 次失败熔断；WS 鉴权失败指数退避（配置受信任代理头时按真实 IP，未配置时按全局令牌桶限流，不误杀已认证连接）。
5. **最小权限边界**：
   - 配对授权页明确提示：**授予对话输入权限（`WriteTerminal` / `OpenTerminal`）等价于授予该主机的完整 OS Shell 权限**。
   - 支持每设备配置**允许访问的主机白名单**与**只读围观档位**。
   - 网关完全不暴露 `WorkspaceOperation`；`OpenTerminal` 仅接受已授权主机上已注册的 `projectId`。
   - **只读档位白名单**：仅放行 `ListHosts`、`ListSessions`、`AckSessionAttention`、`AttachTerminal`、`DetachTerminal`；拦截一切 `WriteTerminal`、`OpenTerminal`、`CloseTerminal`、`ResizeTerminal`、`StageTerminalAttachment`。
   - **附件上传配额**：`StageTerminalAttachment` 在只读档位禁用；普通档位限制单文件 ≤ 20 MiB、单设备滑动窗口配额（如每小时 200 MiB），防止填满宿主机 `/tmp`。
6. **审计日志**：
   - 本机审计日志记录配对开启/成功/失败/熔断、设备连接/断开、鉴权失败、吊销、目标主机与越权拦截事件，严禁输出任何 secret 或 token 原文。

---

## 6. 手机端产品与交互设计（极简双视图：对话列表 + CLI 对话页）

不堆砌多余 Tab，整体像一款专门连接自己所有 CLI Agent 的聊天工具，总共 **2 个主页面 + 1 个轻量设置页**：

### 6.1 页面 1：CLI 对话列表（首页）
- **顶部状态栏**：当前电脑网关在线状态 / 延迟 + 主机筛选胶囊（`全部` / `Local` / `WSL` / `SSH`）+ 右上角「连接与设置」图标。
- **置顶「待处理」区块**：有新审批请求（铃声 / OSC 通知）或命令出错退出的 CLI 会话自动置顶，一眼看到哪个 Agent 等你回复，点击直达。
- **扁平会话列表**：按 `主机 → 项目` 分组展示所有拍平后的 CLI 会话卡片，显示标题/当前程序、`Tab 1 · 1/2` 来源角标、状态点（运行中 / 空闲 / 待处理 / 已退出）以及最近一行输出摘要。
- **右下角 `+`**：选择 `主机 + 项目` 直接新建一个 CLI 终端会话。

### 6.2 页面 2：CLI 对话页（核心主界面）
点击任意会话即进入全屏 CLI 对话页：
- **顶部栏**：
  - 当前会话名 + 主机/项目副标题；
  - 同项目兄弟窗格快速切换胶囊（桌面分屏的两个 CLI 可一键来回切）；
  - **显示模式切换**：
    - **跟随桌面（默认，桌面正在看时）**：保持桌面列宽不挤烂电脑画面，支持双指缩放与横向平滑滚动；
    - **适配手机（接管尺寸）**：桌面未看时自动建议或一键切换，按手机宽度重排，Claude Code / Shell 阅读最自然；
    - **纯文本阅读/复制模式**：将当前输出抽为自动换行的纯文本，轻松阅读 AI 长回复并选中复制文本/链接。
  - 更多菜单（结束当前 CLI 会话，带目标主机名二次确认）。
- **中间内容区**：
  - Termux `terminal-view` 实时渲染 CLI 输出（断线重连期间保留最后一帧画面，顶部细条提示「重连中…」，不白屏闪烁）。
- **底部输入区（以「发对话」为核心）**：
  - **默认：原生聊天输入栏（Command Composer）**：
    - 多行原生输入框，流畅使用手机中文输入法、系统语音听写、光标回改、长文本粘贴；点「发送」以 bracketed paste + `\r` 发给 CLI。
    - 输入框上方一条轻巧的**快捷操作胶囊**：`Enter`、`y`、`n`、`Esc`、`Ctrl+C`、`↑`、`↓`、`Tab`（支持自定义常用回复宏如 `继续`）。
    - 输入框左侧提供**发图按钮**（选截图/拍照 → 压缩并经 `StageTerminalAttachment` 上传到目标主机 → 自动粘贴路径进 CLI，适合远程给 AI 看报错截图）。
  - **一键切直通键盘（Direct PTY）**：操作交互式菜单 / 方向键选项 / vim 时一键切换，软键盘上方固定扩展键栏（`Esc`、`Tab`、`Shift+Tab`、`Ctrl`、`Alt`、`↑↓←→`、`Ctrl+C`、`粘贴`）。

### 6.3 页面 3：连接与设置（右上角入口）
- **电脑网关管理**：扫码配对新电脑、多台电脑切换、查看协议版本与权限档位（完整 / 只读）。
- **远端主机状态**：列出 Local / WSL / SSH 主机在线状态，支持一键触发「重连已保存主机」。
- **轻量偏好**：字体大小、深/浅色主题、终端常亮、生物识别锁、自定义快捷回复胶囊、可选「后台通知监控模式」（Android Foreground Service 维持轻量心跳，CLI 等回复时推系统通知并一键直达该对话）。
- **桌面端配套**：桌面 Settings 远程网关页提供“开启网关/手机在线时阻止系统休眠”开关（Windows `SetThreadExecutionState` / macOS `IOPMAssertion`）。

### 6.4 工程结构与构建

```text
crates/
  waku-gateway-protocol/   # 极简网关 ↔ 手机共享协议（版本协商、会话列表、二进制终端帧）
  waku-gateway/            # 桌面内置独立异步网关（axum + tokio-tungstenite，独立 runtime）
  waku-mobile-core/        # Rust 移动端核心（WS 客户端、续传状态机、状态缓存、UniFFI 导出）
mobile/
  android/                 # Kotlin + Jetpack Compose + Termux terminal-view + CameraX/Keystore
```

- 工具链：Rust + Android NDK targets（`aarch64-linux-android`、`x86_64-linux-android`）、`cargo-ndk` + `uniffi-bindgen`、JDK 17+、Android SDK / Gradle。
- 分发：输出签名 `.apk`，随 `gaoxiang89/waku-droid` 的 GitHub Releases 附带发布。

---

## 7. 分阶段实施计划

### Phase 1：`DaemonClient` 多播改造（前置依赖）
- 修改 `crates/waku-client/src/client.rs` 支持同一 `(session_id, runtime_id)` 多订阅者与 `Drop` 自动反注册，慢订阅者不阻塞读线程。
- 单元测试：多订阅者同时收事件、单订阅者断开/满队列不影响其他订阅者、重连后订阅清理正常。

### Phase 2：共享协议 crate + 桌面内置网关（安全底座）
- 新建 `crates/waku-gateway-protocol`（版本区间、能力协商、二进制终端帧编解码、前向兼容反序列化测试）。
- 新建 `crates/waku-gateway`（独立 `tokio` runtime，默认监听 `127.0.0.1:17420`）：
  - `gateway.json` 独立持久化（`gatewayId`、端口、设备 SHA-256 哈希）、配对窗口（默认关、5 分钟 TTL、一次性、全局 5 次失败熔断）、单设备即时踢线吊销、拒 `Origin`、限速、审计日志；
  - `GatewayCatalog` 只读快照桥接（零阻塞 GPUI 主线程）；
  - `ListHosts` / `ReconnectHost` / `ListSessions`（合并 `GatewayCatalog` 与各主机实时 `ListTerminals`）/ `AckSessionAttention` / 终端多播 + 30–50ms 合帧 + 满队列重同步 + `TerminalResized` 推送 / `OpenTerminal`（按 `projectId`）/ `StageTerminalAttachment` 配额 / 只读档位。
- 桌面 Settings 新增“远程网关 / 已配对设备”页面（配对二维码、设备列表、吊销、允许主机、权限档位、受信任代理配置、防休眠开关）。
- 验收：集成测试客户端经网关操作本机与远端主机 CLI，验证全部安全、流控与并发边界。

### Phase 3：Rust 移动核心 + Android 客户端
- 实现 `crates/waku-mobile-core`（UniFFI 接口、WS 客户端、指数退避重连、`AttachTerminal { after }` 续传与 `offset` 去重/缺口检测、二进制帧解码、弱网防误重发状态机）。
- 实现 `mobile/android`（Kotlin / Jetpack Compose + Termux `terminal-view`）：
  - 扫码配对（CameraX + ZXing）、Keystore/Biometric 存储、`ConnectivityManager.NetworkCallback` 切网即刻重连；
  - 对话列表首页（待处理置顶 + 主机筛选 + 分屏拍平会话卡片 + 新建 CLI 会话）；
  - CLI 对话页（三显示模式 + 默认原生聊天输入栏 Command Composer + 快捷操作胶囊 + 发图进 CLI + 一键切直通键盘 + 兄弟窗格切换）；
  - 连接与设置页 + 可选前台监控通知服务。
- 验收：真实 Android 手机经公网 `wss://`（Cloudflare Tunnel / Caddy）连接，实测中文/语音给 Claude Code 发对话、发截图、切后台与 Wi-Fi/5G 切换续传、桌面与手机同看同一 TUI、远端主机断连重连。

### Phase 4：演进优化、文档与发布集成
- 后续协议升级补充 `Command::DetachTerminal` 与透出 `ShadowEvents.title`（让桌面未打开的远端终端也能显示实时标题）。
- 补充公网部署示例（Cloudflare Tunnel、Caddy、Tailscale Funnel 配置与超时参数），更新 `docs/remote.md` 与 `locales` 文案。
- 如需 CI 自动构建签名 APK，遵循 `AGENTS.md` 流程：先将 workflow 变更合入 `gaoxiang89/main`，再按版本发布流程打 tag。

---

## 8. 验收测试清单

- **多播订阅与隔离**：桌面 UI 与手机同时订阅同一远端终端均收到完整输出；手机高延迟或队列满时仅触发手机 `TerminalResyncRequired`，桌面帧率与输出零卡顿。
- **终端恢复与合帧**：手机记录 `offset` 断线后产生大量输出，重连 `AttachTerminal { after }` 精确续传；存在字节缺口自动重同步；超出 2 MiB ring buffer 时收到 `reset == true` 正确重建屏幕；大日志输出不导致手机积压延迟。
- **尺寸协同**：桌面展示终端时手机默认不改 PTY 尺寸，桌面拖动分屏后手机收到 `TerminalResized` 同步新列宽；手机点击适配尺寸生效且桌面重新聚焦后恢复；远端存在本地桌面时手机正确提示锁定状态。
- **分屏拍平与布局隔离**：桌面 2–3 窗格分屏时 `ListSessions` 按序展开并带 `groupLabel`；手机新建/切换/关闭终端不破坏桌面 `terminal-layouts.json`。
- **弱网写入安全**：断网瞬间在手机发送对话或按 `Ctrl+C`，立即提示未送达并保留输入栏内容；网络恢复后不会静默重放旧按键。
- **协议兼容**：旧版 APK 收到带新增字段或未知事件的新版网关消息不崩溃；网关提高 `minProtocolVersion` 时旧版 APK 明确收到 `upgradeRequired` 提示。
- **信任与安全边界**：经 `127.0.0.1` 代理转发的请求无法触发 `Shutdown` / `OpenWorkspace` / `SaveProjects` 或任何 `WorkspaceOperation`；带浏览器 `Origin` 头返回 403；`app.json` 静态 token 被拒。
- **配对与吊销**：未开配对窗口拒绝配对；配对码过期、重放、全局第 5 次错误立即作废；吊销设备立即踢断活跃 WS 且重连被拒。
- **权限隔离**：未授权主机或非法 `projectId` 返回拒绝；只读设备拦截一切终端写/开关/尺寸接管/发图操作；附件上传超配额被拒。
- **抗 Slowloris**：64 条不发 `Hello` 的空连接在 5 秒内被清理，不影响桌面端本机 daemon 连接。
- **Android 真机体验**：原生聊天输入栏中文/语音发送对话与直通键盘均正常；选图/拍照发给远端 CLI 正常；Wi-Fi ↔ 5G 切网秒级续传；Keystore 重启免配对；前台监控模式收到 `SessionAttention` 通知并一键跳达对应对话。

---

## 9. 已知取舍与边界

- **依赖桌面运行**：桌面关闭或电脑关机时网关与所有 remote 连接停止（已通过“网关防休眠开关”缓解电脑自动休眠问题）。未来若需电脑无头常驻，可将 `waku-gateway` 与 `HostRegistry` 下沉为独立后台服务，协议与手机端无需推倒重来。
- **多一跳延迟**：链路为 `手机 → 公网入口 → 电脑网关 → SSH/WSL → remote`，CLI 对话交互延迟完全可接受。
- **严格聚焦 CLI 对话**：手机端不做文件浏览/编辑与 Git 面板，一方面体验更专注，另一方面网关零 `WorkspaceOperation` 暴露，安全边界与开发量显著收窄。
- **Android 优先、iOS 预留**：核心协议与状态机全部沉淀在 `waku-mobile-core`（Rust + UniFFI），后续扩展 iOS 只需补 SwiftUI + SwiftTerm 视图层，无需重写任何网络、重连与协议逻辑。
---

## 10. 公网接入落地与隧道方案（2026-01 实测）

### 10.1 当前采用的拓扑

公网入口在 VPS 上，网关只在桌面电脑上监听回环；家宽无公网 IPv4（移动 CGNAT），因此由桌面主动向 VPS 建立出站隧道：

```mermaid
flowchart LR
  P["手机<br/>waku-mobile-core (rustls)<br/>只认 https:// / wss://"]
  V["VPS 66.253.42.228<br/>Caddy :443（Let's Encrypt）<br/>narel.webai.xin"]
  T["出站隧道<br/>（桌面主动建立）"]
  D["家里 Windows 桌面<br/>narel-gateway 127.0.0.1:17420<br/>+ 本机/WSL/SSH remote daemon"]

  P -->|"HTTPS /api/pair + WSS /ws"| V
  V -->|"隧道转发到 127.0.0.1:17420"| T
  T --> D
```

- 域名：`narel.webai.xin` A 记录 → `66.253.42.228`（Cloudflare DNS，仅 DNS 不代理，Caddy 自行签 Let's Encrypt 证书）。
- Caddy 站点块：`reverse_proxy 127.0.0.1:17420 { flush_interval -1 }`，Caddy 自动附加 `X-Forwarded-For`。
- 桌面端 Settings 目标配置项（UI 尚未实现）：开启远程网关（固定 `127.0.0.1:17420`）、Public URL 填 `https://narel.webai.xin`、Trusted Proxy Header 填 `X-Forwarded-For`、开启阻止休眠；网关配置里没有写死任何域名，`publicUrl` 由每个用户自行配置。

### 10.2 加密层次

| 段 | 加密 | 说明 |
| --- | --- | --- |
| 手机 ↔ VPS | TLS 1.2/1.3（Let's Encrypt，系统 CA 信任） | 设备令牌 256-bit 只在 `Hello` 帧 body，不放 URL、不写日志；证书校验已实测通过 |
| VPS 内部 | 回环明文 | Caddy → `127.0.0.1:17420` → 隧道守护进程，仅本机内部 |
| 桌面 ↔ VPS | 隧道自身加密（SSH / frp TLS+QUIC / WireGuard） | 出站建立，VPS 上 17420 只绑回环，公网只暴露 443 |
| 桌面内部 | 回环/IPC | gateway ↔ daemon |

TLS 终止在自己控制的 VPS，不经过 Cloudflare/Tailscale 等第三方边缘；VPS 或桌面被拿到 root 才可能读到明文。

### 10.3 隧道方案对比与选择

| 方案 | 传输 | 成熟度 / 体积 | 自动重连 | 评价 |
| --- | --- | --- | --- | --- |
| `ssh -N -R`（当前联调用） | SSH over TCP | 系统自带，零安装 | 无（需 autossh / 计划任务） | 最省事；但 WSS(TCP) 套在 SSH(TCP) 上有 TCP-over-TCP 丢包放大，手动保活 |
| **frp（frps + frpc，QUIC 模式）** | QUIC / KCP（UDP） | 成熟、国内常用；单二进制约 15 MB | 自带 | **推荐主隧道**：避开 TCP-over-TCP，自带重连与健康检查，配置约 10 行 |
| Tailscale 私有组网 | WireGuard（UDP） | 成熟；桌面已装，VPS 需加装 | 自带、后台服务常驻 | 零配置备选；控制面/DERP 在境外，国内偶发抖动（本机 netcheck 最近 DERP 为洛杉矶 184ms） |
| rathole | TCP | 单二进制约 2 MB | 自带 | 极简，但只有 TCP，不解决丢包放大 |

不选择 Tailscale Funnel 作为主力：依赖境外边缘且 `ts.net` 在国内易受干扰；手机若改为加入 tailnet 走 `100.x` 则必须安装 Tailscale App，与 V2rayNg 争抢 Android 唯一的 VpnService 槽位，不可行。手机只做普通 HTTPS/WSS 出站，与 V2rayNg 不冲突。

**推荐组合（不引入客户端选择）**：

- 手机端永远只连一个固定入口 `https://narel.webai.xin`，不在 App 内做多隧道选择。
- 主隧道：frp QUIC，VPS 上暴露 `127.0.0.1:17420`。
- 备用隧道：`ssh -R` 绑定 VPS `127.0.0.1:17421`；Caddy 配多上游自动故障转移：

```caddyfile
narel.webai.xin {
    reverse_proxy 127.0.0.1:17420 127.0.0.1:17421 {
        lb_policy first
        lb_try_duration 5s
        fail_duration 30s
        flush_interval -1
    }
}
```

主隧道拨号失败时 Caddy 在 5 秒内切到备用并标记失败上游 30 秒，客户端无感知。三条隧道同时常驻收益有限且增加攻击面与排障成本，Tailscale 仅作临时应急。

### 10.4 稳定性实测与限制

- 桌面 → VPS `ping`（10 包）：**0% 丢包，min 166ms / avg 212ms / max 541ms**，抖动较大；链路为广东移动 → 纽约住宅 DSL（Speakeasy，PTR `dsl253-042-228.nyc1.dsl.speakeasy.net`）。
- VPS 规格：961 MB 内存（可用约 509 MB）、load 0.04、实测 uptime 9h23m（近期重启过）。跑文本终端流量（几 KB/s）足够，但在线率受住宅 DSL 供电/线路影响。
- 心跳：网关 20s ping / 75s 无入站断开；SSH `ServerAliveInterval=30 × 3`；20s 心跳可顶住常见 NAT 超时，空闲不掉线。
- 手机切 Wi-Fi/4G 可能断链，`waku-mobile-core` 已实现切网探测、指数退避与按偏移量续传，仍需真机验证。
- 换隧道只解决丢包放大与自动重连；要降低延迟、提高在线率需换云 VPS（香港/日本/新加坡或国内备案域名；国内地域 80/443 需 ICP 备案，可用高位端口 + DNS-01 证书）。

### 10.5 已落地与未落地

已落地（本节历史公网冒烟针对独立网关，不能代替 Android 真机验收）：

- `crates/waku-gateway`：独立 tokio/axum 网关，默认 `127.0.0.1:17420`；配对窗口（默认关、5 分钟一次性、全局 5 次失败熔断）、令牌只存 SHA-256、拒 `Origin`、并发上限 32/64、Hello 5s 超时、20s/75s 心跳、只读档位、主机白名单、附件 20 MiB 与 200 MiB/小时配额、35ms 合帧二进制帧、队列满 `TerminalResyncRequired`、吊销即踢线、`gateway.json` 原子写入与 `0600`、审计日志；9 个集成测试通过。
- `narel-gateway` 独立开发二进制（复用或拉起本机 daemon），仅用于开发与公网冒烟。
- VPS：Caddy 的 `narel.webai.xin` 站点与证书、DNS 记录已配置并验证。
- 端到端冒烟已通过：公网 HTTPS 配对 → WSS `Hello`（full、4 项能力）→ `ListHosts`（local、项目 `waku-droid`）→ `OpenTerminal` → `AttachTerminal` 快照 → `WriteTerminal` 回显收到二进制终端帧 → `CloseTerminal`。测完已清空测试设备并关闭配对窗口。当前独立网关与 SSH 隧道均已停止，公网返回 502。

- 桌面进程内置网关及 Settings → Remote Gateway：多主机目录、启停、Public URL、配对二维码、设备列表和吊销。
- `waku-mobile-core` 与 [Android 客户端](../mobile/android/README.md)：终端画布、输入、配对确认、设备凭据、附件与可选监控。公网入口必须使用 HTTPS；桌面端生成的 HTTP 回环地址不能直接用于手机配对。

未落地或待验收：

- 桌面设备主机白名单编辑、远端桌面尺寸锁定状态和桌面恢复尺寸仍需联调。
- frp 主隧道部署与 Caddy 多上游故障转移配置。
- 按第 8 节用真实 Android 手机验证内嵌网关的公网 WSS、中文/语音、拍照、网络切换、SSH/WSL 重连、双端同看和通知跳转。
- 隧道自启动/保活（目前为手工 `ssh -R`，断线后公网返回 502）。
