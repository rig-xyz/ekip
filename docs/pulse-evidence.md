# Pulse: evidence

Renders from the real drawing code (`ekip/src/tui/pulse.rs`), on a synthetic swarm: a lead,
six peers that mention it, one cross-link and one reply, sessions with one failed close and one
that reported no usage, and live readings. No project or user data. Regenerate them with:

```sh
EKIP_PULSE_RENDERS=/tmp/pulse-renders cargo test --bin ekip pulse_renders
```

Colour is not in these captures; everything they show reads without it (state words, `?` for
an unknown figure, `-` for none, `›` for the selection).

## Delivered and deferred

| Design note | Delivered |
| --- | --- |
| Ctrl+L into one full-screen Pulse, Ctrl+L back from anywhere | yes |
| One top row: Agents, Topology, Events; 1/2/3, Tab, clicks; Agents first | yes |
| Esc backs out of one surface, then to chat | yes |
| No key, click, scroll or paste reaches the composer; draft, cursor, space, scroll kept | yes, unit test with a real kernel |
| Unread state kept while in Pulse | yes: it keeps counting and shows on the top row |
| At most one transient surface, in place of the table | yes: details, help, Customize charts |
| Customize charts (hint: Charts), session-local | yes |
| Agents: series above a process table, open sessions and overlap, messages per minute, settled usage, context at close, tools, session ends | yes |
| Live context separate from context at close; estimated apart from settled usage | yes |
| Tool names private unless the chat shows them; no text, commands, args or paths | yes |
| Topology: five slim gauges (four when narrow), three charts, ranked contacts, directed routes | yes |
| Gauge formulas as defined; a dash where there is no denominator | yes, unit tests: star, cross-link, reply, duplicates, zero traffic |
| Self mentions, people, the node, journals and the kernel space never in the graph | yes |
| Incremental reads with a cursor per space, de-duplicated, bounded, trimmed history said so | yes |
| A space no longer readable or listed drops what came from it | yes |
| Events: metadata timeline with inline details | yes |
| One 15-minute horizon for every chart, labelled; coverage line says when history and live readings begin | yes |
| Reference sizes 189x54, 130x41, 80x24, and tiny terminals keep the nav and a way out | yes |
| Plugins, collectors, telemetry export, replay controls, a horizon picker | deferred (not built) |
| An event undone after Pulse read it | triggers a history reload on the next open poll |
| Per-route "recent" ticks and contact tables at very large swarm sizes | drawn per frame from bounded data; not profiled beyond the 60,000-event stream test |

