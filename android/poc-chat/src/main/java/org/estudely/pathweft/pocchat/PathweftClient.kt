package org.estudely.pathweft.pocchat

class PathweftClient(private val transport: PathweftTransport) {
    fun requestAccess(): PathweftResult<AccessStatus> =
        PathweftProtocol.parseStatus(transport.call("request_access"))

    fun accessStatus(): PathweftResult<AccessStatus> =
        PathweftProtocol.parseStatus(transport.call("access_status"))

    fun approvedContacts(): PathweftResult<List<String>> =
        PathweftProtocol.parseContacts(transport.call("contacts"))

    fun send(to: String, message: String): PathweftResult<SendReceipt> {
        if (!PathweftProtocol.isValidNodeId(to)) {
            return PathweftResult.Err("Recipient must be a 64-hex node ID")
        }
        PathweftProtocol.validateOutgoingMessage(message)?.let { return PathweftResult.Err(it) }
        return PathweftProtocol.parseSend(transport.call("send", mapOf("to" to to, "message" to message)))
    }

    fun inbox(): PathweftResult<List<InboxItem>> =
        PathweftProtocol.parseInbox(transport.call("inbox"))

    /**
     * [source] names the sender; pass it only when two senders used [messageId] (S-21), so the
     * request also works with an older Pathweft app.
     */
    fun readMessage(messageId: String, source: String? = null): PathweftResult<InboxMessage> {
        val fields = messageFields(messageId, source) ?: return PathweftResult.Err(INVALID_MESSAGE)
        return PathweftProtocol.parseInboxRead(transport.call("inbox_read", fields))
    }

    fun forgetMessage(messageId: String, source: String? = null): PathweftResult<String> {
        val fields = messageFields(messageId, source) ?: return PathweftResult.Err(INVALID_MESSAGE)
        return PathweftProtocol.parseForget(transport.call("inbox_forget", fields))
    }

    private fun messageFields(messageId: String, source: String?): Map<String, String>? {
        if (!PathweftProtocol.isValidUuid(messageId)) return null
        if (source != null && !PathweftProtocol.isValidNodeId(source)) return null
        return if (source == null) mapOf("message_id" to messageId) else mapOf("message_id" to messageId, "source" to source)
    }

    private companion object {
        const val INVALID_MESSAGE = "Message ID must be a UUID and a sender a 64-hex node ID"
    }
}
