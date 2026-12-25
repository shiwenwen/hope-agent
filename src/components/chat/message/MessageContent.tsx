import React from "react"
import { AnswerText } from "../intelligent-ui/AnswerText"
import ToolCallBlock from "./ToolCallBlock"
import ToolCallGroup from "./ToolCallGroup"
import SessionMessageToolResult from "./SessionMessageToolResult"
import RuntimeControlActivityGroup from "./RuntimeControlActivityGroup"
import ThinkingBlock from "./ThinkingBlock"
import TaskBlock from "./TaskBlock"
import ProcessedBlockGroup from "./ProcessedBlockGroup"
import ScheduleEntityCard from "./ScheduleEntityCard"
import InterruptedMark from "./InterruptedMark"
import { AnimatedCollapse, AnimatedPresenceBox } from "@/components/ui/animated-presence"
import {
  MessageTimeline,
  MessageTimelineItem,
  type MessageTimelineMarkerAlign,
  type MessageTimelineTone,
} from "./MessageTimeline"
import SubagentChipRow from "@/components/chat/subagent/SubagentChips"
import {
  extractSubagentChipItems,
  type SubagentChipItem,
} from "@/components/chat/subagent/subagentRunModel"
import SkillProgressBlock from "@/components/chat/SkillProgressBlock"
import { AskUserQuestionResult, SubmitPlanResult } from "./PlanResultBlocks"
import { TASK_TOOL_NAMES } from "@/components/chat/tasks/taskProgress"
import {
  getFailedToolCount,
  getToolExecutionState,
  getToolsWallClockMs,
  toolHasMedia,
} from "./executionStatus"
import {
  getRuntimeControlActivityGroupKey,
  parseRuntimeControlActivity,
} from "./runtimeControlActivity"
import type {
  ChatDisplayMode,
  ChatTurnStatus,
  ContentBlock,
  ContentRenderMode,
  FileChangeMetadata,
  FileChangesMetadata,
  ToolCall,
} from "@/types/chat"
import type { Message } from "@/types/chat"

const NO_GROUP_TOOLS = new Set([
  "ask_user_question",
  "submit_plan",
  "task_create",
  "task_update",
  "task_list",
  // subagent spawns are handled by a dedicated inline chip-row path below;
  // never let them fall into the generic tool-call group.
  "subagent",
  // skill activations get their own SkillProgressBlock renderer.
  "skill",
  // canvas has a dedicated reopen-card UI in ToolCallBlock; GroupItem
  // doesn't render it, so keep canvas out of the group path.
  "canvas",
  // Cross-session delivery receipts must stay visible and navigable.
  "sessions_send",
  "sessions_create",
])

function isSkillActivation(tool: ToolCall): boolean {
  if (tool.name !== "skill") return false
  try {
    return JSON.parse(tool.arguments || "{}").action !== "inspect"
  } catch {
    return true
  }
}

interface MessageContentProps {
  msg: Message
  loading: boolean
  isLast: boolean
  executionState?: ChatTurnStatus | null
  sessionId?: string | null
  persistInteractiveState?: boolean
  onOpenPlanPanel?: () => void
  /** Open the right-side diff panel for a file change payload. */
  onOpenDiff?: (metadata: FileChangeMetadata | FileChangesMetadata) => void
  displayMode?: ChatDisplayMode
  contentRenderMode?: ContentRenderMode
}

// Synthesize ContentBlock[] from legacy `msg.thinking` / `msg.toolCalls` /
// `msg.content` when the server hasn't sent finalized contentBlocks yet
// (during streaming). This lets MessageBubble always render through the
// content-blocks code path, avoiding the unmount/remount flicker that used
// to happen at stream_end when the renderer switched from
// AssistantLegacyContent to AssistantContentBlocks.
function synthesizeBlocks(msg: Message): ContentBlock[] {
  const blocks: ContentBlock[] = []
  if (msg.thinking) blocks.push({ type: "thinking", content: msg.thinking })
  if (msg.toolCalls && msg.toolCalls.length > 0) {
    for (const tool of msg.toolCalls) blocks.push({ type: "tool_call", tool })
  }
  if (msg.content) blocks.push({ type: "text", content: msg.content })
  return blocks
}

