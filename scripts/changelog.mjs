import { execFileSync } from "node:child_process"
import { lstatSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { parseArgs, TextDecoder } from "node:util"
import { pathToFileURL } from "node:url"

const directory = "docs/changelog.d"
const changelog = "CHANGELOG.md"
const unreleased = "## [Unreleased]\n"
const categories = [
  "Added",
  "Changed",
  "Deprecated",
  "Removed",
  "Fixed",
  "Security",
  "Documentation",
]
const versionPattern = "(0|[1-9]\\d*)\\.(0|[1-9]\\d*)\\.(0|[1-9]\\d*)"
const fragmentPath = /^docs\/changelog\.d\/([1-9]\d{0,11})\.json$/
const decoder = new TextDecoder("utf-8", { fatal: true })
const maxFragmentBytes = 8192

function requireValue(condition, message) {
  if (!condition) throw new Error(message)
}

function git(...args) {
  return execFileSync("git", args, { maxBuffer: 16 * 1024 * 1024 })
}

function sha(ref) {
  return git("rev-parse", "--verify", "--end-of-options", (ref || "") + "^{commit}")
    .toString()
    .trim()
}

function treeFiles(ref, ...paths) {
  return git("ls-tree", "-rz", ref, "--", ...paths)
    .toString()
    .split("\0")
    .filter(Boolean)
    .map((line) => {
      const separator = line.indexOf("\t")
      const header = line.slice(0, separator)
      const path = line.slice(separator + 1)
      const [mode, type, oid] = header.split(" ")
      return { mode, type, oid, path }
    })
}

function blob(file, limit = 2 * 1024 * 1024) {
  requireValue(
    file?.mode === "100644" && file.type === "blob",
    "Expected regular file: " + (file?.path ?? "(missing)"),
  )
  requireValue(Number(git("cat-file", "-s", file.oid)) <= limit, "File is too large: " + file.path)
  return git("cat-file", "blob", file.oid)
}

function readAt(ref, path) {
  return decoder.decode(blob(treeFiles(ref, path).find((file) => file.path === path)))
}

// JSON.parse validates syntax. Inspect tokens separately to reject repeated keys,
// including keys with escaped spellings, before using the parsed object.
function parseJson(text) {
  let value
  try {
    value = JSON.parse(text)
  } catch {
    throw new Error("Invalid JSON")
  }
  const containers = []
  const tokens = /"(?:\\[\s\S]|[^"\\])*"|[{}[\]:]/g
  for (const token of text.matchAll(tokens)) {
    if (token[0] === "{") containers.push(new Set())
    if (token[0] === "[") containers.push(null)
    if (token[0] === "}" || token[0] === "]") containers.pop()
    if (token[0][0] === '"' && /^\s*:/.test(text.slice(token.index + token[0].length))) {
      const keys = containers.at(-1)
      const key = JSON.parse(token[0])
      requireValue(keys && !keys.has(key), "Duplicate JSON key")
      keys.add(key)
    }
  }
  return value
}

function record(value, keys) {
  return (
    value &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    Object.keys(value).every((key) => keys.includes(key))
  )
}

function singleLine(text) {
  return (
    typeof text === "string" &&
    text.length > 0 &&
    text.length <= 600 &&
    text === text.trim() &&
    !/[\x00-\x1f\x7f\u2028\u2029]/.test(text)
  )
}

