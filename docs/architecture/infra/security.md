# 安全子系统

> 返回 [文档索引](../../README.md) | 关联：[MCP 客户端](../integration/mcp.md) · [工具系统](../core/tool-system.md) · [配置系统](config-system.md) · [权限系统](../agent/permission-system.md)

## 这个子系统解决什么问题

一个能上网、能读写文件、能调用工具的本地 AI 助手，天然带着两类风险：

- **模型被诱导发起危险的出站请求**——比如访问云厂商元数据端点偷取临时凭据、探测内网设备、用非 HTTP 协议触发历史 SSRF 漏洞。这类攻击的载体是"一段看似正常的 URL"，防线必须落在**每一个出站入口**。
- **审批门控被绕过或被撑爆**——审批是人对模型行为的最后一道闸；而恶意上游只要持续推送响应体，就能不经审批把进程内存吃光。

`security/` 这个模块把这些**横跨所有子系统**的安全约定收拢到一处，让任何工具、任何 Provider、任何后台任务都走同一套判定，而不是各自造轮子、语义各不相同。它住在最底层的基础设施 crate [`ha-base`](../../../crates/ha-base/src/security/)（零业务依赖），因此上层每个特征 crate 都能直接调用。

四根支柱：

| 模块 | 职责 | 抵御的威胁 |
|---|---|---|
| [`ssrf.rs`](../../../crates/ha-base/src/security/ssrf.rs) | 出站 HTTP/WS 的目标 host 分类 + 三档放行策略 + 可信主机白名单 | 内网探测、云元数据窃取、DNS rebinding、非法 scheme |
| [`http_redirect.rs`](../../../crates/ha-base/src/security/http_redirect.rs) | 禁用 client 自动跳转，在每个 HTTP redirect 之前异步复查完整 URL | 普通 hostname redirect 绕过同步回调的 DNS 检查缺口 |
| [`dangerous.rs`](../../../crates/ha-base/src/security/dangerous.rs) | 进程级跳过所有工具审批的"核弹按钮"（YOLO） | 误开、误绕过审批而无迹可查 |
| [`http_stream.rs`](../../../crates/ha-base/src/security/http_stream.rs) | 出站响应体的解压后字节封顶读取 + 截断 / 接收量信息 | 压缩炸弹或恶意上游撑爆进程内存 |

除此之外，本子系统还承载两条**跨子系统红线**：凭据不落日志（redaction）、凭据文件安全落盘。

```mermaid
flowchart TB
    subgraph base["ha-base · security/（基础设施层）"]
        SSRF["ssrf.rs<br/>出站分类与放行"]
        REDIRECT["http_redirect.rs<br/>逐跳异步复查"]
        DANGER["dangerous.rs<br/>审批跳过总开关"]
        CAP["http_stream.rs<br/>响应体字节封顶"]
    end
    subgraph callers["出站与工具调用方（各特征 crate）"]
        WF["web_fetch"]
        WS["web_search"]
        UP["url_preview"]
        BR["browser · ha-browser"]
        IG["image_generate · ha-media"]
        MCP["MCP transport / OAuth · ha-mcp"]
    end
    ENGINE["permission::engine::resolve_async<br/>（审批裁决）"]
    callers -->|"check_url"| SSRF
    callers -->|"checked_get"| REDIRECT
    REDIRECT -->|"每一跳 check_url"| SSRF
    callers -->|"read_*_capped"| CAP
    ENGINE -->|"is_dangerous_skip_active()"| DANGER
```

**硬规则**：所有出站 HTTP / WebSocket 入口**必须**走 `security::ssrf::check_url`。需要跟随 HTTP redirect 的新入口优先使用 `security::http_redirect::checked_get`：client 关闭自动 redirect，由业务层在发送每一跳之前异步调用 `check_url`。`check_host_blocking_sync` 只保留给无法改成手动跳转的既有同步回调，不能被描述成与完整 DNS 检查等价。新出站入口严禁自写 IP 校验——重复实现必然带来不一致的语义，而不一致就是漏洞。

**唯一的例外是 LLM Provider 出站**：`ProviderConfig.allow_private_network` 只是一个 UI 标记，后端不做拦截。原因很实际——用户的本地 Ollama / vLLM 自部署常年住在 `192.168.*` / `10.*`，如果对 Provider 也套 SSRF 策略，最常见的本地部署反而被误伤。这条例外在下文"调用方对照"里会再点明。

### 并发快照与 Linux 扩展属性依赖