interface RenderUnit {
  key: string
  markerAlign: MessageTimelineMarkerAlign
  node: React.ReactNode
  processTools?: ToolCall[]
  isProcessComplete?: boolean
  /** This unit's own elapsed time (ms) — tool durations or a thinking block's
   *  duration — summed across a collapsed group for the group header total. */
  elapsedMs?: number
}

function processUnitToolsComplete(tools: ToolCall[]): boolean {
  return tools.every((tool) => getToolExecutionState(tool) !== "running")
}

/** Keep durable schedule cards outside collapsible tool/process groups. */
function pushScheduleCardUnits(units: RenderUnit[], tools: ToolCall[]): void {
  for (const tool of tools) {
    const metadata = tool.metadata
    if (metadata?.kind !== "schedule_entity") continue
    units.push({
      key: `schedule-${tool.callId}`,
      markerAlign: "control",
      node: <ScheduleEntityCard key={tool.callId} metadata={metadata} />,
    })
  }
}

function hasTextFrom(blocks: ContentBlock[], start: number): boolean {
  for (let i = start; i < blocks.length; i++) {
    const block = blocks[i]
    if (block.type === "text" && block.content.length > 0) return true
  }
  return false
}

/**
 * Build the collapsed `ProcessedBlockGroup` node for a run of completed units.
 * Total time sums every unit's own elapsed (tool durations + thinking); media
 * is hoisted out of the folded steps to render once below the group. Returns
 * the dot `tone` too so the timeline layout can color the group's marker.
 */
function buildProcessedGroup(group: RenderUnit[]): {
  node: React.ReactNode
  tone: MessageTimelineTone
} {
  const tools = group.flatMap((item) => item.processTools || [])
  const failedCount = getFailedToolCount(tools)
  const totalElapsedMs = group.reduce((sum, item) => sum + (item.elapsedMs ?? 0), 0)
  const mediaTools = tools.filter(toolHasMedia)
  return {
    // A run with no tools is pure thinking — color its dot accordingly.
    tone: failedCount > 0 ? "failed" : tools.length === 0 ? "thinking" : "tool",
    node: (
      <ProcessedBlockGroup
        key={`processed-${group[0].key}`}
        failedCount={failedCount}
        totalElapsedMs={totalElapsedMs > 0 ? totalElapsedMs : undefined}
        mediaTools={mediaTools}
      >
        {group.map((item) => (
          <React.Fragment key={item.key}>{item.node}</React.Fragment>
        ))}
      </ProcessedBlockGroup>
    ),
  }
}

function isProcessUnit(unit: RenderUnit): boolean {
  return unit.isProcessComplete !== undefined
}

function ProcessedRunTransition({ units }: { units: RenderUnit[] }) {
  const folded = units.length >= 2 && units.every((unit) => unit.isProcessComplete)
  const built = folded ? buildProcessedGroup(units) : null

  if (units.length < 2) {
    return <>{units.map((unit) => unit.node)}</>
  }

  return (
    <div className="min-w-0">
      <AnimatedPresenceBox
        open={folded}
        enterFromClassName="opacity-0 -translate-y-1 scale-[0.99]"
        enterClassName="opacity-100 translate-y-0 scale-100"
        exitClassName="opacity-0 -translate-y-1 scale-[0.99] pointer-events-none"
      >
        {built?.node}
      </AnimatedPresenceBox>
      <AnimatedCollapse open={!folded}>
        <div className="min-w-0">
          {units.map((unit) => (
            <React.Fragment key={unit.key}>{unit.node}</React.Fragment>
          ))}
        </div>
      </AnimatedCollapse>
    </div>
  )
}

/** Bubble layout: collapse runs of ≥2 completed units into a ProcessedBlockGroup. */
function collapseProcessedUnits(units: RenderUnit[]): React.ReactNode[] {
  const nodes: React.ReactNode[] = []
  let i = 0

  while (i < units.length) {
    const unit = units[i]
    if (!isProcessUnit(unit)) {
      nodes.push(unit.node)
      i++
      continue
    }

    const run: RenderUnit[] = [unit]
    let j = i + 1
    while (j < units.length && isProcessUnit(units[j])) {
      run.push(units[j])
      j++
    }

    if (run.length >= 2) {
      nodes.push(<ProcessedRunTransition key={`process-run-${run[0].key}`} units={run} />)
    } else {
      nodes.push(unit.node)
    }

    i = j
  }

  return nodes
}

