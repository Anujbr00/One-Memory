#!/usr/bin/env python3
"""Report the *structure* of your agents' session stores, to write adapters from.

A name from your machine is printed only if it is on an allowlist below: field
names, a few enum values, built-in tool names, standard file names and known
agent folders. Any other name shows as a placeholder such as <field3>, and keys
that are data (MCP servers, file maps, ids) show as <key>. Message text, tool
input and file contents are never printed, only session files and their known
companions are opened, and those are only read.

    python3 scripts/probe.py > probe.txt          # Python 3.11+, stdlib only

To see what the placeholders stand for, add `--legend probe-private.txt`. That
file holds names from your machine: read it, don't share it.

Read probe.txt before you share it anyway.
"""

import argparse
import glob
import json
import os
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import time
import tomllib
import warnings
from collections import Counter
from pathlib import Path
from urllib.parse import quote

HOME = os.path.expanduser("~")
REGISTRY = Path(__file__).resolve().parent.parent / "config" / "registry.toml"
MAX_BYTES = 20_000_000


def words(text):
    return frozenset(text.split())


# ---- Allowlists: the only names from your machine that are ever printed. ----
# Keep them generic. Nothing here may be a company, person, project, server,
# provider or model.

# Objects under these keys are keyed by the user's own names.
DATA_CONTAINERS = words("""
    agentContext agentTemplates byModel changes customToolDefinitions
    dependencies env environment fileTokenScores fileTree files headers
    knowledgeFiles mcp mcpServers mcp_servers modelUsage permissions projects
    request_token_usage responseHeaders shellConfigFiles tool_results
    toolDefinitions toolOutputs toolStats tools trackedFileBackups
    userKnowledgeFiles variables
""")

# Gemini CLI: packages/core/src/services/chatRecordingTypes.ts
GEMINI_FIELDS = words("""
    $patch $rewindTo $set allow_multiple cached case_sensitive
    codeExecutionResult diffStat dir_path directories displayContent
    exclude_pattern executableCode fileData fileDiff fileName fileUri
    functionCall functionResponse include_pattern inlineData is_background
    isSubagentProgress language lastUpdated memoryScratchpad mimeType newContent
    orderIds originalContent parentCallId projectHash recentActivity removeIds
    renderOutputAsMarkdown response resultDisplay sessionId startTime
    subagentMetadata subject terminateReason thoughtSignature thoughts
    toolSequence touchedPaths turnCount updates validationStatus workflowSummary
""")

# Google Antigravity transcripts, as third-party readers describe them.
ANTIGRAVITY_FIELDS = words("""
    AbsolutePath Arguments CommandLine Cwd DirectoryPath EndLine Instruction Path
    Query SearchPath ServerName StartLine TargetFile ToolName Url
    WaitMsBeforeAsync cache_read_tokens media step_index thinking toolAction
    toolSummary tool_calls truncated_fields
""")

# Hermes: JSON stored in state.db columns.
HERMES_FIELDS = words("""
    chat_id chat_id_alt chat_name chat_topic chat_type function guild_id index
    is_bot parent_chat_id platform profile response_item_id scope_id user_id
    user_id_alt user_name
""")

# Zed: crates/agent/src, including its Rust enum variants.
ZED_FIELDS = words("""
    Agent Compaction Diagnostics Directory Fetch File GitDiff Image Mention
    MergeConflict PastedImage ProviderNative RedactedThinking Resume Rule
    Selection Skill Summary Symbol TerminalSelection Text Thinking Thread ToolUse
    User abs_path allow_fs_write_all base_ref cd creases cumulative_token_usage
    current_branch depth detailed_summary detailed_summary_state
    display_description draft_prompt edits end_line entry_count git_state
    head_sha include_errors include_warnings initial_project_snapshot is_error
    is_hidden is_input_complete item_ix line_count line_range network_any_host
    network_hosts new_text offset_in_item old_text outcomes parent_thread_id
    profile_downgraded_for_restricted_workspace raw_input reasoning_details regex
    remote_url sandbox_fallback sandbox_grants sandboxed_terminal_temp_dir
    segments slash_command_output_sections start_line subagent_context
    thinking_effort thinking_enabled thought_process_output_sections
    thought_signature thread_only timeout_ms tool_use_id tool_use_limit_reached
    tool_uses ui_scroll_position unsandboxed unsaved_buffer_paths uri
    worktree_path worktree_snapshots write_paths zed
""")

