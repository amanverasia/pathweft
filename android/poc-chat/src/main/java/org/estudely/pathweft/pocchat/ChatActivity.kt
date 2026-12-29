package org.estudely.pathweft.pocchat

import android.app.Activity
import android.app.AlertDialog
import android.graphics.Typeface
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.view.View
import android.view.WindowInsets
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.text.DateFormat
import java.util.Date
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import org.estudely.pathweft.client.AccessStatus
import org.estudely.pathweft.client.AccessStatusInfo
import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftClientOptions
import org.estudely.pathweft.client.PathweftResult

class ChatActivity : Activity() {
    private val executor: ExecutorService = Executors.newSingleThreadExecutor()
    private lateinit var client: PathweftClient
    private lateinit var model: ChatModel

    private lateinit var accessStatusView: TextView
    private lateinit var noticeView: TextView
    private lateinit var requestButton: Button
    private lateinit var contactsContainer: LinearLayout
    private lateinit var threadHeading: TextView
    private lateinit var nicknameButton: Button
    private lateinit var clearButton: Button
    private lateinit var messagesContainer: LinearLayout
    private lateinit var messageInput: EditText
    private lateinit var sendButton: Button

    private var currentStatus: AccessStatusInfo? = null
    private var approvedContacts: List<String> = emptyList()
    private var selectedPeer: String? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // A debug poc-chat talks to a debug Pathweft; a release poc-chat only to the signed release app.
        // With the isolated-approval build flag it names the approval-test Pathweft as the only package.
        client = PathweftClient.create(
            this,
            PathweftClientOptions(
                allowDebugBuild = BuildConfig.DEBUG,
                allowedPackage = if (BuildConfig.ISOLATED_APPROVAL) "com.pathweft.app.approvaltest" else null,
            ),
        )
        model = ChatModel(SharedPrefsChatStore(this))

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val pad = (16 * resources.displayMetrics.density).toInt()
            setOnApplyWindowInsetsListener { view, insets ->
                @Suppress("DEPRECATION")
                if (Build.VERSION.SDK_INT >= 30) {
                    val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.ime())
                    view.setPadding(bars.left + pad, bars.top + pad, bars.right + pad, bars.bottom + pad)
                } else {
                    view.setPadding(
                        insets.systemWindowInsetLeft + pad,
                        insets.systemWindowInsetTop + pad,
                        insets.systemWindowInsetRight + pad,
                        insets.systemWindowInsetBottom + pad,
                    )
                }
                insets
            }
        }

        root.addView(TextView(this).apply {
            setText(R.string.poc_chat_app_name)
            textSize = 24f
            setTypeface(null, Typeface.BOLD)
        })
        root.addView(TextView(this).apply {
            setText(R.string.poc_chat_subtitle)
            textSize = 14f
        })

        accessStatusView = TextView(this).apply {
            id = R.id.chat_access_status
            setText(R.string.poc_chat_status_checking)
            setPadding(0, 16, 0, 8)
        }
        root.addView(accessStatusView)

        val actionRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        requestButton = Button(this).apply {
            id = R.id.chat_request_access
            setText(R.string.poc_chat_request_access)
            isAllCaps = false
            setOnClickListener { onRequestAccess() }
        }
        val refreshButton = Button(this).apply {
            id = R.id.chat_refresh
            setText(R.string.poc_chat_refresh)
            isAllCaps = false
            setOnClickListener { refreshAll() }
        }
        val openButton = Button(this).apply {
            id = R.id.chat_open_pathweft
            setText(R.string.poc_chat_open_pathweft)
            isAllCaps = false
            setOnClickListener { openPathweft() }
        }
        actionRow.addView(requestButton)
        actionRow.addView(refreshButton)
        actionRow.addView(openButton)
        root.addView(actionRow)

        noticeView = TextView(this).apply {
            id = R.id.chat_notice
            visibility = View.GONE
            setPadding(0, 8, 0, 8)
        }
        root.addView(noticeView)

        root.addView(TextView(this).apply {
            setText(R.string.poc_chat_contacts_heading)
            textSize = 18f
            setTypeface(null, Typeface.BOLD)
            setPadding(0, 16, 0, 4)
        })
        contactsContainer = LinearLayout(this).apply {
            id = R.id.chat_contacts_list
            orientation = LinearLayout.VERTICAL
        }
        root.addView(contactsContainer)

        // Heading on its own line, actions below: a wrapped heading beside buttons was clipped.
        val threadHeader = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, 16, 0, 4)
        }
        val threadActions = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        threadHeading = TextView(this).apply {
            id = R.id.chat_thread_heading
            setText(R.string.poc_chat_select_contact_hint)
            textSize = 18f
            setTypeface(null, Typeface.BOLD)
        }
        nicknameButton = Button(this).apply {
            id = R.id.chat_nickname_button
            setText(R.string.poc_chat_nickname)
            isAllCaps = false
            visibility = View.GONE
            setOnClickListener { showNicknameDialog() }
        }
        clearButton = Button(this).apply {
            id = R.id.chat_clear_button
            setText(R.string.poc_chat_clear)
            isAllCaps = false
            visibility = View.GONE
            setOnClickListener { confirmClearConversation() }
        }
        threadHeader.addView(threadHeading)
        threadActions.addView(nicknameButton)
        threadActions.addView(clearButton)
        threadHeader.addView(threadActions)
        root.addView(threadHeader)

        messagesContainer = LinearLayout(this).apply {
            id = R.id.chat_messages_list
            orientation = LinearLayout.VERTICAL
            setPadding(0, 8, 0, 8)
        }
        root.addView(messagesContainer)

        messageInput = EditText(this).apply {
            id = R.id.chat_message_input
            setHint(R.string.poc_chat_message_hint)
            minLines = 2
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        }
        root.addView(messageInput)

        sendButton = Button(this).apply {
            id = R.id.chat_send_button
            setText(R.string.poc_chat_send)
            isAllCaps = false
            setOnClickListener { onSend() }
        }
        root.addView(sendButton)

        setContentView(ScrollView(this).apply { addView(root) })
        render()
    }

    override fun onResume() {
        super.onResume()
        refreshAll()
    }

    override fun onDestroy() {
        executor.shutdownNow()
        super.onDestroy()
    }

    private fun runBg(task: () -> Unit) {
        if (executor.isShutdown) return
        try {
            executor.execute(task)
        } catch (_: Exception) {
        }
    }

    private fun setNotice(text: String?) {
        if (text.isNullOrBlank()) {
            noticeView.visibility = View.GONE
            noticeView.text = ""
        } else {
            noticeView.visibility = View.VISIBLE
            noticeView.text = text
        }
    }

    private fun refreshAll() {
        runBg {
            val statusResult = client.accessStatus()
            val contactsResult = if (statusResult is PathweftResult.Ok && statusResult.value.status == AccessStatus.APPROVED) {
                client.contacts()
            } else {
                null
            }
            val syncResult = if (statusResult is PathweftResult.Ok && statusResult.value.status == AccessStatus.APPROVED) {
                model.syncInbox(client)
            } else {
                null
            }
            runOnUiThread {
                when (statusResult) {
                    is PathweftResult.Err -> {
                        currentStatus = null
                        approvedContacts = emptyList()
                        setNotice(statusResult.error.message)
                    }
                    is PathweftResult.Ok -> {
                        currentStatus = statusResult.value
                        if (statusResult.value.status != AccessStatus.APPROVED) {
                            approvedContacts = emptyList()
                            setNotice(null)
                        } else {
                            if (contactsResult is PathweftResult.Ok) {
                                approvedContacts = contactsResult.value
                            } else if (contactsResult is PathweftResult.Err) {
                                approvedContacts = emptyList()
                                setNotice(contactsResult.error.message)
                            }
                            when (syncResult) {
                                is PathweftResult.Err -> setNotice(syncResult.error.message)
                                is PathweftResult.Ok -> {
                                    val report = syncResult.value
                                    if (report.skippedErrors.isNotEmpty()) {
                                        setNotice(
                                            resources.getQuantityString(
                                                R.plurals.poc_chat_sync_partial,
                                                report.added,
                                                report.added,
                                                report.skippedErrors.size,
                                            ),
                                        )
                                    } else if (report.added > 0) {
                                        setNotice(
                                            resources.getQuantityString(
                                                R.plurals.poc_chat_sync_done,
                                                report.added,
                                                report.added,
                                            ),
                                        )
                                    } else if (contactsResult !is PathweftResult.Err) {
                                        setNotice(null)
                                    }
                                }
                                null -> {}
                            }
                        }
                    }
                }
                if (selectedPeer == null) {
                    selectedPeer = approvedContacts.firstOrNull() ?: model.knownPeers().firstOrNull()
                }
                render()
            }
        }
    }

    private fun onRequestAccess() {
        runBg {
            val res = client.requestAccess()
            runOnUiThread {
                when (res) {
                    is PathweftResult.Err -> setNotice(res.error.message)
                    is PathweftResult.Ok -> {
                        currentStatus = res.value
                        setNotice(null)
                        if (res.value.status == AccessStatus.APPROVED) refreshAll() else render()
                    }
                }
            }
        }
    }

    private fun openPathweft() {
        val intent = client.openPathweftIntent()
        if (intent == null) {
            Toast.makeText(this, R.string.poc_chat_open_pathweft_missing, Toast.LENGTH_SHORT).show()
            return
        }
        startActivity(intent)
    }

    private fun onSend() {
        val peer = selectedPeer ?: return
        val text = messageInput.text.toString()
        sendButton.isEnabled = false
        runBg {
            val res = model.sendMessage(client, approvedContacts, peer, text)
            runOnUiThread {
                when (res) {
                    is PathweftResult.Err -> setNotice(res.error.message)
                    is PathweftResult.Ok -> {
                        messageInput.setText("")
                        setNotice(getString(R.string.poc_chat_sent_ok, res.value.id.take(8)))
                    }
                }
                render()
            }
        }
    }

    private fun confirmForget(messageId: String, peerId: String) {
        AlertDialog.Builder(this)
            .setTitle(R.string.poc_chat_forget_title)
            .setMessage(R.string.poc_chat_forget_message)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.poc_chat_forget) { _, _ ->
                runBg {
                    val res = model.forgetIncoming(client, messageId, peerId)
                    runOnUiThread {
                        if (res is PathweftResult.Err) setNotice(res.error.message)
                        render()
                    }
                }
            }
            .show()
    }

    private fun showNicknameDialog() {
        val peer = selectedPeer ?: return
        val input = EditText(this).apply {
            setHint(R.string.poc_chat_nickname_hint)
            setText(model.nickname(peer).orEmpty())
            isSingleLine = true
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.poc_chat_nickname_title)
            .setView(input)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.poc_chat_save) { _, _ ->
                model.setNickname(peer, input.text.toString())
                render()
            }
            .show()
    }

    private fun confirmClearConversation() {
        val peer = selectedPeer ?: return
        AlertDialog.Builder(this)
            .setTitle(R.string.poc_chat_clear_title)
            .setMessage(R.string.poc_chat_clear_message)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.poc_chat_clear) { _, _ ->
                model.clearConversation(peer)
                setNotice(null)
                render()
            }
            .show()
    }

    private fun render() {
        val status = currentStatus?.status
        accessStatusView.text = when (status) {
            null -> getString(R.string.poc_chat_status_unavailable)
            AccessStatus.NONE -> getString(R.string.poc_chat_status_none)
            AccessStatus.PENDING -> getString(R.string.poc_chat_status_pending)
            AccessStatus.APPROVED -> resources.getQuantityString(
                R.plurals.poc_chat_status_approved,
                approvedContacts.size,
                approvedContacts.size,
            )
        }
        requestButton.isEnabled = status == AccessStatus.NONE || status == null

        contactsContainer.removeAllViews()
        val allPeers = (approvedContacts + model.knownPeers()).distinct()
        if (allPeers.isEmpty()) {
            contactsContainer.addView(TextView(this).apply { setText(R.string.poc_chat_no_contacts) })
        } else {
            for (peer in allPeers) {
                val isApproved = peer in approvedContacts
                val label = getString(
                    if (isApproved) R.string.poc_chat_contact_row_approved else R.string.poc_chat_contact_row_history,
                    model.displayName(peer),
                )
                contactsContainer.addView(Button(this).apply {
                    isAllCaps = false
                    text = if (peer == selectedPeer) getString(R.string.poc_chat_contact_selected, label) else label
                    setOnClickListener {
                        selectedPeer = peer
                        render()
                    }
                })
            }
        }

        val peer = selectedPeer
        messagesContainer.removeAllViews()
        if (peer == null) {
            threadHeading.setText(R.string.poc_chat_select_contact_hint)
            nicknameButton.visibility = View.GONE
            clearButton.visibility = View.GONE
            sendButton.isEnabled = false
            messageInput.isEnabled = false
            return
        }

        val thread = model.messagesFor(peer)
        threadHeading.text = getString(R.string.poc_chat_thread_heading, model.displayName(peer))
        nicknameButton.visibility = View.VISIBLE
        clearButton.visibility = if (thread.isNotEmpty()) View.VISIBLE else View.GONE
        val canSend = status == AccessStatus.APPROVED && peer in approvedContacts
        sendButton.isEnabled = canSend
        messageInput.isEnabled = canSend
        if (!canSend && status == AccessStatus.APPROVED) {
            messagesContainer.addView(TextView(this).apply { setText(R.string.poc_chat_history_only_notice) })
        }

        if (thread.isEmpty()) {
            messagesContainer.addView(TextView(this).apply { setText(R.string.poc_chat_no_messages) })
            return
        }
        val formatter = DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT)
        for (msg in thread) {
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(0, 8, 0, 8)
            }
            val senderLabel = if (msg.direction == Direction.OUTGOING) {
                getString(R.string.poc_chat_direction_outgoing)
            } else {
                getString(R.string.poc_chat_direction_incoming, model.displayName(msg.peerId))
            }
            val timestamp = formatter.format(Date(msg.timestampMs))
            row.addView(TextView(this).apply {
                text = getString(R.string.poc_chat_message_header, senderLabel, timestamp)
                setTypeface(null, Typeface.BOLD)
                textSize = 12f
            })
            row.addView(TextView(this).apply {
                text = msg.text
                setTextIsSelectable(true)
            })
            if (msg.plainAfterSecure) {
                row.addView(TextView(this).apply {
                    setText(R.string.poc_chat_plain_after_secure)
                    textSize = 12f
                })
            }
            if (msg.direction == Direction.INCOMING) {
                if (msg.forgottenFromPathweft) {
                    row.addView(TextView(this).apply {
                        setText(R.string.poc_chat_forgotten_note)
                        textSize = 12f
                    })
                } else {
                    row.addView(Button(this).apply {
                        setText(R.string.poc_chat_forget)
                        isAllCaps = false
                        setOnClickListener { confirmForget(msg.id, msg.peerId) }
                    })
                }
            }
            messagesContainer.addView(row)
        }
    }
}

/** The poc-chat history store, as before: private preferences, written synchronously. */
private class SharedPrefsChatStore(context: android.content.Context) : ChatStore {
    private val prefs = context.applicationContext.getSharedPreferences("poc_chat", android.content.Context.MODE_PRIVATE)

    override fun getString(key: String): String? = prefs.getString(key, null)

    override fun putString(key: String, value: String): Boolean =
        prefs.edit().putString(key, value).commit()
}