### Agents, 189x54

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                                                                                                                                   Charts 15m
 Sessions                                              2 open   Messages                                             2 / min   Settled usage                                            58k
                                                  █ ▃ █ ▃ █ ▃                      █                                                                                              ▂   ▅   █
                                                  █ █ █ █ █ █                      █                                                                                  ▁   ▄   ▇   █   █   █
                                                ▃ █ █ █ █ █ █    ▃ ▃     ▃   ▃     █ ▃   ▃       ▃ ▃ ▃       ▃   ▃ ▃     ▃                                    ▂   ▅   █   █   █   █   █   █
                                                █ █ █ █ █ █ █    █ █     █   █     █ █   █       █ █ █       █   █ █     █                        ▁   ▄       █   █   █   █   █   █   █   █
                                                █ █ █ █ █ █ █    █ █     █   █     █ █   █       █ █ █       █   █ █     █                ▃   ▆   █   █       █   █   █   █   █   █   █   █
                                                █ █ █ █ █ █ █    █ █ ▅ ▅ █   █   ▅ █ █   █   ▅ ▅ █ █ █   ▅ ▅ █   █ █ ▅ ▅ █        ▅   █   █   █   █   █       █   █   █   █   █   █   █   █
  █ ▃ █ ▃ █ ▃ █ ▃ █ ▃ █ ▃ █ ▃ █ ▃ █ ▃ █ ▃ █ ▃ █ █ █ █ █ █ █ █    █ █ █ █ █   █   █ █ █   █   █ █ █ █ █   █ █ █   █ █ █ █ █        █   █   █   █   █   █       █   █   █   █   █   █   █   █
  █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █    █ █ █ █ █ ▁ █ ▁ █ █ █ ▁ █ ▁ █ █ █ █ █ ▁ █ █ █ ▁ █ █ █ █ █ ▁    ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ ? ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █
 0 to 4                                          Parallel 25%   #main 0                                              Other 2   Peak 6.2k                                       1 unreported

 Context at close                                     p90 78%   Tools at close                                           180   Session ends                                        1 failed
                                                                                                                   ▁   ▅   █      █   █   █   █   █   █   █   █   █   █   █   █   █   █   █
                                                        ▂   ▅                                              ▃   ▆   █   █   █      █   █   █   █   █   █   █   █   █   █   █   █   █   █   █
                                            ▂   ▄   ▇   █   █                                      ▄   ▇   █   █   █   █   █      █   █   █   █   █   █   █   █   █   █   █   █   █   █   █
                                ▁   ▄   ▇   █   █   █   █   █                          ▂   ▅   █   █   █   █   █   █   █   █      █   █   █   █   █   █   █   █   █   █   █   █   █   █   █
                        ▃   ▆   █   █   █   █   █   █   █   █                  ▃   ▆   █   █   █   █   █   █   █   █   █   █      █   █   █   █   █   █   █   █   █   █   █   █   █   █   █
            ▃       █   █   █   █   █   █   █   █   █   █   █      ▁   ▄   █   █   █   █   █   █   █   █   █   █   █   █   █      █   █   █   █   █   █   █   █   █   █   █   █   █   █   █
    ▅   █   █       █   █   █   █   █   █   █   █   █   █   █      █   █   █   █   █   █   █   █   █   █   █   █   █   █   █      █   █   █   █   █   █   █   █   █   █   █   █   █   █   █
  ▁ █ ▁ █ ▁ █ ▁ ? ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █    ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █    ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █ ▁ █
 14/15 known                                        1 at 80%+   Open now 42                                        15 closes   14 ended                                      Red: not ended

 AGENT                  STATE        LAST    OPEN  WAKES  TOOLS   OUT    IN  PEERS   SETTLED    EST.  CTX NOW  CTX END  SESSIONS  /  15m
 › lead hhhhhhhh        ● running     10s     42s      2      3     4    30      6      4.0k   ~1.5k        -        -  ▆▆▆▆───────────────────────────▆▆▆▆▆────────────────▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆
   builder aaaaaaaa     ● running      3m     42s      2      3     5     4      1      8.0k   ~1.5k        -        -  ────▆▆▆▆▆───────────────────────────▆▆▆▆▆───────────▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆
   checker bbbbbbbb     ● running     53s     42s      2      3     9     0      2       12k   ~1.5k        -        -  ─────────▆▆▆▆───────────────────────────▆▆▆▆▆───────▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆
   writer cccccccc      ● armed        1m       -      2      -     5     4      2       16k       -        -        -  ─────────────▆▆▆▆▆───────────────────────────▆▆▆▆▆──────────────────
   tester dddddddd      ● armed        2m       -      2      -     5     0      1      ≥20k       -        -        -  ──────────────────▆▆▆▆───────────────────────────▆▆▆▆▆──────────────
   critic eeeeeeee      ● armed       32s       -      2      -     5     0      1       24k       -        -        -  ──────────────────────▆▆▆▆▆───────────────────────────▆▆▆▆▆─────────
   planner ffffffff     ● armed        1m       -      2      -     5     0      1       28k       -        -        -  ───────────────────────────▆▆▆▆───────────────────────────▆▆▆▆▆─────





















 History from 14:25  ·  live readings since 14:25  ·  1 closes reported no usage  ·  open sessions ~4.5k estimated, not settled
 Esc Chat   Tab View   ↑↓ Select   Enter Details   c Customize charts   ? Help   Ctrl+L Chat
