# 02 · Models & Providers

This chapter explains how to get the AI working with a model: connecting a model service, filling in an API key or signing in with an account, choosing your primary model and fallback models, tuning thinking effort, and configuring companion services such as local models, speech-to-text, AI image generation, and web search.

**In this chapter**

- [2.1 Connecting a model service (Provider)](#21-connecting-a-model-service-provider)
- [2.2 Multiple API keys per provider (automatic rotation)](#22-multiple-api-keys-per-provider-automatic-rotation)
- [2.3 Four API types](#23-four-api-types)
- [2.4 Sign in with a ChatGPT / Codex account](#24-sign-in-with-a-chatgpt--codex-account)
- [2.5 Choosing the primary model and fallback chain](#25-choosing-the-primary-model-and-fallback-chain)
- [2.6 Temperature and thinking effort](#26-temperature-and-thinking-effort)
- [2.7 Automatic failover](#27-automatic-failover)
- [2.8 Background models and vision model](#28-background-models-and-vision-model)
- [2.9 One-click local model install](#29-one-click-local-model-install)
- [2.10 Memory embedding model](#210-memory-embedding-model)
- [2.11 Speech-to-Text (STT)](#211-speech-to-text-stt)
- [2.12 AI image and audio generation](#212-ai-image-and-audio-generation)
- [2.13 Web search and web fetch](#213-web-search-and-web-fetch)

> Most users only need to connect a single provider via [2.1](#21-connecting-a-model-service-provider) to get started. Consult the other sections as needed.

---

## 2.1 Connecting a model service (Provider)

When you choose Anthropic during command-line setup, the default model is `claude-sonnet-5-5`. You can enter a different model ID. Claude Sonnet 4.5 retired from the direct Anthropic API on November 30, 2026. If an existing connection still uses it, you can choose an available replacement in model settings. [Anthropic retirement notice](https://platform.claude.com/docs/en/about-claude/model-deprecations#2026-09-30-claude-sonnet-4-5-model)

Hope Agent connects to each vendor's large models through a "**provider + API key**" pairing. It ships with **about 50 provider templates and several hundred preset models**, and also supports any custom OpenAI-compatible or Anthropic endpoint. Templates change as releases add or retire options, so the list shown by Add Provider is authoritative.

New Fireworks templates exclude retired GLM 5.2 Fast and Kimi K2.6 Turbo/Fast. Existing connections and dedicated deployments keep their settings; if you use a retired serverless model, choose a replacement according to the provider’s current availability.

New MiniMax templates recommend M3 and exclude M2.5, M2.7, and M2.7 Highspeed. The vendor closed these models to new users on October 19, 2026. Existing pay-as-you-go users retain access until retirement on November 18; M Plan / Token Plan requests will instead be routed by the vendor to M3.1 Flash Preview starting October 19. Hope preserves saved model IDs, endpoints, prices, and fallback choices. Check your plan before migrating; the plan-restricted Preview is excluded from the general template.

Templates and model autocomplete now include **Claude Haiku 5.5**, **Grok 4.7**, **MiniMax M3**, and Fireworks **DeepSeek V4.1 Flash, GLM 5.3, and GLM 5.3 Flash**. Haiku 5.5 supports a 1M context and 128K output, uses adaptive thinking, and allows thinking to be disabled; temperature is omitted. Grok 4.7 uses the OpenAI Chat compatible API, accepts images, supports a 500K context, a 64K output preset, and reasoning up to `xhigh`; the vendor does not allow thinking to be disabled. The three Fireworks presets use Chat with a conservative 131,072-token output cap from the official examples; check dedicated deployment limits separately.

Haiku 5.5 base input/output rates are $0.10/$0.50 per million tokens, rising to $0.50/$2.50 above 100,000 input tokens. Grok 4.7 base rates are $2/$6, rising to $4/$12 above 200K input. Templates and the dashboard store a single base rate and do not automatically calculate these tiers, caching, or regional premiums; they are not bills. New xAI templates exclude five explicitly retired IDs. Existing settings remain editable, but retired IDs may be billed at replacement-model rates, so check vendor pricing before migrating.

MiniMax M3 uses the existing Anthropic compatible connection, accepts images, supports a 1M context and a thinking toggle, and defaults to the officially recommended 131,072 output tokens. Base input/output rates are $0.30/$1.20 per million tokens, rising to $0.60/$2.40 above 512K input. M3 has a thinking toggle rather than adjustable thinking depth. Video uploads and M3.1 Flash Preview are not preset capabilities. New templates exclude VL-01, which this compatible API does not list as supported; existing settings remain editable.

New direct Google templates exclude Gemini 3.7 / 3.5 Flash, which redirect to newer models, and Gemini 2.5 models, which are restricted to users who previously used them. Choose stable Gemini 3.8 Flash or 3.6 Flash. Existing connections and other gateway candidates remain available.

The direct Google template still lists `gemini-4-argon`. Hope uses it through Gemini's OpenAI Chat compatible endpoint and declares text/image input, a unified 1,048,576-token input/output context, a 65,536 synchronous output limit, function calling, and streaming. Official compatibility maps reasoning effort to `low / medium / high`; `minimal` maps to `low`, while `xhigh` and `max` map to `high`. An unset or explicitly disabled reasoning parameter is omitted, so Google applies its `medium` default; this does not turn off model reasoning. Hope does not call the Interactions API background path for long decode beyond 65,536 tokens, and does not declare audio, video, or PDF input support.

From December 1, 2026, the template and usage dashboard use the Gemini 4 Argon Standard paid base rates of $4 per million input tokens and $20 per million output tokens. The dashboard gives priority to rates you save for the model. Google has deprecated this model and will route API requests for its ID to Gemini 4 Carbon at Carbon rates from December 15. Check Google’s pricing and bill after the redirect. [Model limits](https://ai.google.dev/gemini-api/docs/models/gemini-4-argon), [OpenAI compatibility](https://ai.google.dev/gemini-api/docs/openai), [pricing](https://ai.google.dev/gemini-api/docs/pricing).

New direct OpenAI Responses and Chat Completions templates omit `o3` and `o3-pro`. If a saved direct connection still uses one of these models, select a replacement supported by your endpoint in Model Configuration before OpenAI retires them on December 11, 2026. [OpenAI retirement notice](https://developers.openai.com/api/docs/deprecations)

**Where**: Settings → **Model Configuration** → **Providers** tab → click "**Add Provider**" in the top right.

The first page of the add wizard offers five paths:

1. **Sign in with ChatGPT (Codex)** — the primary button at the top; sign in with an account instead of an API key. See [2.4](#24-sign-in-with-a-chatgpt--codex-account).
2. **Connect to a remote server** — connect to a machine already running a Hope Agent service and reuse its configuration. See [01 · Access from your phone or another computer](01-getting-started.md#14-access-from-your-phone-or-another-computer).
3. **Local model assistant** — appears when Ollama is not installed; installs a local model in one click. See [2.9](#29-one-click-local-model-install).
4. **Choose a built-in template** — a searchable grid of providers; those already configured get a green "Configured" badge.
5. **Custom provider** — connect to any compatible endpoint.

### Using a built-in template (recommended)

Click a template (such as Anthropic, OpenAI, DeepSeek, or Tongyi Qianwen) to open its configuration page and fill in the **API key** (for some local / unauthenticated endpoints the key is marked "optional"). You can click "Test connection" to verify, then "Done" to save. The template has already pre-filled the endpoint address, API type, thinking style, and model list — usually you don't need to change anything.

After you add a provider, the system automatically sets its first model as the current default model, so you can start chatting right away.

**Unbiased / Pareto**: Choose the **Unbiased** template and enter the API key issued by the platform for text, image, and tool-calling requests. The current `pareto` alias points to stable release 26.10; use pinned `pareto-26.10` to stay on that version. `pareto-26.9` remains available, while `pareto-26.10-preview` is being retired. Release 26.10 supports a 1M context window, with public API rates of `$0.80 / $3.20` per million input/output tokens and `$0.03` for cached input. The template's `131,072` output setting follows the vendor's integration example; it is not a confirmed server hard limit. Version 26.9 costs `$2.50 / $7.50`. The API does not implement `GET /v1/models`, so use a documented model ID. New accounts require manual approval; Team usage uses prepaid credits, and production use needs a separate written agreement. Cache costs are not shown separately in the template's scalar cost fields. See the [official API docs](https://unbiased.ai/developers/), [26.10 stable release](https://unbiased.ai/pareto-26-10/), and [pricing page](https://unbiased.ai/pricing/).

> **DeepSeek vision model**: New direct DeepSeek providers can select **DeepSeek V4.1 Flash**. It supports image input, a million-token context window, and reasoning. Existing DeepSeek configurations are not rewritten automatically; add model ID `deepseek-flash` manually when needed, or create the connection again.

Connection tests and model requests do not automatically follow endpoint redirects. If a test reports a redirect, confirm the final API address with your provider and update the Base URL. Hope does not forward your key or request content to the redirect target or report that response as a successful connection.

### Custom provider

If your provider has no ready-made template, choose "Custom provider" and follow the three-step wizard:

1. Pick the **API type** (Anthropic / OpenAI Chat / OpenAI Responses; see [2.3](#23-four-api-types)); if unsure, choose **OpenAI Chat** for the best compatibility.
2. Fill in the provider name, **Base URL**, API key (optional), thinking style, and billing currency (USD / CNY); you can test the connection.
3. Add models: type a model name, ID, or provider name into the model ID field to search models from all built-in templates. Selecting a suggestion fills in the ID, display name, input types, context window, max output, and reasoning capability; you can still edit these manually. Use the up/down arrows to select, Enter to confirm, and Esc to close suggestions.

Autocomplete works when adding or editing models without replacing your relay's address, API type, key, or thinking parameter format. If the catalog has pricing in the same currency that differs from your current pricing, a dialog shows the source and unit prices and lets you keep your prices or use the catalog prices; prices in another currency never directly overwrite yours. Model IDs are not autocorrected or automatically capitalized by the system. When you enter a full ID, a candidate with exactly matching case appears first.

> Suggestions come from built-in templates, not an online probe of models available through your relay. The same model ID can have different context limits at different providers. Check the suggestion's source and use the ID, capabilities, and actual pricing supported by your provider.

In the wizard’s model step or the provider edit page, choose **Discover models** to read the current endpoint’s online model list. Select the entries to add, enter context and maximum output token limits, and confirm that they support text chat and tool calls. Nothing is selected automatically. Existing models are neither duplicated nor overwritten. Clicking outside the dialog keeps it open and preserves the draft; use Add, Cancel, the close button, or Esc to exit explicitly. The additions remain a draft until you save the provider; new entries use text input with reasoning off, and you can edit capabilities and pricing before saving.

For a local or private-network Base URL, explicitly enable **Allow private network** in the wizard’s connection step before discovery. It defaults to off and is saved with the provider; discovery never enables private access automatically.

Discovery only reads the model list and sends no test conversation. A listed model is not proof of chat compatibility. If the endpoint is unsupported, access is denied, or network policy blocks the request, you can still add models manually. An incomplete list is marked. This version reads only IDs and display names, without inferring purpose, token limits, or pricing from names. ChatGPT OAuth providers keep their existing catalog instead of using this entry point.

### Common provider settings

In the provider list you can drag to reorder, enable / disable, edit, and delete (via the "⋮" menu on the right). The edit page also has these fields:

| Setting | Default | What it does |
| --- | --- | --- |
| Billing currency | US dollar (USD) | The currency of the model's unit price (USD / CNY); affects only how cost statistics are converted. Built-in providers such as Tongyi / Volcano / Tencent are already marked as CNY |
| Allow access to private networks | Off | Appears only when the Base URL is an intranet address (e.g. local Ollama / LM Studio); enabling it allows localhost and adds that host to the security allowlist |
| User-Agent | `claude-code/0.1.0` | The UA in the request headers; usually no need to change |
| Thinking style | Template value | Determines how reasoning parameters are sent; see [2.6](#26-temperature-and-thinking-effort) |
| Model list | Template preset | Each model can be configured with an ID, display name, input types, context window, max output, whether it is a reasoning model, and unit price |

> **About API key security**: The desktop GUI is a trusted local environment, so the key field is a password box with an "eye" icon that lets you view the plaintext locally; leaving it blank when editing keeps the existing key. **However, the provider list and API keys cannot be modified by the AI through conversation** — this is a deliberate security design, and the AI sees masked values when reading them. See [13 · Settings & Security](13-settings-and-security.md).

---

## 2.2 Multiple API keys per provider (automatic rotation)

Attach multiple API keys to the same provider, and when one is rate-limited or fails, it will **automatically switch to the next**, balancing usage and improving resilience against rate limits.

**Where**: the "API Key Rotation Profiles" section on the **Edit an existing provider** page. Note — the initial add wizard only fills in a single key; to add multiple keys you must save first, then come back to edit the provider.

Each key configuration includes: a label (to tell them apart), the API key, an enable toggle, and an optional dedicated Base URL.

**Anthropic multi-workspace keys**: enable “Multi-workspace key” on the relevant key entry and enter the workspace ID beginning with `wrkspc_`. A missing or invalid ID prevents saving and sending. This applies to Anthropic’s direct HTTPS endpoint; keep it off for existing workspace-scoped keys. Create separate providers for different workspaces. Automatic rotation stays within the same declared workspace. Like API keys, this binding is editable only in Settings.


**How it works**: on rate-limit, overload, authentication, or billing errors it automatically switches keys and gives the failed key a cooldown period; for errors like network timeouts where "switching wouldn't help," it only retries the same key. A given session tries to "stick" to the same key to hit the model's prompt cache and save costs.

> Providers signed in with a ChatGPT / Codex account do not participate in key rotation (there is no rotatable key). See [2.4](#24-sign-in-with-a-chatgpt--codex-account).

---

## 2.3 Four API types

The API type tells Hope Agent which protocol to use when talking to the provider. **When using a built-in template it is already pre-filled, so you don't need to worry about it**; you only need to pick the right one according to the provider's documentation for custom endpoints.

| Type | Description | When to use |
| --- | --- | --- |
| **OpenAI Chat** | The most universal `/v1/chat/completions` protocol | The vast majority of third-party / domestic / aggregator providers (DeepSeek, Tongyi, Zhipu, Moonshot, Volcano, OpenRouter, local Ollama, etc.). **The first choice for custom endpoints** |
| **Anthropic** | Claude's official Messages API | Anthropic and services that adopt its protocol |
| **OpenAI Responses** | OpenAI's new `/v1/responses` protocol | OpenAI official (default), GitHub Copilot |
| **Codex** | Sign in with a ChatGPT account instead of an API key | See [2.4](#24-sign-in-with-a-chatgpt--codex-account); **cannot be selected manually, only produced by signing in** |

When automatically switching models across protocols (for example, when the primary model fails and falls back to another vendor), the system automatically converts the message format for you — you don't need to worry about it.

---

Gateway presets also cover current stable models: OpenRouter adds five GPT-6 models, including `gpt-6.1-terra`, plus Claude Opus / Sonnet / Haiku 5.5, Grok 4.7, GLM 5.3 / Flash, DeepSeek V4.1 Flash, MiniMax M3, and Kimi K3. Prices estimate the public catalog's base route rates; routing, caching, and long-input tiers may change the bill. A model's file or video capability does not mean Hope supports those inputs.

The direct OpenAI Responses template now includes GPT-6.1 Terra (`gpt-6.1-terra`): text and image input, a 1.05M context window, 128K maximum output, reasoning from `none` through `max`, and standard input/output rates of $1/$5 per million tokens. Terra tool calls use the Responses API; the model is also listed in OpenRouter's catalog. The ChatGPT/Codex catalog adds Terra as an optional model with the Codex catalog's 500K default context and a 16K output reservation. Account plan, workspace permissions, and rollout determine access. The direct OpenAI Chat Completions template currently omits the GPT-6 family because Chat tool support differs by model and has additional reasoning restrictions. Cache, long-input, and fast service-tier rates are not included in the base price.

The direct Moonshot template adds Kimi K3.1 Pro (`kimi-k3.1-pro`) and its Highspeed variant (`kimi-k3.1-pro-highspeed`). Moonshot describes Highspeed as having the same intelligence and 2–3× the speed; both offer a 1,048,576-token context. Hope gives Highspeed a conservative 131,072 output preset. The K3.1 Pro API guide lists 131,072 as the default and 1,048,576 as the configurable maximum, but does not separately state Highspeed's hard output limit. Highspeed's standard input/output rates are $4/$20 per million tokens. Both models use the OpenAI Chat API for text, image, and function calling. Reasoning is always on with `low`, `high`, or `max` effort, and sampling values such as `temperature=1` and `top_p=0.95` are fixed; Hope omits these fields, and turning reasoning off leaves the vendor default in effect. Access requires at least a $1 account top-up, with rate limits tied to account tier. Kimi API's K2 series stopped being available to newly registered users on 2026-10-31, so the new-provider template now keeps only K3-series choices; saved configurations are not migrated or removed. See the [official model list](https://platform.kimi.ai/docs/models), [K3.1 Pro API guide](https://platform.kimi.ai/docs/guide/kimi-k3-1-pro-quickstart), and [pricing](https://platform.kimi.ai/docs/pricing/chat).

The Volcano Engine Ark template also includes its hosted Kimi K3.1 Pro (`kimi-k3-1-pro-261024`): text and image input, function calling, a 1,024K context window and vendor maximum answer length, with standard rates of ¥13/M input and ¥68/M output tokens. This is a separate model ID and billing endpoint from direct Moonshot. Ark requires always-on reasoning, `temperature=1`, and `top_p=0.95`. Hope omits these sampling fields and maps explicit reasoning effort to the supported vendor levels; turning reasoning off cannot disable this model's thinking. Cache pricing and actual account charges follow Ark billing.

The Ark template also adds DeepSeek V4.1 Flash (`deepseek-v4-1-flash-261017`) for text, image, tool, and structured-output use, with a 1,024K context window and 384K vendor maximum answer. Prices vary by time: ¥1/¥4 per million input/output tokens off-peak and ¥2/¥8 at peak; the template uses the peak rate for estimates. Only this exact model on Ark's official HTTPS host receives the documented reasoning mapping (`minimal/low → low`, `medium/high/xhigh → high`, `max → max`); turning reasoning off sends `none`. The old Ark DeepSeek V4 snapshots are replaced by GA IDs in new-provider templates; saved provider configurations are not migrated.

The Mistral built-in template now includes GA Z.ai GLM 5.3 Flash (`zai-glm-5-3-flash`) through the existing Chat Completions API, with text, image, and function calling support. Its preset has a 1M context window and 128K maximum output. Published standard rates are $0.15/M input and $0.50/M output tokens; cached input is $0.03/M. Hope's current cost fields do not model the cache discount separately, so estimates use the standard input rate.

Together adds GLM 5.3 / Flash, Kimi K3, MiniMax M3, and DeepSeek V4.1 Flash with channel-specific context and prices and a conservative **16K output preset**, not a vendor hard limit. Only text input is declared. These models use default reasoning without the GPT-OSS-only `reasoning_effort`; Together's reasoning toggle is not integrated.

MiniMax M3 keeps its default thinking off when effort is unset. Selecting an effort enables adaptive thinking; explicitly choosing off sends the disabled setting.

## 2.4 Sign in with a ChatGPT / Codex account

Don't want to enter an API key by hand? You can sign in directly with a ChatGPT account, use GPT models as your primary chat model, and consume your subscription quota.

**Sign in**: Settings → Add Provider → the "**Sign in with ChatGPT (Codex)**" primary button at the top of the first page opens the system browser to complete authorization (finish within 5 minutes). Once signed in, the configuration is saved automatically and a green "Configured" badge appears.

You can also sign in from the command line (suitable for remote / headless machines):

```bash
hope-agent auth codex login          # Sign in on this machine
hope-agent auth codex login --no-open # Print the authorization link only (pair with SSH port forwarding)
hope-agent auth codex status         # Check sign-in status
hope-agent auth codex logout         # Sign out (deletes the Codex provider and local credentials)
```

**Re-sign in**: the Codex provider card's "⋮" menu has "Re-sign in" (rather than "Delete", to avoid accidental removal); when the token expires the interface also guides you to sign in again.

- The specific model used after signing in can be switched in Settings; the default is the tier available across all account levels.
- The built-in Codex catalog includes `gpt-6-astra`, `gpt-6.1-sol`, `gpt-6.1-terra`, `gpt-6-sol`, and `gpt-6-luna`. Upgrades backfill missing entries while preserving selected models, custom parameters, and disabled providers. Access still depends on your ChatGPT plan, workspace settings, and rollout.
- The Codex OAuth presets for `gpt-6.1-sol` and `gpt-6.1-terra` use the official Codex catalog's **500K** default context. Other GPT-6 OAuth presets retain the bundled catalog's **272K** context, separately from the OpenAI API catalog's **1.05M**. The upstream Codex catalog also lists an 872K maximum window; Hope does not use that as its default budget. The existing **16K output reservation** is not a server output limit. GPT-6 reasoning ranges from `low` to `max`; `minimal` and “off” map to `low` on this endpoint, while “off” still hides reasoning output. An unset effort preserves the model default. `Ultra` is Codex task delegation; Hope does not send it as a reasoning parameter. Plan, workspace, and rollout eligibility remain server-controlled.
- New defaults omit retired GPT-5.4 and GPT-5.3-Codex-Spark, plus GPT-5.5 retiring from Codex on 2026-10-14. Saved configurations remain; GPT-5.5 API presets are unaffected by this Codex retirement.
- Codex credentials are stored only on this machine (`~/.hope-agent/credentials/auth.json`) and are never written to logs.
- Codex sign-in and the account sign-in for [11 · MCP: connecting external tools](11-connect-and-extend.md#111-mcp-connecting-external-tools) are two completely independent mechanisms that do not affect each other.

---

## 2.5 Choosing the primary model and fallback chain

**Where**: Settings → Model Configuration → **Global Model** tab.

- **Default model**: a two-level dropdown (pick the provider first, then the model); this is the model all new sessions use by default.
- **Fallback chain (Fallback)**: you can add multiple and drag to reorder; when the primary model call fails, the system automatically tries the next one in this order. See [2.7](#27-automatic-failover).

When a provider or model list is long, both menu levels scroll within the popup. Use the mouse wheel or keyboard navigation to reach the final entries. The Agent's plan-mode model selector supports the same interaction.

**A few key points**:

- A session "pins" the model at the time it is created; changing the global default afterward **does not affect existing sessions**, only new ones. To temporarily swap the model for a single session, use the `/model` command in the conversation or the model entry in the input box.
- Each Agent can also configure its own model chain; if an Agent has none configured, it follows the global setting.
- The fallback chain is only a temporary downgrade for the current round; the next round still starts fresh from the primary model.

---

## 2.6 Temperature and thinking effort

Two knobs that affect answer style, both layered as "**session > Agent > global**" overrides (the session level has the highest priority).

**Where**: Settings → Global Model.

- **Thinking effort (Think)**: offers up to seven levels, `none / minimal / low / medium / high / xhigh / max`, with a global default of `medium`. Requests map the preference to supported levels for the model, protocol, and endpoint. Use `/thinking high` in a conversation to adjust it quickly.
- **Temperature**: controls the randomness of answers, a slider from 0.00–2.00, defaulting to 1.00. A "Reset" button returns it to the inherited state.

For direct **GPT-6** conversations with tools, choose OpenAI Responses. All four models preserve `max`. Turning thinking off maps to `low` for Astra / GPT-6.1 Sol and to `none` for GPT-6 Sol / Luna; `minimal` maps to `low` for all four. An unset effort preserves the model default; temperature is omitted while reasoning is enabled. See [2.4](#24-sign-in-with-a-chatgpt--codex-account) for Codex login differences. New presets affect new connections only; add the model or adjust the protocol yourself for existing providers.

**Claude Fable 5.1** stores original thinking signatures with the conversation. If dynamic prefixes, compaction, or a model switch make some historical thinking unusable, the reply displays a notice. Local original blocks remain available, but full reasoning continuity across models is not guaranteed.

**Thinking Style** is a provider-level setting (which can also be overridden per model) that determines "how" reasoning parameters are sent. Built-in templates have it pre-filled, so usually you don't need to touch it. There are 5 styles:

| Style | Applies to |
| --- | --- |
| OpenAI (`reasoning_effort`) | OpenAI / DeepSeek / Mistral / xAI, etc. |
| Anthropic (model-specific adaptive thinking, toggle, or `budget_tokens`) | Claude, MiniMax, Kimi, etc. |
| Zai | Zhipu Z.AI |
| Qwen (`enable_thinking`) | Tongyi Qianwen / Alibaba Cloud Bailian |
| None | Sends no thinking parameters (some custom endpoints) |

> If a model is not a reasoning model itself, the system automatically sends no thinking parameters; you don't need to distinguish this by hand.

---

## 2.7 Automatic failover

This is a built-in capability with **no separate switch**; it takes effect automatically along with your model chain ([2.5](#25-choosing-the-primary-model-and-fallback-chain)) and multiple keys ([2.2](#22-multiple-api-keys-per-provider-automatic-rotation)). Whenever a model call fails, the system automatically determines the error type and handles it, largely invisibly to you; occasionally you'll see a "model downgraded" hint in the conversation.

The handling strategy varies by scenario:

- **Main conversation**: maximum retries, key switching allowed, and switching to the next model on failure (the strongest resilience).
- **Background tasks** (such as generating titles or extracting memories): light retries (so you don't have to wait long).
- **Context summarization**: fast fail-and-downgrade (you're waiting for a reply, so speed wins).

How common errors are handled: rate-limit / overload → backoff retry + key switch; network timeout → retry only; context too long → auto-compact then retry; authentication failure → key switch (for Codex, prompts you to re-sign in); model not found → switch straight to the next fallback model.

> **Codex signs in with an account and has no multiple keys to rotate**, so once it hits an authentication failure it goes straight to trying the next model in the chain and prompts you to re-sign in to Codex.

---

## 2.8 Background models and vision model

At the bottom of the "Global Model" panel, you can designate dedicated models for two special purposes, independent of the main chat model:

- **Vision bridge model (Vision)** — when your primary model can't understand images (doesn't support vision) but receives one, this model converts the image into a text description that is injected into the conversation, instead of "dropping the image." **Off by default**; you must manually designate an image-capable model to enable it. The transcribed text is treated as "untrusted external data" and is never taken as an instruction to the AI.
- **Automation default model chain (Automation)** — designates a unified default model chain for background tasks that "only need a single model call, not a full AI persona" (generating session titles, Recap reports, memory consolidation, Knowledge Space maintenance, skill review, etc.). If a given feature panel sets its own model, that takes priority; otherwise the global default here is used; failing that, it follows the main chat model.

Both are pure model references that carry no credentials, and their risk level is medium (MEDIUM).

---

## 2.9 One-click local model install

No account or API key is required. First download and manually install Ollama from its official website, then pick a local model in Settings. The app handles **downloading the model → registering the provider → setting it as default**. Initial downloads require internet access; installed models can run offline. The app no longer executes installer scripts without a verified fixed version and complete download chain.

### The easy way: the local model assistant card

**Location**: the model settings page, or the Provider step of the first-run wizard.

The card automatically recommends a model based on your hardware (showing size, context window, and whether it is a reasoning model); you can "Expand alternatives" to switch to other candidates. A single primary button adapts to Ollama's status:

- Ollama not installed → open the [official download page](https://ollama.com/download), install manually on any platform, then return and refresh the app's status.
- Installed but not running / recommended model not downloaded → "Install model".
- All ready → shows "Enabled".

After the model download, it **automatically** adds the model to the provider list and sets it as the global default. Model downloads have a progress dialog (stage, bytes, estimated time remaining, logs), which can be backgrounded or cancelled. The app does not manage the external Ollama installer's progress.

### Explicit management: the Local Models tab

The status area at the top shows Ollama's status (not installed / installed / running). In the list of installed models, each model can be: started / stopped (loaded into memory or unloaded), added to the provider list, set as default, added to the Embedding configuration, deleted, and more. You can also search the Ollama model library and enter a name manually to download.

> **Recommendation basis**: the budget takes 60% of macOS unified memory, or 60% of Windows/Linux discrete-GPU VRAM (falling back to 60% of system memory if insufficient), then subtracts about 1 GiB of runtime overhead, and picks the first model that fits within the budget, from largest to smallest.
>
> **The app does not take over the Ollama process**: it only tries to start Ollama when needed, and **does not kill Ollama** when the app exits, so it won't affect your other tools that use Ollama. Before deleting a model, it lists all references and asks you to confirm.

---

## 2.10 Memory embedding model

Configuring an Embedding (vector) model lets [memory](04-memory.md) and the [Knowledge Space](05-knowledge-space.md) perform **semantic search** (finding by meaning, not just by keyword). Without one, it degrades to pure keyword search.

**Where**: Settings → Memory / Embedding model panel. Three ways to configure:

1. **Local quick card**: manually install Ollama first, then download a recommended embedding model in one click, automatically set as default and rebuild vectors.
2. **Quick-create from template**: OpenAI / Google Gemini / Jina / Cohere / SiliconFlow / Voyage / Mistral / Ollama.
3. **Custom**: fill in the provider type, Base URL, API key, model name, and dimensions.

> **Switching the default Embedding model triggers a full vector rebuild (reembed)** and requires a second confirmation — because different models' vector spaces are not interchangeable. Memory and the Knowledge Space share the same "model library" but each independently chooses which to use.
>
> The Embedding model choice **can only be changed in the GUI**, not modified by the AI through conversation (it carries an API key, and switching models has the heavy side effect of rebuilding vectors).

---

## 2.11 Speech-to-Text (STT)

A "speech-to-text" engine independent of the main model, used for: desktop microphone input (with live transcription as you speak) and automatic transcription of voice messages received over IM channels.

**Where**: Settings → **Speech-to-Text** panel.

- **Primary model**: the preferred transcription model for desktop voice input (streaming models are marked `streaming` and produce text as you speak).
- **Default recognition language**: an optional BCP-47 tag such as `zh-CN` or `en-US`; Azure Speech requires it, while providers with automatic language detection can leave it blank.
- **IM fallback model**: dedicated to IM auto-transcription (only non-streaming models can be selected); if unset, the primary model is used.
- **Providers**: "Add Provider" supports 10 protocols including OpenAI, Groq, ElevenLabs, xAI, DashScope (Bailian), Deepgram, AssemblyAI, Azure, iFlytek, and Volcano; local backends (whisper.cpp / faster-whisper / FunASR / sherpa-onnx) can be detected and connected in one click.

New xAI providers start with `grok-voice-transcribe-2.0` for record-then-transcribe input. New AssemblyAI providers prefer `universal-3-6-pro` for streaming. Existing provider models are not changed automatically, and AssemblyAI still cannot be an IM fallback model. Actual recognition accuracy and billing for the new models have not been validated.

**How to use desktop recording**: click the microphone button in the chat input box to record; you can also hold `Ctrl+Shift+H` within the app window to speak, release to transcribe, and the text is inserted at the cursor. During recording, a waveform and real-time elapsed time are shown.

**IM auto-transcription**: off by default; the toggle is in the edit dialog of **each IM channel account** (not in the Speech-to-Text panel). Once enabled, voice received in IM is automatically converted to text (prefixed with `[Voice transcription]`) and injected into the conversation.

> The speech provider list and keys can likewise **only be changed in the GUI**; the AI can only read a masked summary. The only thing you can adjust through conversation is the "IM auto-transcription" toggle. The per-audio limit is 25 MiB.

---

## 2.12 AI image and audio generation

Image and audio generation share one **provider → models → per-function default chain** configuration, serving the `image_generate` / `audio_generate` tools in conversations and the [Design Space](06-design-space.md).

### Step 1: Configure providers and models

**Where**: Settings → **Model Configuration** → **Media Generation Models** tab. Click "Add Provider" to connect one of 27 built-in templates in a single click. Templates are grouped by modality and searchable — both brand names and model IDs match, so typing `seedream` or `flux` jumps straight to the right provider:

- **Image**: OpenAI (gpt-image), Google (Gemini, supporting image editing and multiple reference images), Fal (Flux), SiliconFlow (Qwen-Image), Zhipu (CogView), Tongyi Wanxiang, Volcengine (Seedream), Tencent Hunyuan, StepFun, Baidu Qianfan, SenseNova, Black Forest Labs (FLUX), Stability AI, Replicate, Together, xAI (Grok Image), Recraft, Kling, iFlytek

- **Audio**: ElevenLabs (TTS + music + sound effects), MiniMax (speech + music), OpenAI (TTS), Cartesia, Deepgram, Fish Audio, Hume, Volcengine Doubao Speech, Stability (sound effects), Kling
- **Self-hosted**: "Custom (OpenAI-compatible)"

New Google image templates prefer Nano Banana 2.1 (`gemini-nano-banana-2.1`), with `1:4`, `4:1`, `1:8`, and `8:1` aspect ratios. The image tool and Agent image-artifact generation accept up to 14 reference images; the Design home composer still accepts up to 5. Existing models and default chains are not changed automatically. The current integration does not support mask editing or video/PDF inputs; actual image quality and billing have not been validated.

New xAI image templates keep Grok Imagine Image first and replace the old quality alias with the low-quality setting of Grok Imagine Image 2.0. Saved models and default chains are not rewritten. If you still use `grok-imagine-image-quality`, review the replacement model and pricing before its November 2, 2026 retirement. The current xAI integration supports generation only, without reference-image editing; actual image quality and billing for the new model have not been validated.

A few providers have credential formats worth noting: Kling and Volcengine Doubao Speech accept both the current and the legacy auth scheme — entering `ak:sk` (Kling) or `app_id:access_key` (Doubao Speech) signs requests the legacy way. iFlytek needs the `appid:apikey:apisecret` triple.

Just like language models, **one provider takes one key and hosts multiple models**, and image and audio models can live side by side under the same provider. Preset models come with capability data (supported sizes, aspect ratios, resolutions, whether they support image editing / mask inpainting, audio kinds, duration range, whether a voice is required); those capabilities decide which parameters light up later in the UI. You can also "Add Custom Model" to enter a model ID and declare its capabilities by hand.

Provider cards can be dragged to reorder — the order is the priority for automatic selection and failover. ElevenLabs / OpenAI / Cartesia / MiniMax can "Fetch Voices" to list the voices available to your account and set a provider-level default voice; the other speech providers keep a manually entered voice ID. The API key is a password box in the panel; the AI sees it masked when reading it through conversation, and **cannot write provider entries at all**.

### Step 2: Configure default chains and tool parameters

Media provider connection tests, generation requests, and voice lists do not automatically follow endpoint redirects. If a redirect is reported, confirm the final API address with your provider, update the Base URL, and retry; this response does not mean the connection succeeded.

**Where**: Settings → **Tool Settings** → **Media Generation** tab. Set one default model chain each for **image, speech, music, and sound effects** (a primary model plus optional fallbacks; if the primary fails, it degrades to the next automatically). Leave a chain empty to "follow provider order (auto)" — the hint below shows which model will actually be used.

| Setting | Default | What it does |
| --- | --- | --- |
| Default image size | 1024×1024 | The output size when the call doesn't specify one |
| Default aspect ratio / resolution | Unset | Fallback when the call doesn't specify one (only if the model supports it) |
| Image request timeout | 180 seconds | Timeout for a single generation (30–900) |
| Default audio duration | Unset | Fallback when music / SFX calls don't specify a duration |
| Audio request timeout | 300 seconds | Timeout for a single generation (30–900) |

The image and audio master switches live here too; turning one off removes the corresponding tool from the AI's tool list.

### Using it in chat and Design Space

In a conversation, just say "draw me a …" to trigger `image_generate`, or "generate a narration / background music / sound effect" to trigger `audio_generate` (you can specify speech / music / SFX, a voice, and a duration). When a reference image is present, models whose capability data declares image editing automatically switch to the corresponding image-editing endpoint; a mask (inpainting) request is only routed to models that declare mask support, and any candidate that can't do it is skipped in favour of the next one.

The image and audio artifacts of the [Design Space](06-design-space.md) run on the same configuration, and its generate dialog lets you pick aspect ratio, resolution, audio kind, voice and duration directly (shown according to model capabilities). **When no provider is configured yet**, those entry points show a guidance card that deep-links straight to the settings page in Step 1.

> When adjusting settings through conversation, the AI can only change the default chains and the parameters in the table above; provider entries (including API keys) **can only be changed in the GUI**.

New image templates exclude retired DALL·E 3 and Google Imagen 4 / older Gemini image presets; Google uses `gemini-nano-banana-2.1` / `gemini-3-pro-image`. Choose replacements for existing configurations according to your provider’s current availability. GPT Image 1 shuts down on October 23, 2026; new OpenAI image templates now offer only GPT Image 2. Saved configurations are not migrated automatically; check replacement models and required parameters before the deadline. Direct OpenAI chat templates also stop recommending `o1` / `o1-pro` / `o3-mini` / `o4-mini`, which retire on the same date, and remove the already retired `o3-deep-research` / `o4-mini-deep-research` presets. Adjust existing models and default chains yourself. Catalog maintenance does not establish actual image quality.

---

## 2.13 Web search and web fetch

### Web search (web_search)

Configure search providers for the `web_search` tool in conversations.

**Where**: Settings → **Web Search** panel. 10 search options can be dragged to reorder (the one ranked first is the primary; the others that are enabled serve as fallbacks):

- **Free, no key needed**: Free multi-engine search and DuckDuckGo (both marked "limited reliability")
- **Self-hosted**: SearXNG (fill in the instance URL; includes one-click Docker deployment)
- **Key required**: Tavily (recommended globally), Bocha (recommended domestically), Brave, Perplexity, Google CSE, Grok, Kimi

New installations enable **Free multi-engine search** by default: Brave web search first, 360 Search if Brave fails or returns no usable results, then DuckDuckGo and other enabled providers in order. No API key, Python runtime, or extra deployment is needed. Existing configurations keep their provider order and append the new option as a fallback when DuckDuckGo is enabled. Otherwise the added option stays disabled; you can enable it manually and drag it to the top. Disabling every provider also prevents execution, including calls made with a stale tool definition.

This native implementation takes inspiration from DDGS's multi-engine fallback and does not run the original Python DDGS package. Keyless access cannot guarantee availability: upstream rate limits, network restrictions, and page changes can still cause failures. Country and language filters are applied on a best-effort basis according to upstream support; an explicit freshness filter prevents fallback to 360 Search, which does not support it.

Kimi search uses the domestic standalone Basic REST API with your existing key. Each request returns up to 10 structured links and snippets without asking a chat model to generate search JSON or fetching full page content. Basic does not support country, language, or recency filters; when requested, Hope reports the limitation and tries subsequent enabled providers instead of silently dropping filters. The published billing rule charges successful requests with nonempty results; actual account charges and search quality still require verification.

Perplexity search preserves citation order and domain titles while filtering duplicate, invalid, or credential-bearing links. A summary without sources is shown with no URL. Failures, rate limits, malformed responses, and cancellation are not recorded as successful searches. Your existing key, Sonar endpoint, and model remain in use. Perplexity is gradually translating legacy requests; this update does not migrate to the Agent API or establish real search quality or account charges.

When running `hope-agent server setup`, the search-provider step also offers Free multi-engine search without asking for credentials. New configurations select it by default; existing configurations select their first enabled provider, and the order changes only after you confirm a choice.

| Advanced setting | What it does |
| --- | --- |
| Default result count | Number of results returned each time (1–10) |
| Timeout | 5–120 seconds |
| Cache TTL | 0–60 minutes |
| Default country / language / recency | Region, language, and freshness filters for the search |

There is no master switch; availability is determined by "whether there is an enabled provider." Provider keys can be configured by the AI through conversation, but are masked when read.

### Web fetch (web_fetch)

Configure fetch parameters for the `web_fetch` tool (pure parameters, no provider required).

**Where**: Settings → **Web Fetch** panel.

| Setting | Default | What it does |
| --- | --- | --- |
| Max characters | 50000 | The content limit injected into the model |
| Max Token budget | 32768 | Hard limit on the Token budget a tool call may request |
| Max response body | 2 MiB | The download size limit |
| Timeout | 30 seconds | 1–120 seconds |
| Max redirects | 5 | 0–20 |
| Cache TTL | 15 minutes | 0–1440 minutes |
| Default render mode | Never | "Auto" tries an isolated browser only when direct fetch is insufficient; "Always" is also available |

When a response is safe to reuse, `web_fetch` keeps the first retrieval as an **immutable in-process snapshot**. When a long page is continued in sections, its cursor stays on that exact content instead of drifting when the live page changes, and continuation does not refetch it from the network. A continuation cursor lasts for up to 15 minutes. If the site returns `Set-Cookie` or `Cache-Control: private/no-store`, Hope retains no snapshot and issues no continuation cursor; those responses, an expired cursor, and a process restart all require another fetch. It directly handles HTML, JSON, XML, Markdown / CSV / plain text, common text encodings, and PDF. Dynamic pages use a fresh isolated browser only when rendering is allowed, without your cookies or signed-in state. The AI can choose prefer-cache, live, or cache-only freshness per request and returns content within character / Token budgets; the actual source and freshness details appear in the workbench.

> Web fetch does not accept cookies, authentication headers, or arbitrary request methods; use the browser tool for signed-in interactions. SSRF protection is mandatory, and its effective policy is managed centrally under Settings → Security Policy; see [13 · Settings & Security](13-settings-and-security.md).

---

## Next steps

- Model configured, start chatting → [03 Chat & Sessions](03-chat-and-sessions.md)
- Let the AI remember your preferences → [04 Memory](04-memory.md)
- Learn where all the settings are → [13 Settings & Security](13-settings-and-security.md)
