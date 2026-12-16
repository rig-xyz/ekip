# Step 6e: Unified `ekip harness`, Official ACP Registry, and Seamless Auth Routing

Branch: `step-6e-auth` (cut from `main` at `5d63cbd`, zero new Cargo dependencies).

## What Changed

### 1. Unified `ekip harness` CLI & Official ACP Registry (`ekip/src/registry.rs`, `ekip/src/main.rs`)
- Replaced `ekip tools` with **`ekip harness`** (with `ekip harnesses` as an alias):
  - `ekip harness [--json]` — inspects built-in harnesses (`claude`, `codex`, `agy`), pinned adapter state, vault credentials (never reading/printing values), model-proxy vs direct status, installed ACP Registry harnesses, and the exact next setup step.
  - `ekip harness search [query] [--json]` — fetches the public ACP Registry index (`https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`, overridable via `EKIP_ACP_REGISTRY_URL` for tests; enforces HTTPS or loopback HTTP with no embedded credentials) and filters agents by id/name/description.
  - `ekip harness install` — installs the pinned built-in adapters (`claude-agent-acp`, `codex-acp`) with `npm --ignore-scripts --save-exact`.
  - `ekip harness install <id>` — installs any official ACP Registry harness (e.g. `mistral-vibe`, `cursor`, `cline`, `amp-acp`, `opencode`) from pinned native binary archives (verifying tar/zip entries against path traversal and extracting into `<ekip-tools>/registry/<id>/<version>/dist/`, avoiding `seal::wide`'s `bin` refusal) or pinned `npx` packages (`--ignore-scripts --save-exact`).
- Unified **`--harness <name>`** on both `ekip body` and `ekip up`:
  - `--harness claude | codex | agy` uses the built-in harness recipes.
  - `--harness <id>` resolves any installed ACP Registry harness directly into a sealed `body::Spec` with `ekip-bridge` preconfigured, printing a reminder if no `--model-host` is specified yet.

### 2. Cleaner `ekip login` & Universal Model-Proxy Routing
- `ekip login claude [--from-env]` — keeps the `claude setup-token` proof flow and adds `--from-env` (`CLAUDE_CODE_OAUTH_TOKEN`).
- `ekip login codex --api-key | --from-env | --codex-main-sign-in` — adds no-echo stdin (`--api-key`) and `OPENAI_API_KEY` import (`--from-env`) while preserving explicit `--codex-main-sign-in` opt-in.
- `ekip login agy [--api-key | --from-env]` — launches `agy acp --login` interactively, or imports `GEMINI_API_KEY` via `--api-key` / `--from-env`.
- `ekip up` (`starter_up`) now routes **all** API-key/token harnesses (`claude`, `codex` with `openai`, and `agy` with `gemini`) through `tools::metered` (the model proxy), keeping zero API keys inside Seatbelt sandboxes and enabling `ekip ceiling` across all three. (`codex --codex-main-sign-in` keeps its direct tunnel.)

### 3. Generic RFC 6749 Refresh-Token Support (`ekip/src/model.rs`, `ekip/src/store.rs`, `ekip/src/node.rs`)
- Added `Store::load_secret_from` returning `(Vec<u8>, Vault)` so refreshed credentials write back atomically (`0o600`) to the originating vault (swarm or machine).
- Added `model::OAuthSecret` and `model::resolve_secret` called in `Node::model()`: plain string secrets pass through unchanged; standard RFC 6749 OAuth JSON bundles (`access_token`, `refresh_token`, `expires_at`, `token_endpoint`, optional `client_id` / `resource`) automatically refresh when within 60 seconds of expiry, rotate persisted tokens, scrub secrets from errors via `guard::cut`, and pass only the fresh bearer token to `Forward` model proxy.

## Verification
- `ekip/tests/step6e.rs`: 4 integration tests covering `ekip harness search`, `ekip harness install`, `ekip harness` / `harnesses`, unified `ekip body --harness <registry-id>`, malicious tar path-traversal rejection, RFC 6749 token refresh + vault persistence + `Forward` proxy substitution, `ekip login` flags, and universal metered routing in `ekip up --make`.
- Full `cargo test`: **452 passed, 0 failed**.
- `cargo clippy --all-targets`: **0 warnings**.