```

### Agents, 130x41

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                                                                        Charts 15m
 Sessions                          2 open   Messages                         2 / min   Settled usage                         58k
                                 ██▄█▇▅█▄               █                                                              ▂  ▄ ▆  █
                                █████████   ▃▃      ▃   █   ▃     ▃ ▃       ▃▃                              ▂  ▄ ▆  █  █  █ █  █
                                █████████   ██      █   █   █     █ █       ██                ▁  ▃  ▅ ▇     █  █ █  █  █  █ █  █
 ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂█████████   ██ ▅▅▅▅ █  ▅█▅▅ █  ▅▅▅█▅█  ▅▅▅▅ ██ ▅▅▅▅      ▅  ▇ █  █  █ █     █  █ █  █  █  █ █  █
 ██▆██▇█▆██▆██▇█▆██▆██▇█▆██▆██▇██████████   ██▁████▁█▁▁████▁█▁▁██████▁▁████▁██▁████▁   ▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁?▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█
 0 to 4                      Parallel 25%   #main 0                          Other 2   Peak 6.2k                    1 unreported

 Context at close                 p90 78%   Tools at close                       180   Session ends                     1 failed
                                        ▁                                  ▂  ▄ ▆  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
                             ▂  ▄  ▆ ▇  █                       ▁  ▃  ▅ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
                ▁  ▃ ▅  ▆  █ █  █  █ █  █             ▁ ▃  ▅  ▇ █  █  █ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
     ▂  ▄    ▇  █  █ █  █  █ █  █  █ █  █     ▃ ▅  ▇  █ █  █  █ █  █  █ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
 ▁▁█▁█▁▁█▁▁?▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█   ▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█   ▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█
 14/15 known                    1 at 80%+   Open now 42                    15 closes   14 ended                   Red: not ended

 AGENT                  STATE        LAST    OPEN  WAKES  TOOLS   OUT    IN  PEERS   SETTLED  CTX NOW  CTX END  SESSIONS  /  15m
 › lead hhhhhhhh        ● running     10s     42s      2      3     4    30      6      4.0k        -        -  ▆──────▆▆────▆▆▆▆
   builder aaaaaaaa     ● running      3m     42s      2      3     5     4      1      8.0k        -        -  ─▆▆──────▆▆──▆▆▆▆
   checker bbbbbbbb     ● running     53s     42s      2      3     9     0      2       12k        -        -  ──▆▆──────▆▆─▆▆▆▆
   writer cccccccc      ● armed        1m       -      2      -     5     4      2       16k        -        -  ───▆▆──────▆▆────
   tester dddddddd      ● armed        2m       -      2      -     5     0      1      ≥20k        -        -  ────▆▆──────▆▆───
   critic eeeeeeee      ● armed       32s       -      2      -     5     0      1       24k        -        -  ─────▆▆──────▆▆──
   planner ffffffff     ● armed        1m       -      2      -     5     0      1       28k        -        -  ──────▆▆──────▆▆─














 History from 14:25  ·  live readings since 14:25  ·  1 closes reported no usage  ·  open sessions ~4.5k estimated, not settled
 Esc Chat   Tab View   ↑↓ Select   Enter Details   c Customize charts   ? Help   Ctrl+L Chat
```

### Agents, 80x24

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                      Charts 15m
 Sessions                       2 open   Messages                      2 / min
                              ▄█▅▇█▄█▄              █        █
                              ████████   ▃▃ ▃       █        █         ▃
                             ▁████████   ██ █       █        █         █
 ▂▂ ▂ ▂▂ ▂ ▂▁ ▂ ▂▁ ▂ ▂  ▂ ▂ ▁█████████   ██ █ ▅▅▅▅ ▅█▅▅▅▅ ▅▅ █▅▅▅ ▅▅▅▅▅█▅▅▅▅▅
 ██▆█▆██▆█▆██▇█▆██▇█▆████▆█▇██████████   ██▁█▁████▁██████▁██▁████▁███████████▁
 0 to 4                   Parallel 25%   #main 0                       Other 2

 AGENT                  STATE        LAST  PEERS   SETTLED  CTX NOW  SESSIONS …
 › lead hhhhhhhh        ● running     10s      6      4.0k        -  ▆───▆▆─▆▆▆
   builder aaaaaaaa     ● running      3m      1      8.0k        -  ▆▆───▆─▆▆▆
   checker bbbbbbbb     ● running     53s      2       12k        -  ─▆────▆▆▆▆
   writer cccccccc      ● armed        1m      2       16k        -  ──▆───▆▆──
   tester dddddddd      ● armed        2m      1      ≥20k        -  ──▆▆───▆──
   critic eeeeeeee      ● armed       32s      1       24k        -  ───▆────▆─
   planner ffffffff     ● armed        1m      1       28k        -  ────▆───▆▆





 History from 14:25  ·  live readings since 14:25  ·  1 closes reported no usa…
 Esc Chat   Tab View   ↑↓ Select   Enter Details   c Charts   ? Help
