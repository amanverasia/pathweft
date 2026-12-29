# Using Pathweft from your Android app — the client library (version 0.1.0-preview)

**What this is.** A thin Kotlin library that lets a separate Android app (first: Estudely) use the
Pathweft app already on the phone: ask the owner for access, then send, queue and read messages and
use small groups, all through typed Kotlin calls. It wraps exactly what the Pathweft provider can
do today ([app protocol](app-protocol.md)); it adds no Pathweft features of its own.

**Status: preview, not published.** The app protocol is `preview` until wake (E-8) is built, and
this library is `0.1.0-preview` to match. Nothing is published yet: there is no Maven/Gradle
repository to depend on. Until it is published as a package, copy the `android/app-library`
module into your build (or build it from the Pathweft repository) the way `android/poc-chat` does.
Expect breaking changes before `1.0`; within the preview the library already follows the
protocol's rules — unknown fields and features from a newer Pathweft are ignored, never fatal.

## Add it to your app

Package `org.estudely.pathweft.client`, minimum Android 26 (API 26), no dependency beyond the
Kotlin standard library and Android itself.

```kotlin
implementation(project(":app-library"))
```

The library's manifest merges two things into your app, so you need no manifest entries of your
own: a `<queries>` entry that lets Android show your app the Pathweft app and its provider, and a
marker receiver that declares your app a Pathweft client app (so Pathweft hears about uninstalls,
D-15). Your app's channel *is* its package name, as before.

## A complete small example

Calls block, so never make them on the main thread (the library refuses there). Use a background
thread, or the `callAsync` helper — its answer arrives on the executor's thread, so hop back with
`runOnUiThread` before touching views. Every call returns a `PathweftResult`: `Ok(value)` or
`Err(error)` with a typed `error.kind`.

```kotlin
import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftClientOptions
import org.estudely.pathweft.client.PathweftError
import org.estudely.pathweft.client.PathweftResult
import java.util.concurrent.Executors

val executor = Executors.newSingleThreadExecutor()
val client = PathweftClient.create(
    context,
    // A debug build of *your* app may talk to a debug build of Pathweft; a release build only
    // ever talks to the release-signed Pathweft. See "Which Pathweft will it talk to?" below.
    PathweftClientOptions(allowDebugBuild = BuildConfig.DEBUG),
)

fun onResult(result: PathweftResult<*>) {
    when (result) {
        is PathweftResult.Ok -> showOk(result.value)
        is PathweftResult.Err -> when (result.error.kind) {
            PathweftError.Kind.NOT_INSTALLED ->
                showInstallPathweftButton()          // offer your download page / the store
            PathweftError.Kind.WAITING_FOR_APPROVAL ->
                showOpenPathweftButton()              // the owner has not decided yet
            PathweftError.Kind.NOT_APPROVED, PathweftError.Kind.REVOKED ->
                showRequestAccessButton()             // (re-)ask; approval happens in Pathweft
            PathweftError.Kind.TOO_OLD ->
                showUpdatePathweftButton()            // this Pathweft is too old for the library
            PathweftError.Kind.BUSY ->
                showTryAgainLater()                   // nothing was sent
            PathweftError.Kind.TIMED_OUT ->
                showCheckOutboxFirst()                // may still go out: check outbox() before resending
            else -> showMessage(result.error.message) // the provider's own words, for the person
        }
    }
}

// 1. Is the real Pathweft there at all? (Package + signing certificate are checked for you.)
//    Answers arrive on the executor's thread; `runOnUiThread` puts the handling on the UI thread.
client.callAsync(executor, { result -> runOnUiThread { onResult(result) } }) { client.providerInfo() }

// 2. Ask the owner for access. The first time, Pathweft tells the owner (a notification);
//    the owner approves inside Pathweft and chooses which contacts you may message.
client.callAsync(executor, { result -> runOnUiThread { onResult(result) } }) { client.requestAccess() }

// 3. Once approved: who may you message, and what arrived?
client.callAsync(executor, { result -> runOnUiThread { onResult(result) } }) { client.contacts() }
client.callAsync(executor, { result -> runOnUiThread { onResult(result) } }) { client.inbox() }        // retained messages, no text yet
client.callAsync(executor, { result -> runOnUiThread { onResult(result) } }) { client.inboxRead(id) }  // read one; it stays until forgotten

// 4. Sending: now (waits for the receipt, up to 3 s) or queued (saved, delivered later).
client.callAsync(executor, { result -> runOnUiThread { onResult(result) } }) { client.send(contactId, "Hello from Estudely") }
client.callAsync(executor, { result -> runOnUiThread { onResult(result) } }) {
    client.queue(contactId, "Hello when you are reachable", lifetimeMs = 86_400_000L, hops = 8)
}
client.callAsync(executor, { result -> runOnUiThread { onResult(result) } }) { client.outbox() }       // your saved sends and their states

// 5. A button that opens Pathweft, for the approval screen:
val intent = client.openPathweftIntent()                        // null when Pathweft is absent
if (intent != null) startActivity(intent)
```

