# Quality Factory (`examples/quality`)

A runnable **Quality Factory** example on `ekip`: an always-on, zero-token script steward that tracks revision-pinned obligations across gated spaces, re-wakes workers that stop early, enforces kernel-signed independent validation and immutable repro-test hashes, and dissolves back to zero sessions when work settles.

## Run the Live Local Trial (Zero Model Tokens)

Requires a built `ekip` binary (`cargo build --locked`):

```sh
python3 examples/quality/trial.py
```

`trial.py` creates a fresh disposable swarm with a real `ekip serve` node, runs `steward.py` as a sealed native script body, gates `claims` with `gate_check.py`, and verifies live:
1. An agent that ends unarmed early is automatically re-woken by the 0-token steward until settled.
2. Self-validation forgery (lying inside the JSON body) is blocked via the kernel's Ed25519-signed writer `by`.
3. A fix that mutates `repro_test` is rejected via the steward's SHA-256 Vault TCB hash check on admitted events.
4. A real `SIGKILL` (`kill -9`) on `ekip serve` mid-flight recovers cleanly on restart with zero duplicate fixes.
5. Once obligations settle, the swarm scales back to 0 active sessions (`Status: QUIET`).

## Unit & Git-History Sensor Tests (Zero Model Tokens)

```sh
python3 -m unittest examples/quality/test_quality.py -v
cargo test --locked --test active_cap_and_sleep
python3 examples/quality/steward.py recurring-fixes --repo . --window-days 30 --threshold 3
```

## Layout
- `steward.py` — Live sealed `ekip` script agent (reads opening JSON on stdin, talks to MCP, emits dispatches, arms deadline timers only while work is in flight) + offline reducer & `recurring-fixes` sensor.
- `gate_check.py` — Sealed kernel gate check (`ekip check` / `ekip gate`) that executes inline repro tests against buggy/fixed code and stamps passing events `origin == "admitted"`.
- `trial.py` & `standin_worker.py` — Real disposable-node end-to-end trial with inert stand-ins.
- `starter.md` — Minimal orchestrator seed.
- `personas/*.md` — Optional flat pull-on-demand persona prompt library.
- `motifs/*.md` — Quality-specific dynamic topology motifs complementing `ekip/starter/topologies.md`.
- `states/*.json` — Example living saved-user-state files with `learned[]` memory.
- `skills/*/SKILL.md`, `verify-claim.sh`, `verify-harness.sh`, `render-map.py` — Spoiler-free verification skills, external Rust claim/harness verifiers, and 2D Verification Map renderer.
