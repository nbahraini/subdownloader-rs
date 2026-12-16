# SubDownloader-RS

A modular Rust port of [SubDownloader](https://subdownloader.net/) for
**Windows, Linux and macOS** — automatic subtitle download/upload for video
files by fast file hashing, recursive folder search, 60+ languages, GUI +
CLI in a single binary — plus a subtitle editor, free online
translation/conversion, the full Time Adjuster toolset (sync,
join/split, repair), a CP-Converter-style encoding converter with
automatic detection (default target UTF-8), SubDL + Subf2m providers,
and a full proxy layer (HTTP/HTTPS/SOCKS4/4a/5/5h) for all traffic.

The original (Python/Qt, GPL-3.0) talked to OpenSubtitles over XML-RPC,
which was shut down on 2023-12-31. This port keeps the original's workflow
and CLI flags, but uses today's services:

**Scraper sites are primary** (the OpenSubtitles API needs a paid/VIP
account for useful quota): a generic, data-driven scraper searches public
subtitle websites you configure. Since **v0.4**, SubDL (official API,
free key) and Subf2m (keyless, plentiful Persian) are in the default
search list alongside TheSubDB and Gestdown.

| Provider | Default | Key needed | Search by | Upload |
|---|---|---|---|---|
| **SubDL** (`sd-provider-subdl`, official API) | ✓ on | **Free API key** (below) | Title/year or IMDb id, season/episode, language | ✗ |
| **Subf2m** (`sd-provider-subf2m`, subf2m.co) | ✓ on | No | Title (+ season for TV), language; Persian plentiful | ✗ |
| TheSubDB | ✓ on | No | MD5 hash (frame-synced) | ✓ |
| Gestdown (Addic7ed mirror) | ✓ on | No | TV show title + season/episode | ✗ |
| **Website scrapers** (`sd-scraper`, user-configured sites) | per site | No | Whatever the site's search URL supports: query/title/year/season/episode/IMDb/hash/language | ✗ |
| OpenSubtitles REST API (optional) | off | **Your own API key** | moviehash, IMDb id, title/year, season/episode | ✗ (no REST upload endpoint exists) |

All candidates from all enabled providers/sites appear in **one list per
video**, scored by **release match** (see below); select one (or several)
and download the selection, or use **Download Best** for batch work.
**Find Best Match** (per video, or Find Best for All) searches everything,
auto-selects the best candidate per preferred language and labels its
confidence — *Exact hash match*, *Strong release match* or *Weak match* —
with score and match reasons; optionally auto-downloads (Settings →
General). If a preferred language is missing but a strong candidate exists
in another language, **Download + Translate** fetches it and opens the
translator preloaded. CLI: `--find-best`.

## What's new in v0.4 — SubDL, Subf2m and proxy

### SubDL (default provider, free API key)

SubDL is searched through its **official API** and is **enabled by
default**. It needs a free API key:

1. Create/log in to an account at [subdl.com](https://subdl.com).
2. Go to your account → **API** and copy the key.
3. Paste it in **Settings → Providers → SubDL API key** (masked, with a
   Show toggle and a **Test key** button), or pass `--subdl-api-key
   <KEY>`, or set the `SUBDL_API_KEY` environment variable (precedence:
   flag > environment > config file).

Free-tier limits: **2,000 searches + 50 downloads/day**. Without a key,
SubDL reports one clear line per search ("needs a free API key …") and
every other provider still searches normally — nothing else breaks.
Season packs from SubDL are flagged with a **[season pack]** badge in the
candidate list (GUI and CLI); downloading one extracts the wanted
episode from the archive. The key is never written into candidate URLs
or logs.

*Scraper fallback:* the built-in **SubDL web-scraper site definition**
(Settings → Sites) is kept only as a fallback and stays **disabled by
default**, so SubDL is never searched twice. Enable it manually only if
you prefer the website over the API (it was bot-blocked from the build
machine, like the other built-ins, and is labelled unverified).

*Honesty note:* parsing is fixture-tested against the documented API
shape and the keyless error path was checked live (HTTP 403), but a live
search/download with a real key is **unverified** — no key was available
on the build machine. Use **Test key** after pasting yours.

### Subf2m (default provider, no key, Persian)

[subf2m.co](https://subf2m.co) public pages are searched directly —
**no key needed**, enabled by default, ~1 request/second. Persian
(Farsi) coverage is plentiful. Live-verified 2026-12-16 from the build
machine: *Hannibal* season 1 (99 Farsi/Persian entries; S01E01 Persian
zip downloaded) and *Dune* (2021) (35 Farsi/Persian entries). TV
candidates are filtered to the wanted episode; full-season packs
covering it are kept and shown with a **[season pack]** badge.

### Proxy (Settings → Network)

All network traffic — providers, scraper sites, translation, update
check — goes through one client factory (`sd-net`), so the proxy
settings apply everywhere with no exceptions.

**Modes:** **None (direct)** ignores environment/system settings;
**System (env + OS proxy)** uses `HTTP_PROXY` / `HTTPS_PROXY` /
`ALL_PROXY` / `NO_PROXY` plus the Windows/macOS system proxy; **Manual**
uses the form below. You can also paste a whole proxy URL
(`socks5h://user:pass@host:1080`) and press **Apply URL**.

| Type | Username/password | DNS |
|---|---|---|
| HTTP | ✓ | Target hostname is sent to the proxy |
| HTTPS (TLS to the proxy) | ✓ | Target hostname is sent to the proxy |
| SOCKS4 | userid only (no password in the protocol; the field is disabled) | Resolved locally |
| SOCKS4a | userid only | **Remote** — proxy resolves hostnames |
| SOCKS5 | ✓ | Resolved locally |
| SOCKS5h | ✓ | **Remote** — proxy resolves hostnames (no local DNS leak) |

The **Remote DNS** toggle in the form switches SOCKS4 ↔ SOCKS4a and
SOCKS5 ↔ SOCKS5h. Other fields: host, port, username, password
(masked, Show toggle), **bypass / no-proxy list** (comma-separated;
default `localhost,127.0.0.1` keeps loopback direct) and connect
timeout. Validation errors are shown inline as you type.

**Test proxy** (Settings → Network) tests the values currently in the
form — before saving — against `https://api.ipify.org?format=json`,
falling back to `https://api64.ipify.org?format=json` and
`https://ifconfig.me/ip` when the tunnel works but an endpoint is
blocked, and reports latency + exit IP + which endpoint answered.
Failures are diagnosed in plain language (v0.4.1): an HTTP setting on a
SOCKS5 port (`tunnel error: unexpected end of file`) says the port may
be SOCKS5; connection refused says nothing is listening; SOCKS5 reply
codes (general failure / host unreachable / connection refused
upstream) point at the proxy app's upstream; the raw error stays as a
detail line. **Detect type** probes the entered host/port (credential-
free SOCKS5 greeting, HTTP CONNECT, SOCKS4 request), reports what the
port actually speaks, and sets the type for you. `localhost` is probed
as both 127.0.0.1 and ::1 and a manual `localhost` proxy is treated as
127.0.0.1, because on Windows `localhost` may resolve to ::1 first
while local proxy apps listen IPv4-only. To separate an app problem
from a proxy-app problem, verify outside the app:

```bat
curl.exe --proxy socks5h://127.0.0.1:9080 https://api.ipify.org
```

(adjust type/port). If curl fails too, the proxy app or its upstream is
the problem, not this app. The status bar always shows
the current route: `Direct`, `Proxy: system`, or
`Proxy: socks5 127.0.0.1:1080`. Changes take effect on the next
search/download **without a restart**; press **Save settings** to
persist them.

**Fail-closed:** a manual proxy that is invalid or unreachable makes
requests fail with a clear error — there is **no silent fallback** to a
direct connection. The proxy password is stored in the local config
file (like the API keys; owner-only permissions on Unix), masked in the
GUI and never logged.

CLI equivalents (this run only, never saved):

```sh
subdownloader --proxy socks5h://127.0.0.1:1080 --proxy-test
# Proxy test OK (socks5h://127.0.0.1:1080): 123 ms, exit IP 203.0.113.7, answered by https://api.ipify.org?format=json
subdownloader --proxy-detect localhost:9080   # what does this port speak?
subdownloader -c --proxy http://user:pass@proxy.example.com:3128 -V ~/Movies -l fa
subdownloader -c --proxy none -V ~/Movies        # force direct, ignore Settings
subdownloader --proxy-test                       # test the configured proxy
subdownloader -c --subdl-api-key <KEY> --provider subdl -V Movie.2024.mkv -l fa
SUBDL_API_KEY=<KEY> subdownloader -c -V Movie.2024.mkv -l fa
```

`--proxy` accepts every scheme above (with `user:pass@`), plus `none`
and `system`; a malformed URL is rejected immediately with the reason.
`--proxy-test` exits nonzero when the test fails.

### Release-match scoring

Video filenames and candidate release names are parsed into tags — title,
year, season/episode, resolution (2160p/4K, 1080p, 720p…), source
(WEB-DL, WEBRip, BluRay, HDTV, CAM…), codec (x264, x265/HEVC, AV1…),
audio (AAC, AC3/DD, DDP, DTS, Atmos…), HDR/Dolby Vision, streaming
service (NF, AMZN, DSNP…), edition (EXTENDED, REPACK, REMUX…) and
**release group / ripper** (`-GalaxyRG`, `-YTS`, `[Erai-raws]`).
Scoring: hash match highest, then language preference, then weighted tag
match (group/source/resolution heaviest), with penalties for wrong
episode/year and CAM-vs-clean mismatch; downloads are only a tiebreak.
Every candidate shows its reasons, e.g.
`+group GalaxyRG +1080p +WEB-DL +x265, -codec differs`, in the GUI list
and CLI `--list`/interactive output. GUI can re-sort by
language/provider/downloads.

### Scraper sites: built-ins, custom sites, limits

Built-in definitions (OpenSubtitles.org web, Podnapisi, YIFY Subtitles,
SubDL web — the fallback for the SubDL API provider above) ship
**disabled and labelled unverified**: checked 2026-12-15,
every one bot-blocked the build machine (bot-check/Cloudflare/JS shell),
so their parsers are fixture-tested only. Enable a site in the GUI
**Settings → Sites** and run **Test search** from your own connection; adjust
selectors if markup changed. Your edits persist and are never overwritten
on upgrade.

**Add your own site** (GUI Settings → Sites, or the config file): name + search
URL template is enough — zero-config mode auto-extracts subtitle download
links (`.srt/.zip/.gz/.ass`) from result/detail pages. Placeholders:
`{query} {title} {title_slug} {year} {season} {episode} {imdb} {hash}
{lang} {lang3} {lang_name}`. Separate TV/movie search templates are
supported, and **Add site from example URL** derives a template from a
pasted URL — e.g. `https://subsource.net/subtitles/hannibal/season-1`
becomes `https://subsource.net/subtitles/{title_slug}/season-{season}`
(editable before saving). A SubSource definition ships built-in but
disabled/unverified: checked 2026-12-16, its static page contains show
metadata only — subtitle rows are JS/API-driven, so nothing is faked.. Optional CSS selectors / regexes (named groups
`link/title/lang/downloads/id`), a download-URL template
(`{id} {detail} {lang}`), per-site delay, import/export JSON, and a
Test-search button that shows parsed rows or the exact error. Worked
example — a site whose search is `https://example.com/find?q=...&lang=en`:

```json
{
  "name": "Example Subs",
  "enabled": true,
  "base_url": "https://example.com",
  "search_url_template": "https://example.com/find?q={query}&lang={lang}",
  "detail_step": true,
  "delay_ms": 1000
}
```

Add that object to `"sites": [...]` in the config file (schema v3), or
import it in the GUI. CLI: `--list-sites`, `--site NAME` (repeatable).

Hard limits: **public pages only** — no CAPTCHA solving/bypass, no login
automation, no paywall/VIP circumvention, no credentials. Honest
User-Agent, per-site delay (default 1 req/s), HTTP 429 surfaced with
Retry-After. Sites that need JS rendering say so in their notes instead
of returning fake results.


## Settings menu

Top menu bar: **File / Tools / Settings / Help**, with pages Main,
Settings, Translate/Convert, Subtitle Editor and Encoding Converter. All custom-site
management lives in **Settings → Sites** (the old Sites tab is gone);
Settings also holds General (languages, rename/overwrite, UI language
English/فارسی, stamp line, short-line threshold), Providers (SubDL /
Subf2m / TheSubDB / Gestdown / OpenSubtitles toggles + API keys),
Network (proxy mode/type/host/port/auth/bypass/timeout + Test proxy),
Translation, Encoding, and About/limits (including a manual **Check for updates**
against GitHub releases — report only, never auto-downloads).

## Translate & convert subtitles (free online tools)

**Tools → Translate/Convert** (or CLI `--translate`): open a subtitle,
pick source/target language (any of the 60+; default en → fa) and a free
provider:

| Provider | Cost/key | Limits |
|---|---|---|
| MyMemory | Free, no key; optional **your** email raises quota | ~5,000 chars/day anonymous, ~50,000/day with email; no auto-detect |
| LibreTranslate | Free if you point it at a key-free instance or self-host; endpoint + optional key in Settings | Per-instance; auto-detect supported. Checked 2026-12-16: the well-known public mirrors now require a key or did not answer, so no mirror is bundled — enter your instance URL |

**Privacy:** subtitle text is sent to the chosen online service — that is
how free online translation works. Results are cached on disk
(`translation-cache.json` next to the config), so re-runs and resuming
after a quota stop don't re-spend quota; partial results are kept and
shown. Formatting tags (`<i>`, `{\an8}`) are masked during translation
and restored. A glossary (Settings → Translation, `find = replace` lines)
is applied after translation. Side-by-side original|translated preview,
then Save As in any supported format. Convert-only mode changes format,
timing shift, framerate and tags without translating.

```sh
subdownloader --translate Movie.en.srt --from en --to fa
subdownloader --translate Movie.en.srt --to fa --provider libretranslate --endpoint https://your-instance.example
subdownloader --convert Movie.srt --to-format vtt --shift-ms 500
```

## Subtitle editor

**Tools → Subtitle Editor**: cue table (start/end/duration/text/CPS with
reading-speed colours), insert/delete/split/merge, shift all/selected,
find & replace, validation panel (overlaps, empty, CPS) with jump-to-cue,
undo/redo, dirty indicator + unsaved-changes confirm, Save/Save As in any
format. Full Unicode everywhere; Persian/Arabic glyphs render via the
embedded Vazirmatn font. Limitation: egui has no bidi shaping, so RTL text
*displays* in logical order in editable fields — saved files are always
correct logical-order Unicode.

## Time Adjuster parity

Everything [Time Adjuster](https://time-adjuster.en.download.it/) does,
mapped to this app (we exceed it on Unicode — the original had none):

| Time Adjuster ability | Here |
|---|---|
| Subtitles earlier/later (constant shift) | Editor Sync panel (±ms and ±seconds, all/from-selected), CLI `--shift-ms` |
| Synchronize with video, "very easy" | Reference-point sync: one-point, two-point linear (drift), multi-point piecewise — Editor Sync panel with preview, CLI `--sync-one/--sync-two`. **Difference:** no embedded video player (the original loaded AVI/QT/MOV); attach the video for info and enter reference times from your player |
| Framerate conversion | Presets 23.976/24/25/29.97/30 + custom, Editor Sync panel, CLI `--fps-from/--fps-to` |
| Convert between formats | SRT, WebVTT, ASS, SSA, SBV, MicroDVD `{frame}{frame}` (fps-aware, default 25), MPL2 `[deciseconds]`, JACOsub, SubViewer `[hh:mm:ss]`, plain-time TXT `00:00:00`/`0:00:00`, TTML — any → any, GUI + `--convert --to-format` |
| Join & split subtitle files | Tools/Editor Join (auto or user offset) & Split (cue/time, optional re-zero); CLI `--join`, `--split --split-at --rezero` |
| Repair FTP-binary-damaged TXT | Editor/Tools Repair with before/after notes + undo; CLI `--convert --repair` (restores stripped line breaks, removes NUL/control chars, fixes timestamps) |
| Sort lines by time | Editor button, CLI `--convert --sort` |
| Video & subtitle file info | Editor info line (format/cues/span/CPS/overlaps); Main-page Video info (size, moviehash, duration/fps/resolution from MP4/AVI headers or ffprobe if present, else "not available"); CLI `--info` |
| Scan & repair too-early-disappearing lines | Editor Scan/Fix short lines (configurable max CPS, extends to next cue − gap, undoable); CLI `--convert --fix-short-lines` |
| Stamp line | Settings → General (enable/text/beginning/end/both, off by default), applied on save/export; CLI `--stamp` |
| Check online for new version | Settings → About, manual only, GitHub releases, report + link, no auto-install |
| Change program language | Settings → General: English / فارسی UI (menus, tabs, key buttons, settings headings; missing strings fall back to English) |
| Unicode | ✓ full Unicode everywhere (original: none) |

## Encoding converter (CP-Converter parity + auto-detection)

**Tools → Encoding Converter** converts HTML/text/subtitle files between
encodings, many files with one click — everything
[CP-Converter](https://sourceforge.net/projects/cp-converter/) does,
plus the automatic detection it never had. **Default target: UTF-8.**

| CP-Converter ability | Here |
|---|---|
| Convert HTML/Text between encodings (ANSI ↔ UTF-8/Unicode…) | ✓ any → any across the WHATWG set + UTF-16/32 + ASCII, HTML `<meta charset>` and XML declaration rewritten to the target |
| Source + destination codepage pickers, sorted by codepage number | ✓ searchable pickers sorted by codepage (windows-1256 (1256), utf-8 (65001)…), aliases accepted (`cp1256`, `unicode` = UTF-16LE) |
| Multiple files with 1 click | ✓ Add Files/Folder (recursive toggle, subtitle+txt+html+xml filter), drag & drop, **Convert All** |
| BOM support | ✓ BOM sniffing on detect; add/remove BOM toggle for Unicode targets |
| Destination directory/name choice, originals untouched | ✓ in-place with `.bak` backup (default) / same folder + suffix (`.utf8`) / output folder; **Undo last batch** restores backups |
| *(not in CP-Converter)* **Automatic detection** | ✓ BOM → strict UTF-8 → Mozilla chardetng + script scoring (Persian windows-1256 vs ISO-8859-6, Cyrillic, Greek, Turkish, Hebrew, CJK, Thai…), with **confidence %**, ranked alternatives and reason per file; source override dropdown + decoded preview before converting |
| *(not in CP-Converter)* Mojibake repair | ✓ double-encoded UTF-8 (e.g. Persian saved through ANSI) is detected and fixed |
| *(not in CP-Converter)* Safety | Low-confidence files (< 60% by default, Settings → Encoding) are **not** converted blindly: flagged for confirmation in the GUI, skipped with a report in the CLI (`--force` overrides). Unmappable characters follow a policy (replace `?` / HTML entity / skip) with a loss count |

Integration: downloaded subtitles are auto-detected and converted to the
default target (**UTF-8**) when Settings → Encoding → *Auto-convert
downloaded subtitles* is on (low-confidence downloads keep their original
bytes and warn — never garbled). The editor and translator detect the
encoding on open and show it; editor Save writes the chosen encoding
(default UTF-8). Detection is heuristic for short/ambiguous files — that
is why confidence and the override are always visible.

```sh
subdownloader --detect-encoding Movie.fa.srt
# Movie.fa.srt: windows-1256 (68% confidence) alternatives: ... reason: ...
subdownloader --encoding-convert ~/Subs --recursive          # -> UTF-8, in place + .bak
subdownloader --encoding-convert a.srt b.html --to utf-16le --bom --out-dir converted
subdownloader --encoding-convert old.srt --from windows-1256 --suffix .utf8
subdownloader --convert Movie.srt --to-format vtt --to-encoding utf-8
```


## Quick start

1. Run `subdownloader` — the GUI opens. Drag & drop video files or a
   folder, tick languages (English + Persian are pre-selected), press
   **Search**, then **Download Best**.
2. Subf2m, TheSubDB and Gestdown work with no key at all. For SubDL,
   paste a free API key in **Settings → Providers** (subdl.com →
   account → API) and press **Test key**. Optionally enable a scraper
   site in **Settings → Sites** (built-ins are unverified — Test search
   first) or add your own site by search-URL template. OpenSubtitles
   REST API is optional/off by default; if you have your own API key
   ([opensubtitles.com](https://www.opensubtitles.com) → **Consumers**),
   paste it in Settings (or set `OPENSUBTITLES_API_KEY`) and enable the
   provider. Behind a proxy? Set it in **Settings → Network** and press
   **Test proxy**.
3. Optionally add your OpenSubtitles username/password in Settings for a
   higher download quota. The password is kept in memory only and is
   **never saved to disk**.

Downloaded subtitles are saved next to the video as `Movie.2024.en.srt`
(players auto-load that name), auto-detected and converted to UTF-8 by
default (Settings → Encoding), and written atomically (temp file + rename).

## CLI

Any CLI flag switches the same binary to CLI mode; `-g` forces the GUI.
Flags are compatible with the original SubDownloader:

```sh
subdownloader -c -V ~/Movies -l en,fa            # download best en+fa, recursive
subdownloader --cli --list -V "Show.S01E02.mkv" -l fa
subdownloader -c -i -V Movie.2024.mkv -l en      # interactive pick
subdownloader -c --dry-run --provider thesubdb -V ~/Movies
subdownloader -c --hash -V Movie.2024.mkv        # print moviehash + TheSubDB hash
subdownloader -c -U -V Movie.mkv --subtitle Movie.en.srt -l en   # upload (TheSubDB)
subdownloader --proxy socks5h://127.0.0.1:1080 --proxy-test     # latency + exit IP
subdownloader --help
```

Original flags: `-g/--gui -c/--cli -D/--download -U/--upload -L/--list
-V/--video -l/--lang -i/--interactive --rename-online --rename-video
--rename-lang --rename-uploader --sol --los -u/--user -p/--pass -q -d`.
Added: `--provider` (repeatable: `subdl`, `subf2m`, `thesubdb`,
`gestdown`, `opensubtitles`, or `none`), `--api-key`,
`--subdl-api-key` (or `SUBDL_API_KEY`), `--proxy <url|none|system>`,
`--proxy-test`, `--proxy-detect <host:port>`, `--recursive/--no-recursive`, `--best`, `--dry-run`,
`--hash`, `--subtitle`, `--convert-utf8/--no-convert-utf8`.

- `--sol` = Server Over Local (overwrite existing subtitles),
  `--los` = Local Over Server (keep existing, default).
- Rename policies: `video` → `Movie.en.srt`, `online` → keep the online
  filename, `lang` → `Movie.English.srt`, `uploader` →
  `Movie.en.uploader.srt`.

## Architecture — truly modular

A Cargo workspace of **19 crates**; every crate is independently
testable and has one job:

| Crate | Responsibility | Depends on |
|---|---|---|
| `sd-core` | Types: `VideoFile`, `SubtitleCandidate` (incl. `season_pack`), 60+ language table with per-provider codes/names, rename/overwrite policies, scoring, config persistence (schema v5: proxy + SubDL key), proxy config types/URL parsing/validation, errors. No network/GUI. | serde, directories |
| `sd-net` | The one HTTP client factory: builds every client honouring the proxy settings (none/system/manual, HTTP/HTTPS/SOCKS4/4a/5/5h, auth, bypass list, connect timeout, SOCKS4-userid forwarder), fail-closed; proxy test with endpoint fallback, type auto-detection probe, diagnostic error hints | sd-core, reqwest |
| `sd-hash` | OpenSubtitles moviehash + TheSubDB MD5 hash | sd-core |
| `sd-scan` | Recursive video discovery, existing-subtitle pairing, filename parsing (title/year/SxxExx/1x02), `.nfo` IMDb extraction | sd-core |
| `sd-providers` | `SubtitleProvider` trait (capabilities: search/download/upload/needs-api-key/tv-only/hash-based), `SearchQuery`, `ProviderRegistry` | sd-core |
| `sd-provider-opensubtitles` | OpenSubtitles REST provider | sd-core, sd-providers, sd-net |
| `sd-provider-thesubdb` | TheSubDB provider (search/download/upload) | sd-core, sd-providers, sd-net |
| `sd-provider-gestdown` | Gestdown/Addic7ed TV provider | sd-core, sd-providers, sd-net |
| `sd-provider-subdl` | SubDL official-API provider (free key, season packs, key test) | sd-core, sd-providers, sd-net |
| `sd-provider-subf2m` | Subf2m keyless provider (public pages, Persian, season packs) | sd-core, sd-providers, sd-net |
| `sd-release` | Release-name tag parsing + match scoring with explanations | sd-core |
| `sd-scraper` | Generic data-driven site scraper (selectors/regex/zero-config), rate-limited, public pages only | sd-core, sd-providers, sd-net, scraper, regex |
| `sd-encoding` | Encoding detection (BOM/UTF-8/chardetng/script scoring, confidence + alternatives), mojibake repair, any→any conversion, codepage list | encoding_rs, chardetng |
| `sd-subtitle` | Subtitle cue model: parse/write 11 formats, conversion, shift/scale/fps, sync (one/two/piecewise), join/split, FTP-damage repair, short-line scan/fix, sort, stamp, validation, editor model with undo/redo | sd-encoding, encoding_rs, regex |
| `sd-translate` | Free online translation: MyMemory + LibreTranslate providers, tag masking, chunking, disk cache, glossary, cancel/partial results | sd-core, sd-subtitle, sd-net |
| `sd-engine` | Orchestration: scan → hash → search all providers → merge/dedupe/score → download best/selected → zip/gz extraction → UTF-8 conversion → atomic write; progress events | all of the above |
| `sd-cli` | Original-compatible CLI | sd-engine … |
| `sd-gui` | egui GUI (background threads + channels, status bar, log) | sd-engine …, eframe, rfd |
| `subdownloader` | The single binary: GUI by default, CLI on CLI flags | sd-cli, sd-gui |

### Adding a site vs adding a provider

Most new sources need **no code**: add a site definition (above).
Write a provider crate only for a real API/protocol:

1. Create `crates/sd-provider-<name>/` implementing
   `sd_providers::SubtitleProvider` (see any existing provider crate —
   they are deliberately small and self-contained).
2. Add it to the workspace `members` and to `sd-engine`'s dependencies.
3. Register it with **one line** in `sd_engine::default_registry`.

Nothing else changes: scoring, merging, renaming and writing are all
provider-agnostic (add a GUI toggle + CLI help line so users can switch
it, as was done for SubDL/Subf2m in v0.4). Build every HTTP client
through `sd-net` so the proxy settings apply.

## Feature parity with the original

| Original feature | This port |
|---|---|
| Automatic download by file hash | ✓ TheSubDB MD5 + OpenSubtitles moviehash (API or site hash search) |
| Recursive folder search, one-click folder/file | ✓ GUI drag & drop / Add Folder, CLI `-V` |
| Multilingual (+50) | ✓ 60+ languages, checklist with search |
| GUI + CLI, original flags | ✓ (see above) |
| Upload subtitles | ✓ via TheSubDB; OpenSubtitles upload ✗ — its REST API has no upload endpoint (the old XML-RPC one is EOL). Reported as unsupported, never faked. |
| Rename policies, `--sol`/`--los` | ✓ |
| DVD support | Partial: `.vob` files are scanned/hashed like any video; no DVD disc/structure handling |
| Nautilus (GNOME) integration | ✗ not ported |
| OpenSubtitles XML-RPC | Replaced by the REST API (XML-RPC shut down 2023-12-31) |

## Configuration

Stored per-OS via the `directories` crate
(`~/.config/subdownloader-rs/config.json` on Linux,
`%APPDATA%\SubDownloader-RS\config.json` on Windows,
`~/Library/Application Support/SubDownloader-RS/config.json` on macOS).
Scraper site definitions live there too (schema v5 since v0.4 — proxy
settings + SubDL API key; older configs migrate automatically,
preserving your sites and settings, and `subdl` + `subf2m` are appended
to the enabled providers once). API keys and the proxy password live
there (file chmod 600 on Unix) unless `OPENSUBTITLES_API_KEY` /
`SUBDL_API_KEY` are set, which win over the file (CLI flags win over
both). Secrets are never logged or shown unmasked; the OpenSubtitles
password is session-only.

## Building

Requires a stable Rust toolchain (`rustup`). TLS is rustls-only (no
OpenSSL), so cross-building works cleanly.

```sh
cargo test --workspace
cargo build --release            # target/release/subdownloader[.exe]
```

- **Linux**: needs X11/Wayland dev libraries for the GUI
  (`libxkbcommon-dev libwayland-dev libx11-dev libgl1-mesa-dev` on Debian/Ubuntu).
- **Windows**: build on Windows, or cross-compile from Linux with
  `rustup target add x86_64-pc-windows-gnu` + mingw-w64, then
  `cargo build --release --target x86_64-pc-windows-gnu`.
- **macOS**: must be built on a Mac (Apple's toolchain can't be
  cross-compiled from Linux). `.github/workflows/build.yml` builds
  Linux, Windows, macOS arm64 and macOS x86_64 on CI runners and uploads
  artifacts — push the repo to GitHub and download from Actions, or run
  `cargo build --release` on a Mac.

## License

GPL-3.0-or-later, like the original SubDownloader
(https://subdownloader.net/). See [LICENSE](LICENSE).
