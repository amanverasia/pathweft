package org.estudely.pathweft

import android.content.res.Resources

/** The texts of the Chats place, from `res/values/chats.xml`. A JVM test checks that every entry has its text. */
internal val CHATS_STRINGS: Map<ChatsMsg, Int> = mapOf(
    ChatsMsg.TITLE to R.string.chats_title,
    ChatsMsg.NEW_CHAT to R.string.chats_new_chat,
    ChatsMsg.NEW_GROUP to R.string.chats_new_group,
    ChatsMsg.JOIN_GROUP to R.string.chats_join_group,
    ChatsMsg.REVIEW to R.string.chats_review,
    ChatsMsg.OFF to R.string.chats_off,
    ChatsMsg.OPEN_NETWORK to R.string.chats_open_network,
    ChatsMsg.READING to R.string.chats_reading,
    ChatsMsg.PARTIAL to R.string.chats_partial,
    ChatsMsg.NOBODY to R.string.chats_nobody,
    ChatsMsg.ADD_PERSON to R.string.chats_add_person,
    ChatsMsg.EMPTY to R.string.chats_empty,
    ChatsMsg.ALERTS_OFF to R.string.chats_alerts_off,
    ChatsMsg.OPEN_SETTINGS to R.string.chats_open_settings,
    ChatsMsg.ON_ITS_WAY to R.string.chats_on_its_way,
    ChatsMsg.WAITING to R.string.chats_waiting,
    ChatsMsg.NOT_DELIVERED to R.string.chats_not_delivered,
    ChatsMsg.NOT_CONFIRMED to R.string.chats_not_confirmed,
    ChatsMsg.CANCELLED to R.string.chats_cancelled,
    ChatsMsg.DELIVERED to R.string.chats_delivered,
    ChatsMsg.YESTERDAY to R.string.chats_yesterday,
    ChatsMsg.IN_REACH to R.string.chats_in_reach,
    ChatsMsg.NO_PATH to R.string.chats_no_path,
    ChatsMsg.MEMBERS_COUNT to R.string.chats_members_count,
    ChatsMsg.GROUP to R.string.chats_group,
    ChatsMsg.MUTED to R.string.chats_muted,
    ChatsMsg.ONLY_YOU to R.string.chats_only_you,
    ChatsMsg.NO_MESSAGES to R.string.chats_no_messages,
    ChatsMsg.WRITE_TO to R.string.chats_write_to,
    ChatsMsg.NEARBY_TITLE to R.string.chats_nearby_title,
    ChatsMsg.NEARBY_NEW_MANY to R.string.chats_nearby_new_many,
    ChatsMsg.GROUP_CALLED to R.string.chats_group_called,
    ChatsMsg.INVITATION_FROM to R.string.chats_invitation_from,
    ChatsMsg.INVITATION_TO to R.string.chats_invitation_to,
    ChatsMsg.GROUP_NO_NAME to R.string.chats_group_no_name,
    ChatsMsg.GROUP_MEMBER to R.string.chats_group_member,
    ChatsMsg.GROUP_NOT_MEMBER to R.string.chats_group_not_member,
    ChatsMsg.GROUP_ONLY_YOU to R.string.chats_group_only_you,
    ChatsMsg.GROUP_NOBODY_IN_REACH to R.string.chats_group_nobody_in_reach,
    ChatsMsg.MEMBER_YOU to R.string.chats_member_you,
    ChatsMsg.MEMBER_ADMIN to R.string.chats_member_admin,
    ChatsMsg.MEMBER_THIS_PHONE to R.string.chats_member_this_phone,
    ChatsMsg.MEMBER_BLOCKED to R.string.chats_member_blocked,
    ChatsMsg.MEMBER_IN_REACH to R.string.chats_member_in_reach,
    ChatsMsg.MEMBER_NO_PATH to R.string.chats_member_no_path,
    ChatsMsg.MEMBER_NEEDS_UPDATE to R.string.chats_member_needs_update,
    ChatsMsg.MEMBER_INTRODUCED to R.string.chats_member_introduced,
    ChatsMsg.MEMBER_NOT_CONTACT to R.string.chats_member_not_contact,
    ChatsMsg.MEMBER_INTRODUCED_BY_YOU to R.string.chats_member_introduced_by_you,
    ChatsMsg.MEMBER_KEY to R.string.chats_member_key,
    ChatsMsg.LINK_BLUETOOTH to R.string.chats_link_bluetooth,
    ChatsMsg.LINK_SAME_WIFI to R.string.chats_link_same_wifi,
    ChatsMsg.LINK_WIFI_AWARE to R.string.chats_link_wifi_aware,
    ChatsMsg.LINK_WIFI_DIRECT to R.string.chats_link_wifi_direct,
    ChatsMsg.LINK_DIRECT_WIFI to R.string.chats_link_direct_wifi,
    ChatsMsg.LINK_FIXED to R.string.chats_link_fixed,
    ChatsMsg.LINK_OTHER to R.string.chats_link_other,
    ChatsMsg.LINK_INTERNET to R.string.chats_link_internet,
    ChatsMsg.GROUP_INTERNET_LIMIT to R.string.chats_group_internet_limit,
    ChatsMsg.MEMBERS_IN_REACH_INTERNET to R.string.chats_members_in_reach_internet,
    ChatsMsg.APP_UNKNOWN to R.string.chats_app_unknown,
    ChatsMsg.APP_CHAT to R.string.chats_app_chat,
    ChatsMsg.APP_NAMED to R.string.chats_app_named,
)

internal val CHATS_PLURALS: Map<ChatsPlural, Int> = mapOf(
    ChatsPlural.NEED_INVITATIONS to R.plurals.chats_need_invitations,
    ChatsPlural.MEMBERS_IN_REACH to R.plurals.chats_members_in_reach,
    ChatsPlural.MEMBERS_BY_INTERNET to R.plurals.chats_members_by_internet,
    ChatsPlural.UNREAD to R.plurals.chats_unread,
    ChatsPlural.KEY_CHANGES to R.plurals.chats_key_changes,
)

internal class ResourceChatsTexts(private val resources: Resources) : ChatsTexts {
    override fun text(id: ChatsMsg, vararg args: Any): String = resources.getString(CHATS_STRINGS.getValue(id), *args)
    override fun plural(id: ChatsPlural, count: Int, vararg args: Any): String =
        resources.getQuantityString(CHATS_PLURALS.getValue(id), count, *args)
}
