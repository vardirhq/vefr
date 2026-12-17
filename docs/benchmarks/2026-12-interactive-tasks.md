# Benchmark round 2: interactive tasks

*17 December 2026. Subject: Claude (Claude Code, cloud session). Vefr v0.3.0,
plus a re-run of one task after the bugs it found were fixed.*

"v0.3.0" below means the build first tagged v0.3.0, at commit `31e7154`.
The tag was later moved to include the fixes, so the v0.3.0 on crates.io and
GitHub Releases is the fixed build.

[Round 1](2026-12-agent-browsing.md) asked questions about pages. This round
asks the agent to *do* things: use a site's search, sign in, press "Load
more", and fill in a two-step order form.

## Setup

- **A, the usual way:** Claude Code's `web-fetch` tool (a sub-agent that
  fetches a page and reports on it). Where it can't do the task at all
  (localhost, POST, sessions), `curl` in the shell, which is what the agent
  would fall back to anyway. Any trick was allowed (APIs, guessed URLs), as
  long as it came from fetched content or general knowledge.
- **B, Vefr:** only the `vefr mcp` tools (`open`, `find`, `follow`, `click`,
  `type`, `select`, …), any mode. No saved logins.
- **Measures:** correct or not, characters of tool output entering the
  agent's context, tool calls, and wall time. For A, also the sub-agent's own
  tokens, which the agent never sees but which are still paid for.
- **Pre-registration:** tasks, ground truth and run order were written down
  before any run. Tasks 1, 3 and 5 ran A first; 2, 4 and 6 ran B first.
- **Ground truth:** the crates.io API, the rustdoc page and the Wikipedia API
  fetched with `curl`; for the local site, known values and the server's own
  order log.

Tasks 4–6 run against a small local site written for the benchmark: a login
form with a CSRF token and a session cookie, a list built by JavaScript from a
JSON API with a "Load more" button, and an order form spread over two POSTs.

| # | Task | Kind |
|---|------|------|
| 1 | Search crates.io for `terminal web browser`: name and latest version of the top result | search in a JavaScript app |
| 2 | Use the search in ratatui's docs on docs.rs to find `Paragraph::wrap`: what does its parameter take? | client-side search |
| 3 | Use Wikipedia's search for `Lynx browser`: when was Lynx first released? | search form |
| 4 | Sign in as `ada` on the local site: what is the member number? | POST login, CSRF, cookies |
| 5 | Local site: what is the 12th bird in the list? | JavaScript list, "Load more" |
| 6 | Local site: order a Large teapot in Teal with gift wrap: confirmation code? | two-step form |

## Results

All twelve answers were correct.

| # | A: how | A: calls | A: chars | A: sub-agent tokens | A: time | B: calls | B: chars | B: time |
|---|--------|---|---|---|---|---|---|---|
| 1 | web-fetch got only the page shell; then the crates.io API with curl | 2 | ~760 | 8,408 | 6.4 s | 1 | 4,186 | 1.9 s |
| 2 | web-fetch: the search URL gave no results, so it read the struct page directly | 1 | ~900 | 43,709 | 15.7 s | 9 → **6** | 18,390 → **19,729** | 25.0 s → **4.7 s** |
| 3 | web-fetch on the search URL, which redirects to the article | 1 | ~1,000 | 29,532 | 14.9 s | 3 | 8,316 | 3.0 s |
| 4 | curl: read the form, CSRF token + cookie jar, POST | 2 | 555 | – | <0.1 s | 3 | 873 | 2.1 s |
| 5 | curl: the page's script revealed `/api/birds`; fetched page 3 | 2 | 746 | – | <0.1 s | 3 | 1,026 | 2.6 s |
| 6 | curl: three requests, copying hidden fields | 3 | 1,062 | – | <0.1 s | 6 | 2,026 | 4.4 s |
| | **Total** | 11 | ~5.0k | **81,649** | ~37 s | 22 | 36k | **19 s** |

Task 2's B column shows v0.3.0 → the fixed build (totals use the fixed
build; with v0.3.0, B took 25 calls and 39 s). Times leave out the agent's
own thinking, in both columns.

## What the numbers say

- **Vefr did every task as a person would.** It typed into search boxes,
  pressed buttons and filled in forms, and needed nothing else. The usual way
  got there too, but by going around the page: it called the crates.io API,
  pulled a CSRF token out of the HTML by hand, read the birds page's
  JavaScript to find its API, and replayed hidden form fields. That worked
  here because the local site is simple and its JavaScript easy to read. On a
  real site with a JavaScript-built form or an obfuscated API, the
  shortcut would be much harder.
- **web-fetch can't act.** It can't type into a search box or press a button.
  In task 2 the search URL it guessed returned no results, so it fell back to
  a page it already knew. Its three public-page tasks cost 81.6k hidden
  sub-agent tokens and 37 s; Vefr did the same three in 10 s with no hidden
  cost.
- **With a shell, curl beat Vefr on the simple local forms**: fewer
  characters, no browser. This bias was registered in advance. I wrote the
  site, its forms are plain HTML and its API is visible in the page.
- **Vefr puts more text into the agent's context** (36k vs. 5k characters).
  Most of it is the accessibility view's link lists on docs.rs and Wikipedia.
  `urls=false` leaves those out. The usual tool hides its cost in a sub-agent
  instead (81.6k tokens).

## Bugs found, and the re-run

Task 2 went badly with v0.3.0: 9 calls and 25 s, and the answer came from the
page's examples, not the signature. Four bugs were behind it, all now fixed:

1. **Typing a search waited 20 s.** rustdoc updates the URL with
   `history.pushState`. The browser reports that as a frame starting to load,
   but no load event ever follows, so Vefr waited out its timeout. It now
   also stops when the frame stops loading. The `type` call went from
   20.7 s to 0.8 s.
2. **Search results weren't links.** rustdoc puts the result links straight
   inside a list, with no list items. The accessibility view printed them as
   plain text, so there was nothing to follow. Anything directly in a list
   is now an item of its own.
3. **`find` missed text inside links.** On the method's page the signature
   reads `fn [wrap][20](self, wrap: [Wrap][107])`, so "fn wrap" didn't match.
   `find` now also matches the text without link syntax.
4. **`follow` dropped `urls=false`**, going back to showing link lists. It
   now keeps the current page's setting, as it already did for the mode.

A fifth, smaller one also turned up: numbers at the start of a table cell
got an escape meant for the start of a line (`2\.9.3`). Fixed as well.

With the fixed build, task 2 took 6 calls and 4.7 s and found the full
signature: `pub const fn wrap(self, wrap: Wrap) -> Paragraph<'a>`.

## Caveats

- One subject, one run per cell, and I wrote Vefr: a demonstration, not a
  statistically meaningful result.
- Only task 2 was re-run after the fixes; the other B numbers are v0.3.0.
- Public pages change; crates.io's search results in particular depend on
  ranking that can shift.

## The harness

Vefr ran as one `vefr mcp` process per task behind a small Python daemon, so
each tool call could be a separate shell command, as an agent would make
them. Every call was logged with its output size and time. The local site was
about 120 lines of Python `http.server`.
