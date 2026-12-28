import type {
  CronSchedule,
  CronFrequency,
  CronDeliveryTarget,
  CronPayloadType,
  CronJob,
} from "./CronJobForm.types"

const LOOP_TITLE_PREFIX = /^\s*\[Loop\]\s*/i

/**
 * Remove the legacy internal title prefix only after the structured payload
 * discriminator has established that this really is a Loop. Ordinary jobs
 * named `[Loop] ...` remain untouched and never receive a Loop badge.
 */
export function cronDisplayTitle(title: string, payloadType?: CronPayloadType | null): string {
  if (payloadType !== "sessionLoop") return title
  return title.replace(LOOP_TITLE_PREFIX, "") || title
}

/** User-visible state follows the Loop control plane when one owns the job. */
export function cronDisplayStatus(job: CronJob): CronJob["status"] {
  if (job.payload.type !== "sessionLoop" || !job.loopState) return job.status
  switch (job.loopState) {
    case "active":
      return "active"
    case "paused":
      return "paused"
    case "blocked":
      return "disabled"
    case "completed":
    case "cancelled":
      return "completed"
  }
}

/** Run-log statuses that end an occurrence without producing its result. */
export function isFailedRunStatus(status: string | null | undefined): boolean {
  return status === "error" || status === "timeout"
}

export type CronAttentionKind =
  | "autoDisabled"
  | "runFailed"
  | "missed"
  | "deliveryStale"
  | "failing"

/** Why a task needs the user, and what evidence to show for it. */
export interface CronAttention {
  kind: CronAttentionKind
  failures: number
  maxFailures: number
  /** Error text of the most recent occurrence, when it failed. */
  error?: string | null
  runLogId?: number | null
  sessionId?: string | null
}

/**
 * Single source for "this task needs you", ordered by how much it costs to miss.
 * `disabled` is only ever reached by consecutive failures — a user pause is
 * `paused` and never needs attention.
 */
export function cronAttention(job: CronJob): CronAttention | null {
  const failures = job.consecutiveFailures
  const base = {
    failures,
    maxFailures: job.maxFailures,
    error: job.lastRun?.error ?? null,
    runLogId: job.lastRun?.runLogId ?? null,
    sessionId: job.lastRun?.sessionId ?? null,
  }
  if (job.status === "disabled") return { kind: "autoDisabled", ...base }
  if (isFailedRunStatus(job.lastRun?.status)) return { kind: "runFailed", ...base }
  if (job.status === "missed") return { kind: "missed", ...base }
  if (job.deliveryTargets.some((target) => target.stale)) {
    return { kind: "deliveryStale", ...base }
  }
  if (failures > 0) return { kind: "failing", ...base }
  return null
}

/** Free-text haystack for task search: name, description, last outcome. */
export function cronSearchHaystack(job: CronJob): string {
  return [
    job.name,
    job.description ?? "",
    job.lastRun?.error ?? "",
    job.lastRun?.resultPreview ?? "",
    job.lastRun?.status ?? "",
  ]
    .join("\n")
    .toLowerCase()
}

/**
 * Human-readable label for a delivery target. Uses the cached `label` computed
 * when the target was picked (e.g. `telegram / 张三`); falls back to the raw
 * `channelId / chatId` for targets created without a label (e.g. via the model
 * tool). No extra data fetch needed.
 */
export function deliveryTargetLabel(target: CronDeliveryTarget): string {
  const cached = target.label?.trim()
  if (cached) return cached
  return `${target.channelId} / ${target.chatId}`
}

/** Tailwind text color for a run's delivery status (delivered/partial/failed). */
export function deliveryStatusColor(status: string): string {
  return status === "delivered"
    ? "text-emerald-500"
    : status === "partial"
      ? "text-amber-500"
      : "text-red-500"
}

export const WEEKDAY_KEYS = [
  "weekMon",
  "weekTue",
  "weekWed",
  "weekThu",
  "weekFri",
  "weekSat",
  "weekSun",
] as const

// The visual control starts with Monday. The Rust cron scheduler uses
// number_from_sunday (Sunday=1, Saturday=7), including for numeric ranges.
export const WEEKDAY_CRON = [2, 3, 4, 5, 6, 7, 1]
const DAY_NAMES = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"]

function selectedWeekdays(field: string): boolean[] | null {
  const ordinal = (part: string) =>
    /^[1-7]$/.test(part) ? Number(part) : DAY_NAMES.indexOf(part.toUpperCase()) + 1
  const selected = new Set<number>()
  for (const segment of field.split(",")) {
    const [a, b = a, extra] = segment.split("-")
    const start = ordinal(a)
    const end = ordinal(b)
    if (extra !== undefined || !start || start > end) return null
    for (let day = start; day <= end; day++) selected.add(day)
  }
  return WEEKDAY_CRON.map((day) => selected.has(day))
}

