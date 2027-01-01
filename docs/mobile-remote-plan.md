# 手机端公网远程连接方案（NSH 全 Rust 原生方案）

状态：设计草案（已按代码审核修订，移动端选型确定为 NSH 全 Rust 原生方案），尚未实现。

目标：手机端使用 **[NSH（Native Shell）](https://nsh.dev/)** 编写全 Rust 原生
Android 应用，在公网通过**一个 HTTPS/WSS 入口和一次扫码配对**连接这台电脑上的
Narel，再由这台电脑转发到本机以及已保存的 WSL / SSH remote 主机。手机不保存
任何 remote 主机的地址、SSH 密钥或密码，remote 主机也不开放任何公网端口。

## 1. 现状与约束

结合代码核对后的现有基础与关键约束：

| 模块 | 位置 | 代码事实与对方案的约束 |
| --- | --- | --- |
| 主机与连接管理 | `crates/waku-client/src/hosts.rs:14-38,77`、`crates/waku-client/src/process.rs:851` | 桌面进程持有 `HostRegistry`，为本机和每个 WSL/SSH 主机维护独立的 `DaemonSupervisor`；SSH 密钥、askpass 与 keyring 都在桌面进程内 |
| `DaemonClient` 订阅模型 | `crates/waku-client/src/client.rs:94,215-232` | `sessions` 是 `HashMap<(Uuid, Uuid), Sender<SequencedEvent>>` 单订阅者映射；直接复用会覆盖桌面 UI 的终端输出，**必须先改为多播 fan-out** |
| 终端恢复机制 | `crates/waku-core/src/terminal.rs:341-445`、`crates/waku-core/src/server.rs:175-184`、`crates/waku-core/src/daemon.rs:285-303` | 终端输出走 `send_ephemeral()`，不进入 `Hub.journal`，`Hello.resumeFrom` 对终端无效；恢复必须靠 `AttachTerminal { after: Some(offset) }` 与 `TerminalOutput { offset, reset, data }` |
| 终端尺寸控制 | `crates/waku-core/src/daemon.rs:335-338`、`crates/waku-core/src/server.rs:143-159` | `mirrors_desktop()` 硬编码只拦截 `RemoteDesktop` 且同机有 `Desktop` 的情况；手机窄屏直接发 `ResizeTerminal` 会把桌面运行中的 TUI 重排挤烂 |
| 终端分屏模型 | `src/app/terminal_persistence.rs:6-34`、`crates/waku-protocol/src/protocol.rs` | daemon 本身没有“分屏”概念，每个窗格本来就是独立 `TerminalInfo { session_id, runtime_id, cwd, exited }`；`SavedPane::Split` / `SavedGroup` 只是桌面 `terminal-layouts.json` 的 UI 布局。手机端可直接拍平为独立会话而不改 daemon、不破坏桌面分屏 |
| `waku-core::server` 传输模型 | `crates/waku-core/src/server.rs:949-956,1029-1094,1236,1296` | 阻塞 `accept()` + 每连接一个 OS 线程 + 5s 读超时 + `MAX_CONNECTIONS = 64` + 仅支持 WebSocket Upgrade；且靠 `peer_addr` 判定 `peer_is_loopback`。**不能直接面向公网，也不能放在本地反代后充当公网网关** |
| 工作区路径边界 | `crates/waku-core/src/daemon.rs:175,180-182` | `WorkspaceOperation` 的 `root` 由客户端传入，daemon 未校验其属于 `self.projects`；`SaveProjects` 是全量覆盖 |
| 现有暴露设置 | `crates/waku-client/src/process.rs:39,84`、`src/app/settings.rs:720-903` | 仅控制本机 daemon 暴露与静态 token，服务于局域网/直连场景，不具备公网配对、设备吊销、限速能力 |

## 2. 架构决策：桌面内置独立异步网关 + NSH 原生客户端

### 为什么网关放桌面进程、不改 `waku-core::server`

1. **避免击穿 `peer_is_loopback`**：本机隧道/反代转发到 `127.0.0.1` 后，所有公网连接的 `peer_addr` 都是回环地址，会让 `waku-core::server` 误判为本地桌面连接，导致公网可执行 `Shutdown`、占满 loopback 配额并让按 IP 限速失效。
2. **避免公网 Slowloris DoS 与反向 RPC**：`waku-core::server` 是每连接一线程的纯 WS 服务，既撑不住公网恶意慢连接，也不存在 daemon → client 的反向 RPC，更不能承载 `POST /api/pair`。
3. **不污染远端 daemon**：`waku-daemon` 需交叉编译为 `*-unknown-linux-musl` 部署到各远端主机；网关放桌面侧，`waku-core` 与远端 daemon 零公网代码、无需破坏 `PROTOCOL_VERSION = 19` 即可兼容现有远端主机。
4. **生命周期一致**：remote 主机连接归桌面进程所有；网关随桌面启停，不会出现“本地 daemon 存活 30 分钟但 `ListHosts` 不可用”的半残状态。

### 为什么手机端选 NSH（全 Rust 原生）

1. **原生视图 + 原生中文 IME**：NSH 在 Android 上渲染普通 Android Views、`StaticLayout` 与 `EditText`（API 26+），非 WebView；内置 [`Terminal`](https://nsh.dev/elements/terminal) 组件明确处理了中文拼音 IME 光标处组合输入，并可按需替换为 [`nsh-ghostty`](https://nsh.dev/directory) 或本仓库已在用的 `alacritty_terminal`。
2. **单一 Rust 技术栈复用**：手机端直接通过 Cargo 依赖共享网关协议 crate，协议结构体、序列化和重连续传状态机单一真源，不引入第二套主力语言。
3. **网关更轻、更安全**：不需要在桌面二进制内打包托管静态前端，网关只保留 `POST /api/pair` 和 `GET /ws`，直接拒绝带浏览器 `Origin` 头的请求，天然消除跨站 WebSocket 劫持（CSWSH）。
4. **后续可扩展 iOS**：同一套 NSH 代码原生支持 UIKit，将来如需 iOS 只需补平台打包与系统胶水。

```mermaid
flowchart LR
  Phone["Android 客户端（NSH 全 Rust 原生 APK）<br/>Android Views + Terminal + Keystore + 扫码"] -->|"HTTPS /api/pair & WSS /ws"| Edge["公网入口（TLS 终止）<br/>Cloudflare Tunnel / Caddy / Funnel"]
  Edge -->|"本机回环转发"| GW["桌面内置异步网关<br/>127.0.0.1:<gateway_port><br/>axum + tokio-tungstenite<br/>配对 / 设备令牌 / 限速 / 审计<br/>（无静态托管、拒浏览器 Origin）"]
  GW -->|"对称调用 HostRegistry<br/>(DaemonClient 多播订阅)"| Local["本机 daemon<br/>(纯 loopback，零改动)"]
  GW -->|"对称调用 HostRegistry<br/>(复用已有 SSH/WSL 隧道)"| R1["remote daemon A<br/>(纯 loopback，零改动)"]
  GW -->|"对称调用 HostRegistry<br/>(复用已有 SSH/WSL 隧道)"| R2["remote daemon B<br/>(纯 loopback，零改动)"]
```

## 3. 公网接入方式

TLS 终止放在隧道或反向代理层，网关进程只监听本机回环端口 `127.0.0.1:<gateway_port>`：

| 方案 | 公网入口 | 适用 | 注意 |
| --- | --- | --- | --- |
| Cloudflare Tunnel | `https://narel.example.com`（`/api/pair`、`/ws`） | 无公网 IP、免运维 | 确认支持 WebSocket 长连接；大文件走分块传输 |
| VPS + WireGuard/SSH 反向隧道 + Caddy/Nginx | `https://narel.example.com` | 有自有域名、完全可控 | 反代开启 WebSocket upgrade，读超时 > 75s，传递客户端真实 IP 头 |
| Tailscale Funnel | `https://<host>.<tailnet>.ts.net` | 已有 tailnet、最省事 | 仅 443，域名受限于 `ts.net` |
| 路由器端口转发 + DDNS + 本机 Caddy | `https://<ddns>` | 有真实公网 IPv4 | ISP CGNAT 不可用，暴露家庭 IP，最不推荐 |

传输要求：

- **强制 HTTPS/WSS**：Android `network_security_config.xml` 保持 `cleartextTrafficPermitted="false"`，公网只走系统信任 CA 的 TLS（自建私有证书时可在客户端支持证书锁定）。
- **拒绝浏览器 `Origin`**：纯原生客户端不携带浏览器 `Origin` 头，网关收到带 `Origin` 头的 `/api/pair` 或 `/ws` 请求直接返回 403。
- **反代超时与心跳**：网关对手机 WS 每 20s 发 ping、75s 无入站断线（与 `crates/waku-core/src/server.rs:37-41` 对齐），反代空闲超时需大于 75s。
- **受信任代理头**：仅在配置中显式勾选“信任本机反向代理头”并指定头名（如 `CF-Connecting-IP` / `X-Forwarded-For`）时，才按代理头提取客户端 IP；否则不以 `127.0.0.1` 做按 IP 封禁，避免连坐机主。

## 4. 核心组件与协议设计

### 4.1 前置改造：`DaemonClient` 多播订阅（`crates/waku-client/src/client.rs`）

桌面 UI 与网关需要同时订阅同一个 `(session_id, runtime_id)` 的终端事件：

- 将 `ClientInner.sessions` 从 `HashMap<(Uuid, Uuid), Sender<SequencedEvent>>` 改为 `HashMap<(Uuid, Uuid), Vec<(u64, Sender<SequencedEvent>)>>`（使用递增 `SubscriptionId`）。
- `subscribe()` 返回带 `Drop` 自动反注册的订阅句柄，`unsubscribe(id)` 只移除自身。
- 单个慢订阅者（例如公网弱网手机）队列满时仅丢弃该订阅者或标记 gap，**绝不阻塞 `DaemonClient` 读线程或影响桌面 UI**。
- 网关同时订阅每个主机的 `DaemonSupervisor::subscribe_clients()`；当某个 remote 主机断线重连换了新 `DaemonClient` 时，网关向手机广播 `HostStateChanged`，并重新挂载活跃终端监听。

### 4.2 共享协议 crate（`crates/waku-gateway-protocol`）与版本兼容

桌面与各 daemon 之间继续使用 `waku-protocol`（`PROTOCOL_VERSION = 19` 不变）。
网关与 NSH 手机端共用独立的 `crates/waku-gateway-protocol` crate。

**关键约束（独立 APK 必须兼容跨版本）**：原生 Android APK 与桌面端独立发版，**不能**像 `waku-protocol` 那样要求严格单版本相等否则直接踢断线：

- **版本区间 + 能力协商**：
  - `Client -> Gateway`: `Hello { minProtocolVersion, maxProtocolVersion, token, deviceId, appVersion, capabilities: Vec<String> }`
  - `Gateway -> Client`: `Hello { protocolVersion, appVersion, deviceName, capabilities: Vec<String> }` 或 `Rejected { message, upgradeRequired: bool }`
- **前向/向后兼容规则**：
  - 所有消息结构体新增字段一律带 `#[serde(default)]`；
  - 协议解码忽略未知字段，事件与响应枚举具备未知变体兜底（旧 APK 跳过不认识的新事件，不触发反序列化崩溃）；
  - 仅在安全缺陷或破坏性结构调整时提高网关 `minProtocolVersion`，并向旧 APK 返回 `upgradeRequired: true` 引导更新。
- **核心消息集合**：
  - 主机与状态：`ListHosts` → `Hosts { hosts: [{ id, name, kind, state, projectsReadOnly }] }`；推送 `HostStateChanged { host, state }`、`ProjectsChanged { host, revision }`。
  - 富化会话列表（面向手机“对话列表”）：`ListSessions { host?: String }` → `Sessions { sessions: Vec<SessionSummary> }`，由网关合并各主机 `ListTerminals` 与桌面侧 `HostOwnership`、`TerminalLayouts` 和终端元数据；每项包含 `{ host, projectId, sessionId, runtimeId, cwd, title, groupLabel, exited, busy, lastExitCode, lastActivityAt }`；伴随轻量推送 `SessionUpdated { session }`。
  - 请求信封：`GatewayRequest { requestId, host, sessionId, runtimeId, command }`，白名单子集为 `LoadProjects`、`Workspace`（受权限与项目根校验）、`ListTerminals`、`OpenTerminal`、`AttachTerminal`、`WriteTerminal`、`ResizeTerminal`、`CloseTerminal`、`StagePastedFile`。
  - **显式禁止**：`Shutdown`、`OpenWorkspace`、`SaveProjects`（手机首版项目列表只读，避免全量覆盖桌面 `HostOwnership`）。
  - 响应与事件：`GatewayResponse { requestId, outcome }`、`GatewayEvent { host, sessionId, runtimeId, event }`（仅投递给已订阅该 `(host, sessionId)` 的手机连接，不做全量广播）。

### 4.3 终端断线续传（不依赖 `resumeFrom`）

- 手机客户端为每个打开的终端保存 `lastOffset: u64`。
- WebSocket 断线重连、切网恢复或切回前台后，对当前可见终端发送 `AttachTerminal { after: Some(lastOffset), colors }`。
- 网关转发到对应主机的 `DaemonClient`，返回 `TerminalOutput { offset, reset, cols, rows, exited, data }`：
  - `reset == true`：清空终端视图，按返回的 `cols x rows` 尺寸与全屏重建快照重绘；
  - `reset == false`：直接写入增量字节并更新 `lastOffset`。
- 手机关闭终端页或断开 WS 时，网关立刻反注册该手机在对应 `DaemonClient` 上的多播订阅。

### 4.4 多端共享 PTY 的尺寸策略

避免手机（~40 列）把桌面（~140 列）运行中的 TUI（vim / Claude Code / htop）挤烂：

- 网关在桌面进程内，可直接查询桌面 UI 当前是否正在展示该 `(host, sessionId)`。
- **默认策略（跟随桌面）**：桌面正在查看该终端时，网关忽略手机发来的 `ResizeTerminal` 和 `SetTerminalColors`（返回当前 PTY 的 `cols x rows`），手机端按 PTY 实际列宽渲染并支持横向滚动 / 双指缩放。
- **主动接管**：没有桌面窗口查看该终端，或用户在手机工具栏点击“接管终端尺寸”时，网关下发 `ResizeTerminal` 到目标主机 daemon；桌面后续重新聚焦该终端时，桌面原有 resize 逻辑会自动恢复桌面尺寸。

### 4.5 桌面分屏拍平为手机独立会话

手机屏幕不适合还原桌面分屏树（390px 拆成多窗格会导致单窗格仅 15–20 列且无法配合软键盘操作），因此采用**桌面分屏 ↔ 手机扁平对话列表**的映射：

- **数据层零冲突**：daemon 里每个分屏窗格本来就是独立的 `(session_id, runtime_id)`；分屏树 `SavedPane::Split` / `SavedGroup` 仅保存在桌面 `terminal-layouts.json`（`src/app/terminal_persistence.rs:6-34`）。
- **网关侧拍平与富化**：网关遍历桌面 `TerminalLayouts` 与各主机 `ListTerminals`，按桌面 tab 与窗格顺序展开成扁平 `SessionSummary` 列表，附上项目归属（`projectId`）、终端标题/进程名（`title`）、轻来源标签（如 `groupLabel: "Tab 1 · 1/2"`，便于与电脑屏幕左右分屏对上号）以及活跃/退出码状态。
- **不改写桌面布局**：手机端查看、切换或关闭会话只作用到对应终端进程，不修改桌面 `SavedPane::Split` 结构；手机端调用 `OpenTerminal` 新建的终端作为新会话归属对应项目目录，回到电脑端后可按既有终端恢复机制接入。

## 5. 公网安全设计

以下措施为公网上线前提，不做“先上线后补”：

1. **严格配对与每设备令牌**：
   - **配对默认关闭**；用户在桌面 Settings 点击“配对新设备”后才开启 5 分钟配对窗口。
   - 桌面展示二维码，内容为 `narel-pair://v1?url=https%3A%2F%2F...&secret=<128-bit>`（如需手动输入短码，必须**单次有效**且**全局累计失败 5 次立即作废并关闭配对窗口**，不依赖按 IP 限速保护短码）。
   - 手机调用 `POST /api/pair` 提交 `{ secret, deviceName }` 换取 256-bit 随机设备令牌；桌面只持久化令牌哈希（SHA-256）、设备名、允许主机列表、权限档位、创建与最后活跃时间。
   - Settings 列出所有已配对设备，支持**单设备立即吊销**（吊销同时立即断开该设备当前活跃的 WebSocket）。
2. **禁止静态回退令牌**：
   - `DaemonExposureSettings.token`（`app.json` 里的稳定 token）**绝不被公网网关接受**，不设“管理员静态令牌”后门。
3. **传输与终端侧安全存储**：
   - 令牌只放在 WS 首帧 `Hello` 消息体中，不放进 URL 查询参数、不写日志、不用 Cookie。
   - 网关拒绝携带浏览器 `Origin` 头的请求。
   - Android 端将设备令牌存入 **Android Keystore** 硬件加密存储（可选开启 `BiometricPrompt` 生物识别解锁）。
4. **抗 Slowloris 与限速**：
   - 基于 `tokio` 异步 I/O，不按连接起 OS 线程；限制未认证并发连接数（如 32）与总连接数（如 64），握手与首帧 `Hello` 总超时 5 秒，超时立即断开。
   - 配对接口有全局频率上限 + 5 次失败熔断；WS 鉴权失败指数退避（配置受信任代理头时按真实 IP，未配置时按全局令牌桶限流，不误杀已认证连接）。
5. **权限与路径边界**：
   - 明确提示用户：**授予终端权限（`OpenTerminal`/`WriteTerminal`）等价于授予该主机的完整 OS Shell 权限**。
   - 每个设备可配置允许访问的主机白名单。
   - 网关在转发 `WorkspaceOperation` 前校验 `root` 必须属于该主机已注册的 `projects` 目录（`crates/waku-core/src/daemon.rs:180-182` 不做此校验）。
   - 可选**只读档位**：白名单仅放行 `LoadProjects`、`ListTerminals`、`AttachTerminal`（禁止 `WriteTerminal`/`OpenTerminal`/`CloseTerminal`）以及只读 `WorkspaceOperation`（列表、读文件、读 diff/Git 图，拦截写文件、上传、Git 写操作与 `BrowseDirectory`）。
6. **审计日志**：
   - 本机日志文件记录配对开启/成功/失败/熔断、设备连接/断开、鉴权失败、吊销、目标主机路由，严禁记录任何秘钥或令牌原文。

## 6. 手机客户端设计（NSH 全 Rust 原生 Android）

### 6.1 工程组织与构建

- 仓库新增：
  - `crates/waku-gateway-protocol`：桌面网关与手机端共用的 Rust 协议 crate；
  - `mobile/`：独立 NSH Rust 应用工程，依赖 `waku-gateway-protocol`，包含网关 WS 客户端、断线续传状态机与原生界面。
- 工具链要求：Rust + Android target（`aarch64-linux-android`、`x86_64-linux-android`）、`nsh` CLI、Android SDK（platform 36）、NDK、JDK 17+。
- 打包与分发：`nsh package --target android` 输出签名 `.apk`（或 `.aab`），直接随 `gaoxiang89/waku-droid` 的 GitHub Releases 发布，不依赖 Play 商店审核。

### 6.2 终端实现

- 优先使用 NSH 内置 [`Terminal`](https://nsh.dev/elements/terminal) 元素（原生视图绘制、滚动缓冲、光标处中文 IME 组合输入、`sendComposing = false` 避免拼音字母提前上屏），通过 `write` / `onData` / `onResize` 绑定到网关 WS。
- 若 Phase 0 验证发现内置 `vte` 引擎在复杂 TUI（如 Claude Code、vim、Kitty 协议或连字）上有兼容缺口，通过 NSH 的 `TerminalEmulatorFactory` 切换为社区 [`nsh-ghostty`](https://nsh.dev/directory)（Ghostty `libghostty-vt`）或复用本仓库 `waku-core` 已经在用的 `alacritty_terminal`。
- 移动端交互增强：
  - 软键盘上方固定扩展键栏（`Ctrl`、`Alt`、`Esc`、`Tab`、方向键、粘贴、“跟随桌面尺寸 / 接管尺寸”开关）；
  - 双指缩放字号，未接管尺寸时支持横向滚动查看宽屏输出。

### 6.3 原生 Android 能力胶水（最小 Kotlin `nshm` / `nativeComponent`）

以下三项若 NSH 当前版本未内置直接可用的 Rust 模块，则通过 NSH 的 `nshm` / `nativeComponent`（或 `nsh.aar` 壳）补最小 Kotlin 实现：

1. **Android Keystore 加密存储**：封装设备令牌与配对网关 URL 的读写与清除（可选接 `BiometricPrompt`）。
2. **二维码扫码**：CameraX + ZXing（纯开源、不依赖 Google Play Services）扫描 `narel-pair://v1?...`。
3. **网络切换回调**：注册 `ConnectivityManager.NetworkCallback`，Wi-Fi ↔ 5G 切换时立刻通知 Rust 客户端重建 WS 并触发 `AttachTerminal { after }`，不等 75s 心跳超时。

### 6.4 页面与功能范围

- **配对与网关管理页**：扫码配对 / 手动输入、管理多台电脑网关、查看连接状态与协议版本。
- **会话（对话）列表主视图**：按 `主机 → 项目` 分组展示拍平后的独立终端会话（调用 `ListSessions`），每个桌面分屏窗格显示为一条独立对话项，附带标题/当前命令、`Tab 1 · 1/2` 来源标签，以及状态徽标（运行中 / 空闲 / 未读新输出 / 上条命令非 0 退出码 / 已退出）。
- **全屏单终端视图**：一屏只展示一个终端会话；顶部切换条或手势支持在同项目的兄弟会话（原桌面各分屏窗格）间快速切换，支持新建（`OpenTerminal`）、附着与关闭终端。
- **主机与项目视图**：主机状态（在线 / 重连中 / 离线）与每主机项目列表（首版只读）。
- **文件与 Git**：文件树、文件查看与编辑（带 `expectedFingerprint` 防覆盖）、Git 状态与 diff；大文件强制走 `ReadFileChunk` / `WriteFileChunk`（256 KiB~1 MiB 分块）。

## 7. 分阶段实施

### Phase 0：NSH Android 真机排雷 PoC（先做，控制框架风险）

NSH 处于 0.11 快速演进期，先用极简 Demo 在真实 Android 手机上验证三件关键事，再进入正式开发：

1. **终端与中文 IME**：在真机上跑 NSH `Terminal`（对比内置 `vte` 与 `nsh-ghostty` / `alacritty_terminal`），实测 Gboard/中文输入法组合输入、退格、软键盘避让以及常见 TUI（vim / Claude Code）渲染。
2. **网络与 TLS**：Rust 侧发起 `wss://` 连公网测试端点，验证系统根证书校验、切后台恢复、Wi-Fi 切 5G 重连耗时。
3. **系统胶水**：跑通 Android Keystore 存取值 + 扫码（或最小 `nshm` Kotlin 桥接）以及 `nsh package --target android` 签名 APK 构建链路。

*退路约定*：若 Phase 0 发现 NSH 在 Android 终端 IME 或原生胶水上存在难以绕开的阻塞，手机端可无缝切换为 **Rust 核心（`UniFFI`）+ Kotlin/Compose + Termux `terminal-view`**，Phase 1–2 的网关与协议成果 100% 保留。

### Phase 1：`DaemonClient` 多播改造（前置依赖）

- `crates/waku-client/src/client.rs` 支持同一 `(session_id, runtime_id)` 多订阅者与独立反注册，慢订阅者不阻塞读线程。
- 单元测试：多订阅者同时收事件、单订阅者断开/满队列不影响其他订阅者、重连后订阅清理正常。

### Phase 2：共享协议 crate + 桌面内置异步网关（核心 + 安全）

- 新建 `crates/waku-gateway-protocol`（含版本区间、能力协商、前向兼容反序列化测试）。
- 桌面新增异步网关模块（`axum` + `tokio-tungstenite`，仅监听 `127.0.0.1:<gateway_port>`）：
  - 配对窗口（默认关、5 分钟 TTL、一次性、全局 5 次失败熔断）、设备令牌哈希持久化、单设备即时踢线吊销、拒绝浏览器 `Origin`、限速、审计日志；
  - `ListHosts`、`ListSessions`（整合 `TerminalLayouts` 拍平分屏并附带标题/活跃状态）、主机转发、终端多播订阅映射、桌面共享尺寸策略、`WorkspaceOperation.root` 校验、只读档位。
- 桌面 Settings 新增“远程网关 / 已配对设备”页面（配对二维码、设备列表、吊销、允许主机、受信任代理配置）。
- 验收：集成测试客户端经网关操作本机与远端主机；验证多端同看终端不抢断、手机默认不挤烂桌面尺寸、吊销立即断连、静态 token 被拒、浏览器 `Origin` 被拒、`Shutdown` 不存在、越界 `root` 被拒。

### Phase 3：NSH Android 客户端与签名 APK

- 实现 `mobile/` NSH 应用：扫码配对、Keystore 存储、扁平会话列表（主机 → 项目 → 独立终端会话 + 状态徽标与快速切换）、全屏单终端与辅助按键栏、文件/Git、`AttachTerminal { after }` 断线续传、`NetworkCallback` 切网重连。
- 验收：真实 Android 手机经公网 `wss://`（Cloudflare Tunnel / Caddy）连接，测试中文 IME、切后台、4G/Wi-Fi 切换、remote 主机断连重连、桌面与手机同看同一 TUI、版本协商与 `upgradeRequired` 提示。

### Phase 4：文档与发布集成

- 补充公网部署示例（Cloudflare Tunnel、Caddy、Tailscale Funnel 配置与超时参数）。
- 更新 `docs/remote.md`、`locales` 文案，并在 fork release 流程中补充签名 APK 产物说明（如需 CI 自动构建 Android APK，遵循 `AGENTS.md` 先落地 workflow 再打 tag）。

## 8. 测试清单

- **多播订阅**：桌面 UI 与手机同时订阅同一远端终端，均收到完整输出；手机断开或阻塞不影响桌面终端。
- **终端恢复**：手机记录 `offset` 断线后产生新输出，重连 `AttachTerminal { after }` 精确续传；超出 ring buffer 时收到 `reset == true` 正确重建屏幕。
- **尺寸冲突**：桌面已打开终端时，手机默认 `ResizeTerminal` 不改变 PTY 尺寸；手机点击接管后生效，桌面重新聚焦后恢复。
- **分屏拍平与布局隔离**：桌面存在 2–3 窗格分屏时，`ListSessions` 按顺序展开为独立会话并带 `groupLabel` 与项目归属；手机切换或新建终端不改写桌面 `terminal-layouts.json`。
- **协议兼容**：旧版手机客户端收到带新增字段或未知事件的新版网关消息不崩溃；网关提高 `minProtocolVersion` 时旧版客户端明确收到 `upgradeRequired` 提示。
- **信任边界**：通过 `127.0.0.1` 代理转发的请求无法触发 `Shutdown` 或 `OpenWorkspace`，也不消耗本机 daemon 的连接配额；携带浏览器 `Origin` 头的请求返回 403。
- **配对与吊销**：未开配对窗口返回拒绝；配对码过期、重放、全局第 5 次错误立即作废；吊销设备立即断开活跃 WS 且重连被拒；`app.json` 静态 token 在网关上被拒。
- **权限边界**：未授权主机返回拒绝；`WorkspaceOperation.root` 指向项目外路径返回拒绝；只读设备拦截写文件、终端写入与 Git 变更。
- **抗 Slowloris**：64 条不发 `Hello` 的空连接在 5 秒内被清理，不影响桌面端连接本机 daemon。
- **Android 真机**：中文 IME 组合输入与退格、辅助键栏（`Ctrl+C`/`Esc`/`Tab`/方向键）、Wi-Fi ↔ 5G 切网自动重连、Keystore 持久化与重启免配对。

## 9. 已知取舍与边界

- **依赖桌面运行**：桌面关闭或电脑休眠时网关与所有 remote 连接停止。若未来需要电脑无头常驻，可将网关与 `HostRegistry` 下沉为独立后台服务进程，协议与手机端无需推倒重来。
- **NSH 成熟度风险**：NSH 仍较年轻，通过 **Phase 0 真机排雷**提前把控风险；由于网关协议与客户端完全解耦，最坏情况下可将客户端替换为 Rust+UniFFI+Compose，不浪费服务端投入。
- **独立发版与版本兼容成本**：相比同源 PWA，原生 APK 需要维护协议向后兼容和 APK 分发通道（GitHub Releases）。
- **多一跳延迟**：`手机 → 公网入口 → 电脑网关 → SSH/WSL → remote`，终端流式输出延迟可接受，大文件吞吐受电脑上下行带宽限制。
- **项目目录首版只读**：手机首版不开放 `SaveProjects`，避免与桌面 `HostOwnership` 发生全量覆盖竞态；后续如需要可改为增量增删接口。
- **多台电脑与 iOS**：手机可分别配对多台电脑（每台一个公网入口）；iOS 作为后续目标，可在 macOS + Xcode 环境下复用同一套 NSH 代码扩展。