```

### Agents with details, 130x41

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                                                                        Charts 15m
 Sessions                          2 open   Messages                         2 / min   Settled usage                         58k
                                 ██▄█▇▅█▄               █                                                              ▂  ▄ ▆  █
                                █████████   ▃▃      ▃   █   ▃     ▃ ▃       ▃▃                              ▂  ▄ ▆  █  █  █ █  █
                                █████████   ██      █   █   █     █ █       ██                ▁  ▃  ▅ ▇     █  █ █  █  █  █ █  █
 ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂█████████   ██ ▅▅▅▅ █  ▅█▅▅ █  ▅▅▅█▅█  ▅▅▅▅ ██ ▅▅▅▅      ▅  ▇ █  █  █ █     █  █ █  █  █  █ █  █
 ██▆██▇█▆██▆██▇█▆██▆██▇█▆██▆██▇██████████   ██▁████▁█▁▁████▁█▁▁██████▁▁████▁██▁████▁   ▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁?▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█
 0 to 4                      Parallel 25%   #main 0                          Other 2   Peak 6.2k                    1 unreported

 Context at close                 p90 78%   Tools at close                       180   Session ends                     1 failed
                                        ▁                                  ▂  ▄ ▆  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
                             ▂  ▄  ▆ ▇  █                       ▁  ▃  ▅ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
                ▁  ▃ ▅  ▆  █ █  █  █ █  █             ▁ ▃  ▅  ▇ █  █  █ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
     ▂  ▄    ▇  █  █ █  █  █ █  █  █ █  █     ▃ ▅  ▇  █ █  █  █ █  █  █ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
 ▁▁█▁█▁▁█▁▁?▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█   ▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█   ▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█
 14/15 known                    1 at 80%+   Open now 42                    15 closes   14 ended                   Red: not ended

 AGENT                  STATE        LAST    OPEN  WAKES  TOOLS   OUT    IN  PEERS   SETTLED  CTX NOW  CTX END  SESSIONS  /  15m
 › lead hhhhhhhh        ● running     10s     42s      2      3     4    30      6      4.0k        -        -  ▆──────▆▆────▆▆▆▆
   builder aaaaaaaa     ● running      3m     42s      2      3     5     4      1      8.0k        -        -  ─▆▆──────▆▆──▆▆▆▆
   checker bbbbbbbb     ● running     53s     42s      2      3     9     0      2       12k        -        -  ──▆▆──────▆▆─▆▆▆▆
   writer cccccccc      ● armed        1m       -      2      -     5     4      2       16k        -        -  ───▆▆──────▆▆────
   tester dddddddd      ● armed        2m       -      2      -     5     0      1      ≥20k        -        -  ────▆▆──────▆▆───
   critic eeeeeeee      ● armed       32s       -      2      -     5     0      1       24k        -        -  ─────▆▆──────▆▆──
   planner ffffffff     ● armed        1m       -      2      -     5     0      1       28k        -        -  ──────▆▆──────▆▆─
 ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  lead hhhhhhhh   ● running   scripted · 4k tok · +~2k open · 2 wakes
  Mentions  to: builder aaaaaaaa  4
            from: builder aaaaaaaa  5   checker bbbbbbbb  5   writer cccccccc  5   tester dddddddd  5   critic eeeeeeee  5   pla…
  Sessions 2   settled 4.0k total   estimated ~1.5k apart   0 closes reported nothing
  Context now -   last tool -   waits: -








 History from 14:25  ·  live readings since 14:25  ·  1 closes reported no usage  ·  open sessions ~4.5k estimated, not settled
 Esc Back   ↑↓ Select   Enter Close   Ctrl+L Chat
```

