package org.estudely.pathweft

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.RejectedExecutionException

/**
 * Who the owner added and whom they blocked, with the names they gave, as the list of people and the page of one
 * person need it. Both requests work while the network is off. A failure is reported, never a list that is missing
 * somebody or shows a blocked person as not blocked.
 */
internal object PersonListRead {
    sealed interface Result {
        /** [problem] is the node's text about a saved contact that cannot be used, or null. */
        data class Read(val sections: ContactBlocks.Sections, val problem: String?) : Result
        data class Failed(val error: String) : Result
    }

    /** [done] runs on the worker thread. */
    fun load(context: Context, done: (Result) -> Unit) {
        val keys = try { JSONObject(NodeController.contactSettings()).optJSONArray("contacts") } catch (_: Exception) { null } ?: JSONArray()
        val busy = Result.Failed("Pathweft is busy. Try again.")
        try {
            NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { ids ->
                if (!ids.optBoolean("ok")) return@submit done(Result.Failed(ids.optString("error", "The contacts could not be read")))
                try {
                    NodeController.submit("contact_blocks") { blocks ->
                        if (!blocks.optBoolean("ok")) return@submit done(Result.Failed(blocks.optString("error", "The block list could not be read")))
                        val found = ids.optJSONObject("result")?.optJSONArray("contacts") ?: JSONArray()
                        val split = ContactChoices.split(List(found.length()) {
                            val item = found.getJSONObject(it)
                            ContactChoices.Entry(item.getString("key"), item.optString("id").ifEmpty { null },
                                item.optString("error").ifEmpty { null })
                        })
                        // On the worker, where the node's label map may be read for the first time.
                        val sections = ContactBlocks.buildSections(split.usable, ContactBlocks.parseBlockedIds(blocks),
                            ContactNames.read(context), NodeController.mappedMailboxLabels())
                        done(Result.Read(sections, split.problem))
                    }
                } catch (_: RejectedExecutionException) { done(busy) }
            }
        } catch (_: RejectedExecutionException) { done(busy) }
    }
}
