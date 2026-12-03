import { useState } from "react"
import { useTranslation } from "react-i18next"
import { toast } from "sonner"
import { X } from "lucide-react"
import { Button } from "@/components/ui/button"
import { IconTip } from "@/components/ui/tooltip"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { requestNeedsResponse } from "./usePersonalAssistant"
import type {
  AssistantRequest,
  AssistantWatch,
  PersonalAssistantState,
} from "./usePersonalAssistant"

export function PersonalAssistantPanel({
  state,
  onOpenRequest,
  onOpenGoal,
  onClose,
}: {
  state: PersonalAssistantState
  onOpenRequest: (request: AssistantRequest) => Promise<void>
  onOpenGoal: (watch: AssistantWatch) => Promise<void>
  onClose?: () => void
}) {
  const { t } = useTranslation()
  const [pending, setPending] = useState<string | null>(null)
  const act = async (id: string, action: () => Promise<void>) => {
    setPending(id)
    try {
      await action()
    } catch (error) {
      toast.error(String(error))
    } finally {
      setPending(null)
    }
  }
  return (
    <section
      aria-label={t("personalAssistant.items")}
      className="flex h-full min-h-0 min-w-0 flex-col px-4 py-3"
    >
      <Tabs defaultValue="work" className="flex min-h-0 flex-1 flex-col">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-sm font-medium">{t("personalAssistant.items")}</span>
          {onClose && (
            <IconTip label={t("common.close")}>
              <Button
                variant="ghost"
                size="icon"
                className="ml-auto h-7 w-7"
                onClick={onClose}
                aria-label={t("common.close")}
              >
                <X className="h-4 w-4" />
              </Button>
            </IconTip>
          )}
        </div>
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <TabsList className="h-auto max-w-full flex-wrap justify-start">
            <TabsTrigger value="work">{t("personalAssistant.work")}</TabsTrigger>
            <TabsTrigger value="history">{t("personalAssistant.executionHistory")}</TabsTrigger>
            <TabsTrigger value="goals">{t("personalAssistant.goals")}</TabsTrigger>
          </TabsList>
          <Button
            variant="ghost"
            size="sm"
            disabled={state.loading}
            onClick={() => void state.refresh()}
          >
            {t(state.loading ? "common.loading" : "common.refresh")}
          </Button>
        </div>
        <p className="py-1 text-xs text-muted-foreground">{t("personalAssistant.historyLocked")}</p>
        {state.error && (
          <p role="alert" className="py-2 text-sm text-destructive">
            {state.error}
          </p>
        )}
        <TabsContent value="work" className="min-h-0 flex-1 space-y-2 overflow-y-auto">
          {!state.error && !state.loading && state.items.length === 0 && (
            <p className="text-sm text-muted-foreground">{t("personalAssistant.emptyItems")}</p>
          )}
          {state.items.map((item) => (
            <article key={item.id} className="rounded-md bg-muted/40 px-3 py-2 text-sm">
              <div className="flex items-start justify-between gap-2">
                <p className="min-w-0 break-words">{item.instruction}</p>
                <span className="shrink-0 text-xs text-muted-foreground">
                  {t(`personalAssistant.itemState.${item.state}`)}
                </span>
              </div>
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
              </details>
              <div className="mt-1 flex gap-2">
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={pending !== null}
                  onClick={() => {
                    const request = state.requests.find((request) => request.id === item.requestId)
                    if (request) void act(item.id, () => onOpenRequest(request))
                  }}
                >
                  {t("personalAssistant.source")}
                </Button>
                {item.state === "waiting" && item.reason !== "needs_input" && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={pending !== null}
                    onClick={() => void act(item.id, () => state.itemAction("continue", item.id))}
                  >
                    {t("personalAssistant.continueItem")}
                  </Button>
                )}
                {(item.state === "open" || item.state === "waiting") && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={pending !== null}
                    onClick={() => void act(item.id, () => state.itemAction("stop", item.id))}
                  >
                    {t("personalAssistant.stop")}
                  </Button>
                )}
              </div>
            </article>
          ))}
        </TabsContent>
        <TabsContent value="history" className="min-h-0 flex-1 space-y-2 overflow-y-auto">
          {!state.error && !state.loading && state.requests.length === 0 && (
            <p className="text-sm text-muted-foreground">{t("personalAssistant.emptyWork")}</p>
          )}
          {state.requests.map((request) => (
            <article key={request.id} className="rounded-md bg-muted/40 px-3 py-2 text-sm">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <strong className="min-w-0 truncate">
                  {request.targetTitle || t("personalAssistant.source")}
                </strong>
                <span role="status" className="text-muted-foreground">
                  {t(`personalAssistant.status.${request.status}`)}
                </span>
              </div>
              <p className="whitespace-pre-wrap break-words">{request.instruction}</p>
              {request.resultPreview && (
                <blockquote className="mt-2 whitespace-pre-wrap break-words border-l-2 border-border pl-3 text-muted-foreground">
                  {request.resultPreview}
                </blockquote>
              )}
              {requestNeedsResponse(request) && (
                <p role="status" className="text-amber-700 dark:text-amber-400">
                  {t("chat.pendingInteractionHint")}
                </p>
              )}
              {request.error && <p className="text-destructive">{request.error}</p>}
              <div className="mt-1 flex gap-2">
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={pending !== null}
                  onClick={() => void act(request.id, () => onOpenRequest(request))}
                >
                  {t("personalAssistant.source")}
                </Button>
                {(request.status === "queued" || request.status === "running") && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={pending !== null}
                    onClick={() => void act(request.id, () => state.cancel(request.id))}
                  >
                    {t("personalAssistant.stop")}
                  </Button>
                )}
              </div>
            </article>
          ))}
        </TabsContent>
        <TabsContent value="goals" className="min-h-0 flex-1 space-y-2 overflow-y-auto">
          {!state.error && !state.loading && state.watches.length === 0 && (
            <p className="text-sm text-muted-foreground">{t("personalAssistant.emptyGoals")}</p>
          )}
          {state.watches.map((watch) => (
            <article key={watch.goalId} className="rounded-md bg-muted/40 px-3 py-2 text-sm">
              <p className="break-words">{watch.objective}</p>
              {watch.needsAttention && watch.reason && (
                <p role="status" className="text-amber-700 dark:text-amber-400">
                  {t(`personalAssistant.${watch.reason}`)}
                </p>
              )}
              <div className="mt-1 flex gap-2">
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={pending !== null}
                  onClick={() => void act(watch.goalId, () => onOpenGoal(watch))}
                >
                  {t("personalAssistant.source")}
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={pending !== null}
                  onClick={() =>
                    void act(watch.goalId, () =>
                      state.watchGoal(watch.sessionId, watch.goalId, true),
                    )
                  }
                >
                  {t("personalAssistant.unwatchGoal")}
                </Button>
              </div>
            </article>
          ))}
        </TabsContent>
      </Tabs>
    </section>
  )
}
