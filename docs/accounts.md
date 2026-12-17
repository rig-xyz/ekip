# Accounts and sealed sessions

Choose where the agent runs before choosing how to sign in. Open agents can use your own files, environment, connectors and CLI sign-ins. Use them in a project you trust. Sealed agents on macOS have a separate home. A provider may bill API calls separately from a subscription.

## Open swarms

Install one CLI, then follow its row. If the CLI already works, skip the sign-in step. For Claude Code or Codex, install Node.js 22+ and npm. One `ekip harness install` installs both adapters.

| CLI | Sign in when needed | Set up ACP | Start a new open swarm |
| --- | --- | --- | --- |
| [Claude Code](https://code.claude.com/docs/en/cli-reference) | `claude auth login` | `ekip harness install` | `ekip up --orchestrator claude` |
| [Codex](https://developers.openai.com/codex/auth/) | `codex login` | `ekip harness install` | `ekip up --orchestrator codex` |
| [Antigravity](https://antigravity.google/docs/ide/extensions/acp/) | `ekip login agy` runs `agy acp --login` | Included | `ekip up --orchestrator agy` |
| [OpenCode](https://opencode.ai/docs/cli/acp/) | `opencode auth login` | `ekip harness install opencode` | `ekip up --orchestrator opencode` |

The provider controls eligibility, billing and renewal. Some providers need an API key. Check for environment overrides if the wrong account is billed. Never post credentials to a swarm.

**If you see “signed out”** in v0.1.0, check the CLI directly. For example, use `codex login status` or `claude auth status`. That version checks for saved credentials in ekip and can miss a perfectly good CLI sign-in. Sign in again through the CLI if needed, then wake the agent.

## Reading sign-in status in 0.2.0

For health checks, treat `inspect` → `harnesses[].logged_in` as three states. True means a credential is kept, false means a sign-in problem was observed or a required secret is missing, and null means unknown. In Python use `h.get("logged_in") is False` and read `login` and `fix`.

## Sealed starter on macOS

From a fresh project with the selected CLI and adapter installed, choose one pair of commands. Enter the key at the hidden prompt. The default storage scope is this machine’s swarms.

| Provider | Save the key | Start |
| --- | --- | --- |
| OpenAI | `ekip login codex --api-key` | `ekip up --sealed --orchestrator codex` |
| Gemini | `ekip login agy --api-key` | `ekip up --sealed --orchestrator agy` |

Replace `--api-key` with `--from-env` to use `OPENAI_API_KEY` or `GEMINI_API_KEY` respectively. Treat any existing swarm separately. Check its configured bodies before resuming.

The network proxy allows connections to selected hosts. It cannot add credentials inside an encrypted tunnel. The model proxy handles inference requests itself. For the two starter configurations above, each session gets a substitute and the node supplies the real key upstream. The agent can still spend the allowed budget. Only model proxy calls count toward `ekip ceiling`.

- **Codex import.** `ekip login codex --codex-main-sign-in` copies the local Codex sign-in into storage. Sessions using that route receive a readable copy including a refresh token. It can authorize more than inference, can go stale and bypasses the model proxy. The sealed starter prefers a saved OpenAI API key when both exist.
- **Claude token import.** `ekip login claude` accepts a setup token and tests it with a small request. Check [provider terms](https://code.claude.com/docs/en/legal-and-compliance) before using any token with a proxy.
- **Custom bodies.** A secret supplied directly through a file or environment variable is readable by the agent. Check the body configuration and file grants before running it.
