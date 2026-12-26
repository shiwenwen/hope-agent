export const INTELLIGENT_UI_VERSION = 1

type Cell = string | number
export type ArithmeticOperator = "+" | "-" | "*" | "/" | "^" | "min" | "max"
export type Expression = number | string | [ArithmeticOperator, Expression, Expression]

type WidgetHeading = { title: string; summary: string }
export type ComparisonWidget = WidgetHeading & {
  type: "comparison"
  columns: string[]
  rows: Cell[][]
}
export type ChartWidget = WidgetHeading & {
  type: "chart"
  style: "bar" | "line" | "pie" | "scatter"
  series: string[]
  rows: { label: string; x?: number; values: number[] }[]
  xLabel?: string
  yLabel?: string
}
export type CalculatorWidget = WidgetHeading & {
  type: "calculator"
  inputs: { id: string; label: string; min: number; max: number; step: number; initial: number }[]
  outputs: { label: string; unit?: string; expr: Expression }[]
  plot?: { input: string; label: string; series: { label: string; expr: Expression }[] }
}
export type ChecklistWidget = WidgetHeading & { type: "checklist"; items: string[] }
export type QuizWidget = WidgetHeading & {
  type: "quiz"
  questions: { prompt: string; options: string[]; correct: number; explanation: string }[]
}
export type ExplorerWidget = WidgetHeading & {
  type: "explorer"
  options: { label: string; text: string; steps?: string[] }[]
}
export type SingleWidget =
  | ComparisonWidget
  | ChartWidget
  | CalculatorWidget
  | ChecklistWidget
  | QuizWidget
  | ExplorerWidget
export type AnswerWidget =
  | SingleWidget
  | (WidgetHeading & { type: "group"; layout: "stack" | "grid"; widgets: SingleWidget[] })

export const MAX_WIDGET_PAYLOAD_LENGTH = 24_576
const OPERATORS = new Set<unknown>(["+", "-", "*", "/", "^", "min", "max"])

