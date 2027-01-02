import { useState } from "react"
import { useTranslation } from "react-i18next"
import { CalendarClock, CircleCheck, CircleDot, MessageCircleQuestion } from "lucide-react"
import { toast } from "sonner"
import AskUserQuestionBlock from "@/components/chat/ask-user/AskUserQuestionBlock"
import { Button } from "@/components/ui/button"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { AssistantQuestionOutlet } from "./useAssistantQuestionPortal"
import { AssistantCheckControls } from "./AssistantCheckControls"
import { itemNeedsResponse, requestNeedsResponse } from "./usePersonalAssistant"
import type {
  AssistantItem,
  AssistantRequest,
  PersonalAssistantState,
} from "./usePersonalAssistant"

const sections = [
  ["attention", MessageCircleQuestion],
  ["scheduled", CalendarClock],
  ["active", CircleDot],
  ["finished", CircleCheck],
] as const

function groupItems(items: AssistantItem[], requests: Map<string, AssistantRequest>) {
  const groups: Record<(typeof sections)[number][0], AssistantItem[]> = {
    attention: [],
    scheduled: [],
    active: [],
    finished: [],
  }
  for (const item of items) {
    const request = requests.get(item.requestId)
    if (item.state === "done" || item.state === "stopped") {
      groups.finished.push(item)
    } else if ((request && requestNeedsResponse(request)) || itemNeedsResponse(item)) {
      groups.attention.push(item)
    } else if (item.nextCheck) {
      groups.scheduled.push(item)
    } else {
      groups.active.push(item)
    }
  }
  groups.scheduled.sort((a, b) => (a.nextCheck?.dueAt ?? 0) - (b.nextCheck?.dueAt ?? 0))
  return groups
}

function ItemQuestion({
  group,
  outlet,
  refresh,
}: {
  group: NonNullable<AssistantItem["pendingQuestion"]>
  outlet?: AssistantQuestionOutlet
  refresh: PersonalAssistantState["refresh"]
}) {
  const { t } = useTranslation()
  const [open, setOpen] = useState(false)
  const { attach, requestId, sessionId } = outlet ?? {}
  const sameQuestion = requestId === group.requestId && sessionId === group.sessionId
  return (
    <details className="mt-2 min-w-0" onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className="cursor-pointer break-words text-sm font-medium">
        {t("personalAssistant.answerHere")}
      </summary>
      {sameQuestion ? (
        open && <div ref={attach} />
      ) : (
        <AskUserQuestionBlock group={group} onSubmitted={() => void refresh()} />
      )}
    </details>
  )
}

