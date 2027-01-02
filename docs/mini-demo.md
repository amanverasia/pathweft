# Pathweft Mini demo app

`android/mini-demo` is a separate app (`org.estudely.pathweft.mini`, "Pathweft Mini") built on
`:app-library`. It is included only with `-PpathweftMiniDemo=true` and declares **no INTERNET
permission**. It shows a page being sent over Pathweft to another phone and a shared page log
(chess, tic-tac-toe, poll, hello and pages made in the editor or pasted/picked as HTML).

## Get it

The demo file is a separate download on [GitHub](https://github.com/amanverasia/pathweft/releases/tag/mini-0.1.0). It needs
Pathweft 0.3.38 or later on every phone and Android 12 or later. It is a demo, not a finished app: a test build with a test
signature. Its pages and games travel nearby only (Bluetooth, local Wi-Fi, other phones in between), not over the internet.

1. Install and open Pathweft first, and add each other as contacts.
2. Install Pathweft Mini, open it and tap to ask for access. Pathweft asks you which contacts Mini may reach; for tables switch
   **Groups** on as well.
3. On both phones tap **Find people nearby**. Then send a page, or start a table.

## Build

```
cd android
./gradlew :mini-demo:testDebugUnitTest :mini-demo:assembleDebug -PpathweftMiniDemo=true -x checkRustLibrary
```

The debug APK is `android/mini-demo/build/outputs/apk/debug/mini-demo-debug.apk`.
`PathweftClientOptions(allowDebugBuild = BuildConfig.DEBUG)` keeps the library's release signer
pin: `AndroidPathweftVerifier` checks `com.pathweft.app` first with `RELEASE_SIGNER_SHA256_HEX`
and only falls back to debug packages (`com.pathweft.app.debug`, `…approvaltest`) when the
release package is not installed and the client is a debug build.

## Files

- `PageHost.kt` — `PageHost` / `PageHostListener` contract and `EntryJson` shape shared by
  contact and group viewers.
- `PageViewActivity.kt`, `PageHtml.kt`, `RateLimiter.kt` — the locked WebView. It blocks network
  loads, refuses every intercepted request except the `data:` main document, blocks navigation,
  new windows, downloads, file/content access and permissions, injects a strict CSP meta and the
  `window.pathweft` wrapper before page scripts, uses a fresh https origin per open, adds the
  JavaScript interface once before load and gates it with `bridgeActive` only while resumed, and
  keeps the screen on.
- `PageIntent.kt` — launch extras (`scope`, `page_id`, `contact`, `local_starter`).
- `MiniProtocol.kt` — gzip/base64url wire format, ≤512-byte UTF-8 messages, ≤24 KB gzipped page,
  ≤256 KB uncompressed, SHA-256 verification, part joiner (any order/duplicates), ack ranges,
  entry messages with a unique id, 380-byte post, 16 KB storage per page, and name question /
  answer messages (`{"k":"n","q":1,"n":…}` / `{"k":"n","a":1,"n":…}`; names cleaned of control
  characters and capped at 64 UTF-8 bytes). A page passed on by a
  receiver uses a transfer id with a single `p` prefix before its hex (same 16-character length as
  a normal id), so the receiver can tell it was passed on without changing part sizes or bytes;
  `preparePageGzip` reuses the exact received gzip bytes, keeping the same bytes and hash.
- `MiniBridge.kt` — shared entry log per (page, contact, starter role). Starter phone posts odd
  `seq`, the other phone even, so `seq` is unique over both phones; entry ids are random and
  unique everywhere. Storage is per page and contact.
- `MiniEngine.kt`, `AndroidStore.kt`, `MiniApp.kt` — background engine over `PathweftClient`:
  queue window ≤7 of 8 outbox places, forget terminal outbox and every read inbox message at
  once, part/entry lifetime 15 s, ack lifetime 10 s, resend after 8 s, persisted transfers and
  entries for resume, clear revoke/Pathweft-off notices, no auto-open. Own Mini name defaults to
  the phone model until a name is typed. "Find people nearby" (Setup tap only) asks each approved
  contact once with up to two repeats, stops on an answer; a Mini that receives the question saves
  the sender's name and answers once with its own name, at most once per contact per 5 s (answers
  never trigger answers). A typed contact alias wins over a received name; duplicate names show
  "Name" and "Name 2".