function record(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function text(value: unknown, limit = 160): string | null {
  return typeof value === "string" && value.length <= limit && value.trim() ? value.trim() : null
}

function finite(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && Math.abs(value) <= 1e12
}

function list<T>(
  value: unknown,
  min: number,
  max: number,
  parse: (item: unknown) => T | null,
): T[] | null {
  if (!Array.isArray(value) || value.length < min || value.length > max) return null
  const result: T[] = []
  for (const item of value) {
    const parsed = parse(item)
    if (parsed === null) return null
    result.push(parsed)
  }
  return result
}

function labels(value: unknown, min: number, max: number): string[] | null {
  return list(value, min, max, (item) => text(item))
}

function heading(value: Record<string, unknown>): WidgetHeading | null {
  const title = text(value.title)
  const summary = text(value.summary, 1_200)
  return value.v === INTELLIGENT_UI_VERSION && title && summary ? { title, summary } : null
}

function comparison(value: Record<string, unknown>, base: WidgetHeading): ComparisonWidget | null {
  const columns = labels(value.columns, 2, 8)
  if (!columns) return null
  const rows = list(value.rows, 1, 40, (row) =>
    list<Cell>(row, columns.length, columns.length, (cell) =>
      finite(cell) ? cell : text(cell, 400),
    ),
  )
  return rows ? { ...base, type: "comparison", columns, rows } : null
}

function chart(value: Record<string, unknown>, base: WidgetHeading): ChartWidget | null {
  const style = value.style
  if (style !== "line" && style !== "bar" && style !== "pie" && style !== "scatter") return null
  const series = list(value.series, 1, style === "pie" ? 1 : 4, (item) =>
    text(record(item)?.label ?? item),
  )
  if (!series || new Set(series).size !== series.length) return null
  const rows = list(value.rows, 1, 60, (item) => {
    const row = record(item)
    if (!row) return null
    const label = text(row.label)
    const values = list(row.values, series.length, series.length, (entry) =>
      finite(entry) && (style !== "pie" || entry >= 0) ? entry : null,
    )
    const x = finite(row.x) ? row.x : undefined
    if (!label || !values || (style === "scatter" && x === undefined)) return null
    return { label, values, x }
  })
  if (!rows || (style === "pie" && !rows.some((row) => row.values[0] > 0))) return null
  return {
    ...base,
    type: "chart",
    style,
    series,
    rows,
    xLabel: text(value.xLabel) ?? undefined,
    yLabel: text(value.yLabel) ?? undefined,
  }
}

function arithmetic(value: unknown, ids: ReadonlySet<string>, depth = 0): Expression | null {
  if (finite(value)) return value
  if (typeof value === "string" && ids.has(value)) return value
  if (depth >= 7 || !Array.isArray(value) || value.length !== 3 || !OPERATORS.has(value[0])) {
    return null
  }
  const left = arithmetic(value[1], ids, depth + 1)
  const right = arithmetic(value[2], ids, depth + 1)
  return left === null || right === null ? null : [value[0] as ArithmeticOperator, left, right]
}

function calculator(value: Record<string, unknown>, base: WidgetHeading): CalculatorWidget | null {
  const inputs = list(value.inputs, 1, 6, (item) => {
    const input = record(item)
    if (!input) return null
    const { id, min, max, initial, step } = input
    const label = text(input.label)
    if (
      typeof id !== "string" ||
      !/^[A-Za-z][A-Za-z0-9_]{0,31}$/.test(id) ||
      !label ||
      !finite(min) ||
      !finite(max) ||
      !finite(step) ||
      !finite(initial) ||
      min >= max ||
      step <= 0 ||
      step > max - min ||
      (max - min) / step > 1e7 ||
      initial < min ||
      initial > max
    )
      return null
    return { id, label, min, max, initial, step }
  })
  if (!inputs) return null
  const ids = new Set(inputs.map((input) => input.id))
  if (ids.size !== inputs.length) return null
  const outputs = list(value.outputs, 1, 6, (item) => {
    const output = record(item)
    if (!output) return null
    const label = text(output.label)
    const expr = arithmetic(output.expr, ids)
    return label && expr !== null ? { label, expr, unit: text(output.unit, 32) ?? undefined } : null
  })
  if (!outputs) return null
  if (value.plot === undefined) return { ...base, type: "calculator", inputs, outputs }
  const plot = record(value.plot)
  if (!plot || typeof plot.input !== "string" || !ids.has(plot.input)) return null
  const label = text(plot.label)
  const series = list(plot.series, 1, 4, (item) => {
    const line = record(item)
    if (!line) return null
    const name = text(line.label)
    const expr = arithmetic(line.expr, ids)
    return name && expr !== null ? { label: name, expr } : null
  })
  if (!label || !series || new Set(series.map((line) => line.label)).size !== series.length)
    return null
  return {
    ...base,
    type: "calculator",
    inputs,
    outputs,
    plot: { input: plot.input, label, series },
  }
}

function quiz(value: Record<string, unknown>, base: WidgetHeading): QuizWidget | null {
  const questions = list(value.questions, 1, 8, (item) => {
    const question = record(item)
    if (!question) return null
    const prompt = text(question.prompt, 400)
    const options = labels(question.options, 2, 6)
    const explanation = text(question.explanation, 1_200)
    const correct = question.correct
    if (
      !prompt ||
      !options ||
      new Set(options).size !== options.length ||
      !explanation ||
      typeof correct !== "number" ||
      !Number.isInteger(correct) ||
      correct < 0 ||
      correct >= options.length
    )
      return null
    return { prompt, options, correct, explanation }
  })
  return questions ? { ...base, type: "quiz", questions } : null
}

function explorer(value: Record<string, unknown>, base: WidgetHeading): ExplorerWidget | null {
  const options = list(value.options, 2, 8, (item) => {
    const option = record(item)
    if (!option) return null
    const label = text(option.label, 80)
    const description = text(option.text, 1_600)
    const steps = option.steps === undefined ? undefined : labels(option.steps, 1, 10)
    return label && description && steps !== null ? { label, text: description, steps } : null
  })
  return options ? { ...base, type: "explorer", options } : null
}

function singleWidget(value: unknown): SingleWidget | null {
  const input = record(value)
  const base = input && heading(input)
  if (!input || !base) return null
  switch (input.type) {
    case "comparison":
    case "table":
      return comparison(input, base)
    case "chart":
      return chart(input, base)
    case "calculator":
      return calculator(input, base)
    case "quiz":
      return quiz(input, base)
    case "explorer":
      return explorer(input, base)
    case "checklist": {
      const items = labels(input.items, 1, 20)
      return items ? { ...base, type: "checklist", items } : null
    }
    default:
      return null
  }
}

export function parseWidget(payload: string): {
  widget: AnswerWidget | null
  summary: string | null
} {
  if (payload.length > MAX_WIDGET_PAYLOAD_LENGTH) return { widget: null, summary: null }
  let input: Record<string, unknown> | null
  try {
    input = record(JSON.parse(payload) as unknown)
  } catch {
    return { widget: null, summary: null }
  }
  if (!input) return { widget: null, summary: null }
  const summary = text(input.summary, 1_200)
  if (input.type === "group") {
    const base = heading(input)
    const { layout } = input
    const widgets = list(input.widgets, 2, 4, singleWidget)
    const widget: AnswerWidget | null =
      base && widgets && (layout === "stack" || layout === "grid")
        ? { ...base, type: "group", layout, widgets }
        : null
    return { widget, summary }
  }
  return { widget: singleWidget(input), summary }
}

const operations: Record<ArithmeticOperator, (left: number, right: number) => number> = {
  "+": (left, right) => left + right,
  "-": (left, right) => left - right,
  "*": (left, right) => left * right,
  "/": (left, right) => left / right,
  "^": (left, right) => left ** right,
  min: Math.min,
  max: Math.max,
}

export function evaluateExpression(expr: Expression, values: ReadonlyMap<string, number>): number {
  if (typeof expr === "number") return expr
  if (typeof expr === "string") return values.get(expr) ?? NaN
  const [operator, left, right] = expr
  return operations[operator](evaluateExpression(left, values), evaluateExpression(right, values))
}

export function sampleCalculator(
  widget: CalculatorWidget,
  values: ReadonlyMap<string, number>,
  format: (value: number) => string,
): ChartWidget | null {
  const plot = widget.plot
  const input = widget.inputs.find(({ id }) => id === plot?.input)
  if (!plot || !input) return null
  const { min, max, step } = input
  const count = Math.min(24, Math.floor((max - min) / step)) + 1
  const sampleValues = new Map(values)
  const rows = []
  for (let index = 0; index < count; index++) {
    const x = min + (index * (max - min)) / (count - 1)
    sampleValues.set(input.id, x)
    const results = plot.series.map(({ expr }) => evaluateExpression(expr, sampleValues))
    if (results.every(Number.isFinite)) rows.push({ label: format(x), values: results })
  }
  return rows.length >= 2
    ? {
        type: "chart",
        style: "line",
        title: plot.label,
        summary: widget.summary,
        xLabel: input.label,
        series: plot.series.map(({ label }) => label),
        rows,
      }
    : null
}
