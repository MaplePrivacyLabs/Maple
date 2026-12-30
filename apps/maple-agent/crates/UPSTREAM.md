# Following Pi

The `pi-*` crates preserve Pi's design and behavior in ordinary Rust. Maple
product policy, storage formats, account rules and UI reconciliation belong in
`maple-agent` and the app. A generic API still needs an explicit reason when it
adds behavior absent from Pi.

The crates follow Pi `v1.11.0` (`968e93846beaa5c881d32ed95dd8b7be072e323f`,
2026-12-21), the end of the latest full review below; start the next review
there. The initial port from Pi `v1.0.4` and its accepted language/API
differences are recorded in
[Maple #1104](https://github.com/MaplePrivacyLabs/Maple/pull/1104); each
review's PR records its adopt/skip decisions and any new differences.
This file records the embedding and storage adaptations; it does not claim a
complete audit of every earlier difference.

## Fidelity to upstream

The crates mirror upstream Pi's behavior, including its bugs. Change them
locally only for a blocker, and say in the PR why no hook or adapter could
carry the fix. A review finding that matches upstream is recorded in the
review's PR and left as it is. Maple-specific behavior belongs in
`maple-agent`, usually as a Pi extension: `agent/switch_compaction.rs`, for
one, changes which model summarizes through `before_compact`.

## Embedding and storage adaptations

| Interface | Reason and boundary | Regression evidence |
| --- | --- | --- |
| Monotonic `pi_ai::now_ms()` | Ensure process-unique, strictly increasing millisecond timestamps (`AtomicI64` CAS loop introduced in `fe52d9e8c`) so Maple timeline merge keys and notice IDs never collide within a process. | `timestamps_never_repeat_within_a_process` in `pi-ai/src/types.rs` and Maple timeline/store tests. |
| `SessionBase`, `SessionManager::open_partial` and storage context hooks | Resume a long conversation from the required compaction context without loading all saved history. Original entry IDs and parents remain intact. SQL, caches and paging stay in Maple. Complete-load behavior remains available; operations requiring an unloaded prefix must require a complete reload. | Full-versus-partial projection comparisons, inherited model/thinking/system state, compaction, retry and fork/export restrictions in `pi-coding-agent/src/session.rs`. |
| Explicit `flush` and `has_unpersisted` | Expose pending persistence so an embedding host can retry. Maple decides whether shutdown or eviction may finish. Consuming an error must not discard the pending entries. | Persistence failure/retry tests in `pi-coding-agent/src/session.rs` and Maple store tests. |
| Optional tool-output directory | Let an embedding host choose the lifetime and location of overflow files. Standalone defaults remain available. An invalid explicit directory fails without a fallback. Maple owns task paths, account policy and cleanup. | Shell, user-bash and private-directory tests in `pi-coding-agent`. |

These are deliberate embedding adaptations. They do not authorize changing the
agent loop, compaction decisions or the meaning and ordering of Pi events.
Revisit each interface when upstream offers an equivalent supported primitive;
prefer that primitive and remove the local adaptation when behavior remains
equivalent.

Maple obtains ordinary source-entry identities through its `SessionStore`
adapter. `EntryAppended` retains Pi's special-entry behavior. Live source
identity and successful durable persistence are distinct facts; a failed write
must not invent a new source identity on retry. Storage callbacks must not
re-enter Pi while its session mutex is held.

## Upstream reviews

Review useful upstream design changes and fixes manually, approximately monthly.
There is no automatic line-by-line update or requirement to adopt every release.

1. Start from the last full review below and inspect changes in the modules the
   crates follow. Keep omitted UI/provider features outside the review scope.
2. Record adopt/skip decisions and reasons. Explain any new adaptation and why
   existing hooks or adapters cannot implement it cleanly.
3. Revisit the storage adaptations above. Preserve existing event contracts;
   review behavioral changes separately from interface additions.
4. Implement selected changes in Rust with scripted-provider and boundary
   regressions, then run `just ci` in the component's pinned environment.
5. Record the reviewed Pi revision, scope, decisions and validation in a PR and
   append a short entry here.

## Review log

- 2026-10-21: recorded the storage adaptations above. Inspected only the
  `entry_appended` contract in Pi `v1.3.0`
  (`71023aec1546d6d677a65669c5665c0927ce0dd0`): ordinary message persistence
  still does not emit it. This was a focused contract check, not a full upstream
  review or a Pi update.
- 2026-10-30: full review of Pi `v1.0.4`..`v1.4.0` (`packages/ai/src`,
  `packages/agent/src`, `packages/coding-agent/src/core` and `src/utils`) in
  [Maple #1389](https://github.com/MaplePrivacyLabs/Maple/pull/1389):
  22 upstream commits adopted, among them dropping another model's thinking,
  thinking-free summaries without a fixed output cap, and `before_agent_start`
  for custom-message runs; provider, catalog, terminal and unported features
  skipped. Upstream's session manager and tool output did not change, so the
  storage adaptations stay. Skipped `bd3c9b823` (activating extension tools
  registered after a branch recorded its tools): it needs every tool the
  branch ever named, which a `SessionBase` does not carry. Validated with
  `just ci`.
- 2026-12-23: full review of Pi `v1.4.0`..`v1.11.0` (`packages/ai/src`,
  `packages/agent/src`, `packages/coding-agent/src/core` and `src/utils`):
  312 unique commits reviewed, 85 adopted (55 full, 30 partial). Major adopted
  changes include linear-time incremental streaming JSON and SSE decoding,
  `ModelCompat` additions (`requires_non_null_assistant_content`,
  `requires_tools_with_tool_history`, `PromptCacheKeyMode` — replacing Maple's
  `on_payload` `prompt_cache_key` workaround), OpenRouter reported cost
  (`total_from_provider`) and `native_finish_reason` / empty-stop
  `MALFORMED_RESPONSE` handling, 15% context safety margin, `on_response` HTTP
  error reporting, unified tool-argument coercion and RFC 6901 JSON Pointer
  unescaping, overflow/retry classifier patterns, batch-abort tool results,
  `<model>` system prompt section and tightened prompt/skill text, active tool
  order preservation, queued steering/follow-up image resizing, prompt/tree
  concurrency guards, live thinking-level recording on prompts, branch-summary
  thinking level and selected-prompt inclusion, `!!` token-estimate exclusion,
  resilient tool-output error reporting (`full_output_error`), streaming `read`
  and non-vision `details.imageUnsupportedByModel`, per-line-ending `edit` with
  windowed diffs, streaming `grep` context and exact `grep`/`find`/`ls` limits,
  anchored `find` patterns, unified existence-based path lookup and multi-key
  file mutation queue, and Windows/macOS shell fixes. Revisited all embedding
  and storage adaptations: `SessionBase`/`open_partial`, `flush`/`has_unpersisted`,
  `EntryAppended` boundary, optional private `output_dir`, and monotonic
  `pi_ai::now_ms()` all stay (upstream added no equivalent primitives).
  Explicit skips: `807a5c051f` (in-memory rollback on session write failure
  conflicts with the `flush`/`has_unpersisted` retry contract, while
  `needs_rewrite` already prevents missing-parent gaps), `bd3c9b823` and
  `3345c292` (still skipped because `SessionBase` does not carry every
  historical tool name), `76c040a2a` (kept `truncate_middle` in
  `pi-coding-agent` for `maple-agent`), plus omitted provider, OAuth, catalog,
  TUI, CLI, MCP, package-manager, and HTML-export features. Validated with
  `just ci`.