- `MainActivity.kt` — Setup (request access, open Pathweft, **Find people nearby**, approved
  contacts with names first and unnamed ones under the collapsed "N others have not answered"
  line, own name field showing the phone model or typed name, and a short alias per contact typed
  once), Pages (built-in contact pages chess, tic-tac-toe, poll, hello; entered/pasted pages;
  one-tap "Send to <name>" when one contact has a name, even with more approved contacts; Open
  only for a shared page), Receiving (progress on both phones and Open only when complete). Ready
  needs one named contact, not every approved contact. The Table invite list and send/pass-on
  choosers use the same named-first order and collapsed unnamed line. `MainActivity` pads its
  root with the 16 dp side margin from the start and turns on edge-to-edge
  (`setDecorFitsSystemWindows(false)`), adding the real system bar/IME insets when they arrive, so
  the margin is right on Android 12 to 17. Chess and Poll show "delivered" once `onState` says
  nothing of ours is waiting; tic-tac-toe and dots only show whose turn it is.
- `EditorActivity.kt` — title, text, colour; paste whole HTML or pick an `.html` file through
  the system picker (no permission); live raw/gzipped size; clear 24 KB message.

## Page JavaScript contract (`window.pathweft`)

```
context() -> { scope: "contact"|"group", me: {id, alias}, peers: [{id, alias}],
               peer: {id, alias} (contact only), starter: boolean, name }
list()    -> [{ seq, id, mine, from: {id, alias}, data, at }]
post(obj) -> boolean, compact JSON ≤380 UTF-8 bytes, 12/s rate limit
onPost(fn), onState(fn) -> fn({ waiting, lastHeardMs, revoked })
storage.get(key), storage.set(key, value) -> null or short error; 16 KB per page
```

Built-in pages live in `assets/pages/` and are read automatically (title from `<title>`).
Contact scope lists chess, tic-tac-toe, poll, hello and dots and boxes; `draw`, `quiz`, `bill`,
`board` (question board) and `trek` (trek kit) are for tables/groups.

## Passing a page on

A page received from someone can be passed on to another approved contact with **Pass on to
<name>** on the page card. The page's bytes and SHA-256 hash stay exactly the same (the received
gzip bytes are kept and reused), the original sender does not need to be online, and the
receiver sees **Passed on by <name>** — never a claimed author, because nothing here is signed.
Each sender/contact pair keeps its own entry log, so receiving the same page id from two people
does not disturb the first log. JVM tests cover pass-on with the first sender away and back, a
42-part page, and the same page id from two people.

## Table (group screens)

- **Screens:** `MainActivity` has one "Table" button. `TableActivity` starts a table (table name,
  your name, tick approved people), joins one after it was accepted in Pathweft, shows who is here
  by name, starts Draw together / Buzzer quiz / Split the bill / Question board / Trek kit, and
  opens each page once it has arrived. Started pages sit above the Start buttons, newest first,
  with "Started by <name>"; the newest one not yet opened is tinted, and Open taps are ignored
  for about 0.6 s after the page list changes. It uses the shared Pathweft look
  (`MiniLook`/`MiniButtonStyle`, DM Sans, `pw_*` colours).
- **Engine:** `GroupProtocol.kt`, `GroupSync.kt`, `GroupRuntime.kt`, `PathweftGroupLink.kt`,
  `GroupFileStore.kt`. One tick every 500 ms reads group messages, sends at most one paced message
  per table (700 ms + 130 ms per peer heard, 8 s lifetime), keeps entries saved first in app files,
  retries when Pathweft's 16-record group outbox is full, cleans finished outbox rows, and greets
  newly heard peers so a starter is seen even after others join late. On join, after Pathweft
  comes back, whenever the table screen or a table page returns to the front, and every 10 s of
  silence while one is open, it sends one small fresh group message asking peers for entries it
  lacks (exact held entry ids when they fit in 512 bytes, otherwise a compact Bloom filter, with
  counter-gap fallback, so a missed or returning phone entry with a lower or equal counter is not
  skipped). Peers answer only when they have something missing, after a short random delay, and
  one online holder covers a member who posted and then left after 10 s without hearing them.
  So a phone that loses its radio and keeps running catches up about 10 s after the radio returns,
  and at once when its screen comes back. The periodic ask stops when no table room or table page
  is open.
- **Stage steps:** pair everyone in Pathweft first, approve Mini with Groups on and tick the
  people; turn airplane mode on with Bluetooth on; one phone starts a table and ticks the others;
  the others accept in Pathweft (Chats → Join a group → Review → Accept; old declined invitations
  may need a scroll), refresh the Table screen and tap Join. Anyone starts a
  page; everyone taps Open. The trick: switch one phone's Pathweft off, draw/answer/add bills on
  the others (also switch a second phone off after posting), switch it back on; the phone returns
  to the same picture in about a second.
- **Group invitations:** ready in about a second since Pathweft 0.3.36; before, they could take half a minute or hang.
- **Tested:** two real phones over the same Wi-Fi, and three virtual phones over simulated Bluetooth with the internet off. **Not tested:** Bluetooth between real phones, tables with more than three phones.

The font DM Sans in this app is under the SIL Open Font License: [DM-Sans-LICENSE.txt](../android/mini-demo/DM-Sans-LICENSE.txt).