export function AssistantItemList({
  state,
  questionOutlet,
  onOpenRequest,
  disabled,
  act,
}: {
  state: PersonalAssistantState
  questionOutlet?: AssistantQuestionOutlet
  onOpenRequest: (request: AssistantRequest) => Promise<void>
  disabled: boolean
  act: (id: string, action: () => Promise<void>) => Promise<void>
}) {
  const { t } = useTranslation()
  const requests = new Map(state.requests.map((request) => [request.id, request]))
  const groups = groupItems(state.items, requests)
  return sections.map(([key, Icon]) => {
    const group = groups[key]
    if (!group.length) return null
    const label = t(`personalAssistant.groups.${key}`)
    return (
      <section key={key} aria-label={label} className="space-y-2 pb-1">
        <h3 className="flex items-center gap-1.5 py-1 text-xs font-medium text-muted-foreground">
          <Icon aria-hidden="true" className="h-3.5 w-3.5" />
          {label}
          <span className="tabular-nums">{group.length}</span>
        </h3>
        {group.map((item) => {
          const request = requests.get(item.requestId)
          const checkVersion = item.nextCheck?.checkVersion
          const lastCheck = item.lastCheck
          const queuedTime = lastCheck && new Date(lastCheck.queuedAt * 1000)
          const reportStyle = item.reportStyle
          const defaultReportStyle = reportStyle?.defaultStyle ?? "default"
          const continueButton = item.state === "waiting" && item.reason !== "needs_input" && (
            <Button
              size="sm"
              variant="ghost"
              className="h-auto max-w-full whitespace-normal text-left"
              disabled={disabled}
              onClick={() => void act(item.id, () => state.itemAction("continue", item.id))}
            >
              {t("personalAssistant.continueItem")}
            </Button>
          )
          return (
            <article key={item.id} className="rounded-md bg-muted/40 px-3 py-2 text-sm">
              <div className="flex items-start justify-between gap-2">
                <p className="min-w-0 break-words font-medium">{item.instruction}</p>
                <span className="shrink-0 text-xs text-muted-foreground">
                  {t(`personalAssistant.itemState.${item.state}`)}
                </span>
              </div>
              {item.state === "open" && request && requestNeedsResponse(request) && (
                <p role="status" className="mt-1 text-xs text-muted-foreground">
                  {t("chat.pendingInteractionHint")}
                </p>
              )}
              {item.completionCriteria && (
                <dl className="mt-2">
                  <dt className="text-xs font-medium text-muted-foreground">
                    {t("personalAssistant.completionCriteria")}
                  </dt>
                  <dd className="whitespace-pre-wrap break-words">{item.completionCriteria}</dd>
                </dl>
              )}
              {item.waitingFor ? (
                <dl aria-live="polite" className="mt-2">
                  <dt className="text-xs font-medium text-muted-foreground">
                    {t("personalAssistant.waitingFor")}
                  </dt>
                  <dd className="whitespace-pre-wrap break-words">{item.waitingFor}</dd>
                </dl>
              ) : (
                item.reason && (
                  <p role="status" className="mt-1 text-xs text-muted-foreground">
                    {t(`personalAssistant.itemReason.${item.reason}`, {
                      defaultValue: t("personalAssistant.updates.waiting"),
                    })}
                  </p>
                )
              )}
              {item.state === "waiting" &&
                item.reason === "needs_input" &&
                item.pendingQuestion && (
                  <ItemQuestion
                    key={item.pendingQuestion.requestId}
                    group={item.pendingQuestion}
                    outlet={questionOutlet}
                    refresh={state.refresh}
                  />
                )}
              {item.nextCheck && (
                <dl className="mt-2">
                  <dt className="text-xs font-medium text-muted-foreground">
                    {t("personalAssistant.nextCheck")}
                  </dt>
                  <dd>
                    <time dateTime={new Date(item.nextCheck.dueAt * 1000).toISOString()}>
                      {new Date(item.nextCheck.dueAt * 1000).toLocaleString()}
                    </time>
                    <p className="whitespace-pre-wrap break-words">{item.nextCheck.instruction}</p>
                  </dd>
                </dl>
              )}
              {lastCheck && queuedTime && (
                <dl className="mt-2">
                  <dt className="text-xs font-medium text-muted-foreground">
                    {t("personalAssistant.check.lastQueued")}
                  </dt>
                  <dd className="flex flex-wrap gap-x-2">
                    <time dateTime={queuedTime.toISOString()}>{queuedTime.toLocaleString()}</time>
                    {lastCheck.trigger && (
                      <span className="text-muted-foreground">
                        {t(`personalAssistant.check.trigger.${lastCheck.trigger}`)}
                      </span>
                    )}
                  </dd>
                </dl>
              )}
              {item.reason === "external_dependency" &&
                item.state === "waiting" &&
                !item.nextCheck && (
                  <p className="mt-1 text-xs text-muted-foreground">
                    {t("personalAssistant.check.unscheduled")}
                  </p>
                )}
              {item.state === "waiting" &&
                item.reason === "external_dependency" &&
                item.nextCheck &&
                checkVersion && (
                  <AssistantCheckControls
                    key={checkVersion}
                    dueAt={item.nextCheck.dueAt}
                    expiresAt={item.expiresAt}
                    disabled={disabled}
                    sourceOptions={item.nextCheck.sourceOptions}
                    linkedSourceId={item.nextCheck.linkedSourceId}
                    onChange={(when) =>
                      void act(item.id, async () => {
                        try {
                          await state.rescheduleCheck(item.id, {
                            itemRevision: item.revision,
                            checkVersion,
                            when,
                          })
                          toast.success(
                            t(
                              when.kind === "now"
                                ? "personalAssistant.check.requested"
                                : when.kind === "at"
                                  ? "personalAssistant.check.updated"
                                  : "personalAssistant.check.sourceUpdated",
                            ),
                          )
                        } catch {
                          toast.error(t("personalAssistant.check.failed"))
                        }
                      })
                    }
                  />
                )}
              {reportStyle && (
                <div className="mt-2 space-y-1">
                  <p className="text-xs font-medium text-muted-foreground">
                    {t("personalAssistant.reportStyle.item")}
                  </p>
                  <Select
                    value={reportStyle.overrideStyle}
                    disabled={disabled}
                    onValueChange={(overrideStyle) => {
                      if (
                        overrideStyle !== "default" &&
                        overrideStyle !== "concise" &&
                        overrideStyle !== "detailed"
                      )
                        return
                      void act(item.id, async () => {
                        try {
                          await state.saveItemReportStyle(item.id, {
                            itemRevision: item.revision,
                            expectedOverride: reportStyle.overrideStyle,
                            overrideStyle,
                          })
                          toast.success(t("common.saved"))
                        } catch {
                          toast.error(t("common.saveFailed"))
                        }
                      })
                    }}
                  >
                    <SelectTrigger aria-label={t("personalAssistant.reportStyle.item")}>
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="default">
                        {t("personalAssistant.reportStyle.inherit", {
                          style: t(
                            `personalAssistant.reportStyle.${defaultReportStyle === "default" ? "unset" : defaultReportStyle}`,
                          ),
                        })}
                      </SelectItem>
                      <SelectItem value="concise">
                        {t("personalAssistant.reportStyle.concise")}
                      </SelectItem>
                      <SelectItem value="detailed">
                        {t("personalAssistant.reportStyle.detailed")}
                      </SelectItem>
                    </SelectContent>
                  </Select>
                </div>
              )}
              <details className="mt-2 text-xs text-muted-foreground">
                <summary className="cursor-pointer">
                  {t("personalAssistant.executionDetails")}
                </summary>
                <p>
                  {t("personalAssistant.itemUsage", {
                    turns: item.turnsUsed,
                    tools: item.toolsUsed,
                    seconds: item.activeSeconds,
                  })}
                </p>
                <p>
                  {t("personalAssistant.itemExpiry", {
                    time: new Date(item.expiresAt * 1000).toLocaleString(),
                  })}
                </p>
                {item.nextCheck && continueButton}
              </details>
              <div className="mt-1 flex flex-wrap gap-1">
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={disabled || !request}
                  onClick={() => {
                    if (request) void act(item.id, () => onOpenRequest(request))
                  }}
                >
                  {t("personalAssistant.source")}
                </Button>
                {!item.nextCheck && continueButton}
                {(item.state === "open" || item.state === "waiting") && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={disabled}
                    onClick={() => void act(item.id, () => state.itemAction("stop", item.id))}
                  >
                    {t("personalAssistant.stop")}
                  </Button>
                )}
              </div>
            </article>
          )
        })}
      </section>
    )
  })
}
