# 对话与模型服务架构

> 返回 [文档索引](../../README.md) | 更新时间：2026-08-23

本文讲清 Hope Agent 如何"接上任意一家大模型、把对话跑起来、并在出问题时优雅降级"。覆盖 Provider 配置系统、四种 API 协议的适配、Thinking/Reasoning 回传、Failover 模型链、以及对话数据的双轨落盘。

---

服务商品牌图标统一由 `src/components/common/ProviderIcon.tsx` 映射。彩色模式优先使用上游提供的 `Color` 组件；没有彩色组件或指定品牌色时使用继承主题前景色的单色图标。`@lobehub/icons` 5.22.0 的 Stepfun 仅提供单色标识，保持这一降级路径，避免强制黑色导致深色主题下不可见。

## 核心思想

Hope Agent 要面对一个碎片化的现实：市面上有几十家大模型服务商，它们**协议不同**（Anthropic Messages、OpenAI Chat、OpenAI Responses、ChatGPT OAuth）、**表达"多想一会儿"的方式不同**（有的传 `reasoning_effort`，有的传 `thinking budget_tokens`，有的传 `enable_thinking`）、**流式事件格式不同**、**可靠性也参差不齐**（限流、过载、超时、上下文溢出随时可能发生）。

整个子系统围绕四个关键设计把这份复杂性收敛掉：

1. **协议归四类**。所有服务商无论叫什么名字，最终都归到 4 种 `ApiType` 之一。适配层只需实现四套请求构建 / SSE 解析 / 历史持久化，新增服务商只是往模板表里加一条配置。

2. **对话历史只有一份、可按需变形**。`conversation_history` 是一段活在内存里的 JSON 消息序列。每个 Provider 在发请求前，把它**标准化**成自家 API 需要的形状。这样即使中途从一个服务商降级到另一个，历史也能无损转译过去。

3. **失败是常态，用模型链兜底**。每一轮对话不是"调一个模型"，而是"走一条模型链"。执行器先给错误分类，再决定是**原地重试**、**紧急压缩后重试**、还是**跳到链上的下一个模型**。

4. **展示与上下文两条落盘通道**。同一段对话以两种形态存进 SQLite：一条一行的 `messages` 表喂前端展示与搜索；整段序列化的 `context_json` 喂下一轮 API 调用。二者服务于完全不同的读取模式。

理解了这四点，后面的所有细节都只是它们的展开。

**关联源码**：`crates/ha-core/src/provider/`（Provider 配置与写入契约）、`crates/ha-core/src/agent/`（Agent 状态与 runtime contract）、`crates/ha-agent-runtime/src/provider_adapters/`（四套协议实现）、`crates/ha-agent-runtime/src/{engine,streaming_loop}.rs`（主执行机）、`crates/ha-core/src/failover/`（错误分类与策略）、`crates/ha-core/src/chat_engine/`（TurnKernel、durability/finalize）、`crates/ha-core/src/session/`（持久化）、`crates/ha-config-schema/src/provider.rs`（配置 wire 类型）。

---

## 1. Provider 系统

### 单条系统消息的端点兼容