FIELDS = DATA_CONTAINERS | GEMINI_FIELDS | ANTIGRAVITY_FIELDS | HERMES_FIELDS | ZED_FIELDS | words("""
    action active activeForm agent agentContext agentId agentName agentTemplates
    agentType agent_id agent_nickname agent_path agent_role ancestorRunIds answers
    approval_policy approvals_reviewer args arguments ask at attachments attempt
    author auto backupFileName backupTime base_instructions before after blocks
    body branch bytes cache cache_creation cache_creation_input_tokens
    cache_read_input_tokens cached_input_tokens cachedInputTokens call_id callID
    caller category changes charCount checkpoint childRunIds cli_version code
    codeText color command commands commit_hash compactMetadata compacted
    compactionSummary completed completed_at completionTime condense_context
    contextCondense contextTokenCount contextTokens contextTruncation content
    content_items conversationHistoryIndex cost count createdAt created
    creditsUsed credits current_values cwd data delivery description
    destination details diagnostics diff diffs directory displayName duration
    durationMs duration_ms edit_mode effort encrypted_content end end_byte_offset
    end_ordinal_exclusive entrypoint environment ephemeral_1h_input_tokens
    ephemeral_5m_input_tokens epoch epoch_start error errors execution exit
    exit_code exists feedback file filePath file_path fileAttachments fileContext
    fileTokenScores fileTree filename filenames files files_in_context finish
    forked_from_id forked_from_ordinal_exclusive format formatted_output gitBranch
    git gitChanges glob hash hasOutput head_limit header headers history_base
    history_mode hookCount hookErrors hookEvent hookInfos hookName icon id ignored
    image image_url images include includeToolCall inference_geo info input
    input_tokens inputId instructions interrupted isAnswered isApiErrorMessage
    isCollapsed isCompactSummary isCompletion isComplete isDirectory isImage
    isMeta isProtected isRetryable isSidechain isSnapshotUpdate
    isVisibleInTranscriptOnly is_error item iterations key kind kiloCode
    knowledgeFiles label lastActivityAt lastPrompt last_agent_message
    last_token_usage leafUuid level limit lines loaded location logicalParentUuid
    logs mainAgentState matches maxThinkingTokens max_tokens mcpServers mcp_servers
    mediaType media_type memory_mode message messageHistory messageId messageID
    message_id messages metadata mime mode model modelID modelId model_context_window
    model_provider model_usage modified multiSelect multiple name namespace network
    newLines newStart newString newTodos new_source new_string newContextTokens
    noOutputExpected note notebook_path num_turns numFiles numLines offset ok
    oldLines oldStart oldString oldTodos old_string operation options ordinal
    originalFile originator output output_mode output_tokens outputRaw overflow
    params parentId parentID parentToolUseID parentUuid parent_id
    parent_thread_id parsed_cmd partial path paths pattern payload permission
    permissionMode permission_profile phase plan plan_type position preTokens
    prevContextTokens preview previous primary priority progressStatus projectID
    projectRoot project_id projects prompt promptId promptIndex provider
    providerID provider_data providerExecuted query question questionIndex
    questions rate_limits raw read reason reasoning reasoning_content
    reasoning_effort reasoning_output_tokens record_source record_state
    removed replaceAll replace_all replacement_history repository_url requestId
    responseBody responseCount responseHeaders result results retry revision role
    root runId run_in_background runState sandbox_policy secondary seq service_tier
    server server_name server_tool_use session_id sessionId sessionID sessionState
    shellConfigFiles shellID signature size skill skills skipped slug snapshot
    source sourceToolAssistantUUID sourceToolUseID speed start startLine
    started_at startedAt stats status statusCode stdout stderr stop_reason
    stopReason stop_sequence store structuredPatch subagent_type subagents
    subpath subtype success summary summaryId system systemInfo systemPrompt
    tail_start_id target text text_elements textAttachments textType thinking
    thinkingId thinkingMetadata thought thread_id thread_name thread_source
    through_seq time time_archived time_compacting time_created time_updated
    timeout timestamp title todos tokens tokensBefore tokens_cache_read
    tokens_cache_write tokens_input tokens_output tokens_reasoning tool toolCallId
    toolDefinitions toolName toolOutputs toolStats toolUseID toolUseResult
    tool_name tool_use_id total totalCacheReads totalCacheWrites totalCost
    totalDurationMs totalFiles totalLines totalTokens totalTokensIn
    totalTokensOut totalToolUseCount total_token_usage total_tokens
    trackedFileBackups trigger truncated truncationPolicy truncation_policy ts
    turn_id turnId type updated updatedAt url usage userModified userOpened
    userType user_instructions uuid value variant version web_fetch_requests
    web_search_requests width height workdir workspaceId writable_roots
    cache_read cache_write reasoning_tokens providerMetadata modelName
    requestCount toolCalls toolCallCount stepsRemaining directCreditsUsed
    sessionData projectPath firstPrompt messageCount messagesSize messagesMtimeMs
    customTitle aiTitle prNumber prUrl prRepository worktreeSession
    interrupted returnCodeInterpretation backgroundTaskId activePermissionProfile
    active_permission_profile collaboration_mode developer_instructions
    final_output_json_schema personality realtime_active network_access
    exclude_tmpdir_env_var exclude_slash_tmp context_window dynamic_tools
    session_meta account_scoped creator_user_id creator_account_id attached_thread
    runtime_workspace_roots selected_capability_roots multi_agent_version
    subagent_history_start_ordinal root_turn_id comp_hash
    direct_only_tool_namespaces disabled_plugin_ids
    agents agentsDir allowInlineAds anchor answered apiProtocol bashCwd block
    busy cache_write_input_tokens codex_rollout_budget_units condenseId
    contextTokenBaseline countryBlockReason countryCode coveredMessages create
    cyber_access_program dockReleased encrypted_function_args estimatedTokens
    executed firstToken fromEvent identifier initialPrompt
    internal_chat_message_metadata_passthrough ipPrivacySignals
    last_usage_includes_reasoning marginBottom marginTop maxLength menuOpen
    messagesRemoved minLength native objective otherText outcome patternError
    pendingCompactionTelemetry proposal ran rawFinish recipient
    refreshUnavailable render revised_prompt runStarted say scale selectedOption
    selectedOptions spawnIndex spawnToolCallId state streamed subAgentCount
    thinkingCollapseState thinkingOpen tools truncationId userError validation
    validationErrors whyOpen additions deletions
    contextLength isBuiltIn isFork parentLastUuid parentSessionId
    requestNonInteractive requestShape spawnDepth toolUseId
""")