配置缓存和 MCP 工具目录使用默认的 `ArcSwap` 策略发布进程内快照。`arc-swap 1.9.5` 修复跨实例地址复用导致的类型混淆，并包含 1.9.4 的强弱引用修复。见[上游变更记录](https://github.com/vorner/arc-swap/blob/v1.9.5/CHANGELOG.md)。

`rustix` 1.x 锁定到 1.1.6，修复零长度缓冲区调用扩展属性接口时的内存初始化问题。扩展属性依赖仍使用现有接口，Hope 自有的 Linux 安全能力探测继续经 `libc` 发起查询。见 [RUSTSEC-2026-0486](https://rustsec.org/advisories/RUSTSEC-2026-0486.html)。

### 桌面深链依赖的临时上游补丁

工作区将 `tauri-plugin-deep-link 2.6.2` 固定到官方签名提交 `463977675da7bbb257dee59669b5e122c8d681db`，仅补齐 Linux INI 解析选项的新增字段，保留原有引号与转义处理设置，以及该版本的 XDG 注册归属与错误上报修复。`rust-ini 0.21.3` 及所有已锁定包的版本保持不变，Cargo 重新解析已有跨平台依赖边；不回退到已撤回的 INI 版本。来源由 `Cargo.toml` 与 `Cargo.lock` 的完整提交摘要固定；有兼容的正式 crate 发布后再移除补丁，并以真实桌面构建与 Linux 相关验证验收。普通不含 Tauri 壳的 Rust CI 不构成此路径的编译证明。 本轮兼容依赖维护保留 `single-instance 2.5.4`，避免 `2.5.5` 要求 `deep-link ^2.6.3` 后令该补丁失效；正式版替换仍按上述桌面构建合同单独验收。通知插件的 Rust 与 npm 包同步到 `2.8.0`，由 `verify-tauri-version-sync.mjs` 检查主次版本一致。

---

## 一、SSRF 出站防护

### 核心思想

一次出站请求能否放行，取决于**目标最终落到哪个 IP，以及当前策略允许命中哪些 IP 类别**。所以流程固定是三步：把 host 解析/分类成一个 `HostKind`，再拿当前 `SsrfPolicy` 去问"这类地址准不准出"。真正的难点全在细节：hostname 要防 DNS rebinding，云元数据要先于一切拦掉，IPv6 要防各种映射绕过。

### 三档策略

`SsrfPolicy` 是一个三值枚举，`Default` 为默认值。它决定一次出站允许命中哪些 IP 类别：

| Policy | Loopback | Private | LinkLocal | Metadata | Unspecified/Broadcast | Public |
|---|---|---|---|---|---|---|
| `Strict` | ❌ | ❌ | ❌ | ❌ | ❌ | ✅ |
| `Default` | ✅ | ❌ | ❌ | ❌ | ❌ | ✅ |
| `AllowPrivate` | ✅ | ✅ | ❌ | ❌ | ❌ | ✅ |

读这张表的关键：

- **Metadata / Unspecified / Broadcast / LinkLocal 在任何策略下都拒**——这四类没有合法的对外业务场景，其中云元数据端点更是 SSRF 攻击的头号目标（一次成功访问就能拿到实例的临时 IAM 凭据）。
- **Loopback 从 `Default` 起放行**：为了让本地 SearXNG、本地 MCP server 这类"自己跑在 127.0.0.1"的服务能工作。
- **Private 只在 `AllowPrivate` 放行**：为了局域网设备（局域网里的 Stable Diffusion、网关 API 等），这是用户显式抬高信任才解锁的档位。

### Host 分类（`classify_ip`）

`classify_ip` 把一个 `IpAddr` 归入七类 `HostKind` 之一：

| `HostKind` | IPv4 判定 | IPv6 判定 |
|---|---|---|
| `Metadata` | `169.254.169.254`（AWS/GCP/Azure IMDS）· `169.254.170.2`（ECS Task Metadata）· `100.100.100.200`（阿里云） | `fd00:ec2::254`（EC2 IMDSv6）+ IPv4-mapped 回退 |
| `Unspecified` | `0.0.0.0`，或首字节为 `0`（整个 `0.x.y.z`） | `::` |
| `Loopback` | `127.0.0.0/8` | `::1` |
| `Broadcast` | `255.255.255.255` | — |
| `LinkLocal` | `169.254.0.0/16`（扣除 metadata 段） | `fe80::/10`（首段 `& 0xffc0 == 0xfe80`） |
| `Private` | `10.0.0.0/8` · `172.16.0.0/12` · `192.168.0.0/16` | `fc00::/7`（首段 `& 0xfe00 == 0xfc00`，ULA） |
| `Public` | 以上都不命中 | 以上都不命中 |

三处不读代码看不出的分类细节，恰恰是防绕过的关键：

- **Metadata 先于一切**：`is_metadata_ip` 在 `classify_ip` 第一行调用，命中即返回 `Metadata`。否则 `169.254.169.254` 会先被"169.254 段是 LinkLocal"这条规则抢走分类——虽然两类都拒，但错误分类会让日志误导、也让"metadata 硬黑名单"这层意图落空。
- **IPv4-mapped IPv6 双重防御**：`::ffff:169.254.169.254` 这种把 v4 地址塞进 v6 字面量的写法，会先经 `to_ipv4_mapped()` 转回 v4 再分类。`is_metadata_ip` 内部和 `classify_ip` 的 v6 分支都做了这一步——纵深防御，攻击者无法用 v6 语法偷渡一个本该被 v4 检查拦掉的地址。
- **`0.x.y.z` 一律当 Unspecified**：标准只把 `0.0.0.0` 定义为 unspecified，但 Linux 内核把整个 `0.0.0.0/8` 当作"本机"投递。为了不依赖底层路由的具体实现，整段 `0.x.y.z` 都拒。

分类之后，`policy_allows(policy, kind)` 就是上面那张三档表的代码化：Metadata/Unspecified/Broadcast/LinkLocal 恒 false，Public 恒 true，Loopback 看是否 `Default`/`AllowPrivate`，Private 只看是否 `AllowPrivate`。

### Per-tool override 与配置形态

策略并非全局一把梭。`SsrfConfig` 持久化在 `AppConfig.ssrf`——字段 `AppConfig.ssrf` 声明在 [`ha-config-schema/src/config.rs`](../../../crates/ha-config-schema/src/config.rs)，`SsrfConfig` 结构体本体在 [`ha-base/security/ssrf.rs`](../../../crates/ha-base/src/security/ssrf.rs)——由一个兜底策略 + 一组 per-tool override + 一份白名单组成：

```rust
pub struct SsrfConfig {
    pub default_policy: SsrfPolicy,          // 兜底
    pub trusted_hosts: Vec<String>,          // 用户白名单
    pub browser_policy: Option<SsrfPolicy>,
    pub web_fetch_policy: Option<SsrfPolicy>,
    pub image_generate_policy: Option<SsrfPolicy>,
    pub url_preview_policy: Option<SsrfPolicy>,
}
```

四个 per-tool 字段为 `None` 时继承 `default_policy`，由 `SsrfConfig::browser()` / `web_fetch()` / `image_generate()` / `url_preview()` 这组 helper 解析出 effective policy。**新增需要 SSRF 保护的工具时优先加一个 per-tool override，而不是去动 `default_policy`**——后者牵一发动全身，会改变所有未显式覆盖的工具的安全姿态。

### `trusted_hosts` 白名单

`trusted_hosts` 在策略检查**之前**生效：命中即放行，策略完全跳过。这是给用户"我知道这个内网地址是安全的"留的口子。两种语法：

| 语法 | 示例 | 匹配范围 |
|---|---|---|
| 精确 host:port | `127.0.0.1:11434` | 仅这一对 host:port |
| 精确 host（无端口） | `ollama.local` | 任意端口的 `ollama.local` |
| 单层通配 | `*.trusted.example` | `api.trusted.example` / `deep.nested.trusted.example` / 以及 apex `trusted.example` 自身 |

匹配大小写不敏感，只支持单层 `*.` 前缀（不支持 `foo.*`，也不支持多层 `**`）。`check_url` 会同时拿 bare host 和 `host:port` 两种形态各查一次 allowlist（`is_in_allowlist` 本身每次只比对一个 host），所以带端口的条目**端口必须对齐**：`127.0.0.1:11434` 命中 `127.0.0.1:11434`，但不命中裸 `127.0.0.1`。

### 主入口 `check_url`（异步）

`check_url(url_str, policy, allowlist) -> Result<url::Url>` 是最完整的一条检查路径，也是绝大多数出站入口该调的那个：

```mermaid
flowchart TD
    Start["check_url(url_str, policy, allowlist)"] --> Parse["url::Url::parse"]
    Parse --> Scheme{"scheme 是<br/>http / https？"}
    Scheme -- "否" --> RejectScheme["Err：Blocked URL scheme"]
    Scheme -- "是" --> Allow{"命中 allowlist？<br/>（bare host 或 host:port）"}
    Allow -- "是" --> ReturnOk["Ok(parsed)"]
    Allow -- "否" --> Literal{"host 本身<br/>就是 IP 字面量？"}
    Literal -- "是" --> ClassifyLiteral["classify_ip → policy_allows"]
    ClassifyLiteral -- "允许" --> ReturnOk
    ClassifyLiteral -- "拒绝" --> RejectLiteral["Err：SSRF policy blocked"]
    Literal -- "否" --> Resolve["resolve_and_classify<br/>tokio::net::lookup_host"]
    Resolve -- "DNS 失败 / 空记录" --> ResolveErr["Err：DNS resolution failed"]
    Resolve -- "得到一组 IP" --> ForEach["对每个 IP 逐一 policy_allows"]
    ForEach --> AllPass{"全部通过？"}
    AllPass -- "是" --> ReturnOk
    AllPass -- "否" --> RejectAny["Err：SSRF policy blocked（host → ip）"]
```

两个设计要点值得记住：

- **DNS rebinding 防御——每个解析出的 IP 都要过策略**。一个 hostname 可以同时返回多条记录（A + AAAA，甚至攻击者投毒出的"公网 + 内网"混合）。如果只检查第一条，攻击者就能用"首条公网、次条 `169.254.169.254`"偷渡。`check_url` 要求**每一条**都通过策略才放行。
- **只放行 http/https**。`file://` / `gopher://` / `dict://` 这些历史上被反复用于 SSRF 的高危 scheme 一律拒。

### HTTP redirect：优先 `checked_get`，同步回调仅作兼容

reqwest 的 `redirect::Policy::custom` 回调是同步上下文，没法 `.await` 去做 DNS。`check_host_blocking_sync(host, policy, allowlist) -> bool` 只拿得到 host 字符串，能力受限：

1. 命中 `allowlist` → 返回 `false`（不阻断）
2. host 是 `localhost` 或 `*.localhost` → 按 Loopback 分类判策略
3. host 是 IP 字面量 → `classify_ip` 后判策略
4. **未知 hostname → 返回 `false` 放行**——它无法在同步上下文里 resolve；如果 client 自动 follow，单靠这个回调并不存在可靠的“下一跳业务代码再检查”保证

因此新代码不应把同步回调当完整 SSRF 边界。`http_redirect::checked_get` 要求调用方构造 `Policy::none()` client，自行解析相对 `Location`、限制跳数 / loop，并在下一次 `send()` 前对完整目标异步 `check_url`。`web_fetch`、远程 PDF、`url_preview` 与 Knowledge URL / 远程媒体采集已走这条共享原语。SearXNG 的完整查询 URL 同样逐跳校验，使用 `checked_get_with_client_factory` 在每个已核验目标上重新选择代理；错误仅保留阶段，不包含查询或重定向 URL。

`check_host_blocking_sync` 的返回值语义和 `check_url` **相反**：`true = 应该 block，false = 放行`。它只用于仍受 reqwest 同步 callback 形状限制的兼容入口；迁移这些入口时应改用手动逐跳协议。

### 出站入口调用方对照

所有出站入口都必须落在这套策略下。新增出站时同步更新此表：

| 调用点 | 策略解析 | 位置 |
|---|---|---|
| `web_fetch` | `ssrf_cfg.web_fetch()`；安全检查先于 cache / cursor；新配置禁止关闭 `ssrfProtection`，legacy false 只在读取兼容时防御性降级；Direct、远程 PDF 逐跳走 `http_redirect::checked_get`，Render 的每个 HTTP(S) 子请求再查同一 policy | [`tools/web_fetch.rs`](../../../crates/ha-core/src/tools/web_fetch.rs) · [`web_fetch_renderer.rs`](../../../crates/ha-browser/src/browser/web_fetch_renderer.rs) |
| `browser` 高层 URL 操作（`navigate.go` / `tabs.new` / `profile.connect` / `control.evaluate` 里的字面量 URL） | `ssrf_cfg.browser()`；`raw_cdp` 不做 payload SSRF 扫描，风险交给统一 tool 审批 | [`tool/mod.rs` `check_url_via_ssrf`](../../../crates/ha-browser/src/tool/mod.rs) · [`browser/mod.rs` `validate_cdp_endpoint_url`](../../../crates/ha-browser/src/browser/mod.rs) |
| `browser` Chrome for Testing 运行时下载 | `ssrf_cfg.browser()`，manifest 只允许固定 Google Storage host 且禁 redirect；精确长度 + SHA-256 通过后才解包，再叠 zip-slip 与启动冒烟 | [`browser/runtime.rs`](../../../crates/ha-browser/src/browser/runtime.rs) |
| `image_generate` 输入/产物图片下载 | `ssrf_cfg.image_generate()`，逐跳 SSRF 经 `adapters::fetch` 统一走同一条安全通路，封顶 10 MB | [`ha-media media_gen/input.rs`](../../../crates/ha-media/src/media_gen/input.rs) |
| `url_preview`（页面 head / favicon） | `ssrf_cfg.url_preview()`，每次重定向逐跳复查 | [`url_preview.rs`](../../../crates/ha-core/src/url_preview.rs) |
| `web_search`（各 provider + SearXNG） | `ssrf_cfg.default_policy`（无 per-tool override），统一经 helper `check_search_url` | [`tools/web_search/helpers.rs`](../../../crates/ha-core/src/tools/web_search/helpers.rs) |
| Knowledge URL / 远程媒体采集 | `ssrf_cfg.web_fetch()`，client 禁自动 redirect，逐跳经 `http_redirect::checked_get` 异步解析并检查；响应仍按文本/二进制上限流式读取 | [`ha-knowledge knowledge/source.rs`](../../../crates/ha-knowledge/src/knowledge/source.rs) |
| MCP transport（Streamable HTTP / SSE / WebSocket） | 按 MCP server 的 `trust_level`：Trusted 继承 `default_policy`，Untrusted 强制 `Strict`（连 loopback 都拦）；ws/wss 先 rewrite 成 http/https 再分类，三入口统一经 `ssrf_gate_url` | [`ha-mcp transport.rs`](../../../crates/ha-mcp/src/transport.rs) |
| MCP OAuth（discovery / DCR / token / refresh） | 固定 `SsrfPolicy::Default`，出站前叠 `provider::apply_proxy` | [`ha-mcp oauth.rs`](../../../crates/ha-mcp/src/oauth.rs) |

**LLM Provider 出站不在此表内**——如前所述，`ProviderConfig.allow_private_network` 只做配置 round-trip，不影响后端拦截。若将来要给 Provider 加强制策略，应在 [`provider/`](../../../crates/ha-core/src/provider/) 内部统一插桩，而不是散落到各个 Provider adapter。

---

## 二、出站响应体封顶（`http_stream`）

### 为什么必须封顶

`Content-Length` 不可信——它可能撒谎，也可能因为 chunked encoding 干脆缺失。恶意或抽风的上游可以持续推字节，把进程内存吃光。而 reqwest 的 `bytes()` / `text()` 这类便利方法**没有内置上限**，调用即裸奔。

`read_bytes_capped_with_info(resp, max_bytes)` 用流式方式把 `reqwest::Response` 读进 `Vec<u8>`，一旦超过 `max_bytes` 立即 `truncate` 并停止，返回 `{bytes,truncated,received_bytes}`，把“截断是否致命”交给调用方。兼容入口 `read_bytes_capped` 只返回 bytes，`read_text_capped` 是 lossy UTF-8 包装。workspace reqwest 启用 gzip / brotli / deflate / zstd 解码，因此 cap 约束的是**透明解压后的 body**。

### 各调用方与上限

这些封顶值是散落在各调用点的常量（没有单一配置来源），按各自业务的合理上限选取。代表性调用方：

| 调用方 | 上限 | 位置 |
|---|---|---|
| `web_search` JSON 响应（各 provider + SearXNG） | 1 MB（`JSON_RESPONSE_BYTE_CAP`） | [`tools/web_search/helpers.rs`](../../../crates/ha-core/src/tools/web_search/helpers.rs) |
| `web_search` HTML 抓取（DuckDuckGo scrape 路径） | 1.5 MB（`HTML_RESPONSE_BYTE_CAP`） | 同上 |
| `image_generate` 图片下载 | 10 MB（`MAX_IMAGE_DOWNLOAD_BYTES`，覆盖 4K 大图） | [`ha-media media_gen/input.rs`](../../../crates/ha-media/src/media_gen/input.rs) |
| `url_preview` 页面 head / favicon | 各 64 KB（`PREVIEW_MAX_BYTES` / `FAVICON_MAX_BYTES`，够读 `<head>`） | [`url_preview.rs`](../../../crates/ha-core/src/url_preview.rs) |
| `web_fetch` Direct body | 配置默认 2 MiB、写入范围 64 KiB–20 MiB；错误页预览读取 4 KiB | [`tools/web_fetch.rs`](../../../crates/ha-core/src/tools/web_fetch.rs) |
| Pet 精灵图导入（URL 路径） | 20 MB（`MAX_SPRITE_BYTES`） | [`ha-pet import.rs`](../../../crates/ha-pet/src/import.rs) |
| IM Channel 媒体物化（URL 路径） | 调用方传入的 `max_bytes`，渠道层后续再叠自己的硬上限 | [`ha-channel media_helpers.rs`](../../../crates/ha-channel/src/channel/media_helpers.rs) |

**新增"会从外部下载内容"的工具时，默认走 `read_*_capped`**，不要直接用 `resp.text()` / `resp.bytes()`。封顶值按业务合理上限取——JSON API 给 1 MB 已远超合理 payload，图片给 10 MB 覆盖大图。

---

## 三、Dangerous Mode（YOLO）

### 核心思想

这是一个**进程级、跳过所有工具审批门控**的核弹按钮。它的存在是为了两个正当场景：一次性脚本/CI 环境里不想被审批弹窗打断，以及高信任本地环境里用户主动长开。危险也正在于此——一旦激活，模型的每一个工具调用都不再需要人点头。所以它的设计处处体现"宁可更严、绝不误放行"和"必留审计痕迹"。

### 两个来源，OR 合并

激活状态由两个**互相独立**的来源以 OR 合并，任一为 true 即激活：

| 来源 | 持久化 | 设置入口 | 典型场景 |
|---|---|---|---|
| CLI flag `--dangerously-skip-all-approvals` | 进程内 `AtomicBool`，重启即清零，永不落盘 | 在 `main.rs` 启动早期经 `set_cli_flag` 置位 | 一次性脚本 / CI |
| `AppConfig.permission.global_yolo` | 持久化到 `config.json` | Settings UI / `update_settings(category="security")`，写 `skipAllApprovals` 子字段映射到 `permission.global_yolo` | 高信任本地环境长开 |

唯一判定入口是 [`is_dangerous_skip_active()`](../../../crates/ha-base/src/security/dangerous.rs)，业务代码禁止自己去读 `cfg.permission.global_yolo` 而绕开 CLI flag 那一路。

```mermaid
flowchart LR
    CLI["CLI --dangerously-skip-all-approvals<br/>进程内 AtomicBool"] --> OR{{"OR"}}
    CFG["config.json · permission.global_yolo<br/>（经注册钩子读取实时配置）"] --> OR
    OR --> ACTIVE["is_dangerous_skip_active()"]
    ACTIVE --> CTX["ResolveContext.global_yolo<br/>（execution.rs 构造）"]
    CTX --> ENGINE["engine::resolve<br/>global_yolo || SessionMode::Yolo"]
    ENGINE --> BYPASS["跳过审批门 → Decision::Allow"]
    PLAN["Plan Mode 工具/路径限制"] -. 正交、仍独立生效 .-> ENGINE
```

### 配置来源为什么要经"注册钩子"

`dangerous.rs` 住在最底层的 `ha-base`，而 `AppConfig` 这种配置类型住在上层——`ha-base` 不能反向依赖它。所以配置来源是**在启动时由上层注册进来的一个函数指针**（`register_config_flag_source`），运行时每次都读实时配置。这带来两个非显然但重要的安全性质：

- **未注册即 fail-closed**：钩子没被注册时，配置来源一律视为"未开启"（返回 `false`）。漏注册只会让权限**更严**，绝不会意外放行。CLI 来源不经此钩子，始终直接生效。
- **重复注册视为致命错误**：`register_config_flag_source` 返回 `Err` 表示已有来源被注册过，调用方（`init_runtime`）必须 panic 而非忽略。若静默吞掉冲突，任何更早的注册都会永久顶替掉正确来源，而初始化却仍报告成功——控制全局审批跳过的开关被悄悄换掉，是不可接受的失败模式。

### 与审批引擎的交互

审批裁决的收口是 [`permission::engine::resolve_async`](../../../crates/ha-core/src/permission/engine.rs)：它先跑同步的 `resolve` 拿到决策，再按需接 smart-judge 的 LLM 复裁（完整优先级与 `SessionMode` 三档 `Default` / `Smart` / `Yolo` 语义见 [permission-system](../agent/permission-system.md)）。[`tools/execution.rs::resolve_tool_permission`](../../../crates/ha-core/src/tools/execution.rs) 是构造 `ResolveContext` 并调 `resolve_async` 的唯一入口：它把 `is_dangerous_skip_active()` 的结果喂进 `ResolveContext.global_yolo`，**YOLO bypass 落在同步 `resolve` 里**——它见 `ctx.global_yolo || session_mode == Yolo` 即整体跳过审批门，返回 `Allow`。

跳过时对**高危门**并非悄无声息：YOLO 分支会重跑一组高危检查——保护路径、危险命令、macOS 控制、浏览器 `control.evaluate`、raw CDP、真实 Chrome 访问、下载动作、外部连接器动作——每命中一项就强制 emit 一条审计告警：

```text
[WARN] permission / yolo_bypass / YOLO mode bypassed approval for tool 'bash' (dangerous command 'rm -rf')
```

括号里的 detail 精确到被绕过的那一项高危原因。但审计只覆盖上面这组高危检查：普通 edit 类工具的写审批、agent 的 custom-approval 列表、smart-judge 判为 ask 的调用都被 YOLO 静默放行，**不刷任何 warn**——它们根本没进那组检查。另有两种情况也没有告警：某次调用本来就不需要审批，就没有"被绕过的门"；internal tool 在进入 YOLO 分支之前就已早退放行（它们每轮多次调用，刷屏无意义）。审计 log 是唯一的回溯依据——重启清掉 CLI flag 之后，无法靠"上次启动开了什么"反查执行历史。

`active_source()` 供日志区分来源，**CLI 优先标注**（"CLI flag"）——因为 CLI 来源不可在运行时清除、最容易让用户困惑（在 Settings 里明明关掉了却仍在跳过审批，那必然是 CLI 还开着）。

### 与 Plan Mode 正交

Dangerous Mode 只跳**审批门控**，**不**改变 Plan Mode 的工具白名单 / 路径白名单 / `apply_patch` 限制——后者是 [`plan/`](../../../crates/ha-core/src/plan/) 在执行层的独立 enforcement。换言之：YOLO 让 `write` 不再弹审批，但 Plan Mode 仍然不允许 `write` 进入；**二者的交集才是实际可执行集**。

这种正交的代价，是新增审批旁路时两个开关都得单独验证；收益则是——Plan Mode 这种"约束模型行为"的能力，不会被某个全局开关一瞬间瓦解。

### `DangerousModeStatus` 查询接口

```rust
pub struct DangerousModeStatus {
    pub cli_flag: bool,    // CLI 当前是否激活
    pub config_flag: bool, // config.json 当前是否激活
    pub active: bool,      // OR 合并结果
}

pub fn status() -> DangerousModeStatus;
```

前端 Settings UI 用它区分"是配置开着还是 CLI 开着"，并对 CLI 激活态显示只读警告（UI 上无法 toggle off，因为那个开关不在配置里）。

---

## 四、凭据与日志红线

随机数调用使用工作区 `rand 0.10`：字节填充导入 `rand::Rng`，PKCE 的 `random()` 方法导入 `rand::RngExt`，均保留 `rand::rng()`。迁移只调整 trait 入口；OAuth 校验码、Server Owner Token、票据、加密盐与 nonce 的长度、编码及存储格式保持原契约，不持久化或复制 RNG 状态。兼容依据见 [rand 0.10 迁移说明](https://rust-random.github.io/book/update-0.10.html)。

这几条不属于某个具体函数，而是所有子系统都要守的跨切面约束：

- **凭据绝不进日志**。任何日志路径（`app_*!` / `tracing` / panic backtrace / 请求响应体落盘）在写出前都必须经 [`logging::redact_sensitive`](../../../crates/ha-base/src/logging/file_ops.rs) 脱敏；错误/正文预览还会额外做长度截断，避免把大段响应体连同其中的密钥一起写进磁盘。API Key / OAuth Token 绝不能出现在任何日志中——一旦模型能读到含密钥的历史，日志就成了泄漏通道。
- **搜索查询也按敏感正文处理**。`web_search` 的运行日志、Provider 错误、用量记录与 fallback 诊断只保留 provider、阶段、HTTP 状态、耗时和结果数；不记录 query、带查询参数的 URL 或上游错误正文。正常工具结果可以返回来源标题、URL 与摘要，但不再额外回显原查询。Google Key / CX 即使位于请求 URL，也只能在请求构造内存中存在，reqwest 错误必须先移除 URL。
- **凭据文件的落盘位置与清理**。核心 LLM 的 OAuth token 落在 `~/.hope-agent/credentials/auth.json`，MCP server 的凭据落在 `~/.hope-agent/credentials/mcp/{server_id}.json`。登出 / 删除 server 时**必须**调用对应的 `clear_token()` / `mcp::credentials::clear()` 清除。
- **凭据原子保存**。主 LLM OAuth 与 MCP 均使用[平台安全写原语](platform.md)；OAuth 使用 `write_secure_file_outcome` 区分是否已经发布，并在 Unix 收紧凭据目录和文件权限。Windows 仍依赖继承 DACL，不宣称专属 ACL 或加密。
- **CSP 不放行外部脚本域名**。`tauri.conf.json` 的 CSP 是一段限制性策略（并非放开）：`script-src` 与 `default-src` 锁定在 `'self'` 和 IPC 通道，`object-src 'none'`、`base-uri 'self'`、`form-action 'self'`。任何需要远端资源的地方都请走后端代理，不要往 CSP 里加外部脚本/框架来源。

---

## 测试覆盖

`security/ssrf.rs` 的单测把安全语义钉死在回归上：

- `classify_ipv4` / `classify_ipv6` 全分类矩阵（含 Metadata 段优先于 LinkLocal）
- IPv4-mapped IPv6 回退（`::ffff:169.254.169.254` 命中 Metadata、`::ffff:127.0.0.1` 命中 Loopback）
- `policy_decision_matrix`：三档 × 各 HostKind 的决策矩阵
- `allowlist_exact_and_wildcard`：精确 / 通配 / 大小写不敏感 / 端口对齐 / apex 匹配
- `check_url_*`：字面量 metadata 拒、private 在 Default 拒、loopback 在 Default 放、loopback 在 Strict 拒、private 在 AllowPrivate 放、`file://` scheme 拒、allowlist 绕过 Strict
- `redirect_callback_behavior`：`check_host_blocking_sync` 对 loopback / localhost / metadata / public / allowlist 的决策
- `redirect_target_is_checked_before_it_is_contacted`：初始 loopback 仅按精确 host:port allowlist 放行，redirect 到另一 loopback 端口时在连接目标前被 Strict policy 拒绝

`security/dangerous.rs` 当前没有独立单测——CLI flag + 实时配置读取带副作用，难以纯函数化；其审批旁路语义由 [`tools/execution.rs`](../../../crates/ha-core/src/tools/execution.rs) 的集成测试覆盖。

## 关键源文件

| 文件 | 职责 |
|---|---|
| [`ha-base/src/security/mod.rs`](../../../crates/ha-base/src/security/mod.rs) | 三个子模块的 `pub mod` 导出 |
| [`ha-base/src/security/ssrf.rs`](../../../crates/ha-base/src/security/ssrf.rs) | `SsrfPolicy` / `HostKind` / `SsrfConfig` / `classify_ip` / `is_metadata_ip` / `is_in_allowlist` / `policy_allows` / `check_url` / `check_host_blocking_sync` / `resolve_and_classify` |
| [`ha-base/src/security/http_redirect.rs`](../../../crates/ha-base/src/security/http_redirect.rs) | `checked_get` / `RedirectHop`：手动逐跳、安全检查先于下一次发送 |
| [`ha-base/src/security/dangerous.rs`](../../../crates/ha-base/src/security/dangerous.rs) | `set_cli_flag` / `cli_flag_active` / `register_config_flag_source` / `is_dangerous_skip_active` / `active_source` / `status` |
| [`ha-base/src/security/http_stream.rs`](../../../crates/ha-base/src/security/http_stream.rs) | `CappedBody` / `read_bytes_capped_with_info` / `read_bytes_capped` / `read_text_capped` |
| [`ha-config-schema/src/config.rs`](../../../crates/ha-config-schema/src/config.rs) | `AppConfig.ssrf: SsrfConfig` + `AppConfig.permission: PermissionGlobalConfig` 字段定义（`permission.rs` 内含 `global_yolo`） |
| [`ha-core/src/tools/execution.rs`](../../../crates/ha-core/src/tools/execution.rs) | `resolve_tool_permission` 构造 `ResolveContext`，把 `is_dangerous_skip_active()` 喂进 `global_yolo`，调 `permission::engine::resolve_async`；YOLO bypass 落在其同步核心 `resolve` |
| [`ha-base/src/logging/file_ops.rs`](../../../crates/ha-base/src/logging/file_ops.rs) | `redact_sensitive` 脱敏函数 |


## 2026-10-12 依赖安全维护

当前固定字节由两套锁文件提供；安全下限来自 06 专项 10-06 成功归档及本轮官方复核，不将公告命中版本等同于已复现攻击。

| 运行链 | 本轮锁定与边界 | 验证限制 |
| --- | --- | --- |
| 多窗口 Channel | Tauri 2.12.4 / JS API 2.12.4（10-19 配对维护）；响应队列按所属 webview 隔离，关闭时清理；不放宽 CSP/capability | 依赖源码与 workspace 检查；真实多窗口交互另列待证 |
| PDF 文本 | ha-core/ha-design 的 pdf-extract 0.12.1 → lopdf 0.42.0 | 合成深嵌套输入在子进程返回错误，正常两页/空页验证通过；按真实页树逐页传播错误，内容流严格语法检查拒绝后页损坏，不返回已读前页作为完整成功；不使用用户 PDF，不把 catch_unwind 当作 abort 隔离 |
| XML/Excel | 自有 quick-xml 0.41.0，calamine 0.36.1 → quick-xml 0.41.0；属性解码使用 XML 1.0 归一化 API | 原有大小/深度/属性/实体/ZIP 上限继续生效；xcb 构建链的 0.30.0 仍需上游 ABI 兼容路线，不宣称彻底去重 |
| HTTP/TLS/取消 | 直接 reqwest 0.13.5（native-tls 保留）、rustls 0.23.46（10-18 补丁）、h2 0.4.16、Tokio 1.53.2 | 禁止重定向不取代 SSRF；Telegram 适配器保留 SDK 所需的 reqwest 0.12.28；平台运行证据分别报告 |
| 内存缓存与脚本 | lru 0.18.5；ha-core/ha-workflow 的 rquickjs 0.14.0 + serde 0.8.0 成对 | 不新增 unsafe 字节借用，保留原容量/超时/内存/取消语义 |
| 图表与 PDF 导出的内容清洗 | [#946](https://github.com/shiwenwen/hope-agent/pull/946) 将 DOMPurify override 下限和锁定版本更新至 3.5.1，覆盖 Mermaid 和 jsPDF | 沿用原有标签白名单、清洗配置和 CSP |
| 桌面更新 | updater Rust/JS 2.14.0（10-19 配对维护），应用 `allowDowngrades=false` | 不接触生产更新源，不安装真实应用更新；签名/重启审批保持 |

Tauri [GHSA-w28w-mhc8-qvjv](https://github.com/tauri-apps/tauri/security/advisories/GHSA-w28w-mhc8-qvjv)、PDF [RUSTSEC-2026-0187](https://rustsec.org/advisories/RUSTSEC-2026-0187.html)、XML [0194](https://rustsec.org/advisories/RUSTSEC-2026-0194.html)/[0195](https://rustsec.org/advisories/RUSTSEC-2026-0195.html)、TLS [0285](https://rustsec.org/advisories/RUSTSEC-2026-0285.html) 和 HTTP/2 [0258](https://rustsec.org/advisories/RUSTSEC-2026-0258.html) 为当前范围的原始来源。GTK/glib 与维护停更告警仍需按平台/调用链裁决；未取得兼容替代时不强塞跨 ABI patch。

### 2026-12-04 Excel 解析安全维护

通用 Excel 文本提取使用 [calamine 0.39.0](https://github.com/tafia/calamine/releases/tag/v0.39.0)，覆盖旧式工作簿解析的 [RUSTSEC-2026-0628](https://rustsec.org/advisories/RUSTSEC-2026-0628.html) 和复合文件容器的 [RUSTSEC-2026-0436](https://rustsec.org/advisories/RUSTSEC-2026-0436.html)。该路径通过 `open_workbook_auto` 读取工作表和单元格。0.39.0 将容器读取交给 `cfb 0.16.0`，并使用 `quick-xml 0.42.0` 和 `zip 9.2.2`。部分格式异常的文件现在可能返回解析错误。

带预算的 Office 字节提取继续使用自有 ZIP/XML 解析和原有大小、深度与解压限制。若正常工作簿出现兼容问题，在修补后的解析器上修复该格式，或临时停用受影响的提取入口，并保留原文件。

### 2026-10-18 rustls 安全补丁

共享锁文件仅将 rustls 0.23.45 提升到 [0.23.46 正式版](https://github.com/rustls/rustls/releases/tag/v%2F0.23.46)，覆盖 [RUSTSEC-2026-0346](https://rustsec.org/advisories/RUSTSEC-2026-0346.html)、[0347](https://rustsec.org/advisories/RUSTSEC-2026-0347.html)、[0348](https://rustsec.org/advisories/RUSTSEC-2026-0348.html)、[0349](https://rustsec.org/advisories/RUSTSEC-2026-0349.html) 的修复下限。四项分别涉及会话 Debug 泄密、ECH 拒绝后发送缓冲数据、Brotli 证书解压分配和后续连接的密钥交换降级，不能笼统称为证书验证绕过。

直接 reqwest 的 native-tls 路线及 Telegram 兼容客户端不变；共享 rustls 由 chromiumoxide/reqwest 等传递依赖引入，跨目标特征解析仍为 ring/std/tls12，未启用 rustls 的 Brotli 证书解压（与 reqwest 的 HTTP Brotli 压缩不同）。项目未直接配置 ECH、自定义 rustls 会话存储或输出其会话 Debug。版本范围命中与这些调用条件分开记录，普通编译/CI不替代畸形握手、跨平台运行或真实 Provider 验收；回滚不得退回已知受影响的 rustls 版本。

### 2026-10-19 依赖机器人配对维护

[#839](https://github.com/shiwenwen/hope-agent/pull/839) 的 Cargo 分组更新带入 Tauri 2.12.4 与 updater 2.14.0；前端同步 API 2.12.4 和精确 updater 2.14.0，避免 Rust/JS minor 不一致导致桌面发布构建失败。保留 `allowDowngrades=false`、公钥、端点、CSP 与 capability。上游 minisign-verify 0.3 支线由桌面插件使用，自有 headless 更新器仍用原有 0.2.5；不能把插件升级描述成整个签名图均已更新。

分组中的 0.x 变化按调用边界核查：tauri-utils 的构建链使用 dom_query 0.28；Tauri 接收 auto-launch、infer、tao/wry、tray-icon 等上游适配；项目不直接跨接这些类型。保留现有 HTML→Markdown、分词 singleton、PDFium 渲染与更新桥调用，不因分组名声称无行为变化。官方 [Tauri 变更](https://github.com/tauri-apps/tauri/releases/tag/tauri-v2.12.4) 与 [updater 变更](https://github.com/tauri-apps/plugins-workspace/releases/tag/updater-v2.14.0) 需结合精确头编译、CI 和审查证据；不包含真实桌面/系统安装或 Provider 验收。

2026-10-20 的实际发布 CLI 预检进一步发现 dialog、notification、process 的 Rust/JS minor 不一致。JS 侧分别对齐 2.8.3、2.7.0、2.4.0，Cargo 解析版本不变；主包和 updater 的配对不足以证明全部插件兼容。版本守卫现覆盖所有已声明的官方 JS 插件及其原生对应项，继续按实际锁定版本比较 major.minor，允许 patch 差异；缺失任一对应项也拒绝。该检查及合成夹具不替代实际四平台构建、系统权限、通知交互或重启验收。

## 2026-10-23 Node 构建运行时安全补丁

[Node 官方安全公告](https://nodejs.org/en/blog/vulnerability/october-2026-security-releases)提供24.22.1补丁。main的Lint运行39914864235（提交b33bfa7b）的setup-node日志实际读取缓存24.21.0，浮动major并未获取补丁。五处既有setup-node统一固定24.22.1，保留Actions完整摘要、job名称、matrix和门禁。后续补丁应显式维护该版本，不回退受影响补丁；普通CI会读回实际安装版本。

Docker前端构建基础镜像node:24-bookworm-slim刷新后，digest `sha256:55fb5f5a527ea2c5c4a95f963e48ef90aa38c7b346054fdc8ee9957a2b55d205` 的无网络、只读根、无挂载隔离容器读回24.22.1。此证据仅覆盖该镜像digest及当前平台，不表示历史缓存已刷新、多架构完整构建、生产部署或宿主软件已升级。Dockerfile未改，镜像digest固定的既有独立PR归原主责。

## 2026-10-24 前端依赖安全补丁

[#853](https://github.com/shiwenwen/hope-agent/pull/853) 收敛为 Vite 8.3.4、Vitest / @vitest/mocker 4.1.12 与 DOMPurify 3.4.17 的维护包。同步 Vite 的工作区精确 override，避免仅修改 package.json 后仍解析 8.3.0；DOMPurify 的共享下限覆盖 Mermaid 与 jsPDF 两条传递路径。Vite 所需的 Rolldown 1.2.15 / @oxc-project/types 0.155.0 由上游内部消费，项目没有直接跨接其类型；通过实际构建验证。其余分组升级保留基线版本，React Hooks 7.1.1 新规则迁移另行处理，不改现有 ESLint 配置。

Vite 的 [launch-editor 公告](https://github.com/vitejs/launch-editor/security/advisories/GHSA-698v-4r3x-3vcv)、[路径越界公告](https://github.com/vitejs/vite/security/advisories/GHSA-rq7h-c2jc-7f22) 和 [WASM 文件头公告](https://github.com/vitejs/vite/security/advisories/GHSA-vfpm-58rq-9qcg) 的修复下限为 8.3.3；本包采用机器人已提出的 8.3.4 正式补丁。Vitest [手动 mock 注册注入公告](https://github.com/vitest-dev/vitest/security/advisories/GHSA-qxg6-89mg-rqv8) 的修复下限为 @vitest/mocker 4.1.12。以上涉及开发或测试服务器，不将依赖版本匹配描述成已证实的发布产物远程执行。

DOMPurify 的 [模板与 shadow root](https://github.com/cure53/DOMPurify/security/advisories/GHSA-cg2g-xh64-v4q7)、[IN_PLACE hook](https://github.com/cure53/DOMPurify/security/advisories/GHSA-mrv2-3pqr-j5jr)、[XHTML SMIL](https://github.com/cure53/DOMPurify/security/advisories/GHSA-c6gr-qvv4-5v3f) 三项公告均以 3.4.17 修复。npm 评级与发布者的 low 评级有差异；三者均要求非默认设置或特定 hook / 模板处理，当前应用未发现对应配置。保留 Mermaid strict 字符串清洗和 CSP，不新增允许标签、原地清洗或模板执行。锁文件、隔离合成检查、构建和普通 CI 分别提供证据，不替代真实桌面、恶意内容全入口或 Provider 验收；回滚不得恢复这些已知受影响版本。


## 2026-10-25 emSign 信任链安全补丁

同一来源 `rustsec:CVE-2026-111943` 的 [RUSTSEC-2026-0382](https://rustsec.org/advisories/RUSTSEC-2026-0382.html) 与 [0383](https://rustsec.org/advisories/RUSTSEC-2026-0383.html) 分别约束证书验证器与随包根证书。共享锁文件仅将 `rustls-webpki` 0.103.15 提升至 0.103.16、`webpki-root-certs` 1.0.9 提升至 1.0.10；两者均为已正式发布、未撤回的兼容补丁，发布包 SHA-256 与注册表校验值一致。上游前者在路径构建时拒绝八项已不受信任的 emSign 中间证书公钥，后者移除 `emSign ECC Root CA - G3`。原公告条件是配置的信任锚允许相关证书路径，不能将版本匹配直接描述成当前设备已被攻击。

项目没有直接调用 webpki 或穷举其错误；`rustls` 0.23.46 经 chromiumoxide/reqwest 等传递路径使用验证器。`rustls-platform-verifier` 0.7.0 的随包根证书用于 wasm32 路线；原生平台分别使用系统信任，不因锁中包含该包就声称每个平台都使用随包根。补丁保留现有 ring/std/tls12 特征、直接 reqwest 的 native-tls 路线、SSRF、重定向守卫及证书验证策略，不写用户证书库或 Provider 配置。`webpki-root-certs` 的最低 Rust 版本由 1.70 升至 1.71，低于项目既有工具链，不新增宿主升级要求。

本地编译、锁文件范围核验与隔离的上游合成证书路径测试分别留证；它们不替代真实 Provider、设备系统信任库、跨平台 TLS 或生产验收。回滚应保留受支持的已修补兼容图，不恢复上述已知受影响版本，也不通过关闭证书验证恢复连接。

## 2026-10-29 测试 HTTP 依赖安全补丁

[#868](https://github.com/shiwenwen/hope-agent/pull/868) 将原 npm 分组收敛为 `jsdom 29.0.2 → undici 7.30.1` 的锁文件修补，替换 7.25.0；符合 jsdom 的 `^7.24.5` 范围，Node 下限仍为 20.18.1。package.json、React、UI、ESLint 与 Hooks 规则保持基线版本；本包不承担分组中其余版本迁移。

上游 [7.30.1 正式发布说明](https://github.com/nodejs/undici/releases/tag/v7.30.1) 与八项 GHSA 公告分别涉及 Agent 的 TLS 回调丢失、TLS 1.2 重协商错误、跨源重定向缓存、内容编码和解压异常、SRI 算法名大小写、EventSource 缓冲与 WebSocket PONG 背压；锁中版本匹配不等于当前应用可被远程利用。发布包 SHA-512 与 npm 元数据和锁文件一致。实际调用只在 jsdom 开发依赖链：jsdom 使用 Dispatcher、全局 dispatcher、私有 wrap/unwrap handler 和 WebSocket，因此兼容核验包含这些接口及本地 HTTP 重定向、Cookie、压缩正文和子资源加载。

jsdom 自有重定向、解压与 SRI 实现不因 Undici 补丁自动获得安全验收。该补丁不替换 Node 内置 fetch 或桌面 WebView 的网络栈，也不改变 Rust 的 SSRF、证书验证、CSP 或权限守卫。隔离合成检查、普通测试与 CI 各自留证，不代表真实 Provider、生产、宿主升级或全入口攻击验收；回滚须保留已修补的兼容版本。

## 2026-11-05 更新验签依赖统一

自有 `ha-updater` 与桌面插件共同锁定 `minisign-verify 0.3.0`，消除 0.2.5 重复支线；公钥、manifest、下载/解包顺序、`allow_legacy=false` 和确认门保持原合同。
[上游 0.2.5](https://github.com/jedisct1/rust-minisign-verify/blob/0.2.5/src/crypto/ed25519.rs) 与
[0.3.0](https://github.com/jedisct1/rust-minisign-verify/blob/0.3.0/src/crypto/ed25519.rs) 的 Ed25519 实现相同，均检查 `S < L`。
SDK-21 的版本差异只能作为维护线索，不能推导旧锁可接受非规范签名；专项原归档只读，纠偏证据留在行动卡与本轮受控记录。
相同公开测试公钥及签名在升级前后覆盖合法/篡改/legacy/非规范全局签名，不读取任何发布私钥，不宣称真实更新安装、任意 payload 伪造或全图安全验收。

## 2026-11-13 CI 依赖与 Node 安全补丁

[#905](https://github.com/shiwenwen/hope-agent/pull/905) 将五处 `setup-node` 固定到 [Node 24.22.3 正式安全版](https://nodejs.org/en/blog/release/v24.22.3)，覆盖上游列出的 HTTP/2、TLS、代理错误脱敏等修复。工作流安装版本受影响，不据此断言产品入口可被利用；该维护只覆盖 CI 构建运行时，宿主与 Docker 镜像由各自主责维护。回滚应选已修补的兼容 Node 24 版本。

同包更新完整 SHA 固定的 pnpm/action-setup 6.1.1、docker/login-action 4.8.0 与 setup-rust-toolchain 2.0.1。已审阅上游源码差异：pnpm 修复共享 store 引导及缺失缓存目录保存；Rust 更新内部缓存 Action，但本项目仍禁用其缓存；Docker 调整 Docker Hub OIDC 默认期限，本项目显式登录 GHCR，不进入该路径。保留 packageManager、Actions 输入、权限、job 名、matrix、merge_group 和受保护门禁。普通检查及精确 head CI 分别留证，不代表发布、生产登录或真实桌面验收。

## 2026-11-21 KaTeX 公式渲染安全补丁

直接依赖固定为 KaTeX 0.18.2，工作区 override 复用直接依赖的版本，让 `@streamdown/math`、`rehype-katex`、Mermaid 和 `@lobehub/ui` 使用同一套渲染器与样式。聊天 Markdown 和知识笔记预览继续按需从本地包加载公式样式。0.18 引入内部 CSS 类前缀，搜索高亮使用的 `.katex-mathml` 选择器仍适用。

0.18.2 修正已有原型污染条件下的公式信任限制。公式渲染沿用现有信任设置、Markdown 清洗与 Tauri CSP。升级时保持渲染器、样式和传递依赖配套，修复下限为 0.18.2。 [KaTeX 安全公告](https://github.com/KaTeX/KaTeX/security/advisories/GHSA-238p-pmpm-9mq7) [0.18.0 变更说明](https://github.com/KaTeX/KaTeX/releases/tag/v0.18.0)

## 2026-12-09 CI 与发布构建的 Node.js 安全更新

四个工作流中的五处 `setup-node` 使用 [Node.js 24.24.0 LTS](https://nodejs.org/en/blog/release/v24.24.0)，覆盖前端检查、发布、macOS x64 构建与 R2 发布镜像。`24.22.3` 属于[上游公告](https://nodejs.org/en/blog/vulnerability/december-2026-security-releases)列出的受影响版本。24.24.0 包含 HTTP/2、TLS 和公共 PEM 解析等安全修复。

此版本固定适用于 GitHub Actions 安装的构建工具链。Docker 前端构建镜像与本机 Node 版本需按各自的发布与维护流程核验。若需回滚构建工具链，选择已验证兼容且包含上述修复的 Node.js 24 LTS 版本。