### Customize charts, 130x41

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                                                                        Charts 15m
 Sessions                          2 open   Messages                         2 / min   Settled usage                         58k
                                 ██▄█▇▅█▄               █                                                              ▂  ▄ ▆  █
                                █████████   ▃▃      ▃   █   ▃     ▃ ▃       ▃▃                              ▂  ▄ ▆  █  █  █ █  █
                                █████████   ██      █   █   █     █ █       ██                ▁  ▃  ▅ ▇     █  █ █  █  █  █ █  █
 ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂ ▂▂ ▂▁ ▂█████████   ██ ▅▅▅▅ █  ▅█▅▅ █  ▅▅▅█▅█  ▅▅▅▅ ██ ▅▅▅▅      ▅  ▇ █  █  █ █     █  █ █  █  █  █ █  █
 ██▆██▇█▆██▆██▇█▆██▆██▇█▆██▆██▇██████████   ██▁████▁█▁▁████▁█▁▁██████▁▁████▁██▁████▁   ▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁?▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█
 0 to 4                      Parallel 25%   #main 0                          Other 2   Peak 6.2k                    1 unreported

 Context at close                 p90 78%   Tools at close                       180   Session ends                     1 failed
                                        ▁                                  ▂  ▄ ▆  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
                             ▂  ▄  ▆ ▇  █                       ▁  ▃  ▅ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
                ▁  ▃ ▅  ▆  █ █  █  █ █  █             ▁ ▃  ▅  ▇ █  █  █ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
     ▂  ▄    ▇  █  █ █  █  █ █  █  █ █  █     ▃ ▅  ▇  █ █  █  █ █  █  █ █  █  █ █  █     █  █ █  █  █ █  █  █  █ █  █  █  █ █  █
 ▁▁█▁█▁▁█▁▁?▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█   ▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█   ▁▁█▁▁█▁█▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█▁▁█▁▁█▁█▁▁█
 14/15 known                    1 at 80%+   Open now 42                    15 closes   14 ended                   Red: not ended

  Customize charts  ·  ↑↓ choose a slot  ·  ←→ change its chart  ·  Enter done

    1   ◂ Sessions ▸
  › 2   ◂ Messages ▸
    3   ◂ Settled usage ▸
    4   ◂ Context at close ▸
    5   ◂ Tools at close ▸
    6   ◂ Session ends ▸

  Choices last until you quit. Charts read left to right over the last 15 minutes.












 History from 14:25  ·  live readings since 14:25  ·  1 closes reported no usage  ·  open sessions ~4.5k estimated, not settled
 ↑↓ Slot   ←→ Chart   Enter Done   Esc Done   Ctrl+L Chat