VALUES = words("""
    user assistant system tool developer ai agent error
    text thinking redacted_thinking tool_use tool_result tool-call tool_call
    image document message base64 reasoning file files snapshot patch step-start
    step-finish retry compaction subtask synthetic shell skill html plan ask-user
    agent-list mode-divider tool-input sponsored-proposal agent-switched
    model-switched location-switched
    summary attachment progress queue-operation file-history-snapshot custom-title
    ai-title last-prompt agent-name agent-color agent-setting mode permission-mode
    pr-link worktree-state header meta compact_boundary microcompact_boundary
    fork-context-ref
    init api_error stop_hook_summary turn_duration informational local_command
    away_summary server_tool_use web_search_tool_result web_fetch_tool_result
    tool_reference success error_max_turns error_during_execution
    end_turn max_tokens stop_sequence pause_turn refusal stop tool-calls
    model_context_window_exceeded length content-filter other unknown
    info warning suggestion debug
    session_meta response_item event_msg turn_context compacted world_state
    function_call function_call_output custom_tool_call custom_tool_call_output
    local_shell_call web_search_call image_generation_call tool_search_call
    tool_search_output additional_tools agent_message input_text output_text
    summary_text reasoning_text input_image
    task_started task_complete turn_started turn_complete user_message
    agent_reasoning token_count turn_aborted context_compacted thread_rolled_back
    exec_command_begin exec_command_end patch_apply_begin patch_apply_end
    mcp_tool_call_begin mcp_tool_call_end web_search_begin web_search_end
    view_image_tool_call plan_update item_started item_completed
    thread_settings_applied entered_review_mode exited_review_mode
    collab_agent_spawn_end sub_agent_activity image_generation_end
    legacy paginated completed incomplete in_progress pending running streaming
    failed cancelled complete active stale paused auto manual default acceptEdits
    bypassPermissions external cli sdk-cli vscode exec main root git git_worktree
    say ask followup command command_output completion_result api_req_started
    api_req_finished api_req_retried api_req_failed user_feedback
    user_feedback_diff checkpoint_saved condense_context resume_task
    resume_completed_task mistake_limit_reached use_mcp_server browser_action
    browser_action_result mcp_server_request_started mcp_server_response
    subtask_result shell_integration_warning diff_error codebase_search_result
    user_edit_todos sliding_window_truncation
    read_tool user_edited roo_edited cline_edited kilo_edited file_mentioned
    object array string number boolean null true false
    insert update delete add remove create rename move read write edit
    gemini subagent validating scheduled executing awaiting_approval thought
    passed ERROR TIMEOUT GOAL MAX_TURNS ABORTED ERROR_NO_COMPLETE_TASK_CALL
    USER_INPUT PLANNER_RESPONSE GENERIC CHECKPOINT ERROR_MESSAGE SYSTEM_MESSAGE
    EPHEMERAL_MESSAGE KNOWLEDGE_ARTIFACTS RUN_COMMAND CODE_ACTION VIEW_FILE
    GREP_SEARCH LIST_DIRECTORY MCP_TOOL INVOKE_SUBAGENT USER_EXPLICIT MODEL
    SYSTEM DONE RUNNING function reasoning.text reasoning.summary
    reasoning.encrypted json Done Pending Canceled image_url
""")

