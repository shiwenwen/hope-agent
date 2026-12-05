// @vitest-environment jsdom
import { useState } from "react"
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, expect, it, vi } from "vitest"
import { DesignQualityReview } from "./DesignQualityReview"
import type { DesignQualityRun } from "@/types/design"

const { call, success, error } = vi.hoisted(() => ({
  call: vi.fn(),
  success: vi.fn(),
  error: vi.fn(),
}))
let transport = { call }
vi.mock("@/lib/transport-provider", () => ({ getTransport: () => transport }))
vi.mock("@/lib/logger", () => ({ logger: { warn: vi.fn() } }))
vi.mock("sonner", () => ({ toast: { success, error } }))
vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string, fallback?: string) => fallback ?? key }),
}))
const run: DesignQualityRun = {
  artifactId: "A",
  artifactHash: "source",
  scenariosHash: "scenes",
  reviewId: "review-1",
  baselineRevision: "R1",
  baselineRevisions: [
    { id: "R1", parentId: null, restoredFrom: null, createdAt: "2026-11-14T00:00:00Z" },
  ],
  deterministicPassed: false,
  findings: [],
  diffs: [
    {
      scenarioId: "empty",
      scenarioTitle: "Empty",
      viewport: { width: 390, height: 844 },
      currentHash: "current",
      baselineHash: "previous",
      changedRatio: 0.5,
      passed: false,
    },
    {
      scenarioId: "error",
      scenarioTitle: "Error",
      viewport: { width: 390, height: 844 },
      currentHash: "error-current",
      passed: false,
    },
  ],
}
function deferred<T>() {
  let resolve!: (v: T) => void
  const promise = new Promise<T>((res) => {
    resolve = res
  })
  return { promise, resolve }
}
function fixture(command: string, args: Record<string, unknown>) {
  if (command === "review_design_artifact_cmd") return Promise.resolve([])
  if (command === "run_design_visual_regression_cmd") return Promise.resolve(run)
  if (command === "get_design_quality_image_cmd") {
    const input = args.input as { side: string; scenarioId: string }
    const hash =
      input.side === "baseline"
        ? "previous"
        : input.scenarioId === "empty"
          ? "current"
          : "error-current"
    return Promise.resolve({ imageHash: hash, dataUrl: `data:image/png;base64,${hash}` })
  }
  if (command === "accept_design_visual_baseline_cmd")
    return Promise.resolve({
      revisionId: "R2",
      revisions: [
        ...run.baselineRevisions,
        { ...run.baselineRevisions[0], id: "R2", parentId: "R1" },
      ],
    })
  if (command === "restore_design_visual_baseline_cmd")
    return Promise.resolve({ revisionId: "R3", revisions: [...run.baselineRevisions] })
  throw new Error(command)
}
beforeEach(() => {
  vi.clearAllMocks()
  transport = { call }
  call.mockImplementation(fixture)
})
afterEach(cleanup)
async function ready() {
  await screen.findByRole("button", { name: "design.review.acceptBaseline" })
}

it("returns keyboard focus to the opener when the review is dismissed", async () => {
  function ReviewHarness() {
    const [opener, setOpener] = useState<HTMLButtonElement | null>(null)
    return (
      <>
        <button disabled={opener !== null} onClick={(event) => setOpener(event.currentTarget)}>
          Open quality review
        </button>
        {opener && (
          <DesignQualityReview artifactId="A" returnFocusTo={opener} onClose={() => setOpener(null)} />
        )}
      </>
    )
  }

  render(<ReviewHarness />)
  const opener = screen.getByRole("button", { name: "Open quality review" })
  fireEvent.click(opener)
  await ready()
  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" })
  await waitFor(() => expect(opener).toHaveFocus())
})