```

### Topology, 189x54

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                                                                                                                                   Charts 15m
 Mixed   ·   7 agents   ·   7 links   ·   2.00 avg contacts   ·   33% density                                                                            Hub  lead hhhhhhhh   34/38 mentions

 Linked agents                   7/7  Two-way links                   1/7  Centralization                   93%  Hub share                       89%  Paths w/o hub                   1/15
 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

 Mentions                                             2 / min   Senders + recipients                                 3 / min   Links to date                                              7
                    █                                                              █                                                    █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █
                    █                                              ▃               █               ▃               ▃                    █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █
  ▃ ▃     ▃   ▃     █ ▃   ▃       ▃ ▃ ▃       ▃   ▃ ▃     ▃        █               █               █               █                  ▆ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █
  █ █     █   █     █ █   █       █ █ █       █   █ █     █      ▆ █     ▆   ▆     █ ▆   ▆       ▆ █ ▆       ▆   ▆ █     ▆          ▅ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █
  █ █     █   █     █ █   █       █ █ █       █   █ █     █      █ █ ▂ ▂ █   █   ▂ █ █   █   ▂ ▂ █ █ █   ▂ ▂ █   █ █ ▂ ▂ █        ▃ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █
  █ ▅ ▅ ▅ █   █   ▅ █ █   █   ▅ ▅ █ █ █   ▅ ▅ █   █ █ ▅ ▅ █      █ █ █ █ █   █   █ █ █   █   █ █ █ █ █   █ █ █   █ █ █ █ █      ▂ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █
  █ █ █ █ █   █   █ █ █   █   █ █ █ █ █   █ █ █   █ █ █ █ █      █ █ █ █ █   █   █ █ █   █   █ █ █ █ █   █ █ █   █ █ █ █ █      █ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁ ▁
  █ █ █ █ █ ▁ █ ▁ █ █ █ ▁ █ ▁ █ █ █ █ █ ▁ █ █ █ ▁ █ █ █ █ █ ▁    █ █ █ █ █ ▁ █ ▁ █ █ █ ▁ █ ▁ █ █ █ █ █ ▁ █ █ █ ▁ █ █ █ █ █ ▁    █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █ █
 First link 0                                        Repeat 2   Unique agents                                         Peak 5   Two-way 1                                          One-way 6

 AGENT                     PEERS    SENT RECEIVED  DEGREE CENTRALITY         FROM                  TO                     TAGS   BACK  SHARE                  RECENT  /  15m
 lead hhhhhhhh                 6       4       30  ━━━━━━━━━━━━━━━━━  100%   › builder aaaaaaaa    lead hhhhhhhh             5      4    13%  ━━━━━━━━━━━━━━━ |····|·····|·····|·····|······
 checker bbbbbbbb              2       9        0  ━━━━━━━━━━━━━━━━━   33%     checker bbbbbbbb    lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━ ····|····|·····|·····|·····|··
 writer cccccccc               2       5        4  ━━━━━━━━━━━━━━━━━   33%     writer cccccccc     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━ ··|·····|····|·····|·····|····
 builder aaaaaaaa              1       5        4  ━━━━━━━━━━━━━━━━━   17%     tester dddddddd     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━ |·····|·····|·····|····|······
 critic eeeeeeee               1       5        0  ━━━━━━━━━━━━━━━━━   17%     critic eeeeeeee     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━ ····|·····|·····|·····|····|··
 planner ffffffff              1       5        0  ━━━━━━━━━━━━━━━━━   17%     planner ffffffff    lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━ ···|····|·····|·····|·····|···
 tester dddddddd               1       5        0  ━━━━━━━━━━━━━━━━━   17%     checker bbbbbbbb    writer cccccccc           4      0    11%  ━━━━━━━━━━━━━━━ ·|·······|······|·······|·····
                                                                               lead hhhhhhhh       builder aaaaaaaa          4      5    11%  ━━━━━━━━━━━━━━━ |·······|·······|·······|·····


























 Without lead hhhhhhhh, 1 of 15 connected peer pairs keep a path.
 Esc Chat   Tab View   ↑↓ Select   Enter Details   c Customize charts   ? Help   Ctrl+L Chat
```

### Topology, 130x41

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                                                                        Charts 15m
 Mixed   ·   7 agents   ·   7 links   ·   2.00 avg contacts   ·   33% density                 Hub  lead hhhhhhhh   34/38 mentions

 Linked agents       7/7  Two-way links        1/7  Centralization      93%  Hub share            89%  Paths w/o hub       1/15
 ━━━━━━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━━━━━━━

 Mentions                         2 / min   Senders + recipients             3 / min   Links to date                           7
             █                                          █                                    ███████████████████████████████████
             █                               ▃          █                    ▃              ▇███████████████████████████████████
 ▃▃      ▃   █   ▃     ▃ ▃       ▃▃          █          █                    █             ▆████████████████████████████████████
 ██      █   █   █     █ █       ██         ▆█      ▆   █   ▆     ▆ ▆       ▆█            ▅█████████████████████████████████████
 ██      █   █   █     █ █       ██         ██ ▂▂▂▂ █  ▂█▂▂ █  ▂▂▂█▂█  ▂▂▂▂ ██ ▂▂▂▂     ▃▃██████████████████████████████████████
 █▅ ▅▅▅▅ █  ▅█▅▅ █  ▅▅▅█▅█  ▅▅▅▅ ██ ▅▅▅▅    ██ ████ █  ████ █  ██████  ████ ██ ████    ▂████████████████████████████████████████
 ██ ████ █  ████ █  ██████  ████ ██ ████    ██ ████ █  ████ █  ██████  ████ ██ ████    █▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁
 ██▁████▁█▁▁████▁█▁▁██████▁▁████▁██▁████▁   ██▁████▁█▁▁████▁█▁▁██████▁▁████▁██▁████▁   █████████████████████████████████████████
 First link 0                    Repeat 2   Unique agents                     Peak 5   Two-way 1                       One-way 6

 AGENT                     PEERS    SENT RECEIVED  DEGREE CENTRALITY
 lead hhhhhhhh                 6       4       30  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━  100%
 checker bbbbbbbb              2       9        0  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━   33%
 writer cccccccc               2       5        4  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━   33%
 builder aaaaaaaa              1       5        4  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━   17%
 critic eeeeeeee               1       5        0  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━   17%
 planner ffffffff              1       5        0  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━   17%

 FROM                  TO                     TAGS   BACK  SHARE                                   RECENT  /  15m
 › builder aaaaaaaa    lead hhhhhhhh             5      4    13%  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ |····|·····|·····|·····|······
   checker bbbbbbbb    lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ ····|····|·····|·····|·····|··
   writer cccccccc     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ ··|·····|····|·····|·····|····
   tester dddddddd     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ |·····|·····|·····|····|······
   critic eeeeeeee     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ ····|·····|·····|·····|····|··
   planner ffffffff    lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ ···|····|·····|·····|·····|···
   checker bbbbbbbb    writer cccccccc           4      0    11%  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ ·|·······|······|·······|·····
   lead hhhhhhhh       builder aaaaaaaa          4      5    11%  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━ |·······|·······|·······|·····





 Without lead hhhhhhhh, 1 of 15 connected peer pairs keep a path.
 Esc Chat   Tab View   ↑↓ Select   Enter Details   c Customize charts   ? Help   Ctrl+L Chat