TOOLS = words("""
    Agent AskUserQuestion Bash BashOutput CronCreate CronDelete CronList Edit
    EnterPlanMode EnterWorktree ExitPlanMode ExitWorktree Glob Grep KillBash
    KillShell LS LSP ListMcpResourcesTool Monitor MultiEdit NotebookEdit
    NotebookRead PowerShell Read ReadMcpResourceTool SendMessage SendUserFile
    Skill SlashCommand Task TaskCreate TaskGet TaskList TaskOutput TaskStop
    TaskUpdate TeamCreate TeamDelete TodoRead TodoWrite ToolSearch WebFetch
    WebSearch Workflow Write
    apply_patch close_agent container.exec exec exec_command
    list_mcp_resource_templates list_mcp_resources local_shell read_mcp_resource
    request_user_input resume_agent send_input shell shell_command spawn_agent
    unified_exec update_plan view_image wait web_search write_stdin
    bash codesearch edit glob grep invalid list lsp multiedit patch plan_enter
    plan_exit question read skill task todoread todowrite webfetch websearch write
    access_mcp_resource apply_diff ask_followup_question attempt_completion
    browser_action codebase_search condense delete_file edit_file execute_command
    fast_edit_file fetch_instructions generate_image insert_content
    list_code_definition_names list_files new_rule new_task read_file report_bug
    run_slash_command search_and_replace search_files search_replace switch_mode
    update_todo_list use_mcp_tool write_to_file
    add_message add_subgoal ask_user browser_logs code_search create_plan end_turn
    find_files list_directory lookup_agent_info read_docs read_files read_subtree
    run_file_change_hooks run_terminal_command set_messages set_output
    spawn_agent_inline spawn_agents str_replace suggest_followups task_completed
    think_deeply update_subgoal write_file write_todos
    activate_skill cli_help codebase_investigator complete_task enter_plan_mode
    exit_plan_mode get_internal_docs google_web_search grep_search invoke_agent
    read_many_files replace run_shell_command tracker_add_dependency
    tracker_create_task tracker_get_task tracker_list_tasks tracker_update_task
    tracker_visualize update_topic web_fetch
    ask_permission ask_question browser_subagent call_mcp_tool command_status
    define_subagent find_by_name invoke_subagent list_dir list_permissions
    manage_task multi_replace_file_content read_browser_page read_url_content
    replace_file_content run_command schedule search_web send_command_input
    view_content_chunk view_file
    annotate_preview browser_cdp browser_dialog browser_exec browser_vault
    clarify close_terminal computer_use cronjob_manage delegate_task
    execute_code image_generate kanban_attach kanban_attach_url
    kanban_attachments kanban_block kanban_comment kanban_complete kanban_create
    kanban_heartbeat kanban_link kanban_list kanban_request_changes
    kanban_request_review kanban_show kanban_unblock manage_connections memory
    process_manage session_search skill_manage skill_view skills_list terminal
    text_to_speech todo_list vision_analyze web_extract
    apply_code_action copy_path create_directory create_thread delete_path
    diagnostics fetch find_path find_references get_code_actions
    go_to_definition list_agents_and_models move_path rename_symbol
    sandboxed_terminal
""")

# Tables whose rows are sampled for the shape of their JSON, per format. Other
# tables show only their columns and row count, so credential stores are never
# read.
OPENCODE_TABLES = words("""
    event message part project session session_entry session_inbox session_input
    session_message session_part session_v2 todo
""")
SESSION_TABLES = {
    "opencode-sqlite": OPENCODE_TABLES,
    "kilo-sqlite": OPENCODE_TABLES,
    "hermes-sqlite": words("sessions messages"),
    "zed-sqlite": words("threads"),
}

TABLES = OPENCODE_TABLES | words("""
    sessions messages threads
    async_delegations compression_locks conversation_generations
    gateway_heartbeats gateway_hygiene_state gateway_routing messages_fts
    messages_fts_trigram resumable_subagents runtime_epoch schema_version
    session_admissions session_model_usage session_turn_leases
    sessions_change_journal state_meta system_prompts tool_attempts
    worker_executions worker_receipts
    battle_mode_infos conversation_summaries executor_metadata gen_metadata
    parent_references steps trajectory_meta trajectory_metadata_blob
    __drizzle_migrations account account_state artifact automation blob blob_ref
    blob_ref_v2 blob_v2 codemode_repl_blob codemode_repl_blob_ref
    codemode_repl_session control_account credential data_migration env_secret
    event_sequence instruction_blob instruction_entry instruction_state job kv
    machine migration migration_v1_api_message permission project_directory
    schedule session_asset session_context_epoch session_pending session_share
    space workspace worktree
""")

COLUMNS = FIELDS | words("""
    access_token account_id active_account_id active_org_id admitted_seq
    aggregate_id allowance baseline baseline_seq binding binding_names blob_id
    check checks child_session_id config connector_id created_at deletions
    directory doorbell email ends_at enqueued_seq entry environment_id
    event_position expires_at extra failures fork_boundary fork_session_id
    icon_color icon_url icon_url_override idle_outcome initial_values
    integration_id last_fired_at last_message_id last_outcome last_output
    last_run_at last_used_at manifest method_id mode_key name_key next_due_at
    notification_id owner_id promoted_seq receipt recovery refresh_token
    remaining_runs replacement_seq resource resume_attempts retry_at revert
    root_blob run_count sandboxes scope scope_key secret selected_org_id
    share_url space state strategy summary_additions summary_deletions
    summary_diffs summary_files time_active time_busy time_completed time_idle
    time_initialized time_suspended time_used time_viewed token_expiry tz vcs
    visibility visible_seq wake_on_restart when workspace_id worktree
    session_id updated_at
    data_type folder_paths folder_paths_order
    cascade_id conversation_id error_details has_subtrajectory idx
    last_modified_time nesting_depth parent_conversation_id permissions
    render_info size step_format step_payload step_type task_details
    trajectory_id trajectory_type workspace_uris
    _compressed_summary absorbed_message_uids acquired_at active actual_cost_usd
    admission_id adoption_digest api_call_count api_content archived attempt_uid
    auto_archived backend_id billing_base_url billing_mode billing_provider
    cache_read_tokens cache_write_tokens call_uid chat_id chat_type
    codex_message_items codex_reasoning_items compacted
    compression_failure_cooldown_until compression_failure_error
    compression_fallback_streak compression_ineffective_count
    compression_overload_streak compression_recovery_deadline cost_source
    cost_status created_source delegation_id delivered_at delivery_attempts
    delivery_claim delivery_claimed_at delivery_state dispatched_at
    display_identity display_kind display_metadata display_name display_order
    effect_disposition end_reason ended_at entry_json estimated_cost_usd
    event_json execution_id expiry_finalized failure_streak finish_reason
    first_seen generation git_branch git_metadata_generation git_repo_root
    handoff_error handoff_platform handoff_state hash hidden holder host
    input_tokens instance_id intent last_activity_at last_activity_description
    last_activity_provenance last_heartbeat last_read_at last_seen last_sequence
    lineage_json message_count message_uid model_config observed origin_json
    origin_session origin_session_id origin_ui_session_id output_tokens
    owner_epoch owner_execution_id owner_pid owner_started_at parent_session_id
    payload_digest payload_json pid pinned platform_message_id pricing_version
    principal_id profile profile_name prompt_cache_clock reasoning
    reasoning_content reasoning_details reasoning_tokens record_json request_id
    request_row result_json rewind_count runtime_generation runtime_revision
    session_key singleton source started_at stop_cause subagent_id system_prompt
    system_prompt_hash target_session_id task task_json thread_id timestamp
    title_source token_count tool_call_count tool_call_id tool_call_uid
    tool_call_uids tool_calls tool_name tool_names transcript_mark
    transcript_revision transport_profile user_id
""")