/** A schedule must round-trip through the controls without dropping constraints. */
export function parseCronToVisual(expr: string): {
  freq: CronFrequency
  hour: string
  minute: string
  weekdays: boolean[]
  monthDay: string
} {
  const defaults = {
    hour: "09",
    minute: "00",
    weekdays: WEEKDAY_CRON.map(() => false),
    monthDay: "1",
  }
  if (!expr) return { ...defaults, freq: "daily" }
  const custom = { ...defaults, freq: "custom" as const }
  const parts = expr.trim().split(/\s+/)
  const [sec, min, hour, day, month, weekday, year = "*"] = parts
  if (
    parts.length < 6 ||
    parts.length > 7 ||
    !/^0{1,2}$/.test(sec) ||
    !/^[0-5]?\d$/.test(min) ||
    month !== "*" ||
    year !== "*"
  )
    return custom

  const minute = min.padStart(2, "0")
  const anyDay = day === "*" || day === "?"
  const anyWeekday = weekday === "*" || weekday === "?"
  if (hour === "*" && anyDay && anyWeekday) return { ...defaults, freq: "hourly", minute }
  if (!/^([01]?\d|2[0-3])$/.test(hour)) return custom
  const clock = { ...defaults, hour: hour.padStart(2, "0"), minute }
  if (anyDay && anyWeekday) return { ...clock, freq: "daily" }
  if (anyDay) {
    const weekdays = selectedWeekdays(weekday)
    if (weekdays) return { ...clock, freq: "weekly", weekdays }
  }
  if (anyWeekday && /^(0?[1-9]|[12]\d|3[01])$/.test(day))
    return { ...clock, freq: "monthly", monthDay: String(Number(day)) }
  return custom
}

/** Build cron expression from visual state. */
export function buildCronFromVisual(
  freq: CronFrequency,
  hour: string,
  minute: string,
  weekdays: boolean[],
  monthDay: string,
  rawExpr: string,
): string {
  const h = parseInt(hour) || 0
  const m = parseInt(minute) || 0

  // An IM retime, preflight reload or desktop rename must keep the original
  // weekday spelling, optional year and placeholders. Only replace the clock
  // when the user actually chose a different time.
  if (rawExpr && freq !== "custom") {
    const original = parseCronToVisual(rawExpr)
    if (
      original.freq === freq &&
      (freq !== "weekly" || original.weekdays.every((on, i) => on === weekdays[i])) &&
      (freq !== "monthly" || original.monthDay === monthDay)
    ) {
      if (Number(original.minute) === m && (freq === "hourly" || Number(original.hour) === h))
        return rawExpr
      const fields = rawExpr.trim().split(/\s+/)
      fields[1] = String(m)
      if (freq !== "hourly") fields[2] = String(h)
      return fields.join(" ")
    }
  }

  switch (freq) {
    case "hourly":
      return `0 ${m} * * * *`
    case "daily":
      return `0 ${m} ${h} * * *`
    case "weekly": {
      const selected = weekdays.map((on, i) => (on ? WEEKDAY_CRON[i] : -1)).filter((v) => v >= 0)
      if (selected.length === 0) return ""
      return `0 ${m} ${h} * * ${selected.join(",")}`
    }
    case "monthly": {
      const d = parseInt(monthDay) || 1
      return `0 ${m} ${h} ${d} * *`
    }
    case "custom":
      return rawExpr
  }
}

