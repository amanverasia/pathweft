package org.estudely.pathweft.pocchat

import android.app.Activity
import android.content.Context
import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftClientOptions
import org.estudely.pathweft.client.PathweftError
import org.estudely.pathweft.client.PathweftResult
import java.util.concurrent.Executors

/**
 * The complete small example from docs/app-library.md, kept compiling here so the doc cannot
 * drift from the library API (review, 28 Dec 2026). The marked region is compared with the
 * doc by DocsExampleTest, ignoring comments and whitespace. Not declared in the manifest and
 * not used: ChatActivity is the working version of the same flow.
 */
class DocsExampleActivity : Activity() {
    private fun showOk(value: Any?) = Unit
    private fun showInstallPathweftButton() = Unit
    private fun showOpenPathweftButton() = Unit
    private fun showRequestAccessButton() = Unit
    private fun showUpdatePathweftButton() = Unit
    private fun showTryAgainLater() = Unit
    private fun showCheckOutboxFirst() = Unit
    private fun showMessage(message: String) = Unit

    private fun example(context: Context, id: String, contactId: String) {
        // <docs-example>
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
        // </docs-example>
    }
}