```

### Topology, 80x24

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                      Charts 15m
 Mixed   ·   7 agents   ·   7 links                          Hub  lead hhhhhhhh

 Linked        7/7  Two-way        1/7  Hub share     89%  Paths         1/15
 ━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━  ━━━━━━━━━━━━━━━━━━

 Mentions                      2 / min   Senders + recipients          3 / min
            █        █                    ▃         █        ▃
 ██ █       █        █         █         ▆█ ▆ ▂▂▂▂ ▂█▂▂▂▂ ▂▂ █▂▂▂ ▂▂▂▂▂▆▂▂▂▂▂
 ██▁█▁████▁██████▁██▁████▁███████████▁   ██▁█▁████▁██████▁██▁████▁███████████▁
 First link 0                 Repeat 2   Unique agents                  Peak 5

 AGENT                     PEERS    SENT RECEIVED  DEGREE CENTRALITY
 lead hhhhhhhh                 6       4       30  ━━━━━━━━━━━━━━━━━━━━━━  100%
 checker bbbbbbbb              2       9        0  ━━━━━━━━━━━━━━━━━━━━━━   33%

 FROM                  TO                     TAGS   BACK  SHARE
 › builder aaaaaaaa    lead hhhhhhhh             5      4    13%  ━━━━━━━━━━━━
   checker bbbbbbbb    lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━
   writer cccccccc     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━
   tester dddddddd     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━
   critic eeeeeeee     lead hhhhhhhh             5      0    13%  ━━━━━━━━━━━━
 Without lead hhhhhhhh, 1 of 15 connected peer pairs keep a path.
 Esc Chat   Tab View   ↑↓ Select   Enter Details   c Charts   ? Help
```