it("loads a selected pair on demand and accepts its saved receipt without recapturing", async () => {
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  expect(call.mock.calls.filter(([cmd]) => cmd === "get_design_quality_image_cmd")).toHaveLength(0)
  fireEvent.click(screen.getByRole("button", { name: /Empty/ }))
  await screen.findByAltText("Empty 本轮截图")
  expect(screen.getByAltText("Empty 审查时基线")).toHaveAttribute(
    "src",
    "data:image/png;base64,previous",
  )
  fireEvent.click(screen.getByRole("button", { name: "design.review.acceptBaseline" }))
  await waitFor(() => expect(success).toHaveBeenCalledOnce())
  expect(call).toHaveBeenCalledWith("accept_design_visual_baseline_cmd", {
    input: {
      artifactId: "A",
      reviewId: "review-1",
      expectedArtifactHash: "source",
      expectedScenariosHash: "scenes",
      expectedBaselineRevision: "R1",
      operationId: expect.stringMatching(/^[a-f0-9]{32}$/),
    },
  })
  expect(
    call.mock.calls.filter(([cmd]) => cmd === "run_design_visual_regression_cmd"),
  ).toHaveLength(1)
  expect(screen.getByRole("button", { name: "design.review.acceptBaseline" })).toBeDisabled()
  fireEvent.click(screen.getByRole("button", { name: /恢复基线/ }))
  await waitFor(() =>
    expect(call).toHaveBeenCalledWith("restore_design_visual_baseline_cmd", {
      artifactId: "A",
      input: {
        artifactId: "A",
        revisionId: "R1",
        expectedRevisionId: "R2",
        operationId: expect.stringMatching(/^[a-f0-9]{32}$/),
      },
    }),
  )
})

it("distinguishes a viewport difference from a missing matching baseline", async () => {
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  expect(screen.getByRole("button", { name: /Empty/ })).toHaveTextContent(
    "design.review.viewportDifference",
  )
  expect(screen.getByRole("button", { name: /Error/ })).toHaveTextContent(
    "design.review.noBaseline",
  )
  expect(screen.queryByText("design.review.visualNeedsBaseline")).not.toBeInTheDocument()
})

it("shows the static finding when identical captures fail the quality check", async () => {
  call.mockImplementation((cmd, args) =>
    cmd === "run_design_visual_regression_cmd"
      ? Promise.resolve({
          ...run,
          diffs: [
            {
              ...run.diffs[0],
              changedRatio: 0,
              meanDelta: 0,
              passed: true,
            },
          ],
          findings: [
            {
              code: "image-missing-alt",
              severity: "error",
              message: "Image missing alt",
            },
          ],
        })
      : fixture(cmd, args),
  )
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  expect(screen.getByRole("button", { name: /Empty/ })).toHaveTextContent("0.00%")
  expect(screen.getByText("design.review.staticFindings")).toBeInTheDocument()
  expect(screen.getByText("Image missing alt")).toBeInTheDocument()
  expect(screen.queryByText("design.review.allClear")).not.toBeInTheDocument()
  expect(screen.queryByText("design.review.visualNeedsBaseline")).not.toBeInTheDocument()
  expect(screen.queryByText("design.review.visualPassed")).not.toBeInTheDocument()
})

it.each([
  [
    "accept",
    "accept_design_visual_baseline_cmd",
    "design.review.acceptBaseline",
    {
      code: "design_baseline_revision_conflict",
    },
  ],
  [
    "restore",
    "restore_design_visual_baseline_cmd",
    /恢复基线/,
    "design_baseline_revision_conflict",
  ],
])(
  "keeps the captures and requires a fresh review after a stale %s",
  async (_, command, button, rejection) => {
    const older = { ...run.baselineRevisions[0], id: "R0" }
    call.mockImplementation((cmd, args) => {
      if (cmd === "run_design_visual_regression_cmd") {
        return Promise.resolve({ ...run, baselineRevisions: [older, ...run.baselineRevisions] })
      }
      if (cmd === command) return Promise.reject(rejection)
      return fixture(cmd, args)
    })
    render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
    await ready()
    fireEvent.click(screen.getByRole("button", { name: /Empty/ }))
    await screen.findByAltText("Empty 本轮截图")
    fireEvent.click(screen.getByRole("button", { name: button }))

    expect(await screen.findByRole("alert")).toHaveTextContent("design.review.baselineConflict")
    expect(screen.getByAltText("Empty 本轮截图")).toBeInTheDocument()
    expect(screen.getByAltText("Empty 审查时基线")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "design.review.acceptBaseline" })).toBeDisabled()
    expect(screen.getByRole("button", { name: /恢复基线/ })).toBeDisabled()
    expect(error).not.toHaveBeenCalled()
    expect(success).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole("button", { name: "重新审查" }))
    await ready()
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    expect(screen.getByRole("button", { name: "design.review.acceptBaseline" })).toBeEnabled()
    expect(screen.getByRole("button", { name: /恢复基线/ })).toBeEnabled()
  },
)

