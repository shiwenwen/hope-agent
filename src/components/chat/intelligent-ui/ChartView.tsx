import { useState, type ReactElement } from "react"
import { useTranslation } from "react-i18next"
import {
  Bar,
  CartesianGrid,
  Cell,
  ComposedChart,
  Line,
  Pie,
  PieChart,
  ResponsiveContainer,
  Scatter,
  ScatterChart,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts"
import { TogglePills } from "@/components/ui/toggle-pills"
import type { ChartWidget } from "./widgets"

const COLORS = [
  "oklch(0.61 0.17 255)",
  "oklch(0.64 0.15 165)",
  "oklch(0.69 0.16 55)",
  "oklch(0.62 0.19 319)",
]
const AXIS = { fill: "var(--color-muted-foreground)", fontSize: 11 }
const TOOLTIP = {
  backgroundColor: "var(--color-popover)",
  borderColor: "var(--color-border)",
  color: "var(--color-popover-foreground)",
  borderRadius: "0.5rem",
}

function seriesKey(index: number) {
  return "series" + index
}

function Graph({ widget, visible }: { widget: ChartWidget; visible: ReadonlySet<number> }) {
  const { rows, style, series, xLabel, yLabel } = widget
  let chart: ReactElement
  if (style === "pie") {
    const data = rows.map(({ label, values }) => ({ name: label, value: values[0] }))
    chart = (
      <PieChart accessibilityLayer>
        <Tooltip contentStyle={TOOLTIP} />
        <Pie data={data} dataKey="value" nameKey="name" outerRadius="86%" isAnimationActive={false}>
          {data.map((_, index) => (
            <Cell key={index} fill={COLORS[index % COLORS.length]} />
          ))}
        </Pie>
      </PieChart>
    )
  } else if (style === "scatter") {
    chart = (
      <ScatterChart accessibilityLayer margin={{ top: 12, right: 12, bottom: 6 }}>
        <CartesianGrid stroke="var(--color-border)" strokeDasharray="3 3" />
        <XAxis type="number" dataKey="x" name={xLabel} tick={AXIS} />
        <YAxis type="number" dataKey="y" name={yLabel} tick={AXIS} />
        <Tooltip contentStyle={TOOLTIP} />
        {series.map(
          (name, index) =>
            visible.has(index) && (
              <Scatter
                key={index}
                name={name}
                data={rows.map((row) => ({ x: row.x, y: row.values[index], label: row.label }))}
                fill={COLORS[index]}
                isAnimationActive={false}
              />
            ),
        )}
      </ScatterChart>
    )
  } else {
    const data = rows.map((row) =>
      Object.assign(
        { label: row.label },
        Object.fromEntries(row.values.map((value, index) => [seriesKey(index), value])),
      ),
    )
    chart = (
      <ComposedChart
        accessibilityLayer
        data={data}
        margin={{ top: 12, right: 12, bottom: 6 }}
      >
        <CartesianGrid vertical={false} stroke="var(--color-border)" strokeDasharray="3 3" />
        <XAxis dataKey="label" tick={AXIS} minTickGap={16} />
        <YAxis tick={AXIS} width="auto" />
        <Tooltip contentStyle={TOOLTIP} cursor={{ fill: "var(--color-muted)" }} />
        {series.map((name, index) => {
          if (!visible.has(index)) return null
          return style === "bar" ? (
            <Bar
              key={index}
              dataKey={seriesKey(index)}
              name={name}
              fill={COLORS[index]}
              isAnimationActive={false}
            />
          ) : (
            <Line
              key={index}
              dataKey={seriesKey(index)}
              name={name}
              stroke={COLORS[index]}
              strokeWidth={2}
              isAnimationActive={false}
            />
          )
        })}
      </ComposedChart>
    )
  }
  return (
    <ResponsiveContainer width="100%" height={220} minWidth={0}>
      {chart}
    </ResponsiveContainer>
  )
}

export default function ChartView({ widget }: { widget: ChartWidget }) {
  const { t } = useTranslation()
  const [visible, setVisible] = useState(() => new Set(widget.series.map((_, index) => index)))
  const options = widget.series.map((name, value) => ({
    value,
    label: name,
    icon: (
      <span
        aria-hidden
        className="size-2 rounded-full"
        style={{ backgroundColor: COLORS[value] }}
      />
    ),
    disabled: visible.size === 1 && visible.has(value),
  }))
  const toggle = (index: number) =>
    setVisible((current) => {
      const next = new Set(current)
      if (!next.delete(index)) next.add(index)
      return next.size ? next : current
    })
  return (
    <div className="min-w-0 space-y-2">
      {widget.yLabel && <p className="text-xs text-muted-foreground">{widget.yLabel}</p>}
      {widget.series.length > 1 && (
        <TogglePills
          values={visible}
          options={options}
          onToggle={toggle}
          ariaLabel={t("chat.intelligentUi.series")}
        />
      )}
      <Graph widget={widget} visible={visible} />
      {widget.style !== "pie" && widget.xLabel && (
        <p className="text-center text-xs break-words text-muted-foreground">{widget.xLabel}</p>
      )}
      <details>
        <summary className="cursor-pointer text-sm text-muted-foreground">
          {t("chat.intelligentUi.chartData")}
        </summary>
        <div className="mt-2 overflow-x-auto">
          <table className="w-full text-start text-sm tabular-nums">
            <caption className="sr-only">{widget.title}</caption>
            <thead>
              <tr className="border-b border-border">
                <th scope="col" className="px-2 py-1 text-start">
                  {t("chat.intelligentUi.category")}
                </th>
                {widget.style === "scatter" && (
                  <th className="px-2 py-1 text-start" scope="col">
                    {widget.xLabel ?? "X"}
                  </th>
                )}
                {widget.series.map((name) => (
                  <th key={name} scope="col" className="px-2 py-1 text-start">
                    {name}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {widget.rows.map((row, index) => (
                <tr key={index} className="border-b border-border last:border-b-0">
                  <th scope="row" className="px-2 py-1 text-start font-normal">
                    {row.label}
                  </th>
                  {widget.style === "scatter" && <td className="px-2 py-1">{row.x}</td>}
                  {row.values.map((value, seriesIndex) => (
                    <td key={seriesIndex} className="px-2 py-1">
                      {value}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>
    </div>
  )
}
