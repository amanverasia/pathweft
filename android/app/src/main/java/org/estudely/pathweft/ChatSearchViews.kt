@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.content.res.ColorStateList
import android.os.Handler
import android.os.Looper
import android.text.Editable
import android.text.SpannableString
import android.text.Spanned
import android.text.TextWatcher
import android.text.format.DateFormat
import android.text.style.ForegroundColorSpan
import android.text.style.StyleSpan
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.TextStyle
import java.util.Locale
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

/*
 * The search panel of the Chats place and of one chat (0.3.23): a field at its top (ChatSearch decides the
 * results) and the hits below it. Nothing is written, logged or counted anywhere. The reads run on one background
 * thread through the node's `chat_texts` owner read, one page at a time — and a
 * query is searched only after a short pause in typing; the answer of an older query is dropped (SearchGate).
 *
 * A load is tied to the query generation that started it: closing the panel, changing the query, the screen
 * going away or disposing the panel stops the reading at the next page, and a load is kept for the next query
 * only when it read everything while its generation was still current and the panel open. A failed, partial or
 * empty load is never kept as complete. Results are shown chat by chat as they arrive (newest chats first) with
 * a "Searching…" note, then completed or reported incomplete; "Nothing found" is shown only for a complete load
 * that found nothing. When the host screen goes to the background the results and any load are dropped but the
 * typed query stays, and coming back searches it anew. Nothing thrown on the reading thread escapes it: an
 * interrupted or timed-out page read stops the load, it never reaches the process.
 */

/**
 * Pages for [ChatSearchLoader] through the node's owner read `chat_texts`: up to 512 rows of one chat in a
 * single call, so a full store is a few dozen calls rather than one per screen page (0.3.23). One page is
 * outstanding at a time on the caller's thread; a timeout or an interrupt stops the load at once (the one
 * request already queued still runs and answers where nobody waits), so no run of abandoned requests is
 * left in the node's queue ahead of a send.
 */
internal object NodeSearchPages : SearchPages {
    /** One page read may wait this long; past it the load stops instead of leaving requests queued behind it. */
    const val PAGE_TIMEOUT_MS = 8_000L

