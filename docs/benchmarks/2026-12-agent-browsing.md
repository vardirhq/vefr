# Benchmark: an AI agent browsing with Vefr vs. its usual web tool

*17 December 2026. Subject: Claude (Claude Code, cloud session). Vefr at the
`vefr mcp` merge (round 1) and with outlines and size-capped parts (round 2).*

Round 2, with interactive tasks (searches, logins, forms), is in
[2026-12-interactive-tasks.md](2026-12-interactive-tasks.md).

## Question

When an AI agent needs something from a web page, is it better off with its
usual web-fetch tool or with Vefr?

## Setup

- **Normal way:** Claude Code's `web-fetch` tool. A sub-agent fetches the page,
  a model reads it, and only that model's report reaches the main agent.
- **Vefr:** `vefr mcp`, driven over stdio from a small script
  ([`run.py`](#the-harness)). The agent reads the tool output itself.
- **Measures:** whether the answer was correct, the characters that entered
  the main agent's context, tool calls, and wall time. For the normal way, the
  harness also reports the sub-agent's own token use, which the main agent
  never sees but which still has to be paid for.
- **Ground truth** came from primary sources after each run (raw HTML via
  `curl` + `grep`, and the crates.io JSON API), not from either tool.
- **Pre-registration:** the questions, their types and how each would be
  checked were written down before any run. The normal way ran first, then
  Vefr straight after, so the live pages (HN, vg.no) were compared within a
  minute or two.

| # | Question | Type |
|---|----------|------|
| 1 | VG Tripletex article: who is quoted as markedsdirektør, and has Tripletex found signs that information was deleted? | news article |
| 2 | Rust 1.83.0 announcement: what can const contexts now reference, and what is still not permitted? | technical blog post |
| 3 | Hacker News: titles of stories #1–#3 and points of #1 | live listing |
| 4 | vg.no: newest headline in "Siste nytt" and its time | live front page |
| 5 | Rust Book installation page → "Other Rust Installation Methods": what are standalone installers for? | two steps |
| 6 | crates.io/crates/ratatui: latest version and total downloads | JavaScript app (Vefr expected to fail) |

## Results

| # | Correct (normal / Vefr) | Normal: chars to agent | Normal: sub-agent tokens | Normal: time | Vefr round 1: chars | Vefr round 2: chars | Vefr: time |
|---|---|---|---|---|---|---|---|
| 1 | ✅ / ✅ | ~1,000 | 15,346 | 9.0 s | 2,497 | 2,497 | 0.5–0.8 s |
| 2 | ✅ / ✅ | ~1,800 | 17,797 | 9.1 s | 17,811 | 5,645 | 0.4 s |
| 3 | ✅ / ✅ | ~500 | 13,014 | 5.8 s | 11,898 | 11,904 (4,888 with `urls=false`) | 0.5 s |
| 4 | ✅ / ✅ | ~400 | 15,213 | 4.8 s | 3,878 | 3,878 | 1.1 s |
| 5 | ✅ / ✅ | ~1,400 | 26,992 | 16.2 s | 41,119 | 10,035 | 0.6–1 s |
| 6 | ❌ / ❌ | ~700 | 8,263 | 5.5 s | 75 | 75 | 0.4 s |
| **Total** | **5/6 / 5/6** | **~5,700** | **96,625** | **~50 s** | **77,278** | **34,034** (27,018 with `urls=false` on #3) | **~4 s** |

The normal-way "chars to agent" figures are estimates of each report's
length. Vefr figures are exact counts of tool output. Normal-way runs went in
parallel; times are per call as the harness reported them.

Ground truth for #6 (crates.io API): 0.30.2, 84,269,677 downloads. Neither
tool could see it, because the page is an empty shell until JavaScript runs.

### Tool calls

All questions took one call each way, except #5. That took one normal-way
call (the sub-agent fetched twice internally), two Vefr calls in round 1
(`open`, `follow`) and three in round 2 (`open`, `follow` returning an
outline, `find`).

## What the numbers say

- **Accuracy was a tie.** Both answered 5 of 6, and both failed the
  JavaScript-only page. That one was expected: Vefr doesn't run JavaScript
  yet (roadmap 0.3), and neither does the web-fetch tool.
- **The normal way puts less in the agent's context but costs more overall.**
  Its summaries are short (~5.7k characters) because a second model reads
  each page first, and that model used 96,625 tokens. In round 2, Vefr put
  34k characters (about 8–9k tokens) into context with no hidden model: about
  10× less in total.
- **Vefr is about 12× faster** (~4 s against ~50 s), because no model
  sits in the fetch path.
- **Vefr's output can be checked.** With Vefr the agent reads and can quote
  the page itself. With the normal way it reads another model's account. In
  this run, two of the six sub-agent reports said the page contained "MCP
  server instructions" that were not part of the page, a sign of how opaque
  that extra step is.

## What changed between rounds

Round 1 found three problems in Vefr, fixed before round 2:

1. **Parts overflowed.** Long pages are split into ~20,000-character parts,
   but the list of link URLs after each part wasn't counted. On the Rust Forge
   download page one call returned 34,729 characters. Now text and link list
   are fitted to the budget together.
2. **No way to skip to what matters.** Pages that would cost more than 8,000
   characters, link list included, now open as an **outline** of numbered
   sections plus the opening text. A new `section` tool reads one section,
   and `find` searches the whole page. This took #2 from 17.8k to 5.6k and #5
   from 41.1k to 10.0k.
3. **Link-heavy listings are expensive.** HN in full-page mode is mostly link
   references. The new `urls=false` option leaves out the URL list
   (`follow` still works by number), taking #3 from 11.9k to 4.9k.

## Follow-up: JavaScript (roadmap 0.3)

Question 6 failed for both tools because crates.io builds its pages with
JavaScript. After `js=true` was added to `vefr mcp`, an agent answers it like
this:

| Call | Result | Chars |
| --- | --- | --- |
| `open` crates.io/crates/ratatui | Empty shell, plus a note: "looks like it's built by JavaScript … open it again with js=true" | 178 |
| `open` with `mode: full`, `js: true` | Rendered page as an outline (10.8k characters) | 2,067 |
| `find` "downloads all time" | `84,269,677 Downloads all time` | 105 |
| `find` ".crate" | `ratatui-0.30.2.crate` | 252 |

Correct (0.30.2, 84,269,677, matching the crates.io API) in 4 calls, 2,602
characters and 1.9 s, which includes starting headless Chrome. With that, Vefr
answers 6/6 and the usual web-fetch tool 5/6.

## Caveats

- **Six questions.** This is an indication, not a statistically meaningful
  result.
- **The subject is also the scorer.** The pre-registration and the
  primary-source checks limit this, but don't remove it.
- **Round 2 reran only Vefr.** The normal way doesn't depend on Vefr's
  output, so its numbers carry over. The live pages (#3, #4) had moved on by
  a few minutes.
- **The agent chose the round-2 strategy** (outline, then `section` or
  `find`), as an agent would. A less careful agent reading every part with
  `more` would use more.
- Characters stand in for tokens. Norwegian text costs a little more per
  character than English.

## The harness

`run.py` starts `vefr mcp`, sends `initialize`, then each tool call given on
the command line, and prints each result with its size and the total time:

```python
import json, subprocess, sys, time
# usage: run.py VEFR_BIN 'tool:{"args"}' ...   (one MCP session)
calls = [a.split(":", 1) for a in sys.argv[2:]]
msgs = [{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"bench","version":"0"}}},
        {"jsonrpc":"2.0","method":"notifications/initialized"}]
for i, (name, args) in enumerate(calls, 1):
    msgs.append({"jsonrpc":"2.0","id":i,"method":"tools/call","params":{"name":name,"arguments":json.loads(args)}})
t = time.time()
out = subprocess.run([sys.argv[1], "mcp"], input="\n".join(json.dumps(m) for m in msgs) + "\n",
                     capture_output=True, text=True).stdout
elapsed = time.time() - t
total = 0
for line in out.splitlines():
    r = json.loads(line)
    if r["id"] == 0: continue
    text = r["result"]["content"][0]["text"]; total += len(text)
    print(f"===== call {r['id']} ({calls[r['id']-1][0]}) {len(text)} chars{' ERROR' if r['result'].get('isError') else ''}")
    print(text)
print(f"##### calls={len(calls)} chars={total} time={elapsed:.1f}s")
```

Example: `python3 run.py vefr 'open:{"url":"https://blog.rust-lang.org/2024/11/28/Rust-1.83.0/"}' 'section:{"number":2}'`
