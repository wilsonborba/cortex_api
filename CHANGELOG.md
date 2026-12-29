# Changelog


## v2.28.0 - 2026-12-29


### Bug Fixes

- Return real Content-Length on HEAD and validate If-Range


### Chores

- Synchronize development with v2.27.1

- Synchronize feature line with v2.27.1


### Features

- Add POST /embeddings gateway delegating to hippocampus (#169)

## 2.27.1

- Keep native Whisper transcript content out of service logs while retaining app and worker diagnostics.

## 2.27.0

- Return native Whisper phrase timestamps in voice transcriptions and through the remote file worker while preserving the existing text response.

## 2.16.0

- Add an optional scalar model preference to existing account defaults (migration25), with explicit clearing and current-catalog validation. New requests with no explicit model honor it; a missing provider key or retired profile never silently selects another provider. Existing explicit selections, saved conversations and other defaults retain their behavior.
- Add authenticated, bounded, non-generating OpenRouter credential validation through the existing Cortex provider adapter. Fixed upstream GET /key; no key/account metadata is returned, persisted or logged. Guided clients can verify replacements before changing a working device key.

## 2.15.2

- Probe Android release availability through the existing authenticated album metadata index, bounded to3seconds and2MiB, instead of opening the APK backing byte stream. Match the exact active key, SHA256, size and APK MIME; preserve GitHub fallback and verify actual download headers independently.

## 2.15.1

- Include existing owner-checked operational phase/status/duration metadata in saved output history so clients can restore progress without executing tools. No note, reasoning or tool-result content is added to the durable run format.

- Remove task-specific directory-inspector recommendations and filesystem path/word heuristics. Tool-enabled turns use the same schema/result/approval/recovery harness for every task; web use follows the explicit web setting instead of path matching.
- Runtime profiles admit declared computer facts only. Legacy custom executable recommendation prose is excluded, including older clients' directory-inspector promotion. The explicitly invoked CLI utility remains compatible and is not proof of general harness acceptance.

## 2.15.0

- Recover accepted temporary outputs by original owner and app without starting a model. Add separate no-store temporary chat/file cleanup routes; atomic scoped deletion preserves expiry fallback, signals live cancellation and prevents late completion from recreating context. Normal permanent routes are unchanged.

- Compact old permanent conversation history under cache/history pressure with at most one measured no-tool model call per turn. Reuse source-bound checkpoints, retain the newest raw exchanges, preserve all original history, and reserve the main answer budget before auxiliary generation.
- Migration 24 registers history_summary v1 and owner-scoped source-boundary/count/document references. Generated summary content uses the existing private schema-validated Couch store and cleanup queue. Temporary chats are excluded.
- Keep continuation summaries and direct exchanges strictly before their source answer, including sources outside the recent cache. Failed, oversized or incomplete summaries retain prior checkpoints and report incomplete coverage; their measured usage/cost remain counted.
- Report direct, summarized, partial and omitted history separately. Summaries are explicitly lossy conversation data, with no private thinking or execution authority.

## 2.14.0

- Route explicitly selected OpenRouter models through the existing authenticated Cortex conversation, tools, supervised approvals, history and accounting. Model limits and text, image, tool and reasoning capabilities come from the current provider catalog; external models do not acquire a local model profile or GPU lifecycle.
- Keep BYOK credentials request-scoped and private reasoning continuation in bounded memory only. Preserve provider-native call IDs and defer extra parallel requests without executing them. Context packing accounts for private continuation bytes.
- Migration 23 declares external model identities and scalar per-call usage/cost before run documents are saved. Report provider-measured cost separately from unknown or partial cost; credentials and provider reasoning never enter run documents or SQL.
- Preserve measured usage and cost on output-limit completion. Return explicit incomplete outcome 1076, retain partial public text and never dispatch incomplete tool arguments.

## 2.13.6

- Compare the two most recent actual successful observations when detecting unchanged reads. A,B,A remains eligible because the latest evidence changed; synthetic blocked results never count as observations.
- Exclude GNU `find -fls`, which writes a listing file, from the observation classifier. Classification never grants permission to execute a command.

## 2.13.5

- Detect unchanged successful filesystem observations across the whole turn, including explicit `find -exec stat` reader commands. Further identical observations are blocked after two equal results; file changes, explicit decisions and other successful command effects permit a fresh observation window.
- After two blocked recovery attempts, request one final answer from bounded recorded observations with no tools or previous assistant tool-call messages. Preserve failures, incomplete coverage and uncertain effects; reject an empty or raw tool-call answer as nonprogress. Every provider generation remains counted.
- Validate with the independent two-file fixture through the real supervised CLI controller and Bonsai backend: distinct approved measurement commands, 2 files and 11 logical bytes. Approvals, exact argv and at-most-once execution claims are unchanged.

## 2.13.4

- Once actual tool results exist, stop reinjecting stale pre-execution work notes. Retain the question and verified action observations.
- Block repeated identical failed actions after two failures without progress, and immediately block replays of a possible partial outcome. Account for all provider calls; emit diagnostic tool.repeat.blocked and typed1069 if recovery makes no progress. A successful command or file edit permits a later legitimate retry.
- Prefer the client's observed native directory-inspection command for filesystem statistics when advertised. Paths and tool choices remain provider-generated, with unchanged owner/approval/digest/claim/result protections.
- An ignored loopback-only QA fixture uses isolated test SQL/Valkey, no production cache/memory writers, and borrows an already-ready model endpoint without lifecycle ownership. The production launch entry is unchanged.

## 2.13.3

- Clarify that commands execute exact argv without implicit shell or glob expansion; shells must be explicitly requested and approved. Ask the agent to gather bounded measurements, distinguish inaccessible data from zero, resolve symbolic-link root semantics, avoid loops and check the request before summarizing its observations.

## 2.13.2

- Local CLI approvals no longer require phone Remote control. Execution-only sessions reserve, approve and claim actions using the existing owner-bound ledger; only phone-enabled sessions publish approval requests. Fixes the fresh-client ambiguous executor failure followed by tool idle timeout 1062.
- Context diagnostics report the actual assembled budget, included and omitted history/source counts and bytes, and known earlier history beyond the cache. Continuations count history only before their source output. Fresh filesystem requests require fresh tool evidence.

## 2.13.1

- Preserve verified Remote Phone/Web input provenance in owner-scoped history. Accept receipts must match the command, exact prompt and bound owned chat. PostgreSQL operational metadata survives Remote session cleanup and is deleted with the owning chat. Legacy and local origins remain unspecified (#28).
- Explicit migration 0022 creates and backfills the operational provenance table; registered document schemas are unchanged.


## 2.13.0

- Remote CLI commands and saved history include the original name, media type and byte count of accessible files when available. Metadata uses the authenticated Cortex account and the existing attachment IDs.

## v2.12.1 - 2026-12-10

- Both Bonsai profiles listen on loopback port 29100. On the production host, the kernel can assign the former port 49100 to outgoing connections and prevent Prism from starting (Cortex error 1012, #160).

## v2.12.0 - 2026-12-10

- Long pasted text fits a Bonsai turn. Cortex's own instructions and tool schemas are counted at their measured size (about 4.6 bytes per token with the Bonsai tokenizer) instead of 1 byte per token, which took about 3000 of the 8192 tokens in every CLI turn with tools. User and retrieved text keeps the safe count of 1 byte per token, because numbers and hashes can take one token per byte (#159).
- A long question (over 256 tokens) is sent to the model once instead of twice. A short question still opens and closes the prompt. `GET /models` now reports `copies: 1` (#159).
- The input check uses the same budget as context assembly. Before, a 1900-byte paste in a CLI tool turn passed the check and then failed with 1201 after the model stages started; a 46-line paste (3460 bytes) failed with 1201 at once. Both now get an answer (#159).

## v2.11.3 - 2026-12-10

- For common words, short forms and well known facts, the model answers from general knowledge when the texts do not cover them exactly. Before, with v2.11.2, a question about the meaning of "stats" still got "the provided texts do not contain a definition" because the dictionary pages had only "stat" and "statistics". Facts about the user and their data still come only from the texts (#160).

## v2.11.2 - 2026-12-10

- A CLI turn with attached documents on Bonsai (8K context) no longer fails with 1003 ("The request data is not valid"). Context assembly now keeps room for what the answer call adds: the final instruction and the tool schemas. Before, the document chunks filled the context, the output reserve went to zero and the call was refused before the model ran. Lower-ranked optional texts are cut instead (#160).
- The model can use general knowledge for common words and well known facts. Before, the instructions said "use only the texts below", so a question such as the meaning of "stats" got "the texts do not contain a definition". Facts about the user and their data still come only from the texts (#160).
- On a turn with tools, the answer call tells the model to request a tool when the question needs new data (command output, file contents, statistics) and not to repeat an earlier answer (#160).

## v2.11.1 - 2026-12-09

- The Whisper model default is `var/whisper-models/ggml-large-v3-turbo-q5_0.bin`, relative to the working directory that the service unit sets to the repository root. Transcription keeps working when the repository folder moves (#162).

## v2.11.0 - 2026-12-09

- The user UUID (gateway `x-uuid`) is `user_uuid_id` in API replies: admin telemetry events and `/me/settings`. Calls to Hippocampus send `user_uuid_id` and read it from replies; this needs Hippocampus v2.4.0. Stored records and columns keep `user_id` (#158).

## v2.10.0 - 2026-12-09

- `client_runtime` accepts an optional `system` profile from the CLI: facts about the computer (host, OS, kernel, CPU, memory, GPU, disks, shell, user, temp directory, known commands) and the first entries of the working directory, the home directory and `/`. The API checks each limit and rejects a profile that breaks one (`INVALID_DATA`). The profile is never stored (#157).
- The "Client runtime" note adds the profile after the paths and the rule. A note that does not fit the notes reserve is cut from its end, so a small model (Bonsai, 8K) keeps the paths and every fact, and the listings are cut first (#157).

## v2.9.3 - 2026-12-09

- A Bonsai turn no longer fails with 1012 ("The local model call failed") when Prism closes a status connection while it stops or starts. The readiness check now retries that request within its limit instead of stopping Prism (#156).
- The Prism driver logs the reason for each readiness and model-request failure (#156).

## v2.9.2 - 2026-12-08

- In a chat with attached files, web texts now reach the model. Before, the files of earlier turns took all eight context slots, so a web question got "The texts do not have the answer". When a turn has web texts, they keep up to half of the slots (#155).
- An answer lists only the web pages whose text was in its final context. Before, a page that was read but left out of the context was still listed as a source (#155).

## v2.9.1 - 2026-12-08

- Transcribe MP4 videos that have the index after the media data, as phones and cameras write them. FFmpeg now reads the upload from a temporary file instead of a pipe; before, these videos failed with 1049 (#154).

## v2.9.0 - 2026-12-08

- New tool `request_decision` on tool protocol `mapped-v3` (`mapped-v2` plus this tool). The model can ask the user to choose between a recommended option (with its reason) and one alternative, or to give a different instruction. The answer comes back as the tool result; nothing runs.
- Only clients that send `x-cortex-tools: mapped-v3` get the tool, so `mapped-v2` and `mapped-v1` clients do not change. A decision call on a turn that did not ask for it is invalid input.
- Tool progress keeps a waiting decision alive with state `awaiting_decision`.

## v2.8.5 - 2026-12-08

- `run_command` and `replace_file_content` take an optional `reason` (one short sentence, at most 300 characters). The API keeps it out of the forwarded arguments and the action digest, so the CLI contract does not change, and adds a `reason:` line to the approval display for the CLI and the phone.

## v2.8.4 - 2026-12-08

- Read video uploads through speech transcription, read unknown UTF-8 text files as text, and refuse files that no reader can read with an explicit error code.
- Return a "not saved" error (503) when the file store fails, instead of an upload that looks successful.
- Accept `client_runtime` (OS, working directory, home directory) on CLI tool turns. The API checks the values and gives them to the model first, so the model does not guess another working directory.

## v2.8.3 - 2026-12-08

- Skip automatic `EffortTier::High` web scraping when `needs_web` is off and a tool-enabled CLI query targets local filesystem paths (`/tmp`, `~/`, `.cache`).
- Provide the active CLI client's verified OS platform and workspace path as a concise `Client runtime` note in `answer_with_tools` so models do not guess wrong home directories (such as `/home/ubuntu` on macOS).

## v2.8.2 - 2026-12-08

- Request `parallel_tool_calls: false` on Ollama tool calls, select the first valid tool call sequentially when a model emits multiple calls, preserve provider error classification without overwriting it with `1003` (`INVALID_DATA`), and add a single corrective schema retry on invalid model tool-call output.

## v2.8.1 - 2026-12-08

- Proxy `GET /downloads/android` and `GET/HEAD /downloads/android/apk` through cached GitHub Releases metadata and APK streaming with `SHA256SUMS`/digest verification when FSM storage is unavailable or empty.

## v2.8.0 - 2026-12-08

- Add batch file upload (`POST /files/batch`, up to 10 attachments), fair round-robin multi-file chunk selection, Redis session file manifest, schema-validated CouchDB file artifacts, Turn 2+ FSM image reload, and accurate `RunCounts` file metrics (#147).
- Hydrate `input_attachments` in `GET /chats/{session_id}` for both Web and CLI chats (#147).
- Add memory scope (`off`, `local`, `global`), self-contained transform skip heuristic, normalized `user_chat_defaults` (`GET/PATCH /me/settings`), per-chat settings overrides (`PATCH /chats/{session_id}/settings`), and `/me/events` real-time deletion/settings SSE sync (#147, #148).
- Add deterministic effort tiers (`low`, `medium`, `high`) with bounded multi-file map-reduce, automatic quarantined web escalation, clean-window independent critic verification, normalized `harness_plans` and `harness_subtasks` tables, and `workspace_path` tracking on Remote CLI sessions (#148).


## v2.7.6

Delete bound Remote CLI sessions, commands, events, and child agent chat trees completely when deleting a conversation.

## v2.7.5

Replace static Android APK release environment variables with admin-only CRUD routes backed by normalized PostgreSQL rows, schema-validated CouchDB release metadata, and FSM binary storage.

## v2.7.4

Retain the sending client type across command-stream reconnects. Move Remote catalogs, results and progress details to schema-validated CouchDB documents. Backfill and read back existing payloads before retiring the three JSONB columns.

## v2.7.3

Read legacy and modern Office documents and include scoped attachment references for each remote chat input.

## v2.7.2 - 2026-12-06

- Deliver stage notices to Remote and bound vision encoder memory on the production GPU.

## v2.7.1 - 2026-12-06

- Pass temporary phone and terminal images to the vision model in saved chats.
- Accept command receipts from the released CLI and reject delivery of expired prompts.

## v2.7.0 - 2026-12-06


### Features

- Bind Remote sessions to canonical CLI chat history
- Persist Remote transcript progress and sharing state

## v2.6.1 - 2026-12-05


### Features

- Isolate CLI conversations by origin

## v2.6.0 - 2026-12-05


### Features

- Add transient voice transcription endpoint

- Persist typed command progress

- Persist typed command output


### Tests

- Add isolated CPU smoke


## v2.5.1 - 2026-12-05


### Bug Fixes

- Give permanent attachment saves a dedicated deadline


### Chores

- Synchronize Cortex API 2.5.0 release


## v2.5.0 - 2026-12-05


### Bug Fixes

- Make agent acceptance output-owned

- Close acceptance and phone SSE races

- Release event channel after pipeline

- Drain acceptance events before closing

- Retain output call effect bindings

- Advance binding on approval routes

- Bound tool observations to model context

- Fence progress lookup by call binding

- Forward cancellation to active model calls

- Request serial tool calls from the runtime


### Chores

- Prepare 2.5.0 release


### Features

- Support local agent harness protocol

- Defer actions for workspace context

- Track bounded agent tool progress


## v2.4.0 - 2026-12-04


### Bug Fixes

- Align source selection range grammar (#136)

- Wire remote CLI router and persist state in PostgreSQL and Valkey (#132)

- Wire Valkey limits, robots rules, conditional cache, and politeness into web research (#128)

- Wire catalog router, OpenAlex, and Reddit into runtime

- Pin rustls for non-Reddit clients (#130)

- Reject invalid inclusive read ranges

- Rebudget tool continuations and gate child cancellation

- Wait for owned Prism process group teardown

- Keep Prism transitions serialized through cleanup

- Retain process ownership during cancelled teardown

- Canonicalize output action digest

- Preserve approval action description

- Unify phone and local action decisions

- Wait for Ollama unload before Prism transition

- Authenticate owned Prism requests

- Restore persisted run metadata after reload

- Remove internal API key authentication

- Integrate owner-requested unauthenticated local inference (#138)

- Resolve supervisor lifecycle quiescence, failure cleanup, and path alignment (#138)

- Preserve T0 on absent unit, add kill_on_drop, and refine polkit template (#138)

- Map scoped temporary misses to not found

- Harden installer staging, parent permissions, and activation rollback

- Align systemctl stop timeout and add idle unload

- Resolve PRISM-R1..R3 activation rollback, zero keep-alive, and accounting error cleanup

- Resolve PRISM-R4..R6 startup fence, identity binding, symlink type check, and docs

- Close R1b/R1c/R3b/R4b/R4c/R6b tracked stop, cgroup subtree, fence tokens, and rollback

- Close R1d/R3c/R4d recovery journal, unused field, and Cortex stop quiescence

- Close R1e pre-journal signal windows and write-ahead account/dir state

- Close R1f pending vs confirmed account ownership

- Preserve plus in APK download filename


### Chores

- Refresh unreleased changelog

- Merge v2.3.0 back to feature/main

- Record persisted history run metadata

- Record bounded temporary source selections

- Record reviewed temporary context and image content (#140)

- Fold approved prism fab6dfe recovery preflight fix onto backend13 cohort

- Prepare v2.4.0

- Merge v2.3.0 back to development

- Integrate reviewed Cortex v2.4.0

- Include development integration for v2.4.0

- Release v2.4.0


### Documentation

- Record reviewed child runs and shared approvals

- Record internal Prism authentication removal

- Record staged Prism service infrastructure

- Normalize generated ending

- Document host resource budget, fallback ladder, and rollback


### Features

- Apply bounded selections to temporary uploads

- Add normalized 200-site source catalog and cached configuration (#126)

- Route research by subject, purpose, language, coverage, budget, and evidence stages (#127)

- Add shared limits, per-host politeness, Retry-After cooldown, and clean stop (#128)

- Add OpenAlex adapter and metadata-vs-read evidence service (#129)

- Add Reddit OAuth adapter and Thai community-source rules (#130)

- Add remote CLI sessions, SSE command/event streams, approvals, and cancel (#132)

- Emit session_id and output_id in first SSE stage event (#134)

- Add child run and action approval lifecycle

- Relay typed local tool requests and results

- Bind approvals to pending chat output actions

- Bind and meter provider child runs

- Add gated Bonsai model profiles and Prism adapter

- Supervise serialized Bonsai runtime transitions

- Route T1 image inputs through T0 vision prepass

- Integrate reviewed child runs and action decisions

- Consume selected temporary sources per turn

- Stage systemd service units launcher and supervisor control

- Stage the managed Prism infrastructure service (#138)

- Serve owner-scoped temporary image bytes

- Integrate grouped memory pagination cohort onto prism base

- Integrate Prism, APK delivery and temporary sources (#140)


### Tests

- Isolate cache integration tests to CORTEX_TEST_REDIS_URL (#133)

- Cover bound child cancellation lifecycle

- Stabilize bound child cancellation fixture

- Use loopback peer in LAN fixture

- Assert rejected child authority has no effect

- Use Cortex context for Bonsai matrix

- Defer quality failures through matrix

- Assert profile persistence rows precisely

- Accept normalized synthetic view file args

- Stage Bonsai cancellation and Whisper transitions

- Require active T1 for queued cancellation case

- Preload T0 before Official queue regression

- Guard whisper transition GPU evaluation

- Observe whisper transition while inflight

- Prepare isolated Prism auth smoke

- Isolate Prism auth smoke from Ollama

- Initialize configs directly in fixtures

- Cover public T1 Prism parity paths

- Verify T1 profile inheritance and input bounds

- Pass config to legacy continuation fixture

- Cover restored run token totals

- Cover selection count boundaries

- Strengthen scheduler blocking and T0 absent-unit provider fixtures (#138)

- Expect success status for streamed chat fixture

- Fold approved prism d7f9139 fixture fixes onto backend13 cohort

- Avoid Debug bounds in APK Prism outcomes


### merge

- Accept tested Bonsai T1 runtime and managed authentication

- Verify public Bonsai T1 contracts (#138)

- Review history run metadata on accepted backend base

- Restore persisted run metadata in chat history (#119)

- Restrict temporary file context to approved source selections (#136)


### style

- Format scoped temporary miss mapping


## v2.3.0 - 2026-11-16


### Bug Fixes

- Continue with a raw ChatML prompt so the model extends the prefix (#125)


### Chores

- Merge v2.2.0 back to release/v2.2.0

- Merge v2.2.0 back to development

- Merge v2.2.0 back to feature/main

- Update for #125

- Prepare development for v2.3.0

- Prepare v2.3.0

- Release v2.3.0


### Features

- Capture genuine answer token alternatives (#123)

- Merge #123

- Store relational output traces and scoped reads (#124)

- Merge #124

- Continue a saved answer from a recorded alternative (#125)

- Merge #125


## v2.2.0 - 2026-11-14


### Chores

- Merge v2.1.3 back to development

- Merge v2.1.3 back to feature/main

- Prepare development for v2.2.0

- Prepare v2.2.0

- Release v2.2.0


### Features

- Memory overview service for a readable memory screen (#121)

- Merge memory overview service (#121)

- Delete one memory from the memory detail (#122)

- Merge delete one memory route (#122)


## v2.1.3 - 2026-11-12


### Bug Fixes

- Use stable source checks across locales (#120)

- Merge stable source checks (#120)


### Chores

- Merge v2.1.2 back to development

- Merge v2.1.2 back to feature/main

- Prepare v2.1.3

- Release v2.1.3

- Promote v2.1.3


## v2.1.2 - 2026-11-12


### Bug Fixes

- Require explicit operator mode for repair writes (#118)

- Merge repair write guard (#118)

- Install verified prepared binary before restart (#120)

- Merge prepared artifact installation (#120)


### Chores

- Merge v2.1.1 back to release/v2.1.1

- Merge v2.1.1 back to development

- Merge v2.1.1 back to feature/main

- Add safe exchange repair command (#118)

- Merge exchange repair command (#118)

- Prepare v2.1.2

- Release v2.1.2

- Promote v2.1.2


### Tests

- Verify repair credentials and API fields (#118)

- Merge repair contract verification (#118)


## v2.1.1 - 2026-11-11


### Bug Fixes

- Use canonical memory context ids (#117)

- Merge canonical graph context ids (#117)


### Chores

- Merge v2.1.0 back to release/v2.1.0

- Merge v2.1.0 back to development

- Merge v2.1.0 back to feature/main

- Prepare v2.1.1

- Merge v2.1.1 preparation

- Prepare development for v2.1.1

- Release v2.1.1


## v2.1.0 - 2026-11-11


### Chores

- Merge v2.0.0 back to release/v2.0.0

- Merge v2.0.0 back to development

- Merge v2.0.0 back to feature/main

- Prepare v2.1.0

- Merge v2.1.0 preparation

- Prepare development for v2.1.0

- Release v2.1.0


### Features

- Title exchanges and link chats (#117)

- Merge exchange titles and chat links (#117)


## v2.0.0 - 2026-11-11


### Bug Fixes

- Measurement-image (#70)

- Context-reserves (#71)

- Expected-time-first-event (#91)

- Admin-event-user (#113)

- Restore-authorized-prompt-guard (#115)

- Preserve-temporary-images-for-vision (#116)


### Chores

- Merge v1.0.0 back to release

- Merge v1.0.0 back to development

- Merge v1.0.0 back to feature/main

- Add Rust project skeleton (#65)

- Merge #65 add Rust project skeleton

- Add response structure and process numbers (#66)

- Merge #66 add response structure and process numbers

- Merge #99 redis-foundation

- Merge #92 postgres-storage

- Merge #101 run-records

- Merge #102 app-user-attribution

- Merge #67 usage-balancer

- Merge #70 ollama-driver

- Merge #70 measurement-image

- Merge #71 input-token-guard

- Merge #71 context-reserves

- Merge #69 user-usage

- Merge #82 fixed-stages

- Merge #83 context-assembly

- Merge #84 security-shield

- Merge #86 native-sse-events

- Merge #87 redis-event-journal

- Merge #97 atomic-chat-inputs

- Merge #93 history-storage-cache

- Merge #94 scoped-history-routes

- Merge #95 exchange-memory-save

- Merge #72 key-free-search-adapters

- Merge #73 bounded-page-reader

- Merge #74 fast-web-gather

- Merge #75 bounded-query-rewrite

- Merge #76 bounded-web-traversal

- Merge #77 scoped-memory-recall

- Merge #78 document-extraction

- Merge #98 redis-temporary-chats

- Merge #88 bounded-thinking

- Merge #89 private-standard-logs

- Merge #90 run-evidence-retention

- Merge #91 scoped-telemetry

- Merge #96 scoped-memory-graph

- Merge #81 file-proxy

- Merge #97 chat-runtime

- Merge #87 #88 reconnect-cancel-stop-thinking

- Merge #100 chat-delete

- Merge #104 persona-routes

- Merge #102 a2a-chat-inputs

- Merge #105 personas-in-context

- Merge #99 redis-down-consumers

- Merge #103 user-isolation

- Merge #91 expected-time-first-event

- Merge #79 audio-transcription-and-vision-images

- Merge #80 file-worker-job-locations

- Merge #113 admin-event-user

- Merge #68 refresh loyalty weights from read-only sources

- Merge #84 use the approved ungated ONNX injection classifier

- Merge #85 select the measured plain context default

- Merge #106 prepare the Rust production runtime and service scripts

- Prepare v2.0.0 (#106)

- Merge #106 v2.0.0 preparation

- Merge #115 restore-authorized-prompt-guard

- Merge #116 preserve-temporary-images-for-vision

- Prepare development for v2.0.0

- Finalize v2.0.0 changelog

- Release v2.0.0


### Features

- Redis-foundation (#99)

- Postgres-storage (#92)

- Run-records (#101)

- App-user-attribution (#102)

- Usage-balancer (#67)

- Ollama-driver (#70)

- Input-token-guard (#71)

- User-usage (#69)

- Fixed-stages (#82)

- Context-assembly (#83)

- Security-shield (#84)

- Native-sse-events (#86)

- Redis-event-journal (#87)

- Atomic-chat-inputs (#97)

- History-storage-cache (#93)

- Scoped-history-routes (#94)

- Exchange-memory-save (#95)

- Key-free-search-adapters (#72)

- Bounded-page-reader (#73)

- Fast-web-gather (#74)

- Bounded-query-rewrite (#75)

- Bounded-web-traversal (#76)

- Scoped-memory-recall (#77)

- Document-extraction (#78)

- Redis-temporary-chats (#98)

- Bounded-thinking (#88)

- Private-standard-logs (#89)

- Run-evidence-retention (#90)

- Scoped-telemetry (#91)

- Scoped-memory-graph (#96)

- File-proxy (#81)

- Chat-runtime (#97)

- Reconnect-cancel-stop-thinking (#87, #88)

- Chat-delete (#100)

- Persona-routes (#104)

- A2a-chat-inputs (#102)

- Personas-in-context (#105)

- Audio-transcription-and-vision-images (#79)

- File-worker-job-locations (#80)

- Refresh loyalty weights from read-only sources (#68)

- Use the approved ungated ONNX injection classifier (#84)

- Select the measured plain context default (#85)

- Prepare the Rust production runtime and service scripts (#106)


### Tests

- Redis-down-consumers (#99)

- User-isolation (#103)


### wip

- Audio transcription and images to vision model (#79)


## v1.0.0 - 2026-11-09


### Bug Fixes

- Honor prompt normalization controls

- Refine retrieval and execution settings

- Stop running DB migrations automatically on API startup

- Scope Hippocampus reads/writes to the real authenticated user

- IDOR in ConversationRepository mutations + id-collision crash

- Thread tenant_id through ExecutionPlan into Hippocampus calls

- Stop lazy-adoption from resurrecting deleted conversations

- Rebuild memory-graph labels for generic conversation-turn titles

- Turn conversation tags into cluster nodes instead of dropping them

- Filter the meaningless general:general topic tag from the graph


### Chores

- Prepare v1.0.0 (#64)

- Consolidate v1.0.0

- Prepare development for v1.0.0

- Release v1.0.0


### Features

- Enforce local text and vision roles

- Support skip_security flag for internal services

- Conversation CRUD, PDF/DOCX attachment ingestion, web search fix

- Add tenant-scoped memory-graph endpoint

- Actually forget a conversation's memories in Hippocampus on delete

- Link conversation attachments to their turn and tag them for the graph

- Fetch a pasted URL directly instead of searching for it


### merge

- Local Ollama routing policy

- Prompt normalization controls


## v0.1.2 - 2026-08-22


### Bug Fixes

- Run local Whisper transcription on CUDA


### Chores

- Prepare v0.1.2


### release

- Merge v0.1.2 GPU local inference fix

- Promote v0.1.2


## v0.1.1 - 2026-08-22


### Bug Fixes

- Implement instant 2-layer SecurityShield evaluation and instant Proxy Passthrough for memory and tasks

- Remove claude from sidecars and drivers, use agy and codex as active CLI sidecars

- Resolve deadline latency budget exhaustion in executor step fallback and ensure SecurityShield direct return

- Restore verifiable security and tier contracts

- Curate ordered tier cascades


### Chores

- Prepare v0.1.1


### Documentation

- Update changelog for runtime contract fix

- Update changelog for telemetry audit

- Update changelog for curated tier catalog


### Features

- Implement execution trace logging with auto-rotation in DAL

- Implement granular error taxonomy across drivers and pipeline

- Formalize opt-in capability contract with false defaults

- Implement tenant namespace isolation in HippocampusClient

- Implement plane-slim Task Management integration & PlaneClient

- Implement application tenant isolation boundaries and tenant_id schema

- Implement max_provider_candidates flag, smart fallbacks, dynamic test seed and visual test runner enhancements

- Implement issues #46-#50 (provider cooldown, ollama tier 0 fallback, security shield fix, document ingestion & plane-slim dynamic DB lifecycle)

- Implement issues #51-#55 (passthrough proxy, 2-layer security shield, real PDF/Whisper ingestion, hybrid tag extractor & multi-task loop)

- Replace placeholders with real multi-paragraph PDF and real spoken Portuguese WAV audio file via gTTS and pypdf

- Download external public audio sample from Wikimedia Commons and ingest both audio files in test runner

- Update all Tier preset policies (Tiers 0-5) to 180s max_latency_seconds budget

- Add structured execution audit fields


### Refactoring

- Restructure Cortex to align with standard project architecture (lib/domain & lib/dal)


### Tests

- Enhance test_tiers.py with capabilities, Hippocampus, plane-slim and security tests

- Update API HTTP client timeout to 180s (3 minutes)


### merge

- Integrate runtime contract fix (#57)

- Integrate structured telemetry audit (#37)

- Integrate curated tier catalog (#58)

- Promote curated runtime fixes to development

- Promote development to release main

- Release v0.1.1


### security

- Implement context-aware SecurityShield & prompt injection guardrail


## v0.1.0 - 2026-08-22


### Bug Fixes

- Give the critic step the original draft, not just the refined answer (wilsonborba/cortex#19)

- Align HippocampusClient with the real hippocampus contract

- Move cortex API off port 8000 to avoid conflict with kgcb-api

- Correct ROOT_DIR path in uninstall.sh after move to scripts/

- Untrack docs/ directory per AI_AGENT_Working_Rules section 9 and consolidate in documentation/

- Make startup model discovery non-blocking and improve service manager fallback

- Make external CLI binaries explicit and portable

- Make docker judge variants opt-in

- Align default judge models and codex catalog with supported CLI flags (#33)


### Chores

- Initial project scaffolding

- Release v0.1.0


### Documentation

- Add README describing project intent and tier architecture

- Comprehensive production README, service help enhancements, and verification

- Add dedicated documentation directory, provider guides, external tools setup, and multilingual scalar switcher

- Generate CHANGELOG.md for v0.1.0 via git-cliff

- Update CHANGELOG.md for v0.1.0

- Update changelog for scalar /docs route

- Update changelog for multilingual scalar specs

- Update changelog for tier 0-5 eligibility expansion

- Update release notes for routing quality improvements

- Update release notes for routing follow-ups

- Update release notes for deploy-safe cli mapping


### Features

- Project scaffolding, dependency management and core settings (wilsonborba/cortex#1)

- Structured logging and real-time WebSocket log streaming (wilsonborba/cortex#2)

- Data Access Layer (DAL), SQLAlchemy models, Alembic migrations & test safety guardrail (wilsonborba/cortex#3)

- Model Registry, provider auto-discovery and access status management (wilsonborba/cortex#4)

- Real-time quota and token availability tracker with sliding window budget (wilsonborba/cortex#5)

- Real-time web search and content scraping (DuckDuckGo/SearXNG + Trafilatura/Crawl4AI) (wilsonborba/cortex#6)

- Hippocampus client adapter for semantic memory and S3 document context (wilsonborba/cortex#7)

- Routing engine, tier envelopes (T0-T5), dynamic scoring and manual pinning (wilsonborba/cortex#8)

- Multi-model execution engine and asynchronous telemetry logging (wilsonborba/cortex#9)

- Native FastAPI REST API with Ports & Adapters presentation layer (wilsonborba/cortex#10)

- OpenAI-compatible API facade (/v1/chat/completions + SSE streaming) (wilsonborba/cortex#11)

- Unified Typer CLI with full parity to the REST API (wilsonborba/cortex#12)

- Close the quota-cooldown loop with a real live-probe re-sync (wilsonborba/cortex#13)

- TOON encoder and extensible internal context-format registry (wilsonborba/cortex#14)

- Per-model context-format preference (auto + pin) with telemetry-driven evaluation (wilsonborba/cortex#15)

- Wire 3-layer context-format resolution (auto -> pin -> force) into the Executor (wilsonborba/cortex#16)

- CLI/API exposure for context-format preference (pin, force, inspect) (wilsonborba/cortex#17)

- Critic-driven revision loop with a bounded, structured verdict (wilsonborba/cortex#20)

- Add free-tier OpenAI-compatible provider adapters

- Add install/uninstall scripts for the API service

- Sanitize invisible Unicode from provider responses

- Accept audio/image attachments (local Whisper + Ollama vision)

- Understand video via async job (ffmpeg extract + Whisper + vision)

- Add hardware capability detection and auto profile evaluation

- Implement robust cross-platform installer, service manager, and clean uninstaller

- Add interactive Scalar endpoint and comprehensive multilingual API reference (EN, PT, TH)

- Add profile awareness, capability introspection, and graceful degradation for optional features

- Add interactive profile selection, smart port detection with reuse, and runtime capability summary

- Map /docs route directly to Scalar interactive documentation

- Add interactive multilingual language switcher and localized openapi specs for Scalar

- Enable full tier 0-5 eligibility across cloud and local providers

- Improve tier quality controls and prompt normalization

- Expose quality controls and improve retrieval heuristics

- Align installer judges and catalog provenance

- Persist task bank and benchmark all eligible models

- Implement static tier catalog, configurable timeouts, terminal fallback and web references


### Refactoring

- Use generic custom judge command lists


### merge

- Feat: project scaffolding, dependency management and core settings (#1)

- Feat: structured logging and real-time WebSocket log streaming (#2)

- Feat: Data Access Layer (DAL), SQLAlchemy models, Alembic migrations & test safety guardrail (#3)

- Feat: Model Registry, provider auto-discovery and access status management (#4)

- Feat: real-time quota and token availability tracker with sliding window budget (#5)

- Feat: real-time web search and content scraping (DuckDuckGo/SearXNG + Trafilatura/Crawl4AI) (#6)

- Feat: Hippocampus client adapter for semantic memory and S3 document context (#7)

- Feat: routing engine, tier envelopes (T0-T5), dynamic scoring and manual pinning (#8)

- Feat: multi-model execution engine and asynchronous telemetry logging (#9)

- Feat: native FastAPI REST API with Ports & Adapters presentation layer (#10)

- Feat: OpenAI-compatible API facade (/v1/chat/completions + SSE streaming) (#11)

- Feat: unified Typer CLI with full parity to the REST API (#12)

- Feat: close the quota-cooldown loop with a real live-probe re-sync (#13)

- Feat: TOON encoder and extensible internal context-format registry (#14)

- Feat: per-model context-format preference (auto + pin) with telemetry-driven evaluation (#15)

- Feat: wire 3-layer context-format resolution (auto -> pin -> force) into the Executor (#16)

- Feat: CLI/API exposure for context-format preference (pin, force, inspect) (#17)

- Fix: give the critic step the original draft, not just the refined answer (#19)

- Feat: critic-driven revision loop with a bounded, structured verdict (#20)

- Feat: free-tier provider adapters + install/uninstall scripts (#21)

- Fix cortex uninstall.sh path after scripts/ move

- Incorporate hardware detection and profiles into release/main

- Incorporate robust installer, service lifecycle, and clean uninstaller into release/main

- Incorporate Scalar documentation and multilingual API references into release/main

- Incorporate production README and complete verification into release/main

- Incorporate runtime profile awareness and graceful capability degradation into release/main

- Incorporate interactive profile selection, smart port detection, and capability reporting into release/main

- Incorporate documentation directory and multilingual scalar navigation into release/main

- Issue #24 routing quality improvements into release/main

- Issues #25 #26 #27 routing follow-ups into release/main

- Issues #28 #29 deploy-safe cli mapping into release/main

- Align calibration install flow into release/main

- Finalize calibration install flow in release/main

- Finalize generic judge command lists in release/main

- Issues #33 #34 #35 full calibration sweep into release/main


