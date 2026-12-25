import { describe, expect, test } from "vitest"
import { answerMarkdown, answerParts, readableAnswer } from "./response"
import { evaluateExpression, parseWidget, sampleCalculator } from "./widgets"

const checklist = {
  v: 1,
  type: "checklist",
  title: "Prepare",
  summary: "Check the draft.",
  items: ["Read draft"],
}
const fence = (widget: unknown) => ["```hope-ui", JSON.stringify(widget), "```", ""].join("\n")

describe("inline answer framing", () => {
  test("delivers a closed widget while later prose is still streaming", () => {
    const prefix = "Start here.\n\n" + fence(checklist)
    const parts = answerParts(prefix + "Next", true)
    expect(parts.map(({ kind }) => kind)).toEqual(["markdown", "widget", "markdown"])
    expect(parts[1]).toMatchObject({ complete: true, payload: JSON.stringify(checklist) + "\n" })
    expect(answerParts(prefix + "Next step.", true)[1]).toEqual(parts[1])
  })

  test("holds partial delimiters and a trailing, unconfirmed closing line", () => {
    expect(answerParts("Start\n```hope-u", true)).toEqual([
      { kind: "markdown", offset: 0, text: "Start\n" },
    ])
    expect(answerParts(fence(checklist).trimEnd(), true)[0].kind).toBe("pending")
    expect(answerParts(fence(checklist).trimEnd())[0]).toMatchObject({
      kind: "widget",
      complete: true,
    })
    const interrupted = fence(checklist).split("\n").slice(0, 2).join("\n")
    expect(answerParts(interrupted)[0]).toMatchObject({ kind: "widget", complete: false })
    expect(readableAnswer(interrupted)).toBe("Check the draft.\n\n")
  })

  test("keeps protocol examples inside ordinary code and hides widget data from URL previews", () => {
    const sample = "````markdown\n" + fence(checklist) + "````\n"
    expect(answerParts(sample)).toEqual([{ kind: "markdown", offset: 0, text: sample }])
    const message =
      sample +
      fence({ ...checklist, summary: "Use example data at https://example.com." }) +
      "Done."
    expect(answerMarkdown(message)).toBe(sample + "\nDone.")
    expect(readableAnswer(message)).toBe(
      sample + "Use example data at https://example.com.\n\nDone.",
    )
  })
})

describe("widget validation", () => {
  test("validates a table alias against the comparison schema", () => {
    const table = {
      v: 1,
      type: "table",
      title: "Workshop options",
      summary: "Compare prices and durations.",
      columns: ["Option", "Price"],
      rows: [["A", 120], ["B", 90]],
    }
    expect(parseWidget(JSON.stringify(table)).widget).toMatchObject({
      type: "comparison",
      columns: table.columns,
      rows: table.rows,
    })
    expect(parseWidget(JSON.stringify({ ...table, rows: [["A"]] })).widget).toBeNull()
  })

  test("normalizes chart series objects to labels and validates their values", () => {
    const chart = {
      v: 1,
      type: "chart",
      title: "Workshop costs",
      summary: "Compare the total and per-student costs.",
      style: "line",
      series: [{ label: "Total" }, { label: "Per student" }],
      rows: [{ label: "5 students", values: [110, 12] }],
    }
    expect(parseWidget(JSON.stringify(chart)).widget).toMatchObject({
      type: "chart",
      series: ["Total", "Per student"],
      rows: chart.rows,
    })
    expect(parseWidget(JSON.stringify({ ...chart, series: [{ label: 10 }] })).widget).toBeNull()
  })

  test("keeps text fallback for unknown revisions and bounds nested content", () => {
    expect(parseWidget(JSON.stringify({ ...checklist, v: 2 }))).toEqual({
      widget: null,
      summary: "Check the draft.",
    })
    const group = {
      v: 1,
      type: "group",
      title: "Prepare together",
      summary: "Shared steps",
      layout: "grid",
      widgets: [checklist, checklist],
    }
    expect(parseWidget(JSON.stringify(group)).widget?.type).toBe("group")
    expect(parseWidget(JSON.stringify({ ...group, widgets: [checklist, group] })).widget).toBeNull()
    expect(
      parseWidget(JSON.stringify({ ...checklist, items: Array(21).fill("Step") })).widget,
    ).toBeNull()
  })

  test("evaluates slider values and samples a plot through validated arithmetic", () => {
    const calculator = {
      v: 1,
      type: "calculator",
      title: "Total",
      summary: "Explore the total.",
      inputs: [
        { id: "quantity", label: "Quantity", min: 1, max: 5, step: 1, initial: 2 },
        { id: "price", label: "Price", min: 1, max: 20, step: 1, initial: 3 },
      ],
      outputs: [{ label: "Total", expr: ["*", "quantity", "price"] }],
      plot: {
        input: "quantity",
        label: "Total by quantity",
        series: [{ label: "USD", expr: ["*", "quantity", "price"] }],
      },
    }
    const { widget } = parseWidget(JSON.stringify(calculator))
    if (widget?.type !== "calculator") throw new Error("Expected a validated calculator")
    const values = new Map([
      ["quantity", 2],
      ["price", 10],
    ])
    expect(evaluateExpression(widget.outputs[0].expr, values)).toBe(20)
    expect(sampleCalculator(widget, values, String)?.rows.map((row) => row.values[0])).toEqual([
      10, 20, 30, 40, 50,
    ])
    expect(
      parseWidget(
        JSON.stringify({
          ...calculator,
          outputs: [{ label: "Invalid", expr: ["call", "price", 2] }],
        }),
      ).widget,
    ).toBeNull()
  })
})