export function parseFragment(path, bytes) {
  const match = fragmentPath.exec(path)
  requireValue(match, "Expected docs/changelog.d/<PR>.json")
  requireValue(bytes.length <= maxFragmentBytes, "Fragment is too large")
  const pr = Number(match[1])
  const value = parseJson(decoder.decode(bytes))
  if (record(value, ["skip", "reason"]) && value.skip === "internal" && singleLine(value.reason)) {
    return { pr, entries: [] }
  }
  requireValue(
    record(value, ["entries"]) &&
      Array.isArray(value.entries) &&
      value.entries.length > 0 &&
      value.entries.length <= 16,
    "Expected one to sixteen changelog entries or a reason to skip",
  )
  const ids = new Set()
  const descriptions = new Set()
  const entries = value.entries.map((entry) => {
    requireValue(record(entry, ["id", "type", "text", "breaking"]), "Invalid changelog entry")
    const { id, type, text, breaking } = entry
    requireValue(
      typeof id === "string" &&
        /^[a-z][a-z0-9-]{0,47}$/.test(id) &&
        categories.includes(type) &&
        (breaking === undefined || typeof breaking === "boolean") &&
        singleLine(text) &&
        !/^(?:#{1,6}\s|[-*+]\s)|\(#\d+\)$/.test(text) &&
        !/[<>]/.test(text.replace(/`[^`]*`/g, "")),
      "Invalid changelog entry",
    )
    const description = type + "\0" + text
    requireValue(!ids.has(id) && !descriptions.has(description), "Duplicate changelog entry")
    ids.add(id)
    descriptions.add(description)
    return { pr, id, type, text: breaking ? "**破坏性变更** — " + text : text }
  })
  return { pr, entries }
}

export function splitChangelog(text) {
  const index = text.indexOf("\n" + unreleased)
  requireValue(
    index >= 0 && text.indexOf("\n" + unreleased, index + 1) < 0,
    "Expected one [Unreleased] section",
  )
  const end = index + 1 + unreleased.length
  const firstVersion = /^## \[[^\]\n]+\]/m.exec(text.slice(end))
  requireValue(firstVersion, "Expected existing release history")
  return {
    intro: text.slice(0, end),
    pending: text.slice(end, end + firstVersion.index),
    history: text.slice(end + firstVersion.index),
  }
}

export function legacyEntries(pending) {
  let type
  const entries = []
  for (const line of pending.split("\n")) {
    if (!line.trim()) continue
    if (line.startsWith("### ") && categories.includes(line.slice(4))) {
      type = line.slice(4)
      continue
    }
    const match = /^- (.+) \(#([1-9]\d{0,11})\)$/.exec(line)
    requireValue(
      type && match,
      "Unrecognized legacy changelog entry; review its category and PR reference",
    )
    entries.push({ type, pr: Number(match[2]), text: match[1], id: "" })
  }
  return entries
}

function fragmentsAt(ref) {
  return treeFiles(ref, directory)
    .filter(({ path, mode }) => !(path === directory + "/README.md" && mode === "100644"))
    .map((file) => {
      requireValue(fragmentPath.test(file.path), "Unexpected path in docs/changelog.d")
      try {
        return { ...file, ...parseFragment(file.path, blob(file, maxFragmentBytes)) }
      } catch (error) {
        throw new Error(file.path + ": " + error.message)
      }
    })
}

export function renderEntries(legacy, fragments) {
  const fragmentPRs = new Set(fragments.map(({ pr }) => pr))
  requireValue(
    !legacy.some(({ pr }) => fragmentPRs.has(pr)),
    "PR appears in both the legacy changelog and fragments",
  )
  const entries = [...legacy, ...fragments.flatMap((item) => item.entries)]
  const lines = []
  for (const type of categories) {
    const group = entries
      .filter((entry) => entry.type === type)
      .sort((a, b) => b.pr - a.pr || (a.id < b.id ? -1 : Number(a.id > b.id)))
    if (!group.length) continue
    lines.push("### " + type, "")
    const seen = new Set()
    for (const entry of group) {
      const line = "- " + entry.text + " (#" + entry.pr + ")"
      requireValue(!seen.has(line), "Duplicate changelog line")
      seen.add(line)
      lines.push(line)
    }
    lines.push("")
  }
  return lines.join("\n")
}

function validDate(date) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date ?? "")) return false
  const parsed = new Date(date + "T00:00:00Z")
  return !Number.isNaN(parsed.valueOf()) && parsed.toISOString().slice(0, 10) === date
}

function versionParts(version) {
  requireValue(
    typeof version === "string" && new RegExp("^" + versionPattern + "$").test(version),
    "Expected a stable X.Y.Z version",
  )
  const parts = version.split(".").map(Number)
  requireValue(parts.every(Number.isSafeInteger), "Invalid version")
  return parts
}

export function renderRelease(baseText, fragments, version, date) {
  versionParts(version)
  requireValue(validDate(date), "Expected a valid release date (YYYY-MM-DD)")
  const { intro, pending, history } = splitChangelog(baseText)
  requireValue(
    !history.split("\n").some((line) => line.startsWith("## [" + version + "]")),
    "Release version is already in CHANGELOG.md",
  )
  const body = renderEntries(legacyEntries(pending), fragments)
  return intro + "\n## [" + version + "] - " + date + "\n\n" + (body ? body + "\n" : "") + history
}

function releaseIdentity(text) {
  const { pending, history } = splitChangelog(text)
  requireValue(!pending.trim(), "A release must have an empty [Unreleased] section")
  const header = history.split("\n", 1)[0]
  const match = /^## \[([^\]]+)\] - (\d{4}-\d{2}-\d{2})$/.exec(header)
  requireValue(match && validDate(match[2]), "Expected release heading with date")
  versionParts(match[1])
  return {
    version: match[1],
    date: match[2],
    anchor:
      "#" +
      header
        .slice(3)
        .replace(/[[\].]/g, "")
        .replaceAll(" ", "-"),
  }
}

function notesFiles(version) {
  const tag = "v" + version
  return ["", ".en"].map((suffix) => "docs/release-notes/" + tag + suffix + ".md")
}

const blobPrefix = "https://github.com/shiwenwen/hope-agent/blob/"

function verifyNotes(read, release) {
  const [zh, en] = notesFiles(release.version)
  const prefix = blobPrefix + "v" + release.version + "/"
  for (const [path, sibling] of [
    [zh, en],
    [en, zh],
  ]) {
    const text = read(path)
    const links = [...text.matchAll(/\]\(([^)\s]+)\)/g)].map((match) => match[1])
    requireValue(
      text.trim() &&
        links.includes(prefix + sibling) &&
        links.includes(prefix + changelog + release.anchor),
      "Missing pinned language switch or changelog link in " + path,
    )
    requireValue(
      links.every(
        (link) =>
          /^https:\/\//.test(link) && (!link.startsWith(blobPrefix) || link.startsWith(prefix)),
      ),
      "Relative or unpinned repository link in " + path,
    )
  }
}

function verifyReleaseTree(read, fragments) {
  const release = releaseIdentity(read(changelog))
  requireValue(
    parseJson(read("package.json")).version === release.version,
    "CHANGELOG and package.json versions differ",
  )
  requireValue(fragments.length === 0, "Unconsumed changelog fragments")
  verifyNotes(read, release)
  return release
}

function releaseSource(base, version, date, result) {
  const text = readAt(base, changelog)
  const { intro, pending, history } = splitChangelog(text)
  const prefix = "## [" + version + "] - "
  if (!history.startsWith(prefix)) return text

  // The release PR has landed, but a late PR added entries before tagging.
  // Rebuild the top section only while the release tag does not exist.
  const tag = "v" + version
  if (git("tag", "--list", tag).toString().trim()) {
    // A push check may be rerun after the release has been tagged. Its
    // committed payload must match the tagged changelog byte for byte.
    requireValue(
      result && result(changelog) === readAt(sha("refs/tags/" + tag), changelog),
      "Cannot change a tagged release: " + tag,
    )
  }
  const endOfHeading = history.indexOf("\n")
  requireValue(
    history.slice(0, endOfHeading) === prefix + date,
    "Keep the original date when completing a release",
  )
  const body = history.slice(endOfHeading + 1)
  const next = /^## \[[^\]\n]+\]/m.exec(body)
  requireValue(next, "Expected previous release history")
  return intro + pending + body.slice(0, next.index) + body.slice(next.index)
}

function verifyRelease(read, fragments, base, tag, checkCommittedResult = false) {
  const release = verifyReleaseTree(read, fragments)
  requireValue(tag === "v" + release.version, "Release tag mismatch")
  const baseText = releaseSource(
    base,
    release.version,
    release.date,
    checkCommittedResult ? read : undefined,
  )
  const baseFragments = fragmentsAt(base)
  const expected = renderRelease(baseText, baseFragments, release.version, release.date)
  requireValue(read(changelog) === expected, "Release CHANGELOG differs from reproducible output")
  return release
}

function readWorktree(path) {
  requireValue(lstatSync(path).isFile(), "Expected regular file: " + path)
  return readFileSync(path)
}

function verifyWorkingFragmentPaths(expectedPaths = new Map()) {
  requireValue(lstatSync(directory).isDirectory(), "Expected a changelog fragment directory")
  const pending = readdirSync(directory).filter((name) => name !== "README.md")
  requireValue(
    pending.every((name) => expectedPaths.has(directory + "/" + name)),
    "Unexpected or unconsumed working changelog fragment",
  )
}

function build(base, date) {
  const fragments = fragmentsAt(base)
  const baseText = readAt(base, changelog)
  const version = parseJson(decoder.decode(readWorktree("package.json"))).version
  const expected = renderRelease(releaseSource(base, version, date), fragments, version, date)
  const current = decoder.decode(readWorktree(changelog))
  requireValue(
    current === baseText || current === expected,
    "Working changelog differs from source and expected output",
  )
  const expectedPaths = new Map(fragments.map((file) => [file.path, file]))
  verifyWorkingFragmentPaths(expectedPaths)
  for (const file of fragments) {
    let bytes
    try {
      bytes = readWorktree(file.path)
    } catch (error) {
      if (error.code === "ENOENT" && current === expected) continue
      throw error
    }
    requireValue(
      bytes.equals(blob(file, maxFragmentBytes)),
      "Working fragment differs from source: " + file.path,
    )
  }
  if (current !== expected) {
    const temporary = changelog + ".render-" + process.pid
    writeFileSync(temporary, expected, { flag: "wx" })
    try {
      renameSync(temporary, changelog)
    } finally {
      rmSync(temporary, { force: true })
    }
  }
  for (const { path } of fragments) rmSync(path, { force: true })
}

function changedPaths(base, head) {
  return git("diff", "--no-renames", "--name-only", "-z", base, head)
    .toString()
    .split("\0")
    .filter(Boolean)
}

function documentationOnly(paths) {
  return paths.every(
    (path) =>
      /^(?:docs\/.*\.md|(?:CONTRIBUTING|README)(?:\.[\w-]+)?\.md)$/.test(path) &&
      !path.startsWith("docs/release-notes/"),
  )
}

function releasePaths(paths, version) {
  const notes = notesFiles(version)
  return paths.every(
    (path) =>
      path === changelog ||
      notes.includes(path) ||
      fragmentPath.test(path) ||
      /^(?:package\.json|Cargo\.lock|Cargo\.toml|src-tauri\/(?:Cargo\.toml|tauri(?:\.[\w-]+)?\.conf\.json)|crates\/ha-[\w-]+\/Cargo\.toml)$/.test(
        path,
      ),
  )
}

function checkReleaseTransition(base, branch, paths, read, fragments, landed) {
  const version = parseJson(read("package.json")).version
  const oldVersion = parseJson(readAt(base, "package.json")).version
  const [major, minor, patch] = versionParts(version)
  const [oldMajor, oldMinor, oldPatch] = versionParts(oldVersion)
  const maintenance = branch !== "refs/heads/main"
  const advances =
    major > oldMajor ||
    (major === oldMajor && minor > oldMinor) ||
    (major === oldMajor && minor === oldMinor && patch > oldPatch)
  if (version === oldVersion) {
    requireValue(
      paths.every(
        (path) =>
          path === changelog || notesFiles(version).includes(path) || fragmentPath.test(path),
      ),
      "Release completion can only update notes and consume pending entries",
    )
    requireValue(
      fragmentsAt(base).length > 0 || splitChangelog(readAt(base, changelog)).pending.trim(),
      "No new changelog entries to consume",
    )
  }
  requireValue(
    (advances || version === oldVersion) &&
      (maintenance
        ? branch === "refs/heads/release/v" + major + "." + minor &&
          major === oldMajor &&
          minor === oldMinor
        : patch === 0),
    "Release version does not advance the target release line",
  )
  requireValue(releasePaths(paths, version), "A release PR must only contain release files")
  verifyRelease(read, fragments, base, "v" + version, landed)
}

function fileBytesEqual(base, head, file) {
  const before = treeFiles(base, file)[0]
  const after = treeFiles(head, file)[0]
  return before?.oid === after?.oid && before?.mode === after?.mode
}

function checkTransition(base, head, branch, { pr, landed = false } = {}) {
  const paths = changedPaths(base, head)
  const read = (path) => readAt(head, path)
  const fragments = fragmentsAt(head)
  const baseFragments = fragmentsAt(base)
  const edits = new Set(paths.filter((path) => fragmentPath.test(path)))
  const prior = new Set(baseFragments.map(({ path }) => path))
  for (const path of paths.filter((path) => path.startsWith(directory + "/"))) {
    requireValue(
      path === directory + "/README.md" || fragmentPath.test(path),
      "Unexpected path in docs/changelog.d",
    )
  }
  const consumesOnlyInternalFragments =
    fragments.length === 0 &&
    baseFragments.length > 0 &&
    baseFragments.every(({ entries }) => entries.length === 0)
  if (!fileBytesEqual(base, head, changelog) || consumesOnlyInternalFragments) {
    checkReleaseTransition(base, branch, paths, read, fragments, landed)
    return true
  }
  requireValue(
    !paths.some((path) => path.startsWith("docs/release-notes/")),
    "Versioned release notes change requires a release PR",
  )
  if (paths.includes("package.json")) {
    requireValue(
      parseJson(read("package.json")).version === parseJson(readAt(base, "package.json")).version,
      "A version bump requires a generated release changelog",
    )
  }
  for (const path of edits) {
    requireValue(
      !prior.has(path) && fragments.some((fragment) => fragment.path === path),
      "Ordinary PRs may only add new changelog fragments",
    )
  }
  renderEntries(legacyEntries(splitChangelog(read(changelog)).pending), fragments)
  if (pr !== undefined) {
    requireValue(
      [...edits].every((path) => path === directory + "/" + pr + ".json"),
      "Fragment file must match this PR number",
    )
    requireValue(
      edits.size === 1 || documentationOnly(paths),
      "Add a changelog fragment or explain why this change is internal",
    )
  }
  return false
}

function eventSha(value) {
  requireValue(
    typeof value === "string" && /^[0-9a-f]{40}$/.test(value),
    "Missing or invalid event commit",
  )
  return sha(value)
}

function checkEvent(strict) {
  const event = parseJson(readFileSync(process.env.GITHUB_EVENT_PATH, "utf8"))
  const head = eventSha(process.env.GITHUB_SHA)
  fragmentsAt(head)
  if (!strict) return
  const eventName = process.env.GITHUB_EVENT_NAME
  if (eventName === "pull_request") {
    const base = eventSha(event.pull_request.base.sha)
    const source = eventSha(event.pull_request.head.sha)
    const parents = git("show", "-s", "--format=%P", head).toString().trim()
    requireValue(
      parents === base + " " + source,
      "Pull request merge commit does not match event parents",
    )
    requireValue(Number.isSafeInteger(event.number) && event.number > 0, "Missing PR number")
    // Check the source delta too so the merge result cannot hide a change to
    // attribution or an attempted overwrite of another PR's fragment.
    const release = checkTransition(base, head, "refs/heads/" + event.pull_request.base.ref, {
      pr: event.number,
    })
    if (!release) {
      const ancestor = git("merge-base", base, source).toString().trim()
      requireValue(
        fileBytesEqual(ancestor, source, changelog),
        "Restore the PR's changelog edits to their merge-base contents",
      )
      const touched = changedPaths(ancestor, source).filter((path) => fragmentPath.test(path))
      requireValue(
        touched.every((path) => path === directory + "/" + event.number + ".json"),
        "Fragment file must match this PR number",
      )
    }
    return
  }
  if (eventName === "merge_group") {
    requireValue(event.merge_group.head_sha === head, "Merge group SHA does not match the event")
    checkTransition(eventSha(event.merge_group.base_sha), head, event.merge_group.base_ref)
    return
  }
  requireValue(
    eventName === "push" && event.after === head,
    "Unsupported or inconsistent changelog event",
  )
  if (event.before === "0".repeat(40)) return // A new maintenance branch starts from an existing tree.
  let base = eventSha(event.before)
  const commits = git("rev-list", "--first-parent", "--reverse", base + ".." + head)
    .toString()
    .trim()
    .split("\n")
    .filter(Boolean)
  for (const commit of commits) {
    requireValue(
      git("rev-parse", commit + "^1")
        .toString()
        .trim() === base,
      "Push does not follow the target history",
    )
    checkTransition(base, commit, event.ref, { landed: true })
    base = commit
  }
  requireValue(base === head, "Push does not reach the expected commit")
}

function main(argv) {
  const [command, ...args] = argv
  const { values } = parseArgs({
    args,
    options: {
      base: { type: "string" },
      date: { type: "string" },
      ref: { type: "string", default: "HEAD" },
      strict: { type: "boolean" },
      tag: { type: "string" },
    },
  })
  const ref = sha(values.base ?? values.ref)
  switch (command) {
    case "preview": {
      const { pending } = splitChangelog(readAt(ref, changelog))
      const output = renderEntries(legacyEntries(pending), fragmentsAt(ref))
      console.log(unreleased + (output ? "\n" + output : ""))
      break
    }
    case "check":
      fragmentsAt(ref)
      break
    case "check-event":
      checkEvent(Boolean(values.strict))
      break
    case "build":
      requireValue(values.base, "Build requires --base")
      build(ref, values.date)
      break
    case "check-release": {
      requireValue(values.base, "Release verification requires --base")
      const read = (path) => decoder.decode(readWorktree(path))
      verifyWorkingFragmentPaths()
      const release = verifyRelease(read, [], ref, values.tag)
      console.log("Changelog verified for v" + release.version)
      break
    }
    case "check-tag": {
      const release = verifyReleaseTree((path) => readAt(ref, path), fragmentsAt(ref))
      requireValue(values.tag === "v" + release.version, "Release tag mismatch")
      break
    }
    default:
      throw new Error("Expected preview, check, check-event, build, check-release or check-tag")
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main(process.argv.slice(2))
  } catch (error) {
    console.error("[changelog] " + error.message)
    process.exitCode = 1
  }
}
