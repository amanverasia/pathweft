package org.estudely.pathweft

import android.content.Intent
import android.widget.LinearLayout
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Test

/** A double item key (two rows with one key) must never make ChatRows.show throw. */
class ChatRowsAndroidTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()

    private object NoActions : ChatActions {
        override fun toggle(id: String) {}
        override fun report(about: String, id: String) {}
        override fun copy(text: String) {}
        override fun openLinks(id: String, links: List<LinkText.Link>) {}
        override fun retract(id: String) {}
        override fun page(older: Boolean) {}
        override fun earlier() {}
        override fun held() {}
        override fun reply(id: String, mine: Boolean) {}
        override fun react(id: String, mine: Boolean, emoji: Int) {}
        override fun reactions(id: String, mine: Boolean) {}
        override fun goOriginal(to: String, mine: Boolean) {}
    }

    @Test fun doubleKeyNeverCrashesChatRowsShow() {
        val monitor = instrumentation.addMonitor(PhotoListActivity::class.java.name, null, false)
        instrumentation.targetContext.startActivity(
            Intent(instrumentation.targetContext, PhotoListActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        val activity = instrumentation.waitForMonitorWithTimeout(monitor, 60_000) as PhotoListActivity
        try {
            instrumentation.runOnMainSync {
                val column = LinearLayout(activity).apply { orientation = LinearLayout.VERTICAL }
                val rows = ChatRows(column, Look(activity), ChatColors(activity), NoActions, FakePhotoNode())
                rows.show(listOf(ChatItem.Note("same", "one"), ChatItem.Note("same", "two")))
                assertEquals(1, column.childCount)
                rows.show(listOf(ChatItem.Note("same", "one"), ChatItem.Note("other", "two")))
                assertEquals(2, column.childCount)
            }
        } finally {
            instrumentation.runOnMainSync { activity.finish() }
        }
    }
}