SQL_TYPES = words("""
    text integer int real blob numeric boolean datetime timestamp json varchar
""") | {""}

# Standard entries of agent folders. Others are counted, not named.
FILES = words("""
    .claude.json .credentials.json .gitignore .mcp.json AGENTS.md CLAUDE.md
    agents api_conversation_history.json archived_sessions auth.json backups bin
    cache chat-messages.json chat-meta.json chat-title.txt chats checkpoints
    commands config.json config.toml credentials.json daemon debug downloads
    file-history history.jsonl hooks ide jobs keybindings.json kilo.db
    kilo.db-shm kilo.db-wal log logs mcp.json memories opencode.db
    opencode.db-shm opencode.db-wal output-styles package.json paste-cache plans
    plugins policy-limits.json project projects prompts remote-settings.json
    repos rules run-state.json session-env sessions settings settings.json
    settings.local.json shell-snapshots skills snapshot snapshots state.db
    stats-cache.json statsig storage task_metadata.json tasks teams telemetry
    tmp todos tool-output trusted.json ui_messages.json usage-data version.json
    worktrees
    .env GEMINI.md SOUL.md antigravity antigravity-cli antigravity-ide brain
    config config.yaml conversation_summaries.db conversations copilot cron db
    external_agents extensions google_accounts.json implicit installation_id
    knowledge languages node oauth_creds.json presence profiles projects.json
    state.db-shm state.db-wal state.json themes threads trustedFolders.json
    a2a-oauth-tokens.json mcp-oauth-tokens.json
""")

# The only extensions printed when unnamed entries are counted by kind.
SUFFIXES = words(".db .db-shm .db-wal .json .jsonl .log .md .pb .toml .txt .yaml .zst")

# Agents, editors and other tools whose folder may be named.
AGENT_FOLDERS = words("""
    .aider .aichat .amp .augment .claude .cline .clawdbot .codebuddy .codeium
    .codex .commandcode .continue .copilot .crush .cursor .deepagents .devin
    .factory .forge .gemini .goose .gptme .grok .hermes .iflow .interpreter
    .junie .kilocode .kimi .kimi-code .kiro .letta .llm .lmstudio .moltbot
    .ollama .openclaw .openhands .opencode .pi .plandex .qwen .refact .roo
    .tabnine .trae .vibe .warp .windsurf .zed
    Antigravity Code Cursor VSCodium Windsurf aichat amp antigravity cagent
    claude codex crush cursor devin gemini github-copilot goose gptme
    io.datasette.llm kilo kiro nvim opencode openhands shell_gpt trae zed
""") | {"Code - OSS", "Code - Insiders"}

# Companions of a session file that are worth describing, per adapter format.
# "name" is beside the session file; "folder:name" is beside the nearest
# enclosing folder called `folder`.
SIDECARS = {
    "cline-task": ["ui_messages.json", "task_metadata.json"],
    "codebuff-chat": ["chat-meta.json", "run-state.json"],
    "gemini-chat": ["chats:logs.json"],
    "antigravity": [
        "transcript_full.jsonl",
        "brain:conversation_summaries.db",
        "conversations:conversation_summaries.db",
    ],
}

# A string in one of these fields is shown if it is in VALUES.
DISCRIMINATORS = words("""
    type role subtype kind status stop_reason stopReason variant history_mode
    say ask finish level record_state record_source textType userType
    entrypoint permissionMode source terminateReason validationStatus
""")
TOOL_NAME_KEYS = words("tool toolName tool_name")
# An object directly under one of these names a tool in its "name" field.
TOOL_CALL_PARENTS = words(
    "ToolUse function functionCall functionResponse toolCalls tool_calls tool_uses"
)
TOOL_CALL_TYPES = words(
    "tool tool_use server_tool_use function_call tool-call tool_call custom_tool_call"
)
IDENTIFIER = re.compile(r"[$@]?[A-Za-z_][A-Za-z0-9_-]{0,60}")
ID_LIKE = re.compile(r"[0-9a-fA-F-]{16,}|.*\d{6,}.*")
LABEL = re.compile(r"[A-Za-z][A-Za-z0-9_.:-]{0,60}")
TYPE_NAMES = {str: "str", int: "int", float: "float", bool: "bool", dict: "dict",
              list: "list", type(None): "null"}


