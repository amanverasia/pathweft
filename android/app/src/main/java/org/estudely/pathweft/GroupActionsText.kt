package org.estudely.pathweft

import android.content.Context
import android.content.res.Resources
import org.json.JSONObject

/** The texts of the group actions, from `res/values/group_actions.xml`. A JVM test checks that every entry has one. */
internal val GROUP_ACTIONS_STRINGS: Map<GroupActionsMsg, Int> = mapOf(
    GroupActionsMsg.MEMBER_ACTIONS to R.string.group_actions_member_actions,
    GroupActionsMsg.PROMOTE to R.string.group_actions_promote,
    GroupActionsMsg.REMOVE to R.string.group_actions_remove,
    GroupActionsMsg.PROMOTE_TITLE to R.string.group_actions_promote_title,
    GroupActionsMsg.PROMOTE_MESSAGE to R.string.group_actions_promote_message,
    GroupActionsMsg.PROMOTE_ACTION to R.string.group_actions_promote_action,
    GroupActionsMsg.PROMOTED to R.string.group_actions_promoted,
    GroupActionsMsg.BLOCK to R.string.group_actions_block,
    GroupActionsMsg.UNBLOCK to R.string.group_actions_unblock,
    GroupActionsMsg.REMOVE_TITLE to R.string.group_actions_remove_title,
    GroupActionsMsg.REMOVE_MESSAGE to R.string.group_actions_remove_message,
    GroupActionsMsg.REMOVE_MESSAGE_BLOCKED to R.string.group_actions_remove_message_blocked,
    GroupActionsMsg.REMOVE_MESSAGE_NOT_CONTACT to R.string.group_actions_remove_message_not_contact,
    GroupActionsMsg.REMOVE_ACTION to R.string.group_actions_remove_action,
    GroupActionsMsg.REMOVED to R.string.group_actions_removed,
    GroupActionsMsg.BLOCK_TITLE to R.string.group_actions_block_title,
    GroupActionsMsg.BLOCK_MESSAGE to R.string.group_actions_block_message,
    GroupActionsMsg.BLOCK_ACTION to R.string.group_actions_block_action,
    GroupActionsMsg.BLOCKED to R.string.group_actions_blocked,
    GroupActionsMsg.UNBLOCK_TITLE to R.string.group_actions_unblock_title,
    GroupActionsMsg.UNBLOCK_MESSAGE to R.string.group_actions_unblock_message,
    GroupActionsMsg.UNBLOCK_ACTION to R.string.group_actions_unblock_action,
    GroupActionsMsg.UNBLOCKED to R.string.group_actions_unblocked,
    GroupActionsMsg.LEAVE to R.string.group_actions_leave,
    GroupActionsMsg.LEAVE_TITLE to R.string.group_actions_leave_title,
    GroupActionsMsg.LEAVE_MESSAGE to R.string.group_actions_leave_message,
    GroupActionsMsg.LEAVE_MESSAGE_APP to R.string.group_actions_leave_message_app,
    GroupActionsMsg.LEAVE_ACTION to R.string.group_actions_leave_action,
    GroupActionsMsg.LEFT to R.string.group_actions_left,
    GroupActionsMsg.ONLY_ADMIN_TITLE to R.string.group_actions_only_admin_title,
    GroupActionsMsg.ONLY_ADMIN_MESSAGE to R.string.group_actions_only_admin_message,
    GroupActionsMsg.NOT_MEMBER to R.string.group_actions_not_member,
    GroupActionsMsg.MEMBER_BLOCKED to R.string.group_actions_member_blocked,
    GroupActionsMsg.INVITE_WAITS_TO_MEET to R.string.group_actions_invite_waits_to_meet,
    GroupActionsMsg.INVITE_WAITS_TO_MEET_NEARBY to R.string.group_actions_invite_waits_to_meet_nearby,
    GroupActionsMsg.INVITE_ON_ITS_WAY to R.string.group_actions_invite_on_its_way,
    GroupActionsMsg.INVITE_WAITS to R.string.group_actions_invite_waits,
    GroupActionsMsg.INVITE_REACHED to R.string.group_actions_invite_reached,
    GroupActionsMsg.INVITE_REACHED_SOMEONE to R.string.group_actions_invite_reached_someone,
    GroupActionsMsg.INVITE_INTERNET to R.string.group_actions_invite_internet,
    GroupActionsMsg.INVITE_FAR_HINT to R.string.group_actions_invite_far_hint,
    GroupActionsMsg.INVITE_NEEDS_UPDATE to R.string.group_actions_invite_needs_update,
    GroupActionsMsg.INTERNET_OFF to R.string.group_actions_internet_off,
    GroupActionsMsg.INVITE_TOO_LONG to R.string.group_actions_invite_too_long,
    GroupActionsMsg.INVITE_REACHED_INTERNET to R.string.group_actions_invite_reached_internet,
    GroupActionsMsg.INVITE_FULL_TITLE to R.string.group_actions_invite_full_title,
    GroupActionsMsg.INVITE_GROUP_FULL to R.string.group_actions_invite_group_full,
    GroupActionsMsg.INVITE_MEMBERS_FULL to R.string.group_actions_invite_members_full,
    GroupActionsMsg.INVITE_PHONE_FULL to R.string.group_actions_invite_phone_full,
    GroupActionsMsg.INVITE_ALREADY_TITLE to R.string.group_actions_invite_already_title,
    GroupActionsMsg.INVITE_ALREADY to R.string.group_actions_invite_already,
    GroupActionsMsg.CHAT_LEFT to R.string.group_actions_chat_left,
    GroupActionsMsg.DELETE_CONTACT_TITLE to R.string.group_actions_delete_contact_title,
    GroupActionsMsg.DELETE_CONTACT_MESSAGE to R.string.group_actions_delete_contact_message,
    GroupActionsMsg.DELETE_CONTACT_ACTION to R.string.group_actions_delete_contact_action,
    GroupActionsMsg.DELETE_CONTACT_DONE to R.string.group_actions_delete_contact_done,
    GroupActionsMsg.DELETE_CONTACT_OFF to R.string.group_actions_delete_contact_off,
    GroupActionsMsg.DELETE_CONTACT_GONE to R.string.group_actions_delete_contact_gone,
    GroupActionsMsg.DELETE_CONTACT_UNSAVED to R.string.group_actions_delete_contact_unsaved,
    GroupActionsMsg.BUSY to R.string.group_actions_busy,
)

