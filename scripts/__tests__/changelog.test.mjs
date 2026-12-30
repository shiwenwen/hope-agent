import assert from "node:assert/strict"
import { spawnSync, execFileSync } from "node:child_process"
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { fileURLToPath } from "node:url"
import test from "node:test"
import { parseFragment, renderRelease } from "../changelog.mjs"

const script = fileURLToPath(new URL("../changelog.mjs", import.meta.url))
const entry = { id: "message", type: "Fixed", text: "保留 Telegram 附件说明。" }
const pending =
  "# Changelog\n\n## [Unreleased]\n\n### Security\n\n- 修复 Linux 桌面启动。 (#1008)\n\n"
const history =
  "## [0.84.0] - 2026-12-29\n\n### Added\n\n- 原始内容。 (#992)\n\n" +
  "### Fixed\n\n- 同一 PR 的另一条。 (#992)\n"
const baseLog = pending + history
const directory = "docs/changelog.d"
const pathFor = (number) => directory + "/" + number + ".json"
const encode = (value) => JSON.stringify(value)

function fixture(t) {
  const cwd = mkdtempSync(join(tmpdir(), "hope-changelog-"))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const fixtureEnv = { ...process.env }
  const localVariables = execFileSync("git", ["rev-parse", "--local-env-vars"], {
    encoding: "utf8",
  })
  for (const variable of localVariables.trim().split("\n")) delete fixtureEnv[variable]
  const git = (...args) =>
    execFileSync("git", args, { cwd, encoding: "utf8", env: fixtureEnv }).trim()
  const write = (path, content) => {
    const dest = join(cwd, path)
    mkdirSync(dirname(dest), { recursive: true })
    writeFileSync(dest, content)
  }
  const commit = (message) => {
    git("add", "-A")
    git("commit", "-qm", message)
    return git("rev-parse", "HEAD")
  }
  const command = (args, env) =>
    spawnSync(process.execPath, [script, ...args], {
      cwd,
      encoding: "utf8",
      env: { ...fixtureEnv, ...env },
    })
  const event = (name, sha, payload) => {
    write(".git/event.json", encode(payload))
    return command(["check-event", "--strict"], {
      GITHUB_SHA: sha,
      GITHUB_EVENT_PATH: join(cwd, ".git/event.json"),
      GITHUB_EVENT_NAME: name,
    })
  }
  const pr = (number, base, source, target = "main") => {
    const merge = git(
      "commit-tree",
      source + "^{tree}",
      "-p",
      base,
      "-p",
      source,
      "-m",
      "Merge fixture",
    )
    return event("pull_request", merge, {
      number,
      pull_request: { base: { sha: base, ref: target }, head: { sha: source } },
    })
  }
  const notes = (version, day) => {
    const stem = "docs/release-notes/v" + version
    const prefix = "https://github.com/shiwenwen/hope-agent/blob/v" + version + "/"
    const changelog =
      "[Changes](" + prefix + "CHANGELOG.md#" + version.replaceAll(".", "") + "---" + day + ")"
    write(stem + ".md", "# 变更\n\n[English](" + prefix + stem + ".en.md)\n\n" + changelog + "\n")
    write(stem + ".en.md", "# Release\n\n[中文](" + prefix + stem + ".md)\n\n" + changelog + "\n")
  }
  git("init", "-qb", "main", "--template=")
  git("config", "user.name", "Fixture")
  git("config", "user.email", "fixture@example.invalid")
  git("config", "commit.gpgsign", "false")
  git("config", "core.hooksPath", "/dev/null")
  write("CHANGELOG.md", baseLog)
  write("package.json", encode({ version: "0.84.0" }))
  write(directory + "/README.md", "Fixture")
  return { cwd, git, write, commit, command, event, pr, notes, base: commit("Initial") }
}

function succeeds(result) {
  assert.equal(result.status, 0, result.stderr || result.stdout)
}

function rejects(result, pattern) {
  assert.equal(result.status, 1)
  assert.match(result.stderr, pattern)
}

