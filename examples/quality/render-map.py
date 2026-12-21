#!/usr/bin/env python3
"""Render verify/invariants.json into a standalone Verification Field Guide HTML ledger.

Zero third-party dependencies (standard library only).
Usage: python3 packs/verify/render-map.py [verify/invariants.json] [verify/map.html]
"""
import html
import json
import sys
from pathlib import Path

LEVELS = [
    ("prose", "Prose / Review", "Rung 1–2"),
    ("example", "One case", "∃"),
    ("sample", "A sample of cases", "∀ sample"),
    ("bounded", "Every case ≤ n", "∀ ≤ n"),
    ("always", "Every case", "∀"),
]


def level_of(inv):
    cov = inv.get("coverage") or {}
    if cov.get("always_on"):
        return "always"
    if cov.get("bounded_model"):
        return "bounded"
    if cov.get("generated_sample"):
        return "sample"
    if cov.get("example_exists"):
        return "example"
    return "prose"


def esc(s):
    return html.escape(str(s or ""))


def render(data):
    invs = data.get("invariants", [])
    bugs = data.get("confirmed_bugs", [])
    ambiguities = data.get("spec_ambiguities", [])
    prose_deleted = data.get("prose_deleted", [])
    counts = {k: 0 for k, _, _ in LEVELS}
    for inv in invs:
        counts[level_of(inv)] += 1
    total = max(len(invs), 1)

    cards = "".join(
        f"<div class='stat'><b>{counts[k]}</b><span>{esc(label)} ({esc(sym)}) · {round(100*counts[k]/total)}%</span></div>"
        for k, label, sym in LEVELS
    )

    rows = []
    for inv in invs:
        lvl = level_of(inv)
        cov = inv.get("coverage") or {}
        spans = ", ".join(inv.get("code_spans") or [])
        cells = []
        for k, field in [
            ("prose", None),
            ("example", "example_exists"),
            ("sample", "generated_sample"),
            ("bounded", "bounded_model"),
            ("always", "always_on"),
        ]:
            val = cov.get(field) if field else (inv.get("source") if lvl == "prose" else None)
            cls = "hit" if val else "empty"
            cells.append(f"<td class='{cls}'><code>{esc(val)}</code></td>" if val else "<td class='empty'>—</td>")
        rows.append(
            f"<tr><th><span class='id'>§{esc(inv.get('id'))}</span> {esc(inv.get('rule'))}"
            f"<small>{esc(spans)} · {esc(inv.get('source'))}</small></th>{''.join(cells)}</tr>"
        )

    bug_html = "".join(
        f"<div class='card bug'><h4>§{esc(b.get('invariant'))} · {esc(b.get('title'))}</h4>"
        f"<p>{esc(b.get('summary'))}</p>"
        f"<p class='meta'>Repro: <code>{esc(b.get('test'))}</code> · Confirmed by: {esc(b.get('confirmed_by'))} · Status: <b>{esc(b.get('status'))}</b></p></div>"
        for b in bugs
    ) or "<p class='muted'>No confirmed bugs recorded yet.</p>"

    amb_html = "".join(
        f"<div class='card amb'><h4>§{esc(a.get('invariant'))} · {esc(a.get('question'))}</h4>"
        f"<p>{esc(a.get('models_disagreement'))}</p></div>"
        for a in ambiguities
    ) or "<p class='muted'>No open spec ambiguities.</p>"

    del_html = "".join(
        f"<li><b>{esc(p.get('rule'))}</b> — removed from <code>{esc(p.get('from'))}</code>, now enforced by <code>{esc(p.get('replaced_by'))}</code></li>"
        for p in prose_deleted
    ) or "<li class='muted'>None yet.</li>"

    return f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{esc(data.get('repo', 'ekip'))} · Live Verification Map</title>
