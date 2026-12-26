import { lazy, Suspense, useEffect, useId, useState } from "react"
import { ArrowDown, ArrowDownUp, ArrowUp, Check } from "lucide-react"
import { useTranslation } from "react-i18next"
import { Button } from "@/components/ui/button"
import { DeferredNumberInput } from "@/components/ui/deferred-number-input"
import { Progress } from "@/components/ui/progress"
import { SearchInput } from "@/components/ui/search-input"
import { Slider } from "@/components/ui/slider"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { cn } from "@/lib/utils"
import {
  evaluateExpression,
  sampleCalculator,
  type AnswerWidget,
  type CalculatorWidget,
  type ChecklistWidget,
  type ComparisonWidget,
  type ExplorerWidget,
  type QuizWidget,
  type SingleWidget,
} from "./widgets"

const ChartView = lazy(() => import("./ChartView"))

function Comparison({ widget }: { widget: ComparisonWidget }) {
  const { t, i18n } = useTranslation()
  const [query, setQuery] = useState("")
  const [sort, setSort] = useState<{ column: number; descending: boolean }>()
  const needle = query.trim().toLocaleLowerCase(i18n.language)
  const rows = widget.rows
    .map((cells, id) => ({ cells, id }))
    .filter(({ cells }) =>
      cells.some((cell) => String(cell).toLocaleLowerCase(i18n.language).includes(needle)),
    )
  if (sort) {
    const { column, descending } = sort
    const collator = new Intl.Collator(i18n.language, { numeric: true, sensitivity: "base" })
    rows.sort((a, b) => {
      const left = a.cells[column]
      const right = b.cells[column]
      const difference =
        typeof left === "number" && typeof right === "number"
          ? left - right
          : collator.compare(String(left), String(right))
      return descending ? -difference : difference
    })
  }

  return (
    <div className="space-y-2">
      <SearchInput
        aria-label={t("chat.intelligentUi.filter")}
        placeholder={t("chat.intelligentUi.filter")}
        value={query}
        onChange={(event) => setQuery(event.currentTarget.value)}
        className="max-w-xs"
      />
      <div className="overflow-x-auto" tabIndex={0} role="region" aria-label={widget.title}>
        <table className="w-full text-start text-sm">
          <thead>
            <tr className="border-b border-border">
              {widget.columns.map((label, column) => {
                const active = sort?.column === column
                const Icon = active ? (sort.descending ? ArrowDown : ArrowUp) : ArrowDownUp
                return (
                  <th
                    key={column}
                    scope="col"
                    aria-sort={active ? (sort.descending ? "descending" : "ascending") : undefined}
                    className="text-start"
                  >
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      className="h-auto min-h-8 whitespace-normal px-2 py-1 text-start"
                      onClick={() => setSort({ column, descending: active && !sort.descending })}
                    >
                      {label}
                      <Icon className="size-3 shrink-0 opacity-60" aria-hidden />
                    </Button>
                  </th>
                )
              })}
            </tr>
          </thead>
          <tbody>
            {rows.map(({ id, cells }) => (
              <tr key={id} className="border-b border-border last:border-b-0">
                {cells.map((cell, column) => (
                  <td key={column} className="px-2 py-2 align-top break-words tabular-nums">
                    {cell}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {rows.length === 0 && (
        <p role="status" className="text-sm text-muted-foreground">
          {t("chat.intelligentUi.noMatches")}
        </p>
      )}
    </div>
  )
}

function Calculator({ widget }: { widget: CalculatorWidget }) {
  const { i18n } = useTranslation()
  const labelId = useId()
  const [values, setValues] = useState(
    () => new Map(widget.inputs.map((input) => [input.id, input.initial])),
  )
  const format = new Intl.NumberFormat(i18n.language, { maximumSignificantDigits: 12 })
  const plot = widget.plot ? sampleCalculator(widget, values, format.format) : null
  const update = (id: string, value: number) =>
    setValues((current) => new Map(current).set(id, value))

  return (
    <div className="grid gap-3">
      <div className="grid gap-3">
        {widget.inputs.map((input) => {
          const { id, label, min, max, step } = input
          const value = values.get(id) ?? input.initial
          const inputId = [labelId, id].join("-")
          return (
            <div
              key={id}
              className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-1.5"
            >
              <label htmlFor={inputId} className="text-sm font-medium break-words">
                {label}
              </label>
              <DeferredNumberInput
                id={inputId}
                min={min}
                max={max}
                step={step}
                value={value}
                integer={false}
                className="w-24 tabular-nums"
                onValueCommit={(next) => update(id, next)}
              />
              <Slider
                thumbLabel={label}
                value={[value]}
                min={min}
                max={max}
                step={step}
                className="col-span-2 min-h-7"
                onValueChange={([next]) => update(id, next)}
              />
            </div>
          )
        })}
      </div>
      <dl className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,10rem),1fr))] gap-2">
        {widget.outputs.map(({ label, unit, expr }, index) => {
          const value = evaluateExpression(expr, values)
          return (
            <div key={index} className="min-w-0 rounded-md bg-muted/70 px-3 py-2">
              <dt className="text-sm text-muted-foreground break-words">{label}</dt>
              <dd className="font-semibold break-words tabular-nums">
                <output>{Number.isFinite(value) ? format.format(value) : "—"}</output>
                {unit && Number.isFinite(value) && (
                  <span className="ms-1 text-xs font-normal">{unit}</span>
                )}
              </dd>
            </div>
          )
        })}
      </dl>
      {plot && (
        <Suspense fallback={<p className="text-muted-foreground">{widget.summary}</p>}>
          <p className="font-medium">{plot.title}</p>
          <ChartView widget={plot} />
        </Suspense>
      )}
    </div>
  )
}

function storedChecklistMask(key: string | undefined, limit: number): number {
  if (!key) return 0
  try {
    const stored = Number(window.sessionStorage.getItem(key))
    return Number.isInteger(stored) && stored >= 0 && stored < limit ? stored : 0
  } catch {
    return 0
  }
}

function Checklist({ widget, storageKey }: { widget: ChecklistWidget; storageKey?: string }) {
  const { t, i18n } = useTranslation()
  const [selection, setSelection] = useState<number>()
  const checked = selection ?? storedChecklistMask(storageKey, 2 ** widget.items.length)
  const done = widget.items.filter((_, index) => checked & (1 << index)).length
  const count = new Intl.NumberFormat(i18n.language)

  useEffect(() => {
    if (!storageKey || selection === undefined) return
    try {
      if (selection) window.sessionStorage.setItem(storageKey, String(selection))
      else window.sessionStorage.removeItem(storageKey)
    } catch {
      // The checklist remains usable when browser storage is unavailable.
    }
  }, [selection, storageKey])

  return (
    <div className="space-y-2">
      <div className="flex items-center gap-3">
        <Progress
          value={(100 * done) / widget.items.length}
          label={t("chat.intelligentUi.progress")}
          className="flex-1"
        />
        <span aria-hidden className="text-xs text-muted-foreground tabular-nums">
          {count.format(done)} / {count.format(widget.items.length)}
        </span>
      </div>
      <ul className="space-y-0.5">
        {widget.items.map((item, index) => {
          const marked = Boolean(checked & (1 << index))
          return (
            <li key={index}>
              <Button
                type="button"
                variant="ghost"
                role="checkbox"
                aria-checked={marked}
                onClick={() => setSelection((current) => (current ?? checked) ^ (1 << index))}
                className="h-auto min-h-9 w-full justify-start gap-2 whitespace-normal px-2 py-1.5 text-start"
              >
                <span
                  aria-hidden
                  className={cn(
                    "grid size-4 shrink-0 place-items-center rounded-sm border border-input",
                    marked && "border-transparent bg-primary text-primary-foreground",
                  )}
                >
                  {marked && <Check className="size-3" />}
                </span>
                <span
                  className={cn(
                    "min-w-0 break-words",
                    marked && "text-muted-foreground line-through",
                  )}
                >
                  {item}
                </span>
              </Button>
            </li>
          )
        })}
      </ul>
    </div>
  )
}

function Quiz({ widget }: { widget: QuizWidget }) {
  const { t } = useTranslation()
  const groupId = useId()
  const [answers, setAnswers] = useState<Record<number, number>>({})
  return (
    <div className="grid gap-4">
      {widget.questions.map((question, questionIndex) => {
        const answer = answers[questionIndex]
        const promptId = [groupId, questionIndex].join("-")
        return (
          <div key={questionIndex} role="group" aria-labelledby={promptId} className="grid gap-2">
            <p id={promptId} className="font-medium break-words">
              {question.prompt}
            </p>
            <div className="grid gap-1.5">
              {question.options.map((option, index) => (
                <Button
                  type="button"
                  key={index}
                  variant={answer === index ? "secondary" : "ghost"}
                  aria-pressed={answer === index}
                  className="h-auto min-h-9 justify-start whitespace-normal px-3 py-1.5 text-start"
                  onClick={() =>
                    setAnswers((previous) => ({ ...previous, [questionIndex]: index }))
                  }
                >
                  <span className="min-w-0 break-words">{option}</span>
                </Button>
              ))}
            </div>
            {answer !== undefined && (
              <div className="rounded-md bg-muted px-3 py-2 text-sm break-words" role="status">
                <p className="font-medium">
                  {t(
                    answer === question.correct
                      ? "chat.intelligentUi.correct"
                      : "chat.intelligentUi.tryAgain",
                  )}
                </p>
                <p>{question.explanation}</p>
              </div>
            )}
          </div>
        )
      })}
    </div>
  )
}

function Explorer({ widget }: { widget: ExplorerWidget }) {
  return (
    <Tabs defaultValue="0" className="min-w-0 space-y-3">
      <div className="overflow-x-auto">
        <TabsList aria-label={widget.title} className="h-auto max-w-full flex-wrap justify-start">
          {widget.options.map((option, index) => (
            <TabsTrigger key={index} value={String(index)} className="whitespace-normal">
              {option.label}
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      {widget.options.map((option, index) => (
        <TabsContent key={index} value={String(index)} className="space-y-2">
          <p className="whitespace-pre-wrap break-words">{option.text}</p>
          {option.steps && (
            <ol className="ms-5 list-decimal space-y-1 marker:text-muted-foreground">
              {option.steps.map((step, stepIndex) => (
                <li key={stepIndex} className="ps-1 break-words">
                  {step}
                </li>
              ))}
            </ol>
          )}
        </TabsContent>
      ))}
    </Tabs>
  )
}

function WidgetContent({ widget, storageKey }: { widget: SingleWidget; storageKey?: string }) {
  switch (widget.type) {
    case "comparison":
      return <Comparison widget={widget} />
    case "calculator":
      return <Calculator widget={widget} />
    case "checklist":
      return <Checklist widget={widget} storageKey={storageKey} />
    case "quiz":
      return <Quiz widget={widget} />
    case "explorer":
      return <Explorer widget={widget} />
    case "chart":
      return (
        <Suspense fallback={<p className="text-muted-foreground">{widget.summary}</p>}>
          <ChartView widget={widget} />
        </Suspense>
      )
  }
}

export function InlineWidget({
  widget,
  storageKey,
}: {
  widget: AnswerWidget
  storageKey?: string
}) {
  const titleId = useId()
  return (
    <section
      aria-labelledby={titleId}
      data-inline-answer-widget=""
      className="@container min-w-0 space-y-3 rounded-xl border border-border bg-card px-3 py-3 text-sm text-card-foreground sm:px-4"
    >
      <h3 id={titleId} className="text-base leading-snug font-semibold break-words">
        {widget.title}
      </h3>
      {widget.type === "group" ? (
        <div className={cn("grid min-w-0 gap-3", widget.layout === "grid" && "@lg:grid-cols-2")}>
          {widget.widgets.map((child, index) => (
            <InlineWidget
              key={index}
              widget={child}
              storageKey={storageKey ? [storageKey, index].join(":") : undefined}
            />
          ))}
        </div>
      ) : (
        <WidgetContent widget={widget} storageKey={storageKey} />
      )}
    </section>
  )
}