class Mask:
    """Replaces names that aren't allowlisted, remembering them for --legend."""

    def __init__(self):
        self.hidden = {}

    def hide(self, category, name):
        key = (category, name)
        if key not in self.hidden:
            number = sum(1 for c, _ in self.hidden if c == category) + 1
            self.hidden[key] = f"<{category}{number}>"
        return self.hidden[key]

    def show(self, category, name, allowed):
        return name if name in allowed else self.hide(category, name)

    def write(self, path):
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            os.fchmod(f.fileno(), 0o600)
            f.write("# PRIVATE: names from this machine that probe.py hid. Don't share.\n")
            for (_, name), placeholder in self.hidden.items():
                f.write(f"{placeholder}\t{json.dumps(name)}\n")


# ---- JSON shape ----


class Node:
    def __init__(self):
        self.types, self.values, self.tools = set(), {}, {}
        self.keys, self.items = {}, None


def visit(node, value, parent=None):
    """Adds value, found under the key `parent`, to the shape at node."""
    node.types.add(TYPE_NAMES.get(type(value), "other"))
    if isinstance(value, dict):
        kind = value.get("type")
        calls_tool = parent in TOOL_CALL_PARENTS or (
            isinstance(kind, str) and kind in TOOL_CALL_TYPES
        )
        for key, child in value.items():
            sub = node.keys.setdefault(key, Node())
            if isinstance(child, str) and LABEL.fullmatch(child):
                if key in TOOL_NAME_KEYS or (key == "name" and calls_tool):
                    sub.tools[child] = None
                elif key in DISCRIMINATORS:
                    sub.values[child] = None
            visit(sub, child, key)
    elif isinstance(value, list):
        node.items = node.items or Node()
        for child in value:
            visit(node.items, child, parent)


def merge(nodes):
    if len(nodes) == 1:
        return nodes[0]
    out, keys = Node(), {}
    for node in nodes:
        out.types |= node.types
        out.values.update(node.values)
        out.tools.update(node.tools)
        for key, child in node.keys.items():
            keys.setdefault(key, []).append(child)
    out.keys = {key: merge(children) for key, children in keys.items()}
    items = [node.items for node in nodes if node.items]
    out.items = merge(items) if items else None
    return out


def capped(names):
    names = list(dict.fromkeys(names))
    return names[:5] + [f"+{len(names) - 5} more"] if len(names) > 5 else names


def labels(node, mask):
    shown = sorted(v for v in node.values if v in VALUES)
    shown += capped([mask.hide("value", v) for v in node.values if v not in VALUES])
    shown += sorted(t for t in node.tools if t in TOOLS)
    shown += capped(
        ["mcp__<server>__<tool>" if t.startswith("mcp__")
         else "mcp_<server>_<tool>" if t.startswith("mcp_")
         else mask.hide("tool", t)
         for t in node.tools if t not in TOOLS]
    )
    return f"  {{{', '.join(shown)}}}" if shown else ""


def render(node, path, key, mask, indent):
    if path:
        print(f"{indent}{path}: {'|'.join(sorted(node.types))}{labels(node, mask)}")
    child = (lambda name: f"{path}.{name}" if path else name)
    if node.keys:
        data = [k for k in node.keys if not IDENTIFIER.fullmatch(k) or ID_LIKE.fullmatch(k)]
        known = sorted(k for k in node.keys if k in FIELDS)
        unknown = [k for k in node.keys if k not in FIELDS and k not in data]
        if key in DATA_CONTAINERS or len(unknown) > 12 or len(node.keys) > 100:
            if key not in DATA_CONTAINERS:
                for k in unknown[:30]:  # so a new format's fields can still be found
                    mask.hide("key", k)
            render(merge(list(node.keys.values())), child("<key>"), None, mask, indent)
        else:
            for k in known:
                render(node.keys[k], child(k), k, mask, indent)
            for k in unknown:
                render(node.keys[k], child(mask.hide("field", k)), k, mask, indent)
            if data:
                render(merge([node.keys[k] for k in data]), child("<key>"), None, mask, indent)
    if node.items and node.items.types:
        render(node.items, path + "[]", None, mask, indent)


def print_shape(records, mask, indent):
    root = Node()
    for record in records:
        visit(root, record)
    root.types.clear()
    # A file holding one list is described by its items.
    render(root, "", None, mask, indent)


# ---- Reading ----


def safely(step, *args):
    """One failure must not stop the report, and error messages carry paths."""
    try:
        step(*args)
    except Exception as e:
        print(f"    could not read: {type(e).__name__}")


def read_records(path):
    with open(path, "rb") as f:
        data = f.read(MAX_BYTES)
    if path.endswith(".json"):
        value = json.loads(data)
        return value if isinstance(value, list) else [value], 0
    records, bad = [], 0
    for line in data.splitlines()[:5000]:
        try:
            records.append(json.loads(line))
        except (ValueError, RecursionError):
            bad += 1
    return records, bad


def identifier(name):
    return '"' + name.replace('"', '""') + '"'


def unzstd(data):
    """Decompresses with whatever this machine has, or returns None."""
    try:
        from compression import zstd  # Python 3.14+
    except ImportError:
        tool = shutil.which("zstd")
        if tool is None:
            return None
        return subprocess.run([tool, "-dcq"], input=data, capture_output=True,
                              check=True, timeout=30).stdout
    return zstd.decompress(data)


