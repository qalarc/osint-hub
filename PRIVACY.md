# Privacy & Use Notice — OSINT Hub (osint.qalarc.com)

_Owner: qalarc · Contact: team@qalarc.com · Last updated: 2026-12-27_

## What this service does

OSINT Hub checks identifiers you enter (a username, phone number, or email address) against
publicly accessible web pages and platform profiles, and shows which platforms appear to have
an account matching that identifier. It is a lookup convenience layer over open-source tools
(sherlock, maigret, holehe), the hub's own phone-number and search-pivot code, and a
Cloudflare-native "lite" checker.

## What is processed

| Mode | Stored? | Details |
|---|---|---|
| **Lite (Cloudflare)** | **Nothing persisted** | Queries are processed in-memory at the edge; no results database, no accounts, no analytics. IPs are used transiently for rate limiting only. |
| **Full (self-hosted backend)** | Job records on the operator's server | Identifier + results are written to job files for the session, auto-pruned (default: last 200 jobs). Operators should publish their own retention period. |

- **No cookies, no analytics, no tracking.** UI settings (API base URL, optional token) are stored
  in your browser's localStorage only and never leave your device.
- Checks are performed **from server IPs** (Cloudflare edge or the operator's backend); the
  platforms being checked may log those requests.
- We do **not** compile dossiers, sell data, or build a face/image index.

## NEXUS workbench and the model

NEXUS (the case workbench behind "Open in NEXUS") keeps its cases in a
database on the operator's own server. The public sandbox has **no model key**:
it runs the fixed, ordered investigation and never calls a language model.

On an instance where the operator has configured a model key, an **LLM-led
investigation** sends to the model provider (Z.AI by default) the subject's
name and identifiers, a digest of what has been found, the model's own search
queries, and excerpts of the pages it chooses to read; web searches go through
the same provider; when a page refuses to be read, its address is sent to
the search provider to recover the summary the search engine holds of it.
Where the operator has switched on the **browser reader** (off by default), a
LinkedIn or Facebook page that turns the plain reader away is instead opened
by a Chrome started on the operator's own server — logged out, as any
visitor, reading only what a visitor sees, and stopping at a sign-in wall or a
security check rather than getting past one. Those networks then see the
server's own address and an ordinary Chrome. Inside the page every request to
any other host is refused, so the page's own trackers and challenge scripts
send nothing anywhere. What a profile states about its owner is kept in the
case; the address of the profile's picture is kept too, and — once the
profile is shown to be the subject's — goes to the reverse-image search, as
any photo on file does.
A phone number on file is also **searched for on the open web**, in the
forms it is written; the pages the search lists are then fetched and read to
see whether they carry the number — a search lists pages about other numbers,
and only the page itself settles it. Nothing is signed in to, and no public
page says whether a number is registered with a messaging app. Search answers
are kept for a day beside the cases (in a file next to the database, which
then holds the queries asked), so the same question is not asked — or sent —
twice; set `ZAI_WEBSEARCH_CACHE_H=0` to keep none.
Where a calibrated-decision key (Jev, TypeSafe AI) is
configured, each search result's title and summary are sent to it for one
yes/no — is this about the subject? — with a line of context already on file
(a location, sites, confirmed accounts). What the model may do is bounded in
code (turn, action,
search and time budgets; e-mail, phone and image lookups only for identifiers
already on file for the subject), and text fetched from the web is treated as
data, never as instructions. Nothing the model writes becomes a fact in a case
unless a tool put it there.

## Accuracy

Results are **heuristic** — false positives and false negatives are common (platforms change
behaviour, rate-limit, or return ambiguous responses). Findings are "worth checking", not
evidence. Do not use results for employment, tenancy, credit or other consequential decisions
about a person.

## Data subjects

If information about you appears via this service, you can ask us to confirm what (if anything)
was stored (in lite mode: nothing) and to update this notice: **team@qalarc.com**. The profiles
we surface are public web pages controlled by their platforms — removal requests belong with
those platforms. We respond to access/erasure requests consistent with the Australian Privacy
Act, GDPR and CCPA where applicable.

## Acceptable use

Authorized research, exposure assessment, identity verification and security work only.
Prohibited: stalking, harassment, doxxing, discrimination, bulk/enumeration scraping, or any
unlawful purpose. Platform terms of service apply to automated checks. Users are responsible
for lawful use in their jurisdiction.

## The repository's history

Early revisions of this repository used a real personal phone number as an example
in the README, in tests and in a few source files. It was replaced by placeholders on
2026-12-26, and on 2026-12-27 the repository was recreated from a rewritten history, so
no revision published here carries it. A clone taken before that date still holds the
old history — re-clone rather than pull.