internal class GroupActionsResourceTexts(private val resources: Resources) : GroupActionsTexts {
    override fun text(id: GroupActionsMsg, vararg args: Any): String =
        resources.getString(GROUP_ACTIONS_STRINGS.getValue(id), *args)
}

/** The store of [GroupActionsDeletions]: the "group_actions" preferences, written before each write returns. */
internal fun groupActionsStore(context: Context): KeyValueStore = object : KeyValueStore {
    private val prefs = context.getSharedPreferences("group_actions", Context.MODE_PRIVATE)
    override fun getString(key: String, default: String?): String? = prefs.getString(key, default)
    @android.annotation.SuppressLint("ApplySharedPref")
    override fun putString(key: String, value: String): Boolean = prefs.edit().putString(key, value).commit()
    @android.annotation.SuppressLint("ApplySharedPref")
    override fun putStrings(entries: Map<String, String>): Boolean =
        prefs.edit().apply { entries.forEach { (k, v) -> putString(k, v) } }.commit()
}

/**
 * The name a blocked group member had in the group (the label they were added with, or the owner's name for them),
 * kept when the person blocks them from the group's page, so that Blocked people can name somebody who is not a
 * contact. Forgotten when they are unblocked. [known] is what was read last; NodeController reads it at its start.
 */
internal object GroupActionsNames {
    @Volatile var known: Map<String, String> = emptyMap()
        private set

    private fun preferences(context: Context) = context.getSharedPreferences("group_actions", Context.MODE_PRIVATE)

    fun load(context: Context): Map<String, String> {
        val saved = try { JSONObject(preferences(context).getString("blocked_names", "{}") ?: "{}") } catch (_: Exception) { JSONObject() }
        return saved.keys().asSequence().associateWith { saved.optString(it) }.filterValues { it.isNotBlank() }.also { known = it }
    }

    @Synchronized fun remember(context: Context, id: String, name: String?) {
        val next = load(context).toMutableMap()
        if (name.isNullOrBlank()) next.remove(id) else next[id] = FeedText.clean(name, GroupsUse.NAME_CAP)
        preferences(context).edit().putString("blocked_names", JSONObject(next as Map<*, *>).toString()).apply()
        known = next
    }
}
