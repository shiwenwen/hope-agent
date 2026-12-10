// Loaded by the fixture build only. Uses the app's own Tauri bridge and visible controls.
const projectTitle = "Native M4 visual review fixture"
const artifactTitle = "Cart state fixture"
const reviewLabel = "质量审查（可访问性/内容）"
const scenarioTitles = { empty: "Empty cart", error: "Error cart" }
const sizes = [[1440, 900], [768, 1024], [390, 844]]
const dialog = () => document.querySelector('[role="dialog"]')
const text = () => dialog()?.innerText ?? ""

function check(value, message) {
  if (!value) throw new Error(message)
  return value
}

function ipc(command, args) {
  return window.__TAURI_INTERNALS__.invoke(command, args)
}

async function until(description, get, limit = 30_000) {
  const deadline = Date.now() + limit
  do {
    const result = await get()
    if (result) return result
    await new Promise(resolve => setTimeout(resolve, 100))
  } while (Date.now() < deadline)
  throw new Error(description + " did not become ready")
}

async function click(label, matches = el => [el.innerText?.trim(), el.title, el.getAttribute("aria-label")].includes(label)) {
  const button = await until(label, () => [...document.querySelectorAll('button,[role="button"]')]
    .find(el => !el.disabled && el.getClientRects().length && matches(el)))
  button.focus()
  button.click()
}

async function record(value) {
  await ipc("frontend_log", {
    level: "info", category: "design", source: "native_m4_fixture",
    message: JSON.stringify(value),
  })
}

async function saveScenarios(artifactId) {
  await click("预览场景清单")
  const editor = await until("scenario editor", () => dialog()?.querySelector("textarea"))
  const manifest = JSON.parse(editor.value)
  manifest.scenarios = Object.entries(scenarioTitles).map(([id, title]) => ({
    id, title, route: "/", state: { status: id }, viewportIds: [],
    ready: { selector: "#status", text: id },
  }))
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set.call(
    editor, JSON.stringify(manifest, null, 2)
  )
  editor.dispatchEvent(new Event("input", { bubbles: true }))
  await click("保存")
  await until("saved scenario editor", () => !dialog() && document.body.innerText.includes("Empty cart"))
  const saved = await ipc("get_design_scenarios_cmd", { artifactId })
  check(saved.manifest.scenarios.map(scenario => scenario.id).join(",") === "empty,error", "saved scenario identities differ")
}

async function review(previousId) {
  await click(previousId ? "重新审查" : reviewLabel)
  return until("visual review ID", () => {
    const id = text().match(/截图版本 [\da-f]+\s*·\s*([\da-f-]{36})/i)?.[1]
    return id && id !== previousId && id
  }, 90_000)
}

async function pairs(artifactId, reviewId, identical) {
  const evidence = []
  for (const [scenarioId, title] of Object.entries(scenarioTitles)) {
    for (const [width, height] of sizes) {
      const viewport = { width, height }
      const label = width + "×" + height
      const input = { artifactId, reviewId, scenarioId, viewport }
      const [current, baseline] = await Promise.all([
        ipc("get_design_quality_image_cmd", { input: { ...input, side: "current" } }),
        ipc("get_design_quality_image_cmd", { input: { ...input, side: "baseline" } }),
      ])
      check((current.imageHash === baseline.imageHash) === identical, "unexpected pixel identity")
      await click(title + " " + label, el => el.innerText?.startsWith(title) && el.innerText.replace(/\s/g, "").includes(label))
      await until("decoded pair " + title + " " + label, () => {
        const images = [...(dialog()?.querySelectorAll("img") ?? [])]
        return images.length === 2 && images.every((img, i) =>
          img.complete && img.naturalWidth === width && img.naturalHeight === height &&
          img.alt === title + (i === 0 ? " 本轮截图" : " 审查时基线") &&
          img.currentSrc === (i === 0 ? current.dataUrl : baseline.dataUrl)
        )
      })
      evidence.push({ scenarioId, viewport, current: current.imageHash, baseline: baseline.imageHash })
    }
  }
  return evidence
}