### Events, 130x41

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                                                                        Charts 15m
 TIME     SPACE        WRITER                 KIND     MENTIONS                                                       NOTE
 14:39:28 #work        › critic eeeeeeee      mention  lead hhhhhhhh
 14:39:07 #work        checker bbbbbbbb       mention  lead hhhhhhhh
 14:38:35 #work        planner ffffffff       mention  lead hhhhhhhh
 14:38:14 #work        writer cccccccc        mention  lead hhhhhhhh
 14:37:40 #work        checker bbbbbbbb       mention  writer cccccccc
 14:37:30 #work        lead hhhhhhhh          mention  builder aaaaaaaa
 14:37:21 #work        tester dddddddd        mention  lead hhhhhhhh
 14:37:00 #work        builder aaaaaaaa       mention  lead hhhhhhhh
 14:36:28 #work        critic eeeeeeee        mention  lead hhhhhhhh
 14:36:07 #work        checker bbbbbbbb       mention  lead hhhhhhhh
 14:35:35 #work        planner ffffffff       mention  lead hhhhhhhh
 14:35:14 #work        writer cccccccc        mention  lead hhhhhhhh
 14:34:21 #work        tester dddddddd        mention  lead hhhhhhhh
 14:34:00 #work        builder aaaaaaaa       mention  lead hhhhhhhh
 14:33:40 #work        checker bbbbbbbb       mention  writer cccccccc
 14:33:30 #work        lead hhhhhhhh          mention  builder aaaaaaaa
 14:33:28 #work        critic eeeeeeee        mention  lead hhhhhhhh
 14:33:07 #work        checker bbbbbbbb       mention  lead hhhhhhhh
 14:32:35 #work        planner ffffffff       mention  lead hhhhhhhh
 14:32:14 #work        writer cccccccc        mention  lead hhhhhhhh
 14:31:21 #work        tester dddddddd        mention  lead hhhhhhhh
 14:31:00 #work        builder aaaaaaaa       mention  lead hhhhhhhh
 14:30:28 #work        critic eeeeeeee        mention  lead hhhhhhhh
 14:30:07 #work        checker bbbbbbbb       mention  lead hhhhhhhh
 14:29:40 #work        checker bbbbbbbb       mention  writer cccccccc
 14:29:35 #work        planner ffffffff       mention  lead hhhhhhhh
 14:29:30 #work        lead hhhhhhhh          mention  builder aaaaaaaa
 14:29:14 #work        writer cccccccc        mention  lead hhhhhhhh
 14:28:21 #work        tester dddddddd        mention  lead hhhhhhhh
 14:28:00 #work        builder aaaaaaaa       mention  lead hhhhhhhh
 14:27:28 #work        critic eeeeeeee        mention  lead hhhhhhhh
 14:27:07 #work        checker bbbbbbbb       mention  lead hhhhhhhh
 14:26:35 #work        planner ffffffff       mention  lead hhhhhhhh
 14:26:14 #work        writer cccccccc        mention  lead hhhhhhhh
 14:25:40 #work        checker bbbbbbbb       mention  writer cccccccc
 14:25:30 #work        lead hhhhhhhh          mention  builder aaaaaaaa
 14:25:21 #work        tester dddddddd        mention  lead hhhhhhhh
 Metadata only  ·  newest first  ·  38 kept
 Esc Chat   Tab View   ↑↓ Select   Enter Details   ? Help   Ctrl+L Chat
```

### Events, 80x24

```text
 ekip  Pulse   1 Agents   2 Topology   3 Events                      Charts 15m
 TIME     SPACE        WRITER                 KIND     MENTIONS
 14:39:28 #work        › critic eeeeeeee      mention  lead hhhhh…
 14:39:07 #work        checker bbbbbbbb       mention  lead hhhhh…
 14:38:35 #work        planner ffffffff       mention  lead hhhhh…
 14:38:14 #work        writer cccccccc        mention  lead hhhhh…
 14:37:40 #work        checker bbbbbbbb       mention  writer ccc…
 14:37:30 #work        lead hhhhhhhh          mention  builder aa…
 14:37:21 #work        tester dddddddd        mention  lead hhhhh…
 14:37:00 #work        builder aaaaaaaa       mention  lead hhhhh…
 14:36:28 #work        critic eeeeeeee        mention  lead hhhhh…
 14:36:07 #work        checker bbbbbbbb       mention  lead hhhhh…
 14:35:35 #work        planner ffffffff       mention  lead hhhhh…
 14:35:14 #work        writer cccccccc        mention  lead hhhhh…
 14:34:21 #work        tester dddddddd        mention  lead hhhhh…
 14:34:00 #work        builder aaaaaaaa       mention  lead hhhhh…
 14:33:40 #work        checker bbbbbbbb       mention  writer ccc…
 14:33:30 #work        lead hhhhhhhh          mention  builder aa…
 14:33:28 #work        critic eeeeeeee        mention  lead hhhhh…
 14:33:07 #work        checker bbbbbbbb       mention  lead hhhhh…
 14:32:35 #work        planner ffffffff       mention  lead hhhhh…
 14:32:14 #work        writer cccccccc        mention  lead hhhhh…
 Metadata only  ·  newest first  ·  38 kept
 Esc Chat   Tab View   ↑↓ Select   Enter Details   ? Help   Ctrl+L Chat
```