interface TimelineRenderItem {
  key: string
  tone: MessageTimelineTone
  markerAlign: MessageTimelineMarkerAlign
  active: boolean
  node: React.ReactNode
}

/**
 * Timeline layout: same collapsing as {@link collapseProcessedUnits}, but each
 * run of ≥2 completed units folds into a SINGLE timeline item (one dot) holding
 * a ProcessedBlockGroup — so a finished tool/thinking sequence reads as one
 * "processed" entry. A process unit only becomes foldable after text appears
 * later in the message, so a tool/thinking step completing in-between model
 * rounds does not flash into "processed" before the assistant starts speaking.
 */
function collapseProcessedTimelineUnits(
  units: RenderUnit[],
  activeIndex: number,
): TimelineRenderItem[] {
  const items: TimelineRenderItem[] = []
  let i = 0

  while (i < units.length) {
    const unit = units[i]
    if (!unit.isProcessComplete) {
      items.push({
        key: unit.key,
        tone: getTimelineTone(unit),
        markerAlign: unit.markerAlign,
        active: i === activeIndex,
        node: unit.node,
      })
      i++
      continue
    }

    const group: RenderUnit[] = [unit]
    let j = i + 1
    while (j < units.length && units[j].isProcessComplete) {
      group.push(units[j])
      j++
    }

    if (group.length >= 2) {
      const built = buildProcessedGroup(group)
      items.push({
        key: `processed-${group[0].key}`,
        tone: built.tone,
        markerAlign: "control",
        active: false,
        node: built.node,
      })
    } else {
      items.push({
        key: unit.key,
        tone: getTimelineTone(unit),
        markerAlign: unit.markerAlign,
        active: i === activeIndex,
        node: unit.node,
      })
    }

    i = j
  }

  return items
}

function getTimelineTone(unit: RenderUnit): MessageTimelineTone {
  if (unit.key === "__loading__") return "running"
  if (unit.key.startsWith("thinking-")) return "thinking"
  const tools = unit.processTools || []
  if (tools.some((tool) => getToolExecutionState(tool) === "running")) return "running"
  if (tools.some((tool) => getToolExecutionState(tool) === "failed")) return "failed"
  if (tools.length > 0) return "tool"
  return "assistant"
}

