# 03 · Chat & Sessions

This chapter covers everyday use: how to use the chat interface, how to send images and voice, the various right-side panels, how to manage and search sessions, Incognito sessions, the session working directory, how long conversations are compacted automatically, and the full set of slash commands.

**In this chapter**

- [3.1 The chat interface](#31-the-chat-interface)
- [3.2 Sending attachments and multimodal input](#32-sending-attachments-and-multimodal-input)
- [3.3 @ mentions and input shortcuts](#33--mentions-and-input-shortcuts)
- [3.4 Thinking blocks, tool blocks, and the right-side panel](#34-thinking-blocks-tool-blocks-and-the-right-side-panel)
- [3.5 Managing and searching sessions](#35-managing-and-searching-sessions)
- [3.6 Incognito sessions](#36-incognito-sessions)
- [3.7 Session working directory](#37-session-working-directory)
- [3.8 Context compaction for long conversations](#38-context-compaction-for-long-conversations)
- [3.9 Slash command reference](#39-slash-command-reference)
- [3.10 Personal assistant](#310-personal-assistant)

---

## 3.1 The chat interface

- **Send**: by default, `Enter` sends and `Shift+Enter` inserts a line break. You can switch to `Enter` for a line break and `Ctrl+Enter` to send in Settings → Chat & Context → Basics.
- **Keep your reading position after sending**: after you send, the current question stays near the top and nearly one screen of room is reserved below for the reply. A short streaming reply no longer keeps pushing your question upward; once a long reply exceeds that space, the view follows the bottom as usual.
- **Stop**: while a reply is being generated, the send button turns into a square "Stop" button; click it to interrupt the current reply (equivalent to `/stop`).
- **Browse history**: with the cursor in an empty input box, press `↑` / `↓` to browse messages you sent earlier (much like terminal history).
- **Queue while busy**: if you send a message while the AI is still replying, it goes into a "pending queue"—you can edit it, delete it, or send it as the next standalone round. Whether queued messages are sent automatically once the AI is idle is controlled by the "Auto-send queued messages" setting (on by default).
- **Context usage bar**: a thin progress bar at the bottom of the input box (green → yellow → red) shows how much of the context window the current conversation is using; hover to see "used / total".
- **Quick switch**: `Shift+Tab` cycles quickly through the [permission modes](07-tools-and-permissions.md) (Default → Smart Approval → YOLO).

---

## 3.2 Sending attachments and multimodal input

Hope Agent supports three kinds of input—images, files, and voice—all handed to the model together with your message.

- **Images / files**: click the "+" button in the input toolbar to choose them, or simply **paste / drag and drop**.
- **Pasting long text**: pasting a large block of text automatically turns it into a text attachment, so it doesn't overflow the input box.
- **Voice**: click the microphone button to record and transcribe; you can also **hold `Ctrl+Shift+H` and speak** inside the app window, then release to transcribe automatically and insert the text at the cursor. While recording, a waveform and a live elapsed timer are shown; transcription services that support streaming produce text as you speak.

> The voice feature requires you to first [configure Speech-to-Text (STT) in Settings](02-models-and-providers.md#211-speech-to-text-stt); if it isn't configured, you'll be prompted. The default limit is 20 MB per file, and up to 64 files per message.

---

## 3.3 @ mentions and input shortcuts

A few special characters in the input box let you reference things quickly:

| Input | What it does |
| --- | --- |
| `/` | Triggers a [slash command](#39-slash-command-reference) |
| `@` | Mentions a **skill** (inserts a rose-pink skill chip and injects the skill's instructions into this round when sent) or **a file in the current working directory** |
| `[[ ]]` | Mentions a [Knowledge Space note](05-knowledge-space.md); the note's content is injected when sent |
| `#` | Inserts one of your preset **quick prompts** (reusable prompt snippets) |

> - `@skill` mentions are only available for a small set of fixed built-in skills (the office trio, data analysis, browser control, macOS control), and in the main chat you must first enable "Skill mentions" in Settings (off by default).
> - The content injected by `[[note]]` note mentions and `@` file mentions is treated as "untrusted external data" and is never interpreted as instructions to the AI.
> - An `@` file is bound to the effective workspace at selection time. If you change the project, session, or working directory before sending, the mention becomes invalid instead of silently redirecting its relative path into another workspace.

---

## 3.4 Thinking blocks, tool blocks, and the right-side panel

### Thinking blocks

The model's reasoning is shown as a collapsible "Thinking block" with a brain icon and a **live elapsed timer** (refreshed every 100 ms while streaming, then showing the final time when finished). You can click to collapse / expand it; whether it is expanded by default is controlled by the "Auto-expand the thinking process" setting.

### Tool call blocks

Every time the AI calls a tool (reading a file, running a command, searching, etc.) it shows a block with the tool name, arguments, result, **elapsed time**, and success / failure status. Several consecutive completed tool steps are automatically collapsed into one "Processed" group to keep the interface tidy.

Some special tools have their own cards, such as the question card (`ask_user_question`), the plan card, the task checklist, the skill-activation block, the sub-agent block, and so on. An answered question card stays as a one-line summary while collapsed; expand it to see the original question and context, every option's description and recommended marker, and what you actually selected or typed. Timeouts remain clearly marked.

Question cards explain whether the current request waits indefinitely or show its countdown. Even with auto-timeout enabled, the model can choose to wait indefinitely for a required answer; it cannot enable a timeout when you have disabled auto-timeout. Proposed defaults after a timeout appear separately as AI assumptions, never as your answer or confirmation. Recommended options are not selected automatically. Question calls still wait for an answer, cancellation, or timeout before continuing.

### The right-side panel

The right side of the chat interface is a single, unified dockable tab bar, sitting inline with the title bar (the "right-side panel dock"). Click a tab to switch; drag a tab to reorder it (or use `Alt+Shift+Arrow` on the keyboard); each tab has a close button in its top-right corner, and middle-click also closes it; the "+" dropdown at the end of the tab bar opens a new tab (for the "Files" tab specifically, "+" always opens *another* empty file browser—it never re-focuses a tab that's already open). The whole tab area can be maximized to fill the window, or restored, and can also be collapsed away entirely—both actions apply to the entire tab area, not to a single tab.

Width is auto-allocated based on window width by default (roughly 1:1 with the conversation pane, adjusting dynamically as the window resizes, with a minimum width floor on both sides); you can also drag the edge to resize it manually (the manual ratio is remembered, and can be reset back to auto). When the window is narrow, the right side temporarily switches to a single full-width view, stepping the conversation pane aside.

Current tab types:

- **Files**—a full mini file browser (see below).
- **Workspace**—aggregates the current task's progress, the files read and modified, the URLs visited, Git status, goals, and so on; open it from the status bar above the input box.
- **Diff**—shows the AI's changes to files (split / unified view); see [07 · Tools & Permissions](07-tools-and-permissions.md).
- **Plan**—the design document under [Plan Mode](08-autonomous-tasks.md#85-plan-mode).
- **Canvas / Browser / macOS control / Team / Background jobs / Sub-agent / Pull Request**—each corresponds to its own feature; see the relevant chapters.
- **File preview**—a single-file preview opened by clicking a file card in a message; distinct from the "Files" tab.

> Popping a tab out works two different ways—don't conflate them. "Browser" and "macOS control" support switching to an **in-app floating window** (a "Float window" button; the window can be dragged, resized from 8 directions, and remembers its position), with a "Reattach" action to dock it back into the tab bar. "Files", "Plan", and "Canvas" support popping out into a **separate native OS window** instead (a "Pop out" / "Open in a separate window" button, desktop-only), also with its own "Reattach" action. Workspace, Diff, Team, Background jobs, Sub-agent, Pull Request, and File preview have no pop-out mode at all—they can only be docked in the tab bar and reordered by dragging.

The **Files** tab is an all-in-one mini file browser: a file tree on the left plus a preview on the right. The tree can be collapsed to show only the preview (the "Hide file list" button in the preview pane); once collapsed, clicking a folder name in the preview's breadcrumb automatically re-expands the tree and jumps to that folder. Selecting a new file within the same Files tab only updates that tab's preview—it never opens a new tab automatically. To compare multiple files side by side, right-click a file in the tree and choose "Open in new tab", or click "+" on the tab bar to open a fresh, empty Files tab and navigate manually. The path in the preview header is a clickable breadcrumb: clicking a folder name jumps back to the file list, expanded and scrolled to that folder; clicking the file name itself copies the full path without navigating.

Plain HTML files (not the "managed" HTML produced by Artifacts / Canvas) default to a syntax-highlighted source view, with a "View source" / "Rendered" toggle in the preview header (shared with the Markdown preview's toggle, but Markdown defaults to "Rendered" while HTML defaults to "View source"—the opposite of each other). Switching to "Rendered" strips executable content first—scripts, `iframe`s, `on*` event attributes—and keeps only offline-safe links (`data:`, `blob:`, and in-page anchors) before showing the result in an empty-sandbox `iframe`: page scripts never run, no external resources load (only embedded `data:` / `blob:` assets are kept), and clicking a link never navigates away from the preview. Managed HTML from Artifacts / Canvas uses a separate rendering path that runs normally and is unaffected by this toggle.

> "The right-side panel" here refers to the whole tab-dock area as a single, unnamed surface—there is no separate product name for it in the UI. "Workspace" is now just one of many tabs (the one that aggregates task progress); don't conflate the two.

Click a modified-file chip below a reply, or a workspace filename with a stored change snapshot, to open the before/after diff from that tool operation. Repeated edits to the same path show the latest change. New files display all additions, including Git-ignored files. To view the file's current contents, choose Preview from its context menu or `⋯` menu. Modified text files with missing snapshots or only an older history summary show “No diff data”; partial snapshots retain a truncation notice. Media outputs without tool snapshots and read-only files keep their usual open or preview action.

### Message rendering

Replies support full Markdown, syntax-highlighted code, math formulas (KaTeX), and Mermaid diagrams. In the desktop app, the AI can also write clickable local path links (clicking opens them in the file manager).

In the main chat, replies can include filterable comparisons, charts, calculators, checklists, and quizzes. Try asking for a sortable comparison of three options or a budget calculator with sliders for headcount and unit cost. You can use controls as the rest of the reply streams. The plain-text view and copied replies include a text summary for each widget. In regular chats, reopening the conversation in the same window after a refresh restores checklist progress. Incognito interactions are local to the current view.

### Selecting text: copy and quote to chat

In file previews (code / text, Markdown, rich Office previews), managed HTML / Artifact previews, and the Design Space canvas, selecting some text pops up a small toolbar next to the selection with "Copy selection" and "Quote to chat" buttons; right-clicking without a selection (context menu) brings up the same toolbar, falling back to "Copy all". "Quote to chat" doesn't send anything immediately—it creates a removable staged quote block above the input box; code / text quotes also carry the file path and exact start/end line numbers (DOM-based previews like rendered Markdown or Office documents include line numbers when they can be resolved, and fall back to text-only otherwise). Clicking a staged quote jumps back to its source location, and you can delete any staged quote before sending. Previews with no selectable text—images, PDFs, audio/video, and so on—don't support this.

### Related settings (Settings → Chat & Context → Basics)

| Setting | Default | What it does |
| --- | --- | --- |
| Press Enter to send | On | When off, `Enter` inserts a line break and `Ctrl+Enter` sends |
| Auto-send queued messages | On | Whether messages you send while the AI is busy are queued and sent automatically |
| Auto-expand the thinking process | On | Whether Thinking blocks are expanded by default while streaming |
| Collapse intermediate messages when done | On | Whether completed rounds are collapsed automatically |
| Visual answers | On | Lets new replies in the main chat include interactive controls |
| Progress updates | On | Whether the AI gives brief progress updates at key moments and a short summary at the end of a round |
| Session title | On | Whether the model automatically titles sessions |

---

For an `.html`, `.htm`, `.md` or analysis `artifact.json` deliverable, open **Artifacts** in the sidebar and choose **Register file as new Artifact**. Select a file to upload; confirming registration copies it into a versioned, managed snapshot. Alternatively, choose **Agent host path** and enter an absolute path within the Agent process working directory or user home. Obtain files from other session directories first, then select them for upload. In a remote UI, upload reads the file you select on the client; it does not treat a client path as a server path. The source is preserved, and script intermediates are not registered automatically. Leaving Artifacts closes registration and aborts an unfinished upload. An import already sent is not rolled back automatically; refresh and check its result when returning. Matching names are not merged: select an existing Artifact and choose **Update from file** to iterate it. If its version changed, refresh and review it first; history is never overwritten. **First version / Updated** labels and creation/update dates describe the durable lifecycle, rather than files changed in the current turn.

## 3.5 Managing and searching sessions

- **New conversation**: "New" in the sidebar, or `/new`. When you start a new conversation inside a project, it stays as a draft first and is only saved once you send the first message.
- **The AI creating a session / sending a message**: the model can call the built-in `sessions_create` tool to create a new regular session—optionally bound to a Project (defaults to the current one), with an Agent (resolved via the Project's default-agent chain, or the current Agent, when omitted), a title, inline attachments (up to 64, text or Base64 content only—no file paths), and a first message. Supplying a message or attachments immediately starts the target Agent's first turn. The resulting session is a **fully persistent, sidebar-visible regular session**, no different from one you created by hand—you can switch to it, stop it, and continue it normally. `sessions_send` similarly submits a new turn to an **existing** regular session; it's refused whenever the source or target is an Incognito session, or the target isn't a regular session (e.g. a scheduled task, IM, Knowledge Space, Design Space, or sub-agent session). Neither tool prompts for approval by default (like most non-edit built-in tools); if you want the AI to pause for confirmation before creating a session or sending into one, add them to the agent's custom approval tool list under Agent settings → Approval.
- **Following cross-session messages**: when the AI sends a message to another conversation, the sender gets a clickable delivery receipt that opens the target and locates that exact message; the recipient also gets a source link. If the source is a side chat, navigation restores both its main conversation and side-chat panel. These links survive reloads. A receipt means the message was committed, not that the target Agent's subsequent work necessarily succeeded.
- **Session list**: the sidebar is sorted by most recently updated and can be pinned (pinned sessions are gathered into a dedicated "Pinned" group at the top of the sidebar, aggregated across projects and IM channels; the group disappears when nothing is pinned, and can be collapsed / expanded). It has two browsing tabs, "Sessions" and "Sub-Agents". Sessions for scheduled tasks, Incognito, the Knowledge Space, and the Design Space **do not appear in the main list**. Hovering over a session row pops up a details card showing its project, working directory, model, and Git status (branch, changed-file count, added/removed lines, conflicts); you can pin or archive the session directly from the card without switching to it first.
- **Import Codex history**: click the import button at the top of the session sidebar to read local Codex sessions from `CODEX_HOME` (default `~/.codex`) on the machine running Hope Agent. Repeating the action updates only changed records. Imported records can be searched, renamed, archived, and exported, but remain read-only: you cannot send messages, run tools, or fork them. Tool calls, reasoning, image contents, Codex-injected runtime context, and credentials are excluded. In web mode, the server machine is the source; deleting the Hope copy leaves the Codex files untouched.
- **Switch / rename / archive**: click to switch; you can rename manually (a manual name won't be overwritten by the auto title). Archiving hides a conversation from everyday lists and search while retaining its messages, project, and Agent association.
- **Restore / permanently delete**: search, filter, restore, or permanently delete conversations in **Settings → Archived conversations**. You can also right-click a conversation in the sidebar and choose **Delete permanently**. Confirming deletes its messages, attachments, and side chats. This cannot be undone.
- **Continue in a new session (Fork)**: copies the current session into a new, independent session (copying the conversation content and configuration, but not any running goal, ongoing progression, or background jobs).

### Side chats

Enter `/side your question`, or select text in a message and choose "Ask in side chat," to start an independent follow-up from the main conversation's completed, stable history without interrupting its running task. One main conversation can keep several side chats, and the main conversation and side chats can generate at the same time. Closing the panel only hides it; reopen it later from the entries above the composer.

A side chat inherits the Agent, model, project, working directory, permissions, sandbox, and completed history present when it is created, then evolves independently. It can choose its own model, add attachments, and use tools. It stays out of the regular sidebar, global search, and regular unread counts, and does not currently support Plan or Workflow mode. The main conversation owns its lifecycle: archiving only hides it, but permanently deleting the main conversation also permanently deletes all of its side chats.

### Search

- **Global search** opens when you click the magnifying glass next to Chats or press `Cmd+Shift+F` / `Ctrl+Shift+F`. Open a recent chat or type a keyword and filter by session, sub-agent, or channel. Select a title to open the chat or a message to jump to the highlighted match. Use ↑ / ↓ to select, Enter to open, and `Esc` to close.
- **In-session search** (`Cmd+F` / `Ctrl+F`): searches only the current session, scrolling to and highlighting each match.

### How unread is counted

- **Each ordinary conversation counts as one unread session**, regardless of the number of unread messages. A session row shows a small dot; the numbers shown for projects, globally, and on the Dock are the **count** of unread sessions; the system tray only shows whether there is a red dot at all.
- A session is normally considered read only when it is selected in the main chat view, the window is in the foreground, the page is visible, and the message list is at the latest position. Ready and Blocked previews in Desktop Pet are the explicit exception: only the viewing or actions described below advance through the message boundary actually shown in the bubble.
- The personal assistant counts individual messages on its avatar. **Mark all as read** in ordinary conversations leaves the assistant, scheduled tasks and IM unread counts intact.

---

## 3.6 Incognito sessions

An Incognito session is a **temporary conversation that leaves no trace**, burned on close.

**How to turn it on**: click the **ghost icon** in the input toolbar or the title bar.

An Incognito session does the following to protect your privacy:

- It is deleted completely the moment you switch away from it, leaving no record.
- **It does not inject memory, does not do behavior awareness, does not extract memory automatically, and does not participate in Knowledge Space passive recall**—the memory system is entirely "blind" to it.
- It does not appear in the sidebar list, global search, or Dashboard statistics.

> **Limitations**: Incognito sessions are mutually exclusive with "projects", "IM channels", "Workflow mode", and "an in-progress goal"—a session already assigned to a project or bound to IM cannot be switched to Incognito (the toggle is grayed out with an explanation). You can still set a session working directory within an Incognito session.

---

## 3.7 Session working directory

Assign a default working directory to the current conversation. It will:

- be injected into the AI's prompt, telling it where to read and write files by default;
- act as the actual working directory for `exec` (running commands) and as the resolution root for relative paths in `read` (reading files);
- have its top-level file listing shared with the AI, so it can sense what you're working on.

**How to set it**: click the "Working directory" button in the input toolbar. On Linux desktop, the app's directory browser lists only folders and accepts a pasted absolute path; the project's "Add folder" entry uses the same approach. macOS / Windows desktop still use the system directory picker. The web / server version uses a directory browser pointing at paths on the machine running the agent.

When no path is already selected, the directory browser starts in the home folder of the system account running Hope Agent; use the Home button to return there at any time. Hope Agent never elevates itself just to write a system directory, so choose a folder owned by that account if the current location is not writable. Creating a folder from the web / server UI also requires "Allow remote file writes" under Settings → Server; when it is off, the browser links directly to that setting instead of attempting a write that will fail.

The priority is "session setting > project setting > default workspace". A session inside a project always has a working directory (by default `~/.hope-agent/projects/{project}/workspace/`).

---

## 3.8 Context compaction for long conversations

The amount of conversation a model can remember is limited (the context window). As a conversation grows and approaches the limit, Hope Agent **compacts it automatically in layers**, so long conversations and long tasks can continue without suddenly "losing memory" or erroring out. Compaction happens automatically; you'll usually just see a (gray, when it completes) compaction notice at the top. If compaction doesn't finish cleanly, the notice turns into an amber banner instead, with a title spelling out the specific reason—for example "Summary generation timed out", "Cleaned up context, but summary generation timed out", "Summary was needed, but was not completed", or "Cleaned up context, but summary was not completed", falling back to "Context compression paused" when it doesn't fit those cases—plus a subtitle with how many messages were processed, how many files were recovered, and so on. The banner also has a "Retry compression" button on the right, which spins and disables itself while it's running to prevent double-clicks.

Ordinary requests keep the history prefix stable and summarize old history at the summary threshold. Deterministic projections reclaim space when the request cannot fit. Projections and summaries can still invalidate part of the prompt cache. With the chat model and default summary policy, eligible text summaries try to share the main conversation's cache; a dedicated model with a lower token price does not always lower the total cost. A summary preserves known file touchpoints and managed references; file contents are re-injected only when the current session has a verified authorization binding. Otherwise Hope Agent safely skips the body and the model can use the normal file tools when needed—it never treats an old tool argument as permission to read a host path.

To inspect cache behavior, select **缓存成本与延迟专项 (Cache cost and latency)** in the evaluation center. Synthetic conversations check warm-up, state updates, tools and fact retention after summaries. **自动摘要缓存对照专项 (Automatic summary cache comparison)** observes automatic summaries during continued conversation; record the configured window size. Review the budget before a real-model run. Cache usage and latency come from Provider receipts, while modeled costs require explicit cache prices. The zero-cost local smoke verifies collection only. See the [cache benchmark](../../architecture/agent/cache-benchmark.md).

**Manual commands**:

- `/compact`—compact the current conversation manually.
- `/context`—view a breakdown of current context usage.

**Main settings (Settings → Chat & Context → Context compaction)**:

| Setting | Default | What it does |
| --- | --- | --- |
| Enable automatic context compaction | On | When off, only the most basic truncation and fallback are kept |
| Reactive micro-compaction | On | Cleanup switch for compatibility paths; the built-in ordinary path preserves the history prefix |
| Trigger ratio | 0.75 | Micro-compaction threshold for compatibility paths; ordinary summaries use the summary threshold below |
| Summarization model | Empty (uses the chat model) | Choose a dedicated summary model; total cost also depends on cache reuse |
| Summary reasoning override | Keep current summary policy | Changes reasoning only for summaries; failures preserve history without switching models or raising the output limit |
| Summarization trigger threshold | 0.85 | Summary-based compaction is triggered when usage exceeds this ratio |

If reasoning consumes the output budget and leaves an empty summary, choose an off or lower level that the summary model actually supports. Some models cannot disable reasoning. Unsupported choices produce an explicit error, and an empty summary never replaces the original history. Choose **Keep current summary policy** for automatic selection: eligible prefix-sharing summaries inherit the main request's reasoning settings; other cases use the independent summary policy. This setting does not affect the main conversation or other background one-shot tasks.


> These are "behavior adjustment" settings (medium risk) that affect context and cost. The vast majority of users can keep the defaults. Compaction also has a full set of finer parameters (trim ratio, number of recent rounds to keep, file recovery, and so on), all in the "Advanced" area of the same panel—adjust them as needed.

---

## Desktop Pet

In the desktop app, Settings → Pets can wake an animated companion that stays on your desktop. It only reflects product main conversations: main chat, Quick Chat, Knowledge chat, and Design chat. Background jobs, Cron, IM, ACP, sub-agents, Memory, evaluations, summaries, and other extra model requests never light up the pet on their own.

The first time the egg appears at the bottom of the sidebar, Hope shows a short introduction. You can turn the pet on immediately or open Pets settings to choose, import, or create one; explicitly dismissing the introduction prevents it from appearing again.

- Bubbles dynamically resize the native window while keeping the pet's feet anchored. Automatic bubbles do not take focus, and the pet and bubble still provide hover feedback while you are working in another app.
- Running text updates live with a shimmer and changes to a green check when complete. The fixed-height preview shows up to two lines; Markdown headings, emphasis, code, and links become readable plain text instead of exposing `#`, `*`, or backticks. Hover a bubble to dismiss it, reply, or stop that specific conversation.
- Automatic appearance does not count as read. A Ready or Blocked bubble marks only its displayed message boundary as read after you dwell and move away, open the conversation, submit a quick reply, dismiss it, or deliberately collapse the expanded stack; Running, Ask User, and approval waits are not cleared this way. Unread counts then refresh from the authoritative session state.
- Clicking the pet brings up the Hope main window; dragging only moves the pet and does not accidentally open the window. Clicking an activity returns to its exact conversation; multiple activities expand into a scrollable bubble stack, with separate compact cards for questions and approvals. Right-click the pet for compact Settings and Close actions directly over it; Settings brings up the main window at the Pets section. Restart and monitor changes restore it within the visible work area.
- Import accepts a folder, zip, `pet.json + image`, PNG, or WebP from any source, with a separate preview for each dropped package. It also accepts direct HTTPS zip, manifest, or atlas URLs from any public origin. For an ordinary web page, the skill locates the actual downloadable artifact instead of executing the site's suggested installer. Automation runs `hope-agent pet preview --source <path-or-url> --json`, waits for you to review its name, warnings, and `packageHash`, then passes that hash to `hope-agent pet import`. Every route requires confirmation, and the source never changes the destination: a Hope import writes only to Hope's pet library.
- The built-in Hope pet and custom pets can be exported as a Codex-compatible zip. Create defaults to Codex v2 with 16 look directions, while v1 remains selectable for older clients; when idle, a v2 pet follows the pointer inside its window and returns to a front-facing pose near the center. This is an explicit image-generation action that counts toward usage, not a background Pet runtime request. Any v1 pet in the library can create a v2 copy with one click. The original v1 remains available, and an actively selected source switches to its v2 copy only after installation succeeds.
- `/pet` toggles the window; `/pet on|off|status` controls it explicitly. HTTP, ACP, and IM cannot remotely open the always-on-top desktop window.

With Reduce Motion enabled, the pet stays on a static frame. Custom pets remain on this device. Select another pet before deleting one; the confirmation toast offers Undo.

## 3.9 Slash command reference

Type `/` in the chat input box or in any IM channel to trigger a slash command. Fuzzy matching is supported. Below is the full set of built-in commands (each installable skill also auto-generates a `/skillname` command).

### Sessions

| Command | Purpose |
| --- | --- |
| `/new` | Create a new session |
| `/fork` | Copy the current settled conversation history and continue in a new session; active goals, loops, and workflows are not copied |
| `/side [question]` | Open a side chat without interrupting the main conversation; omit the question to type it later, or select message text and choose “Ask in side chat” |
| `/clear` | Delete all messages in the current session |
| `/compact` | Compact the current session's context |
| `/stop` | Stop the current reply |
| `/rename <title>` | Rename the session |
| `/export` | Export the current session as Markdown |
| `/status` | View session status (Agent / model / ID / message count) |
| `/usage` | View the current session's token usage |
| `/context` | View a breakdown of context-window usage |
| `/pet [on\|off\|toggle\|status]` | Wake, tuck away, or inspect the desktop pet |
| `/sessions` | Open the session picker (optionally with a keyword search) |
| `/session <id>` | Switch to / associate a session |

### Projects and goals

| Command | Purpose |
| --- | --- |
| `/project [name]` | Open the project picker, or start a new conversation in a project |
| `/projects` | List all projects |
| `/goal <goal> --criteria <completion criteria>` | Set / manage the session goal; see [Chapter 08](08-autonomous-tasks.md#81-goal) |
| `/plan` | Enter / manage [Plan Mode](08-autonomous-tasks.md#85-plan-mode) |
| `/workflow [on\|off\|ultracode]` | Toggle [Workflow mode](08-autonomous-tasks.md#82-workflow) |
| `/mode <off\|guarded\|deep\|autonomous>` | Set the [Execution Mode](08-autonomous-tasks.md#84-execution-mode) |
| `/loop <instruction>` | Create / manage an [ongoing-progression task](08-autonomous-tasks.md#83-loop) |

### Models and thinking

| Command | Purpose |
| --- | --- |
| `/model [name]` | List or switch models |
| `/models` | List all available models |
| `/thinking <off\|low\|medium\|high\|xhigh>` | Set the thinking effort (alias `/think`) |

### Memory

| Command | Purpose |
| --- | --- |
| `/remember <content>` | Save a memory |
| `/forget <keyword>` | Search for and delete the best-matching memory |
| `/memories` | List memories |

### Agents and teams

| Command | Purpose |
| --- | --- |
| `/agent <name>` | Switch Agent (creates a new session automatically; disabled in IM) |
| `/agents` | List all Agents |
| `/team` | Manage [Agent Teams](09-multi-agent-and-scheduling.md#92-agent-teams) |

### Permissions and tools

| Command | Purpose |
| --- | --- |
| `/permission <default\|smart\|yolo>` | Set the [permission mode](07-tools-and-permissions.md#72-three-permission-modes) |
| `/review` | Run a local review of uncommitted code changes |
| `/search <query>` | Ask the AI to search for you |
| `/recap [--range=7d\|--full]` | Generate a [Recap report](12-projects-and-insights.md#124-recap-reports) |
| `/awareness <off\|on\|mode ...>` | Toggle [behavior awareness](04-memory.md#46-behavior-awareness) |
| `/prompts` | View the current Agent's full system prompt |
| `/help` | Show all commands |

### IM-channel only

| Command | Purpose |
| --- | --- |
| `/imreply <split\|final\|preview>` | Set the IM reply mode |
| `/reason <on\|off>` | Whether IM output includes the thinking process |
| `/kb <on\|off>` | Confirm [Knowledge Space access](05-knowledge-space.md) in a group chat |
| `/handover <channel:account:chat>` | On the desktop, push the session to an IM conversation |

> For more differences in how IM-related commands behave, see [10 · IM Channels](10-im-channels.md).

---

## 3.10 Personal assistant

Open the assistant’s pinned avatar at the top of the sidebar to return to the same ongoing conversation. Ask it to find existing work conversations, check their progress, or delegate separate tasks. Open **More actions → Items** when you need delegated work and followed goals, shown in a right panel on wide windows or a dialog on smaller windows. Items needing attention also have a direct header entry. Open a source conversation to take over or cancel a single delegation.

Each new chat message from Hope adds one to the sidebar badge, alongside unseen updates and pending items. For example, two new messages and one pending item show a badge of 3. When you return to the foreground and see the latest messages at the bottom of the chat, the badge drops to 1. If you only had chat messages, it disappears. Messages stay unread while the window is in the background or you are scrolling through older messages.

Hope follows delegated work as lightweight items; creating a Goal is unnecessary. Results and questions remain as independent updates in the Hope conversation without interrupting your current chat. When a delivery card offers **Open result**, it jumps to the corresponding message in the work conversation. Items show In progress, Waiting, Delivered, or Stopped. An item shows any completion criteria recorded when Hope accepted it and what an active external wait depends on. A scheduled check shows its planned time and what Hope will verify. A finished execution round is not a completed assignment, and unverified results remain waiting. Questions persist across service restarts and resume a new execution only after your answer.

**Items** puts work that needs your attention first. Expand **Answer here** to choose an option or write your own response. Submit it to continue the original assignment. **Scheduled checks** are sorted by the next check time. If a reply arrives early, choose **Check now** on the original item. Hope will check as soon as it can. To move the check, choose **Change time**, pick a future time before the assignment expires in your device’s local time, and select **Apply**. Only this check changes. The allowance and deadline stay the same. Once a check starts, it can no longer be moved. If another device changed the plan, refresh to see the new time. An external wait without a plan shows **No automatic check scheduled**.

Each item defaults to eight turns, 64 tool calls, 30 minutes of active execution and seven days of follow-up. Waiting for your answer does not use active time. Explicitly choose **Continue** to add another bounded allowance, or stop the item; silence never resumes it. The owner's combined background allowance defaults to 16 turns, 128 tools and 60 active minutes over a rolling 24 hours. Deleting old conversations does not refund usage. A deliberate **Read update** action records reading; opening the window does not.


In Assistant settings → Proactive help, share a text file inside a work chat’s workspace and explain what Hope should watch for. Share up to four UTF-8 files, each up to 64 KiB, for one to thirty days. The first read quietly establishes a baseline. With proactive discovery enabled, later checks identify meaningful changes and prepare options. An unreadable file or an offline service creates an observation gap, never proof that nothing changed.

If an assignment depends on a shared file in the same work conversation, enable proactive discovery and choose the file under **Early check trigger** in **Scheduled checks**. Hope brings the check forward after it observes new file contents. The scheduled time still applies if an early check does not start. Choose **Scheduled time only** or revoke sharing to remove the early trigger. The choice applies to this check only.

After a check is queued, open the same item and find **Last check queued**. It shows when Hope queued it and whether it was scheduled, requested by you, or triggered by a shared file change. You can still see the queue time after revoking the share. Look for the result in the item’s updates.

Findings appear as compact updates in Hope. Expand one for facts, inference, uncertainty, options and source lines, or ask a follow-up within the card. That question uses only the finding’s currently authorized sources. Revoking any input invalidates its findings and follow-ups; private material is not copied into ordinary chat history, memory or work IM. Explicitly delegate an option when you want it executed; normal approvals still apply. Pausing Hope stops current delegated work; delegate again after resuming. Work waiting on an external result can schedule a later check, while a question waiting for you never treats a timer as your answer.


The composer keeps attachments, voice, and Send / Stop visible. Expand **Chat options** to change the model, permissions, or work mode. Changing permissions with `Shift+Tab` also reveals these controls so you can check the current mode. Task progress starts as one compact line; expand it or open work details as needed. Files and detail links open the workbench, which remains available from the header after you collapse it.

Click the avatar in the conversation header or **Assistant settings**, then use **Profile** to set a name, upload and crop an avatar, choose a preset, or restore the default. The default name is Hope, and custom names contain 1–32 characters. Saving updates the entry tooltip, header, and greeting without replacing the home conversation, clearing history, or changing delegated work and permissions. This identity is separate from other Agents and your own profile.

Under **Profile → Delegated work reports**, choose **Concise** or **Detailed**, then click **Save preference**. Hope uses your selection when reporting work you delegate from its chat. You can still ask for a different format on a particular task. Return here to check or change the selection. Choose **No preference** and save to remove it. Future runs read your latest selection. Earlier reports keep their original text.

In **Items**, find work you delegated from the Hope chat to see the report style for future work on that item. Choosing **Concise** or **Detailed** saves the choice for that item immediately. Choose **Use assistant preference** to clear the item’s choice and see the current default. Future runs use the current selection. A run already in progress can keep the format it started with.

Assistant history cannot be edited and resent, so delegation instructions remain linked to their receipts. Send a new message to correct an instruction, or stop the relevant delegation in the work panel.

For paused work, explicitly ask the personal assistant to continue the named conversation. It resumes only the goals, workflows, and other work captured by the Stop receipt available to this turn. A later Stop requires a new instruction. Interrupted ordinary tasks are not automatically rerun; inspect existing progress before delegating a follow-up.

Use **Follow with personal assistant** in a Goal panel to establish a baseline. New blockers and pending acceptance appear in the assistant. Reading an item or unfollowing a Goal does not change its outcome.

The first implementation delegates to local regular work conversations. Conversations that receive private work retain a private marker and cannot be attached to ordinary work IM. Web access requires a configured server owner token and a signed-in owner.

In Proactive help, choose Only in Hope, Desktop, or Assistant IM, and set your timezone and quiet hours. Related notices are combined, with at most two per local day and per rolling 24 hours. External notices wait while you actively view the assistant Home; this does not mark cards viewed. Viewed results are not pushed again. Equal quiet start and end means quiet all day. The settings show deferral reasons and receipts; an unknown delivery is never automatically retried. Direct questions and tool approvals in the assistant Home support desktop notices only, contain no question or command body, and must be handled in Hope.

Sending desktop work status to your phone requires a separate opt-in and the conversation’s status/completion grants. Source summaries instead require each source’s “Allow summaries in assistant IM” switch, off by default. Reading, disclosure and execution are separate permissions. Reply to the actual message for a source-scoped follow-up; for a combined notice use an explicit index, such as “2: prepare another option”. You can answer a pending question by replying, while tool approvals stay in Hope. Revoking a source or its summary permission invalidates old reply context.

### Delegate work and receive reminders in a private chat

Open **Assistant settings → IM connection**. Connect one dedicated account and one private chat at a time. Use a separate bot for work conversations. If you use a standalone server, update the desktop and server to the same version.

| Channel | How to connect |
| --- | --- |
| Feishu or Lark | Select the service that hosts the app. Enable a bot in a custom app. Subscribe to incoming messages over a persistent connection, enable sending and receiving private messages, and publish the app. Enter its App ID and App Secret in Hope. |
| WeChat | Select **Connect WeChat**, scan the QR code with your account and confirm on your phone. Check the bot ID in Hope before connecting. |
| QQ | Enable private chat events on an official QQ bot. Enter its App ID and Client Secret. Proactive messages depend on platform access and limits, even when replies work. |
| Telegram | Create a dedicated bot with BotFather and enter its token. |
| WeCom | Use an AI bot with persistent connections and proactive sending enabled. Enter the Bot ID and Secret. Disconnect other clients from this bot. |
| Discord | Enter the dedicated Bot Token. Enable direct messages and pair in a one-to-one DM. |
| Slack | Enable Socket Mode and subscribe to `message.im`. Enter an app token with `connections:write` and a bot token with `im:history` and `chat:write`. |
| WhatsApp | Enter the URL and token of a dedicated, signed-in bridge. Use HTTPS or `http://127.0.0.1:port`. The bridge must report its phone number and message receipts. Platform messaging windows apply to reminders. |
| Signal | Use an existing multi-account signal-cli HTTP daemon on the device running Hope. Enter the phone number with country code and the local port. |
| iMessage | Requires a Mac with imsg 0.16.0 or later installed and authorized. Hope uses this Mac’s Messages account. Pair from another account in a private iMessage chat. Only iMessage is supported. |
| LINE | Enable the Messaging API and push messages. Enter the Channel Access Token and Channel Secret. Add the bot as a friend and configure the HTTPS webhook after connecting. |
| Google Chat | Use a Chat app and service account from the same Google Cloud project. Enter the project number and service account JSON. Set the authentication audience to the project number and configure the HTTPS endpoint after connecting. |
| IRC | Use an IRCv3 network with strict nickname ownership. Enter the hostname, nickname and SASL password. It must support TLS on port 6697, SASL PLAIN, account tags, server time, message IDs, WHOIS account information and message echo. Each nickname must match its account. |

For LINE and Google Chat, forward the platform’s public HTTPS webhook to the local URL displayed after connecting. Expose only that path. Set up forwarding on the device running the Hope service and check the address again after replacing a connection.

1. Generate a pairing code in Hope. Send the entire pairing command in your private chat. Keep the `Hope` prefix in `Hope /ha_pair` on Slack, Discord, Google Chat and IRC.
2. Check the account shown in Hope before confirming. Feishu, Lark and Slack also show the chat and tenant IDs. Copy the entire line containing `/ha_activate` from the activation message and send it in the same chat. On Telegram, press the enable button instead.
3. Select a work conversation, allow status queries and choose whether the bot may delegate work, stop delegated work or send completion notices. Set an expiry date and save. Try asking “Have the release planning conversation prepare a launch checklist.”
4. To receive reminders, turn off the pause switch. In **Assistant settings → Proactive help**, select the assistant IM route, set your timezone and quiet hours and save. Enable desktop-to-IM notices separately to include work requested on the desktop. If the WeChat context expires, send another message in the same chat.

Quiet hours default to 22:00–08:00. Hope attempts at most two proactive notifications per local day and per rolling 24 hours. Without a valid timezone, updates stay in Hope. Proactive help shows the reason for deferral. Direct replies do not use the reminder allowance. Reminders expire with the grant or after 24 hours.

Private work notices show authorized status. Open Hope for the original messages, full results and tool approvals. Group messages, pre-activation commands and messages over five minutes old cannot start new work. Switching bots or pairing again requires fresh grants. Pausing, revoking access or unpairing affects pending notices.

**Platform accepted** confirms submission only. Delivery and reading remain unverified. If the outcome is **Unknown**, check the chat or open Hope to see progress. Hope does not automatically resend the message.

## Next steps

- Make the AI remember your preferences → [04 Memory](04-memory.md)
- Control the AI's operating permissions → [07 Tools & Permissions](07-tools-and-permissions.md)
- Let the AI drive tasks in the background over time → [08 Autonomous Tasks](08-autonomous-tasks.md)
