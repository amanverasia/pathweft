package org.estudely.pathweft.mini

import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftResult

/** The real group calls of the app library, behind [GroupLink]. */
class PathweftGroupLink(private val client: PathweftClient) : GroupLink {
    override fun status(start: Long?): PathweftResult<org.estudely.pathweft.client.GroupStatusPage> =
        client.groupStatus(start)

    override fun create(name: String): PathweftResult<String> = client.groupCreate(name)

    override fun add(group: String, contact: String): PathweftResult<Boolean> = client.groupAdd(group, contact)

    override fun send(
        group: String, text: String, lifetimeMs: Long,
    ): PathweftResult<org.estudely.pathweft.client.GroupSendResult> =
        client.groupSend(group, text, lifetimeMs = lifetimeMs)

    override fun messages(group: String, start: Long?): PathweftResult<org.estudely.pathweft.client.GroupMessagesPage> =
        client.groupMessages(group, start)

    override fun outbox(group: String, start: Long?): PathweftResult<org.estudely.pathweft.client.GroupOutboxPage> =
        client.groupOutbox(group, start)

    override fun outboxForget(group: String, messageId: String): PathweftResult<Boolean> =
        client.groupOutboxForget(group, messageId)

    override fun outboxCancel(group: String, messageId: String): PathweftResult<Int> =
        client.groupOutboxCancel(group, messageId)

    override fun forget(group: String, messageId: String): PathweftResult<Boolean> =
        client.groupMessageForget(group, messageId)

    override fun contacts(): PathweftResult<List<String>> = client.contacts()
}
