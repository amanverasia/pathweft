package org.estudely.pathweft

import org.json.JSONObject

/**
 * The groups permission of an app (D-6, D-39) as the owner and the provider see it. Plain Kotlin so the rules are
 * tested on the JVM. The switch itself is kept in the app registry ([AppAccessRegistry.setGroups]).
 */
internal object AppGroups {
    /** What an approved app without the permission hears. It is the desktop's text and names no group. */
    const val NO_PERMISSION = "app has no groups permission"
    const val NOT_APPROVED = "App access is not approved"

    /**
     * Why a group request must be refused, or null when the app may have the answer. A pending or
     * unknown app has no grant to put the permission on, so it gets the usual approval answer.
     */
    fun refusal(grant: AppGrant?): String? = when {
        grant?.contacts == null -> NOT_APPROVED
        !grant.groups -> NO_PERMISSION
        else -> null
    }

    /**
     * Runs one app request under the owner's current grant. [grant] is read right before [node] is asked, so a
     * request that waited honours a revoke. For a group request it is read again before the answer: after a revoke
     * or a switched-off Groups permission the app hears the refusal and nothing the node said. A request that is
     * already running can still finish, like a one-to-one message. [node] gets the approved contacts and whether
     * the request uses the groups permission, which is never passed on for another kind of request.
     */
    fun answer(request: JSONObject, grant: () -> AppGrant?, node: (List<String>, Boolean) -> JSONObject): JSONObject {
        val groups = request.optString("command") in AppAccessProtocol.GROUP_METHODS
        val current = grant()
        val contacts = current?.contacts ?: return failure(NOT_APPROVED)
        if (groups) refusal(current)?.let { return failure(it) }
        val reply = node(contacts, groups)
        if (groups) refusal(grant())?.let { return failure(it) }
        return reply
    }

    private fun failure(error: String) = JSONObject().put("ok", false).put("error", error)

    /** The row's status line: the contact count text, and "Groups on" only while the switch is on. */
    fun rowStatus(contactsText: String, groups: Boolean): String =
        if (groups) "$contactsText · Groups on" else contactsText
}