Groups follow the same shape once the owner turns on the separate **Groups** switch for your app
in Pathweft: `groupStatus()`, `groupCreate(name)`, `groupAdd(group, contact)`, `groupMessages(group)`,
`groupSend(group, text)`, `groupRetract(...)`, `groupOutbox(group)` and the forget/cancel calls.
Check `status.supports("groups")` if you want to hide group UI on an older Pathweft; without the
owner's switch the calls are refused with the words "app has no groups permission".

## What the person sees

Nothing happens silently. The first `requestAccess()` makes Pathweft notify the owner, who opens
**App access** in Pathweft, ticks the contacts your app may message (up to 32), taps **Approve**,
and may optionally switch on **Groups**. Revoking there ends your access at once: further calls
come back as `REVOKED` (or `NOT_APPROVED` if you re-check the status first), queued sends are
cancelled by Pathweft, and asking again starts a fresh request. Reinstalling your app or changing
its signing key also needs a fresh approval.

## Which Pathweft will it talk to?

The library refuses to talk to anything that is not the real Pathweft: it checks the package name
*and* the signing certificate before every operation. By default it accepts only the release app
(`com.pathweft.app`) signed with the release key. Your debug builds may set
`allowDebugBuild = true` to also accept Pathweft's debug builds (`com.pathweft.app.debug` and
`.approvaltest`); pin their signer with `debugSignerSha256Hex` in anything you ship to testers,
and leave the unpinned form to local development only. The `.linktest` build is excluded on
purpose (it is for radio link tests, never for real app messages). If Pathweft ever rotates its
release signing key, the library needs an update with the new fingerprint first; until then it
refuses the new builds as `INVALID_PROVIDER`. Known limit: the owner check and the call itself
are two steps, so between them another app could in theory take over the authority (only by
uninstalling Pathweft and taking its name in that instant); the check shrinks the window to
that moment, it does not close it.

## Limits today

These are the provider's limits, not the library's ([protocol limits](app-protocol.md#limits-and-notes-about-todays-protocol)):

- Text is at most **512 UTF-8 bytes** per message. `send` waits up to 3 seconds for a receipt and
  saves nothing on failure; `queue` saves into a waiting list (8 places for your app, lifetime
  1 s–7 days, hops 1–8) and is delivered when the contact is reachable.
- Your inbox share holds 16 messages / 512 KiB (7 days); a full share refuses new messages.
- One-to-one sends go only to contacts the owner granted you (`contacts()`), in your own channel:
  you never see the owner's messages or another app's.
- Groups are the small private groups (up to 25 members nearby); inviting, accepting and key
  changes stay with the owner in Pathweft.

## What Estudely will miss — and where it is tracked

- **Wake:** a closed Estudely app is not woken when a message arrives — the app must poll (or run
  while open). Decided, not built: **E-8**.
- **Feeds and large rooms:** Pathweft's signed Feeds and an 800-person room primitive are not on
  the app interface yet, and neither is a room-level one-tap grant beyond the 32-contact picker:
  **E-104**.
- **Larger items:** anything bigger than 512 bytes (images, structured payloads) needs the
  splitting work in **E-8** / larger payloads in **E-98**.
- **Pathweft-side leftovers of E-17:** the preview becomes stable once E-8 lands; the D-15
  uninstall reporting is built but still needs its on-device check.

## Errors, briefly

`Err.error.kind` is one of: `NOT_INSTALLED`, `INVALID_PROVIDER` (a same-name impostor),
`TOO_OLD` (protocol not version 1), `FEATURE_UNAVAILABLE`, `NOT_APPROVED`,
`WAITING_FOR_APPROVAL`, `REVOKED`, `BUSY`, `TIMED_OUT`, `INVALID_REQUEST` (your call was wrong;
nothing was sent), `INVALID_RESPONSE`, and `REFUSED` (Pathweft said no; `error.message` carries
its words — show them, don't compare them, as the wording can change while preview). Note that
`callAsync` also reports your own block's exceptions this way, as `REFUSED`, with the
exception's message or (when it has none) its simple class name — an app bug then looks like a
Pathweft refusal, so log the kind alongside.

**Retrying after a timeout:** only `BUSY` proves that nothing was sent. After `TIMED_OUT` on
`send`, `queue` or `groupSend` the message may still go out — check `outbox()` or
`groupOutbox()` before sending again, or you may send it twice.
