package org.estudely.pathweft

import android.app.Activity
import android.view.View
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject

/** Small pieces both Groups screens share: the padded column, text and button builders, and the contact lookup. */
internal object GroupsScreen {
    /** The pinned contacts as the group rows need them: their node IDs, and the names the owner gave them. */
    data class Pinned(val ids: Set<String>, val names: Map<String, String>)

    fun column(activity: Activity, rootId: Int, scroll: Boolean = true): LinearLayout {
        val padding = (16 * activity.resources.displayMetrics.density).toInt()
        val root = LinearLayout(activity).apply {
            id = rootId
            orientation = LinearLayout.VERTICAL
            setPadding(padding, padding, padding, padding)
        }
        val frame = if (scroll) ScrollView(activity) else FrameLayout(activity)
        frame.addView(root)
        activity.setScreen(frame, keyboard = true)
        return root
    }

    fun heading(activity: Activity, textRes: Int, size: Float = 20f, top: Int = 24): TextView = TextView(activity).apply {
        setText(textRes)
        textSize = size
        setPadding(0, (top * activity.resources.displayMetrics.density).toInt(), 0, (4 * activity.resources.displayMetrics.density).toInt())
    }

    fun note(activity: Activity, value: CharSequence, viewId: Int = View.NO_ID): TextView = TextView(activity).apply {
        text = value
        if (viewId != View.NO_ID) id = viewId
        setPadding(0, 0, 0, (8 * activity.resources.displayMetrics.density).toInt())
    }

    fun button(activity: Activity, label: CharSequence, viewId: Int = View.NO_ID, onClick: () -> Unit): Button =
        Button(activity).apply {
            isAllCaps = false
            text = label
            if (viewId != View.NO_ID) id = viewId
            setOnClickListener { onClick() }
        }

    /** Reads the pinned contacts (one worker task), then calls [done] on the worker thread with the result. */
    fun loadPinned(activity: Activity, done: (Pinned?) -> Unit) {
        val keys = JSONObject(NodeController.contactSettings()).optJSONArray("contacts") ?: JSONArray()
        NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { response ->
            if (!response.optBoolean("ok")) return@submit done(null)
            val found = response.getJSONObject("result").getJSONArray("contacts")
            val split = ContactChoices.split(List(found.length()) {
                val item = found.getJSONObject(it)
                ContactChoices.Entry(item.getString("key"), item.optString("id").ifEmpty { null },
                    item.optString("error").ifEmpty { null })
            })
            val saved = try {
                JSONObject(activity.getSharedPreferences("contacts", Activity.MODE_PRIVATE).getString("names", "{}") ?: "{}")
            } catch (_: Exception) {
                JSONObject()
            }
            val names = HashMap<String, String>()
            for (entry in split.usable) {
                val name = saved.optString(entry.key, "")
                if (name.isNotEmpty()) names[entry.id!!] = name
            }
            done(Pinned(split.usable.map { it.id!! }.toSet(), names))
        }
    }
}