def probe_column(db, table, column, shown, mask):
    """Shape of the JSON stored in one column, from its most recent rows."""
    query = f"SELECT {identifier(column)} FROM {identifier(table)}"
    try:
        rows = db.execute(query + " ORDER BY rowid DESC LIMIT 200")
    except sqlite3.OperationalError:  # WITHOUT ROWID
        rows = db.execute(query + " LIMIT 200")
    values, size, packed = [], 0, 0
    for (cell,) in rows:
        if isinstance(cell, bytes) and cell.startswith(b"\x28\xb5\x2f\xfd"):  # zstd
            try:
                cell = unzstd(cell)
            except Exception:
                cell = None
            if cell is None:
                packed += 1
                continue
        elif isinstance(cell, str):
            cell = cell.removeprefix("\x00json:")  # how Hermes marks JSON content
        if isinstance(cell, (str, bytes)) and cell[:1] in ("{", "[", b"{", b"["):
            if values and size + len(cell) > MAX_BYTES:
                break
            size += len(cell)
            try:
                values.append(json.loads(cell))
            except (ValueError, RecursionError):
                pass
    if packed:
        print(f"    {shown}: {packed} zstd value(s) not read (needs Python 3.14+ or zstd)")
    if values:
        print(f"    JSON in {shown}:")
        print_shape(values, mask, "      ")


def probe_table(db, table, sampled, mask):
    name = mask.show("table", table, TABLES)
    columns = db.execute(f"PRAGMA table_info({identifier(table)})").fetchall()
    count = db.execute(f"SELECT count(*) FROM {identifier(table)}").fetchone()[0]
    described = []
    for column in columns:
        kind = column[2].split("(")[0].strip().lower()
        name_and_type = f"{mask.show('column', column[1], COLUMNS)} {kind if kind in SQL_TYPES else '?'}"
        described.append(name_and_type.rstrip())  # full-text columns have no type
    print(f"  table {name} ({count} rows): {', '.join(described)}")
    if table in sampled:
        for column in columns:
            shown = f"{name}.{mask.show('column', column[1], COLUMNS)}"
            safely(probe_column, db, table, column[1], shown, mask)


def open_read_only(path):
    """mode=ro alone creates -wal and -shm files beside an idle WAL database.

    SQLite may still update its -shm scratch index beside a database that is in
    use or was not closed cleanly.
    """
    with open(path, "rb") as f:
        wal_mode = f.read(20)[18:] == b"\x02\x02"
    wal = path + "-wal"
    idle = wal_mode and (not os.path.exists(wal) or os.path.getsize(wal) == 0)
    options = "mode=ro&immutable=1" if idle else "mode=ro"
    return sqlite3.connect(f"file:{quote(path)}?{options}", uri=True, timeout=5)


def probe_sqlite(path, sampled, mask):
    db = open_read_only(path)
    query = "SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name"
    tables = db.execute(query).fetchall()
    # A full-text index keeps its data in more tables named after it; skip those.
    internal = {
        f"{name}_{part}"
        for name, sql in tables
        if (sql or "").upper().startswith("CREATE VIRTUAL")
        for part in ("config", "content", "data", "docsize", "idx")
    }
    for table, _ in tables:
        if not table.startswith("sqlite_") and table not in internal:
            safely(probe_table, db, table, sampled, mask)
    db.close()


def probe_file(path, database, sampled, mask):
    if database:
        probe_sqlite(path, sampled, mask)
    elif path.endswith(".zst"):
        print("    (zstd-compressed; not read)")
    else:
        records, bad = read_records(path)
        skipped = f", {bad} line(s) not JSON" if bad else ""
        print(f"    {len(records)} records{skipped}")
        print_shape(records, mask, "    ")


def expand(pattern):
    """~ and ${VAR:-default}, as memoryd does; None if a needed variable is unset."""
    missing = False

    def value(m):
        nonlocal missing
        if os.environ.get(m[1]):
            return glob.escape(os.environ[m[1]])
        if m[2] is None:
            missing = True
        return m[2] or ""

    var = re.compile(r"\$\{(\w+)(?::-([^{}$]*))?\}")
    while var.search(pattern):
        pattern = var.sub(value, pattern)
    if pattern == "~" or pattern.startswith("~/"):
        pattern = glob.escape(HOME) + pattern[1:]
    pattern = pattern.replace("/~/", f"/{glob.escape(HOME)}/")
    return None if missing or not pattern.startswith("/") else pattern


def kinds(folder, names):
    """What unnamed entries are, such as "2 folders, 10 .db", without names."""
    count = Counter(
        "folder" if os.path.isdir(os.path.join(folder, name))
        else suffix if (suffix := Path(name).suffix) in SUFFIXES
        else "other"
        for name in names
    )
    return ", ".join(
        f"{n} {kind}{'s' if kind == 'folder' and n > 1 else ''}"
        for kind, n in sorted(count.items())
    )