it.each([
  {
    reason: { code: "design_reviewed_scenarios_conflict" },
    message: "design.review.scenariosConflict",
    refreshed: { scenariosHash: "updated-scenes" },
  },
  {
    reason: { code: "design_reviewed_artifact_conflict" },
    message: "design.review.artifactConflict",
    refreshed: { artifactHash: "updated-source" },
  },
  {
    reason: "design_reviewed_artifact_conflict",
    message: "design.review.artifactConflict",
    refreshed: { artifactHash: "updated-source" },
  },
])(
  "keeps the saved comparison and pauses acceptance on $message",
  async ({ reason, message, refreshed }) => {
    const older = { ...run.baselineRevisions[0], id: "R0" }
    const nextRun = { ...run, reviewId: "review-2", ...refreshed }
    call.mockImplementation((cmd, args) => {
      if (cmd === "run_design_visual_regression_cmd") {
        return Promise.resolve({ ...run, baselineRevisions: [older, ...run.baselineRevisions] })
      }
      if (cmd === "accept_design_visual_baseline_cmd") {
        return Promise.reject(reason)
      }
      return fixture(cmd, args)
    })
    render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
    await ready()
    fireEvent.click(screen.getByRole("button", { name: /Empty/ }))
    await screen.findByAltText("Empty 本轮截图")
    fireEvent.click(screen.getByRole("button", { name: "design.review.acceptBaseline" }))
    expect(await screen.findByRole("alert")).toHaveTextContent(message)
    expect(screen.getByAltText("Empty 本轮截图")).toBeInTheDocument()
    expect(screen.getByAltText("Empty 审查时基线")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "design.review.acceptBaseline" })).toBeDisabled()
    expect(screen.getByRole("button", { name: /恢复基线/ })).toBeEnabled()
    expect(error).not.toHaveBeenCalled()

    call.mockImplementation((cmd, args) =>
      cmd === "run_design_visual_regression_cmd" ? Promise.resolve(nextRun) : fixture(cmd, args),
    )
    fireEvent.click(screen.getByRole("button", { name: "重新审查" }))
    await ready()
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "design.review.acceptBaseline" }))
    await waitFor(() => expect(success).toHaveBeenCalledOnce())
    expect(call).toHaveBeenLastCalledWith("accept_design_visual_baseline_cmd", {
      input: {
        artifactId: "A",
        reviewId: "review-2",
        expectedArtifactHash: nextRun.artifactHash,
        expectedScenariosHash: nextRun.scenariosHash,
        expectedBaselineRevision: "R1",
        operationId: expect.stringMatching(/^[a-f0-9]{32}$/),
      },
    })
  },
)

it("allows retry when the server confirms the write did not publish", async () => {
  call.mockImplementation((cmd, args) =>
    cmd === "accept_design_visual_baseline_cmd"
      ? Promise.reject({ code: "design_baseline_not_published" })
      : fixture(cmd, args),
  )
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  fireEvent.click(screen.getByRole("button", { name: "design.review.acceptBaseline" }))
  await waitFor(() => expect(error).toHaveBeenCalledWith("design.review.baselineFailed"))
  expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "design.review.acceptBaseline" })).toBeEnabled()
})

it.each([
  ["accept_design_visual_baseline_cmd", "design.review.acceptBaseline", "baselineAccepted"],
  ["restore_design_visual_baseline_cmd", /恢复基线/, "baselineRestored"],
])(
  "confirms the exact active write after a lost response from %s",
  async (command, button, key) => {
    const earlier = { ...run.baselineRevisions[0], id: "R0" }
    let operationId: string | undefined
    call.mockImplementation((cmd, args) => {
      if (cmd === "run_design_visual_regression_cmd")
        return Promise.resolve({ ...run, baselineRevisions: [earlier, ...run.baselineRevisions] })
      if (cmd === command) {
        operationId = (args.input as { operationId: string }).operationId
        return Promise.reject(new TypeError("connection lost"))
      }
      if (cmd === "get_design_visual_baseline_cmd")
        return Promise.resolve({ ...run, revisionId: "R2", operationId, revisions: [] })
      return fixture(cmd, args)
    })
    render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
    await ready()
    fireEvent.click(screen.getByRole("button", { name: button }))
    await waitFor(() => expect(success).toHaveBeenCalledWith(`design.review.${key}`))
    expect(call).toHaveBeenCalledWith("get_design_visual_baseline_cmd", { artifactId: "A" })
    expect(call.mock.calls.filter(([cmd]) => cmd === command)).toHaveLength(1)
    expect(error).not.toHaveBeenCalled()
  },
)