/** Renders assistant content blocks (thinking, text, tool calls) with grouping logic */
export function AssistantContentBlocks({
  msg,
  loading,
  isLast,
  executionState,
  sessionId,
  persistInteractiveState,
  onOpenPlanPanel,
  onOpenDiff,
  displayMode = "bubble",
  contentRenderMode = "markdown",
}: MessageContentProps) {
  const blocks =
    msg.contentBlocks && msg.contentBlocks.length > 0 ? msg.contentBlocks : synthesizeBlocks(msg)

  // Streaming pre-first-token: no content yet, no tool call yet → show dots
  // placeholder. Dimensions are tuned to match the box of a one-line `<p>`
  // that the markdown renderer will draw the moment the first token lands —
  // `h-[1.625em]` mirrors text-sm leading-relaxed line-height (22.75px) and
  // `my-1.5` mirrors `.markdown-content p { margin-block: 0.375rem }`. Dot
  // size + gap shrunk so the loading-state bubble width is closer to a
  // first-char text bubble, minimizing the perceptible width "shrink" at
  // the dots → first-token transition.
  if (blocks.length === 0) {
    if (loading && isLast) {
      const node = (
        <div className="flex items-center gap-1 h-[1.625em] my-1.5">
          <span className="block w-1.5 h-1.5 aspect-square rounded-full bg-foreground/70 animate-bounce-pulse" />
          <span className="block w-1.5 h-1.5 aspect-square rounded-full bg-foreground/70 animate-bounce-pulse [animation-delay:200ms]" />
          <span className="block w-1.5 h-1.5 aspect-square rounded-full bg-foreground/70 animate-bounce-pulse [animation-delay:400ms]" />
        </div>
      )
      if (displayMode === "timeline") {
        return (
          <MessageTimeline>
            <MessageTimelineItem tone="running" dense>
              {node}
            </MessageTimelineItem>
          </MessageTimeline>
        )
      }
      return node
    }
    return null
  }

  const units: RenderUnit[] = []
  const isStreamingMessage = loading && isLast
  const isTimelineDisplay = displayMode === "timeline"
  const taskExecutionState = executionState ?? (isStreamingMessage ? "running" : "idle")
  const storagePrefix = persistInteractiveState && sessionId && msg.dbId != null
    ? ["hope-answer-v1", sessionId, msg.dbId].join(":")
    : undefined

  // Pre-compute first task_* position + latest task_* tool with a result,
  // so all task_create / task_update / task_list calls in this message
  // collapse into a single TaskBlock showing the most recent snapshot
  // (each result is a full task-list snapshot, so the last one wins).
  let firstTaskIdx = -1
  let latestTaskTool: ToolCall | null = null
  for (let k = 0; k < blocks.length; k++) {
    const b = blocks[k]
    if (b.type !== "tool_call" || !TASK_TOOL_NAMES.has(b.tool.name)) continue
    if (firstTaskIdx === -1) firstTaskIdx = k
    if (b.tool.result) latestTaskTool = b.tool
  }
  if (firstTaskIdx !== -1 && !latestTaskTool) {
    // No tool has a result yet (first call still in-flight) — fall back to
    // the earliest one so we at least render the placeholder "no tasks".
    const first = blocks[firstTaskIdx]
    if (first.type === "tool_call") latestTaskTool = first.tool
  }

  let i = 0
  while (i < blocks.length) {
    const block = blocks[i]

    if (block.type === "thinking") {
      const isLastBlock = i === blocks.length - 1
      const hasLaterText = hasTextFrom(blocks, i + 1)
      units.push({
        key: `thinking-${i}`,
        markerAlign: "text",
        // Fold thinking/tool work only once the assistant has begun emitting
        // text after it. This keeps completed tool rounds visible while the
        // model is between tool_result and the next text_delta.
        isProcessComplete: hasLaterText && !(isStreamingMessage && isLastBlock),
        elapsedMs: block.durationMs,
        node: (
          <ThinkingBlock
            key={i}
            content={block.content}
            compact={isTimelineDisplay}
            isStreaming={loading && isLast && isLastBlock}
            durationMs={block.durationMs}
            interrupted={block.interrupted}
          />
        ),
      })
      i++
    } else if (block.type === "text") {
      units.push({
        key: `text-${i}`,
        markerAlign: "text",
        node: (
          <div key={i}>
            <AnswerText
              content={block.content}
              isStreaming={isStreamingMessage && !block.interrupted && i === blocks.length - 1}
              mode={contentRenderMode}
              storagePrefix={storagePrefix ? [storagePrefix, i].join(":") : undefined}
            />
            {block.interrupted ? <InterruptedMark /> : null}
          </div>
        ),
      })
      i++
    } else if (block.type === "tool_call") {
      if (block.tool.name === "sessions_send" || block.tool.name === "sessions_create") {
        units.push({
          key: block.tool.callId,
          markerAlign: "control",
          node: <SessionMessageToolResult key={block.tool.callId} tool={block.tool} />,
        })
        i++
        continue
      }
      // ask_user_question — passive indicator on the timeline. The actual
      // dialog is dispatched via a separate event channel, so the card here
      // is just for the user to see "model asked a question" while the answer
      // is still pending, then "answered" once the result arrives.
      if (block.tool.name === "ask_user_question") {
        units.push({
          key: block.tool.callId,
          markerAlign: "control",
          node: (
            <AskUserQuestionResult
              key={block.tool.callId}
              result={block.tool.result}
              toolArguments={block.tool.arguments}
              pending={!block.tool.result}
            />
          ),
        })
        i++
        continue
      }
      if (TASK_TOOL_NAMES.has(block.tool.name)) {
        if (i === firstTaskIdx && latestTaskTool) {
          units.push({
            key: latestTaskTool.callId,
            markerAlign: "control",
            processTools: [latestTaskTool],
            node: (
              <TaskBlock
                key={latestTaskTool.callId}
                tool={latestTaskTool}
                executionState={taskExecutionState}
              />
            ),
          })
        }
        i++
        continue
      }
      // submit_plan — render the card both in-flight (shimmer chip) and after
      // the result lands (full panel-opening card). The title is in arguments
      // so we can show it during the pending phase too.
      if (block.tool.name === "submit_plan") {
        let title = ""
        try {
          title = JSON.parse(block.tool.arguments)?.title || ""
        } catch {
          /* ignore */
        }
        units.push({
          key: block.tool.callId,
          markerAlign: "control",
          node: (
            <SubmitPlanResult
              key={block.tool.callId}
              title={title}
              sessionId={sessionId}
              onOpenPanel={onOpenPlanPanel}
              pending={!block.tool.result}
            />
          ),
        })
        i++
        continue
      }
      // skill activation → dedicated Puzzle-iconed block (covers both inline
      // and fork modes; fork detection happens inside the component by
      // looking at the tool_result prefix).
      if (isSkillActivation(block.tool)) {
        const isLastTool = loading && isLast && i === blocks.length - 1
        units.push({
          key: block.tool.callId,
          markerAlign: "control",
          node: (
            <SkillProgressBlock key={block.tool.callId} tool={block.tool} shimmer={isLastTool} />
          ),
        })
        i++
        continue
      }
      // subagent spawn / batch_spawn / spawn_and_wait → inline chip row.
      if (block.tool.name === "subagent") {
        const firstItems = extractSubagentChipItems(block.tool)
        if (firstItems.length > 0) {
          // Merge consecutive subagent spawn blocks into one chip row — covers
          // "N parallel spawn calls" and "1 spawn + 1 batch_spawn" alike.
          // In-flight (pending) items merge too, so the row is stable as
          // results land.
          const items: SubagentChipItem[] = [...firstItems]
          let j = i + 1
          while (j < blocks.length) {
            const nb = blocks[j]
            if (nb.type !== "tool_call" || nb.tool.name !== "subagent") break
            const nextItems = extractSubagentChipItems(nb.tool)
            if (nextItems.length === 0) break
            items.push(...nextItems)
            j++
          }
          // Key on each item's stable callId-derived identity — the SAME value
          // whether the item is pending or resolved — so the row survives the
          // pending → resolved flip and only remounts when the item set changes.
          const rowKey = `schips-${items.map((it) => it.key).join("|")}`
          units.push({
            key: rowKey,
            markerAlign: "control",
            node: <SubagentChipRow key={rowKey} items={items} />,
          })
          i = j
          continue
        }
      }

      // Runtime-control activities keep their own semantics and state model.
      // Only consecutive actions of the same kind are merged; any text,
      // ordinary tool, or different control action preserves the original
      // ordering boundary. True subagent spawns were consumed above, so a
      // spawn chip is never duplicated as an activity row.
      const firstRuntimeActivity = parseRuntimeControlActivity(block.tool)
      if (firstRuntimeActivity) {
        const runtimeTools = [block.tool]
        const activityGroupKey = getRuntimeControlActivityGroupKey(firstRuntimeActivity)
        let j = i + 1
        while (j < blocks.length) {
          const nextBlock = blocks[j]
          if (nextBlock.type !== "tool_call") break
          const nextActivity = parseRuntimeControlActivity(nextBlock.tool)
          if (
            !nextActivity ||
            getRuntimeControlActivityGroupKey(nextActivity) !== activityGroupKey
          ) {
            break
          }
          runtimeTools.push(nextBlock.tool)
          j++
        }
        const isLastRuntimeGroup = loading && isLast && j === blocks.length
        units.push({
          key: `runtime-${runtimeTools[0].callId}`,
          markerAlign: "control",
          processTools: runtimeTools,
          elapsedMs: getToolsWallClockMs(runtimeTools),
          node: (
            <RuntimeControlActivityGroup
              key={`runtime-${runtimeTools[0].callId}`}
              tools={runtimeTools}
              shimmer={isLastRuntimeGroup}
              onOpenDiff={onOpenDiff}
            />
          ),
        })
        i = j
        continue
      }

      if (block.tool.name === "subagent") {
        // A malformed/failed spawn or an unsupported subagent action remains
        // fully inspectable through the generic single-tool renderer.
        units.push({
          key: block.tool.callId,
          markerAlign: "control",
          node: <ToolCallBlock key={block.tool.callId} tool={block.tool} onOpenDiff={onOpenDiff} />,
        })
        i++
        continue
      }
      if (NO_GROUP_TOOLS.has(block.tool.name)) {
        units.push({
          key: block.tool.callId,
          markerAlign: "control",
          node: <ToolCallBlock key={block.tool.callId} tool={block.tool} onOpenDiff={onOpenDiff} />,
        })
        i++
        continue
      }
      // Collect ALL consecutive tool_call blocks (regardless of category)
      const group: ContentBlock[] = [block]
      let j = i + 1
      while (j < blocks.length && blocks[j].type === "tool_call") {
        const tb = blocks[j] as { type: "tool_call"; tool: ToolCall }
        if (NO_GROUP_TOOLS.has(tb.tool.name)) break
        if (parseRuntimeControlActivity(tb.tool)) break
        group.push(blocks[j])
        j++
      }

      const isLastToolGroup = loading && isLast && j === blocks.length
      const hasLaterText = hasTextFrom(blocks, j)
      if (group.length >= 2) {
        // Render as a collapsed group
        const tools = group.map((b) => (b as { type: "tool_call"; tool: typeof block.tool }).tool)
        units.push({
          key: `grp-${tools[0].callId}`,
          markerAlign: "control",
          processTools: tools,
          isProcessComplete: hasLaterText && processUnitToolsComplete(tools),
          elapsedMs: getToolsWallClockMs(tools),
          node: (
            <ToolCallGroup
              key={`grp-${tools[0].callId}`}
              tools={tools}
              shimmer={isLastToolGroup}
              onOpenDiff={onOpenDiff}
            />
          ),
        })
        pushScheduleCardUnits(units, tools)
      } else {
        // Single tool — render individually
        units.push({
          key: block.tool.callId,
          markerAlign: "control",
          processTools: [block.tool],
          isProcessComplete: hasLaterText && getToolExecutionState(block.tool) !== "running",
          elapsedMs: block.tool.durationMs,
          node: (
            <ToolCallBlock
              key={block.tool.callId}
              tool={block.tool}
              shimmer={isLastToolGroup}
              onOpenDiff={onOpenDiff}
            />
          ),
        })
        pushScheduleCardUnits(units, [block.tool])
      }
      i = j
    } else {
      i++
    }
  }

  // text / thinking blocks render their own streaming visual; tool_call blocks
  // go static once result lands, so dots fill the between-rounds wait there.
  if (loading && isLast) {
    const lastBlock = blocks[blocks.length - 1]
    if (lastBlock?.type === "tool_call") {
      units.push({
        key: "__loading__",
        markerAlign: "text",
        node: (
          <div key="__loading__" className="flex items-center gap-1 py-1 px-2">
            <span className="block w-1.5 h-1.5 rounded-full bg-foreground/50 animate-pulse" />
            <span className="block w-1.5 h-1.5 rounded-full bg-foreground/50 animate-pulse [animation-delay:300ms]" />
            <span className="block w-1.5 h-1.5 rounded-full bg-foreground/50 animate-pulse [animation-delay:600ms]" />
          </div>
        ),
      })
    }
  }

  if (displayMode === "timeline") {
    const activeIndex = isStreamingMessage ? units.length - 1 : -1
    // Fold consecutive completed tool/thinking steps into one "processed"
    // timeline entry (matches the bubble layout). Completion is gated by a
    // later text block, not by tool/thinking completion alone.
    const items = collapseProcessedTimelineUnits(units, activeIndex)
    return (
      <MessageTimeline>
        {items.map((item) => (
          <MessageTimelineItem
            key={item.key}
            active={item.active}
            dense
            markerAlign={item.markerAlign}
            tone={item.tone}
          >
            {item.node}
          </MessageTimelineItem>
        ))}
      </MessageTimeline>
    )
  }

  return <>{collapseProcessedUnits(units)}</>
}
