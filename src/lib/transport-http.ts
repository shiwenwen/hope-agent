/**
 * HTTP / WebSocket transport implementation.
 *
 * Used when the frontend runs outside of Tauri (standalone web mode).
 * Maps Tauri command names to REST endpoints and uses WebSockets for
 * streaming chat and backend events.
 */

import type {
  Transport,
  ChatStartArgs,
  PickedImage,
  DirListing,
  FileSearchResponse,
  ExportSessionArgs,
  ExportSessionResult,
  ExtractedContent,
  FileTextContent,
  ProjectFsScope,
  FileRuntime,
  WorkspaceAccess,
  WorkspaceFileArgs,
  AttachmentUploadLease,
  FileUploadLease,
  FileUploadPurpose,
  UploadResult,
  SaveResult,
  SessionArtifacts,
  WorkspaceEnvironmentSnapshot,
  ArtifactRecord,
  ArtifactVersionSummary,
  ArtifactVerification,
  ArtifactImportRequest,
  ArtifactExportFormat,
  ArtifactExportResult,
  ArtifactListOptions,
  ArtifactExportReceipt,
  DomainArtifactExportGuardReport,
  PetAssetLease,
} from "@/lib/transport"
import { normalizeHttpBaseUrl } from "@/lib/httpUrl"
import { uploadFileInChunks } from "@/lib/fileUpload"
import { TRANSPORT_EVENT_RESYNC_REQUIRED } from "@/lib/transport"
import type {
  ChatTurnInterruptReason,
  ChatTurnStatus,
  FileChangesMetadata,
  MediaItem,
} from "@/types/chat"
import { clearStoredApiKey, dispatchAuthRequired } from "@/lib/api-key-storage"
import { downloadBlob } from "@/lib/fileDownload"

// ---------------------------------------------------------------------------
// Command → REST endpoint mapping
// ---------------------------------------------------------------------------

type HttpMethod = "GET" | "POST" | "PUT" | "DELETE" | "PATCH"

interface EndpointDef {
  method: HttpMethod
  /**
   * Path template. Use `{paramName}` for path parameters that will be
   * extracted from the `args` object.
   */
  path: string
}

function generateHttpChatRequestId(): string {
  const cryptoApi = globalThis.crypto
  if (cryptoApi && typeof cryptoApi.randomUUID === "function") {
    return cryptoApi.randomUUID()
  }
  if (cryptoApi && typeof cryptoApi.getRandomValues === "function") {
    const bytes = cryptoApi.getRandomValues(new Uint8Array(16))
    // RFC 4122 version 4 + variant bits. `getRandomValues` remains available
    // on plain-HTTP LAN origins where the secure-context-only randomUUID API
    // is intentionally hidden by browsers.
    bytes[6] = (bytes[6] & 0x0f) | 0x40
    bytes[8] = (bytes[8] & 0x3f) | 0x80
    const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
  }
  // Test/legacy-WebView fallback. The server still verifies payload reuse and
  // persists the identity; this only needs to avoid collisions for one client.
  return `chat-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`
}

/**
 * Lookup table mapping Tauri command names to REST endpoints.
 *
 * Only the most commonly used commands are mapped here. For unmapped commands
 * `call()` will throw an explicit error. Extend this map as the HTTP backend
 * gains more routes.
 */
