import { describe, expect, it, vi } from "vitest"
import {
  applyModelCatalogMetadata,
  applyModelCatalogPricing,
  buildModelCatalog,
  getModelCatalogPricing,
  MODEL_CATALOG,
  searchModelCatalog,
} from "./model-catalog"
import type { ModelConfig, ProviderTemplate } from "./types"

function model(id: string, overrides: Partial<ModelConfig> = {}): ModelConfig {
  return {
    id,
    name: id,
    inputTypes: ["text"],
    contextWindow: 128_000,
    maxTokens: 8_192,
    reasoning: false,
    costInput: null,
    costOutput: null,
    ...overrides,
  }
}

function template(
  key: string,
  name: string,
  models: ModelConfig[],
  currency: ProviderTemplate["currency"] = "USD",
): ProviderTemplate {
  return {
    key,
    name,
    description: name,
    icon: "",
    apiType: "openai-chat",
    baseUrl: `https://${key}.example.com`,
    apiKeyPlaceholder: "",
    requiresApiKey: true,
    models,
    currency,
  }
}

describe("model catalog", () => {
  it("prefers the exact API ID case while keeping fuzzy searches case-insensitive", () => {
    const catalog = buildModelCatalog([
      template("relay", "Relay", [model("minimax-m3")]),
      template("direct", "MiniMax", [model("MiniMax-M3")]),
    ])
    expect(searchModelCatalog(catalog, " MiniMax-M3 ")[0].id).toBe("MiniMax-M3")
    expect(searchModelCatalog(catalog, "minimax-m3")[0].id).toBe("minimax-m3")
    expect(searchModelCatalog(catalog, "MINIMAX-M3")).toHaveLength(2)
  })

  it("makes the latest direct OpenAI and Anthropic models selectable", () => {
    for (const [id, name] of [
      ["gpt-6.1-sol", "GPT-6.1 Sol"],
      ["gpt-6-sol", "GPT-6 Sol"],
      ["gpt-6-luna", "GPT-6 Luna"],
      ["claude-opus-5-5", "Claude Opus 5.5"],
      ["claude-sonnet-5-5", "Claude Sonnet 5.5"],
      ["claude-haiku-5-5", "Claude Haiku 5.5"],
      ["grok-4.7", "Grok 4.7"],
      ["MiniMax-M3", "MiniMax M3"],
      ["accounts/fireworks/models/deepseek-v4p1-flash", "DeepSeek V4.1 Flash (Fireworks)"],
      ["accounts/fireworks/models/glm-5p3", "GLM 5.3 (Fireworks)"],
      ["accounts/fireworks/models/glm-5p3-flash", "GLM 5.3 Flash (Fireworks)"],
    ]) {
      expect(searchModelCatalog(MODEL_CATALOG, id)[0]).toMatchObject({ id, name })
    }
  })

  it("finds Gemini 3.8 Flash in direct and OpenRouter catalogs without overwriting custom prices", () => {
    for (const [id, sourceNames] of [
      ["gemini-3.8-flash", ["Google Gemini"]],
      ["google/gemini-3.8-flash", ["OpenRouter", "TrustedRouter"]],
    ] as const) {
      const entry = searchModelCatalog(MODEL_CATALOG, id)[0]
      expect(entry).toMatchObject({
        id,
        sourceNames,
        inputTypes: ["text", "image"],
        contextWindow: 1_048_576,
        maxTokens: 65_536,
        reasoning: true,
      })
      const current = model("custom", { costInput: 2, costOutput: 8 })
      const selected = applyModelCatalogMetadata(current, entry)
      expect(selected).toMatchObject({ id, costInput: 2, costOutput: 8 })
      expect(getModelCatalogPricing(entry, "USD")).toMatchObject({
        costInput: 0.75,
        costOutput: 3.75,
      })
    }
  })

  it("keeps provider-specific capability variants and ignores placeholders", () => {
    const catalog = buildModelCatalog([
      template("direct", "Direct", [
        model("alpha", { name: "Alpha", contextWindow: 200_000, costInput: 1 }),
        model("your-model-id"),
      ]),
      template("relay", "Relay", [
        model("alpha", { name: "Relay Alpha", contextWindow: 64_000, costInput: 2 }),
      ]),
      template("mirror", "Mirror", [
        model("alpha", { name: "Mirror Alpha", contextWindow: 200_000, costInput: 3 }),
      ]),
    ])

    expect(catalog).toHaveLength(2)
    expect(catalog.find((entry) => entry.contextWindow === 200_000)).toMatchObject({
      id: "alpha",
      name: "Alpha",
      contextWindow: 200_000,
      sourceNames: ["Direct", "Mirror"],
    })
    expect(catalog.find((entry) => entry.contextWindow === 200_000)?.pricing).toHaveLength(2)
    expect(catalog.find((entry) => entry.contextWindow === 64_000)).toMatchObject({
      id: "alpha",
      name: "Relay Alpha",
      sourceNames: ["Relay"],
    })
  })

  it("searches IDs, display names, and Provider names with exact IDs first", () => {
    const catalog = buildModelCatalog([
      template("anthropic", "Anthropic", [
        model("claude-sonnet-5", { name: "Claude Sonnet 5" }),
        model("claude-sonnet-5-fast", { name: "Claude Sonnet 5 Fast" }),
      ]),
      template("gateway", "Special Gateway", [model("vendor/other-model")]),
    ])

    expect(searchModelCatalog(catalog, "claude sonnet").map((entry) => entry.id)).toEqual([
      "claude-sonnet-5",
      "claude-sonnet-5-fast",
    ])
    expect(searchModelCatalog(catalog, "claude-sonnet-5")[0].id).toBe("claude-sonnet-5")
    expect(searchModelCatalog(catalog, "claudesonnet5")[0].id).toBe("claude-sonnet-5")
    expect(searchModelCatalog(catalog, "special")[0].id).toBe("vendor/other-model")
  })

  it("searches identifiers and provider names independently of the browser locale", () => {
    const localeLowerCase = String.prototype.toLocaleLowerCase
    const turkishLocale = vi
      .spyOn(String.prototype, "toLocaleLowerCase")
      .mockImplementation(function (this: string) {
        return localeLowerCase.call(this, "tr")
      })

    try {
      const catalog = buildModelCatalog([
        template("openai", "OpenAI", [model("GPT-MINI", { name: "GPT Mini" })]),
      ])
      expect(searchModelCatalog(catalog, "openai")).toEqual(catalog)
      expect(searchModelCatalog(catalog, "gpt-mini")).toEqual(catalog)
      expect(searchModelCatalog(catalog, "GPTMINI")).toEqual(catalog)
    } finally {
      turkishLocale.mockRestore()
    }
  })

  it("fills capabilities while pricing remains an explicit, currency-safe choice", () => {
    const current = model("", {
      name: "",
      costInput: 9,
      costOutput: 18,
    })
    const [entry] = buildModelCatalog([
      template(
        "source",
        "Source",
        [
          model("alpha", {
            name: "Alpha",
            inputTypes: ["text", "image"],
            contextWindow: 1_000_000,
            maxTokens: 64_000,
            reasoning: true,
            costInput: 1,
            costOutput: 3,
          }),
        ],
        "USD",
      ),
    ])

    const withMetadata = applyModelCatalogMetadata(current, entry)
    expect(withMetadata).toMatchObject({
      id: "alpha",
      name: "Alpha",
      inputTypes: ["text", "image"],
      contextWindow: 1_000_000,
      maxTokens: 64_000,
      reasoning: true,
      costInput: 9,
      costOutput: 18,
    })

    expect(getModelCatalogPricing(entry, "CNY")).toBeNull()
    const pricing = getModelCatalogPricing(entry, "USD")
    expect(pricing).not.toBeNull()
    expect(applyModelCatalogPricing(withMetadata, pricing!)).toMatchObject({
      costInput: 1,
      costOutput: 3,
    })
  })
})
