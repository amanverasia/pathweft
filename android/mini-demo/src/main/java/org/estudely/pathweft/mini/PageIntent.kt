package org.estudely.pathweft.mini

import android.content.Context

/** Launch extras shared by the viewer and the app's host factory. */
object PageIntent {
    const val EXTRA_SCOPE = "pathweft.mini.scope"
    const val EXTRA_PAGE_ID = "pathweft.mini.page_id"
    const val EXTRA_CONTACT = "pathweft.mini.contact"
    const val EXTRA_LOCAL_STARTER = "pathweft.mini.local_starter"

    fun contact(context: Context, pageId: String, contact: String, localStarter: Boolean) {
        PageHosts.open(context) {
            putExtra(EXTRA_SCOPE, "contact")
            putExtra(EXTRA_PAGE_ID, pageId)
            putExtra(EXTRA_CONTACT, contact)
            putExtra(EXTRA_LOCAL_STARTER, localStarter)
        }
    }
}