export function toLocalDatetimeString(isoString: string): string {
  try {
    const d = new Date(isoString)
    const pad = (n: number) => String(n).padStart(2, "0")
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`
  } catch {
    return ""
  }
}

// Single source of truth for job-status presentation. `statusColor` and
// `statusLabel` both read this map so a new status can't get a dot color but a
// missing tooltip (or vice versa). Unknown statuses fall back to gray / raw value.
const STATUS_META: Record<string, { color: string; labelKey: string }> = {
  active: { color: "bg-blue-500", labelKey: "cron.active" },
  paused: { color: "bg-amber-500", labelKey: "cron.paused" },
  disabled: { color: "bg-red-500", labelKey: "cron.disabled" },
  completed: { color: "bg-emerald-500", labelKey: "cron.completed" },
  missed: { color: "bg-orange-500", labelKey: "cron.missed" },
}

/** Localized label for a job status, paired with `statusColor` for the status
 *  dot tooltip. Unknown statuses (gray dot) fall back to the raw value. */
export function statusLabel(status: string, t: (key: string) => string): string {
  const meta = STATUS_META[status]
  return meta ? t(meta.labelKey) : status
}

export function statusColor(status: string): string {
  return STATUS_META[status]?.color ?? "bg-gray-400"
}

/**
 * Dot color for a calendar occurrence given its matched run-log status (if any)
 * and the owning job's status. C21: `empty` / `cancelled` / `running` runs get
 * neutral / in-progress colors instead of falling through to the job's status
 * color (which made an already-run occurrence indistinguishable from an un-run
 * future one) or being lumped in as red "failure". Aligns with CronJobDetail.
 */
export function runLogDotColor(runStatus: string | undefined, jobStatus: string): string {
  switch (runStatus) {
    case "success":
      return "bg-emerald-500"
    case "error":
    case "timeout":
      return "bg-red-500"
    case "running":
    case "completing":
      return "bg-blue-500"
    case "preparing":
    case "queued":
    case "cancelling":
      return "bg-amber-500"
    case "empty":
    case "cancelled":
      return "bg-muted-foreground"
    default:
      // No run log for this occurrence (future / not yet run) — color by job status.
      return statusColor(jobStatus)
  }
}

/**
 * Text color + symbol + i18n label key for a run-log status in the calendar
 * day-detail sidebar. C21: aligns with CronJobDetail's per-status branches so
 * `empty` / `cancelled` / `running` are no longer all mislabeled as a red
 * "Error" (`cancelled` reuses `common.cancel`, matching CronJobDetail).
 */
export function runStatusDisplay(runStatus: string): {
  className: string
  symbol: string
  labelKey: string
} {
  switch (runStatus) {
    case "success":
      return { className: "text-emerald-500", symbol: "✓ ", labelKey: "cron.runStatusSuccess" }
    case "running":
    case "completing":
      return { className: "text-blue-500", symbol: "", labelKey: "cron.runStatusRunning" }
    case "preparing":
    case "queued":
      return { className: "text-amber-500", symbol: "", labelKey: "common.statusValues.queued" }
    case "cancelling":
      return {
        className: "text-amber-500",
        symbol: "",
        labelKey: "common.statusValues.cancelling",
      }
    case "empty":
      return { className: "text-muted-foreground", symbol: "○ ", labelKey: "cron.runStatusEmpty" }
    case "cancelled":
      return { className: "text-muted-foreground", symbol: "○ ", labelKey: "common.cancel" }
    default:
      // error / timeout / anything else → failure.
      return { className: "text-red-500", symbol: "✕ ", labelKey: "cron.runStatusError" }
  }
}

export function formatSchedule(schedule: CronSchedule, t: (key: string) => string): string {
  switch (schedule.type) {
    case "at":
      return `${t("cron.scheduleAt")}: ${schedule.timestamp ? new Date(schedule.timestamp).toLocaleString() : ""}`
    case "every": {
      const ms = schedule.intervalMs ?? schedule.interval_ms ?? 0
      const secs = ms / 1000
      // §10: sub-minute intervals (legacy rows from before the 1-min floor) show
      // real seconds instead of rounding to "0 minutes".
      if (secs < 60)
        return `${t("cron.scheduleEvery")} ${Math.round(secs)} ${t("cron.unitSeconds")}`
      if (secs < 3600)
        return `${t("cron.scheduleEvery")} ${Math.round(secs / 60)} ${t("cron.unitMinutes")}`
      if (secs < 86400)
        return `${t("cron.scheduleEvery")} ${Math.round(secs / 3600)} ${t("cron.unitHours")}`
      return `${t("cron.scheduleEvery")} ${Math.round(secs / 86400)} ${t("cron.unitDays")}`
    }
    case "cron": {
      const raw = schedule.expression ?? ""
      const zone = schedule.timezone?.trim() || "UTC"
      const visual = parseCronToVisual(raw)
      const clock = `${visual.hour}:${visual.minute} ${zone}`
      if (raw && visual.freq === "daily") return `${t("cron.freq_daily")} · ${clock}`
      if (visual.freq === "weekly") {
        const days = visual.weekdays
          .map((selected, i) => (selected ? t(`cron.${WEEKDAY_KEYS[i]}`) : null))
          .filter(Boolean)
        const monToFri = visual.weekdays.every((selected, i) => selected === i < 5)
        const label = monToFri
          ? t("cron.mondayToFriday")
          : `${t("cron.freq_weekly")} ${days.join(", ")}`
        return `${label} · ${clock}`
      }
      return `Cron: ${raw} · ${zone}`
    }
  }
}