const COMMAND_MAP: Record<string, EndpointDef> = {
  list_capability_mentions: { method: "GET", path: "/api/chat/capability-mentions" },
  // -- Projects --
  list_projects_cmd: { method: "GET", path: "/api/projects" },
  get_project_overview_cmd: { method: "GET", path: "/api/projects/{id}/overview" },
  get_project_cmd: { method: "GET", path: "/api/projects/{id}" },
  create_project_cmd: { method: "POST", path: "/api/projects" },
  update_project_cmd: { method: "PATCH", path: "/api/projects/{id}" },
  inspect_project_instructions_cmd: {
    method: "POST",
    path: "/api/projects/instructions/inspect",
  },
  get_project_instructions_cmd: { method: "GET", path: "/api/projects/{id}/instructions" },
  save_project_instructions_cmd: { method: "PUT", path: "/api/projects/{id}/instructions" },
  delete_project_cmd: { method: "DELETE", path: "/api/projects/{id}" },
  archive_project_cmd: { method: "POST", path: "/api/projects/{id}/archive" },
  reorder_projects_cmd: { method: "POST", path: "/api/projects/reorder" },
  list_project_sessions_cmd: { method: "GET", path: "/api/projects/{id}/sessions" },
  mark_project_sessions_read_cmd: { method: "POST", path: "/api/projects/{projectId}/read" },
  move_session_to_project_cmd: { method: "PATCH", path: "/api/sessions/{sessionId}/project" },
  list_project_memories_cmd: { method: "GET", path: "/api/projects/{id}/memories" },
  list_project_memory_files_cmd: { method: "GET", path: "/api/projects/{id}/memory-files" },
  read_project_memory_file_cmd: {
    method: "GET",
    path: "/api/projects/{id}/memory-files/{fileName}",
  },
  write_project_memory_file_cmd: { method: "PUT", path: "/api/projects/{id}/memory-files" },
  delete_project_memory_file_cmd: {
    method: "DELETE",
    path: "/api/projects/{id}/memory-files/{fileName}",
  },
  rebuild_project_memory_index_cmd: {
    method: "POST",
    path: "/api/projects/{id}/memory-files/rebuild-index",
  },

  // -- Knowledge Base (Knowledge Space) --
  list_kbs_cmd: { method: "GET", path: "/api/knowledge" },
  get_kb_cmd: { method: "GET", path: "/api/knowledge/{id}" },
  create_kb_cmd: { method: "POST", path: "/api/knowledge" },
  update_kb_cmd: { method: "PATCH", path: "/api/knowledge/{id}" },
  delete_kb_cmd: { method: "DELETE", path: "/api/knowledge/{id}" },
  reindex_kb_cmd: { method: "POST", path: "/api/knowledge/{id}/reindex" },
  kb_source_import_cmd: { method: "POST", path: "/api/knowledge/{kbId}/sources" },
  kb_source_import_browser_cmd: { method: "POST", path: "/api/knowledge/{kbId}/sources/browser" },
  kb_source_import_session_attachment_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/sources/session-attachment",
  },
  kb_source_import_batch_cmd: { method: "POST", path: "/api/knowledge/{kbId}/sources/batch" },
  kb_source_list_cmd: { method: "GET", path: "/api/knowledge/{kbId}/sources" },
  kb_source_import_runs_list_cmd: {
    method: "GET",
    path: "/api/knowledge/{kbId}/sources/import-runs",
  },
  kb_source_import_run_detail_cmd: {
    method: "GET",
    path: "/api/knowledge/{kbId}/sources/import-runs/{runId}",
  },
  kb_source_import_retry_failed_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/sources/import-runs/{runId}/retry-failed",
  },
  kb_source_similarity_groups_cmd: { method: "GET", path: "/api/knowledge/{kbId}/sources/similar" },
  kb_source_similarity_dismiss_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/sources/similar/dismiss",
  },
  kb_source_similarity_resolve_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/sources/similar/resolve",
  },
  kb_source_sync_external_raw_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/sources/sync-external-raw",
  },
  kb_source_read_cmd: { method: "GET", path: "/api/knowledge/{kbId}/sources/{sourceId}" },
  kb_source_asset_link_cmd: {
    method: "GET",
    path: "/api/knowledge/{kbId}/sources/{sourceId}/assets/{kind}/link",
  },
  kb_source_refresh_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/sources/{sourceId}/refresh",
  },
  kb_source_versions_cmd: {
    method: "GET",
    path: "/api/knowledge/{kbId}/sources/{sourceId}/versions",
  },
  kb_source_diff_cmd: { method: "GET", path: "/api/knowledge/{kbId}/sources/{sourceId}/diff" },
  kb_source_reextract_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/sources/{sourceId}/reextract",
  },
  kb_source_delete_cmd: { method: "DELETE", path: "/api/knowledge/{kbId}/sources/{sourceId}" },
  kb_compile_start_cmd: { method: "POST", path: "/api/knowledge/{kbId}/compile-runs" },
  kb_compile_status_cmd: { method: "GET", path: "/api/knowledge/{kbId}/compile-runs/{runId}" },
  kb_compile_runs_list_cmd: { method: "GET", path: "/api/knowledge/{kbId}/compile-runs" },
  kb_compile_proposals_list_cmd: { method: "GET", path: "/api/knowledge/{kbId}/compile-proposals" },
  kb_compile_proposal_approve_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/compile-proposals/{id}/approve",
  },
  kb_compile_proposal_reject_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/compile-proposals/{id}/reject",
  },
  kb_compile_run_cancel_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/compile-runs/{runId}/cancel",
  },
  kb_query_file_cmd: { method: "POST", path: "/api/knowledge/{kbId}/query-file" },
  kb_schema_profile_cmd: { method: "GET", path: "/api/knowledge/{kbId}/schema-profile" },
  kb_schema_issues_cmd: { method: "GET", path: "/api/knowledge/{kbId}/schema-issues" },
  kb_note_source_refs_cmd: { method: "GET", path: "/api/knowledge/{kbId}/note/source-refs" },
  kb_evidence_coverage_cmd: { method: "GET", path: "/api/knowledge/{kbId}/evidence/coverage" },
  kb_evidence_source_claims_cmd: {
    method: "GET",
    path: "/api/knowledge/{kbId}/evidence/sources/{sourceId}/claims",
  },
  kb_evidence_rebuild_cmd: { method: "POST", path: "/api/knowledge/{kbId}/evidence/rebuild" },
  knowledge_agent_search_cmd: { method: "POST", path: "/api/knowledge/agent/search" },
  knowledge_agent_read_cmd: { method: "POST", path: "/api/knowledge/agent/read" },
  knowledge_agent_expand_cmd: { method: "POST", path: "/api/knowledge/agent/expand" },
  knowledge_agent_sources_cmd: { method: "POST", path: "/api/knowledge/agent/sources" },
  knowledge_agent_compile_propose_cmd: {
    method: "POST",
    path: "/api/knowledge/agent/compile/propose",
  },
  attach_session_kb_cmd: { method: "POST", path: "/api/knowledge/attach" },
  detach_session_kb_cmd: { method: "POST", path: "/api/knowledge/detach" },
  attach_project_kb_cmd: { method: "POST", path: "/api/knowledge/attach" },
  detach_project_kb_cmd: { method: "POST", path: "/api/knowledge/detach" },
  list_session_kbs_cmd: { method: "GET", path: "/api/knowledge/attachments" },
  list_project_kbs_cmd: { method: "GET", path: "/api/knowledge/project-attachments" },
  list_kb_notes_cmd: { method: "GET", path: "/api/knowledge/{kbId}/notes" },
  kb_note_read_cmd: { method: "GET", path: "/api/knowledge/{kbId}/note" },
  kb_note_save_cmd: { method: "PUT", path: "/api/knowledge/{kbId}/note" },
  kb_note_delete_cmd: { method: "DELETE", path: "/api/knowledge/{kbId}/note" },
  kb_note_rename_cmd: { method: "POST", path: "/api/knowledge/{kbId}/note/rename" },
  kb_list_dirs_cmd: { method: "GET", path: "/api/knowledge/{kbId}/dirs" },
  kb_list_tags_cmd: { method: "GET", path: "/api/knowledge/{kbId}/tags" },
  knowledge_embedding_get_cmd: { method: "GET", path: "/api/knowledge/embedding" },
  knowledge_embedding_set_default_cmd: {
    method: "POST",
    path: "/api/knowledge/embedding/set-default",
  },
  knowledge_embedding_disable_cmd: { method: "POST", path: "/api/knowledge/embedding/disable" },
  knowledge_embedding_rebuild_cmd: { method: "POST", path: "/api/knowledge/embedding/rebuild" },
  knowledge_chunk_get_cmd: { method: "GET", path: "/api/knowledge/chunk" },
  knowledge_chunk_set_cmd: { method: "POST", path: "/api/knowledge/chunk" },
  knowledge_search_config_get_cmd: { method: "GET", path: "/api/knowledge/search-config" },
  knowledge_search_config_set_cmd: { method: "POST", path: "/api/knowledge/search-config" },
  reindex_note_cmd: { method: "POST", path: "/api/knowledge/{kbId}/note/reindex" },
  reindex_dir_cmd: { method: "POST", path: "/api/knowledge/{kbId}/dir/reindex" },
  list_referenceable_notes_cmd: { method: "POST", path: "/api/knowledge/referenceable-notes" },
  kb_mkdir_cmd: { method: "POST", path: "/api/knowledge/{kbId}/dir" },
  kb_rename_dir_cmd: { method: "POST", path: "/api/knowledge/{kbId}/dir/rename" },
  kb_delete_dir_cmd: { method: "DELETE", path: "/api/knowledge/{kbId}/dir" },
  kb_backlinks_cmd: { method: "GET", path: "/api/knowledge/{kbId}/backlinks" },
  kb_broken_links_cmd: { method: "GET", path: "/api/knowledge/{kbId}/broken-links" },
  kb_orphans_cmd: { method: "GET", path: "/api/knowledge/{kbId}/orphans" },
  kb_graph_cmd: { method: "GET", path: "/api/knowledge/{kbId}/graph" },
  kb_graph_layout_get_cmd: { method: "GET", path: "/api/knowledge/{kbId}/graph/layout" },
  kb_graph_layout_save_cmd: { method: "POST", path: "/api/knowledge/{kbId}/graph/layout" },
  kb_chat_thread_get_cmd: { method: "GET", path: "/api/knowledge/{kbId}/chat/thread" },
  kb_chat_threads_list_cmd: { method: "GET", path: "/api/knowledge/{kbId}/chat/threads" },
  kb_ai_rewrite_cmd: { method: "POST", path: "/api/knowledge/ai/rewrite" },
  kb_rewrite_log_cmd: { method: "POST", path: "/api/knowledge/rewrite/log" },
  kb_maintenance_run_cmd: { method: "POST", path: "/api/knowledge/maintenance/run" },
  kb_maintenance_status_cmd: { method: "GET", path: "/api/knowledge/maintenance/status" },
  kb_maintenance_list_cmd: { method: "GET", path: "/api/knowledge/{kbId}/maintenance/proposals" },
  kb_maintenance_pending_count_cmd: {
    method: "GET",
    path: "/api/knowledge/{kbId}/maintenance/pending-count",
  },
  kb_maintenance_approve_cmd: {
    method: "POST",
    path: "/api/knowledge/maintenance/proposals/{id}/approve",
  },
  kb_maintenance_reject_cmd: {
    method: "POST",
    path: "/api/knowledge/maintenance/proposals/{id}/reject",
  },
  kb_maintenance_reject_all_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/maintenance/reject-all",
  },
  kb_maintenance_config_get_cmd: { method: "GET", path: "/api/knowledge/maintenance/config" },
  kb_maintenance_config_set_cmd: { method: "POST", path: "/api/knowledge/maintenance/config" },
  knowledge_compile_config_get_cmd: { method: "GET", path: "/api/knowledge/compile/config" },
  knowledge_compile_config_set_cmd: { method: "POST", path: "/api/knowledge/compile/config" },
  kb_passive_recall_config_get_cmd: { method: "GET", path: "/api/knowledge/passive-recall/config" },
  kb_passive_recall_config_set_cmd: {
    method: "POST",
    path: "/api/knowledge/passive-recall/config",
  },
  knowledge_media_retention_config_get_cmd: {
    method: "GET",
    path: "/api/knowledge/media-retention/config",
  },
  knowledge_media_retention_config_set_cmd: {
    method: "POST",
    path: "/api/knowledge/media-retention/config",
  },
  knowledge_source_limits_config_get_cmd: {
    method: "GET",
    path: "/api/knowledge/source-limits/config",
  },
  knowledge_source_limits_config_set_cmd: {
    method: "POST",
    path: "/api/knowledge/source-limits/config",
  },
  kb_sprite_observe_cmd: { method: "POST", path: "/api/knowledge/sprite/observe" },
  sprite_config_get_cmd: { method: "GET", path: "/api/knowledge/sprite/config" },
  sprite_config_set_cmd: { method: "POST", path: "/api/knowledge/sprite/config" },
  kb_note_read_ref_cmd: { method: "GET", path: "/api/knowledge/{kbId}/note/resolve" },
  kb_search_cmd: { method: "GET", path: "/api/knowledge/search" },
  kb_file_read_cmd: { method: "GET", path: "/api/knowledge/{kbId}/files/read" },
  kb_file_extract_cmd: { method: "GET", path: "/api/knowledge/{kbId}/files/extract" },
  kb_source_ocr_pages_cmd: {
    method: "GET",
    path: "/api/knowledge/{kbId}/sources/{sourceId}/ocr-pages",
  },
  kb_source_ocr_retry_cmd: {
    method: "POST",
    path: "/api/knowledge/{kbId}/sources/{sourceId}/ocr-retry",
  },
  knowledge_vision_config_get_cmd: { method: "GET", path: "/api/knowledge/vision/config" },
  knowledge_vision_config_set_cmd: { method: "POST", path: "/api/knowledge/vision/config" },
  note_tools_config_get_cmd: { method: "GET", path: "/api/knowledge/note-tools/config" },
  note_tools_config_set_cmd: { method: "POST", path: "/api/knowledge/note-tools/config" },

  // -- Project file browser (workspace-scoped filesystem) --
  project_fs_list: { method: "GET", path: "/api/fs/list" },
  project_fs_capabilities: { method: "GET", path: "/api/fs/capabilities" },
  project_fs_read_text: { method: "GET", path: "/api/fs/read" },
  project_fs_extract: { method: "GET", path: "/api/fs/extract" },
  project_fs_search: { method: "GET", path: "/api/fs/search" },
  project_fs_raw_ticket: { method: "POST", path: "/api/fs/raw-ticket" },
  project_git_info: { method: "GET", path: "/api/fs/git" },
  project_fs_write_text: { method: "PUT", path: "/api/fs/file" },
  project_fs_delete: { method: "DELETE", path: "/api/fs/entry" },
  project_fs_rename: { method: "POST", path: "/api/fs/rename" },
  project_fs_mkdir: { method: "POST", path: "/api/fs/mkdir" },
  project_fs_claim_upload: { method: "POST", path: "/api/fs/upload-claim" },
  discard_chat_attachment_upload: {
    method: "DELETE",
    path: "/api/chat/attachment-stage/{uploadId}",
  },
  file_upload_start: { method: "POST", path: "/api/file-uploads" },
  file_upload_status: { method: "GET", path: "/api/file-uploads/{uploadId}" },
  file_upload_chunk: { method: "PUT", path: "/api/file-uploads/{uploadId}/chunk" },
  file_upload_complete: { method: "POST", path: "/api/file-uploads/{uploadId}/complete" },
  file_upload_discard: { method: "DELETE", path: "/api/file-uploads/{uploadId}" },
  // -- Desktop pet (library/import/activity also available in HTTP mode) --
  get_pet_config_cmd: { method: "GET", path: "/api/pets/config" },
  save_pet_config_cmd: { method: "PUT", path: "/api/pets/config" },
  pet_set_enabled_cmd: { method: "POST", path: "/api/pets/enabled" },
  pet_activate_cmd: { method: "POST", path: "/api/pets/activate" },
  pet_list_cmd: { method: "GET", path: "/api/pets" },
  pet_asset_path_cmd: { method: "GET", path: "/api/pets/asset" },
  pet_codex_candidates_cmd: { method: "GET", path: "/api/pets/codex-candidates" },
  pet_candidate_thumbnail_cmd: {
    method: "GET",
    path: "/api/pets/codex-candidates/{candidateId}/thumbnail",
  },
  pet_preview_thumbnail_cmd: {
    method: "GET",
    path: "/api/pets/import/previews/{previewToken}/thumbnail",
  },
  pet_create_preview_cmd: { method: "POST", path: "/api/pets/create/preview" },
  pet_upgrade_v2_cmd: { method: "POST", path: "/api/pets/upgrade-v2" },
  pet_import_preview_cmd: { method: "POST", path: "/api/pets/import/preview" },
  pet_import_preview_cancel_cmd: {
    method: "POST",
    path: "/api/pets/import/preview/cancel",
  },
  pet_import_commit_cmd: { method: "POST", path: "/api/pets/import/commit" },
  pet_delete_cmd: { method: "POST", path: "/api/pets/delete" },
  pet_restore_cmd: { method: "POST", path: "/api/pets/restore" },
  pet_export_cmd: { method: "POST", path: "/api/pets/export" },
  pet_activity_snapshot_cmd: { method: "GET", path: "/api/pets/activity" },
  pet_take_install_link_cmd: { method: "GET", path: "/api/pets/install-link/pending" },
  pet_apply_window_bounds_cmd: { method: "POST", path: "/api/pets/window/bounds" },
  pet_sync_window_cmd: { method: "POST", path: "/api/pets/window/sync" },
  pet_focus_target_cmd: { method: "POST", path: "/api/pets/focus-target" },
  // Preview by absolute path (file-operations unification). Session-scoped +
  // authorized server-side; raw media first mints a path-bound capability.
  preview_read_text: { method: "GET", path: "/api/sessions/{sessionId}/files/read" },
  preview_extract: { method: "GET", path: "/api/sessions/{sessionId}/files/extract" },
  preview_raw_ticket: {
    method: "POST",
    path: "/api/sessions/{sessionId}/files/by-path-ticket",
  },

  // -- Sessions --
  import_local_codex_sessions_cmd: { method: "POST", path: "/api/sessions/import-codex-local" },
  list_sessions_cmd: { method: "GET", path: "/api/sessions" },
  list_archived_sessions_cmd: { method: "GET", path: "/api/sessions/archived" },
  create_session_cmd: { method: "POST", path: "/api/sessions" },
  fork_session_cmd: { method: "POST", path: "/api/sessions/{sessionId}/fork" },
  create_side_chat_cmd: { method: "POST", path: "/api/sessions/{sessionId}/side-chats" },
  list_side_chats_cmd: { method: "GET", path: "/api/sessions/{sessionId}/side-chats" },
  get_session_cmd: { method: "GET", path: "/api/sessions/{sessionId}" },
  set_session_pinned_cmd: { method: "PATCH", path: "/api/sessions/{sessionId}/pinned" },
  set_session_incognito: { method: "PATCH", path: "/api/sessions/{sessionId}/incognito" },
  get_session_memory_policy_cmd: {
    method: "GET",
    path: "/api/sessions/{sessionId}/memory-policy",
  },
  set_session_memory_policy_cmd: {
    method: "PUT",
    path: "/api/sessions/{sessionId}/memory-policy",
  },
  set_session_working_dir: { method: "PATCH", path: "/api/sessions/{sessionId}/working-dir" },
  update_session_agent_cmd: { method: "PATCH", path: "/api/sessions/{sessionId}/agent" },
  set_session_model: { method: "PATCH", path: "/api/sessions/{sessionId}/model" },
  set_session_temperature: { method: "PATCH", path: "/api/sessions/{sessionId}/temperature" },
  set_session_reasoning_effort: {
    method: "PATCH",
    path: "/api/sessions/{sessionId}/reasoning-effort",
  },
  get_chat_runtime_defaults: { method: "GET", path: "/api/chat/runtime-defaults" },
  purge_session_if_incognito: {
    method: "POST",
    path: "/api/sessions/{sessionId}/purge-if-incognito",
  },
  list_session_mention_candidates_cmd: {
    method: "GET",
    path: "/api/sessions/mention-candidates",
  },
  search_sessions_cmd: { method: "GET", path: "/api/sessions/search" },
  search_session_messages_cmd: { method: "GET", path: "/api/sessions/{sessionId}/messages/search" },
  load_session_artifacts_cmd: { method: "GET", path: "/api/sessions/{sessionId}/artifacts" },
  list_background_jobs: { method: "GET", path: "/api/sessions/{sessionId}/background-jobs" },
  get_background_job: { method: "GET", path: "/api/background-jobs/{jobId}" },
  load_session_environment_cmd: { method: "GET", path: "/api/sessions/{sessionId}/environment" },
  load_session_git_diff_cmd: { method: "GET", path: "/api/sessions/{sessionId}/git-diff" },
  load_session_messages_latest_cmd: { method: "GET", path: "/api/sessions/{sessionId}/messages" },
  load_session_messages_around_cmd: {
    method: "GET",
    path: "/api/sessions/{sessionId}/messages/around",
  },
  load_session_messages_before_cmd: {
    method: "GET",
    path: "/api/sessions/{sessionId}/messages/before",
  },
  load_session_messages_after_cmd: {
    method: "GET",
    path: "/api/sessions/{sessionId}/messages/after",
  },
  get_session_stream_state: { method: "GET", path: "/api/sessions/{sessionId}/stream-state" },
  get_session_stream_snapshot: {
    method: "GET",
    path: "/api/sessions/{sessionId}/stream-snapshot",
  },
  delete_session_cmd: { method: "DELETE", path: "/api/sessions/{sessionId}" },
  set_session_archived_cmd: { method: "PATCH", path: "/api/sessions/{sessionId}/archived" },
  rename_session_cmd: { method: "PATCH", path: "/api/sessions/{sessionId}" },
  mark_session_read_cmd: { method: "POST", path: "/api/sessions/{sessionId}/read" },
  mark_session_read_batch_cmd: { method: "POST", path: "/api/sessions/read-batch" },
  mark_all_sessions_read_cmd: { method: "POST", path: "/api/sessions/read-all" },
  regular_unread_total_cmd: { method: "GET", path: "/api/sessions/unread" },
  next_unread_session_cmd: { method: "GET", path: "/api/sessions/unread/next" },
  compact_context_now: { method: "POST", path: "/api/sessions/{sessionId}/compact" },
  write_export_file: { method: "POST", path: "/api/misc/write-export-file" },
  get_dangerous_mode_status: { method: "GET", path: "/api/security/dangerous-status" },
  set_dangerous_skip_all_approvals: {
    method: "POST",
    path: "/api/security/dangerous-skip-all-approvals",
  },

  // -- Chat --
  // Bundled web UI route. The public owner API remains POST /api/chat and
  // clears uiSurface server-side; both routes share the same chat engine.
  chat: { method: "POST", path: "/api/chat/ui" },
  get_chat_turn: { method: "GET", path: "/api/chat/turns/{turnId}" },
  queue_turn_user_message: { method: "POST", path: "/api/chat/turn-message" },
  list_queued_turn_user_messages: {
    method: "GET",
    path: "/api/chat/turn-message/{sessionId}",
  },
  update_queued_turn_user_message: { method: "PATCH", path: "/api/chat/turn-message" },
  delete_queued_turn_user_message: {
    method: "DELETE",
    path: "/api/chat/turn-message/{sessionId}/{requestId}",
  },
  insert_queued_turn_user_message: { method: "POST", path: "/api/chat/turn-message/insert" },
  cancel_queued_turn_user_message: { method: "POST", path: "/api/chat/turn-message/cancel" },
  control_model_recovery: { method: "POST", path: "/api/chat/recovery/control" },
  stop_chat: { method: "POST", path: "/api/chat/stop" },
  continue_chat: { method: "POST", path: "/api/chat/continue" },
  cancel_runtime_task: { method: "POST", path: "/api/runtime-tasks/cancel" },

  // -- Session-scoped tasks (TaskProgressPanel user controls) --
  list_session_tasks: { method: "GET", path: "/api/sessions/{sessionId}/tasks" },
  create_session_task: { method: "POST", path: "/api/sessions/{sessionId}/tasks" },
  update_task_status: { method: "PATCH", path: "/api/tasks/{id}/status" },
  delete_task: { method: "DELETE", path: "/api/tasks/{id}" },
  set_permission_mode: { method: "POST", path: "/api/chat/permission-mode" },
  set_sandbox_mode: { method: "POST", path: "/api/chat/sandbox-mode" },
  respond_to_approval: { method: "POST", path: "/api/chat/approval" },
  list_pending_approvals: { method: "GET", path: "/api/chat/approvals/pending" },
  save_attachment: { method: "POST", path: "/api/chat/attachment" },
  list_builtin_tools: { method: "GET", path: "/api/chat/tools" },

  // -- Providers --
  get_providers: { method: "GET", path: "/api/providers" },
  add_provider: { method: "POST", path: "/api/providers" },
  update_provider: { method: "PUT", path: "/api/providers/{providerId}" },
  delete_provider: { method: "DELETE", path: "/api/providers/{providerId}" },
  reorder_providers: { method: "POST", path: "/api/providers/reorder" },
  test_provider: { method: "POST", path: "/api/providers/test" },
  discover_provider_models: { method: "POST", path: "/api/providers/discover-models" },
  test_model: { method: "POST", path: "/api/providers/test-model" },
  test_proxy: { method: "POST", path: "/api/config/proxy/test" },
  has_providers: { method: "GET", path: "/api/providers/has-any" },
  get_system_timezone: { method: "GET", path: "/api/system/timezone" },
  get_toolchain_doctor_report: { method: "GET", path: "/api/system/toolchain-doctor" },
  check_auth_status: { method: "GET", path: "/api/auth/codex/status" },
  logout_codex: { method: "POST", path: "/api/auth/codex/logout" },
  try_restore_session: { method: "POST", path: "/api/auth/session/restore" },
  list_canvas_projects: { method: "GET", path: "/api/canvas/projects" },
  get_canvas_project: { method: "GET", path: "/api/canvas/projects/{projectId}" },
  delete_canvas_project: { method: "DELETE", path: "/api/canvas/projects/{projectId}" },
  // -- Artifacts --
  list_artifacts: { method: "GET", path: "/api/artifacts" },
  get_artifact: { method: "GET", path: "/api/artifacts/{id}" },
  list_artifact_versions: { method: "GET", path: "/api/artifacts/{id}/versions" },
  import_artifact: { method: "POST", path: "/api/artifacts/import" },
  restore_artifact: { method: "POST", path: "/api/artifacts/{id}/restore" },
  verify_artifact: { method: "POST", path: "/api/artifacts/{id}/verify" },
  review_artifact_export: { method: "POST", path: "/api/artifacts/{id}/export-review" },
  archive_artifact: { method: "POST", path: "/api/artifacts/{id}/archive" },
  delete_artifact: { method: "DELETE", path: "/api/artifacts/{id}" },

  // -- Design Space --
  list_design_projects_cmd: { method: "GET", path: "/api/design/projects" },
  create_design_project_cmd: { method: "POST", path: "/api/design/projects" },
  update_design_project_cmd: { method: "PUT", path: "/api/design/projects" },
  get_design_project_cmd: { method: "GET", path: "/api/design/projects/{id}" },
  delete_design_project_cmd: { method: "DELETE", path: "/api/design/projects/{id}" },
  duplicate_design_project_cmd: { method: "POST", path: "/api/design/projects/{id}/duplicate" },
  list_design_artifacts_cmd: { method: "GET", path: "/api/design/projects/{projectId}/artifacts" },
  design_review_artifact_cmd: { method: "POST", path: "/api/design/artifacts/{artifactId}/review" },
  get_design_system_kit_cmd: { method: "GET", path: "/api/design/systems/{id}/kit" },
  design_chat_thread_get_cmd: {
    method: "GET",
    path: "/api/design/projects/{projectId}/chat/thread",
  },
  design_chat_threads_list_cmd: {
    method: "GET",
    path: "/api/design/projects/{projectId}/chat/threads",
  },
  create_design_artifact_cmd: { method: "POST", path: "/api/design/artifacts" },
  import_design_image_cmd: { method: "POST", path: "/api/design/artifacts/import-image" },
  generate_design_brand_pack_cmd: { method: "POST", path: "/api/design/artifacts/brand-pack" },
  set_design_presenter_notes_cmd: {
    method: "PUT",
    path: "/api/design/artifacts/{artifactId}/presenter-notes",
  },
  set_design_artifact_dir_cmd: { method: "PUT", path: "/api/design/artifacts/{id}/dir" },
  patch_design_page_style_cmd: { method: "PUT", path: "/api/design/artifacts/{id}/page-style" },
  inpaint_design_image_cmd: { method: "POST", path: "/api/design/artifacts/{id}/inpaint" },
  review_design_artifact_cmd: { method: "GET", path: "/api/design/artifacts/{id}/quality-review" },
  generate_design_artifact_cmd: { method: "POST", path: "/api/design/artifacts/generate" },
  design_ffmpeg_doctor_cmd: { method: "GET", path: "/api/design/ffmpeg/doctor" },
  design_install_ffmpeg_cmd: { method: "POST", path: "/api/design/ffmpeg/install" },
  design_browser_doctor_cmd: { method: "GET", path: "/api/design/browser/doctor" },
  design_install_browser_cmd: { method: "POST", path: "/api/design/browser/install" },
  list_all_design_artifacts_cmd: { method: "GET", path: "/api/design/artifacts" },
  get_design_artifact_cmd: { method: "GET", path: "/api/design/artifacts/{id}" },
  ensure_design_artifact_fresh_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{id}/ensure-fresh",
  },
  delete_design_artifact_cmd: { method: "DELETE", path: "/api/design/artifacts/{id}" },
  rename_design_artifact_cmd: { method: "PUT", path: "/api/design/artifacts/{id}/title" },
  duplicate_design_artifact_cmd: { method: "POST", path: "/api/design/artifacts/{id}/duplicate" },
  reorder_design_artifacts_cmd: {
    method: "POST",
    path: "/api/design/projects/{projectId}/artifacts/reorder",
  },
  list_design_folders_cmd: { method: "GET", path: "/api/design/projects/{projectId}/folders" },
  create_design_folder_cmd: { method: "POST", path: "/api/design/projects/{projectId}/folders" },
  rename_design_folder_cmd: { method: "PUT", path: "/api/design/projects/{projectId}/folders" },
  delete_design_folder_cmd: { method: "DELETE", path: "/api/design/projects/{projectId}/folders" },
  move_design_artifact_cmd: { method: "PUT", path: "/api/design/artifacts/{id}/folder" },
  list_design_artifact_versions_cmd: { method: "GET", path: "/api/design/artifacts/{id}/versions" },
  get_design_artifact_version_html_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/versions/{versionNumber}/html",
  },
  create_design_share_cmd: { method: "POST", path: "/api/design/artifacts/{artifactId}/share" },
  get_design_share_cmd: { method: "GET", path: "/api/design/artifacts/{artifactId}/share" },
  revoke_design_share_cmd: { method: "DELETE", path: "/api/design/artifacts/{artifactId}/share" },
  run_design_visual_regression_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/visual-regression",
  },
  get_design_visual_baseline_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/visual-baseline",
  },
  accept_design_visual_baseline_cmd: { method: "POST", path: "/api/design/visual-baseline" },
  get_design_quality_image_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/quality-image",
  },
  restore_design_visual_baseline_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/visual-baseline/restore",
  },
  get_design_scenarios_cmd: { method: "GET", path: "/api/design/artifacts/{artifactId}/scenarios" },
  save_design_scenarios_cmd: {
    method: "PUT",
    path: "/api/design/artifacts/{artifactId}/scenarios",
  },
  get_design_components_manifest_cmd: {
    method: "GET",
    path: "/api/design/projects/{projectId}/components",
  },
  save_design_components_draft_cmd: {
    method: "PUT",
    path: "/api/design/projects/{projectId}/components/draft",
  },
  publish_design_components_manifest_cmd: {
    method: "POST",
    path: "/api/design/components/publish",
  },
  scan_design_components_cmd: {
    method: "POST",
    path: "/api/design/projects/{projectId}/components/scan",
  },
  preview_figma_roundtrip_cmd: { method: "POST", path: "/api/design/figma-roundtrip/preview" },
  commit_figma_roundtrip_cmd: { method: "POST", path: "/api/design/figma-roundtrip/commit" },
  list_figma_roundtrip_reconciliations_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/figma-roundtrip/reconciliations",
  },
  resolve_figma_roundtrip_reconciliation_cmd: {
    method: "POST",
    path: "/api/design/figma-roundtrip/reconcile",
  },
  list_figma_roundtrip_links_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/figma-roundtrip",
  },
  create_design_review_space_cmd: { method: "POST", path: "/api/design/review-spaces" },
  list_design_review_spaces_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/review-spaces",
  },
  revoke_design_review_space_cmd: {
    method: "DELETE",
    path: "/api/design/artifacts/{artifactId}/review-spaces/{grantId}",
  },
  save_cf_deploy_config_cmd: { method: "PUT", path: "/api/design/deploy/config" },
  get_cf_deploy_config_cmd: { method: "GET", path: "/api/design/deploy/config" },
  deploy_design_artifact_cmd: { method: "POST", path: "/api/design/artifacts/{artifactId}/deploy" },
  probe_design_deploy_cmd: { method: "POST", path: "/api/design/deploy/probe" },
  bind_design_domain_cmd: { method: "POST", path: "/api/design/artifacts/{artifactId}/domains" },
  list_design_domains_cmd: { method: "GET", path: "/api/design/artifacts/{artifactId}/domains" },
  preflight_design_deploy_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/deploy/preflight",
  },
  list_design_deployments_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/deployments",
  },
  save_vercel_deploy_config_cmd: { method: "PUT", path: "/api/design/deploy/vercel/config" },
  get_vercel_deploy_config_cmd: { method: "GET", path: "/api/design/deploy/vercel/config" },
  deploy_design_artifact_vercel_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/deploy/vercel",
  },
  restore_design_version_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/restore",
  },
  patch_design_element_cmd: { method: "POST", path: "/api/design/patch" },
  remove_design_element_cmd: { method: "POST", path: "/api/design/artifacts/{id}/remove-element" },
  insert_design_element_cmd: { method: "POST", path: "/api/design/artifacts/{id}/insert-element" },
  cancel_design_generation_cmd: { method: "POST", path: "/api/design/artifacts/{id}/cancel" },
  export_design_artifact_cmd: { method: "GET", path: "/api/design/artifacts/{id}/export" },
  export_design_handoff_cmd: { method: "GET", path: "/api/design/artifacts/{id}/handoff" },
  bind_design_code_project_cmd: { method: "POST", path: "/api/design/bindings" },
  sync_design_code_binding_cmd: { method: "POST", path: "/api/design/bindings/{id}/sync" },
  list_design_code_bindings_cmd: { method: "GET", path: "/api/design/bindings" },
  unbind_design_code_project_cmd: { method: "DELETE", path: "/api/design/bindings/{id}" },
  get_design_project_code_binding_cmd: {
    method: "GET",
    path: "/api/design/projects/{projectId}/code-binding",
  },
  set_design_project_code_binding_cmd: {
    method: "PUT",
    path: "/api/design/projects/{projectId}/code-binding",
  },
  design_implement_to_code_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/implement",
  },
  design_check_code_drift_cmd: {
    method: "POST",
    path: "/api/design/projects/{projectId}/code-drift/check",
  },
  design_code_drift_changes_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/code-drift",
  },
  design_code_drift_sync_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/code-drift/sync",
  },
  mark_design_artifact_opened_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{id}/opened",
  },
  export_design_pptx_cmd: { method: "POST", path: "/api/design/pptx" },
  export_design_pptx_outline_cmd: {
    method: "GET",
    path: "/api/design/artifacts/{artifactId}/pptx-outline",
  },
  export_design_zip_cmd: { method: "POST", path: "/api/design/zip" },
  export_design_selected_zip_cmd: { method: "POST", path: "/api/design/zip/selected" },
  import_design_md_cmd: { method: "POST", path: "/api/design/systems/import" },
  import_figma_system_cmd: { method: "POST", path: "/api/design/systems/figma" },
  export_design_md_cmd: { method: "GET", path: "/api/design/systems/{systemId}/design-md" },
  export_design_tokens_cmd: { method: "GET", path: "/api/design/systems/{systemId}/tokens/export" },
  critique_design_artifact_cmd: { method: "POST", path: "/api/design/artifacts/{id}/critique" },
  restyle_design_artifact_cmd: { method: "POST", path: "/api/design/artifacts/{id}/restyle" },
  list_design_systems_cmd: { method: "GET", path: "/api/design/systems" },
  get_design_system_cmd: { method: "GET", path: "/api/design/systems/{id}" },
  save_design_system_cmd: { method: "POST", path: "/api/design/systems" },
  extract_design_system_cmd: { method: "POST", path: "/api/design/systems/extract" },
  propose_design_directions_cmd: { method: "POST", path: "/api/design/directions" },
  list_design_recipes_cmd: { method: "GET", path: "/api/design/recipes" },
  get_design_recipe_demo_cmd: { method: "GET", path: "/api/design/recipes/{id}/demo" },
  export_design_native_cmd: { method: "GET", path: "/api/design/artifacts/{id}/native" },
  delete_design_system_cmd: { method: "DELETE", path: "/api/design/systems/{id}" },
  rename_design_system_cmd: { method: "PATCH", path: "/api/design/systems/{id}" },
  get_design_config_cmd: { method: "GET", path: "/api/config/design" },
  save_design_config_cmd: { method: "PUT", path: "/api/config/design" },
  design_comment_add_cmd: { method: "POST", path: "/api/design/artifacts/{artifactId}/comments" },
  design_comment_list_cmd: { method: "GET", path: "/api/design/artifacts/{artifactId}/comments" },
  design_comment_relocate_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/comments/{commentId}/relocate",
  },
  design_comment_update_cmd: {
    method: "PUT",
    path: "/api/design/artifacts/{artifactId}/comments/{commentId}",
  },
  design_comment_resolve_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/comments/{commentId}/resolve",
  },
  design_comment_delete_cmd: {
    method: "DELETE",
    path: "/api/design/artifacts/{artifactId}/comments/{commentId}",
  },
  design_comment_refine_cmd: {
    method: "POST",
    path: "/api/design/artifacts/{artifactId}/comments/{commentId}/refine",
  },

  // -- MCP servers --
  mcp_list_servers: { method: "GET", path: "/api/mcp/servers" },
  mcp_add_server: { method: "POST", path: "/api/mcp/servers" },
  mcp_reorder_servers: { method: "POST", path: "/api/mcp/servers/reorder" },
  mcp_update_server: { method: "PUT", path: "/api/mcp/servers/{id}" },
  mcp_remove_server: { method: "DELETE", path: "/api/mcp/servers/{id}" },
  mcp_get_server_status: { method: "GET", path: "/api/mcp/servers/{id}/status" },
  mcp_test_connection: { method: "POST", path: "/api/mcp/servers/{id}/test" },
  mcp_reconnect_server: { method: "POST", path: "/api/mcp/servers/{id}/reconnect" },
  mcp_start_oauth: { method: "POST", path: "/api/mcp/servers/{id}/oauth/start" },
  mcp_sign_out: { method: "POST", path: "/api/mcp/servers/{id}/oauth/sign-out" },
  mcp_list_tools: { method: "GET", path: "/api/mcp/servers/{id}/tools" },
  mcp_get_recent_logs: { method: "GET", path: "/api/mcp/servers/{id}/logs" },
  mcp_import_claude_desktop_config: { method: "POST", path: "/api/mcp/import/claude-desktop" },
  mcp_get_global_settings: { method: "GET", path: "/api/mcp/global" },
  mcp_update_global_settings: { method: "PUT", path: "/api/mcp/global" },

  // -- Models --
  get_available_models: { method: "GET", path: "/api/models" },
  get_active_model: { method: "GET", path: "/api/models/active" },
  set_active_model: { method: "POST", path: "/api/models/active" },
  get_fallback_models: { method: "GET", path: "/api/models/fallback" },
  set_fallback_models: { method: "POST", path: "/api/models/fallback" },
  get_vision_model: { method: "GET", path: "/api/models/vision" },
  set_vision_model: { method: "PUT", path: "/api/models/vision" },
  get_automation_model_chain: { method: "GET", path: "/api/models/automation" },
  set_automation_model_chain: { method: "PUT", path: "/api/models/automation" },
  set_reasoning_effort: { method: "POST", path: "/api/models/reasoning-effort" },
  get_global_reasoning_effort: { method: "GET", path: "/api/models/global-reasoning-effort" },
  set_global_reasoning_effort: { method: "POST", path: "/api/models/global-reasoning-effort" },
  get_current_settings: { method: "GET", path: "/api/models/settings" },
  get_global_temperature: { method: "GET", path: "/api/models/temperature" },
  set_global_temperature: { method: "POST", path: "/api/models/temperature" },

  // -- Agents --
  list_agents: { method: "GET", path: "/api/agents" },
  list_all_agents: { method: "GET", path: "/api/agents/all" },
  reorder_agents: { method: "POST", path: "/api/agents/reorder" },
  get_agent_template: { method: "GET", path: "/api/agents/template" },
  initialize_agent: { method: "POST", path: "/api/agents/initialize" },
  get_agent_config: { method: "GET", path: "/api/agents/{id}" },
  save_agent_config_cmd: { method: "PUT", path: "/api/agents/{id}" },
  patch_agent_model_defaults: { method: "PATCH", path: "/api/agents/{id}/model-defaults" },
  preview_agent_delete: { method: "GET", path: "/api/agents/{id}/delete-preview" },
  set_agent_enabled: { method: "PATCH", path: "/api/agents/{id}/enabled" },
  delete_agent: { method: "DELETE", path: "/api/agents/{id}" },
  get_agent_markdown: { method: "GET", path: "/api/agents/{id}/markdown" },
  save_agent_markdown: { method: "PUT", path: "/api/agents/{id}/markdown" },
  render_persona_to_soul_md: { method: "POST", path: "/api/agents/{id}/persona/render-soul-md" },
  get_agent_memory_md: { method: "GET", path: "/api/agents/{id}/memory-md" },
  save_agent_memory_md: { method: "PUT", path: "/api/agents/{id}/memory-md" },
  dreaming_run_now: { method: "POST", path: "/api/dreaming/run" },
  dreaming_run_resolver: { method: "POST", path: "/api/dreaming/resolver" },
  dreaming_resolver_preflight: { method: "GET", path: "/api/dreaming/resolver/preflight" },
  dreaming_run_profile: { method: "POST", path: "/api/dreaming/profile/run" },
  dreaming_list_profile_snapshots: { method: "GET", path: "/api/dreaming/profile" },
  dreaming_list_diaries: { method: "GET", path: "/api/dreaming/diaries" },
  dreaming_read_diary: { method: "GET", path: "/api/dreaming/diaries/{filename}" },
  dreaming_is_running: { method: "GET", path: "/api/dreaming/status" },
  dreaming_last_report: { method: "GET", path: "/api/dreaming/last-report" },
  dreaming_idle_status: { method: "GET", path: "/api/dreaming/idle-status" },
  dreaming_list_runs: { method: "GET", path: "/api/dreaming/runs" },
  dreaming_get_run: { method: "GET", path: "/api/dreaming/runs/{id}" },
  dreaming_list_decisions: { method: "GET", path: "/api/dreaming/decisions" },
  dreaming_list_decisions_page: { method: "GET", path: "/api/dreaming/decisions/page" },
  dreaming_evidence_quote: { method: "GET", path: "/api/dreaming/evidence/quote" },
  validate_cron_expression: { method: "POST", path: "/api/cron/validate" },
  scan_openclaw_agents: { method: "GET", path: "/api/agents/openclaw/scan" },
  import_openclaw_agents: { method: "POST", path: "/api/agents/openclaw/import" },
  scan_openclaw_full: { method: "GET", path: "/api/agents/openclaw/scan-full" },
  import_openclaw_full: { method: "POST", path: "/api/agents/openclaw/import-full" },

  // -- User config --
  get_user_config: { method: "GET", path: "/api/config/user" },
  save_user_config: { method: "PUT", path: "/api/config/user" },
  reset_settings_section: { method: "POST", path: "/api/config/reset-section" },
  get_default_agent_id: { method: "GET", path: "/api/config/default-agent" },
  set_default_agent_id: { method: "PUT", path: "/api/config/default-agent" },

  // -- Memory --
  memory_search: { method: "POST", path: "/api/memory/search" },
  memory_list: { method: "GET", path: "/api/memory" },
  memory_count: { method: "GET", path: "/api/memory/count" },
  memory_stats: { method: "GET", path: "/api/memory/stats" },
  memory_health: { method: "GET", path: "/api/memory/health" },
  memory_repair: { method: "POST", path: "/api/memory/repair" },
  memory_db_snapshot_restore_preview: {
    method: "POST",
    path: "/api/memory/db-snapshot/restore-preview",
  },
  memory_db_snapshot_restore: {
    method: "POST",
    path: "/api/memory/db-snapshot/restore",
  },
  memory_episode_add: { method: "POST", path: "/api/memory/episodes" },
  memory_episode_list_page: { method: "POST", path: "/api/memory/episodes/page" },
  memory_episode_get: { method: "GET", path: "/api/memory/episodes/{id}" },
  memory_episode_update: { method: "PATCH", path: "/api/memory/episodes/{id}" },
  memory_episode_archive: { method: "POST", path: "/api/memory/episodes/{id}/archive" },
  memory_episode_restore: { method: "POST", path: "/api/memory/episodes/{id}/restore" },
  memory_procedure_add: { method: "POST", path: "/api/memory/procedures" },
  memory_episode_promote_procedure: {
    method: "POST",
    path: "/api/memory/episodes/{id}/promote-procedure",
  },
  memory_procedure_list_page: { method: "POST", path: "/api/memory/procedures/page" },
  memory_procedure_get: { method: "GET", path: "/api/memory/procedures/{id}" },
  memory_procedure_update: { method: "PATCH", path: "/api/memory/procedures/{id}" },
  memory_procedure_archive: { method: "POST", path: "/api/memory/procedures/{id}/archive" },
  memory_procedure_restore: { method: "POST", path: "/api/memory/procedures/{id}/restore" },
  memory_experience_history_page: {
    method: "POST",
    path: "/api/memory/experience/history/page",
  },
  memory_add: { method: "POST", path: "/api/memory" },
  memory_get: { method: "GET", path: "/api/memory/{id}" },
  memory_history: { method: "GET", path: "/api/memory/history" },
  memory_history_page: { method: "GET", path: "/api/memory/history/page" },
  memory_audit_page: { method: "GET", path: "/api/memory/audit/page" },
  claim_schema_metadata: { method: "GET", path: "/api/claims/schema" },
  claim_list: { method: "GET", path: "/api/claims" },
  claim_list_page: { method: "GET", path: "/api/claims/page" },
  claim_conflict_summaries: { method: "POST", path: "/api/claims/conflict-summaries" },
  claim_evidence_summaries: { method: "POST", path: "/api/claims/evidence-summaries" },
  claim_review_summaries: { method: "POST", path: "/api/claims/review-summaries" },
  claim_get: { method: "GET", path: "/api/claims/{id}" },
  claim_graph: { method: "GET", path: "/api/claims/{id}/graph" },
  claim_conflicts: { method: "GET", path: "/api/claims/{id}/conflicts" },
  claim_conflict_details: { method: "GET", path: "/api/claims/{id}/conflict-details" },
  claim_update: { method: "PATCH", path: "/api/claims/{id}" },
  claim_forget: { method: "POST", path: "/api/claims/{id}/forget" },
  memory_backfill_plan: { method: "GET", path: "/api/memory/backfill/plan" },
  memory_backfill_apply: { method: "POST", path: "/api/memory/backfill/apply" },
  memory_update: { method: "PUT", path: "/api/memory/{id}" },
  memory_delete: { method: "DELETE", path: "/api/memory/{id}" },
  memory_toggle_pin: { method: "POST", path: "/api/memory/{id}/pin" },
  memory_delete_batch: { method: "POST", path: "/api/memory/delete-batch" },
  memory_reembed: { method: "POST", path: "/api/memory/reembed" },
  memory_export: { method: "POST", path: "/api/memory/export" },
  memory_backup_export: { method: "POST", path: "/api/memory/backup/export" },
  memory_backup_export_encrypted: { method: "POST", path: "/api/memory/backup/export-encrypted" },
  memory_backup_preview: { method: "POST", path: "/api/memory/backup/preview" },
  memory_backup_restore_legacy: { method: "POST", path: "/api/memory/backup/restore-legacy" },
  memory_backup_restore_structured: {
    method: "POST",
    path: "/api/memory/backup/restore-structured",
  },
  memory_import: { method: "POST", path: "/api/memory/import" },
  memory_import_preview: { method: "POST", path: "/api/memory/import/preview" },
  memory_find_similar: { method: "POST", path: "/api/memory/find-similar" },
  memory_get_import_from_ai_prompt: { method: "GET", path: "/api/memory/import-from-ai-prompt" },
  get_global_memory_md: { method: "GET", path: "/api/memory/global-md" },
  save_global_memory_md: { method: "PUT", path: "/api/memory/global-md" },
  core_memory_get_cmd: { method: "GET", path: "/api/memory/core" },
  core_memory_stats_cmd: { method: "GET", path: "/api/memory/core/stats" },
  core_memory_save_cmd: { method: "PUT", path: "/api/memory/core" },
  core_memory_conflict_get_cmd: { method: "GET", path: "/api/memory/core/conflict" },
  core_memory_conflict_resolve_cmd: { method: "POST", path: "/api/memory/core/conflict" },
  core_memory_topic_list_cmd: { method: "GET", path: "/api/memory/core/topics" },
  core_memory_topic_read_cmd: { method: "GET", path: "/api/memory/core/topic" },
  core_memory_topic_write_cmd: { method: "PUT", path: "/api/memory/core/topic" },
  core_memory_topic_delete_cmd: { method: "DELETE", path: "/api/memory/core/topic" },
  core_memory_topic_search_cmd: { method: "POST", path: "/api/memory/core/topics/search" },
  core_memory_rebuild_index_cmd: { method: "POST", path: "/api/memory/core/topics/rebuild" },
  core_memory_reload_session_cmd: { method: "POST", path: "/api/memory/core/reload-session" },
  core_memory_promote_cmd: { method: "POST", path: "/api/memory/core/promote" },
  pending_memory_list_cmd: { method: "GET", path: "/api/memory/pending" },
  pending_memory_approve_cmd: { method: "POST", path: "/api/memory/pending/approve" },
  pending_memory_reject_cmd: { method: "POST", path: "/api/memory/pending/reject" },

  // -- Memory config --
  get_embedding_config: { method: "GET", path: "/api/config/embedding" },
  save_embedding_config: { method: "PUT", path: "/api/config/embedding" },
  get_embedding_presets: { method: "GET", path: "/api/config/embedding/presets" },
  embedding_model_config_list: { method: "GET", path: "/api/config/embedding-models" },
  embedding_model_config_templates: {
    method: "GET",
    path: "/api/config/embedding-models/templates",
  },
  embedding_model_config_save: { method: "PUT", path: "/api/config/embedding-models" },
  embedding_model_config_delete: { method: "POST", path: "/api/config/embedding-models/delete" },
  embedding_model_config_test: { method: "POST", path: "/api/config/embedding-models/test" },
  memory_embedding_get: { method: "GET", path: "/api/config/memory-embedding" },
  memory_embedding_set_default: { method: "POST", path: "/api/config/memory-embedding/default" },
  memory_embedding_disable: { method: "POST", path: "/api/config/memory-embedding/disable" },
  memory_reembed_start: { method: "POST", path: "/api/memory/reembed-start" },
  get_embedding_cache_config: { method: "GET", path: "/api/config/embedding-cache" },
  save_embedding_cache_config: { method: "PUT", path: "/api/config/embedding-cache" },
  get_dedup_config: { method: "GET", path: "/api/config/dedup" },
  save_dedup_config: { method: "PUT", path: "/api/config/dedup" },
  get_hybrid_search_config: { method: "GET", path: "/api/config/hybrid-search" },
  save_hybrid_search_config: { method: "PUT", path: "/api/config/hybrid-search" },
  get_mmr_config: { method: "GET", path: "/api/config/mmr" },
  save_mmr_config: { method: "PUT", path: "/api/config/mmr" },
  get_multimodal_config: { method: "GET", path: "/api/config/multimodal" },
  save_multimodal_config: { method: "PUT", path: "/api/config/multimodal" },
  get_temporal_decay_config: { method: "GET", path: "/api/config/temporal-decay" },
  save_temporal_decay_config: { method: "PUT", path: "/api/config/temporal-decay" },
  get_extract_config: { method: "GET", path: "/api/config/extract" },
  save_extract_config: { method: "PUT", path: "/api/config/extract" },

  // -- Context compaction --
  get_compact_config: { method: "GET", path: "/api/config/compact" },
  save_compact_config: { method: "PUT", path: "/api/config/compact" },
  get_hooks_config: { method: "GET", path: "/api/config/hooks" },
  save_hooks_config: { method: "PUT", path: "/api/config/hooks" },
  get_session_title_config: { method: "GET", path: "/api/config/session-title" },
  save_session_title_config: { method: "PUT", path: "/api/config/session-title" },

  // -- Behavior awareness --
  get_awareness_config: { method: "GET", path: "/api/config/awareness" },
  save_awareness_config: { method: "PUT", path: "/api/config/awareness" },
  get_session_awareness_override: {
    method: "GET",
    path: "/api/sessions/{sessionId}/awareness-config",
  },
  set_session_awareness_override: {
    method: "PATCH",
    path: "/api/sessions/{sessionId}/awareness-config",
  },

  // -- Plan mode --
  get_plan_mode: { method: "GET", path: "/api/plan/{sessionId}/mode" },
  set_plan_mode: { method: "POST", path: "/api/plan/{sessionId}/mode" },
  get_plan_content: { method: "GET", path: "/api/plan/{sessionId}/content" },
  save_plan_content: { method: "PUT", path: "/api/plan/{sessionId}/content" },
  get_plan_file_path: { method: "GET", path: "/api/plan/{sessionId}/file-path" },
  get_plan_checkpoint: { method: "GET", path: "/api/plan/{sessionId}/checkpoint" },
  get_plan_versions: { method: "GET", path: "/api/plan/{sessionId}/versions" },
  load_plan_version_content: { method: "POST", path: "/api/plan/version/load" },
  restore_plan_version: { method: "POST", path: "/api/plan/{sessionId}/version/restore" },
  plan_rollback: { method: "POST", path: "/api/plan/{sessionId}/rollback" },
  cancel_plan_subagent: { method: "POST", path: "/api/plan/{sessionId}/cancel" },
  list_plans: { method: "POST", path: "/api/plan/list" },
  resolve_plan_mention: { method: "POST", path: "/api/plan/resolve-mention" },
  create_owner_ask_user_question: { method: "POST", path: "/api/ask_user/owner-question" },
  respond_ask_user_question: { method: "POST", path: "/api/ask_user/respond" },
  get_pending_ask_user_group: { method: "GET", path: "/api/plan/{sessionId}/pending-ask-user" },
  set_plan_subagent: { method: "POST", path: "/api/config/plan-subagent" },
  get_plan_subagent: { method: "GET", path: "/api/config/plan-subagent" },
  set_ask_user_question_timeout: { method: "POST", path: "/api/config/ask-user-question-timeout" },
  get_ask_user_question_timeout: { method: "GET", path: "/api/config/ask-user-question-timeout" },
  set_ask_user_question_timeout_enabled: {
    method: "POST",
    path: "/api/config/ask-user-question-timeout-enabled",
  },
  get_ask_user_question_timeout_enabled: {
    method: "GET",
    path: "/api/config/ask-user-question-timeout-enabled",
  },
  get_execution_mode: { method: "GET", path: "/api/sessions/{sessionId}/execution-mode" },
  set_execution_mode: { method: "POST", path: "/api/sessions/{sessionId}/execution-mode" },
  get_workflow_mode: { method: "GET", path: "/api/sessions/{sessionId}/workflow-mode" },
  set_workflow_mode: { method: "POST", path: "/api/sessions/{sessionId}/workflow-mode" },

  // -- Goals --
  get_active_goal: { method: "GET", path: "/api/sessions/{sessionId}/goal" },
  ensure_personal_assistant_home: { method: "POST", path: "/api/personal-assistant/home" },
  get_personal_assistant_unread: { method: "GET", path: "/api/personal-assistant/unread" },
  get_personal_assistant_profile: { method: "GET", path: "/api/personal-assistant/profile" },
  update_personal_assistant_profile: { method: "PUT", path: "/api/personal-assistant/profile" },
  get_personal_assistant_report_style: {
    method: "GET",
    path: "/api/personal-assistant/report-style",
  },
  update_personal_assistant_report_style: {
    method: "PUT",
    path: "/api/personal-assistant/report-style",
  },
  get_execution_notification_ownership: {
    method: "POST",
    path: "/api/chat/notification-ownership",
  },
  get_personal_assistant_attention: { method: "GET", path: "/api/personal-assistant/attention" },
  set_personal_assistant_presence: { method: "POST", path: "/api/personal-assistant/presence" },
  claim_personal_assistant_desktop_notice: {
    method: "POST",
    path: "/api/personal-assistant/attention/desktop/claim",
  },
  finish_personal_assistant_desktop_notice: {
    method: "POST",
    path: "/api/personal-assistant/attention/desktop/{id}/finish",
  },
  set_personal_assistant_source_im_disclosure: {
    method: "PUT",
    path: "/api/personal-assistant/sources/{id}/im-disclosure",
  },
  get_personal_assistant_policy: { method: "GET", path: "/api/personal-assistant/policy" },
  set_personal_assistant_policy: { method: "PUT", path: "/api/personal-assistant/policy" },
  list_personal_assistant_sources: { method: "GET", path: "/api/personal-assistant/sources" },
  add_personal_assistant_source: { method: "POST", path: "/api/personal-assistant/sources" },
  revoke_personal_assistant_source: {
    method: "DELETE",
    path: "/api/personal-assistant/sources/{id}",
  },
  check_personal_assistant_source: {
    method: "POST",
    path: "/api/personal-assistant/sources/{id}/check",
  },
  list_personal_assistant_findings: { method: "GET", path: "/api/personal-assistant/findings" },
  view_personal_assistant_finding: {
    method: "POST",
    path: "/api/personal-assistant/findings/{id}/view",
  },
  ask_personal_assistant_finding: {
    method: "POST",
    path: "/api/personal-assistant/findings/{id}/ask",
  },
  personal_assistant_research_activity: {
    method: "GET",
    path: "/api/personal-assistant/research-activity",
  },
  list_personal_assistant_items: { method: "GET", path: "/api/personal-assistant/items" },
  update_personal_assistant_item_report_style: {
    method: "PUT",
    path: "/api/personal-assistant/items/{id}/report-style",
  },
  list_personal_assistant_updates: { method: "GET", path: "/api/personal-assistant/updates" },
  view_personal_assistant_update: {
    method: "POST",
    path: "/api/personal-assistant/updates/{id}/view",
  },
  stop_personal_assistant_item: { method: "POST", path: "/api/personal-assistant/items/{id}/stop" },
  reschedule_personal_assistant_check: {
    method: "POST",
    path: "/api/personal-assistant/items/{id}/reschedule",
  },
  continue_personal_assistant_item: {
    method: "POST",
    path: "/api/personal-assistant/items/{id}/continue",
  },
  list_personal_assistant_requests: { method: "GET", path: "/api/personal-assistant/requests" },
  cancel_personal_assistant_request: {
    method: "POST",
    path: "/api/personal-assistant/requests/{id}/cancel",
  },
  personal_assistant_inbox: { method: "GET", path: "/api/personal-assistant/watches" },
  personal_assistant_im_status: { method: "GET", path: "/api/personal-assistant/im/status" },
  personal_assistant_im_configure: {
    method: "POST",
    path: "/api/personal-assistant/im/connection",
  },
  personal_assistant_im_wechat_login: {
    method: "POST",
    path: "/api/personal-assistant/im/wechat/login",
  },
  personal_assistant_im_begin_pairing: {
    method: "POST",
    path: "/api/personal-assistant/im/pairing/code",
  },
  personal_assistant_im_confirm_pairing: {
    method: "POST",
    path: "/api/personal-assistant/im/pairing/confirm",
  },
  personal_assistant_im_set_grant: { method: "POST", path: "/api/personal-assistant/im/grants" },
  personal_assistant_im_revoke_grant: {
    method: "DELETE",
    path: "/api/personal-assistant/im/grants/{sessionId}",
  },
  personal_assistant_im_revoke_pairing: {
    method: "DELETE",
    path: "/api/personal-assistant/im/pairing",
  },
  personal_assistant_im_remove_connection: {
    method: "DELETE",
    path: "/api/personal-assistant/im/connection",
  },
  personal_assistant_im_set_notifications_paused: {
    method: "POST",
    path: "/api/personal-assistant/im/notifications",
  },
  watch_personal_goal: {
    method: "POST",
    path: "/api/personal-assistant/watches/{sessionId}/{goalId}",
  },
  unwatch_personal_goal: {
    method: "DELETE",
    path: "/api/personal-assistant/watches/{sessionId}/{goalId}",
  },
  get_autonomy_activity: { method: "GET", path: "/api/sessions/{sessionId}/activity" },
  list_goal_watchdog_findings: { method: "GET", path: "/api/sessions/{sessionId}/goal/watchdog" },
  create_goal: { method: "POST", path: "/api/sessions/{sessionId}/goal" },
  get_goal: { method: "GET", path: "/api/goals/{goalId}" },
  update_goal: { method: "PATCH", path: "/api/goals/{goalId}" },
  pause_goal: { method: "POST", path: "/api/goals/{goalId}/pause" },
  resume_goal: { method: "POST", path: "/api/goals/{goalId}/resume" },
  clear_goal: { method: "POST", path: "/api/goals/{goalId}/clear" },
  evaluate_goal: { method: "POST", path: "/api/goals/{goalId}/evaluate" },
  close_goal: { method: "POST", path: "/api/goals/{goalId}/close" },
  append_goal_follow_up: { method: "POST", path: "/api/goals/{goalId}/follow-ups" },

  // -- Loop schedules --
  list_loop_schedules: { method: "GET", path: "/api/sessions/{sessionId}/loops" },
  list_loop_watchdog_findings: { method: "GET", path: "/api/sessions/{sessionId}/loops/watchdog" },
  create_loop_schedule: { method: "POST", path: "/api/sessions/{sessionId}/loops" },
  get_loop_schedule: { method: "GET", path: "/api/loops/{loopId}" },
  pause_loop_schedule: { method: "POST", path: "/api/loops/{loopId}/pause" },
  resume_loop_schedule: { method: "POST", path: "/api/loops/{loopId}/resume" },
  stop_loop_schedule: { method: "POST", path: "/api/loops/{loopId}/stop" },
  run_loop_schedule_now: { method: "POST", path: "/api/loops/{loopId}/run-now" },
  update_loop_schedule_policy: { method: "PATCH", path: "/api/loops/{loopId}/policy" },

  // -- LSP diagnostics --
  get_lsp_status: { method: "GET", path: "/api/sessions/{sessionId}/lsp/status" },
  get_lsp_diagnostics: { method: "GET", path: "/api/sessions/{sessionId}/lsp/diagnostics" },
  get_context_retrieval: { method: "GET", path: "/api/sessions/{sessionId}/context-retrieval" },
  get_session_ide_context: { method: "GET", path: "/api/sessions/{sessionId}/ide-context" },
  save_session_ide_context: { method: "PUT", path: "/api/sessions/{sessionId}/ide-context" },
  clear_session_ide_context: { method: "DELETE", path: "/api/sessions/{sessionId}/ide-context" },

  // -- Review Engine --
  list_review_runs: { method: "GET", path: "/api/sessions/{sessionId}/review-runs" },
  run_code_review: { method: "POST", path: "/api/sessions/{sessionId}/review-runs" },
  get_review_run: { method: "GET", path: "/api/review-runs/{runId}" },
  update_review_finding_status: { method: "POST", path: "/api/review-findings/{findingId}/status" },
  list_verification_runs: { method: "GET", path: "/api/sessions/{sessionId}/verification-runs" },
  plan_smart_verification: {
    method: "POST",
    path: "/api/sessions/{sessionId}/verification-runs/plan",
  },
  run_smart_verification: {
    method: "POST",
    path: "/api/sessions/{sessionId}/verification-runs/run",
  },
  get_verification_run: { method: "GET", path: "/api/verification-runs/{runId}" },
  run_coding_task_eval_fixture: { method: "POST", path: "/api/coding-eval/task-fixtures/run" },
  list_coding_eval_gold_tasks: { method: "GET", path: "/api/coding-eval/gold-tasks" },
  run_coding_eval_gold_task_pack: { method: "POST", path: "/api/coding-eval/gold-tasks/run" },
  evaluate_coding_eval_strategy_effect: {
    method: "POST",
    path: "/api/coding-eval/strategy-effects/evaluate",
  },
  get_coding_trend_report: { method: "GET", path: "/api/sessions/{sessionId}/coding-trend" },
  list_coding_improvement_proposals: {
    method: "GET",
    path: "/api/sessions/{sessionId}/coding-improvement/proposals",
  },
  generate_coding_improvement_proposals: {
    method: "POST",
    path: "/api/sessions/{sessionId}/coding-improvement/proposals",
  },
  distill_coding_improvement_proposals: {
    method: "POST",
    path: "/api/sessions/{sessionId}/coding-improvement/distill",
  },
  update_coding_improvement_proposal_status: {
    method: "POST",
    path: "/api/coding-improvement/proposals/{proposalId}/status",
  },
  preview_coding_improvement_proposal_action: {
    method: "GET",
    path: "/api/coding-improvement/proposals/{proposalId}/action-preview",
  },
  apply_coding_improvement_proposal: {
    method: "POST",
    path: "/api/coding-improvement/proposals/{proposalId}/apply",
  },
  preview_coding_improvement_proposal_promotion: {
    method: "GET",
    path: "/api/coding-improvement/proposals/{proposalId}/promotion-preview",
  },
  promote_coding_improvement_proposal: {
    method: "POST",
    path: "/api/coding-improvement/proposals/{proposalId}/promote",
  },
  record_coding_eval_run: { method: "POST", path: "/api/coding-improvement/eval-runs" },
  evaluate_coding_eval_release_gate: {
    method: "POST",
    path: "/api/coding-improvement/release-gate/evaluate",
  },
  evaluate_coding_learning_generalization: {
    method: "POST",
    path: "/api/coding-improvement/generalization/evaluate",
  },
  get_coding_benchmark_center: { method: "POST", path: "/api/coding-benchmark/center" },
  create_coding_benchmark_campaign: {
    method: "POST",
    path: "/api/coding-benchmark/campaigns/create",
  },
  list_coding_benchmark_campaigns: { method: "POST", path: "/api/coding-benchmark/campaigns" },
  get_coding_benchmark_campaign: {
    method: "GET",
    path: "/api/coding-benchmark/campaigns/{campaignId}",
  },
  cancel_coding_benchmark_campaign: {
    method: "POST",
    path: "/api/coding-benchmark/campaigns/{campaignId}/cancel",
  },
  run_coding_benchmark_campaign: { method: "POST", path: "/api/coding-benchmark/campaigns/run" },
  get_benchmark_leaderboard: { method: "POST", path: "/api/coding-benchmark/leaderboard" },
  compare_benchmark_models: { method: "POST", path: "/api/coding-benchmark/compare" },
  import_benchmark_task_pack: { method: "POST", path: "/api/coding-benchmark/corpus/import" },
  list_benchmark_task_packs: { method: "POST", path: "/api/coding-benchmark/corpus/packs" },
  get_benchmark_task_pack: {
    method: "GET",
    path: "/api/coding-benchmark/corpus/packs/{packId}/{version}",
  },
  update_benchmark_task_pack_status: {
    method: "POST",
    path: "/api/coding-benchmark/corpus/packs/status",
  },
  validate_benchmark_task_pack: {
    method: "POST",
    path: "/api/coding-benchmark/corpus/packs/validate",
  },
  get_benchmark_corpus_health: { method: "POST", path: "/api/coding-benchmark/corpus/health" },
  generate_benchmark_report: { method: "POST", path: "/api/coding-benchmark/reports/generate" },
  list_benchmark_reports: { method: "POST", path: "/api/coding-benchmark/reports" },
  get_benchmark_report: { method: "GET", path: "/api/coding-benchmark/reports/{reportId}" },
  mark_benchmark_report_release_evidence: {
    method: "POST",
    path: "/api/coding-benchmark/reports/release-evidence",
  },
  evaluate_continuous_benchmark_gate: {
    method: "POST",
    path: "/api/coding-benchmark/continuous-gate/evaluate",
  },
  materialize_benchmark_backlog: {
    method: "POST",
    path: "/api/coding-benchmark/backlog/materialize",
  },
  list_benchmark_backlog: { method: "POST", path: "/api/coding-benchmark/backlog" },
  update_benchmark_backlog_status: { method: "POST", path: "/api/coding-benchmark/backlog/status" },
  list_domain_workflow_templates: { method: "POST", path: "/api/domain-workflows/templates" },
  save_domain_workflow_template: { method: "POST", path: "/api/domain-workflows/templates/save" },
  preview_domain_workflow: { method: "POST", path: "/api/domain-workflows/preview" },
  record_domain_evidence: { method: "POST", path: "/api/domain-evidence/record" },
  list_domain_evidence: { method: "POST", path: "/api/domain-evidence" },
  evaluate_domain_artifact_export_guard: {
    method: "POST",
    path: "/api/domain-artifact-export-guard/evaluate",
  },
  evaluate_domain_connector_action_guard: {
    method: "POST",
    path: "/api/domain-connector-action-guard/evaluate",
  },
  evaluate_domain_connector_e2e_gate: {
    method: "POST",
    path: "/api/domain-connector-e2e-gate/evaluate",
  },
  list_domain_eval_tasks: { method: "POST", path: "/api/domain-eval/tasks" },
  run_domain_eval_task: { method: "POST", path: "/api/domain-eval/runs/run" },
  run_domain_eval_fixture: { method: "POST", path: "/api/domain-eval/fixtures/run" },
  import_domain_eval_case: { method: "POST", path: "/api/domain-eval/cases/import" },
  record_domain_eval_calibration: { method: "POST", path: "/api/domain-eval/calibrations/record" },
  list_domain_eval_calibrations: { method: "POST", path: "/api/domain-eval/calibrations" },
  list_domain_eval_runs: { method: "POST", path: "/api/domain-eval/runs" },
  list_domain_eval_fixture_runs: { method: "POST", path: "/api/domain-eval/fixture-runs" },
  create_domain_eval_campaign: { method: "POST", path: "/api/domain-eval/campaigns/create" },
  list_domain_eval_campaigns: { method: "POST", path: "/api/domain-eval/campaigns" },
  get_domain_eval_campaign: { method: "GET", path: "/api/domain-eval/campaigns/{campaignId}" },
  cancel_domain_eval_campaign: {
    method: "POST",
    path: "/api/domain-eval/campaigns/{campaignId}/cancel",
  },
  run_domain_eval_campaign: { method: "POST", path: "/api/domain-eval/campaigns/run" },
  get_domain_eval_campaign_leaderboard: {
    method: "POST",
    path: "/api/domain-eval/campaigns/leaderboard",
  },
  evaluate_domain_quality_gate: { method: "POST", path: "/api/domain-quality-gate/evaluate" },
  evaluate_domain_readiness_gate: { method: "POST", path: "/api/domain-readiness-gate/evaluate" },
  evaluate_domain_operational_gate: {
    method: "POST",
    path: "/api/domain-operational-gate/evaluate",
  },
  generate_domain_soak_report: { method: "POST", path: "/api/domain-soak-report/generate" },
  list_domain_quality_runs: {
    method: "GET",
    path: "/api/sessions/{sessionId}/domain-quality-runs",
  },
  get_domain_quality_run: { method: "GET", path: "/api/domain-quality-runs/{runId}" },
  run_domain_quality: { method: "POST", path: "/api/domain-quality-runs/run" },

  // -- Evaluation Center --
  eval_readiness: { method: "GET", path: "/api/evaluation/readiness" },
  eval_catalog: { method: "GET", path: "/api/evaluation/catalog" },
  eval_list_model_options: { method: "GET", path: "/api/evaluation/model-options" },
  eval_preview: { method: "POST", path: "/api/evaluation/preview" },
  eval_start: { method: "POST", path: "/api/evaluation/start" },
  eval_cancel: { method: "POST", path: "/api/evaluation/cancel" },
  eval_retry: { method: "POST", path: "/api/evaluation/retry" },
  eval_list_history: { method: "POST", path: "/api/evaluation/history" },
  eval_get_experiment: {
    method: "GET",
    path: "/api/evaluation/experiments/{experimentId}",
  },
  eval_compare: { method: "POST", path: "/api/evaluation/compare" },
  eval_trends: { method: "POST", path: "/api/evaluation/trends" },
  eval_get_trial: {
    method: "GET",
    path: "/api/evaluation/experiments/{experimentId}/campaigns/{campaignId}/trials/{trialId}",
  },
  eval_set_pinned: { method: "POST", path: "/api/evaluation/pin" },
  eval_import_bundle: { method: "POST", path: "/api/evaluation/import" },
  eval_import_unverified: { method: "POST", path: "/api/evaluation/import-unverified" },
  eval_export_local_bundle: { method: "POST", path: "/api/evaluation/export" },
  eval_create_baseline: { method: "POST", path: "/api/evaluation/baselines" },
  eval_list_baselines: { method: "PUT", path: "/api/evaluation/baselines" },
  eval_delete_baseline: {
    method: "DELETE",
    path: "/api/evaluation/baselines/{baselineId}",
  },
  eval_create_annotation: { method: "POST", path: "/api/evaluation/annotations" },
  eval_list_annotations: {
    method: "GET",
    path: "/api/evaluation/experiments/{experimentId}/annotations",
  },

  // -- Managed worktrees --
  list_managed_worktrees: { method: "GET", path: "/api/sessions/{sessionId}/worktrees" },
  create_managed_worktree: { method: "POST", path: "/api/sessions/{sessionId}/worktrees" },
  get_managed_worktree: { method: "GET", path: "/api/worktrees/{worktreeId}" },
  get_project_bootstrap_run: { method: "GET", path: "/api/project-bootstrap/{requestId}" },
  cancel_project_bootstrap: { method: "POST", path: "/api/project-bootstrap/{requestId}/cancel" },
  archive_managed_worktree: { method: "POST", path: "/api/worktrees/{worktreeId}/archive" },
  restore_managed_worktree: { method: "POST", path: "/api/worktrees/{worktreeId}/restore" },
  handoff_managed_worktree: { method: "POST", path: "/api/worktrees/{worktreeId}/handoff" },

  // -- Session Git control --
  load_session_git_control_cmd: { method: "GET", path: "/api/sessions/{sessionId}/git" },
  load_session_git_diff_snapshot_cmd: {
    method: "GET",
    path: "/api/sessions/{sessionId}/git/diff",
  },
  mutate_session_git_index_cmd: { method: "POST", path: "/api/sessions/{sessionId}/git/index" },
  switch_session_git_branch_cmd: {
    method: "POST",
    path: "/api/sessions/{sessionId}/git/branch/switch",
  },
  create_session_git_branch_cmd: {
    method: "POST",
    path: "/api/sessions/{sessionId}/git/branch/create",
  },
  commit_session_git_cmd: { method: "POST", path: "/api/sessions/{sessionId}/git/commit" },
  push_session_git_cmd: { method: "POST", path: "/api/sessions/{sessionId}/git/push" },
  session_git_pr_preflight_cmd: {
    method: "GET",
    path: "/api/sessions/{sessionId}/git/pull-request",
  },
  load_session_git_pr_feedback_cmd: {
    method: "GET",
    path: "/api/sessions/{sessionId}/git/pull-request/feedback",
  },
  create_session_git_pr_cmd: {
    method: "POST",
    path: "/api/sessions/{sessionId}/git/pull-request",
  },
  enable_session_git_pr_auto_merge_cmd: {
    method: "POST",
    path: "/api/sessions/{sessionId}/git/pull-request/auto-merge",
  },
  handoff_session_git_cmd: { method: "POST", path: "/api/sessions/{sessionId}/git/handoff" },
  get_git_operation_run_cmd: { method: "GET", path: "/api/git-runs/{requestId}" },

  // -- Interactive terminal --
  terminal_create: { method: "POST", path: "/api/terminals" },
  terminal_list: { method: "GET", path: "/api/terminals" },
  terminal_snapshot: { method: "GET", path: "/api/terminals/{terminalId}" },
  terminal_write: { method: "POST", path: "/api/terminals/{terminalId}/input" },
  terminal_resize: { method: "POST", path: "/api/terminals/{terminalId}/resize" },
  terminal_close: { method: "DELETE", path: "/api/terminals/{terminalId}" },

  // -- Workflow runs --
  list_workflow_runs: { method: "GET", path: "/api/sessions/{sessionId}/workflow-runs" },
  list_workflow_watchdog_findings: {
    method: "GET",
    path: "/api/sessions/{sessionId}/workflow-runs/watchdog",
  },
  preview_workflow_script: {
    method: "POST",
    path: "/api/sessions/{sessionId}/workflow-runs/preview",
  },
  create_workflow_run: { method: "POST", path: "/api/sessions/{sessionId}/workflow-runs" },
  list_saved_workflow_templates: { method: "POST", path: "/api/workflow-templates" },
  save_workflow_template_from_run: { method: "POST", path: "/api/workflow-templates/save" },
  create_workflow_run_from_template: { method: "POST", path: "/api/workflow-templates/run" },
  get_workflow_run: { method: "GET", path: "/api/workflow-runs/{runId}" },
  run_workflow_run: { method: "POST", path: "/api/workflow-runs/{runId}/run" },
  pause_workflow_run: { method: "POST", path: "/api/workflow-runs/{runId}/pause" },
  resume_workflow_run: { method: "POST", path: "/api/workflow-runs/{runId}/resume" },
  approve_workflow_run: { method: "POST", path: "/api/workflow-runs/{runId}/approve" },
  cancel_workflow_run: { method: "POST", path: "/api/workflow-runs/{runId}/cancel" },

  // -- Cron --
  cron_list_jobs: { method: "GET", path: "/api/cron/jobs" },
  cron_get_job: { method: "GET", path: "/api/cron/jobs/{id}" },
  cron_get_job_snapshot: { method: "GET", path: "/api/cron/jobs/{id}/snapshot" },
  cron_preflight: { method: "POST", path: "/api/cron/preflight" },
  cron_create_job: { method: "POST", path: "/api/cron/jobs" },
  cron_update_job: { method: "PUT", path: "/api/cron/jobs/{id}" },
  cron_toggle_job: { method: "POST", path: "/api/cron/jobs/{id}/toggle" },
  cron_delete_job: { method: "DELETE", path: "/api/cron/jobs/{id}" },
  cron_run_now: { method: "POST", path: "/api/cron/jobs/{id}/run" },
  cron_cancel_run: { method: "POST", path: "/api/cron/runs/{runLogId}/cancel" },
  cron_jobs_referencing_account: {
    method: "GET",
    path: "/api/cron/jobs-referencing-account/{accountId}",
  },
  cron_get_run_logs: { method: "GET", path: "/api/cron/jobs/{jobId}/logs" },
  cron_get_calendar_events: { method: "GET", path: "/api/cron/calendar" },
  cron_run_timeline: { method: "GET", path: "/api/cron/timeline" },
  cron_unread_total: { method: "GET", path: "/api/cron/unread" },
  cron_mark_all_read: { method: "POST", path: "/api/cron/read-all" },
  cron_workspace_resources: { method: "GET", path: "/api/cron/workspaces" },
  cron_workspace_resource_for_run: {
    method: "GET",
    path: "/api/cron/runs/{runLogId}/workspace",
  },
  cron_workspace_takeover: {
    method: "POST",
    path: "/api/cron/jobs/{jobId}/workspace/takeover",
  },
  cron_workspace_return: {
    method: "POST",
    path: "/api/cron/jobs/{jobId}/workspace/return",
  },
  cron_workspace_discard_run: {
    method: "POST",
    path: "/api/cron/runs/{runLogId}/workspace/discard",
  },
  cron_workspace_discard_task: {
    method: "POST",
    path: "/api/cron/jobs/{jobId}/workspace/discard",
  },

  // -- Dashboard --
  dashboard_overview: { method: "POST", path: "/api/dashboard/overview" },
  dashboard_token_usage: { method: "POST", path: "/api/dashboard/token-usage" },
  dashboard_tool_usage: { method: "POST", path: "/api/dashboard/tool-usage" },
  dashboard_sessions: { method: "POST", path: "/api/dashboard/sessions" },
  dashboard_errors: { method: "POST", path: "/api/dashboard/errors" },
  dashboard_tasks: { method: "POST", path: "/api/dashboard/tasks" },
  dashboard_control_plane: { method: "POST", path: "/api/dashboard/control-plane" },
  dashboard_system_metrics: { method: "GET", path: "/api/dashboard/system-metrics" },
  dashboard_session_list: { method: "POST", path: "/api/dashboard/session-list" },
  dashboard_message_list: { method: "POST", path: "/api/dashboard/message-list" },
  dashboard_tool_call_list: { method: "POST", path: "/api/dashboard/tool-call-list" },
  dashboard_error_list: { method: "POST", path: "/api/dashboard/error-list" },
  dashboard_agent_list: { method: "POST", path: "/api/dashboard/agent-list" },
  dashboard_overview_delta: { method: "POST", path: "/api/dashboard/overview-delta" },
  dashboard_insights: { method: "POST", path: "/api/dashboard/insights" },

  // -- Async / Deferred tools + Memory selection --
  get_async_tools_config: { method: "GET", path: "/api/config/async-tools" },
  save_async_tools_config: { method: "PUT", path: "/api/config/async-tools" },
  get_cron_config: { method: "GET", path: "/api/config/cron" },
  save_cron_config: { method: "PUT", path: "/api/config/cron" },
  get_deferred_tools_config: { method: "GET", path: "/api/config/deferred-tools" },
  save_deferred_tools_config: { method: "PUT", path: "/api/config/deferred-tools" },
  get_memory_runtime_config: { method: "GET", path: "/api/config/memory-runtime" },
  get_memory_core_budget_status: {
    method: "GET",
    path: "/api/config/memory-core-budget-status",
  },
  save_memory_runtime_config: { method: "PUT", path: "/api/config/memory-runtime" },
  get_memory_selection_config: { method: "GET", path: "/api/config/memory-selection" },
  save_memory_selection_config: { method: "PUT", path: "/api/config/memory-selection" },
  get_memory_budget_config: { method: "GET", path: "/api/config/memory-budget" },
  save_memory_budget_config: { method: "PUT", path: "/api/config/memory-budget" },
  get_external_memory_providers_config: {
    method: "GET",
    path: "/api/config/external-memory-providers",
  },
  get_external_memory_providers_preflight: {
    method: "GET",
    path: "/api/config/external-memory-providers/preflight",
  },
  run_external_memory_provider_sync: {
    method: "POST",
    path: "/api/config/external-memory-providers/sync",
  },
  test_external_memory_provider_connection: {
    method: "POST",
    path: "/api/config/external-memory-providers/{providerId}/test",
  },
  get_external_memory_provider_credential_status: {
    method: "GET",
    path: "/api/config/external-memory-providers/{providerId}/credentials",
  },
  save_external_memory_provider_credentials: {
    method: "PUT",
    path: "/api/config/external-memory-providers/{providerId}/credentials",
  },
  clear_external_memory_provider_credentials: {
    method: "DELETE",
    path: "/api/config/external-memory-providers/{providerId}/credentials",
  },
  save_external_memory_providers_config: {
    method: "PUT",
    path: "/api/config/external-memory-providers",
  },

  // -- Recap --
  get_recap_config: { method: "GET", path: "/api/config/recap" },
  save_recap_config: { method: "PUT", path: "/api/config/recap" },
  get_recall_summary_config: { method: "GET", path: "/api/config/recall-summary" },
  save_recall_summary_config: { method: "PUT", path: "/api/config/recall-summary" },
  get_dreaming_config: { method: "GET", path: "/api/config/dreaming" },
  save_dreaming_config: { method: "PUT", path: "/api/config/dreaming" },
  recap_generate: { method: "POST", path: "/api/recap/generate" },
  recap_list_reports: { method: "POST", path: "/api/recap/reports" },
  recap_get_report: { method: "GET", path: "/api/recap/reports/{id}" },
  recap_delete_report: { method: "DELETE", path: "/api/recap/reports/{id}" },
  recap_export_html: { method: "POST", path: "/api/recap/reports/{id}/export" },

  // -- Logging --
  query_logs_cmd: { method: "POST", path: "/api/logs/query" },
  frontend_log: { method: "POST", path: "/api/logs/frontend" },
  frontend_log_batch: { method: "POST", path: "/api/logs/frontend-batch" },
  get_log_stats_cmd: { method: "GET", path: "/api/logs/stats" },
  get_log_config_cmd: { method: "GET", path: "/api/logs/config" },
  save_log_config_cmd: { method: "PUT", path: "/api/logs/config" },
  list_log_files_cmd: { method: "GET", path: "/api/logs/files" },
  read_log_file_cmd: { method: "GET", path: "/api/logs/file" },
  get_log_file_path_cmd: { method: "GET", path: "/api/logs/file-path" },
  export_logs_cmd: { method: "POST", path: "/api/logs/export" },
  clear_logs_cmd: { method: "POST", path: "/api/logs/clear" },

  // -- Notifications --
  get_notification_config: { method: "GET", path: "/api/config/notification" },
  save_notification_config: { method: "PUT", path: "/api/config/notification" },
  get_auto_update_config: { method: "GET", path: "/api/config/auto-update" },
  set_auto_update_config: { method: "PUT", path: "/api/config/auto-update" },
  get_startup_notification_config: { method: "GET", path: "/api/config/startup-notification" },
  save_startup_notification_config: { method: "PUT", path: "/api/config/startup-notification" },

  // -- Server --
  get_server_config: { method: "GET", path: "/api/config/server" },
  save_server_config: { method: "PUT", path: "/api/config/server" },
  rotate_server_token: { method: "POST", path: "/api/auth/token/rotate" },
  get_server_runtime_status: { method: "GET", path: "/api/server/status" },

  // -- Proxy --
  get_proxy_config: { method: "GET", path: "/api/config/proxy" },
  save_proxy_config: { method: "PUT", path: "/api/config/proxy" },

  // -- Shortcuts --
  get_shortcut_config: { method: "GET", path: "/api/config/shortcuts" },
  save_shortcut_config: { method: "PUT", path: "/api/config/shortcuts" },
  set_shortcuts_paused: { method: "POST", path: "/api/config/shortcuts/pause" },
  get_quick_prompt_config: { method: "GET", path: "/api/config/quick-prompts" },
  add_quick_prompt: { method: "POST", path: "/api/config/quick-prompts" },

  // -- Sandbox --
  get_sandbox_config: { method: "GET", path: "/api/config/sandbox" },
  set_sandbox_config: { method: "PUT", path: "/api/config/sandbox" },
  check_sandbox_available: { method: "GET", path: "/api/config/sandbox/status" },

  // -- Canvas --
  get_canvas_config: { method: "GET", path: "/api/config/canvas" },
  save_canvas_config: { method: "PUT", path: "/api/config/canvas" },
  canvas_submit_snapshot: { method: "POST", path: "/api/canvas/snapshot/{requestId}" },
  canvas_submit_eval_result: { method: "POST", path: "/api/canvas/eval/{requestId}" },
  show_canvas_panel: { method: "POST", path: "/api/canvas/show" },
  list_canvas_projects_by_session: { method: "GET", path: "/api/canvas/by-session/{sessionId}" },

  // -- Image generation --
  get_media_gen_config: { method: "GET", path: "/api/config/media-gen" },
  add_media_provider: { method: "POST", path: "/api/config/media-gen/providers" },
  update_media_provider: { method: "PUT", path: "/api/config/media-gen/providers/{providerId}" },
  delete_media_provider: { method: "DELETE", path: "/api/config/media-gen/providers/{providerId}" },
  reorder_media_providers: { method: "PUT", path: "/api/config/media-gen/providers/reorder" },
  set_media_default_chain: { method: "PUT", path: "/api/config/media-gen/chains/{function}" },
  update_media_gen_defaults: { method: "PUT", path: "/api/config/media-gen/defaults" },
  get_media_provider_templates: { method: "GET", path: "/api/config/media-gen/templates" },
  list_media_voices: { method: "GET", path: "/api/config/media-gen/voices" },
  test_media_provider: { method: "POST", path: "/api/config/media-gen/test" },
  get_media_gen_overview: { method: "GET", path: "/api/config/media-gen/overview" },

  // -- Web search --
  get_web_search_config: { method: "GET", path: "/api/config/web-search" },
  save_web_search_config: { method: "PUT", path: "/api/config/web-search" },
  get_issue_reporting_config: { method: "GET", path: "/api/config/issue-reporting" },
  save_issue_reporting_config: { method: "PUT", path: "/api/config/issue-reporting" },
  save_issue_reporting_token: { method: "PUT", path: "/api/config/issue-reporting/token" },
  test_issue_reporting_connection: { method: "POST", path: "/api/config/issue-reporting/test" },

  // -- Web fetch --
  get_web_fetch_config: { method: "GET", path: "/api/config/web-fetch" },
  save_web_fetch_config: { method: "PUT", path: "/api/config/web-fetch" },

  // -- SSRF policy --
  get_ssrf_config: { method: "GET", path: "/api/config/ssrf" },
  save_ssrf_config: { method: "PUT", path: "/api/config/ssrf" },
  get_filesystem_config: { method: "GET", path: "/api/config/filesystem" },
  save_filesystem_config: { method: "PUT", path: "/api/config/filesystem" },
  patch_filesystem_config: { method: "PATCH", path: "/api/config/filesystem" },

  // -- SearXNG Docker --
  searxng_docker_status: { method: "GET", path: "/api/searxng/status" },
  searxng_docker_deploy: { method: "POST", path: "/api/searxng/deploy" },
  searxng_docker_start: { method: "POST", path: "/api/searxng/start" },
  searxng_docker_stop: { method: "POST", path: "/api/searxng/stop" },
  searxng_docker_remove: { method: "DELETE", path: "/api/searxng" },

  // -- Local LLM assistant --
  local_llm_detect_hardware: { method: "GET", path: "/api/local-llm/hardware" },
  local_llm_recommend_model: { method: "GET", path: "/api/local-llm/recommendation" },
  local_llm_detect_ollama: { method: "GET", path: "/api/local-llm/ollama-status" },
  local_llm_detect_ollama_version: { method: "GET", path: "/api/local-llm/ollama-version" },
  local_llm_known_backends: { method: "GET", path: "/api/local-llm/known-backends" },
  local_llm_chat_catalog: { method: "GET", path: "/api/local-llm/chat-catalog" },
  local_llm_start_ollama: { method: "POST", path: "/api/local-llm/start" },
  local_llm_list_models: { method: "GET", path: "/api/local-llm/models" },
  local_llm_search_library: { method: "GET", path: "/api/local-llm/library/search" },
  local_llm_get_library_model: { method: "POST", path: "/api/local-llm/library/model" },
  local_llm_preload_model: { method: "POST", path: "/api/local-llm/preload" },
  local_llm_stop_model: { method: "POST", path: "/api/local-llm/stop-model" },
  local_llm_delete_model: { method: "POST", path: "/api/local-llm/delete-model" },
  local_llm_add_provider_model: { method: "POST", path: "/api/local-llm/provider-model" },
  local_llm_set_default_model: { method: "POST", path: "/api/local-llm/default-model" },
  local_llm_add_embedding_config: { method: "POST", path: "/api/local-llm/embedding-config" },
  local_embedding_list_models: { method: "GET", path: "/api/local-embedding/models" },
  local_model_job_start_chat_model: { method: "POST", path: "/api/local-model-jobs/chat-model" },
  local_model_job_start_embedding: { method: "POST", path: "/api/local-model-jobs/embedding" },
  local_model_job_start_ollama_install: {
    method: "POST",
    path: "/api/local-model-jobs/ollama-install",
  },
  local_model_job_start_ollama_pull: { method: "POST", path: "/api/local-model-jobs/ollama-pull" },
  local_model_job_start_ollama_preload: {
    method: "POST",
    path: "/api/local-model-jobs/ollama-preload",
  },
  local_model_job_list: { method: "GET", path: "/api/local-model-jobs" },
  local_model_job_get: { method: "GET", path: "/api/local-model-jobs/{jobId}" },
  local_model_job_logs: { method: "GET", path: "/api/local-model-jobs/{jobId}/logs" },
  local_model_job_cancel: { method: "POST", path: "/api/local-model-jobs/{jobId}/cancel" },
  local_model_job_pause: { method: "POST", path: "/api/local-model-jobs/{jobId}/pause" },
  local_model_job_retry: { method: "POST", path: "/api/local-model-jobs/{jobId}/retry" },
  local_model_job_clear: { method: "DELETE", path: "/api/local-model-jobs/{jobId}" },
  local_model_alert_dismiss_temporary: {
    method: "POST",
    path: "/api/local-model/alert/dismiss-temporary",
  },
  local_model_alert_silence_session: {
    method: "POST",
    path: "/api/local-model/alert/silence-session",
  },
  get_local_llm_auto_maintenance_enabled: {
    method: "GET",
    path: "/api/local-model/auto-maintenance",
  },
  set_local_llm_auto_maintenance_enabled: {
    method: "PUT",
    path: "/api/local-model/auto-maintenance",
  },
  local_model_auto_maintenance_disable: {
    method: "POST",
    path: "/api/local-model/auto-maintenance/disable",
  },
  local_model_auto_maintenance_trigger: {
    method: "POST",
    path: "/api/local-model/auto-maintenance/trigger",
  },

  // -- STT (Speech-to-Text) --
  get_stt_providers: { method: "GET", path: "/api/stt/providers" },
  add_stt_provider: { method: "POST", path: "/api/stt/providers" },
  update_stt_provider: { method: "PUT", path: "/api/stt/providers/{providerId}" },
  delete_stt_provider: { method: "DELETE", path: "/api/stt/providers/{providerId}" },
  reorder_stt_providers: { method: "POST", path: "/api/stt/providers/reorder" },
  get_active_stt_model: { method: "GET", path: "/api/stt/active-model" },
  set_active_stt_model: { method: "PUT", path: "/api/stt/active-model" },
  clear_active_stt_model: { method: "DELETE", path: "/api/stt/active-model" },
  get_stt_fallback_models: { method: "GET", path: "/api/stt/fallback-models" },
  set_stt_fallback_models: { method: "PUT", path: "/api/stt/fallback-models" },
  get_im_fallback_stt_model: { method: "GET", path: "/api/stt/im-fallback-model" },
  set_im_fallback_stt_model: { method: "PUT", path: "/api/stt/im-fallback-model" },
  get_stt_default_options: { method: "GET", path: "/api/stt/default-options" },
  set_stt_default_options: { method: "PUT", path: "/api/stt/default-options" },
  list_known_local_stt_backends: { method: "GET", path: "/api/stt/local-backends" },
  probe_local_stt_backend: { method: "GET", path: "/api/stt/local-backends/{key}/probe" },
  upsert_known_local_stt_provider_cmd: {
    method: "POST",
    path: "/api/stt/local-backends/{backendKey}/upsert",
  },
  stt_transcribe_blob: { method: "POST", path: "/api/stt/transcribe" },
  stt_start_session: { method: "POST", path: "/api/stt/sessions" },
  stt_push_chunk: { method: "POST", path: "/api/stt/sessions/{sessionId}/chunk" },
  stt_finalize_session: { method: "POST", path: "/api/stt/sessions/{sessionId}/finalize" },
  stt_cancel_session: { method: "DELETE", path: "/api/stt/sessions/{sessionId}" },

  // -- Built-in user manual (Help Center) --
  get_manual_bundle: { method: "GET", path: "/api/manual/bundle" },
  search_manual: { method: "GET", path: "/api/manual/search" },

  // -- Skills --
  get_skills: { method: "GET", path: "/api/skills" },
  list_mentionable_skills: { method: "GET", path: "/api/skills/mentionable" },
  get_skill_detail: { method: "GET", path: "/api/skills/{name}" },
  toggle_skill: { method: "POST", path: "/api/skills/{name}/toggle" },
  get_extra_skills_dirs: { method: "GET", path: "/api/skills/extra-dirs" },
  add_extra_skills_dir: { method: "POST", path: "/api/skills/extra-dirs" },
  remove_extra_skills_dir: { method: "DELETE", path: "/api/skills/extra-dirs" },
  discover_preset_skill_sources: { method: "GET", path: "/api/skills/preset-sources" },
  get_skill_env: { method: "GET", path: "/api/skills/{name}/env" },
  set_skill_env_var: { method: "POST", path: "/api/skills/{skill}/env" },
  remove_skill_env_var: { method: "DELETE", path: "/api/skills/{skill}/env" },
  get_skills_env_status: { method: "GET", path: "/api/skills/env-status" },
  get_skills_status: { method: "GET", path: "/api/skills/status" },
  get_skill_env_check: { method: "GET", path: "/api/skills/env-check" },
  set_skill_env_check: { method: "PUT", path: "/api/skills/env-check" },
  install_skill_dependency: { method: "POST", path: "/api/skills/{skillName}/install" },
  list_draft_skills: { method: "GET", path: "/api/skills/drafts" },
  activate_draft_skill: { method: "POST", path: "/api/skills/{name}/activate" },
  discard_draft_skill: { method: "DELETE", path: "/api/skills/{name}/draft" },
  trigger_skill_review_now: { method: "POST", path: "/api/skills/review/run" },
  get_skills_auto_review_promotion: { method: "GET", path: "/api/skills/auto-review/promotion" },
  set_skills_auto_review_promotion: { method: "PUT", path: "/api/skills/auto-review/promotion" },
  get_skills_auto_review_enabled: { method: "GET", path: "/api/skills/auto-review/enabled" },
  set_skills_auto_review_enabled: { method: "PUT", path: "/api/skills/auto-review/enabled" },
  get_skills_auto_review_config: { method: "GET", path: "/api/skills/auto-review/config" },
  set_skills_auto_review_config: { method: "PATCH", path: "/api/skills/auto-review/config" },
  reset_skills_auto_review_config: { method: "POST", path: "/api/skills/auto-review/config/reset" },
  get_skills_auto_review_recent_rejects: {
    method: "GET",
    path: "/api/skills/auto-review/recent-rejects",
  },
  run_skills_curator_now: { method: "POST", path: "/api/skills/curator/run" },
  apply_skills_curator_merge: { method: "POST", path: "/api/skills/curator/apply" },
  dashboard_learning_overview: { method: "POST", path: "/api/dashboard/learning/overview" },
  dashboard_learning_timeline: { method: "POST", path: "/api/dashboard/learning/timeline" },
  dashboard_top_skills: { method: "POST", path: "/api/dashboard/learning/top-skills" },
  dashboard_recall_stats: { method: "POST", path: "/api/dashboard/learning/recall-stats" },
  dashboard_coding_improvement: {
    method: "POST",
    path: "/api/dashboard/learning/coding-improvement",
  },
  dashboard_plan_stats: { method: "POST", path: "/api/dashboard/plan-stats" },
  dashboard_local_model_usage: { method: "POST", path: "/api/dashboard/local-model-usage" },

  // -- Slash commands --
  list_slash_commands: { method: "GET", path: "/api/slash-commands" },
  execute_slash_command: { method: "POST", path: "/api/slash-commands/execute" },
  is_slash_command: { method: "POST", path: "/api/slash-commands/is-slash" },

  // -- Channels --
  channel_list_plugins: { method: "GET", path: "/api/channel/plugins" },
  channel_list_accounts: { method: "GET", path: "/api/channel/accounts" },
  channel_add_account: { method: "POST", path: "/api/channel/accounts" },
  channel_update_account: { method: "PUT", path: "/api/channel/accounts/{accountId}" },
  channel_remove_account: { method: "DELETE", path: "/api/channel/accounts/{accountId}" },
  channel_set_auto_transcribe_voice: {
    method: "PUT",
    path: "/api/channel/accounts/{accountId}/auto-transcribe",
  },
  channel_start_account: { method: "POST", path: "/api/channel/accounts/{accountId}/start" },
  channel_stop_account: { method: "POST", path: "/api/channel/accounts/{accountId}/stop" },
  channel_sync_commands: { method: "POST", path: "/api/channel/sync-commands" },
  channel_health: { method: "GET", path: "/api/channel/accounts/{accountId}/health" },
  channel_health_all: { method: "GET", path: "/api/channel/health" },
  channel_validate_credentials: { method: "POST", path: "/api/channel/validate" },
  channel_send_test_message: {
    method: "POST",
    path: "/api/channel/accounts/{accountId}/test-message",
  },
  channel_list_sessions: { method: "GET", path: "/api/channel/sessions" },
  channel_wechat_start_login: { method: "POST", path: "/api/channel/wechat/login/start" },
  channel_wechat_wait_login: { method: "POST", path: "/api/channel/wechat/login/wait" },
  channel_handover_session: { method: "POST", path: "/api/channel/handover" },

  // -- Subagent --
  list_subagent_runs: { method: "GET", path: "/api/subagent/runs" },
  get_subagent_run: { method: "GET", path: "/api/subagent/runs/{runId}" },
  get_subagent_runs_batch: { method: "POST", path: "/api/subagent/runs/batch" },
  kill_subagent: { method: "POST", path: "/api/subagent/runs/{runId}/kill" },

  // -- Team --
  list_teams: { method: "GET", path: "/api/teams" },
  create_team: { method: "POST", path: "/api/teams" },
  get_team: { method: "GET", path: "/api/teams/{teamId}" },
  get_team_members: { method: "GET", path: "/api/teams/{teamId}/members" },
  get_team_messages: { method: "GET", path: "/api/teams/{teamId}/messages" },
  get_team_messages_before: { method: "GET", path: "/api/teams/{teamId}/messages/before" },
  get_team_tasks: { method: "GET", path: "/api/teams/{teamId}/tasks" },
  send_user_team_message: { method: "POST", path: "/api/teams/{teamId}/messages" },
  pause_team: { method: "POST", path: "/api/teams/{teamId}/pause" },
  resume_team: { method: "POST", path: "/api/teams/{teamId}/resume" },
  dissolve_team: { method: "POST", path: "/api/teams/{teamId}/dissolve" },
  list_team_templates: { method: "GET", path: "/api/team-templates" },
  save_team_template: { method: "POST", path: "/api/team-templates" },
  delete_team_template: { method: "DELETE", path: "/api/team-templates/{templateId}" },

  // -- Weather --
  geocode_search: { method: "GET", path: "/api/weather/geocode" },
  preview_weather: { method: "POST", path: "/api/weather/preview" },
  detect_location: { method: "GET", path: "/api/weather/detect-location" },
  get_current_weather: { method: "GET", path: "/api/weather/current" },
  refresh_weather: { method: "POST", path: "/api/weather/refresh" },

  // -- URL preview --
  fetch_url_preview: { method: "POST", path: "/api/url-preview" },
  fetch_url_favicon: { method: "POST", path: "/api/url-preview/favicon" },
  fetch_url_previews: { method: "POST", path: "/api/url-preview/batch" },

  // -- Embedded browser --
  browser_get_status: { method: "GET", path: "/api/browser/status" },
  browser_extension_status: { method: "GET", path: "/api/browser/extension/status" },
  browser_install_native_host_manifest: {
    method: "POST",
    path: "/api/browser/extension/install-native-host",
  },
  browser_extension_stop_control: { method: "POST", path: "/api/browser/extension/stop-control" },
  browser_list_profiles: { method: "GET", path: "/api/browser/profiles" },
  browser_create_profile: { method: "POST", path: "/api/browser/profiles" },
  browser_delete_profile: { method: "DELETE", path: "/api/browser/profiles/{name}" },
  browser_launch: { method: "POST", path: "/api/browser/launch" },
  browser_connect: { method: "POST", path: "/api/browser/connect" },
  browser_disconnect: { method: "POST", path: "/api/browser/disconnect" },
  browser_capture_frame: { method: "POST", path: "/api/browser/capture-frame" },
  browser_panel_navigate: { method: "POST", path: "/api/browser/panel-navigate" },
  browser_spawn_user_chrome: { method: "POST", path: "/api/browser/spawn-user-chrome" },
  browser_doctor: { method: "GET", path: "/api/browser/doctor" },
  browser_get_config: { method: "GET", path: "/api/browser/config" },
  browser_set_config: { method: "POST", path: "/api/browser/config" },
  browser_install_chromium_runtime: {
    method: "POST",
    path: "/api/browser/install-chromium-runtime",
  },

  // -- Theme / Language / UI --
  get_theme: { method: "GET", path: "/api/config/theme" },
  set_theme: { method: "POST", path: "/api/config/theme" },
  get_enhanced_focus_indicators: {
    method: "GET",
    path: "/api/config/enhanced-focus-indicators",
  },
  set_enhanced_focus_indicators: {
    method: "POST",
    path: "/api/config/enhanced-focus-indicators",
  },
  set_window_theme: { method: "POST", path: "/api/config/window-theme" },
  get_language: { method: "GET", path: "/api/config/language" },
  set_language: { method: "POST", path: "/api/config/language" },
  get_ui_effects_enabled: { method: "GET", path: "/api/config/ui-effects" },
  set_ui_effects_enabled: { method: "POST", path: "/api/config/ui-effects" },
  get_prevent_sleep_enabled: { method: "GET", path: "/api/config/prevent-sleep" },
  set_prevent_sleep_enabled: { method: "POST", path: "/api/config/prevent-sleep" },
  get_sidebar_display_mode: { method: "GET", path: "/api/config/sidebar-display-mode" },
  set_sidebar_display_mode: { method: "POST", path: "/api/config/sidebar-display-mode" },
  get_tool_call_narration_enabled: { method: "GET", path: "/api/config/tool-call-narration" },
  set_tool_call_narration_enabled: { method: "POST", path: "/api/config/tool-call-narration" },
  get_autostart_enabled: { method: "GET", path: "/api/config/autostart" },
  set_autostart_enabled: { method: "POST", path: "/api/config/autostart" },

  // -- Tools --
  get_tool_timeout: { method: "GET", path: "/api/config/tool-timeout" },
  set_tool_timeout: { method: "POST", path: "/api/config/tool-timeout" },
  get_timeout_policy_config: { method: "GET", path: "/api/config/timeout-policy" },
  save_timeout_policy_config: { method: "PUT", path: "/api/config/timeout-policy" },
  get_approval_timeout: { method: "GET", path: "/api/config/approval-timeout" },
  set_approval_timeout: { method: "POST", path: "/api/config/approval-timeout" },
  get_approval_timeout_enabled: { method: "GET", path: "/api/config/approval-timeout-enabled" },
  set_approval_timeout_enabled: { method: "POST", path: "/api/config/approval-timeout-enabled" },
  get_approval_timeout_action: { method: "GET", path: "/api/config/approval-timeout-action" },
  set_approval_timeout_action: { method: "POST", path: "/api/config/approval-timeout-action" },
  get_unattended_approval_action: { method: "GET", path: "/api/config/unattended-approval-action" },
  set_unattended_approval_action: {
    method: "POST",
    path: "/api/config/unattended-approval-action",
  },

  // -- Permission system v2 --
  get_protected_paths: { method: "GET", path: "/api/permission/protected-paths" },
  set_protected_paths: { method: "POST", path: "/api/permission/protected-paths" },
  reset_protected_paths: { method: "POST", path: "/api/permission/protected-paths/reset" },
  get_dangerous_commands: { method: "GET", path: "/api/permission/dangerous-commands" },
  set_dangerous_commands: { method: "POST", path: "/api/permission/dangerous-commands" },
  reset_dangerous_commands: { method: "POST", path: "/api/permission/dangerous-commands/reset" },
  get_edit_commands: { method: "GET", path: "/api/permission/edit-commands" },
  set_edit_commands: { method: "POST", path: "/api/permission/edit-commands" },
  reset_edit_commands: { method: "POST", path: "/api/permission/edit-commands/reset" },
  get_smart_mode_config: { method: "GET", path: "/api/permission/smart" },
  set_smart_mode_config: { method: "POST", path: "/api/permission/smart" },
  get_global_yolo_status: { method: "GET", path: "/api/permission/global-yolo" },
  mac_control_status: { method: "GET", path: "/api/mac-control/status" },
  mac_control_permissions: { method: "GET", path: "/api/mac-control/permissions" },
  mac_control_snapshot: { method: "POST", path: "/api/mac-control/snapshot" },
  mac_control_elements: { method: "POST", path: "/api/mac-control/elements" },
  mac_control_capture_frame: { method: "POST", path: "/api/mac-control/capture-frame" },
  mac_control_preview_window: { method: "POST", path: "/api/mac-control/preview-window" },
  mac_control_list_displays: { method: "GET", path: "/api/mac-control/displays" },
  tool_recent_actions: { method: "GET", path: "/api/tool-actions" },
  get_tool_result_disk_threshold: { method: "GET", path: "/api/config/tool-result-threshold" },
  set_tool_result_disk_threshold: { method: "POST", path: "/api/config/tool-result-threshold" },
  get_tool_limits: { method: "GET", path: "/api/config/tool-limits" },
  set_tool_limits: { method: "POST", path: "/api/config/tool-limits" },

  // -- Crash / Recovery --
  get_crash_recovery_info: { method: "GET", path: "/api/crash/recovery-info" },
  get_config_health: { method: "GET", path: "/api/settings/config-health" },
  get_crash_history: { method: "GET", path: "/api/crash/history" },
  clear_crash_history: { method: "DELETE", path: "/api/crash/history" },
  list_backups_cmd: { method: "GET", path: "/api/crash/backups" },
  create_backup_cmd: { method: "POST", path: "/api/crash/backups" },
  restore_backup_cmd: { method: "POST", path: "/api/crash/backups/restore" },
  list_settings_backups_cmd: { method: "GET", path: "/api/settings/backups" },
  restore_settings_backup_cmd: { method: "POST", path: "/api/settings/backups/restore" },
  get_guardian_enabled: { method: "GET", path: "/api/crash/guardian" },
  set_guardian_enabled: { method: "PUT", path: "/api/crash/guardian" },
  request_app_restart: { method: "POST", path: "/api/system/restart" },

  // -- Developer (desktop-only, HTTP not implemented) --
  dev_clear_sessions: { method: "POST", path: "/api/dev/clear-sessions" },
  dev_clear_cron: { method: "POST", path: "/api/dev/clear-cron" },
  dev_clear_memory: { method: "POST", path: "/api/dev/clear-memory" },
  dev_reset_config: { method: "POST", path: "/api/dev/reset-config" },
  dev_clear_all: { method: "POST", path: "/api/dev/clear-all" },

  // -- ACP --
  acp_list_backends: { method: "GET", path: "/api/acp/backends" },
  acp_health_check: { method: "GET", path: "/api/acp/backends" },
  acp_refresh_backends: { method: "POST", path: "/api/acp/refresh" },
  acp_list_runs: { method: "GET", path: "/api/acp/runs" },
  acp_kill_run: { method: "POST", path: "/api/acp/runs/{runId}/kill" },
  acp_get_run_result: { method: "GET", path: "/api/acp/runs/{runId}/result" },
  acp_get_config: { method: "GET", path: "/api/acp/config" },
  acp_set_config: { method: "PUT", path: "/api/acp/config" },

  // -- Auth --
  start_codex_auth: { method: "POST", path: "/api/auth/codex/start" },
  finalize_codex_auth: { method: "POST", path: "/api/auth/codex/finalize" },
  get_codex_models: { method: "GET", path: "/api/auth/codex/models" },
  set_codex_model: { method: "POST", path: "/api/auth/codex/models" },

  // -- Desktop-only (no-op in web mode) --
  open_url: { method: "POST", path: "/api/desktop/open-url" },
  open_directory: { method: "POST", path: "/api/desktop/open-directory" },
  reveal_in_folder: { method: "POST", path: "/api/desktop/reveal-in-folder" },
  get_system_prompt: { method: "POST", path: "/api/system-prompt" },

  // -- First-run onboarding wizard --
  get_onboarding_state: { method: "GET", path: "/api/onboarding/state" },
  save_onboarding_draft: { method: "POST", path: "/api/onboarding/draft" },
  mark_onboarding_completed: { method: "POST", path: "/api/onboarding/complete" },
  mark_onboarding_skipped: { method: "POST", path: "/api/onboarding/skip" },
  reset_onboarding: { method: "POST", path: "/api/onboarding/reset" },
  apply_onboarding_language: { method: "POST", path: "/api/onboarding/language" },
  apply_onboarding_profile: { method: "POST", path: "/api/onboarding/profile" },
  apply_personality_preset_cmd: { method: "POST", path: "/api/onboarding/personality-preset" },
  apply_onboarding_safety: { method: "POST", path: "/api/onboarding/safety" },
  apply_onboarding_skills: { method: "POST", path: "/api/onboarding/skills" },
  apply_onboarding_server: { method: "POST", path: "/api/onboarding/server" },
  generate_api_key: { method: "POST", path: "/api/server/generate-api-key" },
  list_local_ips: { method: "GET", path: "/api/server/local-ips" },
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/**
 * Build the final URL by replacing `{param}` placeholders in the path
 * template with values from `args`, removing consumed keys.
 */
