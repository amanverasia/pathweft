package org.estudely.pathweft

/**
 * D-141 (owner, 30 December 2026): seeing the newest message of a chat marks the whole chat as read.
 * It applies only while the chat screen is active and focused on its latest page with the newest
 * message in view. The list alone, a locked screen, a dialog covering the chat, an older page, or a
 * search jump at an older place never marks the whole chat.
 */
internal object ChatReadRule {
    fun marksWholeChat(active: Boolean, focused: Boolean, latestPage: Boolean, newestInView: Boolean,
                       searchActive: Boolean): Boolean =
        active && focused && latestPage && newestInView && !searchActive
}
