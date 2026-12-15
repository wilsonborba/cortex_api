# Cortex API

Rust API for Cortex. The gateway owns authentication and supplies the user identity.
The API uses PostgreSQL for chat relations, Valkey for active text and scheduling,
Hippocampus for memory and files, and CouchDB for run records and versioned Remote event payloads. Ollama runs locally.

Debian document extraction requires `antiword catdoc pandoc python3-xlrd python3-openpyxl bubblewrap util-linux coreutils` on each local extraction host.

## Run

Private credentials belong in `.env`. Non-secret settings belong in
`src/core/config.rs`. Development model files belong under the ignored `models/`
directory; the production Prism runtime and Bonsai weights are supplied as
explicit verified installer inputs and are not stored in the repository.

- `cargo run`: development listener and test stores.
- `cargo run -- --production`: port 8003, production stores and Hippo port 8001.
- `cargo run --bin migrate -- test`: explicit test database migrations.
- `cargo run --bin migrate -- cortex`: explicit production Cortex migrations.
- `./scripts/install.sh --prepare`: locked release build, staged binaries and units.
  Builds into `var/build-target` unless `CARGO_TARGET_DIR` is set to another
  non-deployed directory, leaving `target/release/` untouched until activation.
  Run this step in the production checkout.
  When `CORTEX_BONSAI_ENABLED=true`, also set `CORTEX_PRISM_RUNTIME_SOURCE` to
  the pinned, extracted Prism runtime bundle and `CORTEX_BONSAI_MODEL_SOURCE`
  to the directory containing the two pinned model files. The runtime file list,
  symlink targets, lengths and SHA-256 values are recorded in
  `deploy/prism/runtime-manifest.json`; invalid or incomplete bundles fail closed.
- `./scripts/install.sh --check`: verify staged artifact hashes and source files.
- `./scripts/install.sh --activate [--placement-only]`: administrator step.
  Installs the staged binaries before restart, then verifies each running
  executable hash. With `--placement-only`, places files and installs
  `/etc/prism/gpu-validation-hold` plus `80-gpu-validation-hold.conf` so
  `prism.service` stays blocked from starting GPU workloads until Root runs
  `./scripts/install.sh --release-gpu-gate`. Prior `target/release/cortex-api`,
  unit files/symlinks, enabled/masked/active state, and held Prism rollback
  state are restored (and newly created artifacts/links removed) if activation,
  signals, or verification fails; incomplete rollbacks preserve recovery state.
  Missing, changed or stale prepared artifacts are rejected before service changes.
  Run only in the coordinated deployment window.
- `./scripts/install.sh --release-gpu-gate`: administrator step. Verifies empty
  `prism.service` cgroup/quiescence and removes the placement GPU hold drop-in.
- `./scripts/uninstall.sh`: administrator step. Stops and removes only
  `cortex-api.service` and `prism.service` registrations; `/opt/prism/`,
  `/var/lib/prism/models/bonsai/`, `/etc/prism/`, and backups remain intact.

Installation never migrates a database. Back up Hippo and stop both legacy APIs
before its schema migration. The original annotated `v1.0.0` tag stays available
for rollback. A database restore is required before starting Hippo v1 again.