def list_folder(raw, mask):
    for folder in glob.glob(expand(raw) or "", include_hidden=True):
        if not os.path.isdir(folder):
            continue
        entries = sorted(os.listdir(folder))
        named = [e for e in entries if e in FILES]
        others = [e for e in entries if e not in FILES]
        for entry in [e for e in others if not ID_LIKE.fullmatch(e)][:30]:
            mask.hide("file", entry)
        if others:
            named.append(f"+{len(others)} not named: {kinds(folder, others)}")
        print(f"  folder {raw}: {len(entries)} entries ({', '.join(named)})")


def probe_tool(tool, mask):
    files = {}
    for raw in tool["sessions"]:
        pattern = expand(raw)
        if pattern is None:
            continue
        matches = [
            p
            for p in glob.glob(pattern, include_hidden=True)
            if not any(Path(p).match(x) for x in tool.get("exclude", []))
        ]
        found, unreadable = {}, 0
        for path in matches:
            try:
                info = os.stat(path)
            except OSError:
                unreadable += 1
                continue
            if stat.S_ISREG(info.st_mode):
                found[path] = info
        if matches:
            size = sum(i.st_size for i in found.values()) / 1e6
            newest = max((i.st_mtime for i in found.values()), default=None)
            date = time.strftime("%Y-%m-%d", time.localtime(newest)) if newest else "-"
            note = f", {unreadable} unreadable" if unreadable else ""
            print(f"  {raw}: {len(found)} file(s), {size:.1f} MB, newest {date}{note}")
            files.update(found)
    for raw in tool.get("detect", []):
        safely(list_folder, raw, mask)
    if not files:
        print("  no session files found")
        return
    database = tool["format"].endswith("-sqlite")
    sampled = SESSION_TABLES.get(tool["format"], frozenset())
    # The two newest of each file type, so a tool with transcripts and
    # databases shows both.
    samples, taken = [], Counter()
    for path in sorted(files, key=lambda p: files[p].st_mtime, reverse=True):
        suffix = Path(path).suffix
        if taken[suffix] < 2:
            taken[suffix] += 1
            samples.append(path)
    for i, path in enumerate(samples, 1):
        suffix = Path(path).suffix
        suffix = suffix if suffix in {".json", ".jsonl", ".db", ".zst"} else "other type"
        print(f"  sample {i} ({files[path].st_size / 1e6:.2f} MB, {suffix})")
        safely(probe_file, path, database or suffix == ".db", sampled, mask)
    if not database:
        described = set()
        for path in samples:
            for shown, companion in companions(tool["format"], path):
                if shown not in described and os.path.isfile(companion):
                    described.add(shown)
                    print(f"  sidecar {shown}")
                    safely(probe_file, companion, companion.endswith(".db"), sampled, mask)


def companions(kind, session):
    """(label, path) of the files that may go with a session file."""
    folder, name = os.path.split(session)
    for spec in SIDECARS.get(kind, []):
        anchor, _, filename = spec.rpartition(":")
        base = Path(folder)
        if anchor:
            base = next((p.parent for p in (base, *base.parents) if p.name == anchor), None)
        if base is not None:
            yield filename, str(base / filename)
    if name.endswith(".jsonl"):
        yield "<session>.meta.json", os.path.join(folder, name.removesuffix(".jsonl") + ".meta.json")


def other_agents(known, mask):
    """Folders that look like another agent's session store."""
    hints = {"sessions", "chats", "conversations", "threads", "tasks"}
    skip = {".cache", ".cargo", ".rustup", ".npm", ".local", ".config", ".vscode", ".mozilla"}
    print("\n## Other folders that may belong to an agent")
    parents = [("~", "", ".*"), ("~/.config", ".config", "*"), ("~/.local/share", ".local/share", "*")]
    for label, parent, pattern in parents:
        for root in sorted(Path(HOME, parent).glob(pattern)):
            try:
                if (not parent and root.name in skip) or not root.is_dir():
                    continue
                if any(k.startswith(f"{root}/") for k in known):
                    continue
                depths = ("*", "*/*", "*/*/*")
                found = sorted({p.name for d in depths for p in root.glob(d)
                                if p.name in hints and p.is_dir()})
            except OSError:
                continue
            if found:
                name = mask.show("folder", root.name, AGENT_FOLDERS)
                print(f"  {label}/{name} ({', '.join(found)})")


def main():
    parser = argparse.ArgumentParser(description="Structure-only report of agent session stores.")
    parser.add_argument("--legend", metavar="FILE",
                        help="also write what each placeholder stands for (private, keep it local)")
    args = parser.parse_args()
    warnings.simplefilter("ignore")
    mask = Mask()
    registry = tomllib.loads(REGISTRY.read_text())
    print("memoryd probe: structure only. Names not on the script's allowlist show as <...>.")
    known = []
    for tool in registry["tool"]:
        print(f"\n## {tool['name']} ({tool['id']}, {tool['format']})")
        known += [p for raw in tool["sessions"] if (p := expand(raw))]
        safely(probe_tool, tool, mask)
    safely(other_agents, known, mask)
    print(f"\n{len(mask.hidden)} names hidden. Read this report before you share it.")
    if args.legend:
        mask.write(args.legend)
    elif mask.hidden:
        print("To see them yourself: --legend probe-private.txt (never share that file).")


if __name__ == "__main__":
    # Tracebacks and error messages can contain paths.
    sys.excepthook = lambda kind, *_: print(f"probe failed: {kind.__name__}", file=sys.stderr)
    main()