test("preserves history, reads legacy input, and sorts multiple entries for one PR", () => {
  const fragment = parseFragment(
    pathFor(1010),
    Buffer.from(
      encode({
        entries: [
          entry,
          { ...entry, type: "Added" },
          { ...entry, id: "metadata", text: "保留附件元数据。" },
        ].map((item, index) => (index === 1 ? { ...item, id: "extra" } : item)),
      }),
    ),
  )
  const rendered = renderRelease(baseLog, [fragment], "0.85.0", "2027-01-02")
  assert.equal(rendered, renderRelease(baseLog, [fragment], "0.85.0", "2027-01-02"))
  assert.ok(rendered.endsWith(history))
  assert.equal([...rendered.matchAll(/\(#1010\)/g)].length, 3)
  assert.equal([...rendered.matchAll(/\(#1008\)/g)].length, 1)
  assert.throws(
    () => renderRelease(baseLog, [{ ...fragment, pr: 1008 }], "0.85.0", "2027-01-02"),
    /both/,
  )
  assert.throws(() => renderRelease(baseLog, [], "0.85.0", "2027-02-29"), /date/)
})

test("rejects malformed, repeated and misdirected fragment data", () => {
  assert.throws(() => parseFragment(pathFor("01"), Buffer.from("{}")), /Expected/)
  assert.throws(
    () => parseFragment(pathFor(42), Buffer.from('{"entries":[],"entri\\u0065s":[]}')),
    /Duplicate/,
  )
  for (const fragment of [
    { entries: [null] },
    { entries: [entry, entry] },
    { entries: [{ ...entry, text: "line 1\nline 2" }] },
    { entries: [{ ...entry, text: "text. (#7)" }] },
    { entries: [{ ...entry, text: "<div>HTML</div>" }] },
    { entries: [{ ...entry, type: "invalid" }] },
    { skip: "internal" },
    { skip: "internal", entries: [entry] },
  ])
    assert.throws(() => parseFragment(pathFor(42), Buffer.from(encode(fragment))))
  assert.deepEqual(
    parseFragment(pathFor(42), Buffer.from('{"skip":"internal","reason":"内部测试"}')).entries,
    [],
  )
})

test("validates PR attribution and files at the GitHub merge commit", (t) => {
  const f = fixture(t)
  f.write("app.js", "change")
  const missing = f.commit("Missing fragment")
  rejects(f.pr(12, f.base, missing), /Add a changelog fragment/)
  f.write(pathFor(12), encode({ entries: [entry] }))
  const good = f.commit("Add fragment")
  succeeds(f.pr(12, f.base, good))
  rejects(f.pr(13, f.base, good), /PR number/)
  f.write(pathFor(12), encode({ entries: [{ ...entry, text: "Overwrite" }] }))
  const overwrite = f.commit("Overwrite")
  rejects(f.pr(13, good, overwrite), /PR number|only add/)
  f.write("CHANGELOG.md", baseLog.replace("原始内容", "错误版本"))
  rejects(f.pr(13, overwrite, f.commit("Wrong historical version")), /version|release|history/i)
})

test("rechecks grouped content and multi-commit pushes", (t) => {
  const f = fixture(t)
  f.write(pathFor(12), encode({ entries: [entry] }))
  const first = f.commit("First entry")
  f.write(pathFor(13), encode({ skip: "internal", reason: "内部整理" }))
  const second = f.commit("Second entry")
  succeeds(
    f.event("merge_group", second, {
      merge_group: { base_sha: f.base, head_sha: second, base_ref: "refs/heads/main" },
    }),
  )
  succeeds(f.event("push", second, { before: f.base, after: second, ref: "refs/heads/main" }))
  succeeds(
    f.event("push", second, {
      before: "0".repeat(40),
      after: second,
      ref: "refs/heads/release/v0.84",
    }),
  )
  rmSync(join(f.cwd, pathFor(12)))
  const drop = f.commit("Drop prior entry")
  rejects(
    f.event("merge_group", drop, {
      merge_group: { base_sha: first, head_sha: drop, base_ref: "refs/heads/main" },
    }),
    /only add/,
  )
})

test("build, release CI and tag validation use the same generated result", (t) => {
  const f = fixture(t)
  f.write(pathFor(1010), encode({ entries: [entry] }))
  const releaseBase = f.commit("Pending changes")
  const date = "2027-01-03"
  f.write("package.json", encode({ version: "0.85.0" }))
  f.notes("0.85.0", date)
  const build = ["build", "--base", releaseBase, "--date", date]
  succeeds(f.command(build))
  succeeds(f.command(build))
  assert.ok(readFileSync(join(f.cwd, "CHANGELOG.md"), "utf8").endsWith(history))
  succeeds(f.command(["check-release", "--base", releaseBase, "--tag", "v0.85.0"]))
  const release = f.commit("Release")
  succeeds(f.pr(1011, releaseBase, release))
  succeeds(f.command(["check-tag", "--tag", "v0.85.0"]))
  rejects(f.command(["check-tag", "--tag", "v0.84.1"]), /tag mismatch/)
  rmSync(join(f.cwd, "docs/release-notes/v0.85.0.en.md"))
  rejects(f.command(["check-release", "--base", releaseBase, "--tag", "v0.85.0"]), /ENOENT/)
  f.notes("0.85.0", date)
  f.write(pathFor(1012), encode({ entries: [{ ...entry, text: "修复晚到的消息。" }] }))
  const late = f.commit("Late entry")
  rejects(f.command(["check-tag", "--tag", "v0.85.0"]), /Unconsumed/)
  succeeds(f.command(["build", "--base", late, "--date", date]))
  const completed = f.commit("Complete release before tag")
  succeeds(f.pr(1013, late, completed))
  succeeds(f.command(["check-tag", "--tag", "v0.85.0"]))
  f.write(pathFor(1014), encode({ skip: "internal", reason: "内部维护" }))
  const lateInternal = f.commit("Late internal change")
  rejects(f.command(["check-tag", "--tag", "v0.85.0"]), /Unconsumed/)
  succeeds(f.command(["build", "--base", lateInternal, "--date", date]))
  const internalCompletion = f.commit("Consume internal declaration before tagging")
  assert.equal(f.git("diff", "--name-only", lateInternal, internalCompletion), pathFor(1014))
  succeeds(f.pr(1015, lateInternal, internalCompletion))
  f.git("tag", "v0.85.0", internalCompletion)
  succeeds(f.command(["check-tag", "--tag", "v0.85.0"]))
  succeeds(
    f.event("push", internalCompletion, {
      before: lateInternal,
      after: internalCompletion,
      ref: "refs/heads/main",
    }),
  )
  rejects(f.command(["build", "--base", late, "--date", date]), /tagged release/)
})

test("release rejects missing consumption and an incorrect maintenance line", (t) => {
  const f = fixture(t)
  f.write(pathFor(1010), encode({ entries: [entry] }))
  const base = f.commit("Pending")
  f.write("package.json", encode({ version: "0.84.1" }))
  f.notes("0.84.1", "2027-01-03")
  succeeds(f.command(["build", "--base", base, "--date", "2027-01-03"]))
  const release = f.commit("Patch release")
  succeeds(f.pr(1011, base, release, "release/v0.84"))
  rejects(f.pr(1011, base, release, "release/v0.83"), /target release line/)
  f.write(pathFor(1010), encode({ entries: [entry] }))
  rejects(f.pr(1011, base, f.commit("Forgot to consume"), "release/v0.84"), /Unconsumed/)
})