async function execute() {
  check(typeof window.__TAURI_INTERNALS__?.invoke === "function", "Tauri IPC unavailable")
  check(navigator.userAgent.includes("AppleWebKit") && !navigator.userAgent.includes("Chrome"), "expected native WebKit")
  const runtime = { userAgent: navigator.userAgent, origin: location.href, screen: [innerWidth, innerHeight] }
  await record({ step: "started", runtime })
  let project = (await ipc("list_design_projects_cmd")).find(item => item.title === projectTitle)
  const fresh = !project
  if (fresh) project = await ipc("create_design_project_cmd", { input: { title: projectTitle } })
  const artifacts = await ipc("list_design_artifacts_cmd", { projectId: project.id })
  const artifact = fresh ? await ipc("create_design_artifact_cmd", { input: {
    projectId: project.id, kind: "web", title: artifactTitle,
    bodyHtml: '<main><h1>Cart state</h1><p id="status">initial</p><button></button></main>',
    css: 'main { padding: 28px; min-height: 260px; color: #101010; } #status { font-size: 32px; }',
    js: "window.addEventListener('ds_scenario', e => { const s=e.detail.state.status; document.querySelector('#status').textContent=s; document.querySelector('main').style.background=s==='empty'?'lightblue':'tomato'; });",
  } }) : artifacts.find(item => item.title === artifactTitle)
  const artifactId = check(artifact?.id, "missing fixture artifact")
  check(["ready", "needs_review"].includes(artifact.status), "unexpected fixture status: " + artifact.status)
  await record({ step: "artifact", artifactId, status: artifact.status, fresh })
  const state = () => ipc("get_design_visual_baseline_cmd", { artifactId })
  await click("设计空间")
  await click(projectTitle)
  await click(artifactTitle)
  if (fresh) {
    await saveScenarios(artifactId)
    await record({ step: "scenarios", artifactId, count: 2 })
    const originalReview = await review()
    await click("接受为基线")
    await until("first acceptance", () => document.body.innerText.includes("已接受当前画面为视觉基线"))
    const original = await state()
    check(original.revisionId && original.operationId, "first revision missing IPC readback")
    const updated = await ipc("patch_design_page_style_cmd", { id: artifactId, props: { "background-color": "#202050" } })
    check(updated.currentVersion > artifact.currentVersion, "style patch did not publish a new artifact version")
    const changedReview = await review(originalReview)
    const compared = await pairs(artifactId, changedReview, false)
    await click("接受为基线")
    await until("second acceptance", () => document.body.innerText.includes("已接受当前画面为视觉基线"))
    const accepted = await until("second active revision from IPC", async () => {
      const active = await state()
      return active.revisionId && active.revisionId !== original.revisionId && active
    })
    check(accepted.operationId !== original.operationId, "second operation missing IPC readback")
    await record({ step: "seed", projectId: project.id, artifactId, runtime, original, accepted, originalReview, changedReview, compared })
    return
  }
  const before = await state()
  const original = check(before.revisions.find(r => r.id === before.revisions.find(r => r.id === before.revisionId)?.parentId), "no original revision")
  const replayReview = await review()
  const compared = await pairs(artifactId, replayReview, true)
  check(text().includes("有按钮或链接缺少可访问名称"), "static finding missing after zero-difference review")
  await click("恢复基线 " + original.id.slice(0, 8), el =>
    el.innerText?.startsWith("恢复基线") && el.innerText.includes(original.id.slice(0, 8))
  )
  await until("restore notification", () => document.body.innerText.includes("已恢复所选基线"))
  const restored = await state()
  check(restored.revisions.find(r => r.id === restored.revisionId)?.restoredFrom === original.id, "restore did not activate expected revision")
  const confirmationReview = await review(replayReview)
  const restoredPairs = await pairs(artifactId, confirmationReview, false)
  await record({ step: "reopen", runtime, before, restored, replayReview, confirmationReview, compared, restoredPairs })
}

execute().catch(async error => {
  await record({ step: "error", message: String(error), dialog: text().slice(0, 1800), visible: document.body.innerText.slice(0, 1800) })
})