<style>
:root{{--bg:#0f171c;--surf:#162128;--ink:#e3ebef;--muted:#9bacb6;--rule:#2b3a43;--accent:#56c4c2;--bug:#ff7a6e;--warn:#f0aa50}}
body{{background:var(--bg);color:var(--ink);font:400 15px/1.55 -apple-system,BlinkMacSystemFont,sans-serif;max-width:1120px;margin:0 auto;padding:2rem 1.25rem 4rem}}
h1,h2{{font-weight:600;margin:0 0 .75rem}} h2{{margin-top:2.2rem;border-bottom:1px solid var(--rule);padding-bottom:.4rem}}
.eyebrow{{font:500 12px ui-monospace,Menlo,monospace;text-transform:uppercase;letter-spacing:.08em;color:var(--muted)}}
.stats{{display:grid;grid-template-columns:repeat(auto-fit,minmax(160px,1fr));gap:.8rem;margin:1.25rem 0}}
.stat{{background:var(--surf);border:1px solid var(--rule);border-top:2px solid var(--accent);padding:.75rem .9rem;border-radius:4px}}
.stat b{{display:block;font-size:1.5rem}} .stat span{{font-size:.82rem;color:var(--muted)}}
table{{width:100%;border-collapse:collapse;background:var(--surf);border:1px solid var(--rule);font-size:.86rem}}
th,td{{padding:.55rem .65rem;border-bottom:1px solid var(--rule);text-align:left;vertical-align:top}}
thead th{{font:500 11px ui-monospace,Menlo,monospace;text-transform:uppercase;color:var(--muted);background:#1b2931}}
th small{{display:block;font-weight:400;color:var(--muted);margin-top:.2rem}}
.id{{font:600 12px ui-monospace,Menlo,monospace;color:var(--accent);margin-right:.35rem}}
.hit code{{color:var(--accent);word-break:break-word}} .empty{{color:var(--muted)}}
code{{font:400 .85em ui-monospace,Menlo,monospace}}
.card{{background:var(--surf);border:1px solid var(--rule);border-left:3px solid var(--accent);padding:.8rem 1rem;border-radius:4px;margin:.6rem 0}}
.card.bug{{border-left-color:var(--bug)}} .card.amb{{border-left-color:var(--warn)}}
.card h4{{margin:0 0 .35rem}} .meta,.muted{{color:var(--muted);font-size:.86rem}}
</style></head><body>
<div class="eyebrow">Ekip Verification Swarm · Live Ledger · {esc(data.get('updated_at', ''))}</div>
<h1>{esc(data.get('repo', 'ekip'))} — Verification Map</h1>
<p class="muted">Base commit: <code>{esc(data.get('base_commit', ''))}</code> · Total mapped invariants: <b>{len(invs)}</b> · Confirmed bugs: <b>{len(bugs)}</b> · Open spec decisions: <b>{len(ambiguities)}</b></p>
<div class="stats">{cards}</div>
<h2>1 · Invariant Strength Matrix (Move Mass Right)</h2>
<table><thead><tr><th>Semantic Invariant (§INV)</th><th>Prose</th><th>∃ Example</th><th>∀ sample</th><th>∀ ≤ n</th><th>∀ Always-on</th></tr></thead>
<tbody>{''.join(rows) or '<tr><td colspan=6 class=muted>No invariants mapped yet.</td></tr>'}</tbody></table>
<h2>2 · Confirmed Bugs (3× Reproduced + Cross-Model Skeptic Verified)</h2>
{bug_html}
<h2>3 · Spec Ambiguities (Needs Human Ruling)</h2>
{amb_html}
<h2>4 · Prose Rules Deleted (Replaced by Mechanical Checks)</h2>
<ul>{del_html}</ul>
</body></html>"""


def main():
    src = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("verify/invariants.json")
    dst = Path(sys.argv[2]) if len(sys.argv) > 2 else Path("verify/map.html")
    if not src.exists():
        print(f"missing {src}", file=sys.stderr)
        sys.exit(1)
    data = json.loads(src.read_text())
    dst.write_text(render(data))
    print(f"rendered {dst} ({len(data.get('invariants', []))} invariants)")


if __name__ == "__main__":
    main()