    override fun page(key: ChatKey, start: Int): JSONObject? {
        if (Thread.currentThread().isInterrupted) throw SearchStopped()
        val payload = JSONObject().put("start", start)
        if (key.group) payload.put("group", key.id) else payload.put("contact", key.id)
        return try {
            NodeController.submit("chat_texts", payload).get(PAGE_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        } catch (_: TimeoutException) {
            throw SearchStopped()
        } catch (_: InterruptedException) {
            // The panel was disposed (or its thread interrupted) while this page was being read: stop quietly.
            Thread.currentThread().interrupt()
            throw SearchStopped()
        } catch (_: RejectedExecutionException) {
            // The node's worker is full: this page was not queued, so nothing is left behind in it.
            throw SearchStopped()
        } catch (_: ExecutionException) {
            // The read itself failed on the worker (the node stopping): the load stops with it.
            throw SearchStopped()
        }
    }
}

/** The time of a hit: today the clock time, then "Yesterday", the weekday within a week, then the date. */
internal fun searchTime(context: Context, timeMs: Long, nowMs: Long): String {
    val zone = ZoneId.systemDefault()
    val locale = Locale.getDefault()
    val at = Instant.ofEpochMilli(timeMs).atZone(zone)
    val days = Instant.ofEpochMilli(nowMs).atZone(zone).toLocalDate().toEpochDay() - at.toLocalDate().toEpochDay()
    return when {
        days <= 0 -> DateTimeFormatter.ofPattern(if (DateFormat.is24HourFormat(context)) "H:mm" else "h:mm a", locale).format(at)
        days == 1L -> context.getString(R.string.chats_yesterday)
        days <= 6L -> at.dayOfWeek.getDisplayName(TextStyle.SHORT, locale)
        at.year == Instant.ofEpochMilli(nowMs).atZone(zone).year ->
            DateTimeFormatter.ofPattern("d MMM", locale).format(at)
        else -> DateTimeFormatter.ofPattern("d MMM yyyy", locale).format(at)
    }
}

/**
 * The panel shown instead of the list while searching. [scanChats] are the chats whose messages are read (all
 * chats, or the one open chat); [nameChats] are the chats and people whose name can match. [onClosed] runs when
 * the panel closes, so the host can show its list again.
 */
internal class ChatSearchPanel(
    context: Context,
    private val look: Look,
    private val scanChats: () -> List<SearchChat>,
    private val nameChats: () -> List<SearchChat>,
    private val names: () -> Map<String, String>,
    private val ownId: () -> String,
    private val onChat: (SearchChat) -> Unit,
    private val onMessage: (MessageHit) -> Unit,
    private val onClosed: () -> Unit,
    /** True when the panel gets a bounded height and its results scroll (in one chat); false inside a scrolling
     * list, where the list around the panel scrolls instead (in Chats). */
    private val scrolls: Boolean = true,
) : LinearLayout(context) {
    private val main = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "pathweft-chat-search").apply { isDaemon = true }
    }
    private val gate = SearchGate()
    /** A complete load, kept only while the panel is open for the next query; null after any close or pause. */
    @Volatile private var loaded: List<SearchMessage>? = null
    /** The generation that read [loaded]; kept and dropped together with it, under the gate's lock. */
    @Volatile private var loadedGen = -1
    @Volatile private var openFlag = false
    /** The host screen is in the background: reading stops and results are dropped, the typed query stays. */
    @Volatile private var suspendedFlag = false
    @Volatile private var disposedFlag = false
    private var clearing = false
    private val field: EditText
    private val results: LinearLayout
    private val pending = Runnable {
        val query = field.text.toString()
        val answer = gate.generation
        try {
            worker.execute { runQuery(query, answer) }
        } catch (_: RejectedExecutionException) {
            // The panel is gone; its results went with it.
        }
    }

    /** Whether the load started for generation [gen] must stop: the query moved on, the panel closed or paused. */
    private fun cancelled(gen: Int): Boolean =
        disposedFlag || suspendedFlag || !openFlag || !gate.current(gen)

    /**
     * One query, on the reading thread. Nothing thrown here escapes this thread: an interrupted or timed-out
     * page read is a stopped load, and any other failure is shown as an incomplete search, never as "Nothing".
     */
    private fun runQuery(query: String, gen: Int) {
        try {
            if (cancelled(gen)) return
            val chats = scanChats()
            val namesNow = nameChats()
            if (!NodeController.running) {
                val state = ChatSearch.search(query, namesNow, emptyList(),
                    ChatSearchIncomplete(chats.size, LoadStop.NETWORK_OFF))
                if (!cancelled(gen)) main.post { if (gate.current(gen)) show(state) }
                return
            }
            val cached = synchronized(gate) { if (loadedGen >= 0) loaded else null }
            val outcome: LoadResult? = if (cached == null) {
                ChatSearchLoader.load(chats, NodeSearchPages, cancel = { cancelled(gen) }) { soFar ->
                    if (!cancelled(gen)) {
                        val partial = ChatSearch.search(query, namesNow, soFar,
                            ChatSearchIncomplete(0, LoadStop.LOADING))
                        main.post { if (gate.current(gen) && openFlag && !suspendedFlag) show(partial) }
                    }
                }
            } else null
            // Kept only when the load read everything, its generation is still current and the panel still open:
            // the check and the write are one step under the gate's lock, so a close racing this load always
            // clears the texts afterwards instead of leaving them stored.
            if (outcome != null && outcome.complete) {
                synchronized(gate) {
                    if (gate.current(gen) && openFlag && !suspendedFlag && !disposedFlag) {
                        loaded = outcome.messages
                        loadedGen = gen
                    }
                }
            }
            val messages = cached ?: outcome!!.messages
            val incomplete = when {
                outcome == null -> null
                outcome.complete -> null
                else -> ChatSearchIncomplete(outcome.failedChats, outcome.stop)
            }
            val state = ChatSearch.search(query, namesNow, messages, incomplete)
            if (!cancelled(gen)) main.post { if (gate.current(gen) && openFlag && !suspendedFlag) show(state) }
        } catch (_: Throwable) {
            try {
                if (!cancelled(gen)) {
                    val state = ChatSearch.search(query, nameChats(), emptyList(),
                        ChatSearchIncomplete(scanChats().size, LoadStop.FAILED))
                    main.post { if (gate.current(gen)) show(state) }
                }
            } catch (_: Throwable) {
                // Nothing from the reading thread reaches the process, whatever fails while reporting.
            }
        }
    }

    init {
        id = R.id.chat_search_panel
        orientation = VERTICAL
        val close = ImageView(context).apply {
            id = R.id.chat_search_close
            setImageResource(R.drawable.ic_chats_back)
            imageTintList = ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.CENTER
            background = look.chatRipple(null)
            contentDescription = context.getString(R.string.chat_search_close)
            isClickable = true
            isFocusable = true
            setOnClickListener { close() }
        }
        field = EditText(context).apply {
            id = R.id.chat_search_field
            hint = context.getString(R.string.chat_search_hint)
            // No contentDescription: TalkBack reads the typed text with the hint. Not saved: the query never
            // goes into the saved state, so a rebuilt screen starts with an empty field.
            isSaveEnabled = false
            setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 17f)
            setTextColor(look.ink)
            setHintTextColor(look.soft)
            typeface = look.text
            background = null
            isSingleLine = true
            imeOptions = EditorInfo.IME_ACTION_SEARCH
            minHeight = look.px(48f)
            setPadding(look.px(8f), 0, look.px(8f), 0)
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, before: Int, after: Int) {}
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, after: Int) {}
                override fun afterTextChanged(s: Editable?) {
                    if (clearing) return
                    gate.next()
                    removeCallbacks(pending)
                    main.postDelayed(pending, DEBOUNCE_MS)
                }
            })
        }
        val bar = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(4f), look.px(4f), look.px(20f), look.px(4f))
            addView(close, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
            addView(field, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        }
        addView(bar)
        addView(look.chatDivider(context))
        results = LinearLayout(context).apply {
            id = R.id.chat_search_results
            orientation = VERTICAL
            setPadding(0, 0, 0, look.px(24f))
        }
        if (scrolls) {
            val scroll = ScrollView(context).apply {
                isFillViewport = true
                addView(results)
            }
            addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        } else addView(results)
        visibility = View.GONE
    }

    /** Opens the field, ready to type; the previous search (if any) was cleared when the panel closed. */
    fun open() {
        openFlag = true
        suspendedFlag = false
        visibility = View.VISIBLE
        field.requestFocus()
        context.getSystemService(InputMethodManager::class.java)?.showSoftInput(field, 0)
    }

    /** Closes the panel for good: the query, the loaded texts and the results go, and the host shows its list again. */
    fun close() {
        openFlag = false
        if (visibility != View.VISIBLE) {
            clear()
            return
        }
        visibility = View.GONE
        clear()
        context.getSystemService(InputMethodManager::class.java)?.hideSoftInputFromWindow(windowToken, 0)
        onClosed()
    }

    /**
     * The host screen went to the background (a found chat opened, the app backgrounded): the reading stops, the
     * results and any kept load are dropped, and the typed query stays in the field.
     */
    fun onHostPause() {
        suspendedFlag = true
        synchronized(gate) { gate.close(); loaded = null; loadedGen = -1 }
        main.removeCallbacks(pending)
        results.removeAllViews()
    }

    /** The host screen is back: an open panel searches its kept query anew, from a fresh load. */
    fun onHostResume() {
        suspendedFlag = false
        if (!openFlag || disposedFlag) return
        if (field.text.isEmpty()) return
        gate.next()
        main.removeCallbacks(pending)
        main.postDelayed(pending, DEBOUNCE_MS)
    }

    /** Drops everything the search held, query included, without telling the host. */
    fun clear() {
        synchronized(gate) { gate.close(); loaded = null; loadedGen = -1 }
        main.removeCallbacks(pending)
        results.removeAllViews()
        if (!clearing) {
            clearing = true
            field.text.clear()
            clearing = false
        }
    }

    /**
     * The screen is destroyed: no more searches run. Interrupting the reading thread is safe — the page read it
     * was waiting on stops quietly (see [NodeSearchPages]) and nothing thrown there escapes the thread.
     */
    fun dispose() {
        disposedFlag = true
        openFlag = false
        clear()
        worker.shutdownNow()
    }

    fun isOpen() = visibility == View.VISIBLE

    private fun show(state: ChatSearchState) {
        results.removeAllViews()
        val now = System.currentTimeMillis()
        when (state) {
            ChatSearchState.TooShort -> Unit
            ChatSearchState.Nothing -> results.addView(look.pageNote(context, context.getString(R.string.chat_search_nothing), R.id.chat_search_nothing))
            is ChatSearchState.Found -> {
                if (state.chats.isNotEmpty()) {
                    results.addView(look.pageHeading(context, R.string.chat_search_chats, line = false))
                    state.chats.forEach { chat ->
                        results.addView(nameRow(chat))
                    }
                }
                if (state.messages.isNotEmpty()) {
                    results.addView(look.pageHeading(context, R.string.chat_search_messages, line = false))
                    state.messages.forEach { hit ->
                        results.addView(messageRow(hit, now))
                    }
                }
                // What the person is owed when this is not the whole truth: still reading, stopped early, some
                // chats unreadable, the network off, or only the newest/first of the hits shown. Never a bare
                // result list, and never "Nothing found" (the model only returns that for a complete load).
                state.incomplete?.let { incomplete ->
                    val note = when {
                        incomplete.stop == LoadStop.NETWORK_OFF -> context.getString(R.string.chats_off)
                        incomplete.stop == LoadStop.LOADING -> context.getString(R.string.chat_search_searching)
                        incomplete.failedChats > 0 -> context.getString(R.string.chat_search_partial)
                        else -> context.getString(R.string.chat_search_stopped)
                    }
                    results.addView(look.pageNote(context, note, R.id.chat_search_incomplete))
                }
                if (state.matchedMessages > state.messages.size) {
                    results.addView(look.pageNote(context,
                        context.resources.getQuantityString(R.plurals.chat_search_showing_messages, state.messages.size, state.messages.size), R.id.chat_search_capped))
                }
                if (state.matchedChats > state.chats.size) {
                    results.addView(look.pageNote(context,
                        context.resources.getQuantityString(R.plurals.chat_search_showing_chats, state.chats.size, state.chats.size), R.id.chat_search_capped_chats))
                }
            }
        }
    }

    private fun nameRow(chat: SearchChat): View = LinearLayout(context).apply {
        id = R.id.chat_search_chat_row
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        orientation = VERTICAL
        setPadding(look.px(20f), look.px(9f), look.px(20f), look.px(9f))
        background = look.chatRipple(null)
        isClickable = true
        isFocusable = true
        val title = look.label(17.5f, look.ink, look.semibold).apply {
            text = chat.name
            maxLines = 2
            ellipsize = android.text.TextUtils.TruncateAt.END
        }
        addView(title)
        if (chat.key.group) {
            addView(look.label(15.5f, look.soft).apply { setText(R.string.chats_group) })
        }
        contentDescription = if (chat.key.group) context.getString(R.string.chats_group_called, chat.name) else chat.name
        setOnClickListener { onChat(chat) }
    }

    private fun authorName(message: SearchMessage): String =
        if (message.author == ownId()) context.getString(R.string.group_chat_author)
        else ChatModel.name(message.author, names()[message.author])

    private fun messageRow(hit: MessageHit, now: Long): View = LinearLayout(context).apply {
        id = R.id.chat_search_message_row
        orientation = VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(20f), look.px(9f), look.px(20f), look.px(9f))
        background = look.chatRipple(null)
        isClickable = true
        isFocusable = true
        val author = authorName(hit.message)
        val time = searchTime(context, hit.message.timeMs, now)
        addView(look.label(15.5f, look.soft).apply {
            text = listOf(hit.message.chatName, author, time).filter { it.isNotEmpty() }.joinToString(" · ")
            maxLines = 2
            ellipsize = android.text.TextUtils.TruncateAt.END
        })
        val piece = look.label(16.5f, look.ink).apply {
            id = R.id.chat_search_snippet
            setLineSpacing(0f, 1.1f)
            text = marked(hit)
            maxLines = 4
            ellipsize = android.text.TextUtils.TruncateAt.END
        }
        addView(piece, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(2f) })
        contentDescription = ChatsModel.sentences(hit.message.chatName, author, time, hit.snippet)
        setOnClickListener { onMessage(hit) }
    }

    /** The snippet with every match in it marked in the path colour and heavier; the words stay plain. */
    private fun marked(hit: MessageHit): CharSequence {
        if (hit.marks.isEmpty()) return hit.snippet
        return SpannableString(hit.snippet).apply {
            for (mark in hit.marks) {
                val from = mark.first.coerceIn(0, length)
                val until = (mark.last + 1).coerceIn(from, length)
                if (until > from) {
                    setSpan(ForegroundColorSpan(look.live), from, until, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                    setSpan(StyleSpan(android.graphics.Typeface.BOLD), from, until, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                }
            }
        }
    }

    private companion object {
        const val DEBOUNCE_MS = 300L
    }
}