## Checks

Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`.
Ignored tests need explicit local dependencies or the approved MSI GPU window.
They use test stores. Cache integration tests read only `CORTEX_TEST_REDIS_URL`
(set to a separate test cache index or a local throwaway Valkey via
`scripts/setup-test-valkey.sh`, never `CORTEX_REDIS_URL`) and skip when unset.
Local reports and benchmark data stay under ignored `docs/`.

The shield uses deterministic EN/PT/TH rules and the publisher ProtectAI
`deberta-v3-base-prompt-injection-v2` ONNX model on CPU. Its Apache-2.0 model
is English-focused, and the publisher project is archived. No multilingual or
jailbreak detection guarantee is made. Missing model files fail closed.

## OpenRouter models

The authenticated chat route accepts an explicit OpenRouter selection with
`x-cortex-provider: openrouter`, `x-cortex-provider-model: <provider/model>` and
`x-cortex-provider-key: <BYOK key>`. All three headers must occur exactly once.
Temporary OpenRouter turns are rejected before generation. Credentials remain request-scoped; callers must supply them again for a later
turn. The API accepts no caller-selected provider endpoint. Apply migration 23
before starting this version.

`GET /models?provider=openrouter` returns current advertised capabilities, usable
Cortex limits and upstream limits. The OpenRouter context cap is 32768 tokens,
independent of the 8192-token local allocation; the provider window and remaining
per-agent budget can reduce it. The existing output reserve still applies. External models use the normal Cortex
conversation and approval ledger without starting a local GPU model. Unsupported
tool/image features are not sent. Private provider reasoning is never public
activity; bounded provider-only continuation stays in memory for the active turn.

Run metadata reports measured provider USD cost when available. Unknown and
partially reported cost remain explicit, and the displayed sum covers the model
calls in those output records. A provider output limit returns incomplete outcome
1076 while preserving partial public text and measured usage/cost; unfinished
tool arguments do not dispatch.

## History compaction

Permanent chats can reuse a lossy summary of older public inputs and final
answers. Under cache/history pressure, one bounded model call processes an
ordered prefix of whole exchanges, keeping the newest four exchanges raw.
A checkpoint covers only its exact immutable source prefix; continuation
requests exclude their source answer and all later content. Raw history is
never replaced or deleted by compaction.

Migration 24 declares the summary schema and relational ownership/source
references before the private Couch payload is written. Failed writes use the
existing cleanup reservation; deleting a chat queues its summary documents.
Temporary chats do not create these checkpoints. Private thinking is excluded
from compaction input and generated summary tokens are not public answer tokens.

Compaction calls use the selected model, its context/output limits and remaining
agent budget. The main answer keeps a protected reservation. At most 32 whole
exchanges enter one call, and at most one call runs per turn; large histories can
remain partially uncovered. An oversized source, incomplete generation or
unavailable store leaves original records intact and produces a coverage notice.
The client distinguishes raw, summarized and omitted turns. All measured calls
and provider costs are included in normal run accounting.

## Optional Bonsai profiles

Bonsai 2.5 T1 is disabled by default. To enable it, set the service-only
`CORTEX_BONSAI_ENABLED=true`; clients cannot choose a runtime endpoint or model
file. The API starts one owned Prism `llama-server` on loopback when a T1 chat
needs it, stops it according to `ollama_keep_alive` (`0`/`0s` unloads
immediately after the response, positive durations such as `2m` unload after
idle, `-1`/`forever` keeps it loaded until T0/Whisper/stop), and stops it
before local T0 inference or Whisper uses the GPU.
Omitted model selection defaults to the evaluated AtomicChat uncensored profile;
the official profile remains selectable. Both profiles use text-only native
calls. On T1 image requests, one bounded call through the existing T0 vision
route adds a description before context assembly; every T1 call receives no
image payload. T0 image requests keep their existing route.

The production installer receives the verified runtime bundle and both pinned
model files as explicit inputs before T1 is enabled. Their destinations are the
versioned `/opt/prism/releases/` runtime (with `/opt/prism/current` as the stable
alias), `/var/lib/prism/models/bonsai/` for model weights, and `/etc/prism/` for
the pinned manifests. The service binds only to `127.0.0.1:29100`; no Prism API
key is configured. `--prepare` and `--check` only stage and verify files; they do
not install system users, change host paths, start the service, or load a model.

The accepted model pins are:

| Path | SHA-256 |
| --- | --- |
| `bonsai25-atomicchat-uncensored-PTQ1_0.gguf` | `f6b5f856c3981ff5ba1db1ce13cdf1ca85f2f701d26ce287e03983b659b681b4` |
| `bonsai25-official-PTQ1_0-mtp.gguf` | `e0fc5f3d47b9c926d52677d303b19df356a2376614b3e1cb9973865fc04ca431` |

The official profile uses the measured MTP export. The loader checks each
artifact hash before spawning the single fixed Prism command. Unknown profile
IDs, mismatched artifacts, failed readiness checks, and disabled T1 selection
fail closed. The accepted runtime server hash and complete bundled dependency
inventory are pinned in `deploy/prism/runtime-manifest.json`.

Host resource and evaluation limits (RTX 4070 Laptop 8 GB, 16 GB host RAM):

- Production `prism-launch` fixes two 8192-context profiles (`--cache-type-k q8_0`
  and `--cache-type-v q8_0`): `bonsai25-uncensored` and `bonsai25-official`
  (MTP). Official non-MTP and `4096` context are not selectable production
  variants, and smaller per-request `context_tokens` inputs do not change the
  fixed server allocation.
- Measured 8192 context (`q8_0` KV) peak VRAM used in retained benchmarks:
  `6154 MiB` (`1780 MiB` free) for `bonsai25-uncensored` and non-MTP
  `bonsai25-official`; `6924 MiB` (`1010 MiB` free) for MTP `bonsai25-official`.
- The `>= 7600 MiB` free VRAM and `>= 4 GiB` `MemAvailable` guards in
  `src/dal/remote/prism_supervisor.rs` (`evaluation_resources_ok`) apply only
  to the ignored real-model GPU evaluation tests, not automatic production
  launch admission.
- Because `bonsai25-official` (MTP) leaves `1010 MiB` VRAM headroom at 8192
  context, the immediate selectable mitigation under VRAM pressure is switching
  to `bonsai25-uncensored` (`6154 MiB` peak measured). Non-MTP Official
  (`6154 MiB` measured) or `4096` context (`6014 MiB` measured) would require a
  separately reviewed launcher update and separate bounded evaluation. Never
  infer fit or speed from model file sizes alone.

Plain labelled context is the default selected by the fixed real-model experiment.
JSON and TOON remain configurable for model context. Service traffic stays JSON.


## Remote event storage

PostgreSQL owns the ordered event, session and command relationships, document ID, schema name and schema version. The normalized schema tables declare each permitted payload field, type, nullability and required status. The API validates incoming events and checks the published field definitions before publishing a document. The separate CouchDB database `cortex_remote_payloads` holds the command catalog, command result and progress details. Remote files use FSM references.

Migration 17 records the remote prompt source. Migration 18 installs the document references, schema definitions and cleanup queue. With the old writer stopped, run the explicit migrator with `cortex --prepare` to copy and read back every legacy payload while preserving its original columns. Running `migrate cortex` rechecks equality and applies migration 19. Use `test` for the isolated database pair. Existing migration files remain in the ledger for upgrades.

Replay enforces session ownership and resolves only the documents referenced by the selected events. The cleanup queue retains failed-write reservations and follows event deletion on session expiry or unregister. Existing run-record validation and FSM retention are independent.

### CLI prompt attachments

The CLI command stream retains the ordered `file_ids` and can include `attachments` with `file_id`, `name`, `content_type` and `size_bytes`. These optional display fields come from the file's Hippocampus graph in the authenticated user's Cortex scope. The same fields are available under `input_attachments` in saved chat history. Missing metadata leaves the original association intact. File contents continue to use the authenticated `GET /files/{file_id}/content?app_id=cortex` route.

### Accepted temporary output recovery and cleanup

Trusted callers use the existing authenticated user identity and explicit app scope:

- `GET /temporary/chats/{session_id}/outputs/{output_id}?app_id=annotations` reads an already accepted output. The envelope contains `temporary`, `app_id`, IDs, model, status, public text, timestamps and sources; it excludes the private input, thinking and file payloads. It cannot start a model.
- `DELETE /temporary/chats/{session_id}?app_id=annotations` removes that scoped temporary context immediately and signals any live output controls. Missing, expired, foreign-owner and foreign-app records return 404. Repeated cleanup treats 404 as already absent; a late completion cannot recreate the record.
- `DELETE /temporary/files/{file_id}?app_id=annotations` removes a separately uploaded temporary copy. Callers clean only copies they created after chat cleanup; originals and permanent files are untouched. File records have independent expiry and are not removed implicitly with a chat.

These routes return `Cache-Control: no-store`. Reads, completions and deletes do not extend the original temporary TTL (3600 seconds); an accepted next input retains the existing renewal behavior. Persist accepted IDs from the `stage` SSE event with `stage=accept,status=started` before recovery. An interrupted or ambiguous start without those IDs must not be executed automatically again. Existing cancellation remains `PATCH /chats/{session_id}/outputs/{output_id}` with `{"status":"cancelled"}`; terminal conflicts require reading the existing result. Temporary processing does not enter permanent conversation history or global memory, and temporary OpenRouter calls remain explicitly unsupported before generation.

## Saved public work

Permanent chats use the existing history setting to retain redacted public tool
proposals and observed executor results, including actual diff hunks and command
output. PostgreSQL migration26 registers `public_work` v1 and stores structural
references/approval facts; immutable content uses the existing private CouchDB
payload store. Apply the migration before starting the new writer. Temporary
chats keep their existing cache-only behavior.

`GET /chats/{session}/outputs/{output}/work?app_id=cortex&after=0&after_actions=0&limit=32`
is an owner/app-scoped, finite, view-only replay; follow both returned cursors.
JSON and finite SSE share the sanitized payload and `Cache-Control: no-store`.
Reading never dispatches tools or attaches an executor. Each serialized page is
bounded to96KiB; long individual results show explicit UTF-8 omission boundaries.
Known credentials, sensitive file contents and terminal control strings are
withheld before storage and replay. Provider reasoning is excluded.

Approval, claim, observed result and delivery acknowledgement are distinct facts.
Missing duration/results are labeled unavailable. Validated same-owner/app child
links preserve failed child status and recorded results after executor expiry;
traversal has depth/count/cycle guards. Legacy links/results are never inferred
from text or timestamps. Deleting permanent history cascades these references
and uses the existing durable private-document cleanup queue.