it("retains captures and pauses writes until a read can distinguish a concurrent update", async () => {
  const earlier = { ...run.baselineRevisions[0], id: "R0" }
  const state = { artifactId: "A", revisionId: "R1", operationId: null, revisions: [] }
  const read = vi
    .fn()
    .mockRejectedValueOnce(new TypeError("offline"))
    .mockResolvedValueOnce(state)
    .mockResolvedValueOnce({ ...state, revisionId: "other", operationId: "different-operation" })
  call.mockImplementation((cmd, args) => {
    if (cmd === "run_design_visual_regression_cmd")
      return Promise.resolve({ ...run, baselineRevisions: [earlier, ...run.baselineRevisions] })
    if (cmd === "accept_design_visual_baseline_cmd")
      return Promise.reject(new TypeError("connection lost"))
    if (cmd === "get_design_visual_baseline_cmd") return read()
    return fixture(cmd, args)
  })
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  fireEvent.click(screen.getByRole("button", { name: /Empty/ }))
  await screen.findByAltText("Empty 本轮截图")
  fireEvent.click(screen.getByRole("button", { name: "design.review.acceptBaseline" }))
  const check = await screen.findByRole("button", { name: "design.review.checkBaseline" })
  await waitFor(() => expect(check).toBeEnabled())
  expect(screen.getByRole("button", { name: "design.review.acceptBaseline" })).toBeDisabled()
  expect(screen.getByRole("button", { name: /恢复基线/ })).toBeDisabled()
  fireEvent.click(check)
  await waitFor(() => expect(check).toBeEnabled())
  expect(screen.getByText("design.review.baselineUnconfirmed")).toBeInTheDocument()
  fireEvent.click(check)
  expect(await screen.findByRole("alert")).toHaveTextContent("design.review.baselineConflict")
  expect(screen.getByAltText("Empty 本轮截图")).toBeInTheDocument()
  expect(success).not.toHaveBeenCalled()
  expect(error).not.toHaveBeenCalled()
  expect(
    call.mock.calls.filter(([cmd]) => cmd === "accept_design_visual_baseline_cmd"),
  ).toHaveLength(1)
})

it.each([
  ["get_design_quality_image_cmd", /Empty/, { code: "design_review_unavailable" }],
  [
    "accept_design_visual_baseline_cmd",
    "design.review.acceptBaseline",
    "design_review_unavailable",
  ],
])("recovers an expired review reported by %s", async (command, button, reason) => {
  const older = { ...run.baselineRevisions[0], id: "R0" }
  let attempts = 0
  call.mockImplementation((cmd, args) => {
    if (cmd === "run_design_visual_regression_cmd") {
      attempts++
      if (attempts === 2) return Promise.reject("visual_scenarios_incomplete")
      return Promise.resolve({
        ...run,
        reviewId: attempts === 1 ? run.reviewId : "review-new",
        baselineRevisions: [older, ...run.baselineRevisions],
      })
    }
    if (cmd === command && attempts === 1) return Promise.reject(reason)
    return fixture(cmd, args)
  })
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  if (command === "accept_design_visual_baseline_cmd") {
    fireEvent.click(screen.getByRole("button", { name: /Empty/ }))
    await screen.findByAltText("Empty 本轮截图")
  }
  fireEvent.click(screen.getByRole("button", { name: button }))
  expect(await screen.findByRole("alert")).toHaveTextContent("design.review.reviewUnavailable")
  expect(screen.getByRole("button", { name: "design.review.acceptBaseline" })).toBeDisabled()
  expect(screen.getByRole("button", { name: /恢复基线/ })).toBeEnabled()
  if (command === "accept_design_visual_baseline_cmd") {
    expect(screen.getByAltText("Empty 本轮截图")).toBeInTheDocument()
  }
  expect(error).not.toHaveBeenCalled()

  fireEvent.click(screen.getByRole("button", { name: "重新审查" }))
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "design.review.visualScenarioIncomplete",
  )
  fireEvent.click(screen.getByRole("button", { name: "重新审查" }))
  await ready()
  expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "design.review.acceptBaseline" }))
  await waitFor(() => expect(success).toHaveBeenCalledOnce())
  expect(call).toHaveBeenLastCalledWith("accept_design_visual_baseline_cmd", {
    input: expect.objectContaining({ reviewId: "review-new" }),
  })
})