function buildUrl(
  baseUrl: string,
  def: EndpointDef,
  args: Record<string, unknown> | undefined,
): { url: string; remainingArgs: Record<string, unknown> } {
  const remaining = args ? { ...args } : {}
  let path = def.path

  const paramRegex = /\{(\w+)\}/g
  let match: RegExpExecArray | null
  while ((match = paramRegex.exec(def.path)) !== null) {
    const key = match[1]
    const value = remaining[key]
    if (value === undefined || value === null) {
      throw new Error(
        `Missing required path parameter "${key}" for endpoint ${def.method} ${def.path}`,
      )
    }
    path = path.replace(`{${key}}`, encodeURIComponent(String(value)))
    delete remaining[key]
  }

  return { url: `${baseUrl}${path}`, remainingArgs: remaining }
}

/**
 * Append remaining args as query string parameters for GET / DELETE requests.
 */
function appendQueryParams(url: string, params: Record<string, unknown>): string {
  const entries = Object.entries(params).filter(([, v]) => v !== undefined && v !== null)
  if (entries.length === 0) return url

  const qs = entries
    .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(queryParamValue(v))}`)
    .join("&")
  return url.includes("?") ? `${url}&${qs}` : `${url}?${qs}`
}

function queryParamValue(value: unknown): string {
  if (Array.isArray(value)) return value.map(String).join(",")
  if (typeof value === "object") return JSON.stringify(value)
  return String(value)
}

/**
 * Best-effort parse of an RFC 6266 / RFC 5987 `Content-Disposition` header.
 * Prefers `filename*=UTF-8''<percent-encoded>` (which the server emits for
 * non-ASCII titles) and falls back to the ASCII `filename="..."`.
 */
function parseDispositionFilename(disposition: string): string | null {
  if (!disposition) return null
  const star = disposition.match(/filename\*\s*=\s*([^;]+)/i)
  if (star) {
    const value = star[1].trim()
    const m = value.match(/^([^']*)'([^']*)'(.+)$/)
    if (m) {
      try {
        return decodeURIComponent(m[3])
      } catch {
        // fall through to ASCII fallback
      }
    }
  }
  const ascii = disposition.match(/filename\s*=\s*"([^"]+)"/i)
  if (ascii) return ascii[1]
  const bare = disposition.match(/filename\s*=\s*([^;]+)/i)
  if (bare) return bare[1].trim()
  return null
}

function normalizeCommandResponse(command: string, value: unknown): unknown {
  if (
    (command === "list_sessions_cmd" ||
      command === "list_archived_sessions_cmd" ||
      command === "list_project_sessions_cmd") &&
    value &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    "sessions" in value &&
    "total" in value
  ) {
    // HTTP returns `{ sessions, total }` (PaginatedSessions); the Tauri command
    // returns the `[sessions, total]` tuple. Normalize both to the tuple so the
    // frontend stays transport-agnostic.
    const paginated = value as { sessions: unknown; total: unknown }
    return [paginated.sessions, paginated.total]
  }
  if (command === "test_provider" || command === "test_model") {
    // HTTP parses the core JSON string before returning it; Tauri passes that
    // JSON string through. A non-JSON core error becomes a JSON string scalar
    // over HTTP, which must reject just like the Tauri command instead of being
    // interpreted as a successful plain-text result by parseTestResult().
    if (typeof value === "string") throw new Error(value)
    if (value && typeof value === "object" && !Array.isArray(value)) {
      return JSON.stringify(value)
    }
  }
  if (value && typeof value === "object" && !Array.isArray(value)) {
    const record = value as Record<string, unknown>
    switch (command) {
      case "get_plan_mode":
        return record.state
      case "get_plan_content":
      case "load_plan_version_content":
        return record.content
      case "get_agent_markdown":
      case "get_agent_memory_md":
      case "get_global_memory_md":
        // HTTP wraps the optional file contents as `{ content }`, while the
        // Tauri command returns `Option<String>` directly. Preserve `null` so
        // callers can distinguish a missing file from an intentionally empty one.
        return record.content ?? null
      case "get_agent_template":
      case "render_persona_to_soul_md":
      case "read_log_file_cmd":
        // HTTP wraps required text responses as `{ content }`; Tauri returns
        // the string directly.
        return record.content ?? ""
      case "get_system_prompt":
        return record.system_prompt ?? ""
      case "get_log_file_path_cmd":
        return record.path ?? ""
      case "export_logs_cmd":
        return record.data ?? ""
      case "install_skill_dependency":
        return record.output ?? ""
      case "channel_validate_credentials":
        return record.info ?? ""
      case "create_backup_cmd":
        return record.name ?? ""
      case "get_skill_env_check":
      case "get_skills_auto_review_enabled":
        return record.enabled ?? false
      case "get_skills_auto_review_promotion":
        return record.auto ?? false
      case "test_proxy":
        // The HTTP route reports probe failures in a 200 response, whereas the
        // Tauri command rejects. Keep callers' success/error branches aligned.
        if (record.success === false) {
          throw new Error(String(record.message ?? "Proxy test failed"))
        }
        return record.message ?? ""
      case "get_plan_file_path":
        return record.filePath
      case "get_plan_checkpoint":
        return record.checkpoint
      case "plan_rollback":
        return record.message
      case "searxng_docker_deploy":
        return record.url
      case "get_active_model":
        // axum 路由用 `Json(json!({"active_model": ...}))` 包了一层；Tauri 命令
        // 直接返回 `Option<ActiveModelRef>`，前端跨 transport 期望统一类型。
        return record.active_model ?? null
      case "get_global_temperature":
        return record.temperature ?? null
      case "get_global_reasoning_effort":
        return record.reasoningEffort ?? "medium"
      case "set_session_temperature":
        return record.temperature ?? null
      case "set_session_reasoning_effort":
        return record.reasoningEffort ?? "medium"
      case "pending_memory_approve_cmd":
        return record.memoryId
      case "pending_memory_reject_cmd":
        return undefined
      case "get_local_llm_auto_maintenance_enabled":
        // axum 路由返回 `{ enabled: bool }`；Tauri 命令直接返回 bool。
        return record.enabled ?? false
      case "try_restore_session":
        // HTTP returns `{ restored: bool }`; Tauri returns the boolean directly.
        return record.restored ?? false
      case "list_artifacts":
        return record.artifacts ?? []
      case "get_artifact":
      case "import_artifact":
      case "restore_artifact":
        return record.artifact
      case "list_artifact_versions":
        return record.versions ?? []
      case "verify_artifact":
        return record.verification
      case "review_artifact_export":
        return record.guard
    }
  }
  return value
}

function providerConfigFromArgs(
  args: Record<string, unknown> | undefined,
): Record<string, unknown> | null {
  const config = args?.config
  if (!config || typeof config !== "object" || Array.isArray(config)) return null
  return { ...(config as Record<string, unknown>) }
}

function normalizeHttpCommandArgs(
  command: string,
  args: Record<string, unknown> | undefined,
): Record<string, unknown> | undefined {
  if (command === "cron_update_job") {
    const job = args?.job
    if (job && typeof job === "object" && !Array.isArray(job)) {
      return { ...args, id: (job as Record<string, unknown>).id }
    }
  }
  if (command === "import_artifact") {
    const request = args?.request
    return request && typeof request === "object" && !Array.isArray(request)
      ? (request as Record<string, unknown>)
      : args
  }
  if (
    command === "add_provider" ||
    command === "test_provider" ||
    command === "discover_provider_models"
  ) {
    return providerConfigFromArgs(args) ?? args
  }
  if (command === "update_provider") {
    const config = providerConfigFromArgs(args)
    if (!config) return args
    return {
      ...config,
      providerId: args?.providerId ?? config.id,
    }
  }
  if (
    command === "mutate_session_git_index_cmd" ||
    command === "switch_session_git_branch_cmd" ||
    command === "create_session_git_branch_cmd" ||
    command === "commit_session_git_cmd" ||
    command === "push_session_git_cmd" ||
    command === "create_session_git_pr_cmd" ||
    command === "enable_session_git_pr_auto_merge_cmd" ||
    command === "handoff_session_git_cmd"
  ) {
    const input = args?.input
    if (input && typeof input === "object" && !Array.isArray(input)) {
      return { ...(input as Record<string, unknown>), sessionId: args?.sessionId }
    }
  }
  if (
    command === "set_session_memory_policy_cmd" &&
    args?.policy &&
    typeof args.policy === "object" &&
    !Array.isArray(args.policy)
  ) {
    return {
      sessionId: args.sessionId,
      ...(args.policy as Record<string, unknown>),
    }
  }
  return args
}

// ---------------------------------------------------------------------------
// WebSocket reconnection helper for the global events channel
// ---------------------------------------------------------------------------

interface EventSubscription {
  eventName: string
  handler: (payload: unknown) => void
}

/** A reachable remote server rejected the supplied Owner Token. */
export class RemoteAuthenticationError extends Error {
  readonly status: number

  constructor(status: number) {
    super(`Remote authentication failed (${status})`)
    this.name = "RemoteAuthenticationError"
    this.status = status
  }
}

type PreviewResourceGrant =
  | { kind: "canvas_project"; projectId: string }
  | { kind: "design_artifact"; projectId: string; artifactId: string }

interface CachedPreviewTicket {
  ticket: string
  expiresAt: number
}

// ---------------------------------------------------------------------------
// HttpTransport
// ---------------------------------------------------------------------------

class HttpTransportResponseError extends Error {
  readonly status: number
  readonly code?: string

  constructor(status: number, message: string, code?: string) {
    super(message)
    this.name = "HttpTransportResponseError"
    this.status = status
    this.code = code
  }
}

export class HttpTransport implements Transport {
  private readonly baseUrl: string
  private apiKey: string | null
  private resourceTicket: string | null = null
  private eventTicket: string | null = null
  private accessTicketExpiresAt = 0
  private credentialRevision = 0
  private accessTicketRequest: Promise<void> | null = null
  private accessTicketRefreshTimer: ReturnType<typeof setTimeout> | null = null
  private readonly previewTickets = new Map<string, CachedPreviewTicket>()
  private readonly previewTicketRequests = new Map<string, Promise<string | null>>()
  private readonly onAccessTicketRefresh?: () => void

  /** Persistent WebSocket for backend-pushed events. */
  private eventWs: WebSocket | null = null
  private eventWsConnecting = false
  private eventSubscriptions: EventSubscription[] = []

  /** Reconnection state. */
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null
  private reconnectAttempts = 0
  private readonly maxReconnectDelay = 30_000 // 30 s cap

  constructor(baseUrl: string, apiKey?: string | null, onAccessTicketRefresh?: () => void) {
    this.baseUrl = normalizeHttpBaseUrl(baseUrl)
    this.apiKey = apiKey ?? null
    this.onAccessTicketRefresh = onAccessTicketRefresh
  }

  /** Whether this client targets the same normalized HTTP origin/path. */
  matchesBaseUrl(candidate: string): boolean {
    return this.baseUrl === normalizeHttpBaseUrl(candidate)
  }

  /** Stable target used by the remote-service updater and its reconnect UI. */
  getBaseUrl(): string {
    return this.baseUrl
  }

  /**
   * Owner-plane request for the server process updater. This deliberately
   * accepts only the fixed app-update API family: callers cannot turn it into
   * an arbitrary authenticated fetch primitive.
   */
  async requestAppUpdate<T>(
    path: string,
    init: { method?: "GET" | "POST"; body?: unknown; signal?: AbortSignal } = {},
  ): Promise<T> {
    if (!/^\/api\/app-update(?:\/|$)/.test(path)) {
      throw new Error("Only /api/app-update requests are allowed")
    }
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) headers.Authorization = `Bearer ${auth.apiKey}`
    let body: string | undefined
    if (init.body !== undefined) {
      headers["Content-Type"] = "application/json"
      body = JSON.stringify(init.body)
    }
    const response = await fetch(`${this.baseUrl}${path}`, {
      method: init.method ?? "GET",
      headers,
      body,
      signal: init.signal,
      credentials: "same-origin",
      cache: "no-store",
    })
    if (!response.ok) {
      const detail = await response.text().catch(() => "")
      this.handleAuthFailure(response.status, auth.revision)
      throw new HttpTransportResponseError(
        response.status,
        `[HttpTransport] ${init.method ?? "GET"} ${path} returned ${response.status}: ${detail}`,
      )
    }
    return (await response.json()) as T
  }

  /** Public health probe used to verify the target version after restart. */
  async probeHealth(signal?: AbortSignal): Promise<{ status: string; version: string }> {
    const response = await fetch(`${this.baseUrl}/api/health`, {
      signal,
      credentials: "same-origin",
      cache: "no-store",
    })
    if (!response.ok) throw new Error(`Health probe failed (${response.status})`)
    return (await response.json()) as { status: string; version: string }
  }

  /** Update the API key at runtime. */
  setApiKey(key: string | null): void {
    this.credentialRevision += 1
    this.apiKey = key
    this.resourceTicket = null
    this.eventTicket = null
    this.accessTicketExpiresAt = 0
    this.previewTickets.clear()
    this.previewTicketRequests.clear()
    if (this.accessTicketRefreshTimer) {
      clearTimeout(this.accessTicketRefreshTimer)
      this.accessTicketRefreshTimer = null
    }
    // A request started with the previous credential may still finish, but
    // its revision check prevents it from publishing stale tickets. Clearing
    // this slot lets the new credential mint its own tickets immediately.
    this.accessTicketRequest = null
  }

  /** Stop timers/sockets and erase credentials when this singleton is replaced. */
  dispose(): void {
    this.eventSubscriptions = []
    this.teardownEventWs()
    this.setApiKey(null)
  }

  /**
   * Exchange the root Bearer credential for browser-usable, scoped transport
   * tickets before publishing a remote transport. This keeps the Owner Token
   * out of WebSocket URLs, iframe URLs, browser history, and access logs.
   */
  async initializeRemoteAccess(notifyAuthFailure = true): Promise<void> {
    if (!this.apiKey) return
    if (
      this.resourceTicket &&
      this.eventTicket &&
      this.accessTicketExpiresAt > Date.now() + 6 * 60_000
    ) {
      return
    }
    if (this.accessTicketRequest) return this.accessTicketRequest
    const revision = this.credentialRevision
    const request = this.refreshAccessTickets(revision, notifyAuthFailure)
    this.accessTicketRequest = request
    try {
      await request
    } finally {
      if (this.accessTicketRequest === request) this.accessTicketRequest = null
    }
  }

  /** Activate a newly saved/rotated token without invalidating this UI. */
  async activateOwnerToken(token: string): Promise<void> {
    this.setApiKey(token)
    const sameOrigin =
      typeof window !== "undefined" && new URL(this.baseUrl).origin === window.location.origin
    if (sameOrigin) {
      const response = await fetch(`${this.baseUrl}/api/auth/session`, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ token, remember: true }),
      })
      if (response.ok) {
        // Same-origin browsers can go back to the HttpOnly cookie immediately;
        // do not retain the root token in the transport object.
        this.setApiKey(null)
        return
      }
    }
    // Cross-origin/Tauri clients cannot rely on SameSite cookies. Retain the
    // explicit Bearer credential for Fetch and mint scoped browser tickets.
    await this.initializeRemoteAccess()
  }

  private async refreshAccessTickets(revision: number, notifyAuthFailure: boolean): Promise<void> {
    const apiKey = this.apiKey
    if (!apiKey) return
    const response = await fetch(`${this.baseUrl}/api/auth/transport-tickets`, {
      method: "POST",
      headers: { Authorization: `Bearer ${apiKey}` },
    })
    if (revision !== this.credentialRevision || this.apiKey !== apiKey) return
    if (!response.ok) {
      if (notifyAuthFailure) this.handleAuthFailure(response.status, revision)
      throw new RemoteAuthenticationError(response.status)
    }
    const payload = (await response.json()) as {
      authRequired: boolean
      resourceTicket: string | null
      eventTicket: string | null
      expiresInSecs: number | null
    }
    if (
      payload.authRequired &&
      (!payload.resourceTicket || !payload.eventTicket || !payload.expiresInSecs)
    ) {
      throw new Error("Remote server returned incomplete transport credentials")
    }
    if (revision !== this.credentialRevision || this.apiKey !== apiKey) return
    if (!payload.authRequired) {
      this.setApiKey(null)
      this.onAccessTicketRefresh?.()
      return
    }
    this.resourceTicket = payload.resourceTicket
    this.eventTicket = payload.eventTicket
    this.accessTicketExpiresAt = payload.expiresInSecs
      ? Date.now() + payload.expiresInSecs * 1000
      : 0
    this.scheduleAccessTicketRefresh()
    this.onAccessTicketRefresh?.()
  }

  private scheduleAccessTicketRefresh(): void {
    if (this.accessTicketRefreshTimer) clearTimeout(this.accessTicketRefreshTimer)
    this.accessTicketRefreshTimer = null
    if (!this.apiKey || !this.accessTicketExpiresAt) return
    const refreshIn = Math.max(60_000, this.accessTicketExpiresAt - Date.now() - 5 * 60_000)
    this.accessTicketRefreshTimer = setTimeout(() => {
      this.accessTicketRefreshTimer = null
      void this.initializeRemoteAccess().catch(() => {
        // Fetch calls keep using Bearer auth; a WebSocket reconnect will retry
        // ticket minting. Never downgrade to an uncredentialed resource URL.
        this.scheduleAccessTicketRetry()
      })
    }, refreshIn)
  }

  private scheduleAccessTicketRetry(): void {
    if (!this.apiKey || this.accessTicketRefreshTimer) return
    this.accessTicketRefreshTimer = setTimeout(() => {
      this.accessTicketRefreshTimer = null
      void this.initializeRemoteAccess().catch(() => this.scheduleAccessTicketRetry())
    }, 60_000)
  }

  private scopedResourceUrl(apiPath: string): string | null {
    if (!this.apiKey) return `${this.baseUrl}${apiPath}`
    if (!this.resourceTicket || this.accessTicketExpiresAt <= Date.now()) return null
    if (!apiPath.startsWith("/api/")) return null
    return `${this.baseUrl}/api/resource/${encodeURIComponent(this.resourceTicket)}${apiPath.slice(4)}`
  }

  private previewGrantKey(grant: PreviewResourceGrant): string {
    return JSON.stringify(grant)
  }

  private async previewResourceTicket(grant: PreviewResourceGrant): Promise<string | null> {
    const key = this.previewGrantKey(grant)
    const cached = this.previewTickets.get(key)
    // The global transport refresh emits a revision five minutes before its
    // own expiry. Refresh preview capabilities at that revision as well so an
    // already-open iframe never crosses a ticket-expiry gap.
    if (cached && cached.expiresAt > Date.now() + 6 * 60_000) return cached.ticket
    const pending = this.previewTicketRequests.get(key)
    if (pending) return pending

    const auth = this.authSnapshot()
    if (!auth.apiKey) return null
    const request = (async () => {
      const response = await fetch(`${this.baseUrl}/api/auth/preview-resource-ticket`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${auth.apiKey}`,
          "Content-Type": "application/json",
        },
        body: JSON.stringify(grant),
      })
      if (auth.revision !== this.credentialRevision || this.apiKey !== auth.apiKey) return null
      if (!response.ok) {
        this.handleAuthFailure(response.status, auth.revision)
        throw new RemoteAuthenticationError(response.status)
      }
      const payload = (await response.json()) as {
        authRequired: boolean
        ticket: string | null
        expiresInSecs: number | null
      }
      if (!payload.authRequired) {
        this.setApiKey(null)
        this.onAccessTicketRefresh?.()
        return null
      }
      if (!payload.ticket || !payload.expiresInSecs) {
        throw new Error("Remote server returned an incomplete preview capability")
      }
      if (auth.revision !== this.credentialRevision || this.apiKey !== auth.apiKey) return null
      this.previewTickets.set(key, {
        ticket: payload.ticket,
        expiresAt: Date.now() + payload.expiresInSecs * 1000,
      })
      return payload.ticket
    })()
    this.previewTicketRequests.set(key, request)
    try {
      return await request
    } finally {
      if (this.previewTicketRequests.get(key) === request) {
        this.previewTicketRequests.delete(key)
      }
    }
  }

  private async scopedPreviewResourceUrl(
    apiPath: string,
    grant: PreviewResourceGrant,
  ): Promise<string | null> {
    if (!this.apiKey) return `${this.baseUrl}${apiPath}`
    if (!apiPath.startsWith("/api/")) return null
    const ticket = await this.previewResourceTicket(grant)
    if (!ticket) return this.apiKey ? null : `${this.baseUrl}${apiPath}`
    return `${this.baseUrl}/api/resource/${encodeURIComponent(ticket)}${apiPath.slice(4)}`
  }

  private authSnapshot(): { apiKey: string | null; revision: number } {
    return { apiKey: this.apiKey, revision: this.credentialRevision }
  }

  /**
   * Centralized 401 handler. Every fetch site in this class funnels its
   * non-ok response status through here before throwing — without this
   * (e.g. the multipart upload / list-dir / export / search-files
   * paths), a token rejected mid-session would surface a generic error
   * but never re-trigger the AuthRequired dialog. Clears local state
   * and dispatches the event; the caller still throws so the UI's
   * own error path runs normally.
   */
  private handleAuthFailure(status: number, requestCredentialRevision: number): void {
    if (status !== 401 || requestCredentialRevision !== this.credentialRevision) return
    clearStoredApiKey()
    this.setApiKey(null)
    dispatchAuthRequired()
  }

  /** Browser WebSockets authenticate with the same-origin HttpOnly cookie. */
  private wsUrl(path: string): string {
    const wsBase = this.baseUrl.replace(/^http/, "ws")
    return `${wsBase}${path}`
  }

  // ----- prepareFileData -----

  prepareFileData(buffer: ArrayBuffer, mimeType: string): Blob {
    return new Blob([buffer], { type: mimeType })
  }

  async uploadFile(
    file: File,
    purpose: FileUploadPurpose,
    progress?: (receivedBytes: number, sizeBytes: number) => void,
    signal?: AbortSignal,
  ): Promise<FileUploadLease> {
    const requestJson = async <T>(
      path: string,
      init: RequestInit = {},
      ignoreUploadAbort = false,
    ): Promise<T> => {
      const auth = this.authSnapshot()
      const headers = new Headers(init.headers)
      if (auth.apiKey) headers.set("Authorization", `Bearer ${auth.apiKey}`)
      const response = await fetch(`${this.baseUrl}${path}`, {
        ...init,
        headers,
        signal: ignoreUploadAbort ? undefined : signal,
      })
      if (!response.ok) {
        const text = await response.text().catch(() => "")
        this.handleAuthFailure(response.status, auth.revision)
        throw new Error(
          `[HttpTransport] ${init.method ?? "GET"} ${path} returned ${response.status}: ${text}`,
        )
      }
      return (await response.json()) as T
    }
    return uploadFileInChunks(
      file,
      purpose,
      {
        start: (input) =>
          requestJson<FileUploadLease>("/api/file-uploads", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(input),
          }),
        status: (uploadId) =>
          requestJson<FileUploadLease>(`/api/file-uploads/${encodeURIComponent(uploadId)}`),
        chunk: (uploadId, offset, data) =>
          requestJson<FileUploadLease>(
            `/api/file-uploads/${encodeURIComponent(uploadId)}/chunk?offset=${offset}`,
            { method: "PUT", body: data },
          ),
        complete: (uploadId) =>
          requestJson<FileUploadLease>(
            `/api/file-uploads/${encodeURIComponent(uploadId)}/complete`,
            { method: "POST" },
          ),
        discard: async (uploadId) => {
          await requestJson(
            `/api/file-uploads/${encodeURIComponent(uploadId)}`,
            { method: "DELETE" },
            true,
          )
        },
      },
      progress,
      signal,
    )
  }

  async discardFileUpload(uploadId: string): Promise<void> {
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) headers.Authorization = `Bearer ${auth.apiKey}`
    const response = await fetch(
      `${this.baseUrl}/api/file-uploads/${encodeURIComponent(uploadId)}`,
      { method: "DELETE", headers },
    )
    if (!response.ok) {
      const text = await response.text().catch(() => "")
      this.handleAuthFailure(response.status, auth.revision)
      throw new Error(`[HttpTransport] DELETE file upload returned ${response.status}: ${text}`)
    }
  }

  async stageChatAttachment(file: File): Promise<AttachmentUploadLease> {
    const lease = await this.uploadFile(file, "chat_attachment")
    return {
      uploadId: lease.uploadId,
      name: lease.fileName,
      mimeType: lease.mimeType,
      sizeBytes: lease.sizeBytes,
    }
  }

  async discardChatAttachmentUpload(uploadId: string): Promise<void> {
    await this.discardFileUpload(uploadId)
  }

  // ----- call -----

  async call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
    // --- Special cases: binary uploads use multipart/form-data ---
    if (command === "save_attachment" && args) {
      const resp = await this.uploadMultipart<{ path: string }>("/api/chat/attachment", args)
      return resp.path as unknown as T
    }
    if (command === "upload_project_file_cmd" && args) {
      const projectId = args.projectId as string
      const rest = { ...args }
      delete rest.projectId
      return this.uploadMultipart<T>(`/api/projects/${encodeURIComponent(projectId)}/files`, rest)
    }
    // Avatar upload — mirrors the Tauri `save_avatar(imageData, fileName)`
    // contract but ships raw bytes over multipart instead of base64 JSON.
    // The server returns `{ path }`; unwrap to match Tauri's `-> String`.
    if (command === "save_avatar" && args) {
      const resp = await this.uploadMultipart<{ path: string }>("/api/avatars", args)
      return resp.path as unknown as T
    }

    const def = COMMAND_MAP[command]
    if (!def) {
      throw new Error(
        `[HttpTransport] No REST mapping for command "${command}". ` +
          "Add it to COMMAND_MAP in transport-http.ts.",
      )
    }

    const httpArgs = normalizeHttpCommandArgs(command, args)
    const { url: rawUrl, remainingArgs } = buildUrl(this.baseUrl, def, httpArgs)

    const isBodyMethod = def.method === "POST" || def.method === "PUT" || def.method === "PATCH"
    const url = isBodyMethod ? rawUrl : appendQueryParams(rawUrl, remainingArgs)

    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) {
      headers["Authorization"] = `Bearer ${auth.apiKey}`
    }
    let body: string | undefined

    if (isBodyMethod) {
      headers["Content-Type"] = "application/json"
      body = JSON.stringify(remainingArgs)
    }

    const response = await fetch(url, {
      method: def.method,
      headers,
      body,
    })

    if (!response.ok) {
      const text = await response.text().catch(() => "")
      let payload: { code?: unknown } | null = null
      try {
        payload = JSON.parse(text)
      } catch {
        // Non-JSON errors still use the original response text below.
      }
      const code = typeof payload?.code === "string" ? payload.code : undefined
      // Cron exposes a conflict as a result so its form can keep the draft.
      if (response.status === 409 && command === "cron_update_job" && code === "cron_revision_conflict") {
        return payload as T
      }
      this.handleAuthFailure(response.status, auth.revision)
      throw new HttpTransportResponseError(
        response.status,
        `[HttpTransport] ${def.method} ${url} returned ${response.status}: ${text}`,
        code,
      )
    }

    // Some endpoints return no body (204, or empty 200).
    const contentType = response.headers.get("content-type") ?? ""
    if (response.status === 204 || !contentType.includes("application/json")) {
      return undefined as unknown as T
    }

    return normalizeCommandResponse(command, await response.json()) as T
  }

  /**
   * Upload a file using multipart/form-data instead of JSON.
   * Avoids the ~4× blow-up of encoding raw bytes as a JSON number array.
   *
   * The `data` arg may be a `Blob` (zero-copy) or a legacy `number[]`.
   * All other args are sent as text form fields.
   */
  private async uploadMultipart<T>(path: string, args: Record<string, unknown>): Promise<T> {
    const url = `${this.baseUrl}${path}`
    const form = new FormData()

    const rawData = args.data
    const fileName = (args.fileName as string) ?? "attachment"
    const mimeType = (args.mimeType as string) ?? "application/octet-stream"

    let blob: Blob
    if (rawData instanceof Blob) {
      blob = rawData
    } else if (Array.isArray(rawData)) {
      // Legacy fallback: number[] → binary Blob
      blob = new Blob([new Uint8Array(rawData)], { type: mimeType })
    } else {
      throw new Error("[HttpTransport] multipart upload: data must be a Blob or number[]")
    }

    form.append("file", blob, fileName)
    // Forward remaining string args as text fields.
    for (const [k, v] of Object.entries(args)) {
      if (k === "data") continue
      if (v !== undefined && v !== null) form.append(k, String(v))
    }

    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) {
      headers["Authorization"] = `Bearer ${auth.apiKey}`
    }
    // Do NOT set Content-Type — browser sets multipart boundary automatically.

    const response = await fetch(url, { method: "POST", headers, body: form })

    if (!response.ok) {
      const text = await response.text().catch(() => "")
      this.handleAuthFailure(response.status, auth.revision)
      throw new Error(`[HttpTransport] POST ${url} returned ${response.status}: ${text}`)
    }

    return (await response.json()) as T
  }

  // ----- startChat -----

  async startChat(args: ChatStartArgs, onEvent: (event: string) => void): Promise<string> {
    const requestArgs: ChatStartArgs = {
      ...args,
      // The server persists the dispatch identity with the turn. If the ACK is
      // lost and the same POST is retried—even after restart—it returns the
      // original session/turn instead of persisting a duplicate user message.
      clientRequestId: args.clientRequestId ?? generateHttpChatRequestId(),
    }
    const resp = await this.call<{
      sessionId: string
      response: string
      turnId: string
      blockedReason?: string
      sessionDeleted?: boolean
      accepted?: boolean
      queuedRequestId?: string
    }>("chat", requestArgs)
    // `sessionDeleted` is set when a blocked first message on a design/knowledge
    // lazy-created session dropped that session before returning. Suppress the
    // synthesized `session_created` so the UI does not switch to a session id
    // that no longer exists (subsequent sends / history loads would fail).
    if (!requestArgs.sessionId && !resp.sessionDeleted) {
      onEvent(
        JSON.stringify({
          type: "session_created",
          session_id: resp.sessionId,
        }),
      )
    }
    // `blockedReason` is set when a `UserPromptSubmit` hook short-circuited
    // the turn before a stream started — i.e. there will be no
    // `stream_delta` / `stream_end` events to deliver the notice through.
    // Synthesize a text delta so the UI surfaces the block reason the same
    // way the desktop path does (`src-tauri/src/commands/chat.rs` emits an
    // identical `{type:"text"}` event on the on_event channel).
    if (resp.blockedReason) {
      onEvent(
        JSON.stringify({
          type: "text",
          text: resp.blockedReason,
        }),
      )
    }
    // `accepted=false` is omitted by the Rust serializer; the durable queue id
    // is the positive wire signal for this accepted-as-pending outcome.
    if (resp.queuedRequestId) {
      onEvent(
        JSON.stringify({
          type: "turn_queued",
          session_id: resp.sessionId,
          request_id: resp.queuedRequestId,
        }),
      )
    }
    if (!resp.accepted) return resp.response

    // The HTTP response is now only an ownership-transfer ACK. Synthesize the
    // exact turn identity because the EventBus start frame may have raced the
    // response, then wait client-side for the durable terminal state. Losing
    // this page or Promise no longer owns/cancels the server task.
    onEvent(
      JSON.stringify({
        type: "turn_started",
        session_id: resp.sessionId,
        turn_id: resp.turnId,
      }),
    )
    return this.waitForDetachedChatTurn(resp.sessionId, resp.turnId, resp.response)
  }

  private waitForDetachedChatTurn(
    sessionId: string,
    turnId: string,
    response: string,
  ): Promise<string> {
    type TurnState = {
      id: string
      status: ChatTurnStatus
      interruptReason?: ChatTurnInterruptReason | null
      streamId?: string | null
      error?: string | null
    }

    return new Promise<string>((resolve, reject) => {
      let settled = false
      let checking = false
      let unlistenEnd: () => void = () => undefined
      let unlistenResync: () => void = () => undefined
      let reconcileTimer: ReturnType<typeof setInterval> | null = null

      const cleanup = () => {
        unlistenEnd()
        unlistenResync()
        if (reconcileTimer) clearInterval(reconcileTimer)
      }
      const finish = (
        status: ChatTurnStatus,
        interruptReason?: ChatTurnInterruptReason | null,
        error?: string | null,
      ) => {
        if (settled || status === "running" || status === "cancelling") return
        settled = true
        cleanup()
        if (status === "completed" || interruptReason === "user_stop") {
          resolve(response)
          return
        }
        reject(new Error(error || `Chat turn ${turnId} ended with status ${status}`))
      }
      const reconcile = async () => {
        if (settled || checking) return
        checking = true
        try {
          const turn = await this.call<TurnState>("get_chat_turn", { turnId })
          if (turn.id === turnId && turn.status !== "running" && turn.status !== "cancelling") {
            // Re-emit a terminal event locally so every UI consumer—not only
            // this Promise—converges after an ACK/end race or WebSocket gap.
            this.dispatchEvent("chat:stream_end", {
              sessionId,
              turnId,
              streamId: turn.streamId ?? null,
              status: turn.status,
              interruptReason: turn.interruptReason ?? null,
              error: turn.error ?? null,
              persistenceStatus: "recovered",
            })
          }
        } catch (error) {
          if (error instanceof HttpTransportResponseError && error.status === 404) {
            settled = true
            cleanup()
            reject(new Error(`Chat turn ${turnId} no longer exists; its session may be deleted`))
            return
          }
          // A temporary HTTP/auth/server outage must not convert observation
          // loss into task cancellation. Reconnect events and the bounded poll
          // below retry until the durable turn reaches a terminal state.
        } finally {
          checking = false
        }
      }

      unlistenEnd = this.listen("chat:stream_end", (raw) => {
        const payload = raw as {
          sessionId?: string | null
          turnId?: string | null
          status?: ChatTurnStatus | null
          interruptReason?: ChatTurnInterruptReason | null
          error?: string | null
        } | null
        if (payload?.sessionId !== sessionId || payload.turnId !== turnId || !payload.status) return
        finish(payload.status, payload.interruptReason, payload.error)
      })
      unlistenResync = this.listen(TRANSPORT_EVENT_RESYNC_REQUIRED, () => {
        void reconcile()
      })
      reconcileTimer = setInterval(() => void reconcile(), 15_000)
      void reconcile()
    })
  }

  // ----- media -----

  private normalizedMediaUrl(item: MediaItem): URL | null {
    const url = item.url
    if (!url) return null
    if (url.startsWith("http://") || url.startsWith("https://") || url.startsWith("/")) {
      try {
        const resolved = new URL(url, this.baseUrl)
        // Scrub credentials from legacy same-origin attachment records before
        // they reach an <img>, <a>, browser history, or intermediary log.
        if (
          resolved.origin === new URL(this.baseUrl).origin &&
          resolved.pathname.startsWith("/api/")
        ) {
          resolved.searchParams.delete("token")
        }
        return resolved
      } catch {
        return null
      }
    }
    // Absolute filesystem path — not reachable from a browser.
    return null
  }

  resolveMediaUrl(item: MediaItem): string | null {
    const resolved = this.normalizedMediaUrl(item)
    if (!resolved) return null
    const protectedRemoteMedia =
      Boolean(this.apiKey) &&
      resolved.origin === new URL(this.baseUrl).origin &&
      resolved.pathname.startsWith("/api/")
    return protectedRemoteMedia ? null : resolved.toString()
  }

  async loadMediaUrl(item: MediaItem): Promise<{ url: string; release: () => void }> {
    const direct = this.resolveMediaUrl(item)
    if (direct) return { url: direct, release: () => undefined }

    const resolved = this.normalizedMediaUrl(item)
    if (!resolved) throw new Error("attachment is not reachable")
    const sameServerApi =
      resolved.origin === new URL(this.baseUrl).origin && resolved.pathname.startsWith("/api/")
    const auth = this.authSnapshot()
    if (!sameServerApi || !auth.apiKey) throw new Error("attachment is not reachable")

    const response = await fetch(resolved, {
      headers: { Authorization: `Bearer ${auth.apiKey}` },
    })
    if (!response.ok) {
      this.handleAuthFailure(response.status, auth.revision)
      throw new Error(`fetch attachment: ${response.status}`)
    }
    const objectUrl = URL.createObjectURL(await response.blob())
    return { url: objectUrl, release: () => URL.revokeObjectURL(objectUrl) }
  }

  async extractMediaDocument(
    item: MediaItem,
    opts?: { sessionId?: string | null },
  ): Promise<ExtractedContent> {
    const sessionId = opts?.sessionId?.trim()
    if (!sessionId) throw new Error("attachment extraction requires a session id")
    const url = this.normalizedMediaUrl(item)
    if (!url) throw new Error("attachment is not reachable")
    const match = url.pathname.match(/^\/api\/attachments\/([^/]+)\/([^/]+)$/)
    if (!match || decodeURIComponent(match[1]) !== sessionId) {
      throw new Error("attachment URL is outside the active session")
    }
    url.pathname = `${url.pathname}/extract`
    url.searchParams.delete("download")
    // Do not propagate legacy query-string credentials into a new request.
    url.searchParams.delete("token")
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) headers.Authorization = `Bearer ${auth.apiKey}`
    const response = await fetch(url, { headers })
    if (!response.ok) {
      const text = await response.text().catch(() => "")
      this.handleAuthFailure(response.status, auth.revision)
      throw new Error(`[HttpTransport] attachment extract returned ${response.status}: ${text}`)
    }
    return (await response.json()) as ExtractedContent
  }

  private addDownloadParam(href: string): string {
    if (!href.startsWith(`${this.baseUrl}/api/`)) return href
    const url = new URL(href)
    url.searchParams.set("download", "1")
    return url.toString()
  }

  private clickHref(href: string, filename?: string): void {
    const a = document.createElement("a")
    a.href = href
    if (filename) a.download = filename
    a.rel = "noopener"
    a.target = "_blank"
    document.body.appendChild(a)
    a.click()
    document.body.removeChild(a)
  }

  private clickBlob(blob: Blob, filename: string): void {
    const href = URL.createObjectURL(blob)
    this.clickHref(href, filename)
    window.setTimeout(() => URL.revokeObjectURL(href), 0)
  }

  async projectFsRawUrl(
    args: ProjectFsScope & { path: string; download?: boolean },
  ): Promise<string | null> {
    await this.initializeRemoteAccess()
    if (this.apiKey) {
      const response = await this.call<{ ticket: string; expiresInSecs: number }>(
        "project_fs_raw_ticket",
        { ...args },
      )
      return `${this.baseUrl}/api/resource/${encodeURIComponent(response.ticket)}/fs/raw`
    }
    const url = new URL(`${this.baseUrl}/api/fs/raw`)
    url.searchParams.set("scope", args.scope)
    url.searchParams.set("scopeId", args.scopeId)
    url.searchParams.set("path", args.path)
    if (args.download) url.searchParams.set("download", "1")
    return url.toString()
  }

  async previewReadText(
    path: string,
    opts?: { sessionId?: string | null },
  ): Promise<FileTextContent> {
    if (!opts?.sessionId) throw new Error("preview requires a session id in HTTP mode")
    return this.call<FileTextContent>("preview_read_text", {
      sessionId: opts.sessionId,
      path,
    })
  }

  async previewExtractDoc(
    path: string,
    opts?: { sessionId?: string | null },
  ): Promise<ExtractedContent> {
    if (!opts?.sessionId) throw new Error("preview requires a session id in HTTP mode")
    return this.call<ExtractedContent>("preview_extract", {
      sessionId: opts.sessionId,
      path,
    })
  }

  async previewRawUrl(
    path: string,
    opts?: { sessionId?: string | null },
    download?: boolean,
  ): Promise<string | null> {
    return this.sessionFileUrl(path, opts?.sessionId, download ?? false)
  }

  async loadSessionArtifacts(sessionId: string): Promise<SessionArtifacts> {
    return this.call<SessionArtifacts>("load_session_artifacts_cmd", { sessionId })
  }

  async loadSessionEnvironment(sessionId: string): Promise<WorkspaceEnvironmentSnapshot> {
    return this.call<WorkspaceEnvironmentSnapshot>("load_session_environment_cmd", { sessionId })
  }

  async loadSessionGitDiff(sessionId: string): Promise<FileChangesMetadata> {
    return this.call<FileChangesMetadata>("load_session_git_diff_cmd", { sessionId })
  }

  async projectFsUpload(
    args: ProjectFsScope & {
      dirPath: string
      data: Blob
      fileName: string
      mimeType?: string
      overwrite?: boolean
    },
  ): Promise<UploadResult> {
    const file =
      args.data instanceof File
        ? args.data
        : new File([args.data], args.fileName, {
            type: args.mimeType || args.data.type || "application/octet-stream",
          })
    const lease = await this.uploadFile(file, "workspace_upload")
    try {
      return await this.call<UploadResult>("project_fs_claim_upload", {
        scope: args.scope,
        scopeId: args.scopeId,
        dirPath: args.dirPath,
        uploadId: lease.uploadId,
        fileName: args.fileName,
        overwrite: args.overwrite ?? false,
      })
    } catch (error) {
      await this.discardFileUpload(lease.uploadId).catch(() => undefined)
      throw error
    }
  }

  private async sessionFileUrl(
    path: string,
    sessionId: string | null | undefined,
    forceDownload: boolean,
  ): Promise<string | null> {
    if (!sessionId) return null
    const directUrl = new URL(
      `${this.baseUrl}/api/sessions/${encodeURIComponent(sessionId)}/files/by-path`,
    )
    directUrl.searchParams.set("path", path)
    if (forceDownload) directUrl.searchParams.set("download", "1")
    const capability = await this.call<{
      authRequired: boolean
      ticket: string | null
      expiresInSecs: number | null
    }>("preview_raw_ticket", {
      sessionId,
      path,
      download: forceDownload,
    })
    if (!capability.authRequired) return directUrl.toString()
    if (!capability.ticket || !capability.expiresInSecs) {
      throw new Error("Remote server returned an incomplete file preview capability")
    }
    return `${this.baseUrl}/api/resource/${encodeURIComponent(capability.ticket)}/fs/raw`
  }

  resolveAssetUrl(path: string | null | undefined): string | null {
    if (!path) return null
    if (path.startsWith("data:") || path.startsWith("http://") || path.startsWith("https://")) {
      return path
    }
    // Recognize known asset categories by their parent-directory segment
    // in the stored absolute path. Each category needs a matching
    // server-side route. Anything unrecognized returns `null` so callers
    // fall back gracefully (emoji / default icon / broken state).
    const stamped = (path: string) => this.scopedResourceUrl(path)

    // Avatars: `~/.hope-agent/avatars/{file}` → `/api/avatars/{file}`
    const avatarMatch = path.match(/[\\/]avatars[\\/]([^\\/]+)$/)
    if (avatarMatch) {
      return stamped(`/api/avatars/${encodeURIComponent(avatarMatch[1])}`)
    }

    // Session attachments: `~/.hope-agent/attachments/{sessionId}/{file}` →
    // `/api/attachments/{sessionId}/{file}`. Used by image-tool preview
    // markers and by persisted tool attachments.
    const attachmentMatch = path.match(/[\\/]attachments[\\/]([^\\/]+)[\\/]([^\\/]+)$/)
    if (attachmentMatch) {
      return stamped(
        `/api/attachments/${encodeURIComponent(attachmentMatch[1])}/${encodeURIComponent(attachmentMatch[2])}`,
      )
    }

    // Retained knowledge source assets:
    // `~/.hope-agent/knowledge/{kbId}/sources/assets/{sourceId}/{original|thumbnail}.{ext}`
    const sourceAssetMatch = path.match(
      /[\\/]knowledge[\\/]([^\\/]+)[\\/]sources[\\/]assets[\\/]([^\\/]+)[\\/](original|thumbnail)\.[^\\/]+$/,
    )
    if (sourceAssetMatch) {
      return stamped(
        `/api/knowledge/${encodeURIComponent(sourceAssetMatch[1])}/sources/${encodeURIComponent(sourceAssetMatch[2])}/assets/${encodeURIComponent(sourceAssetMatch[3])}`,
      )
    }

    // Generated images: `~/.hope-agent/image_generate/{file}` → `/api/generated-images/{file}`
    // (Only the last path segment matters — historic `mediaUrls` may encode
    // different working-directory prefixes.)
    const imgMatch = path.match(/[\\/]image_generate[\\/]([^\\/]+)$/)
    if (imgMatch) {
      return stamped(`/api/generated-images/${encodeURIComponent(imgMatch[1])}`)
    }

    // Canvas projects: `~/.hope-agent/canvas/projects/{id}/{...rest}` →
    // `/api/canvas/projects/{id}/{...rest}`. Preserves sub-paths so the
    // iframe can load index.html plus its relative CSS / JS / images.
    const canvasMatch = path.match(/[\\/]canvas[\\/]projects[\\/]([^\\/]+)[\\/](.+)$/)
    if (canvasMatch) {
      const pid = encodeURIComponent(canvasMatch[1])
      const rest = canvasMatch[2]
        .split("/")
        .map((seg) => encodeURIComponent(seg))
        .join("/")
      // Executable previews must go through artifactPreviewUrl(), which mints
      // a capability bound to this project subtree. Never expose the reusable
      // static-asset ticket in a model-generated document URL.
      return this.apiKey ? null : `${this.baseUrl}/api/canvas/projects/${pid}/${rest}`
    }

    // Design artifacts:
    // `~/.hope-agent/design/projects/{pid}/artifacts/{aid}/{...rest}` →
    // `/api/design/projects/{pid}/artifacts/{aid}/{...rest}`. Preserves
    // sub-paths so the preview iframe loads index.html plus relative assets.
    const designMatch = path.match(
      /[\\/]design[\\/]projects[\\/]([^\\/]+)[\\/]artifacts[\\/]([^\\/]+)[\\/](.+)$/,
    )
    if (designMatch) {
      const pid = encodeURIComponent(designMatch[1])
      const aid = encodeURIComponent(designMatch[2])
      const rest = designMatch[3]
        .split("/")
        .map((seg) => encodeURIComponent(seg))
        .join("/")
      return this.apiKey
        ? null
        : `${this.baseUrl}/api/design/projects/${pid}/artifacts/${aid}/${rest}`
    }

    return null
  }

  async loadPetAsset(assetId: string, builtinSrc: string): Promise<PetAssetLease> {
    if (assetId === "builtin/hope-default") {
      return { src: builtinSrc, revoke: () => undefined }
    }
    const url = new URL(`${this.baseUrl}/api/pets/sprite`)
    url.searchParams.set("assetId", assetId)
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) headers.Authorization = `Bearer ${auth.apiKey}`
    const response = await fetch(url, { headers })
    if (!response.ok) {
      this.handleAuthFailure(response.status, auth.revision)
      throw new Error(`Failed to load pet asset (${response.status})`)
    }
    const blobUrl = URL.createObjectURL(await response.blob())
    return { src: blobUrl, revoke: () => URL.revokeObjectURL(blobUrl) }
  }

  async openMedia(item: MediaItem): Promise<void> {
    const lease = await this.loadMediaUrl(item)
    // Transient anchor click so the browser honors the server's
    // Content-Disposition (inline preview vs download prompt).
    this.clickHref(lease.url)
    setTimeout(lease.release, 60_000)
  }

  async downloadMedia(item: MediaItem): Promise<void> {
    const direct = this.resolveMediaUrl(item)
    if (direct) {
      this.clickHref(this.addDownloadParam(direct), item.name || undefined)
      return
    }
    const lease = await this.loadMediaUrl(item)
    this.clickHref(lease.url, item.name || undefined)
    setTimeout(lease.release, 60_000)
  }

  async openFilePath(path: string, opts?: { sessionId?: string | null }): Promise<void> {
    const href = await this.sessionFileUrl(path, opts?.sessionId, false)
    if (!href) return
    this.clickHref(href)
  }

  async downloadFilePath(
    path: string,
    opts?: { sessionId?: string | null; filename?: string },
  ): Promise<void> {
    const href = await this.sessionFileUrl(path, opts?.sessionId, true)
    if (!href) return
    this.clickHref(href, opts?.filename)
  }

  // eslint-disable-next-line @typescript-eslint/no-unused-vars
  async revealMedia(_item: MediaItem): Promise<void> {
    // No-op in HTTP mode — there's no OS file manager on the client side.
  }

  supportsLocalFileOps(): boolean {
    return false
  }

  async saveFileAs(blob: Blob, filename: string): Promise<SaveResult> {
    // Prefer the File System Access API (Chromium + secure context) so the user
    // can pick a directory + filename. Falls back to a plain browser download on
    // Firefox/Safari or plain-http, where the API is unavailable.
    // NOTE: deliberately client-side only — a remote client must NEVER write to
    // the server's disk (that would be a remote-write / exfil surface).
    const picker = (
      window as unknown as {
        showSaveFilePicker?: (opts: { suggestedName?: string }) => Promise<{
          createWritable: () => Promise<{
            write: (data: Blob) => Promise<void>
            close: () => Promise<void>
          }>
        }>
      }
    ).showSaveFilePicker
    if (typeof picker === "function" && window.isSecureContext) {
      try {
        const handle = await picker({ suggestedName: filename })
        const writable = await handle.createWritable()
        await writable.write(blob)
        await writable.close()
        return { status: "saved", path: null }
      } catch (e) {
        // AbortError = the user dismissed the picker → treat as cancel, don't
        // silently dump a download they didn't ask for.
        if (e instanceof DOMException && e.name === "AbortError") {
          return { status: "canceled" }
        }
        // Any other failure (NotAllowedError, etc.) → fall through to download.
      }
    }
    downloadBlob(blob, filename)
    return { status: "downloaded" }
  }

  // eslint-disable-next-line @typescript-eslint/no-unused-vars
  async revealFile(_path: string): Promise<void> {
    // No-op in HTTP mode — a sandboxed web client cannot reveal a local file.
  }

  fileRuntime(): FileRuntime {
    return { workspaceHost: "remote", openMode: "browser", canReveal: false }
  }

  async getWorkspaceAccess(scope: ProjectFsScope): Promise<WorkspaceAccess> {
    return this.call<WorkspaceAccess>("project_fs_capabilities", {
      scope: scope.scope,
      scopeId: scope.scopeId,
    })
  }

  async openWorkspaceFile(args: WorkspaceFileArgs): Promise<void> {
    const href = await this.projectFsRawUrl({ ...args, download: false })
    if (href) this.clickHref(href)
  }

  async downloadWorkspaceFile(args: WorkspaceFileArgs): Promise<void> {
    const href = await this.projectFsRawUrl({ ...args, download: true })
    if (href) this.clickHref(href, args.name)
  }

  // eslint-disable-next-line @typescript-eslint/no-unused-vars
  async revealWorkspaceFile(_args: WorkspaceFileArgs): Promise<void> {
    // A web/remote desktop client cannot reveal a directory on the server host.
  }

  async pickLocalImage(): Promise<PickedImage | null> {
    return new Promise<PickedImage | null>((resolve) => {
      const input = document.createElement("input")
      input.type = "file"
      input.accept = "image/*"
      input.style.position = "fixed"
      input.style.left = "-9999px"
      input.style.top = "-9999px"
      input.style.opacity = "0"
      input.style.pointerEvents = "none"

      // Modern browsers fire `cancel` when the picker is dismissed without
      // a selection. Older Safari/Firefox don't, so we also piggy-back on
      // the next `focus` event after `click` — any frame in which `files`
      // hasn't populated is treated as a cancel.
      let settled = false
      const settle = (value: PickedImage | null) => {
        if (settled) return
        settled = true
        cleanup()
        resolve(value)
      }
      const cleanup = () => {
        input.removeEventListener("change", onChange)
        input.removeEventListener("cancel", onCancel)
        window.removeEventListener("focus", onFocus)
        if (input.parentNode) input.parentNode.removeChild(input)
      }

      const onChange = () => {
        const file = input.files?.[0] ?? null
        if (!file) {
          settle(null)
          return
        }
        const url = URL.createObjectURL(file)
        settle({
          src: url,
          file,
          revoke: () => URL.revokeObjectURL(url),
        })
      }
      const onCancel = () => settle(null)
      const onFocus = () => {
        // Give the browser a tick to populate `input.files`. If nothing
        // came in, treat it as cancel.
        setTimeout(() => {
          if (!settled && !input.files?.length) settle(null)
        }, 300)
      }

      input.addEventListener("change", onChange)
      input.addEventListener("cancel", onCancel)
      window.addEventListener("focus", onFocus, { once: true })

      document.body.appendChild(input)
      input.click()
    })
  }

  async pickLocalDirectory(): Promise<string | null> {
    // In HTTP mode the browser has no access to the server's filesystem —
    // the directory picker is a React modal that calls listServerDirectory.
    // WorkingDirectoryButton branches on isTauriMode() before calling here.
    throw new Error(
      "pickLocalDirectory is not available in HTTP mode; render ServerDirectoryBrowser instead",
    )
  }

  async listServerDirectory(path?: string, directoriesOnly?: boolean): Promise<DirListing> {
    const url = new URL(`${this.baseUrl}/api/filesystem/list-dir`)
    if (path) url.searchParams.set("path", path)
    if (directoriesOnly) url.searchParams.set("directoriesOnly", "true")
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) headers["Authorization"] = `Bearer ${auth.apiKey}`
    const res = await fetch(url.toString(), { method: "GET", headers })
    if (!res.ok) {
      const text = await res.text().catch(() => "")
      this.handleAuthFailure(res.status, auth.revision)
      let message = text || `list-dir failed: ${res.status}`
      try {
        const parsed = JSON.parse(text) as { error?: string }
        if (parsed?.error) message = parsed.error
      } catch {
        /* text was not JSON */
      }
      throw new Error(message)
    }
    // Response already has camelCase keys and matches `DirListing` exactly;
    // assert the shape and return without a per-entry remap.
    return (await res.json()) as DirListing
  }

  async createDirectory(path: string): Promise<DirListing> {
    const auth = this.authSnapshot()
    const headers: Record<string, string> = { "Content-Type": "application/json" }
    if (auth.apiKey) headers["Authorization"] = `Bearer ${auth.apiKey}`
    const res = await fetch(`${this.baseUrl}/api/filesystem/create-dir`, {
      method: "POST",
      headers,
      body: JSON.stringify({ path }),
    })
    if (!res.ok) {
      const text = await res.text().catch(() => "")
      this.handleAuthFailure(res.status, auth.revision)
      let message = text || `create-dir failed: ${res.status}`
      try {
        const parsed = JSON.parse(text) as { error?: string }
        if (parsed?.error) message = parsed.error
      } catch {
        /* text was not JSON */
      }
      throw new Error(message)
    }
    return (await res.json()) as DirListing
  }

  async exportSession(args: ExportSessionArgs): Promise<ExportSessionResult | null> {
    const url = new URL(`${this.baseUrl}/api/sessions/${encodeURIComponent(args.sessionId)}/export`)
    url.searchParams.set("format", args.format)
    url.searchParams.set("includeThinking", String(args.includeThinking))
    url.searchParams.set("includeTools", String(args.includeTools))
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) headers["Authorization"] = `Bearer ${auth.apiKey}`
    const res = await fetch(url.toString(), { method: "GET", headers })
    if (!res.ok) {
      const text = await res.text().catch(() => "")
      this.handleAuthFailure(res.status, auth.revision)
      throw new Error(text || `export failed: ${res.status}`)
    }
    const disposition = res.headers.get("content-disposition") ?? ""
    const filename =
      parseDispositionFilename(disposition) ?? args.defaultFilename ?? `session.${args.format}`
    const blob = await res.blob()
    return { filename, blob }
  }

  async listArtifacts(options: ArtifactListOptions = {}): Promise<ArtifactRecord[]> {
    return this.call<ArtifactRecord[]>("list_artifacts", {
      limit: options.limit,
      offset: options.offset,
      kind: options.kind,
      lifecycleState: options.lifecycleState,
    })
  }

  async getArtifact(id: string): Promise<ArtifactRecord> {
    return this.call<ArtifactRecord>("get_artifact", { id })
  }

  async listArtifactVersions(id: string): Promise<ArtifactVersionSummary[]> {
    return this.call<ArtifactVersionSummary[]>("list_artifact_versions", { id })
  }

  async importArtifact(request: ArtifactImportRequest): Promise<ArtifactRecord> {
    return this.call<ArtifactRecord>("import_artifact", { request })
  }

  async artifactPreviewUrl(id: string, projectPath?: string | null): Promise<string | null> {
    if (!id) return null
    const designMatch = projectPath?.match(
      /[\\/]design[\\/]projects[\\/]([^\\/]+)[\\/]artifacts[\\/]([^\\/]+)(?:[\\/]|$)/,
    )
    if (designMatch) {
      const projectId = designMatch[1]
      const artifactId = designMatch[2]
      return this.scopedPreviewResourceUrl(
        `/api/design/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactId)}/index.html`,
        { kind: "design_artifact", projectId, artifactId },
      )
    }
    return this.scopedPreviewResourceUrl(
      `/api/canvas/projects/${encodeURIComponent(id)}/index.html`,
      { kind: "canvas_project", projectId: id },
    )
  }

  async openArtifact(id: string): Promise<void> {
    const href = await this.artifactPreviewUrl(id)
    if (href) this.clickHref(href)
  }

  async revealArtifact(id: string, projectPath?: string | null): Promise<void> {
    void id
    void projectPath
    // Browser/remote runtimes never expose the Server's file manager.
  }

  async restoreArtifact(id: string, version: number): Promise<ArtifactRecord> {
    return this.call<ArtifactRecord>("restore_artifact", { id, version })
  }

  async verifyArtifact(id: string): Promise<ArtifactVerification> {
    return this.call<ArtifactVerification>("verify_artifact", { id })
  }

  async reviewArtifactExport(
    id: string,
    audience: string,
  ): Promise<DomainArtifactExportGuardReport> {
    return this.call<DomainArtifactExportGuardReport>("review_artifact_export", {
      id,
      audience,
      redactionChecked: true,
    })
  }

  async exportArtifact(
    id: string,
    format: ArtifactExportFormat,
    expectedVersion: number,
  ): Promise<ArtifactExportResult | null> {
    const createAuth = this.authSnapshot()
    const headers: Record<string, string> = { "Content-Type": "application/json" }
    if (createAuth.apiKey) headers.Authorization = `Bearer ${createAuth.apiKey}`
    const create = await fetch(`${this.baseUrl}/api/artifacts/${encodeURIComponent(id)}/exports`, {
      method: "POST",
      headers,
      body: JSON.stringify({ format, expectedVersion }),
    })
    if (!create.ok) {
      const text = await create.text().catch(() => "")
      this.handleAuthFailure(create.status, createAuth.revision)
      throw new Error(text || `artifact export failed: ${create.status}`)
    }
    const payload = (await create.json()) as { receipt: ArtifactExportReceipt }
    const receipt = payload.receipt
    if (receipt.status !== "ready") {
      return { filename: receipt.filename, receipt }
    }
    const downloadAuth = this.authSnapshot()
    const downloadHeaders: Record<string, string> = {}
    if (downloadAuth.apiKey) downloadHeaders.Authorization = `Bearer ${downloadAuth.apiKey}`
    const response = await fetch(
      `${this.baseUrl}/api/artifact-exports/${encodeURIComponent(receipt.id)}/download`,
      { headers: downloadHeaders },
    )
    if (!response.ok) {
      const text = await response.text().catch(() => "")
      this.handleAuthFailure(response.status, downloadAuth.revision)
      throw new Error(text || `artifact download failed: ${response.status}`)
    }
    const disposition = response.headers.get("content-disposition") ?? ""
    const filename = parseDispositionFilename(disposition) ?? receipt.filename
    return { filename, blob: await response.blob(), receipt }
  }

  async downloadArtifact(
    id: string,
    format: ArtifactExportFormat,
  ): Promise<ArtifactExportResult | null> {
    const artifact = await this.getArtifact(id)
    const result = await this.exportArtifact(id, format, artifact.currentVersion)
    if (!result) return null
    if (result.receipt.status !== "ready") {
      throw new Error(result.receipt.error ?? "Artifact export is not ready")
    }
    if (result.blob) this.clickBlob(result.blob, result.filename)
    return result
  }

  async archiveArtifact(id: string): Promise<void> {
    await this.call("archive_artifact", { id })
  }

  async deleteArtifact(id: string): Promise<void> {
    await this.call("delete_artifact", { id })
  }

  async exportMemoryBackupArchive(
    defaultFilename = "hope-agent-memory-backup.zip",
  ): Promise<ExportSessionResult | null> {
    const url = `${this.baseUrl}/api/memory/backup/export-archive`
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) headers["Authorization"] = `Bearer ${auth.apiKey}`
    const res = await fetch(url, { method: "POST", headers })
    if (!res.ok) {
      const text = await res.text().catch(() => "")
      this.handleAuthFailure(res.status, auth.revision)
      throw new Error(text || `memory backup archive export failed: ${res.status}`)
    }
    const disposition = res.headers.get("content-disposition") ?? ""
    const filename = parseDispositionFilename(disposition) ?? defaultFilename
    const blob = await res.blob()
    return { filename, blob }
  }

  async previewMemoryBackupArchive(file: File): Promise<unknown> {
    return this.postMemoryBackupArchive("/api/memory/backup/preview-archive", file)
  }

  async restoreMemoryBackupLegacyArchive(
    file: File,
    options?: { dedup?: boolean },
  ): Promise<unknown> {
    const url = new URL(`${this.baseUrl}/api/memory/backup/restore-legacy-archive`)
    if (options?.dedup !== undefined) {
      url.searchParams.set("dedup", String(options.dedup))
    }
    return this.postMemoryBackupArchive(url, file)
  }

  async restoreMemoryBackupStructuredArchive(
    file: File,
    options?: {
      restoreClaims?: boolean
      restoreProfileSnapshots?: boolean
      restoreEpisodes?: boolean
      restoreProcedures?: boolean
      restoreExperienceHistory?: boolean
      allowProfileScopeConflicts?: boolean
    },
  ): Promise<unknown> {
    const url = new URL(`${this.baseUrl}/api/memory/backup/restore-structured-archive`)
    if (options?.restoreClaims !== undefined) {
      url.searchParams.set("restoreClaims", String(options.restoreClaims))
    }
    if (options?.restoreProfileSnapshots !== undefined) {
      url.searchParams.set("restoreProfileSnapshots", String(options.restoreProfileSnapshots))
    }
    if (options?.restoreEpisodes !== undefined) {
      url.searchParams.set("restoreEpisodes", String(options.restoreEpisodes))
    }
    if (options?.restoreProcedures !== undefined) {
      url.searchParams.set("restoreProcedures", String(options.restoreProcedures))
    }
    if (options?.restoreExperienceHistory !== undefined) {
      url.searchParams.set("restoreExperienceHistory", String(options.restoreExperienceHistory))
    }
    if (options?.allowProfileScopeConflicts !== undefined) {
      url.searchParams.set("allowProfileScopeConflicts", String(options.allowProfileScopeConflicts))
    }
    return this.postMemoryBackupArchive(url, file)
  }

  private async postMemoryBackupArchive(pathOrUrl: string | URL, file: File): Promise<unknown> {
    const url = typeof pathOrUrl === "string" ? new URL(pathOrUrl, this.baseUrl) : pathOrUrl
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {
      "Content-Type": "application/zip",
    }
    if (auth.apiKey) headers["Authorization"] = `Bearer ${auth.apiKey}`
    const res = await fetch(url.toString(), {
      method: "POST",
      headers,
      body: file,
    })
    if (!res.ok) {
      const text = await res.text().catch(() => "")
      this.handleAuthFailure(res.status, auth.revision)
      throw new Error(text || `memory backup archive request failed: ${res.status}`)
    }
    return res.json()
  }

  async searchFiles(root: string, q: string, limit?: number): Promise<FileSearchResponse> {
    const url = new URL(`${this.baseUrl}/api/filesystem/search-files`)
    url.searchParams.set("root", root)
    url.searchParams.set("q", q)
    if (limit !== undefined) url.searchParams.set("limit", String(limit))
    const auth = this.authSnapshot()
    const headers: Record<string, string> = {}
    if (auth.apiKey) headers["Authorization"] = `Bearer ${auth.apiKey}`
    const res = await fetch(url.toString(), { method: "GET", headers })
    if (!res.ok) {
      const text = await res.text().catch(() => "")
      this.handleAuthFailure(res.status, auth.revision)
      let message = text || `search-files failed: ${res.status}`
      try {
        const parsed = JSON.parse(text) as { error?: string }
        if (parsed?.error) message = parsed.error
      } catch {
        /* text was not JSON */
      }
      throw new Error(message)
    }
    return (await res.json()) as FileSearchResponse
  }

  // ----- listen -----

  listen(eventName: string, handler: (payload: unknown) => void): () => void {
    const sub: EventSubscription = { eventName, handler }
    this.eventSubscriptions.push(sub)
    this.ensureEventWs()

    // A subscriber added after the socket opened still needs one durable-state
    // reconciliation; otherwise it can miss events from before it subscribed.
    if (eventName === TRANSPORT_EVENT_RESYNC_REQUIRED && this.eventWs?.readyState === 1) {
      queueMicrotask(() => {
        if (this.eventSubscriptions.includes(sub)) {
          handler({ reason: "already_connected" })
        }
      })
    }

    return () => {
      const idx = this.eventSubscriptions.indexOf(sub)
      if (idx !== -1) this.eventSubscriptions.splice(idx, 1)

      // Disconnect the events WebSocket when nobody is listening.
      if (this.eventSubscriptions.length === 0) {
        this.teardownEventWs()
      }
    }
  }

  // ----- Events WebSocket internals -----

  private ensureEventWs(): void {
    if (this.eventWs || this.eventWsConnecting) return
    this.eventWsConnecting = true

    void this.openEventWs()
  }

  private async openEventWs(): Promise<void> {
    try {
      await this.initializeRemoteAccess()
    } catch {
      this.eventWsConnecting = false
      if (this.eventSubscriptions.length > 0) this.scheduleReconnect()
      return
    }
    if (this.eventSubscriptions.length === 0) {
      this.eventWsConnecting = false
      return
    }
    const ticketUsed = this.eventTicket
    const protocol = ticketUsed ? [`ha-events.${ticketUsed}`] : undefined
    const ws = protocol
      ? new WebSocket(this.wsUrl("/ws/events"), protocol)
      : new WebSocket(this.wsUrl("/ws/events"))
    // Track the socket during the handshake as well, so switching transports
    // or removing the final listener can cancel an in-flight connection.
    this.eventWs = ws
    let opened = false

    ws.onopen = () => {
      if (this.eventWs !== ws || this.eventSubscriptions.length === 0) {
        ws.close()
        return
      }
      opened = true
      this.eventWsConnecting = false
      this.reconnectAttempts = 0
      this.dispatchEvent(TRANSPORT_EVENT_RESYNC_REQUIRED, { reason: "connected" })
    }

    ws.onmessage = (ev) => {
      if (typeof ev.data !== "string") return
      try {
        const envelope = JSON.parse(ev.data) as {
          name: string
          payload: unknown
        }
        this.dispatchEvent(envelope.name, envelope.payload)
        if (envelope.name === "_lagged") {
          this.dispatchEvent(TRANSPORT_EVENT_RESYNC_REQUIRED, {
            reason: "lagged",
            ...(envelope.payload && typeof envelope.payload === "object"
              ? (envelope.payload as Record<string, unknown>)
              : {}),
          })
        }
      } catch {
        // Ignore malformed messages.
      }
    }

    ws.onerror = () => {
      // onclose will handle reconnection.
    }

    ws.onclose = () => {
      if (this.eventWs === ws) this.eventWs = null
      this.eventWsConnecting = false
      if (!opened && ticketUsed && this.eventTicket === ticketUsed) {
        // The server may have restarted (ephemeral signing key) or rotated its
        // Owner Token. Force the next reconnect to exchange the still-current
        // Bearer credential instead of retrying a locally unexpired ticket.
        this.resourceTicket = null
        this.eventTicket = null
        this.accessTicketExpiresAt = 0
        if (this.accessTicketRefreshTimer) {
          clearTimeout(this.accessTicketRefreshTimer)
          this.accessTicketRefreshTimer = null
        }
      }

      // Reconnect only if there are active subscribers.
      if (this.eventSubscriptions.length > 0) {
        this.scheduleReconnect()
      }
    }
  }

  private scheduleReconnect(): void {
    if (this.reconnectTimer) return

    // Exponential back-off: 1s, 2s, 4s, 8s, ... capped at maxReconnectDelay.
    const delay = Math.min(1000 * Math.pow(2, this.reconnectAttempts), this.maxReconnectDelay)
    this.reconnectAttempts++

    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null
      this.ensureEventWs()
    }, delay)
  }

  private dispatchEvent(eventName: string, payload: unknown): void {
    for (const sub of [...this.eventSubscriptions]) {
      if (sub.eventName === eventName) {
        sub.handler(payload)
      }
    }
  }

  private teardownEventWs(): void {
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer)
      this.reconnectTimer = null
    }
    this.reconnectAttempts = 0

    if (this.eventWs) {
      this.eventWs.close()
      this.eventWs = null
    }
    this.eventWsConnecting = false
  }
}