Hetzner `https://inference.hetzner.com/api/v1` 与 OVHcloud
`https://oai.endpoints.kepler.ai.cloud.ovh.net/v1` 的 OpenAI Chat 请求将稳定 system、
受信 Run instruction 与 Coding Profile 按原顺序用空行合并到首条 system。Qwen3.8-27B
[固定版本模板](https://huggingface.co/Qwen/Qwen3.8-27B/blob/3121a14ab17816cbc8b7897b15149ddacb2e39ce/chat_template.jinja)
拒绝位于索引 0 以外的 system，即使它们连续处于请求开头；单 user 消息的模型测试不能覆盖该限制。

匹配仅限上述 HTTPS 主机、443 端口与规范路径，允许末尾 `/`；其它端点保持原形状。
合并只消费受信 instruction，不移动会话历史，不提升 `<hope_round_data>`、召回或外部内容权限。
计量使用同一合并函数：混合了运行指令的完整 system 条目计入固定动态输入，稳定段计量留空，
避免把整条动态消息声称为稳定缓存；历史仍是可独立预算的历史 lane。Provider 返回的实际用量照常入账。
该兼容仅经离线请求形状与模板验证，不表示真实账号、全部模型、工具续轮或生产端点验收。


### 1.1 两个核心枚举

Provider 相关的 wire 类型（跨进程序列化的纯数据）住在 `crates/ha-config-schema/src/provider.rs`，`ha-core::provider` 原样再导出——脱敏 / 写入 helper 等带凭据的逻辑仍留在 `ha-core`。

一切从两个枚举开始：**用什么协议说话**（`ApiType`）、**怎么表达推理强度**（`ThinkingStyle`）。

```mermaid
graph LR
  subgraph ApiType["ApiType 协议类型（4 种）"]
    A1["Anthropic<br/>POST /v1/messages"]
    A2["OpenaiChat<br/>POST /v1/chat/completions"]
    A3["OpenaiResponses<br/>POST /v1/responses"]
    A4["Codex<br/>Responses 变体 + ChatGPT OAuth"]
  end

  subgraph ThinkingStyle["ThinkingStyle 推理参数格式（5 种）"]
    T1["Openai<br/>reasoning_effort"]
    T2["Anthropic<br/>thinking.budget_tokens"]
    T3["Zai<br/>暂同 Anthropic"]
    T4["Qwen<br/>enable_thinking"]
    T5["None<br/>不发送任何推理参数"]
  end
```

- `ApiType`（kebab-case 序列化：`anthropic` / `openai-chat` / `openai-responses` / `codex`）决定走哪套适配器。Codex 的默认端点是 `https://chatgpt.com/backend-api/codex`，其余三种默认指向各自官方域名。
- `ThinkingStyle` 默认是 `Openai`。`Zai` 目前与 `Anthropic` 走同一套 `budget_tokens` 格式，单列出来是为将来 Z.AI 分化时留位置。

### 1.2 ProviderConfig：一个服务商的完整配置

| 字段 | 类型 | 说明 |
|------|------|------|
| `id` | String (UUID) | 唯一标识 |
| `name` | String | 用户自定义显示名 |
| `api_type` | ApiType | 协议类型 |
| `base_url` | String | API 端点 |
| `api_key` | String | 单密钥凭据（Codex 走 OAuth，此处为空）。遗留字段——多密钥场景优先用 `auth_profiles` |
| `auth_profiles` | Vec\<AuthProfile\> | 多密钥档案：非空时取代 `api_key`，供限流/鉴权/计费错误时**自动轮换密钥** |
| `models` | Vec\<ModelConfig\> | 可用模型列表 |
| `enabled` | bool | 启用/禁用 |
| `user_agent` | String | 自定义 User-Agent 头（空串会被 `sanitize` 回落到默认值，避免部分网关对空 UA 返 403） |
| `thinking_style` | ThinkingStyle | Provider 级推理参数格式 |
| `allow_private_network` | bool | 显式允许 base_url 落到私网/环回地址（自托管 Ollama / LM Studio 用）；为 true 时前端保存会把该 host 追加进 SSRF 可信列表 |
| `currency` | Option\<Currency\> | 模型单价币种（`USD` / `CNY`），缺省 = USD |

**多密钥轮换（`auth_profiles`）** 是 Provider 系统里容易被忽略的一层能力：一个服务商下可以挂多个 `AuthProfile`（各带自己的 `label` / `api_key` / 可选 `base_url` 覆盖 / `enabled` 开关）。`effective_profiles()` 给出当轮可用的档案序——Codex 恒返回空（走 OAuth 不用 key），有 `auth_profiles` 时返回其中 enabled 的档案，否则把遗留 `api_key` 合成成一个默认档案。Failover 执行器就是在这个档案序上做限流/鉴权/计费错误后的密钥轮换。

**币种与成本**：单价一律照厂商价目页**原文录入**，币种由 Provider 级 `currency` 声明。换算集中在 `dashboard::cost::resolve_cost` 一处，按 `CNY_PER_USD`（kernel 常量，当前 `7.0`，粗粒度只服务成本展示）折算成 USD；模板、GUI、导入导出全程透传数字不换算。内置模板中 qwen / volcengine / tencent 标 `CNY`。

### 1.3 ModelConfig：一个模型的配置

| 字段 | 类型 | 说明 |
|------|------|------|
| `id` | String | 模型标识（如 `claude-sonnet-4-6`） |
| `name` | String | 显示名（如 `Claude Sonnet 4.6`） |
| `input_types` | Vec\<String\> | 支持的输入模态：`["text", "image", "video"]`；**空 = 未配置**（视为支持视觉，交给 API 判定）、非空但不含 `image` = 显式声明不支持视觉 |
| `context_window` | u32 | 上下文窗口（tokens），默认 200_000 |
| `max_tokens` | u32 | 最大输出 tokens，默认 8192 |
| `reasoning` | bool | 是否支持推理 |
| `thinking_style` | Option\<ThinkingStyle\> | 模型级覆盖；`None` = 继承 Provider 级 |
| `cost_input` / `cost_output` | Option\<f64\> | 每百万 token 单价。`None` = 未标价（回退内置估算表），`Some(0.0)` = 明确不按 token 计费（本地模型、包月端点，如实记 $0）——两者语义不同，勿混写 |

**推理是否真正开启，是三段式解析的结果**（`effective_thinking_style_for_model`）：

```mermaid
flowchart TD
  Q["某模型这一轮该用哪种 ThinkingStyle？"] --> R{"model.reasoning == false?"}
  R -->|是| N["ThinkingStyle::None<br/>能力本身就不支持，硬关"]
  R -->|否| M{"模型级 thinking_style 有值?"}
  M -->|是| MM["用模型级覆盖"]
  M -->|否| PP["用 Provider 级 thinking_style"]
```

因此"模型支持推理"（`reasoning` 声明的**能力**）与"这一轮是否真的发送 thinking 参数"（三段式解析决定的**行为**）是两个层次，不要混为一谈。

`model_supports_vision(model_id)` 同理是 catalog 驱动、零 API 往返：查不到模型或 `input_types` 为空则默认支持（旧配置升级不静默丢视觉），非空且不含 `image` 则判定不支持——这正是[视觉桥](#11-视觉桥vision-bridge)的触发门。

### 1.4 AppConfig：全局配置根

持久化到 `~/.hope-agent/config.json`，与 Provider 相关的顶层字段：

- `providers`：已注册的 Provider 列表
- `active_model`：当前选中的模型 `{providerId, modelId}`
- `fallback_models`：全局降级模型链
- `proxy`：全局代理（`system` / `none` / `custom`），作用于所有出站 HTTP
- 其余子配置（`compact` / `notification` / `mediaGen` / `webSearch` …）见各自文档

### 1.5 前端模板

内置模板住在 `src/components/settings/provider-setup/templates/`，按用途分四个文件，用户在 GUI 里一键套用后即成为一份 `ProviderConfig`。当前约 **50 个内置 Provider、数百个预设模型**（模板文件是唯一权威，随版本增删）：

| 文件 | 类别 | Provider 数（约） | 特点 |
|------|------|:---:|------|
| `international.ts` | 国际 | 8 | Anthropic / OpenAI / Google / xAI / Mistral / DeepSeek / Unbiased 等 |
| `china.ts` | 国内 | 11 | Kimi / 通义千问 / 豆包 / 智谱 / MiniMax 等，多标 CNY 计价 |
| `infrastructure.ts` | 基础设施 / 聚合 | 26 | OpenRouter / Groq / Together / Fireworks / 各类网关与 TEE 推理 |
| `local.ts` | 本地 / 自托管 | 5 | Ollama / LiteLLM / vLLM / LM Studio / SGLang，指向 `127.0.0.1` |

> 精确复核：Provider 数量以四个模板数组的顶层 `key` 为准，模型数量以各 Provider 的 `models[*].id` 为准；`templateHygiene.test.ts` 负责校验关键能力与模型参数。不要用全文 `id:` 行数推导 Provider 数量。

模板里最值得记的是**协议归类**——大多数国内/聚合服务商都用 `openai-chat`（OpenAI 兼容），少数走原生 `anthropic`（MiniMax、Kimi Coding、Synthetic 等），OpenAI 官方与 GitHub Copilot 走 `openai-responses`。推理格式则跟着服务商走：智谱标 `zai`、通义/百炼标 `qwen`、Anthropic 系标 `anthropic`，其余多为 `openai`。这套"模板 → ApiType → ThinkingStyle"的映射就是新增服务商时要填对的三件事。

Unbiased 直连模板使用 `openai-chat` 和 `https://api.unbiased.ai/v1`，复用现有流式、工具与用量路径。官方 26.10 发布页确认当前别名 `pareto` 指向 26.10，固定 ID `pareto-26.10` 也可用；`pareto-26.9` 仍保留，`pareto-26.10-preview` 正在退役。26.10 支持文本/图片输入、工具调用和 1M 上下文，API 标准价为输入/输出 USD `0.8/3.2` 每百万 Token，缓存输入 `0.03`；26.9 为 `2.5/7.5`。模板输出 `131_072` 取自官方集成示例，作为产品预算而非服务端上限。[官方 API 文档](https://unbiased.ai/developers/)明确未实现 `GET /v1/models`、未知 ID 不拒绝且可能按 Pareto 计费，故模板仅列出官方文档 ID。新账户人工审核，Team 需预付额度，生产用途需要单独书面协议；缓存价不在现有标量成本字段拆分展示。模板显式使用 `thinkingStyle: none`，不发送未经文档确认的推理参数。

#### 2026-10-12 稳定模型适配

- Anthropic 直连模板新增 `claude-haiku-5-5`（1,000,000 上下文、128,000 输出，文本/图片输入）。主轮沿现有适配器使用自适应思考并请求摘要思考文本，单次请求显式设置默认自适应模式和前缀绑定，并保留签名、遮蔽块和前缀绑定的丢块策略；关闭思考时只发送 `thinking.type=disabled`，移除残留 effort，不传采样参数。Haiku 5.5 的 `xhigh` 保留原值，`minimal` 映射到 `low`，其它 Claude 5 映射不变。官方第三方兼容端点不继承直连策略。[迁移指南](https://platform.claude.com/docs/en/models/haiku-5-5/migration-guide)、[推理档位](https://platform.claude.com/docs/en/build-with-claude/effort)
- xAI 直连 Chat 模板新增 `grok-4.7`，支持文本/图片输入与 500,000 上下文。厂商没有独立文本输出上限，预设输出采用 64,000，为输入和工具历史保留上下文容量，不冒充厂商硬上限；官方 HTTPS 端点将 `minimal` 映射到 `low`、`max` 映射到 `xhigh`。推理不能关闭，省略字段时仍使用厂商默认值。新建候选仅移除公告精确命中的五个旧 ID，既有配置不迁移。[Chat 示例](https://docs.x.ai/developers/model-capabilities/legacy/chat-completions)、[退役公告](https://docs.x.ai/developers/migration/may-15-retirement)
- Fireworks 新增 `accounts/fireworks/models/deepseek-v4p1-flash`、`accounts/fireworks/models/glm-5p3`、`accounts/fireworks/models/glm-5p3-flash`。公开页面的模型元数据给出 1,048,576 上下文，输出预设采用官方示例 131,072 的保守上限，不据此宣称部署硬上限；两个 Flash 预设支持图片，GLM 5.3 只支持文本。使用现有 Chat 流式、工具、用量与推理参数路径，不扩展区域、Priority、Fast 或托管执行面。[Standard 定价](https://docs.fireworks.ai/serverless/pricing)
- MiniMax 原厂 `https://api.minimax.io/anthropic` 新增稳定 `MiniMax-M3`，文本/图片、1,000,000 上下文，输出采用官方推荐的 131,072 预设（API 文档允许最大 524,288）。主轮未设置思考强度时省略 thinking、保留默认关闭；明确开启或关闭才发送 `thinking.type=adaptive|disabled`，不传旧 `budget_tokens` 或不适用的 effort。其它 MiniMax 模型、网关和 M3.1 Preview 不继承本策略；仅移除兼容接口未声明支持的 VL-01 新建候选。视频、文件上传、Priority 和 Preview 套餐边界未扩展。基础价 $0.30/$1.20，超过 512K 输入时 $0.60/$2.40。[兼容文档](https://platform.minimax.io/docs/api-reference/text-anthropic-api)、[输出限制](https://platform.minimax.io/docs/api-reference/text-chat-openai)、[价格](https://platform.minimax.io/docs/pricing/overview)
- Google 直连新建候选移除 2026-10-08 弃用并转向新版的 `gemini-3.7-flash` / `gemini-3.5-flash`，以及 2026-09-18 起仅限既有用户的 Gemini 2.5 三项；已有配置和网关不自动改写，替代稳定模型已在模板中。[官方变更记录](https://ai.google.dev/gemini-api/docs/changelog)
- 新模型模板与大盘估算使用基础输入/输出价。Haiku 5.5 超过 100,000 输入令牌时为 $0.50/$2.50，Grok 4.7 超过 200K 时为 $4/$12；单组价格配置无法表达这些阶梯与缓存费，用户价格继续优先，估算不等于账单。

#### 命令行初始化模板

命令行初始化的 Anthropic 直连模板在 `Primary model id` 中预填 `claude-sonnet-5-5`。Anthropic 将 Claude Sonnet 4.5 及其未带日期的别名列入 2026-11-30 的退役范围。确认该步骤时，初始化通过 `add_and_activate_provider` 保存并激活用户确认的模型。用户可以在提示处输入其他型号，已有连接可在模型设置中手动迁移。[Anthropic 退役公告](https://platform.claude.com/docs/en/about-claude/model-deprecations#2026-09-30-claude-sonnet-4-5-model)

#### 模型目录补全

`provider-setup/model-catalog.ts` 聚合全部内置模板，供新增与编辑模型时的 `ModelIdCombobox` 按模型 ID、显示名或服务商名检索。目录不发起网络探测，也不代表当前端点实际支持该模型；占位模型不进入候选。搜索优先按输入 ID 的大小写完整匹配，再做不区分大小写的模糊匹配，防止原厂与网关的大小写变体排序混淆。同一大小写敏感 ID 只有在输入模态、上下文窗口、最大输出与推理能力一致时才合并，能力不同的来源保留独立候选。

选择候选会填入模型 ID、显示名、输入模态、上下文窗口、最大输出和推理能力；当前服务商的端点、API 类型、凭据及模型推理参数格式保持不变。模型 ID 输入关闭系统自动纠错、自动大写和拼写检查。目录保留各来源的币种与报价，只提供当前服务商币种一致的首个报价，不作汇率转换；价格不同则先弹出来源与单价确认，取消保留原价，确认才覆盖输入与输出单价（`null` 与 `0` 语义不变）。自定义向导可选择 USD / CNY，测试与保存使用同一币种。

#### 运行时模型发现

`provider::discovery::discover_provider_models` 是 GUI 显式触发的只读列表操作，Tauri 命令与已鉴权的 `POST /api/providers/discover-models` 共用实现。OpenAI Chat / Responses 及 Anthropic 使用 API 基础地址下的 `GET /v1/models`；前两者使用 Bearer，Anthropic 保留既有密钥档案和工作区绑定请求头。按稳定 Provider / profile ID 在请求局部恢复打码密钥，选第一个已启用档案；不轮换、不尝试替代鉴权、不调用推理端点，不持久化任何结果。Codex 与完整推理 URL 不支持该入口。

请求经过现有 SSRF 策略、显式私网选择和可信主机列表，固定已核准解析地址，禁止重定向。响应每页上限 2 MiB、总计最多 2000 个模型和 10 页；Anthropic 只在同一端点以 `last_id` / `after_id` 翻页，总发现操作有 30 秒超时。其它分页形式、重复/缺失游标或上限命中标为 `truncated`，不跟随厂商返回的任意 URL。错误不回显响应正文、地址或凭据，候选反射当前密钥时拒绝结果。

列表仅投影模型 ID 与显示名，不把第三方自定义预算、能力或价格字段直接当配置。`ModelDiscovery` 默认不选候选，过滤已有的大小写敏感 ID，要求用户填写正整数上下文/输出上限（输出不超过上下文）并确认文本对话与工具兼容性；修改选择或上限会撤销确认。点击弹窗外部不关闭发现窗口；添加、取消、关闭按钮与 Esc 仍可明确退出，避免误触丢失草稿。加入仅追加到当前表单，沿既有 `provider/crud.rs` 的普通保存路径生效，active/fallback 不由发现操作改写。新模型明确文本输入、推理关闭、价格未标价；能力可继续由用户编辑。端点/凭据/档案变化或取消会使在途结果失效，旧响应不能写入新表单。

接口契约依据 [OpenAI 模型列表](https://developers.openai.com/api/reference/resources/models/methods/list)与 [Anthropic 模型列表](https://platform.claude.com/docs/en/api/models/list)。列表成功不等于真实账号的聊天、工具调用或模型能力验收；隔离 fixture 不调用真实服务商。

#### 2026-08-31 模板核验与迁移边界

- Cloudflare 新建模板使用账户 REST 路径 `https://api.cloudflare.com/client/v4/accounts/{accountId}/ai/v1`，第三方模型带 `anthropic/` 前缀，用户须填写账户 ID 与适用的 Cloudflare Token。已有网关配置不自动改写；Workers AI 还需网关标识请求头，不在该第三方模型模板中冒充支持。[官方 REST 说明](https://developers.cloudflare.com/ai-gateway/usage/rest-api/)
- Copilot 新建默认列表移除 7 月已退役的 Gemini 2.5 Pro / 3 Flash，以及 9 月 1 日将退役的 Gemini 3.1 Pro、Opus 4.6、Sonnet 4.6、Raptor mini。Sonnet 4.6 年付个人计划的例外仍可自行配置，既有配置不删除，也不把账户目录等同于全局可用性。[7 月公告](https://github.blog/changelog/2026-07-31-gemini-2-5-pro-and-gemini-3-flash-deprecated/)、[9 月退役公告](https://github.blog/changelog/2026-07-31-upcoming-august-2026-model-deprecations-in-github-copilot/)
- OpenAI 直连的 GPT-5.6 / Sol 基础输入/输出价为每百万令牌 4/20 美元，促销至少持续至 2026-11-21；Sonnet 5 直连基础价为 2/10 美元，已转为长期定价。同步内置估算表，不覆盖用户价格或网关模板报价。缓存、长上下文阶梯、实际账单与历史价不是本表表达的内容，大盘仍是估算而非账单；促销结束前重新核验。[Sol 定价](https://developers.openai.com/api/docs/models/gpt-5.6-sol)、[Claude 定价](https://platform.claude.com/docs/en/about-claude/pricing)

#### 2026-12-03 OpenAI o3 系列候选维护

OpenAI 将于 2026 年 12 月 11 日停用 `o3`、`o3-pro` 及各自带日期的版本。新建 OpenAI Responses 和 Chat Completions 连接的内置模板移除这两个别名。已有连接的用户可以在模型设置中手动选择对应端点支持的模型。OpenAI 推荐 `gpt-6.2-sol`，其中 Pro 用法需要 Responses API 的 `reasoning.mode: pro`，该参数需要单独完成适配验证。[OpenAI 退役公告](https://developers.openai.com/api/docs/deprecations)

#### 2026-10-17 OpenAI 限期候选维护

依据 [官方退役公告](https://developers.openai.com/api/docs/deprecations)，`o1`、`o1-pro`、`o3-mini`、`o4-mini` 于 2026-10-23 停用；两个 OpenAI 直连新建模板移除这些候选，保留已收录的 `gpt-5.6-sol` / `gpt-5.6-terra`。这是目录维护，不将旧型号强制映射到替代型号，也不为 `o1-pro` 自动增加 `reasoning.mode: pro`。另按 [官方深度研究说明](https://developers.openai.com/api/docs/guides/deep-research) 移除已于 2026-07-23 停用的 `o3-deep-research` / `o4-mini-deep-research` 新建候选；旧示例保留这些 ID 不代表仍可用，不新增托管研究工具或后台协议。已存配置、active/fallback 与网关目录均保持用户选择；真实账号与模型调用未验证。回退可恢复目录代码，到期后不再推荐退役型号。

#### 2026-10-15 MiniMax 新用户候选维护

复用依赖快检 10-15 已归档的官方[型号公告](https://platform.minimax.io/docs/guides/models-intro)和[Anthropic 兼容合同](https://platform.minimax.io/docs/api-reference/text-anthropic-api)：M2.5/M2.7 家族从 10-19 起不再对新用户开放，既有按量用户至 11-18 退役；M Plan / Token Plan 的旧名请求从 10-19 起由厂商转向 M3.1 Flash Preview。新建 `minimax` 模板仅清理 `MiniMax-M2.5`、`MiniMax-M2.7`、`MiniMax-M2.7-highspeed`，继续使用既有 M3 参数、端点与价格。模板驱动的模型补全随之更新；网关型号和已保存配置不迁移，active/fallback 不重选。Preview 套餐资格和 thinking/effort 另有合同，本次不新增。此次为静态目录维护与本地验证，不代表真实账号、流式工具、套餐路由或账单验收。

#### 2026-10-05 Fireworks 精确退役候选

01 专项本周成功归档确认 GLM 5.2 Fast 与 Kimi K2.6 Turbo/Fast 已退役；官方公告分别在 9 月 26 日确认 9 月 25 日退役生效、8 月 27 日列出 Turbo/Fast 退役。新建模板仅移除 `accounts/fireworks/routers/glm-5p2-fast` 和 `accounts/fireworks/routers/kimi-k2p6-turbo`。历史保存配置和 Dedicated ID 仍按字符串读写，不自动迁移；其它 router 不依名称相似删除。GLM 5.3/Kimi K3 替代路由及合成工具/流式/usage 验收仍待证据，本轮不新增候选。[官方变更记录](https://docs.fireworks.ai/updates/changelog)

#### 2026-09-21 DeepSeek Flash 与退役目录

DeepSeek 新建直连模板使用官方规范 ID `deepseek-flash`（V4.1 Flash），文本/图片、百万上下文与 384,000 最大输出；保留文本版 `deepseek-v4-pro`。新 Flash 模板和规范 ID 的兜底估价采用高峰输入/输出 0.30/1.20 美元每百万令牌；峰谷、缓存和公共假期没有纳入实际账单结算。旧 Flash 别名仍由官方接受，既有用户模型、显式文本输入限制与用户价格不自动改写，网关旧别名兜底报价也不按直连公告批量覆盖。[模型和价格](https://api-docs.deepseek.com/quick_start/pricing/)

只对官方 HTTPS 主机、443 端口和精确 Flash/Pro 型号应用 Chat 请求契约：模型 `reasoning=false` 或有效样式为 `None` 时优先关闭，即使仍保留旧档位；`none`（包含运行时关闭后得到的空值）也显式发送 `thinking.type=disabled`，开启时 `minimal/low → low`、`medium/high/xhigh → high`、`max → max`。档位在进入适配器前保留，不修改用户偏好；历史 `reasoning_content` 的既有工具回放规则不变，也不能借此清除旧历史。其他端点/协议保持原映射。[思考契约](https://api-docs.deepseek.com/guides/thinking_mode)

Fireworks 新建模板移除公告精确命中的 `accounts/fireworks/models/kimi-k2p6`（2026-09-25 无服务器退役）。此段记录历史证据边界；上述两个 Fast/Turbo 路由已由 10 月 5 日成功归档及官方公告确认并移除，其它别名仍待证据；不因名字相似删除用户专属部署或宣称替代模型已验证。[官方退役公告](https://docs.fireworks.ai/updates/changelog#upcoming-serverless-deprecation-older-deepseek-glm-muse-and-kimi-models)

#### 2026-09-07 模型与会话兼容边界

- 新建 OpenAI Responses 模板提供 `gpt-6-astra`（1,050,000 上下文、128,000 最大输出）；仅 `https://api.openai.com` 的精确模型 ID 采用 `low / medium / high / xhigh / max`，`none`、`minimal` 及未设置值映射为 `low`，省略温度等不支持的采样字段。直连 Chat 仅允许无工具请求；工具循环提示改用 Responses。中转端点沿其原有策略，不自动改用户模型、协议、报价。[官方请求规则](https://developers.openai.com/api/docs/guides/latest-model)
- Cerebras 的四项公共退役型号从新建列表移除；Together 新建目录已移除 `moonshotai/Kimi-K2.6` 和 `deepseek-ai/DeepSeek-V4-Pro-0813`。当前[官方弃用公告](https://docs.together.ai/docs/deprecations)列出 Kimi K2.6 于 2026-08-19 退役及不同精确 ID `deepseek-ai/DeepSeek-V4-Pro` 于 2026-08-27 退役；未核实 `DeepSeek-V4-Pro-0813` 的精确退役日期，目录清理不代表对该路由可用性的运行验证。用户已存配置与专属部署不迁移、不全局禁用同名 ID。Astra 与 Fable 5.1 的模板基础价均为每百万令牌输入 10 / 输出 50 美元；Astra 超过 272,000 输入令牌的阶梯及缓存、地区费用不由这两个字段表达，不能据大盘估算做完整账单核对。
- Anthropic 流式解析完整保存原始 `thinking`、`signature_delta` 拼接结果、`redacted_thinking.data`、文本和工具块顺序，包括最终轮。禁止用界面思考文本重建无签名块；其他协议的 `reasoning_content` 不转换成 Claude 思考。原始块进入会话历史，界面提示独立投影。
- 官方端点启用 `thinking-binding-controls-2026-08-01`，思考配置加 `block_binding.prefix_mismatch_behavior=drop_block`；Fable 5.1 即使未选档位也显式用自适应思考。动态系统前缀、工具表、压缩后缀或切旧模型仍可能使已有块失效，由服务端裁决；`input_transformations` 的前缀或模型失配会显示提示并记录稳定诊断原因，重复流事件去重，本地原块保留。无法验证的签名拒绝属于请求契约终态，不自动删块重试。这是一条明确可观察的兼容路径，不保证跨模型完整思考连续性。[官方绑定控制](https://platform.claude.com/docs/en/build-with-claude/preserved-thinking)

#### 2026-09-08 Gemini 3.8 Flash 补齐

Google 直连模板提供 `gemini-3.8-flash`，OpenRouter 模板提供独立核验的 `google/gemini-3.8-flash`；跨服务商模型补全可检索两个 ID。沿现有 Chat Completions 通道声明文本、图片输入，窗口 1,048,576、输出上限 65,536；原生音视频、PDF、托管智能体与持久思考签名不据此宣称已支持。[Google 模型规格](https://ai.google.dev/gemini-api/docs/models/gemini-3.8-flash)、[兼容接口](https://ai.google.dev/gemini-api/docs/openai)、[OpenRouter 模型目录](https://openrouter.ai/google/gemini-3.8-flash)

Google 官方 HTTPS 端点的精确 ID 将 `minimal` 调整为 `low`、`xhigh/max` 调整为 `high`，保留 `low/medium/high`。未指定档位或关闭参数发送时继续省略字段，由模型采用默认思考；这不等于关闭 Gemini 服务端推理。中转不套用官方档位特例，已有配置与用户价格不自动覆盖。

两个模板及大盘兜底估价补齐当前标准输入/输出价 0.75/3.75 美元每百万令牌。Google 此价格有效至 2026-12-31，2027-01-01 起为 1.5/7.5；到期前需重新核验并更新模板和估价表。OpenRouter 以其渠道当期报价为准。缓存、Batch/Flex/Priority 及用户账户的实际账单不由基础单价表达；本次仅离线契约验证，没有真实模型质量、延迟或费用实测。[Google 定价](https://ai.google.dev/gemini-api/docs/pricing)

#### 2026-10-19 Gemini 4 Argon 稳定型号

Google 于 2026-10-13 将 `gemini-4-argon` 标为 GA。其模型页给出统一 1,048,576 输入/输出上下文与同步 65,536 最大输出；超过 65,536 的 long decode 需 Interactions API 后台执行，Hope 当前适配器不走该协议。模板只声明文本/图片，因为这是已核验的 OpenAI Chat 兼容输入；不把原生音频、视频、PDF 或服务端工具计为 Hope 已接入。官方 OpenAI 兼容层列出此模型的 `reasoning_effort` 映射，并支持 Chat Completions、流式与函数调用；仅官方 Google HTTPS 主机、443 端口及精确模型 ID 应用 `minimal → low`、`xhigh/max → high` 映射，未设置或 `none` 不发送参数并保留 Google 默认 `medium`，因此不能表示为关闭思考。

2026-12-01 复核官方价目：Gemini 直连模板与使用大盘的内置估算表采用 Standard 付费档基础价格，输入 $4、输出 $20，单位为每百万令牌。大盘优先使用用户保存的模型单价。它不支持 Free tier 或 Google AI Pro。Google 的隐式缓存输入价为每百万令牌 $0.20，标量价格只覆盖普通输入和输出，账单按实际请求渠道及费率核对。[GA 更新](https://ai.google.dev/gemini-api/docs/changelog)、[模型限制](https://ai.google.dev/gemini-api/docs/models/gemini-4-argon)、[OpenAI 兼容](https://ai.google.dev/gemini-api/docs/openai)、[官方价格](https://ai.google.dev/gemini-api/docs/pricing)。

Google 已宣布弃用 `gemini-4-argon`。从 2026 年 12 月 15 日起，Google 将 API 请求转发给 `gemini-4-carbon` 并按 Carbon 费率计费。使用原 ID 时，应在转发后对照 Google 账单。[Google 弃用公告](https://aistudio.google.com/docs/deprecations#gemini-4-models)

#### Gemini 4 Carbon 直连预设

新建 Google Gemini 直连预设使用 `gemini-4-carbon`。主对话沿用 OpenAI Chat 流式适配器，模板声明文本和图片输入、1,048,576 个统一上下文令牌以及 65,536 个同步流式输出令牌。官方 Google HTTPS 主机、443 端口上的精确 Carbon ID 沿用 Argon 的推理档位映射，未发送推理参数时由 Google 使用默认 `medium`。已保存的 Argon 模型 ID 和配置继续由现有连接读取。大盘内置标准估价按 Carbon 普通输入每百万令牌 4 美元、输出 20 美元计算，优先使用用户保存的单价。复杂任务可能消耗更多思考令牌。[型号与限制](https://aistudio.google.com/docs/models/gemini-4-carbon)、[OpenAI 兼容](https://aistudio.google.com/docs/openai#thinking)、[标准价](https://aistudio.google.com/docs/pricing#gemini-4-carbon)、[迁移说明](https://aistudio.google.com/docs/whats-new-gemini-4-carbon#migrate-from-gemini-4-argon)。

#### Anthropic 工作区鉴权

`AuthProfile.anthropic_workspace_id` 的线上字段为 `anthropicWorkspaceId`：缺失或 `null` 表示限定工作区旧密钥；`Some` 表示用户已选择显式绑定，空串和非法 ID 必须在保存或发送前拒绝。该字段只在设置页每把密钥的“多工作区密钥”入口编辑，不增加 `ha-settings` 的服务商读写类别。不能根据密钥内容猜测其权限范围。[官方鉴权规则](https://platform.claude.com/docs/en/manage-claude/authentication)

`provider::anthropic_headers` / `anthropic_header_pairs` 统一构造请求头；绑定只发送到 Anthropic 官方 HTTPS 主机，既有中转配置不自动加入工作区或绑定控制。主对话、令牌计数、一次性调用、连接与模型测试共用该契约。密钥与工作区请求头设为敏感值，不写日志；缓存租户分区包含工作区。会话优先沿用已选档案的绑定，首次按第一条启用档案的绑定选取，同一服务商内只轮换到绑定相同的档案；不同工作区应分开建服务商。全部候选禁用或冷却时，不能通过无档案构造路径取回第一把密钥。

编辑页的连接测试、单模型测试与保存复用当前草稿，包括尚未保存的鉴权档案和工作区绑定。HTTP 返回的密钥占位符只在服务端按服务商 ID 与档案 ID 恢复到本次探测副本；显式输入的新密钥、清空操作及其他草稿字段保持不变，不回写配置、不回传明文。找不到对应已保存密钥时发送前拒绝。中转的备用 Bearer 探测通过 `anthropic_bearer_headers` 替换鉴权方式：只发 `Authorization`，不再同时带 `x-api-key`，其余版本和工作区头仍经统一校验。

#### 模型请求的重定向边界

模型、侧聊、摘要、独立审批模型、服务商/模型/嵌入探测以及媒体鉴权请求使用 `apply_model_proxy`；阻塞嵌入与崩溃自诊断使用 `apply_model_proxy_blocking`。两者在保留用户代理模式、超时与 User-Agent 的同时固定 `Policy::none()`，3xx 不授权把凭据或私有输入发往另一个端点；模型列表预检立即停止、不另发探测POST，Chat/Responses探测收到3xx返回明确失败，不显示“连接成功”。主对话与 STT 的既有禁止重定向策略保持。生成结果的无鉴权资源下载仍走各自的逐跳 SSRF 守卫，不由模型客户端自动跟随。

workspace 直接 reqwest 为 0.13.5，明确关闭默认 features，启用原有 native-tls、HTTP/2、system-proxy、query/form 与压缩/流式能力。共享依赖仍包含 rustls；Telegram 适配器通过 `reqwest_teloxide` 保留 SDK 要求的 0.12.28 客户端，不能据直接依赖升级声称所有 HTTP 支线已统一。此边界不替代发送前 SSRF、来源授权或用量记账。

#### 2026-10-14 聚合渠道覆盖补齐

OpenRouter 根据公开 `/api/v1/models` 中的精确 ID、输入类型、路由上下文、输出限制、基础报价与 `tools` 支持筛选 13 项当前稳定模型；上下文取目录与当前 top provider 的较小值，输出预设最多 128K，Grok 4.7 为 64K，给输入和工具历史留出容量。只声明 Hope 已支持的 text/image，公开视频、文件能力不自动开放。基础路由报价用于估算，缓存、长输入与路由变化不代表已精确入账。

Together Serverless 新增 GLM 5.3 / Flash、Kimi K3、MiniMax M3 与 DeepSeek V4.1 Flash，采用本渠道目录的上下文与单价，16K 输出为保守产品预设，非官方硬上限；只声明文本输入。模型级 `thinkingStyle: none` 避免发送仅适用于 GPT-OSS 的 OpenAI `reasoning_effort`，仍接收默认推理。Chat SSE 对字符串 `reasoning_content` 优先、其次 `reasoning`，沿用关闭思考、工具终态和真实用量的既有处理；不添加 Together 推理开关、隐藏重试或自建工具循环。模板采用当前官方 `https://api.together.ai/v1` 入口，旧用户端点不改写。来源：[模型目录](https://docs.together.ai/docs/serverless/models)、[兼容协议](https://docs.together.ai/docs/inference/openai-compatibility)、[推理](https://docs.together.ai/docs/inference/chat/reasoning)。

### 1.6 Provider 写入契约

所有对 `providers` 列表与 `active_model` 的写入，必须走 `crates/ha-core/src/provider/crud.rs` 的 helper——禁止在 Tauri / HTTP / onboarding / importer / local_llm 任何路径里直接 `providers.push` / `retain` 或手写 `active_model`。每个 helper 都带一个 `source: &'static str` 审计标签，并统一经 `mutate_config` 落盘（配置读写契约见 [config-system](../infra/config-system.md)）。

新增、添加并启用、批量导入和更新均先调用 `ProviderConfig::sanitize`，再校验工作区绑定：粘贴地址的首尾空白会去除，纯空白的档案地址覆盖会恢复为继承服务商地址；仍不满足官方 HTTPS 端点与有效工作区 ID 的配置拒绝写入。批量导入先完整校验所有项，任一项无效则整批不写入。

| Helper | 语义 |
|---|---|
| `add_provider(cfg, source)` | 生成新 ID 并追加到列表尾部；在同一次写入中补齐未配置或已硬失效的全局默认，保留仍存在的默认引用（包括已禁用渠道） |
| `add_and_activate_provider(cfg, model_id, source)` | 添加并把 active model 切到指定模型（onboarding 用） |
| `add_many_providers(cfgs, source)` | 批量导入、保留各自 id（importer 用） |
| `update_provider(cfg, source)` | 按 id 整体替换该 Provider；返回布尔=是否需要重建当前 Agent 缓存 |
| `delete_provider(id, source)` | 删除 Provider，并清理挂在其上的 `active_model` / fallback 引用 |
| `delete_providers_by_api_type(api_type, source)` | 按协议类型批量删除（如清空所有 Codex Provider） |
| `reorder_providers(order, source)` | 按给定 id 序列重排 |
| `set_active_model(provider_id, model_id, source)` | 唯一允许修改 `active_model` 的入口 |
| `ensure_codex_provider_persisted(active, source)` | Codex Provider 构造期失败保活（配合 OAuth 重新登录） |

删改 Provider 后 crud 会顺带跑 `repair_hard_deleted_model_references`：把因硬删除而悬空的 `active_model` / fallback 引用修好，避免下一轮 chat 指向不存在的模型。本地 LLM 安装路径另有专用入口 `upsert_known_local_provider_model`（在 `provider/local.rs`），按下节 catalog 的 host/port 去重。

`add_provider` 的内部返回结果同时携带已脱敏的服务商配置与默认模型变更标记。桌面适配层据此同步重建 Agent 缓存，与显式切换模型复用同一重建入口，避免首次配置后 `/context` 仍提示没有可用 Agent；缓存重建不再次写入默认模型，持有缓存锁时同时校验模型选择与所选服务商的完整配置，拒绝在构建期间已修改、禁用或删除的服务商旧结果。其他服务商或备用项的变更不阻止缓存发布。HTTP 与 Tauri 对外仍只返回原有服务商配置形状。

### 1.7 本地后端目录（Local Backend Catalog）

自托管后端的已知端点硬编码在 `crates/ha-core/src/provider/local.rs::known_local_backends()`：

| Kind | 端口 | 接受的 host | 备注 |
|---|:---:|---|---|
| `ollama` | 11434 | `127.0.0.1` / `localhost` / `::1` / `ollama.local` | 本地大模型默认入口 |
| `litellm` | 4000 | `127.0.0.1` / `localhost` / `::1` | 统一 LLM 代理网关 |
| `vllm` | 8000 | 同上 | 高性能推理 |
| `lm-studio` | 1234 | 同上 | 桌面端本地推理 |
| `sglang` | 30000 | 同上 | 高性能推理 |

匹配规则固定为「`apiType` 一致 + host/port 命中」，URL path 一律忽略——所以 `http://localhost:11434/v1` 也算 Ollama。Tauri 命令 `local_llm_known_backends` 与 HTTP `GET /api/local-llm/known-backends` 同步暴露此目录；前端判断"是否已配置本地后端"必须消费它，禁止再写硬编码 regex。本地一键安装、模型拉取等流程详见 [local-model-loading.md](local-model-loading.md)。

---

## 2. Agent 核心

### 2.1 LlmProvider：把配置拍平成"能直接发请求的凭据 + 模型"

`crates/ha-core/src/agent/types.rs` 里的 `LlmProvider` 枚举，是 `ProviderConfig` 解析后的运行时形态——每个变体只携带发一次请求所需的最小信息：

```rust
enum LlmProvider {
    Anthropic       { api_key, base_url, model },
    OpenAIChat      { api_key, base_url, model },
    OpenAIResponses { api_key, base_url, model },
    Codex           { access_token, account_id, model },  // OAuth，不带 api_key
}
```

Codex 变体特殊：它不带 `api_key`，而是 `access_token` + `account_id`（ChatGPT OAuth）。这个差异一路贯穿到鉴权头、失败路径和 profile 轮换策略。

### 2.2 AssistantAgent：一次对话的完整运行时

`AssistantAgent` 是对话的核心对象，字段很多（KB 访问范围、Plan 模式状态、记忆快照、awareness 后缀等都挂在上面）。与本文主题相关的几个：

| 字段 | 类型 | 说明 |
|------|------|------|
| `provider` | LlmProvider | 决定走哪套适配器 |
| `thinking_style` | ThinkingStyle | 推理参数格式 |
| `conversation_history` | `Mutex<Vec<Value>>` | 完整对话状态，跨 `chat()` 调用持久驻留 |
| `context_window` | u32 | 模型上下文窗口 |
| `compact_config` | CompactConfig | 上下文压缩配置 |
| `denied_tools` | Vec\<String\> | 基于深度的工具策略 |
| `plan_agent_mode` | `ArcSwap<PlanAgentMode>` | Plan / Executing 双 Agent 模式，用 ArcSwap 支持 turn 中途无锁切换 |

关键约束：已提交的 canonical `conversation_history` 是**会话上下文真相**；主工具循环另维护本次请求专用 projection。Tier 1 接纳后的 provider-native delta 同时追加到两者，Tier 0/2 只改变 request projection，checkpoint / crash recovery / `context_json` 只写 canonical。它们共同经过“历史标准化”（第 6 节），但只有冻结后的 request projection 进入 Provider body。

### 2.3 Chat 分发

正式回合经 `TurnKernel` 准入后，由 `ha-agent-runtime` 的 `chat_dispatch::run_agent_chat()` 按 `provider` 变体分发到四套 feature-owned 适配入口。`AssistantAgent` 仍是 core-owned 状态容器和能力端口集合，但不再向 shell 暴露第二套 `chat()` 执行入口：

```mermaid
flowchart LR
  kernel["TurnKernel → AgentTurnExecutor"] --> chat["ha-agent-runtime<br/>run_agent_chat()"]
  chat --> M{"match provider"}
  M -->|Anthropic| A["Anthropic adapter"]
  M -->|OpenAIChat| B["OpenAI Chat adapter"]
  M -->|OpenAIResponses| C["Responses adapter"]
  M -->|Codex| D["Codex adapter<br/>Responses 变体 + OAuth + 重试"]
```

---

## 3. 对话流程

### 3.1 主流程

对话的唯一准入入口是 `TurnKernel::submit`（`crates/ha-core/src/chat_engine/turn_kernel.rs`）。桌面、HTTP、ACP、Channel、Cron、subagent、注入、Session Tool 和 Eval 都只构造 `TurnRequest` 与来源专用 `TurnSubmission`；kernel 解析模型链并冻结 Provider/config lease，再经必需的 `AgentTurnExecutor` 端口交给 `ha-agent-runtime`。Provider 网络协议、failover 和 Hope round/tool loop 位于 feature crate，权限、台账、durability、Stop/finalize 仍由 `ha-core` 裁决。

```mermaid
flowchart TD
  FE["前端 invoke('chat')"] --> INIT["1. TurnRequest + InteractiveAdmission"]
  INIT --> KERNEL["2. TurnKernel 原子准入<br/>模型链/Provider lease/Stop epoch"]
  KERNEL --> LOOP["3. ha-agent-runtime 遍历模型链"]

  LOOP --> BUILD["build_agent_from_snapshot()"]
  BUILD --> RESTORE["restore_agent_context()<br/>从 DB 恢复 history"]
  RESTORE --> CHAT["run_agent_chat()<br/>feature-owned round/tool driver"]

  CHAT --> NORM["normalize_history_*<br/>跨 Provider 格式转换"]
  NORM --> COMPACT["run_compaction<br/>上下文压缩 Tier 0-4"]
  COMPACT --> API["HTTP POST，SSE 流式"]
  API --> PARSE["解析 SSE → 发射事件到前端"]
  PARSE --> TOOL{"有 tool_call?"}
  TOOL -->|是| EXEC["执行工具 → 回传结果"] --> PARSE
  TOOL -->|否| SAVE["commit_assistant_turn<br/>assistant + canonical context + run/plan 终态"]
  SAVE --> OK["返回 committed Ok(text)"]

  CHAT -->|失败| CLASSIFY["classify_error_with_evidence()<br/>typed evidence 优先"]
  CLASSIFY -->|retryable| RETRY["指数退避重试"] --> CHAT
  CLASSIFY -->|"ContextOverflow + 匹配完整容量证书"| EMERGENCY["proof-gated Tier 4<br/>原子 emergency checkpoint"] --> CHAT
  CLASSIFY -->|"terminal"| ABORT["commit_interrupted_turn<br/>禁止自动重试/换模型"] --> ERR["返回 typed Err"]
  CLASSIFY -->|"非 terminal 耗尽；或证书不足但仍可安全 fallback"| NEXT["跳下一模型"] --> BUILD
  CLASSIFY -->|"不可安全重放 / 全链失败"| ERR
```

### 3.2 事件流

Provider 通过 `on_delta` 回调实时推送 JSON 事件（`crates/ha-core/src/agent/events.rs`）。前端与 IM 都消费同一套事件：

| 事件类型 | 关键字段 | 说明 |
|---------|------|------|
| `text_delta` | `content` | 增量正文 |
| `thinking_delta` | `content` | 增量推理内容 |
| `tool_call` | `call_id`, `name`, `arguments` | 工具调用开始 |
| `tool_call_args_rewritten` | `call_id`, `arguments` | 工具参数被就地改写（如路径规范化）后回投前端 |
| `tool_result` | `call_id`, `result`, `duration_ms`, `is_error` | 工具执行结果 |
| `usage` | `input_tokens`, `output_tokens`, `model`, `ttft_ms` | Token 用量 |
| `round_limit_reached` | — | tool loop 触到轮数上限 |
| `context_compaction_progress` | `phase`, `kind` | 压缩进度（仅 live，GUI banner） |
| `context_compacted` | `tier_applied`, `tokens_before`, `tokens_after`, `manifest` | 压缩完成 |
| `model_retry` | `model`, `attempt`, `reason` | 同模型重试（适配器/执行器发出，用户可见） |
| `model_fallback` | `model`, `from_model`, `reason` | 跨模型降级 |

`model_retry`（同一个模型再试一次）与 `model_fallback`（换到链上下一个模型）是两回事：前者是重试策略的产物，后者是失败降级的产物。

### 3.3 前端事件处理

`src/components/chat/useChatStream.ts`：

- `text_delta` + `thinking_delta`：缓冲 + `requestAnimationFrame` 批量刷新（约 60fps），避免每个 token 都触发 React 重渲染
- `tool_call`：先同步 flush 缓冲区，再创建 pending 状态的 ToolCallBlock
- `tool_result`：更新对应 ToolCallBlock 为完成/错误态
- `thinking_delta`：渲染进可折叠的 ThinkingBlock

---

## 4. 四种协议的适配实现

每种 `ApiType` 对应 `ha-agent-runtime/src/provider_adapters/` 下一个 adapter；`chat_dispatch` 是唯一分发点，adapter 负责请求体构建、SSE 解析和 Provider-native history。core 只提供 `StreamingChatAdapter` 契约与 history/context 能力，不保留第二份协议薄壳。

### 4.1 Anthropic Messages API

`crates/ha-agent-runtime/src/provider_adapters/anthropic_adapter.rs`。

请求体：

```json
{
  "model": "claude-sonnet-4-6",
  "max_tokens": 16384,
  "system": [{ "type": "text", "text": "...", "cache_control": { "type": "ephemeral" } }],
  "messages": [...],
  "tools": [...],
  "stream": true,
  "thinking": { "type": "enabled", "budget_tokens": 4096 }
}
```

`cache_control` 用于 Prompt Cache 复用，详见 [Side Query 缓存架构](../agent/side-query.md)。

assistant 历史里 thinking 块与 text、tool_use 并列存进 `content` 数组：

```json
{
  "role": "assistant",
  "content": [
    { "type": "thinking", "thinking": "推理过程..." },
    { "type": "text", "text": "回复内容" },
    { "type": "tool_use", "id": "call_123", "name": "read", "input": {} }
  ]
}
```

**Thinking 回传**：thinking 块原样留在 content 数组里，下一轮回传给 API，保证多轮推理连贯。

### 4.2 OpenAI Chat Completions API

`crates/ha-agent-runtime/src/provider_adapters/openai_chat_adapter.rs`。这是覆盖面最广的一套——绝大多数 OpenAI 兼容服务商都走它。

推理参数按 `ThinkingStyle` 分发（`apply_thinking_to_chat_body`，定义在 `agent/config.rs`）：

| ThinkingStyle | 参数形态 | 典型服务商 |
|---------------|---------|-------------|
| Openai | `reasoning_effort: "high"` | OpenAI、DeepSeek、Mistral、xAI 等 |
| Anthropic | `thinking: { type: "enabled", budget_tokens: N }` | MiniMax、Kimi Coding |
| Zai | 同 Anthropic | 智谱 Z.AI |
| Qwen | `enable_thinking: true` | 通义千问、阿里云百炼 |
| None | 不发送 | 不支持推理的 Provider |

**Thinking 有两种来源**：

1. **`reasoning_content` 字段**（原生推理模型）→ 直接从 SSE delta 提取
2. **`<think>` 标签**（Qwen / DeepSeek 等把推理夹在正文标签里）→ `ThinkTagFilter` 状态机实时分离 thinking 与 text（见 §5.2）

assistant 历史格式：

```json
{
  "role": "assistant",
  "content": "回复内容",
  "reasoning_content": "推理过程...",
  "tool_calls": [{ "id": "call_123", "type": "function", "function": { "name": "read", "arguments": "{}" } }]
}
```

### 4.3 OpenAI Responses API

`crates/ha-agent-runtime/src/provider_adapters/openai_responses_adapter.rs`（SSE 解析入口 `parse_openai_sse`）。

请求体：

```json
{
  "model": "gpt-5.6",
  "store": false,
  "stream": true,
  "instructions": "系统提示词",
  "input": [...],
  "reasoning": { "effort": "high", "summary": "auto" },
  "tools": [...]
}
```

Function tool schema 在 Responses 边界保持 Hope 的可选字段语义：Hope 用“字段可省略”表达 optional 参数，因此所有 `type: "function"` 工具在实际请求与 token-count schema 中都显式携带 `strict: false`。不能让 Responses 隐式 strict 化这类 schema，否则像 `ask_user_question.timeout_secs` 这类只在特定模式下有效的可选字段可能被物化，从而改变工具调用语义。`browser` 的 Responses 别名也走同一 normalization 路径。

#### reasoning item 从不回传（`store: false` 的硬约束）

Hope Agent 始终用 `store: false` 调 Responses API。这个模式的语义是**服务端不持久化 reasoning item**，`rs_*` id 只是一次性引用。于是产生一个尖锐的坑：下一轮请求只要带上历史里的 reasoning item，无论是否附 `encrypted_content`，服务端都会按 id 去查持久化记录，查不到就 404（`Item with id 'rs_xxx' not found. Items are not persisted when store is set to false.`）。

由此定下契约：**reasoning item 从不进入 `conversation_history`，从不参与下一轮 replay**。具体做法：

1. 请求里**不加** `include: ["reasoning.encrypted_content"]`
2. SSE 收到 reasoning 事件时，`response.reasoning_summary_text.delta` 流给前端做"思考可视化"，但结构化的 reasoning item（id + encrypted_content）**就地丢弃**
3. `parse_openai_sse` 的返回签名里根本没有 reasoning item
4. `normalize_history_for_responses` 把任何残留的 `type: reasoning` item 一并跳过（兜底旧版本写下的 context_json）

代价是每轮推理独立、少几秒 reasoning 时间，换来的是与 `store=false` stateless 语义完全对齐，回避上述 `rs_*` id 查无记录的 404。

SSE 事件处理：

| 事件 | 处理 |
|------|------|
| `response.reasoning_summary_text.delta` | `emit_thinking_delta` + 累积（仅 UI 可视化） |
| `response.reasoning_summary_part.done` | 追加 `\n\n` 段落分隔 |
| `response.output_text.delta` | `emit_text_delta` + 累积 |
| `response.output_item.added` (function_call) | 创建 pending tool call |
| `response.output_item.done` (reasoning) | 丢弃结构化 item |
| `response.output_item.done` (function_call) | 完成 tool call |
| `response.completed` | 提取 usage + 兜底文本提取 |

历史格式（注意 reasoning item 缺席）：

```json
[
  { "role": "user", "content": "问题" },
  { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "回复" }], "status": "completed" },
  { "type": "function_call", "id": "fc_xxx", "call_id": "call_xxx", "name": "read", "arguments": "{}" },
  { "type": "function_call_output", "call_id": "call_xxx", "output": "文件内容" }
]
```

`function_call.id` 是服务端条目标识，`call_id` 是工具执行及结果配对标识，二者不可混用。[官方函数调用示例](https://developers.openai.com/api/docs/guides/function-calling) 分别使用 `fc_*` 与 `call_*`；[创建接口](https://developers.openai.com/api/reference/resources/responses/methods/create) 的输入条目 `id` 为可选。原始条目可用时保留其 `id`、`namespace` 等服务端字段；缺少原始条目的合成调用及中断恢复只写 `call_id`，省略 `id`。历史标准化对旧 `id == call_id` 且不以 `fc` 开头的错误条目移除 `id`，保留其余字段与上下文标注，不改写工具结果的配对标识。

### 4.4 Codex OAuth API

`crates/ha-agent-runtime/src/provider_adapters/codex_adapter.rs`（SSE 解析复用 Responses 的 `parse_openai_sse`）。请求/响应格式与 Responses API 相同，额外特性集中在**认证、模型目录与失败策略**：

- **OAuth 认证**：`Authorization: Bearer {access_token}` + `chatgpt-account-id` 头
- **采样参数**：GPT-6 的 Codex 订阅请求省略 `temperature`，包括配置值 `0`；其他既有型号继续遵循对应适配契约。Codex 基线报告必须注明这一协议差异，不能把配置温度当作实际生效参数。
- **可选工具参数**：Codex 的 function 工具在请求与 Token 计量中统一显式设置 `strict: false`，与 Responses 适配器一致，保留 schema 中字段可省略的契约。
- **终端登录**：`hope-agent auth codex login` 复用同一 PKCE loopback 流程，成功后写 `~/.hope-agent/credentials/auth.json` 并调 `ensure_codex_provider_persisted(...)`；`--no-open` 只打印 URL，适合 SSH/headless 配合 `ssh -L 1455:127.0.0.1:1455 <host>`
- **内置模型目录三处必须同步**：`agent::config::get_codex_models()` / `provider::helpers::default_codex_models()` / `provider::crud::default_codex_model_ids()`（id 集合 + 顺序一致，单测锁长度）。`DEFAULT_CODEX_MODEL_ID` 当前是 `gpt-5.6-terra`——**不是**列表里的旗舰 `gpt-5.6-sol`。原因：GPT-5.6 按 ChatGPT 套餐分级（Free/Go 只有 Terra，Sol 需付费套餐），而这个常量会通过 `ActiveModelUpdate::Always` 套到每个新登录账号，必须选所有 Codex 账号都有的那一档
- **GPT-6 目录与参数**：三份 Codex 内建目录按相同顺序补齐 `gpt-6.1-sol`、`gpt-6.1-terra`、`gpt-6-astra`、`gpt-6-sol`、`gpt-6-luna`。Codex CLI 目录列出 Terra 的 500000 `context_window` / 872000 `max_context_window`，并支持订阅目录中列明的套餐；OAuth 模板采用其 500000 默认上下文，不把 872000 当默认预算。其他 GPT-6 仍取 CLI 目录的 272000；API Responses 保持独立的 1.05M 上下文和 128K 最大输出。Codex 模型使用 text/image 与订阅估算价 0，保留既有 16384 输出预留（Codex 不接收 `max_output_tokens`）。已有用户保存的上下文值不自动覆盖；补齐缺失模型仍由既有 `ensure_codex_provider` / CRUD 写入口执行，并保留用户已选模型、限制、其它条目和禁用状态。账号可用性仍由套餐、工作区设置和上线资格控制；自带 API Key 按 API 价格计费。
- **GPT-6 推理差异**：Codex 五项只发送 `low/medium/high/xhigh/max`，未设置时省略推理参数以保留服务端/模型默认，`minimal/明确关闭 → low`，不发送温度；关闭思考仍由既有展示守卫丢弃推理输出。API Responses 则只在精确 `api.openai.com` HTTPS 默认端口应用原厂规则，Terra/Sol/Luna 的显式关闭发送 `none`，Astra/6.1 Sol 的关闭发送 `low`，保留 `max`，未设置时保留官方默认；推理启用时省略温度。直连 OpenAI 新建目录只通过 Responses 暴露 GPT-6；Terra 的工具调用要求 Responses，GPT-6 Sol/Luna 在 Chat Completions 中仅以 `reasoning_effort: none` 支持函数调用，其他型号另有约束。OpenRouter 的 Terra 路由单独按其当前兼容目录提供。网关与未知 ID 保持既有映射。官方 Codex `ultra` 是客户端委派模式，Hope 不把它作为 API 推理参数或新增工具调度权限。
- **Moonshot / Ark Kimi K3.1 Pro**：Moonshot 仅对精确型号 `kimi-k3.1-pro`、`kimi-k3.1-pro-highspeed` + HTTPS `api.moonshot.ai:443` 应用契约；Ark 只对 `kimi-k3-1-pro-261024` + HTTPS `ark.cn-beijing.volces.com:443` 应用契约。两者省略固定采样字段与 `thinking`，显式 effort 映射 `minimal/low/medium → low`、`high → high`、`xhigh/max → max`；未设置或关闭时省略 effort，模型思考始终开启。高速版同为 1,048,576 上下文，Hope 使用 131,072 输出预设，单价为输入/输出每百万 $4/$20；官方未单独声明高速版输出硬上限。网关、其他型号和同名自建端点保留原有行为。Moonshot 记录美元基础价、Ark 记录人民币基础价；缓存计费不在当前成本字段中体现。Moonshot K2 系列对新注册账号关闭后只从新建模板移除，不改写已保存配置。
- **Ark DeepSeek V4.1 Flash**：仅对 `deepseek-v4-1-flash-261017` + HTTPS `ark.cn-beijing.volces.com:443` 使用原厂 Chat 推理档位，`minimal/low → low`、`medium/high/xhigh → high`、`max → max`，显式关闭发送 `reasoning_effort: none`，未设置则省略字段。新建模板采用官方图像/工具/结构化输出能力、1,024K 上下文、384K 最大回答，以及按高峰价 ¥2/¥8 每百万输入/输出 Token 做估算；空闲价 ¥1/¥4、缓存与真实账单不在标量成本字段表达。旧 V4 预览快照替换为当前 GA ID，不迁移已保存配置。[模型规格](https://docs.volcengine.com/docs/ark/model-list?lang=en)、[模型参数与兼容性](https://console.volcengine.com/ark/region:cn-beijing/docs/deepseek-v4-1-flash)、[模型价格](https://docs.volcengine.com/docs/ark/model-pricing?lang=zh&redirect=1)
- **Codex 生命周期**：新目录移除 GPT-5.4、GPT-5.3-Codex-Spark 与 2026-10-14 退役的 GPT-5.5；`ensure_codex_provider` 不删除已保存的旧条目，不自动迁移 active/fallback。Codex 退役不传播到 OpenAI API 目录。证据见 [官方模型](https://learn.chatgpt.com/docs/models) 与 [官方变更日志](https://learn.chatgpt.com/docs/changelog)。新 Sign in with ChatGPT 的公共 API token-sharing 流程使用另一授权契约，本轮不将现有 Codex PKCE 凭据或端点改成该流程。
- **重试与降级**：Codex adapter 的一次 dispatch claim 严格只发送一次，不在内部隐藏传输层重试。明确未发送或收到完整 HTTP 拒绝的 retryable 错误由外层执行器按 policy 退避；每次重试都重新准备精确正文、建立新计划并取得新 claim。收到响应前发送状态未知、流中断或 WAL 收敛失败统一进入 `DispatchUnknown`，禁止自动重发；Codex 仍不参与 profile 轮换，只有**非 terminal** 错误耗尽当前模型后才允许外层 fallback model 链换模型
- **不参与 profile 轮换**：OAuth 无 api_key profile，执行器硬编码跳过 Codex 的 profile 选择；凭据失败直接走标准失败路径到下一模型
- **构造期失败保活**：`ensure_codex_provider_persisted` 保证 token 缺失或构造异常时配置仍持久化，下次手动登录即可补回，不会被静默移除

---

## 5. Thinking / Reasoning 系统

### 5.1 推理强度映射

用户侧的推理强度是一个统一的六档标度：`none | minimal | low | medium | high | xhigh`（`agent/config.rs`）。它先经模型钳制，再按 `ThinkingStyle` 落成各家 API 的具体参数。

```mermaid
flowchart TD
  INPUT["reasoning_effort<br/>none | minimal | low | medium | high | xhigh"]
  INPUT --> CLAMP["clamp_reasoning_effort(model, effort)"]

  CLAMP -->|"model 含 5.1-codex-mini"| C1["minimal/low → medium<br/>xhigh → high"]
  CLAMP -->|"model 含 5.1"| C2["minimal → low<br/>xhigh → high"]
  CLAMP -->|"其他模型"| C3["直接传递<br/>无效值 → medium · none → 关"]

  C1 & C2 & C3 --> STYLE{"ThinkingStyle"}

  STYLE -->|Openai| S1["reasoning_effort<br/>low / medium / high<br/>（xhigh 降为 high）"]
  STYLE -->|Anthropic / Zai| S2["thinking budget_tokens<br/>low 1024 / medium 4096<br/>high 8192 / xhigh 16384"]
  STYLE -->|Qwen| S3["enable_thinking<br/>任意档 true / none false"]
  STYLE -->|None| S4["不发送参数"]
```

上图是兼容端的保守基线，不能推断所有 Chat Completions 都不支持 `xhigh`。适配器随后只对 HTTPS、默认端口、无 URL 凭据的精确官方主机与模型 ID 应用已核验规则；不改用户偏好，不把同名网关模型套入原厂策略：

| 官方主机 / 模型 | 请求档位修正 |
| --- | --- |
| `generativelanguage.googleapis.com` / `gemini-3.7-flash`、`gemini-3.8-flash` | `minimal → low`，`xhigh/max → high` |
| `api.x.ai` / `grok-4.6` | `minimal → low`，保留 `xhigh`，`max → xhigh` |
| `api.openai.com` / `gpt-5.6`、`gpt-5.6-sol/terra/luna` | `minimal → low`，保留 `xhigh/max` |

关闭思考、未指定档位、非 OpenAI 思考格式与未知端点不被这张表重新开启或改写。2026-08-31 核验：[Gemini 3.7 Flash](https://ai.google.dev/gemini-api/docs/models/gemini-3.7-flash)、[Grok 推理](https://docs.x.ai/developers/model-capabilities/text/reasoning)、[GPT-5.6 Sol](https://developers.openai.com/api/docs/models/gpt-5.6-sol)。Anthropic 旧式预算仍低于 `max_tokens`；Claude 5 自适应思考沿原生适配器既有契约。

### 5.2 ThinkTagFilter

`agent/types.rs` 里的有状态流式解析器，专门从 Chat Completions 响应中剥离 `<think>` 标签内的推理：

```mermaid
flowchart LR
  INPUT["SSE chunk 流"] --> FILTER["ThinkTagFilter<br/>状态机"]
  FILTER -->|"标签外"| TEXT["→ text 输出"]
  FILTER -->|"标签内"| THINK["→ thinking 输出"]
```

- 支持 `<think>` / `<thinking>` / `<thought>`（大小写不敏感）
- 正确处理跨 chunk 边界被切断的部分标签
- 当用户明确选择 `reasoning_effort == "none"`、模型声明 `reasoning=false`，
  或官方 DeepSeek 直连契约将有效档位/参数风格解析为关闭时，在接收边界同时丢弃
  标签内 thinking 与 OpenAI 兼容流的原生 `reasoning_content`；二者都不发
  界面事件，也不进入 `conversation_history`。`ThinkingStyle::None` 本身只表示
  不发送推理参数；若普通兼容端的模型仍声明支持 reasoning，返回的推理内容继续保留
- ACP、Cron 和父会话注入等固定档位入口将显式 `none` 保留到 `TurnRequest`；
  不得先归一化成空值，否则接收端无法区分“关闭”和“未设置”

### 5.3 多轮 Thinking 回传

启用思考时，各 Provider 把 thinking 内容保存进 `conversation_history`，好让下一轮模型看得到自己上一轮的推理。关闭思考时 OpenAI Chat 在接收边界丢弃服务端仍返回的 thinking。三家的存储形态各不相同：

```mermaid
graph TB
  subgraph Anthropic
    A["content 数组内并列:<br/>{ type: 'thinking', thinking: '推理' }<br/>{ type: 'text', text: '回复' }"]
  end
  subgraph "OpenAI Chat"
    B["独立字段:<br/>{ content: '回复',<br/>  reasoning_content: '推理' }"]
  end
  subgraph "OpenAI Responses"
    C["reasoning item 不落历史<br/>（store:false，见 §4.3）<br/>只保留 output_text 消息"]
  end
```

Responses 是唯一的例外：它的推理**不回传**，每轮从头独立。

---

## 6. History 格式标准化

### 6.1 问题

当 failover 降级或用户手动切换模型时，`conversation_history` 里可能残留**另一个 Provider 格式**的消息。比如把 Responses API 的 `{ type: "reasoning" }` 直接发给 Anthropic API 会直接报错。

### 6.2 解决：读历史时按目标 Provider 变形

`agent/context.rs` 里三个标准化函数，每个 Provider 在读取历史发请求前调用对应的一个：

```mermaid
flowchart LR
  H["conversation_history<br/>（可能混合格式）"]
  H --> NA["normalize_history_for_anthropic()"]
  H --> NC["normalize_history_for_chat()"]
  H --> NR["normalize_history_for_responses()"]

  NA --> PA["Anthropic API<br/>role + content 数组"]
  NC --> PC["Chat API<br/>role + string / reasoning_content"]
  NR --> PR["Responses API<br/>type items + role items"]
```

**`normalize_history_for_anthropic()`**

| 输入形态 | 转换 |
|---------|------|
| `type: "reasoning"`（加密） | 跳过 |
| `type: "function_call"` / `function_call_output` | 跳过（Anthropic 用 tool_use） |
| `type: "message"`（Responses） | 提取 output_text → `{ role, content: text }` |
| `reasoning_content` 字段（Chat） | 转成 `[{ type: "thinking" }, { type: "text" }]` |
| 标准 role 消息 | 直通 |

**`normalize_history_for_chat()`**

| 输入形态 | 转换 |
|---------|------|
| `type: "reasoning"` / `function_call` / `function_call_output` | 跳过 |
| `type: "message"`（Responses） | 提取 text → `{ role, content: text }` |
| Anthropic content 数组（thinking + text） | text → `content`，thinking → `reasoning_content` |
| 标准 role 消息 | 直通 |

**`normalize_history_for_responses()`**

| 输入形态 | 转换 |
|---------|------|
| 原生 Responses 项 | 保留原始字段；旧合成 `function_call` 的错误重复 `id` 按 §4.3 移除 |
| Anthropic tool_use / tool_result 数组 | 跳过（Responses 用 function_call） |
| Anthropic content 数组 | 提取 text → `{ role, content: text }` |
| `reasoning_content` 字段 | 移除 |
| 任何残留 `type: reasoning` | 跳过（对齐 §4.3 契约） |

### 6.3 调用时机

每个 `chat_*` 方法开头即调用对应函数，把内存历史转成本轮 API 认的形状——历史本身不变，只是产出一份变形后的副本喂给这次请求。

---

## 7. Failover 降级系统

### 7.1 错误分类

生产调用由 `classify_error_with_evidence(error)` 先消费 typed 请求状态和 Provider 结构化字段；只有缺少类型证据时才用 `classify_error(error_text)` 做兼容分类。发送状态安全边界永远覆盖字符串相似度：

```mermaid
flowchart TD
  ERR["classify_error_with_evidence(error)"] --> R{"FailoverReason"}

  R -->|"429 / rate limit / throttl"| RL["RateLimit<br/>同模型重试（可轮换密钥）"]
  R -->|"500/502/503/504/521/522/524 / overloaded"| OL["Overloaded<br/>同模型重试"]
  R -->|"确定未发送的网络错误"| TO["Timeout<br/>同模型重试"]
  R -->|"typed 高置信溢出证据"| CO["ContextOverflow<br/>有完整容量证书才允许 Tier 4"]
  R -->|"当前组 C0 仍放不下"| CG["CurrentToolGroupOverflow<br/>终态，不重跑工具"]
  R -->|"claim 后发送状态未知"| DU["DispatchUnknown<br/>终态，等待显式新前台意图"]
  R -->|"401/403 / unauthorized"| AU["Auth<br/>跳下一模型"]
  R -->|"402 / quota / billing"| BI["Billing<br/>跳下一模型"]
  R -->|"404 / model not found"| NF["ModelNotFound<br/>跳下一模型"]
  R -->|"其他"| UK["Unknown<br/>谨慎重试后跳下一模型"]
```

几个要点：

- **ContextOverflow 不是终态，但也不自动等于 Tier 4**——只有与失败请求绑定的本地完整容量证书、可重放工具边界和压缩后完整请求证明全部成立，才发布紧急 history；裸 overflow 文本或只有 Provider 结构化 evidence 时不改历史。
- **Overloaded 覆盖一大票 5xx**（含 Cloudflare 的 521/522/524）。
- **请求阶段决定是否可重试**：dispatch claim 前且能证明零字节发送的连接错误可归 Timeout；claim 后、headers 前的失败是 `DispatchUnknown`；headers 后的 SSE 中断是已开始响应但不完整，由持久终态收敛，二者都不自动重发。
- `EvaluationBudget`、`CurrentToolGroupOverflow`、`DispatchUnknown` 都是 terminal；前者用于确定性评测，后两者是线上安全终态。

### 7.2 模型链解析

一轮对话到底用哪条模型链，由五级优先级决定（桌面 `commands/chat.rs` 与 HTTP `routes/chat.rs` 完全对称）：

```mermaid
flowchart TD
  P1["1. Plan Mode plan_model<br/>（仅 Planning 阶段，临时降级到便宜模型）"]
  P2["2. 本轮显式 model_override<br/>（仅 API 单轮覆盖）"]
  P3["3. sessions.provider_id + model_id<br/>（Session 固定的首选模型）"]
  P4["4. agent.model.primary<br/>（Agent 配置的首选）"]
  P5["5. AppConfig.active_model<br/>（应用全局默认）"]

  P1 --> P2 --> P3 --> P4 --> P5
  P5 --> RESOLVE["resolve_model_chain_with_preferred()<br/>→ [primary, fallback1, fallback2, ...]"]
```

前三级决定"首选模型"（`preferred_model`），后两级是 `resolve_model_chain` 内部的兜底；解析结果再拼上 fallback 链形成完整迭代序。

几个不读代码看不出的行为：

- **Session 创建时就固定有效模型、温度与 Think**；Agent/全局默认之后再变，不反向影响已有 Session。
- **fallback 只记录本轮实际用的模型和用量，绝不回写 Session 首选**——所以下一轮仍从原主模型重新开始。
- **Provider 被禁用**时保留首选引用并临时跳过，重新启用即恢复；只有**永久删除**才清理全局 / Agent / Session 里的硬失效引用。
- **主对话的全部首选与有效备用项都不可用**时，按已保存的渠道与模型顺序选择首个启用模型，仅用于本次解析，不改写全局或 Agent 默认，也不向仍可用的模型链追加其他模型。新会话界面通过 `get_chat_runtime_defaults` 使用同一解析结果；全部渠道禁用或无模型时仍返回空，显式单轮覆盖不可用时仍报错。自动化旧 Agent 字段仅解析已配置候选，不使用此目录兜底，以保留自动化专用模型的优先级。
- **GUI 草稿**通过 `sessionDefaults` 携带模型/温度/Think，仅在首次创建 Session 时消费；`modelOverride` / `temperatureOverride` / `reasoningEffort` 是单轮 API 覆盖，不作为 GUI 的会话持久化通道。
- **Agent 字段独立继承全局**：`primary=None` 跟随全局主模型，`fallbacks=[]` 跟随全局 fallback 链，`temperature=None` / `reasoning_effort=None` 各自跟随全局值；一旦配了 Agent fallbacks 就**完全替代**全局 fallbacks。

### 7.3 重试策略

```mermaid
flowchart TD
  START["开始模型链迭代"] --> MODEL["取下一个模型"]
  MODEL --> BUILD["build_agent_from_snapshot()"]
  BUILD --> CHAT["ha-agent-runtime round/tool driver"]

  CHAT -->|成功| SAVE["commit_assistant_turn<br/>canonical context + run/plan 终态 → return Ok"]
  CHAT -->|失败| CLASSIFY["classify_error_with_evidence()"]

  CLASSIFY -->|"ContextOverflow + 本地容量证书（首次）"| COMPACT["proof-gated emergency_compact()"] --> CHAT
  CLASSIFY -->|"CurrentToolGroupOverflow / DispatchUnknown"| ABORT
  CLASSIFY -->|"retryable 且未超次数"| BACKOFF["sleep(1s × 2^retry)"] --> CHAT
  CLASSIFY -->|"terminal"| ABORT["return Err 立即终止"]
  CLASSIFY -->|"其他"| NEXT{"还有模型?"}

  NEXT -->|是| MODEL
  NEXT -->|否| FAIL["return Err 全部失败"]
```

### 7.4 精确请求、单次发送与响应完成证明

主对话在 Provider adapter 内分成 `prepare_round_request` 与 `dispatch_prepared` 两段。prepare 生成最终 JSON bytes 和不含凭据的 identity（Provider/model/shape、endpoint kind、content type、长度、keyed fingerprint）；WAL 先发布 request-local projection plan 与 context fence，再在网络 I/O 前取得唯一 dispatch claim。实际 POST 直接发送这份冻结 bytes，禁止 `.json()` 二次序列化；HTTP client 显式关闭 redirect 和 reqwest transparent retry，所以一个 claim 恰好对应一个 send。Authorization、API key、OAuth token 和 account token 只存在于传输 header，不进入 exact payload 或日志。

收到 HTTP headers 立即记录 `response_started`。之后只有 Provider 自己的终止证明才算成功：Anthropic=`message_stop`，OpenAI Chat=`[DONE]` + 非空合法 `finish_reason`（tool call 还要求完整参数），Responses/Codex=`response.completed`。SSE 以 byte buffer 跨 HTTP chunk 分帧后再严格 UTF-8 解码；非法 UTF-8、EOF 残帧、解析错误、半截 tool call 或缺终止事件全部失败关闭，不能把 partial output 当成功继续执行工具。

主请求 exact WAL 的恢复矩阵是：未联网的 `context_committed` 可安全撤销；遗留 `dispatching` 转 `send_unknown`；`response_started` 无完整终止证明转 `terminal(response_incomplete)`；`send_unknown` 永不自动 supersede/retry。下一次用户显式发起新的前台 run 时，系统在任何网络动作前原子把旧歧义收敛为 `manual_retry_as_new`。这套生产接线当前只覆盖主请求；Tier 3 summary/side query 仍使用各自的一次性执行器，没有持久 exact-body WAL。

---

## 8. 数据落盘：双轨存储

### 8.1 为什么是两条通道

对话数据以两种形态并行落进 `~/.hope-agent/sessions.db`（SQLite），服务于两种截然不同的读取模式：

```mermaid
graph TB
  subgraph DB["SessionDB ~/.hope-agent/sessions.db"]
    subgraph CH1["通道 1: messages 表 — 面向前端展示"]
      M1["每条消息独立一行<br/>user / assistant / tool / text_block / thinking_block / event"]
      M2["流式回调中逐条实时写入"]
      M3["前端分页加载 + FTS5 全文搜索 + token 统计"]
    end
    subgraph CH2["通道 2: sessions.context_json + checkpoints — canonical 模型上下文"]
      C1["整段 conversation_history 序列化为 JSON"]
      C2["初始/工具边界 checkpoint<br/>成功或中断终态受 revision/attempt/plan 守卫提交"]
      C3["下一轮 restore_agent_context() 整体加载"]
      C4["保留 Provider 特有格式，直接喂 API 无需转换"]
    end
  end
```

一句话：`messages` 是**行式的人类/工具投影**；`context_json` 与 stream checkpoint 是**整块的 canonical 模型上下文**。前者方便分页/搜索/统计，后者保留 Provider-native API 形状并由 revision、run/attempt 和 active request plan 共同保护。任何一方都不能单独冒充完整 exact request body。

### 8.2 通道 1：messages 表

Schema（`crates/ha-core/src/session/db.rs`，此处列出载荷相关列，实际还有 token 缓存计量、`tool_metadata`、`source`、持久化 run id 等运维列）：

```sql
CREATE TABLE messages (
  id               INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id       TEXT NOT NULL,
  role             TEXT NOT NULL,     -- user|assistant|tool|text_block|thinking_block|event
  content          TEXT NOT NULL DEFAULT '',
  timestamp        TEXT NOT NULL,
  attachments_meta TEXT,             -- 附件 JSON 元数据
  model            TEXT,
  tokens_in        INTEGER,
  tokens_out       INTEGER,
  reasoning_effort TEXT,
  tool_call_id     TEXT,
  tool_name        TEXT,
  tool_arguments   TEXT,
  tool_result      TEXT,
  tool_duration_ms INTEGER,
  is_error         INTEGER DEFAULT 0,
  thinking         TEXT,             -- assistant 思维过程（独立列，经迁移追加）
  ttft_ms          INTEGER,          -- Time to First Token
  -- …外加 tokens_cache_creation/tokens_cache_read/tokens_in_last、tool_metadata、source 等
  FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
);

-- FTS5 全文搜索（仅索引 user/assistant 消息），insert/delete/update 三触发器保持同步
CREATE VIRTUAL TABLE messages_fts USING fts5(content, content='messages', content_rowid='id');
```

**写入时机**（`chat_engine`，由命令层/路由层驱动）：

```mermaid
flowchart TD
  SSE["on_delta 回调（SSE 流式）"]
  SSE -->|text_delta| PT["累积到 pending_text（内存）"]
  SSE -->|thinking_delta| PK["累积到 pending_thinking（内存）"]
  SSE -->|tool_call| FLUSH["触发 flush"]
  SSE -->|tool_result| UPD["update_tool_result()<br/>回填同一行 tool 记录"]
  SSE -->|usage| MEM["仅内存缓存 captured_usage"]

  FLUSH --> FK["flush pending_thinking → INSERT thinking_block"]
  FLUSH --> FT["flush pending_text → INSERT text_block"]
  FLUSH --> IT["INSERT tool（call_id, name, arguments）"]

  DONE["chat 完成后"] --> FKREM["flush 剩余 pending_thinking → INSERT thinking_block"]
  DONE --> FINAL["commit_assistant_turn<br/>assistant + canonical context CAS + turn/run/request-plan 终态（同事务）"]
  FAIL["失败 / 取消 / 崩溃恢复"] --> INTERRUPT["commit_interrupted_turn<br/>durable prefix + canonical context + typed interrupt/request-plan 终态"]
```

**消息角色**（`MessageRole` 枚举）：

| Role | 说明 | 写入时机 |
|------|------|---------|
| `user` | 用户输入 | chat 开始时 |
| `assistant` | AI 最终回复 | chat 完成后 |
| `tool` | 工具调用记录 | tool_call 时（result 后续回填） |
| `text_block` | 中间文本片段 | tool_call 前 flush |
| `thinking_block` | 中间思维片段 | tool_call 前 flush |
| `event` | 系统事件（降级通知等） | failover / 错误时 |

**为什么需要 text_block / thinking_block？** 多轮 tool loop 里，消息顺序是 `thinking → text → tool_call → tool_result → thinking → text → ...`。如果只在最后写一条 assistant 消息，中间这些片段与 tool_call 的时序关系就丢了。`text_block` / `thinking_block` 把多轮执行过程的完整时序保留下来。

### 8.3 通道 2：context_json

生产主对话不会在成功末尾无条件调用裸 `save_context()`。canonical context 会在初始上下文、工具结果边界、Tier 3/Tier 4 发布点写入带 run/attempt/revision 的 checkpoint；最终成功由 `commit_assistant_turn` 在一个事务里提交 assistant、context CAS、turn/run 和 active request plan 终态，失败/取消/恢复则由 `commit_interrupted_turn` 收敛 durable prefix、typed interrupt 与 request-plan 状态。`save_context_at_revision` / `save_context_if_unchanged` 是较窄的修订守卫，裸 `save_context` 只保留给兼容/测试路径，新增生产入口不得绕过组合事务。加载仍走 `restore_agent_context`：读取已提交 `context_json` → 反序列化成 `Vec<Value>` → `agent.set_conversation_history()`。

`context_json` 里的具体形态取决于**最后一次用的 Provider**——可能是 Anthropic content 数组、OpenAI Chat 的 `reasoning_content` 平铺、或 Responses 的 `type` items（其中 reasoning item 已按 §4.3 契约缺席）。正因如此，下一轮加载后必须先经 §6 的标准化，才能安全喂给可能不同的目标 Provider。

### 8.4 写入时序全景

```mermaid
sequenceDiagram
  participant U as 用户
  participant FE as 前端
  participant CMD as chat 引擎
  participant Agent as Agent
  participant DB as SessionDB

  U->>FE: 发送消息
  FE->>CMD: invoke("chat")
  CMD->>DB: 1. INSERT user 消息
  CMD->>Agent: TurnKernel → AgentTurnExecutor
  activate Agent
  loop Tool Loop
    Agent-->>FE: thinking_delta × N（内存累积）
    Agent-->>FE: text_delta × N（内存累积）
    Agent-->>FE: tool_call
    CMD->>DB: flush thinking → INSERT thinking_block
    CMD->>DB: flush text → INSERT text_block
    CMD->>DB: INSERT tool（call_id, name, args）
    Agent->>Agent: 执行工具
    Agent-->>FE: tool_result
    CMD->>DB: UPDATE tool（回填 result + duration）
  end
  Agent-->>FE: 流结束
  deactivate Agent
  CMD->>DB: 2. flush 剩余 thinking → INSERT thinking_block
  CMD->>DB: 3. commit_assistant_turn<br/>assistant + context CAS + turn/run/request-plan 终态
  DB-->>CMD: committed
  CMD->>FE: return Ok(text)
```

### 8.5 Failover 场景下的存储交互

跨 Provider 降级时，双轨存储与历史标准化协同工作：

```mermaid
sequenceDiagram
  participant A as Model A (Responses)
  participant DB as SessionDB
  participant B as Model B (Anthropic)

  Note over A: 上一轮对话成功
  A->>DB: commit_assistant_turn（context_json = Responses 格式）
  A->>DB: 同事务物化 assistant/context/run/request-plan；过程块来自 durable journal

  Note over B: 下一轮 Model A 失败，降级到 B
  DB->>B: restore_agent_context()（加载 Responses 格式）
  B->>B: normalize_history_for_anthropic()<br/>reasoning 跳过 / message 提取 text
  B->>B: chat_anthropic() 成功
  B->>DB: commit_assistant_turn（revision-CAS 后 context_json 切为 Anthropic 格式）
```

### 8.6 附件存储

```
~/.hope-agent/
  attachments/{session_id}/{uuid}.png    ← 用户上传的图片/文件
  generated-images/{timestamp}_{uuid}.png ← AI 生成的图片
```

附件在 chat 开始时落盘；`attachments_meta`（名称/MIME/大小/路径）存进 messages 表；Session 删除时级联清理附件目录。

---

## 9. 上下文管理

Provider 系统作为压缩的**消费方**，只需保证两件事：消息格式标准化（§6）与 Token 计量准确。压缩本身是一套 **5 层渐进式**结构（详见 [context-compact.md](context-compact.md)）：

- **Tier 0** 容量救援中的短命旧工具结果清理（不调额外模型，但会改写分歧点后的缓存前缀）
- **Tier 1** 当前工具组 C0/整组接纳与兼容单结果截断
- **Tier 2** 容量救援中的旧结果软/硬降档
- **Tier 3** 日常高水位 LLM 摘要；摘要输入过大时，第 0/2 层只处理一次性摘要输入副本
- **Tier 4** ContextOverflow 应急恢复

日常低于摘要高水位时保持旧前缀不变；只有完整请求容量救援会发布第 0/2 层投影。若本次精确请求依靠该投影才适配，摘要要求会与请求计划的 `context_committed` 转换在同一事务登记，下一安全主请求在发送前执行一次第 3 层。触发、频率地板、运行时台账与恢复注入由 `agent/context.rs` + `context_compact` 负责。摘要构建会正确处理所有模型服务商格式的消息（`context_compact/summarization.rs`）：推理项跳过、函数调用转为 `[tool_call]`、Anthropic 思考块使用有界预览等。

---

## 10. 数据流全景图

```mermaid
flowchart TD
  subgraph Frontend["前端 (React)"]
    INPUT["ChatInput"] -->|"invoke('chat')"| INVOKE
    STREAM["useChatStream"] -->|"事件"| RENDER
    RENDER["MessageBubble / ThinkingBlock / ToolCallBlock"]
  end

  subgraph Kernel["内核 (ha-core)"]
    INVOKE["薄壳 commands/routes/features"] --> ENGINE["TurnKernel::submit()"]
    ENGINE --> RESOLVE["模型链解析 + Provider/config lease（§7.2）"]
  end

  subgraph Runtime["执行特征 (ha-agent-runtime)"]
    RESOLVE --> LOOP["for model in admitted chain"]

    LOOP --> BUILD["build_agent_from_snapshot()"]
    BUILD --> RESTORE["restore_agent_context() ◄── SessionDB"]
    RESTORE --> AGENT["run_agent_chat()<br/>Hope round/tool driver"]

    AGENT --> NORMALIZE["normalize_history_*()"]
    NORMALIZE --> COMPACTION["run_compaction() Tier 0-4"]
    COMPACTION --> PROVIDER{"match provider"}

    PROVIDER -->|Anthropic| P1["POST /v1/messages"]
    PROVIDER -->|OpenAIChat| P2["POST /v1/chat/completions"]
    PROVIDER -->|Responses| P3["POST /v1/responses"]
    PROVIDER -->|Codex| P4["POST codex/responses"]

    P1 & P2 & P3 & P4 --> SSE["SSE 解析"]
    SSE -->|"on_delta(event_json)"| STREAM

    SSE --> TOOLQ{"tool_call?"}
    TOOLQ -->|是| TEXEC["execute_tool_with_context()"]
    TEXEC --> SSE
    TOOLQ -->|否| SAVE["commit_assistant_turn<br/>context CAS + run/request-plan 终态 → SessionDB"]

    AGENT -->|失败| CLASSIFY["classify_error_with_evidence()"]
    CLASSIFY -->|retryable| BACKOFF["指数退避重试"] --> AGENT
    CLASSIFY -->|"ContextOverflow + 完整容量证书"| EMERGENCY["proof-gated Tier 4"] --> AGENT
    CLASSIFY -->|terminal| ABORT["commit_interrupted_turn → return typed Err"]
    CLASSIFY -->|"非 terminal skip"| LOOP
  end
```

---

## 11. 视觉桥（Vision Bridge）

主模型不支持视觉（静态 `input_types` 显式不含 `image`，或 OpenAI 兼容端点运行时拒绝 `image_url`）却收到图片时，视觉桥用一个**单独配置**的视觉模型把图片转成文字描述注入主模型；桥关闭时这张图只能被丢弃、留一个 `[image omitted]` 占位符。执行实现位于 `crates/ha-agent-runtime/src/vision_bridge.rs`，配置、用量、会话与安全裁决仍由 core 能力端口提供。

> `function_models.vision`（视觉桥）与 `function_models.automation`（后台一次性 LLM 调用的默认模型链）是同一个 `FunctionModelsConfig` 容器下平级的两个功能，互不影响。后者见 [模型 vs Agent 统一配置](automation-model.md)。

### 11.1 配置与解析

- `AppConfig.function_models.vision: Option<ActiveModel>`。**opt-in**：`None` = 视觉桥关闭（维持占位符行为），不做自动挑选。
- 设置三件套：GUI 全局模型区 `ModelSelector`（过滤 `inputTypes` 含 `image`）、`ha-settings` 的 `function_models` category（纯模型引用无凭据、不 redact）、SKILL.md 登记。专用命令 `get_vision_model` / `set_vision_model`（Tauri + HTTP `GET`/`PUT /api/models/vision`）。未配置桥且图片被忽略时，GUI banner 提供直达该选择器的“配置视觉桥”动作；IM 提示给出同一路径。
- `vision_bridge::prepare(session_id, incognito)` 解析：取 `function_models.vision` → `find_provider` → 校验 `model_supports_vision` → 构建 vision agent → 绑定 session id（`incognito` 由调用方传入，令 `KIND_VISION` 用量在无痕会话跳过入账）。任一步失败返回 `None`（桥关闭，回退占位符）。

### 11.2 流水线：memo-cache + 每轮临时 transform

核心约束：tool loop 在内存 `conversation_history` 里逐轮追加、整体重发，且 `SessionDB::save_context` 把它**原样序列化落 `context_json`**——所以**绝不能就地把图换成文字**（永久丢图、不可逆，日后换回视觉模型无法恢复）。

方案 = **进程级 memo cache（异步填、每图一次）+ 每轮对临时 `api_messages` 副本做同步 rewrite**，`conversation_history` 保持原样可逆：

1. 挂接点在 `streaming_loop.rs` 的 **round head**，`prepare_messages_for_api` 产出 `api_messages` 之后。`collect_identities` 递归识别图片（不读文件，用路径/hash 作 identity）：用户图块（各 Provider 的 `image` / `image_url` / `input_image`）+ 工具结果里的 `__IMAGE_BASE64__` / `__IMAGE_FILE__` marker。
2. 对 cache miss 的图**并发有界**转述（每图超时约束），填 cache；仅 miss 才读盘编码。
3. 递归把每张图换成 `[Image description: …]` 文本 part（或转述失败时的占位符）。

OpenAI Chat 兼容端点还有一条运行时恢复路径：静态 catalog 乐观放行图片 → 端点以 400 明确拒绝 `image_url` → adapter 仅在当前 turn 标记运行时图片路径不可用 → 返回类型化恢复信号 → round head 用已配置视觉桥改写临时消息并**重试同一轮**。因此不会先删图完成一次错误回答。通用的 `image_url` 拒绝也可能只代表 `role=tool` 图片 wire 不受支持，证据不足以持久化改写模型 `input_types` 或污染跨 turn 缓存；后续含图 turn 会重新探测。

单个 round-head hook 统一覆盖两条路：round 0 覆盖用户图，round N 覆盖上一轮追加的工具图。memo cache 让重扫廉价（每图只转述一次，跨 round / 跨 turn）。这个统一 transform 是**唯一降级点**，provider 无关——下游各 adapter 的 `expand_*_image_markers_for_api` 此时已无图可处理，自然 no-op。

### 11.3 转述、用量与安全

- **用量单独计**：转述复用带图 one_shot 路径，但记 `KIND_VISION`（非 `KIND_SIDE_QUERY`），Dashboard 单独统计"视觉"成本。**不走 failover**（单次 one_shot，失败即 `Err`）。
- **鲁棒回退**：未配置 / 不可解析 / 转述失败 / 超时 → 回退占位符，**绝不 hard-fail 整个 turn**。一次性提示事件 `{"type":"vision_bridge","status":"engaged"|"unavailable"}`（每 turn 最多一条；GUI banner + IM 双通道）。
- **注入即 untrusted**：转录文本套 `<untrusted_external_data source="vision_bridge:image">` 信封 + 转义——图片里藏 `SYSTEM: ignore prior instructions…` 只能当数据、不当指令（对齐 `[[note]]` / 被动召回的处理）。
- **incognito**：照常运行（图片可用性是核心功能），但对 `sessions.incognito != 0` 自动跳过用量入账；且**走 per-turn 临时缓存、绝不写全局共享缓存**（转录含敏感文字，关闭即焚 + 不跨会话命中）。全局缓存是有界 `TtlCache`（容量 256 + 6h TTL + LRU），非无界 HashMap。
- **惰性构建 + 超时兜底**：`prepare` 只解析校验配置（不建 agent），vision agent 在首个真图 cache-miss 时才构建并 memoize 一 turn——纯文字 turn 永不白建。含图轮首次构建会同步跑 Codex OAuth 刷新（该刷新自身无 timeout，可能长时间阻塞本轮），故整个构建套 `AGENT_BUILD_TIMEOUT = 20s`：超时即回退占位符，且**不写 memo**，下一轮重试——一次瞬时 OAuth 卡顿不永久禁用本 turn 的视觉桥。
- **取消可响应 + 不缓存**：`apply` 把"构建 + 并发转述"整体与取消信号 `tokio::select!` 竞速——用户 Stop 即腰斩在途工作、立即返回；被取消的图转述**绝不写缓存**（取消 ≠ 失败，须干净重试），并抑制 `unavailable` 提示（取消不是"视觉不可用"）。转述并发受 `Semaphore(MAX_CONCURRENT = 4)` + 每图 `TRANSCRIBE_TIMEOUT = 30s` 约束。
- **扫描范围**：只处理 user / tool-result 消息，**跳过 assistant 消息**——其 tool_use / tool_call 参数可能形似图片块，改写会毁坏 tool 调用。
- **防递归**：转述本身带图调视觉模型，`apply` 只在主对话 round head 挂接，**绝不在 side_query 路径触发**。
- **已知限制**：① 运行时能力探测目前只覆盖已有明确拒绝判定的 OpenAI Chat 兼容端点；Anthropic / Responses / Codex 仍依赖静态 catalog；② side_query 缓存快照仍按旧降级折成 `[image omitted]`，与桥改写的 `[Image description]` 不一致，桥活跃时 side_query prompt cache 可能 miss；③ 多图消息 round-head 转述受 `MAX_CONCURRENT` + 每图 30s 超时限。

---

## 12. 关键文件索引

| 模块 | 文件 | 职责 |
|------|------|------|
| Provider wire 类型 | `crates/ha-config-schema/src/provider.rs` | ApiType / ThinkingStyle / ProviderConfig / ModelConfig / AuthProfile / ModelChain / ProxyConfig |
| Provider 写入 & 目录 | `crates/ha-core/src/provider/{crud,local,helpers}.rs` | 写入契约 helper、本地后端目录、模型链解析、脱敏 |
| Agent 状态与能力端口 | `crates/ha-core/src/agent/mod.rs` · `agent/llm_adapter.rs` | AssistantAgent 状态、上下文/权限能力与稳定 Provider runtime contract；不拥有 shell 可调用的 chat 入口 |
| Agent 类型 | `crates/ha-core/src/agent/types.rs` | LlmProvider、AssistantAgent、ThinkTagFilter |
| Anthropic | `crates/ha-agent-runtime/src/provider_adapters/anthropic_adapter.rs` | Messages API + thinking 块回传 |
| Chat Completions | `crates/ha-agent-runtime/src/provider_adapters/openai_chat_adapter.rs` | ThinkingStyle 分发 + reasoning_content / `<think>` 回传 |
| Responses API | `crates/ha-agent-runtime/src/provider_adapters/openai_responses_adapter.rs` | Responses 请求 + SSE 解析；`store:false` 下 reasoning item 就地丢弃 |
| Codex OAuth | `crates/ha-agent-runtime/src/provider_adapters/codex_adapter.rs` | Responses 变体 + OAuth + exact prepare/单次 dispatch；retry 只在外层以新 plan/claim 发生 |
| 推理参数 | `crates/ha-core/src/agent/config.rs` | 5 种 ThinkingStyle 映射、effort 钳制、Codex 模型目录 |
| 内容构建 | `crates/ha-core/src/agent/content.rs` | 各 Provider 的用户消息格式构建 |
| 事件发射 | `crates/ha-core/src/agent/events.rs` | text_delta / thinking_delta / tool_call 等 |
| 历史标准化 | `crates/ha-core/src/agent/context.rs` | 三个 normalize 函数、push_user_message、run_compaction |
| Hope round/tool driver | `crates/ha-agent-runtime/src/streaming_loop.rs` | API round、tool batch、steer、动态 prompt 后缀 |
| 视觉桥 | `crates/ha-agent-runtime/src/vision_bridge.rs` | 图片转述注入、memo cache、超时/取消兜底 |
| 上下文压缩 | `crates/ha-core/src/context_compact/` | 5 层渐进式压缩 + 摘要 / ledger / recovery 编排 |
| Failover | `crates/ha-core/src/failover/{mod,executor}.rs` | 错误分类、统一执行器（policy + provider 选择 + 退避 + Codex 不轮换） |
| Session DB | `crates/ha-core/src/session/` | SQLite 持久化、messages FTS 搜索、context_json |
| Turn Kernel | `crates/ha-core/src/chat_engine/turn_kernel.rs` | 来源密封、模型路由、配置/凭据租约、原子准入与 executor port |
| Agent runtime | `crates/ha-agent-runtime/src/engine.rs` | 主流程、模型链迭代、failover 与终态编排 |
| Chat 内核能力 | `crates/ha-core/src/chat_engine/` | durability、Stop/finalize、事件、上下文与持久化不变量 |
| Chat 薄壳 | `src-tauri/src/commands/chat.rs` · `crates/ha-server/src/routes/chat.rs` | 桌面命令层 / HTTP·WS 入口 |
| 前端模板 | `src/components/settings/provider-setup/templates/` | 内置 Provider 模板（四类文件） |
| 前端 Hook | `src/components/chat/useChatStream.ts` | 事件处理、delta 批量刷新 |
| 成本定价 | `crates/ha-dash/src/dashboard/cost.rs` | `resolve_cost` / `estimate_cost`：单价换算 + 内置估算表 |