it.each(["design_component_preview_unavailable", { code: "design_component_preview_unavailable" }])(
  "reports an uncompiled component and reloads its review after repair (%j)",
  async (reason) => {
    call.mockImplementation((cmd, args) =>
      cmd === "run_design_visual_regression_cmd" ? Promise.reject(reason) : fixture(cmd, args),
    )
    render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "design.review.componentPreviewUnavailable",
    )
    expect(screen.queryByText("design.review.allClear")).not.toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "design.review.acceptBaseline" })).toBeNull()

    call.mockImplementation(fixture)
    fireEvent.click(screen.getByRole("button", { name: "重新审查" }))
    await ready()
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    expect(screen.getByRole("button", { name: "design.review.acceptBaseline" })).toBeEnabled()
  },
)

it("displays missing baselines without requesting a nonexistent image", async () => {
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  fireEvent.click(screen.getByRole("button", { name: /Error/ }))
  await screen.findByAltText("Error 本轮截图")
  expect(call.mock.calls.filter(([cmd]) => cmd === "get_design_quality_image_cmd")).toHaveLength(1)
})

it("ignores late image pairs after selecting another scenario", async () => {
  const pending = deferred<{ imageHash: string; dataUrl: string }>()
  call.mockImplementation((cmd, args) =>
    cmd === "get_design_quality_image_cmd" && args.input.scenarioId === "empty"
      ? pending.promise
      : fixture(cmd, args),
  )
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  fireEvent.click(screen.getByRole("button", { name: /Empty/ }))
  fireEvent.click(screen.getByRole("button", { name: /Error/ }))
  await screen.findByAltText("Error 本轮截图")
  await act(async () =>
    pending.resolve({ imageHash: "current", dataUrl: "data:image/png;base64,old" }),
  )
  expect(screen.queryByAltText("Empty 本轮截图")).not.toBeInTheDocument()
})

it("rejects an image whose returned identity differs from the reviewed capture", async () => {
  call.mockImplementation((cmd, args) =>
    cmd === "get_design_quality_image_cmd"
      ? Promise.resolve({ imageHash: "wrong", dataUrl: "data:image/png;base64,wrong" })
      : fixture(cmd, args),
  )
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  fireEvent.click(screen.getByRole("button", { name: /Empty/ }))
  await screen.findByRole("alert")
  expect(screen.queryByRole("img")).not.toBeInTheDocument()
})

it("does not issue mutations after the active connection changes before rerender", async () => {
  render(<DesignQualityReview artifactId="A" onClose={vi.fn()} />)
  await ready()
  transport = { call: vi.fn() }
  fireEvent.click(screen.getByRole("button", { name: "design.review.acceptBaseline" }))
  expect(call.mock.calls.some(([cmd]) => cmd === "accept_design_visual_baseline_cmd")).toBe(false)
})

it("ignores a late acceptance after closing the dialog", async () => {
  const pending = deferred<{ revisionId: string; revisions: [] }>()
  call.mockImplementation((cmd, args) =>
    cmd === "accept_design_visual_baseline_cmd" ? pending.promise : fixture(cmd, args),
  )
  const close = vi.fn()
  render(<DesignQualityReview artifactId="A" onClose={close} />)
  await ready()
  fireEvent.click(screen.getByRole("button", { name: "design.review.acceptBaseline" }))
  fireEvent.click(screen.getByRole("button", { name: "关闭" }))
  await act(async () => pending.resolve({ revisionId: "R2", revisions: [] }))
  expect(close).toHaveBeenCalledOnce()
  expect(success).not.toHaveBeenCalled()
  expect(error).not.toHaveBeenCalled()
})

it("drops old results on A to B to A remounts", async () => {
  const pending = deferred<DesignQualityRun>()
  let count = 0
  call.mockImplementation((cmd, args) =>
    cmd === "run_design_visual_regression_cmd" && count++ === 0
      ? pending.promise
      : fixture(cmd, args),
  )
  const view = render(<DesignQualityReview key="A-1" artifactId="A" onClose={vi.fn()} />)
  view.rerender(<DesignQualityReview key="B" artifactId="B" onClose={vi.fn()} />)
  view.rerender(<DesignQualityReview key="A-2" artifactId="A" onClose={vi.fn()} />)
  await ready()
  await act(async () => pending.resolve({ ...run, reviewId: "stale-review" }))
  expect(screen.queryByText(/stale-review/)).not.toBeInTheDocument()
})
